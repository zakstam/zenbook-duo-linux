use serde::{Deserialize, Serialize};

pub const DEFAULT_BATTERY_CHARGE_LOW: u8 = 75;
pub const DEFAULT_BATTERY_CHARGE_HOLD: u8 = 80;
pub const MIN_BATTERY_CHARGE_LOW: u8 = 70;
pub const MAX_BATTERY_CHARGE_LOW: u8 = 95;
pub const MIN_BATTERY_CHARGE_HOLD: u8 = 20;
pub const MAX_BATTERY_CHARGE_HOLD: u8 = 100;

/// Entering RAW requires AC and at least this charge. Once RAW is active it is
/// allowed to run down to `RAW_EXIT_MIN_BATTERY`, then falls back to Supremacy.
/// The normal charge-limit toggle still controls charging; RAW does not lower
/// the threshold below the current charge, because ASUS firmware then runs the
/// machine from the battery down to that threshold.
pub const RAW_ENTER_MIN_BATTERY: u8 = 40;
pub const RAW_EXIT_MIN_BATTERY: u8 = 30;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum PowerMode {
    Eco,
    #[default]
    Equilibrated,
    Supremacy,
    Raw,
}

impl PowerMode {
    pub const ALL: [PowerMode; 4] = [
        PowerMode::Eco,
        PowerMode::Equilibrated,
        PowerMode::Supremacy,
        PowerMode::Raw,
    ];

    pub fn label(self) -> &'static str {
        match self {
            PowerMode::Eco => "Eco",
            PowerMode::Equilibrated => "Equilibrated",
            PowerMode::Supremacy => "Supremacy",
            PowerMode::Raw => "RAW",
        }
    }

    pub fn osd_arg(self) -> &'static str {
        match self {
            PowerMode::Eco => "eco",
            PowerMode::Equilibrated => "equilibrated",
            PowerMode::Supremacy => "supremacy",
            PowerMode::Raw => "raw",
        }
    }

    pub fn from_osd_code(code: i32) -> Option<Self> {
        match code {
            1 => Some(PowerMode::Eco),
            2 => Some(PowerMode::Equilibrated),
            3 => Some(PowerMode::Supremacy),
            4 => Some(PowerMode::Raw),
            _ => None,
        }
    }
}

/// Three-state battery policy behind Shift+Super+B.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum BatteryMode {
    /// Charge up to 100%.
    #[default]
    Normal,
    /// Hold the charge threshold at the current battery percentage: no charging
    /// and (on this EC) no discharge while the battery stays at the threshold.
    AcOnly,
    /// Long AC session: use the configurable low limit (default 75%).
    LongSession,
}

impl BatteryMode {
    pub const ALL: [BatteryMode; 3] = [
        BatteryMode::Normal,
        BatteryMode::AcOnly,
        BatteryMode::LongSession,
    ];

    pub fn label(self) -> &'static str {
        match self {
            BatteryMode::Normal => "Normal",
            BatteryMode::AcOnly => "AC only",
            BatteryMode::LongSession => "Long session",
        }
    }

    pub fn osd_arg(self) -> &'static str {
        match self {
            BatteryMode::Normal => "normal",
            BatteryMode::AcOnly => "ac_only",
            BatteryMode::LongSession => "long_session",
        }
    }

    pub fn from_osd_code(code: i32) -> Option<Self> {
        match code {
            1 => Some(BatteryMode::Normal),
            2 => Some(BatteryMode::AcOnly),
            3 => Some(BatteryMode::LongSession),
            _ => None,
        }
    }
}

/// A snapshot returned to the session agent (OSD) and the Control Panel.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PowerStatus {
    pub mode: PowerMode,
    /// Whether RAW can be selected (or is already active) right now.
    pub raw_available: bool,
    pub ac_online: bool,
    pub battery_percent: Option<u8>,
    pub battery_mode: BatteryMode,
    pub battery_charge_low: u8,
    /// Threshold captured when AC-only mode was selected.
    pub battery_charge_hold: u8,
    /// Effective charge threshold currently written to sysfs.
    pub battery_charge_limit: u8,
    pub pl1_uw: u32,
    pub pl2_uw: u32,
}

pub fn clamp_battery_charge_low(value: u8) -> u8 {
    value.clamp(MIN_BATTERY_CHARGE_LOW, MAX_BATTERY_CHARGE_LOW)
}

pub fn clamp_battery_charge_hold(value: u8) -> u8 {
    value.clamp(MIN_BATTERY_CHARGE_HOLD, MAX_BATTERY_CHARGE_HOLD)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn power_mode_serde_uses_stable_names() {
        assert_eq!(
            serde_json::to_string(&PowerMode::Equilibrated).unwrap(),
            "\"equilibrated\""
        );
        assert_eq!(
            serde_json::from_str::<PowerMode>("\"raw\"").unwrap(),
            PowerMode::Raw
        );
    }

    #[test]
    fn battery_low_limit_is_clamped_to_supported_range() {
        assert_eq!(clamp_battery_charge_low(50), 70);
        assert_eq!(clamp_battery_charge_low(75), 75);
        assert_eq!(clamp_battery_charge_low(100), 95);
        assert_eq!(clamp_battery_charge_hold(10), 20);
        assert_eq!(clamp_battery_charge_hold(80), 80);
        assert_eq!(clamp_battery_charge_hold(120), 100);
    }

    #[test]
    fn battery_mode_serde_and_osd_codes_are_stable() {
        assert_eq!(
            serde_json::to_string(&BatteryMode::AcOnly).unwrap(),
            "\"ac_only\""
        );
        assert_eq!(
            serde_json::from_str::<BatteryMode>("\"long_session\"").unwrap(),
            BatteryMode::LongSession
        );
        assert_eq!(BatteryMode::from_osd_code(1), Some(BatteryMode::Normal));
        assert_eq!(BatteryMode::from_osd_code(2), Some(BatteryMode::AcOnly));
        assert_eq!(BatteryMode::from_osd_code(3), Some(BatteryMode::LongSession));
        assert_eq!(BatteryMode::from_osd_code(0), None);
    }
}
