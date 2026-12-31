//! Custom power modes for the UX8406MA.
//!
//! The ASUS firmware leaves the package RAPL MMIO PL1 at 15 W and exposes no
//! PPT controls on this model. The daemon owns the policy: it selects one of
//! the three ASUS firmware fan profiles and writes the package MMIO RAPL PL1 /
//! PL2 limits directly. The 8 C TCC offset (about 102 C PROCHOT) is untouched.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::RwLock;
use tokio::time::MissedTickBehavior;

use crate::ipc::protocol::SessionCommand;
use crate::models::{
    clamp_battery_charge_hold, clamp_battery_charge_low, BatteryMode, DuoSettings, EventCategory,
    HardwareEvent, PowerMode, PowerStatus, RAW_ENTER_MIN_BATTERY, RAW_EXIT_MIN_BATTERY,
};
use crate::runtime::daemon::{persist_state, save_user_settings, session_bridge::SessionBridge};
use crate::runtime::state::RuntimeState;

const RAPL_MMIO: &str = "/sys/class/powercap/intel-rapl-mmio:0";
const PL1_PATH: &str = "/sys/class/powercap/intel-rapl-mmio:0/constraint_0_power_limit_uw";
const PL2_PATH: &str = "/sys/class/powercap/intel-rapl-mmio:0/constraint_1_power_limit_uw";
const PLATFORM_PROFILE_PATH: &str = "/sys/firmware/acpi/platform_profile";
const AC_ONLINE_PATH: &str = "/sys/class/power_supply/AC0/online";
const BATTERY_CAPACITY_PATH: &str = "/sys/class/power_supply/BAT0/capacity";
const CHARGE_LIMIT_PATH: &str = "/sys/class/power_supply/BAT0/charge_control_end_threshold";

// PL1/PL2 targets in microwatts. PL2 stays at the firmware 64 W peak for every
// mode except Eco, which also lowers the burst to keep the quiet fan cool.
pub(crate) const ECO_PL1_UW: u32 = 8_000_000;
pub(crate) const ECO_PL2_UW: u32 = 22_000_000;
pub(crate) const EQUILIBRATED_PL1_UW: u32 = 35_000_000;
pub(crate) const EQUILIBRATED_PL2_UW: u32 = 64_000_000;
pub(crate) const SUPREMACY_PL1_UW: u32 = 40_000_000;
pub(crate) const SUPREMACY_PL2_UW: u32 = 64_000_000;
pub(crate) const RAW_PL1_UW: u32 = 50_000_000;
pub(crate) const RAW_PL2_UW: u32 = 64_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ModeTarget {
    pub fan_profile: &'static str,
    pub pl1_uw: u32,
    pub pl2_uw: u32,
}

pub(crate) fn target_for(mode: PowerMode) -> ModeTarget {
    match mode {
        PowerMode::Eco => ModeTarget {
            fan_profile: "quiet",
            pl1_uw: ECO_PL1_UW,
            pl2_uw: ECO_PL2_UW,
        },
        PowerMode::Equilibrated => ModeTarget {
            fan_profile: "balanced",
            pl1_uw: EQUILIBRATED_PL1_UW,
            pl2_uw: EQUILIBRATED_PL2_UW,
        },
        PowerMode::Supremacy => ModeTarget {
            fan_profile: "performance",
            pl1_uw: SUPREMACY_PL1_UW,
            pl2_uw: SUPREMACY_PL2_UW,
        },
        PowerMode::Raw => ModeTarget {
            fan_profile: "performance",
            pl1_uw: RAW_PL1_UW,
            pl2_uw: RAW_PL2_UW,
        },
    }
}

pub(crate) fn raw_entry_allowed(ac_online: bool, battery_percent: Option<u8>) -> bool {
    ac_online && battery_percent.is_some_and(|level| level >= RAW_ENTER_MIN_BATTERY)
}

pub(crate) fn raw_should_exit(ac_online: bool, battery_percent: Option<u8>) -> bool {
    !ac_online || battery_percent.is_none_or(|level| level < RAW_EXIT_MIN_BATTERY)
}

