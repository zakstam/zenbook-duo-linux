//! KDE's Share shortcut (Super+P) cycles the Duo's screens in three states:
//! both on -> top only -> bottom only -> both on, with a clickable OSD.
//!
//! Shift+Super+P cycles the four custom power modes (Eco, Equilibrated,
//! Supremacy, RAW) and shows the clickable power OSD; RAW is skipped and
//! greyed out when unavailable. Shift+Super+B opens the clickable battery
//! selector (Normal, AC only, Long session) without changing the active mode.
//!
//! KScreen owns Meta+P by default, so the session agent disables KScreen's
//! "Switch Display" action and registers its own KGlobalAccel action on
//! Meta+P. A quick tap applies the next state immediately. Holding opens the
//! OSD without changing the display: release and press again within 500 ms to
//! move the highlight, click an option with the mouse, and the highlighted
//! layout is applied only once the menu closes (idle for 500 ms).
//!
//! F8 (XF86Launch2) moves the active window to the secondary panel with the
//! same relative geometry, or shows an error if the secondary panel is off.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::ipc::protocol::{DaemonRequest, DaemonResponse};
use crate::models::{BatteryMode, PowerMode, PowerStatus};
use crate::runtime::client;
use crate::runtime::session_agent::screen_cycle::ScreenTarget;
use crate::runtime::session_agent::{kde_osd, screen_cycle, session_agent_log_warn};

const COMPONENT: &str = "zenbook-duo-cycle";
const ACTION: &str = "CycleScreens";
const ACTION_FRIENDLY: &str = "Cycle Screens";
const POWER_ACTION: &str = "CyclePowerMode";
const POWER_ACTION_FRIENDLY: &str = "Cycle Power Mode";
const BATTERY_ACTION: &str = "ToggleBatteryLimit";
const BATTERY_ACTION_FRIENDLY: &str = "Toggle Battery Charge Limit";
const MOVE_ACTION: &str = "MoveWindowToSecondary";
const MOVE_ACTION_FRIENDLY: &str = "Move Window to Secondary Screen";
const COMPONENT_FRIENDLY: &str = "Zenbook Duo";
const KSCREEN_COMPONENT: &str = "org.kde.kscreen.desktop";
const KSCREEN_ACTION: &str = "ShowOSD";
const KSCREEN_COMPONENT_FRIENDLY: &str = "Display Configuration";
const KSCREEN_ACTION_FRIENDLY: &str = "Switch Display";

/// Meta+P, as KGlobalAccel stores a QKeySequence (modifier bits | Qt key).
const META_P: [i32; 4] = [268435536, 0, 0, 0];
/// Shift+Meta+P (Qt ShiftModifier | MetaModifier | 'P').
const SHIFT_META_P: [i32; 4] = [301989968, 0, 0, 0];
/// Shift+Meta+B (Qt ShiftModifier | MetaModifier | 'B').
const SHIFT_META_B: [i32; 4] = [301989954, 0, 0, 0];
/// XF86Launch2 (F8), as Qt::Key_Launch2.
const F8: [i32; 4] = [16777380, 0, 0, 0];
const SET_PRESENT_NO_AUTOLOADING: u32 = 2 | 4;
const NO_AUTOLOADING: u32 = 4;

/// Press shorter than this = tap (instant next state); longer = hold (OSD).
const HOLD_DELAY: Duration = Duration::from_millis(300);
/// Keep the open chooser alive this long after releasing Super+P, so a second
/// press can move the highlight before the menu closes and applies it.
const UNHELD_CLOSE_DELAY: Duration = Duration::from_millis(500);
const DISABLED_TIMER: Duration = Duration::from_secs(3600);
const POWER_OSD_DIR_NAME: &str = "zenbook-duo-osd";