/// Pressing the shortcut advances one step. RAW is skipped when it cannot be
/// entered (no AC, or battery below 40%).
pub(crate) fn next_mode(
    current: PowerMode,
    ac_online: bool,
    battery_percent: Option<u8>,
) -> PowerMode {
    let current_index = PowerMode::ALL
        .iter()
        .position(|mode| *mode == current)
        .unwrap_or(0);
    for step in 1..=PowerMode::ALL.len() {
        let candidate = PowerMode::ALL[(current_index + step) % PowerMode::ALL.len()];
        if candidate == PowerMode::Raw && !raw_entry_allowed(ac_online, battery_percent) {
            continue;
        }
        return candidate;
    }
    current
}

pub(crate) fn effective_charge_limit(settings: &DuoSettings) -> u8 {
    match settings.battery_charge_mode {
        BatteryMode::Normal => 100,
        BatteryMode::AcOnly => clamp_battery_charge_hold(settings.battery_charge_hold),
        BatteryMode::LongSession => clamp_battery_charge_low(settings.battery_charge_low),
    }
}

pub(crate) fn sanitize_settings(settings: &mut DuoSettings, ac_online: bool, battery_percent: Option<u8>) {
    settings.battery_charge_low = clamp_battery_charge_low(settings.battery_charge_low);
    settings.battery_charge_hold = clamp_battery_charge_hold(settings.battery_charge_hold);
    settings.battery_charge_limited = false;
    if settings.power_mode == PowerMode::Raw && raw_should_exit(ac_online, battery_percent) {
        settings.power_mode = PowerMode::Supremacy;
    }
}