pub(crate) async fn watch() {
    loop {
        if let Err(err) = run_once().await {
            session_agent_log_warn(format!("KDE Super+P shortcut watcher failed: {err}"));
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
}

async fn run_once() -> Result<(), String> {
    use futures_util::StreamExt;

    let connection = zbus::Connection::session()
        .await
        .map_err(|e| format!("session bus: {e}"))?;
    let accel = zbus::Proxy::new(
        &connection,
        "org.kde.kglobalaccel",
        "/kglobalaccel",
        "org.kde.KGlobalAccel",
    )
    .await
    .map_err(|e| format!("KGlobalAccel: {e}"))?;

    // KScreen would otherwise grab Meta+P first ("Switch Display").
    let kscreen_id = vec![
        KSCREEN_COMPONENT.to_string(),
        KSCREEN_ACTION.to_string(),
        KSCREEN_COMPONENT_FRIENDLY.to_string(),
        KSCREEN_ACTION_FRIENDLY.to_string(),
    ];
    // D-Bus `a(ai)`: each key sequence is a struct wrapping one int array.
    let kscreen_result: Result<Vec<(Vec<i32>,)>, zbus::Error> = accel
        .call(
            "setShortcutKeys",
            &(kscreen_id, Vec::<(Vec<i32>,)>::new(), NO_AUTOLOADING),
        )
        .await;
    if let Err(err) = kscreen_result {
        session_agent_log_warn(format!(
            "could not disable KScreen's Meta+P shortcut: {err}"
        ));
    }

    let action_id = vec![
        COMPONENT.to_string(),
        ACTION.to_string(),
        COMPONENT_FRIENDLY.to_string(),
        ACTION_FRIENDLY.to_string(),
    ];
    accel
        .call::<_, _, ()>("doRegister", &action_id)
        .await
        .map_err(|e| format!("register KGlobalAccel action: {e}"))?;
    let keys: Vec<(Vec<i32>,)> = vec![(META_P.to_vec(),)];
    accel
        .call::<_, _, Vec<(Vec<i32>,)>>(
            "setShortcutKeys",
            &(action_id, keys, SET_PRESENT_NO_AUTOLOADING),
        )
        .await
        .map_err(|e| format!("bind KDE Super+P shortcut: {e}"))?;

    let move_action_id = vec![
        COMPONENT.to_string(),
        MOVE_ACTION.to_string(),
        COMPONENT_FRIENDLY.to_string(),
        MOVE_ACTION_FRIENDLY.to_string(),
    ];
    accel
        .call::<_, _, ()>("doRegister", &move_action_id)
        .await
        .map_err(|e| format!("register KGlobalAccel F8 action: {e}"))?;
    let f8_keys: Vec<(Vec<i32>,)> = vec![(F8.to_vec(),)];
    accel
        .call::<_, _, Vec<(Vec<i32>,)>>(
            "setShortcutKeys",
            &(move_action_id, f8_keys, SET_PRESENT_NO_AUTOLOADING),
        )
        .await
        .map_err(|e| format!("bind KDE F8 shortcut: {e}"))?;

    let power_action_id = vec![
        COMPONENT.to_string(),
        POWER_ACTION.to_string(),
        COMPONENT_FRIENDLY.to_string(),
        POWER_ACTION_FRIENDLY.to_string(),
    ];
    accel
        .call::<_, _, ()>("doRegister", &power_action_id)
        .await
        .map_err(|e| format!("register KGlobalAccel power action: {e}"))?;
    let power_keys: Vec<(Vec<i32>,)> = vec![(SHIFT_META_P.to_vec(),)];
    accel
        .call::<_, _, Vec<(Vec<i32>,)>>(
            "setShortcutKeys",
            &(power_action_id, power_keys, SET_PRESENT_NO_AUTOLOADING),
        )
        .await
        .map_err(|e| format!("bind KDE Shift+Super+P shortcut: {e}"))?;

    let battery_action_id = vec![
        COMPONENT.to_string(),
        BATTERY_ACTION.to_string(),
        COMPONENT_FRIENDLY.to_string(),
        BATTERY_ACTION_FRIENDLY.to_string(),
    ];
    accel
        .call::<_, _, ()>("doRegister", &battery_action_id)
        .await
        .map_err(|e| format!("register KGlobalAccel battery action: {e}"))?;
    let battery_keys: Vec<(Vec<i32>,)> = vec![(SHIFT_META_B.to_vec(),)];
    accel
        .call::<_, _, Vec<(Vec<i32>,)>>(
            "setShortcutKeys",
            &(battery_action_id, battery_keys, SET_PRESENT_NO_AUTOLOADING),
        )
        .await
        .map_err(|e| format!("bind KDE Shift+Super+B shortcut: {e}"))?;

    let component_path = format!("/component/{}", COMPONENT.replace(['.', '-'], "_"));
    let component = zbus::Proxy::new(
        &connection,
        "org.kde.kglobalaccel",
        component_path,
        "org.kde.kglobalaccel.Component",
    )
    .await
    .map_err(|e| format!("KGlobalAccel component: {e}"))?;
    let mut pressed = component
        .receive_signal("globalShortcutPressed")
        .await
        .map_err(|e| format!("globalShortcutPressed: {e}"))?;
    let mut released = component
        .receive_signal("globalShortcutReleased")
        .await
        .map_err(|e| format!("globalShortcutReleased: {e}"))?;

    let (osd_tx, mut osd_rx) = mpsc::unbounded_channel::<(u64, Option<i32>)>();
    let mut generation = 0u64;
    let mut osd_pid: Option<u32> = None;

    let mut key_down = false;
    let mut hold_pending = false;
    let mut menu_open = false;
    let mut power_menu: Option<PowerMode> = None;
    let mut battery_menu: Option<BatteryMode> = None;
    let mut selection = ScreenTarget::Both;
    let hold_timer = tokio::time::sleep(DISABLED_TIMER);
    tokio::pin!(hold_timer);
    let close_timer = tokio::time::sleep(DISABLED_TIMER);
    tokio::pin!(close_timer);
    let mut power_refresh = tokio::time::interval(Duration::from_millis(500));
    power_refresh.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    power_refresh.tick().await;

    loop {
        tokio::select! {
            message = pressed.next() => {
                let Some(message) = message else {
                    return Err("KGlobalAccel pressed stream ended".into());
                };
                let Some(action) = our_action(&message) else {
                    continue;
                };
                if action == MOVE_ACTION {
                    move_active_window_to_secondary(&connection).await;
                    continue;
                }
                if action == POWER_ACTION {
                    close_battery_osd(&mut battery_menu, &mut osd_pid, &mut generation);
                    match request_power(DaemonRequest::CyclePowerMode) {
                        Ok(status) => match power_osd_dir() {
                            Ok(dir) => {
                                if let Err(err) = write_power_marker(
                                    &dir,
                                    status.mode,
                                    status.raw_available,
                                ) {
                                    session_agent_log_warn(format!(
                                        "KDE power OSD marker failed: {err}"
                                    ));
                                    super::show_osd_feedback(
                                        "battery-good-symbolic",
                                        &format!("Power mode: {}", status.mode.label()),
                                    );
                                    continue;
                                }
                                menu_open = false;
                                hold_pending = false;
                                close_timer
                                    .as_mut()
                                    .reset(Instant::now() + DISABLED_TIMER);
                                if power_menu.is_none()
                                    || !osd_pid.is_some_and(process_alive)
                                {
                                    show_power_osd(
                                        &status,
                                        &dir,
                                        &mut generation,
                                        &mut osd_pid,
                                        &osd_tx,
                                    );
                                }
                                power_menu = Some(status.mode);
                            }
                            Err(err) => {
                                session_agent_log_warn(format!(
                                    "KDE power OSD directory failed: {err}"
                                ));
                                super::show_osd_feedback(
                                    "battery-good-symbolic",
                                    &format!("Power mode: {}", status.mode.label()),
                                );
                            }
                        },
                        Err(err) => {
                            session_agent_log_warn(format!(
                                "KDE power mode shortcut failed: {err}"
                            ));
                            super::show_osd_feedback(
                                "dialog-error-symbolic",
                                "Power mode unavailable",
                            );
                        }
                    }
                    continue;
                }
                if action == BATTERY_ACTION {
                    match request_power(DaemonRequest::GetPowerStatus) {
                        Ok(status) => match power_osd_dir() {
                            Ok(dir) => {
                                if let Err(err) = write_battery_marker(&dir, &status) {
                                    session_agent_log_warn(format!(
                                        "KDE battery OSD marker failed: {err}"
                                    ));
                                    continue;
                                }
                                if menu_open || hold_pending {
                                    menu_open = false;
                                    hold_pending = false;
                                    if let Some(pid) = osd_pid.take() {
                                        kde_osd::kill(pid);
                                    }
                                    generation += 1;
                                    close_timer
                                        .as_mut()
                                        .reset(Instant::now() + DISABLED_TIMER);
                                }
                                close_power_osd(
                                    &mut power_menu,
                                    &mut osd_pid,
                                    &mut generation,
                                );
                                if battery_menu.is_none()
                                    || !osd_pid.is_some_and(process_alive)
                                {
                                    show_battery_osd(
                                        &status,
                                        &dir,
                                        &mut generation,
                                        &mut osd_pid,
                                        &osd_tx,
                                    );
                                }
                                battery_menu = Some(status.battery_mode);
                            }
                            Err(err) => {
                                session_agent_log_warn(format!(
                                    "KDE battery OSD directory failed: {err}"
                                ));
                                super::show_osd_feedback(
                                    "battery-good-symbolic",
                                    &format!("Battery: {}", status.battery_mode.label()),
                                );
                            }
                        },
                        Err(err) => {
                            session_agent_log_warn(format!(
                                "KDE battery shortcut failed: {err}"
                            ));
                            super::show_osd_feedback(
                                "dialog-error-symbolic",
                                "Battery mode unavailable",
                            );
                        }
                    }
                    continue;
                }
                if action != ACTION || key_down {
                    continue;
                }
                key_down = true;
                close_power_osd(&mut power_menu, &mut osd_pid, &mut generation);
                close_battery_osd(&mut battery_menu, &mut osd_pid, &mut generation);
                if super::brightness_sync::keyboard_attached_from_runtime() {
                    super::show_osd_feedback(
                        "input-keyboard-symbolic",
                        "Detach keyboard to switch screens",
                    );
                    continue;
                }
                if menu_open {
                    // A new press while the chooser is still open moves the highlight.
                    selection = screen_cycle::next_osd_target(selection);
                    show_osd(
                        "chooser",
                        selection,
                        &mut generation,
                        &mut osd_pid,
                        &osd_tx,
                    );
                    close_timer
                        .as_mut()
                        .reset(Instant::now() + DISABLED_TIMER);
                } else if !hold_pending {
                    hold_pending = true;
                    hold_timer
                        .as_mut()
                        .reset(Instant::now() + HOLD_DELAY);
                }
            }
            message = released.next() => {
                let Some(message) = message else {
                    return Err("KGlobalAccel released stream ended".into());
                };
                if matches!(
                    our_action(&message).as_deref(),
                    Some(POWER_ACTION) | Some(BATTERY_ACTION)
                ) {
                    continue;
                }
                if our_action(&message).as_deref() != Some(ACTION) {
                    continue;
                }
                key_down = false;
                if hold_pending {
                    // Released before the hold delay: instant next step.
                    hold_pending = false;
                    hold_timer
                        .as_mut()
                        .reset(Instant::now() + DISABLED_TIMER);
                    apply_next_instant(&mut generation, &mut osd_pid, &osd_tx);
                } else if menu_open {
                    close_timer
                        .as_mut()
                        .reset(Instant::now() + UNHELD_CLOSE_DELAY);
                }
            }
            _ = &mut hold_timer, if hold_pending => {
                hold_pending = false;
                match screen_cycle::preview_next_three_state() {
                    Ok(target) => {
                        selection = target;
                        menu_open = true;
                        show_osd(
                            "chooser",
                            selection,
                            &mut generation,
                            &mut osd_pid,
                            &osd_tx,
                        );
                    }
                    Err(err) => session_agent_log_warn(format!(
                        "KDE Super+P preview failed: {err}"
                    )),
                }
            }
            _ = &mut close_timer, if menu_open && !key_down => {
                close_timer
                    .as_mut()
                    .reset(Instant::now() + DISABLED_TIMER);
                apply_selection(
                    selection,
                    &mut generation,
                    &mut menu_open,
                    &mut osd_pid,
                );
            }
            _ = power_refresh.tick(), if osd_pid.is_some_and(process_alive)
                && (power_menu.is_some() || battery_menu.is_some()) => {
                if let Ok(status) = request_power(DaemonRequest::GetPowerStatus) {
                    if let Ok(dir) = power_osd_dir() {
                        if power_menu.is_some() {
                            if let Err(err) = write_power_marker(
                                &dir,
                                status.mode,
                                status.raw_available,
                            ) {
                                session_agent_log_warn(format!(
                                    "KDE power OSD refresh failed: {err}"
                                ));
                            } else {
                                power_menu = Some(status.mode);
                            }
                        } else if battery_menu.is_some() {
                            if let Err(err) = write_battery_marker(&dir, &status) {
                                session_agent_log_warn(format!(
                                    "KDE battery OSD refresh failed: {err}"
                                ));
                            } else {
                                battery_menu = Some(status.battery_mode);
                            }
                        }
                    }
                }
            }
            result = osd_rx.recv() => {
                let Some((osd_generation, code)) = result else {
                    return Err("OSD result channel closed".into());
                };
                if osd_generation != generation {
                    continue;
                }
                osd_pid = None;
                if power_menu.take().is_some() {
                    if let Ok(dir) = power_osd_dir() {
                        clear_power_markers(&dir);
                    }
                    if let Some(mode) = code.and_then(PowerMode::from_osd_code) {
                        match request_power(DaemonRequest::SetPowerMode { mode }) {
                            Ok(status) => {
                                let label = format!("Power mode: {}", status.mode.label());
                                if kde_osd::show_toast(&label).is_err() {
                                    super::show_osd_feedback(
                                        "battery-good-symbolic",
                                        &label,
                                    );
                                }
                            }
                            Err(err) => {
                                session_agent_log_warn(format!(
                                    "KDE power mode selection failed: {err}"
                                ));
                                super::show_osd_feedback(
                                    "dialog-error-symbolic",
                                    "Power mode unavailable",
                                );
                            }
                        }
                    }
                    continue;
                }
                if battery_menu.take().is_some() {
                    if let Ok(dir) = power_osd_dir() {
                        clear_battery_markers(&dir);
                    }
                    if let Some(mode) = code.and_then(BatteryMode::from_osd_code) {
                        if let Err(err) =
                            request_power(DaemonRequest::SetBatteryMode { mode })
                        {
                            session_agent_log_warn(format!(
                                "KDE battery mode selection failed: {err}"
                            ));
                            super::show_osd_feedback(
                                "dialog-error-symbolic",
                                "Battery mode unavailable",
                            );
                        }
                    }
                    continue;
                }
                match code.and_then(ScreenTarget::from_osd_code) {
                    Some(target) => {
                        if let Err(err) = screen_cycle::select_three_state(target) {
                            session_agent_log_warn(format!(
                                "KDE Super+P OSD selection failed: {err}"
                            ));
                        }
                        menu_open = false;
                        hold_pending = false;
                        close_timer
                            .as_mut()
                            .reset(Instant::now() + DISABLED_TIMER);
                    }
                    None if menu_open => {
                        apply_selection(
                            selection,
                            &mut generation,
                            &mut menu_open,
                            &mut osd_pid,
                        );
                    }
                    None => {}
                }
            }
        }
    }
}

fn our_action(message: &zbus::Message) -> Option<String> {
    let Ok((component, action, _)) = message.body().deserialize::<(String, String, i64)>() else {
        return None;
    };
    (component == COMPONENT).then_some(action)
}

const MOVE_WINDOW_SCRIPT: &str =
    include_str!("../../../resources/zenbook-duo-move-window.js");

async fn move_active_window_to_secondary(connection: &zbus::Connection) {
    match screen_cycle::kde_secondary_screen_on() {
        Ok(true) => {}
        Ok(false) => {
            super::show_osd_feedback(
                "dialog-error-symbolic",
                "Cannot move window: second screen off",
            );
            return;
        }
        Err(err) => {
            session_agent_log_warn(format!("Could not check secondary screen: {err}"));
            super::show_osd_feedback(
                "dialog-error-symbolic",
                "Cannot move window: second screen off",
            );
            return;
        }
    }
    if let Err(err) = run_move_window_script(connection).await {
        session_agent_log_warn(format!("KDE F8 move window failed: {err}"));
        super::show_osd_feedback("dialog-error-symbolic", "Could not move window");
    }
}

async fn run_move_window_script(connection: &zbus::Connection) -> Result<(), String> {
    let runtime_dir = std::env::var("XDG_RUNTIME_DIR")
        .map_err(|_| "XDG_RUNTIME_DIR is not set".to_string())?;
    let script_path = std::path::Path::new(&runtime_dir)
        .join("zenbook-duo")
        .join("move-window.js");
    if let Some(parent) = script_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("create script dir: {e}"))?;
    }
    std::fs::write(&script_path, MOVE_WINDOW_SCRIPT)
        .map_err(|e| format!("write KWin script: {e}"))?;

    let scripting = zbus::Proxy::new(
        connection,
        "org.kde.KWin",
        "/Scripting",
        "org.kde.kwin.Scripting",
    )
    .await
    .map_err(|e| format!("KWin Scripting: {e}"))?;
    let plugin = "zenbook-duo-move-window";
    let _: Result<bool, zbus::Error> = scripting.call("unloadScript", &plugin.to_string()).await;
    let script = script_path.to_string_lossy().to_string();
    let _: i32 = scripting
        .call("loadScript", &(script, plugin.to_string()))
        .await
        .map_err(|e| format!("KWin loadScript: {e}"))?;
    let _: () = scripting
        .call("start", &())
        .await
        .map_err(|e| format!("KWin Scripting.start: {e}"))?;
    Ok(())
}