fn read_trim(path: &str) -> Option<String> {
    std::fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

fn read_u8(path: &str) -> Option<u8> {
    read_trim(path).and_then(|value| value.parse::<u8>().ok())
}

pub(crate) fn ac_online() -> bool {
    read_trim(AC_ONLINE_PATH).as_deref() == Some("1")
}

pub(crate) fn battery_percent() -> Option<u8> {
    read_u8(BATTERY_CAPACITY_PATH)
}

fn write_if_changed(path: &str, wanted: &str) -> Result<bool, String> {
    if read_trim(path).as_deref() == Some(wanted) {
        return Ok(false);
    }
    std::fs::write(path, format!("{wanted}\n"))
        .map_err(|err| format!("write {path} = {wanted}: {err}"))?;
    Ok(true)
}

/// Apply all hardware limits for the current mode and charge-limit toggle.
/// Only writes values that differ from what sysfs already reports.
pub(crate) fn apply_settings(settings: &DuoSettings) -> Result<(), String> {
    if !std::path::Path::new(RAPL_MMIO).is_dir() {
        return Err(format!("missing RAPL MMIO zone at {RAPL_MMIO}"));
    }
    let target = target_for(settings.power_mode);
    write_if_changed(PL1_PATH, &target.pl1_uw.to_string())?;
    write_if_changed(PL2_PATH, &target.pl2_uw.to_string())?;
    write_if_changed(PLATFORM_PROFILE_PATH, target.fan_profile)?;
    write_if_changed(CHARGE_LIMIT_PATH, &effective_charge_limit(settings).to_string())?;
    Ok(())
}

pub(crate) fn status_for(settings: &DuoSettings) -> PowerStatus {
    let ac = ac_online();
    let battery = battery_percent();
    let mode = settings.power_mode;
    let target = target_for(mode);
    let raw_available = if mode == PowerMode::Raw {
        ac && !raw_should_exit(ac, battery)
    } else {
        raw_entry_allowed(ac, battery)
    };
    PowerStatus {
        mode,
        raw_available,
        ac_online: ac,
        battery_percent: battery,
        battery_mode: settings.battery_charge_mode,
        battery_charge_low: clamp_battery_charge_low(settings.battery_charge_low),
        battery_charge_hold: clamp_battery_charge_hold(settings.battery_charge_hold),
        battery_charge_limit: effective_charge_limit(settings),
        pl1_uw: target.pl1_uw,
        pl2_uw: target.pl2_uw,
    }
}

pub(crate) async fn get_status(state: &Arc<RwLock<RuntimeState>>) -> PowerStatus {
    let settings = state.read().await.settings.clone();
    status_for(&settings)
}

async fn save_and_apply(
    state: &Arc<RwLock<RuntimeState>>,
    mutate: impl FnOnce(&mut DuoSettings),
) -> Result<PowerStatus, String> {
    let settings = {
        let mut guard = state.write().await;
        mutate(&mut guard.settings);
        sanitize_settings(&mut guard.settings, ac_online(), battery_percent());
        guard.touch();
        save_user_settings(&guard);
        persist_state(&guard);
        guard.settings.clone()
    };
    apply_settings(&settings)?;
    Ok(status_for(&settings))
}

pub(crate) async fn cycle_mode(state: &Arc<RwLock<RuntimeState>>) -> Result<PowerStatus, String> {
    let ac = ac_online();
    let battery = battery_percent();
    save_and_apply(state, |settings| {
        settings.power_mode = next_mode(settings.power_mode, ac, battery);
    })
    .await
}

pub(crate) async fn set_mode(
    state: &Arc<RwLock<RuntimeState>>,
    mode: PowerMode,
) -> Result<PowerStatus, String> {
    let ac = ac_online();
    let battery = battery_percent();
    if mode == PowerMode::Raw && !raw_entry_allowed(ac, battery) {
        return Err(if !ac {
            "RAW requires AC power".into()
        } else {
            format!("RAW requires at least {RAW_ENTER_MIN_BATTERY}% battery")
        });
    }
    save_and_apply(state, |settings| {
        settings.power_mode = mode;
    })
    .await
}

fn next_battery_mode(current: BatteryMode) -> BatteryMode {
    match current {
        BatteryMode::Normal => BatteryMode::AcOnly,
        BatteryMode::AcOnly => BatteryMode::LongSession,
        BatteryMode::LongSession => BatteryMode::Normal,
    }
}

pub(crate) async fn cycle_battery_mode(
    state: &Arc<RwLock<RuntimeState>>,
) -> Result<PowerStatus, String> {
    let battery = battery_percent();
    save_and_apply(state, |settings| {
        settings.battery_charge_mode = next_battery_mode(settings.battery_charge_mode);
        if settings.battery_charge_mode == BatteryMode::AcOnly {
            settings.battery_charge_hold =
                clamp_battery_charge_hold(battery.unwrap_or(80));
        }
    })
    .await
}

pub(crate) async fn set_battery_mode(
    state: &Arc<RwLock<RuntimeState>>,
    mode: BatteryMode,
) -> Result<PowerStatus, String> {
    let battery = battery_percent();
    save_and_apply(state, |settings| {
        settings.battery_charge_mode = mode;
        if mode == BatteryMode::AcOnly {
            settings.battery_charge_hold =
                clamp_battery_charge_hold(battery.unwrap_or(80));
        }
    })
    .await
}

pub(crate) fn start(state: Arc<RwLock<RuntimeState>>) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(1));
        interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut last_error: Option<String> = None;

        loop {
            interval.tick().await;
            let ac = ac_online();
            let battery = battery_percent();
            let mut fallback_toast: Option<String> = None;

            let current = state.read().await.settings.clone();
            let settings = if current.power_mode == PowerMode::Raw && raw_should_exit(ac, battery) {
                let mut guard = state.write().await;
                if guard.settings.power_mode == PowerMode::Raw && raw_should_exit(ac, battery) {
                    let reason = if !ac {
                        "AC disconnected"
                    } else {
                        "battery below 30%"
                    };
                    guard.settings.power_mode = PowerMode::Supremacy;
                    guard.touch();
                    save_user_settings(&guard);
                    persist_state(&guard);
                    guard.push_recent_event(HardwareEvent::warning(
                        EventCategory::Service,
                        format!("RAW ended ({reason}); switched to Supremacy"),
                        "rust-daemon",
                    ));
                    fallback_toast = Some(format!("RAW ended: {reason}. Switched to Supremacy"));
                }
                guard.settings.clone()
            } else {
                current
            };

            match apply_settings(&settings) {
                Ok(()) => last_error = None,
                Err(err) => {
                    if last_error.as_deref() != Some(err.as_str()) {
                        log::warn!("power mode apply failed: {err}");
                        last_error = Some(err);
                    }
                }
            }

            if let Some(label) = fallback_toast {
                let _ = SessionBridge::request(
                    state.clone(),
                    SessionCommand::ShowPowerToast { label },
                    false,
                )
                .await;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(mode: PowerMode) -> DuoSettings {
        DuoSettings {
            power_mode: mode,
            ..DuoSettings::default()
        }
    }

    #[test]
    fn targets_match_the_agreed_initial_table() {
        assert_eq!(
            target_for(PowerMode::Eco),
            ModeTarget {
                fan_profile: "quiet",
                pl1_uw: 8_000_000,
                pl2_uw: 22_000_000
            }
        );
        assert_eq!(target_for(PowerMode::Equilibrated).fan_profile, "balanced");
        assert_eq!(target_for(PowerMode::Supremacy).fan_profile, "performance");
        assert_eq!(target_for(PowerMode::Raw).fan_profile, "performance");
        assert_eq!(target_for(PowerMode::Supremacy).pl1_uw, 40_000_000);
        assert_eq!(target_for(PowerMode::Raw).pl1_uw, 50_000_000);
    }

    #[test]
    fn cycle_skips_raw_without_ac_or_below_40_percent() {
        assert_eq!(
            next_mode(PowerMode::Supremacy, false, Some(90)),
            PowerMode::Eco
        );
        assert_eq!(
            next_mode(PowerMode::Supremacy, true, Some(39)),
            PowerMode::Eco
        );
        assert_eq!(
            next_mode(PowerMode::Supremacy, true, Some(40)),
            PowerMode::Raw
        );
        assert_eq!(next_mode(PowerMode::Raw, true, Some(40)), PowerMode::Eco);
        assert_eq!(
            next_mode(PowerMode::Eco, true, Some(80)),
            PowerMode::Equilibrated
        );
        assert_eq!(
            next_mode(PowerMode::Equilibrated, true, Some(80)),
            PowerMode::Supremacy
        );
    }

    #[test]
    fn raw_runs_from_40_down_to_30_then_falls_back() {
        assert!(raw_entry_allowed(true, Some(40)));
        assert!(!raw_entry_allowed(true, Some(39)));
        assert!(!raw_entry_allowed(false, Some(100)));
        assert!(!raw_should_exit(true, Some(40)));
        assert!(!raw_should_exit(true, Some(30)));
        assert!(raw_should_exit(true, Some(29)));
        assert!(raw_should_exit(false, Some(80)));
    }

    #[test]
    fn charge_limit_tracks_three_battery_modes_and_raw_never_lowers_it() {
        let mut s = settings(PowerMode::Equilibrated);
        s.battery_charge_low = 75;
        s.battery_charge_mode = BatteryMode::Normal;
        assert_eq!(effective_charge_limit(&s), 100);

        s.battery_charge_mode = BatteryMode::LongSession;
        assert_eq!(effective_charge_limit(&s), 75);
        s.battery_charge_low = 65;
        assert_eq!(effective_charge_limit(&s), 70);

        s.battery_charge_mode = BatteryMode::AcOnly;
        s.battery_charge_hold = 83;
        assert_eq!(effective_charge_limit(&s), 83);
        s.battery_charge_hold = 10;
        assert_eq!(effective_charge_limit(&s), 20);

        s.battery_charge_hold = 83;
        s.power_mode = PowerMode::Raw;
        assert_eq!(effective_charge_limit(&s), 83);
    }

    #[test]
    fn battery_mode_cycles_normal_ac_only_long_session() {
        assert_eq!(next_battery_mode(BatteryMode::Normal), BatteryMode::AcOnly);
        assert_eq!(
            next_battery_mode(BatteryMode::AcOnly),
            BatteryMode::LongSession
        );
        assert_eq!(
            next_battery_mode(BatteryMode::LongSession),
            BatteryMode::Normal
        );
    }

    #[test]
    fn sanitize_keeps_raw_between_40_and_30_but_exits_below_30() {
        let mut s = settings(PowerMode::Raw);
        sanitize_settings(&mut s, true, Some(35));
        assert_eq!(s.power_mode, PowerMode::Raw);
        sanitize_settings(&mut s, true, Some(29));
        assert_eq!(s.power_mode, PowerMode::Supremacy);
        let mut s = settings(PowerMode::Raw);
        sanitize_settings(&mut s, false, Some(80));
        assert_eq!(s.power_mode, PowerMode::Supremacy);
        let mut s = settings(PowerMode::Raw);
        sanitize_settings(&mut s, true, Some(80));
        assert_eq!(s.power_mode, PowerMode::Raw);
    }
}