fn apply_next_instant(
    generation: &mut u64,
    osd_pid: &mut Option<u32>,
    osd_tx: &mpsc::UnboundedSender<(u64, Option<i32>)>,
) {
    let target = match screen_cycle::preview_next_three_state() {
        Ok(target) => target,
        Err(err) => {
            session_agent_log_warn(format!("KDE Super+P cycle failed: {err}"));
            return;
        }
    };
    if let Err(err) = screen_cycle::select_three_state(target) {
        session_agent_log_warn(format!("KDE Super+P cycle failed: {err}"));
        return;
    }
    show_osd("display", target, generation, osd_pid, osd_tx);
}

fn apply_selection(
    selection: ScreenTarget,
    generation: &mut u64,
    menu_open: &mut bool,
    osd_pid: &mut Option<u32>,
) {
    if let Err(err) = screen_cycle::select_three_state(selection) {
        session_agent_log_warn(format!("KDE Super+P selection failed: {err}"));
    }
    *menu_open = false;
    *generation += 1;
    if let Some(pid) = osd_pid.take() {
        kde_osd::kill(pid);
    }
}

fn process_alive(pid: u32) -> bool {
    std::path::Path::new(&format!("/proc/{pid}")).exists()
}

fn request_power(request: DaemonRequest) -> Result<PowerStatus, String> {
    match client::request(request)? {
        DaemonResponse::PowerStatus { status } => Ok(status),
        DaemonResponse::Error { message } => Err(message),
        other => Err(format!("unexpected daemon response: {other:?}")),
    }
}

fn power_osd_dir() -> Result<PathBuf, String> {
    let runtime_dir = std::env::var("XDG_RUNTIME_DIR")
        .map_err(|_| "XDG_RUNTIME_DIR is not set".to_string())?;
    let dir = PathBuf::from(runtime_dir).join(POWER_OSD_DIR_NAME);
    fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    Ok(dir)
}

fn marker_entries(dir: &Path, prefix: &str) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(prefix))
        })
        .collect()
}

fn power_marker_entries(dir: &Path) -> Vec<PathBuf> {
    marker_entries(dir, "power-")
}

fn battery_marker_entries(dir: &Path) -> Vec<PathBuf> {
    marker_entries(dir, "battery-")
}

/// Atomically rename the single marker so the live QML OSD sees a new state
/// without being restarted (and without a transient empty directory).
fn write_marker(dir: &Path, prefix: &str, name: String) -> Result<(), String> {
    let target = dir.join(name);
    let mut entries = marker_entries(dir, prefix);
    if entries.len() == 1 && entries[0] == target {
        return Ok(());
    }
    if let Some(old) = entries.first() {
        if fs::rename(old, &target).is_err() {
            fs::write(&target, b"").map_err(|e| format!("write {}: {e}", target.display()))?;
            let _ = fs::remove_file(old);
        }
        entries.remove(0);
        for extra in entries {
            let _ = fs::remove_file(extra);
        }
    } else {
        fs::write(&target, b"").map_err(|e| format!("write {}: {e}", target.display()))?;
    }
    Ok(())
}

fn write_power_marker(dir: &Path, mode: PowerMode, raw_available: bool) -> Result<(), String> {
    write_marker(
        dir,
        "power-",
        format!(
            "power-{}-{}",
            mode.osd_arg(),
            if raw_available { 1 } else { 0 }
        ),
    )
}

fn write_battery_marker(dir: &Path, status: &PowerStatus) -> Result<(), String> {
    write_marker(
        dir,
        "battery-",
        format!(
            "battery-{}-{}-{}-{}-{}",
            status.battery_mode.osd_arg(),
            status.battery_charge_limit,
            status.battery_charge_low,
            status.battery_charge_hold,
            status.battery_percent.unwrap_or(status.battery_charge_hold)
        ),
    )
}

fn clear_power_markers(dir: &Path) {
    for path in power_marker_entries(dir) {
        let _ = fs::remove_file(path);
    }
}

fn clear_battery_markers(dir: &Path) {
    for path in battery_marker_entries(dir) {
        let _ = fs::remove_file(path);
    }
}

fn close_battery_osd(
    battery_menu: &mut Option<BatteryMode>,
    osd_pid: &mut Option<u32>,
    generation: &mut u64,
) {
    if battery_menu.take().is_none() {
        return;
    }
    if let Ok(dir) = power_osd_dir() {
        clear_battery_markers(&dir);
    }
    if let Some(pid) = osd_pid.take() {
        kde_osd::kill(pid);
    }
    *generation += 1;
}

fn show_battery_osd(
    status: &PowerStatus,
    dir: &Path,
    generation: &mut u64,
    osd_pid: &mut Option<u32>,
    osd_tx: &mpsc::UnboundedSender<(u64, Option<i32>)>,
) {
    *generation += 1;
    if let Some(pid) = osd_pid.take() {
        kde_osd::kill(pid);
    }
    let value = format!(
        "{}|{}|{}|{}|{}|{}",
        status.battery_mode.osd_arg(),
        status.battery_charge_limit,
        status.battery_charge_low,
        status.battery_charge_hold,
        status.battery_percent.unwrap_or(status.battery_charge_hold),
        dir.display()
    );
    match kde_osd::spawn_battery_osd(&value, *generation, osd_tx.clone()) {
        Ok(pid) => *osd_pid = Some(pid),
        Err(err) => {
            session_agent_log_warn(format!("KDE battery OSD unavailable: {err}"));
            clear_battery_markers(dir);
            super::show_osd_feedback(
                "battery-good-symbolic",
                &format!("Battery: {}", status.battery_mode.label()),
            );
        }
    }
}

fn close_power_osd(
    power_menu: &mut Option<PowerMode>,
    osd_pid: &mut Option<u32>,
    generation: &mut u64,
) {
    if power_menu.take().is_none() {
        return;
    }
    if let Ok(dir) = power_osd_dir() {
        clear_power_markers(&dir);
    }
    if let Some(pid) = osd_pid.take() {
        kde_osd::kill(pid);
    }
    *generation += 1;
}

fn show_power_osd(
    status: &PowerStatus,
    dir: &Path,
    generation: &mut u64,
    osd_pid: &mut Option<u32>,
    osd_tx: &mpsc::UnboundedSender<(u64, Option<i32>)>,
) {
    *generation += 1;
    if let Some(pid) = osd_pid.take() {
        kde_osd::kill(pid);
    }
    let value = format!(
        "{}|{}|{}",
        status.mode.osd_arg(),
        if status.raw_available { 1 } else { 0 },
        dir.display()
    );
    match kde_osd::spawn_power_osd(&value, *generation, osd_tx.clone()) {
        Ok(pid) => *osd_pid = Some(pid),
        Err(err) => {
            session_agent_log_warn(format!("KDE power OSD unavailable: {err}"));
            clear_power_markers(dir);
            super::show_osd_feedback(
                "battery-good-symbolic",
                &format!("Power mode: {}", status.mode.label()),
            );
        }
    }
}

fn show_osd(
    mode: &str,
    target: ScreenTarget,
    generation: &mut u64,
    osd_pid: &mut Option<u32>,
    osd_tx: &mpsc::UnboundedSender<(u64, Option<i32>)>,
) {
    *generation += 1;
    if let Some(pid) = osd_pid.take() {
        kde_osd::kill(pid);
    }
    match kde_osd::spawn_display_osd(mode, target.osd_arg(), *generation, osd_tx.clone()) {
        Ok(pid) => *osd_pid = Some(pid),
        Err(err) => {
            session_agent_log_warn(format!("KDE screen OSD unavailable: {err}"));
            super::show_osd_feedback("video-display-symbolic", target.label());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn power_marker_updates_in_place_and_clears() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "zenbook-power-osd-test-{}-{unique}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();

        write_power_marker(&dir, PowerMode::Equilibrated, false).unwrap();
        let first = power_marker_entries(&dir);
        assert_eq!(first.len(), 1);
        assert_eq!(
            first[0].file_name().unwrap().to_str().unwrap(),
            "power-equilibrated-0"
        );

        write_power_marker(&dir, PowerMode::Supremacy, true).unwrap();
        let second = power_marker_entries(&dir);
        assert_eq!(second.len(), 1);
        assert_eq!(
            second[0].file_name().unwrap().to_str().unwrap(),
            "power-supremacy-1"
        );

        clear_power_markers(&dir);
        assert!(power_marker_entries(&dir).is_empty());

        write_marker(&dir, "battery-", "battery-ac_only-80-75-80-80".into()).unwrap();
        write_marker(&dir, "battery-", "battery-long_session-75-75-80-75".into()).unwrap();
        let battery = battery_marker_entries(&dir);
        assert_eq!(battery.len(), 1);
        assert_eq!(
            battery[0].file_name().unwrap().to_str().unwrap(),
            "battery-long_session-75-75-80-75"
        );
        clear_battery_markers(&dir);
        assert!(battery_marker_entries(&dir).is_empty());

        let status = PowerStatus {
            mode: PowerMode::Eco,
            raw_available: false,
            ac_online: true,
            battery_percent: Some(77),
            battery_mode: BatteryMode::Normal,
            battery_charge_low: 75,
            battery_charge_hold: 76,
            battery_charge_limit: 100,
            pl1_uw: 8_000_000,
            pl2_uw: 22_000_000,
        };
        write_battery_marker(&dir, &status).unwrap();
        let battery = battery_marker_entries(&dir);
        assert_eq!(battery.len(), 1);
        assert_eq!(
            battery[0].file_name().unwrap().to_str().unwrap(),
            "battery-normal-100-75-76-77"
        );
        clear_battery_markers(&dir);
        let _ = fs::remove_dir_all(&dir);
    }
}
