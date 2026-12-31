use serde::{Deserialize, Serialize};

use super::power::{
    BatteryMode, PowerMode, DEFAULT_BATTERY_CHARGE_HOLD, DEFAULT_BATTERY_CHARGE_LOW,
};
use super::DisplayLayout;

pub const DEFAULT_BACKLIGHT_LEVEL: u8 = 0;
/// 5/3: the Duo panels at 1728x1080 logical pixels. See
/// `features::display_layout::scale` for why the scale must be a clean preset.
pub const DEFAULT_SCALE_FACTOR: f64 = 5.0 / 3.0;
pub const DEFAULT_USB_MEDIA_REMAP_ENABLED: bool = true;
pub const DEFAULT_START_ON_BOOT_MINIMIZED: bool = false;
pub const DEFAULT_INVERT_SENSOR_ROTATION: bool = false;
pub const DEFAULT_SETUP_COMPLETED: bool = false;
pub const DEFAULT_DOCK_NOTIFICATIONS: bool = true;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DuoSettings {
    #[serde(default = "default_backlight")]
    pub default_backlight: u8,
    #[serde(default = "default_scale")]
    pub default_scale: f64,
    #[serde(default)]
    pub auto_dual_screen: bool,
    #[serde(default)]
    pub sync_brightness: bool,
    #[serde(default)]
    pub theme: ThemePreference,
    /// Colours used when `theme` is `custom`, shared by the UI and the OSD.
    #[serde(default)]
    pub custom_theme: Option<CustomTheme>,
    #[serde(default = "default_usb_media_remap_enabled")]
    pub usb_media_remap_enabled: bool,
    #[serde(default = "default_start_on_boot_minimized")]
    pub start_on_boot_minimized: bool,
    #[serde(default = "default_invert_sensor_rotation")]
    pub invert_sensor_rotation: bool,
    #[serde(default)]
    pub setup_completed: bool,
    #[serde(default)]
    pub touchscreen_disabled: Vec<String>,
    #[serde(default)]
    pub saved_display_layout: Option<DisplayLayout>,
    /// Turn the keyboard backlight off after this many seconds without input
    /// (keys, touchpad, mouse, touch); 0 keeps it on.
    #[serde(default)]
    pub keyboard_backlight_idle_secs: u32,
    /// What the top-row keys do in place of their ASUS function ("F1"-"F12").
    #[serde(default)]
    pub key_overrides: crate::runtime::key_overrides::KeyOverrides,
    /// Show a pop-up/notification when the keyboard is attached or detached.
    #[serde(default = "default_dock_notifications")]
    pub dock_notifications: bool,
    /// Light the mic-mute LED while the microphone is on instead of muted.
    #[serde(default)]
    pub invert_mic_led: bool,
    /// Hide the Zenbook Duo Control tray icon.
    #[serde(default)]
    pub hide_tray_icon: bool,
    /// Active custom power mode (Shift+Super+P).
    #[serde(default)]
    pub power_mode: PowerMode,
    /// Long-session charge threshold (Shift+Super+B battery modes).
    #[serde(default = "default_battery_charge_low")]
    pub battery_charge_low: u8,
    /// Three-state battery policy (Normal / AC only / Long session).
    #[serde(default)]
    pub battery_charge_mode: BatteryMode,
    /// Threshold captured when AC-only mode was selected.
    #[serde(default = "default_battery_charge_hold")]
    pub battery_charge_hold: u8,
    /// Legacy pre-battery-mode toggle; read for migration only.
    #[serde(default, skip_serializing)]
    pub battery_charge_limited: bool,
}

impl Default for DuoSettings {
    fn default() -> Self {
        Self {
            default_backlight: default_backlight(),
            default_scale: default_scale(),
            auto_dual_screen: true,
            sync_brightness: true,
            theme: ThemePreference::System,
            custom_theme: None,
            usb_media_remap_enabled: default_usb_media_remap_enabled(),
            start_on_boot_minimized: default_start_on_boot_minimized(),
            invert_sensor_rotation: default_invert_sensor_rotation(),
            setup_completed: DEFAULT_SETUP_COMPLETED,
            touchscreen_disabled: Vec::new(),
            saved_display_layout: None,
            keyboard_backlight_idle_secs: 0,
            key_overrides: Default::default(),
            dock_notifications: DEFAULT_DOCK_NOTIFICATIONS,
            invert_mic_led: false,
            hide_tray_icon: false,
            power_mode: PowerMode::default(),
            battery_charge_low: default_battery_charge_low(),
            battery_charge_mode: BatteryMode::default(),
            battery_charge_hold: default_battery_charge_hold(),
            battery_charge_limited: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum ThemePreference {
    #[default]
    System,
    Light,
    Dark,
    Custom,
}

/// Custom UI/OSD colours, as CSS hex colours.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CustomTheme {
    #[serde(default = "custom_dark_background")]
    pub background: String,
    #[serde(default = "custom_dark_surface")]
    pub surface: String,
    #[serde(default = "custom_dark_foreground")]
    pub foreground: String,
    #[serde(default = "custom_dark_muted")]
    pub muted: String,
    #[serde(default = "custom_dark_accent")]
    pub accent: String,
    #[serde(default = "custom_dark_on_accent")]
    pub on_accent: String,
    #[serde(default = "custom_dark_border")]
    pub border: String,
    #[serde(default = "custom_dark_danger")]
    pub danger: String,
    #[serde(default = "custom_dark_success")]
    pub success: String,
}

impl Default for CustomTheme {
    fn default() -> Self {
        Self {
            background: custom_dark_background(),
            surface: custom_dark_surface(),
            foreground: custom_dark_foreground(),
            muted: custom_dark_muted(),
            accent: custom_dark_accent(),
            on_accent: custom_dark_on_accent(),
            border: custom_dark_border(),
            danger: custom_dark_danger(),
            success: custom_dark_success(),
        }
    }
}

impl CustomTheme {
    /// Light defaults mirroring the Control Panel's built-in light theme.
    pub fn light() -> Self {
        Self {
            background: "#fafafa".into(),
            surface: "#ffffff".into(),
            foreground: "#2e2f3a".into(),
            muted: "#7a7c8f".into(),
            accent: "#179287".into(),
            on_accent: "#ffffff".into(),
            border: "#e1e2ea".into(),
            danger: "#d94a4a".into(),
            success: "#2e9d57".into(),
        }
    }
}

fn custom_dark_background() -> String {
    "#171821".into()
}
fn custom_dark_surface() -> String {
    "#242531".into()
}
fn custom_dark_foreground() -> String {
    "#ececf3".into()
}
fn custom_dark_muted() -> String {
    "#9b9caa".into()
}
fn custom_dark_accent() -> String {
    "#5fd4c8".into()
}
fn custom_dark_on_accent() -> String {
    "#10201e".into()
}
fn custom_dark_border() -> String {
    "#383a4a".into()
}
fn custom_dark_danger() -> String {
    "#f27474".into()
}
fn custom_dark_success() -> String {
    "#6fce8f".into()
}

fn default_backlight() -> u8 {
    DEFAULT_BACKLIGHT_LEVEL
}

fn default_scale() -> f64 {
    DEFAULT_SCALE_FACTOR
}

fn default_usb_media_remap_enabled() -> bool {
    DEFAULT_USB_MEDIA_REMAP_ENABLED
}

fn default_start_on_boot_minimized() -> bool {
    DEFAULT_START_ON_BOOT_MINIMIZED
}

fn default_invert_sensor_rotation() -> bool {
    DEFAULT_INVERT_SENSOR_ROTATION
}

fn default_dock_notifications() -> bool {
    DEFAULT_DOCK_NOTIFICATIONS
}

fn default_battery_charge_low() -> u8 {
    DEFAULT_BATTERY_CHARGE_LOW
}

fn default_battery_charge_hold() -> u8 {
    DEFAULT_BATTERY_CHARGE_HOLD
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_installer_and_frontend_contract() {
        let settings = DuoSettings::default();

        assert_eq!(settings.default_backlight, DEFAULT_BACKLIGHT_LEVEL);
        assert_eq!(settings.default_scale, DEFAULT_SCALE_FACTOR);
        assert_eq!(
            settings.usb_media_remap_enabled,
            DEFAULT_USB_MEDIA_REMAP_ENABLED
        );
        assert_eq!(
            settings.start_on_boot_minimized,
            DEFAULT_START_ON_BOOT_MINIMIZED
        );
        assert_eq!(
            settings.invert_sensor_rotation,
            DEFAULT_INVERT_SENSOR_ROTATION
        );
        assert_eq!(settings.setup_completed, DEFAULT_SETUP_COMPLETED);
        assert!(settings.auto_dual_screen);
        assert!(settings.sync_brightness);
        assert_eq!(settings.theme, ThemePreference::System);
        assert_eq!(settings.custom_theme, None);
        assert_eq!(settings.dock_notifications, DEFAULT_DOCK_NOTIFICATIONS);
        assert!(!settings.invert_mic_led);
        assert!(!settings.hide_tray_icon);
        assert_eq!(settings.power_mode, PowerMode::Equilibrated);
        assert_eq!(settings.battery_charge_low, DEFAULT_BATTERY_CHARGE_LOW);
        assert_eq!(settings.battery_charge_mode, BatteryMode::Normal);
        assert_eq!(settings.battery_charge_hold, DEFAULT_BATTERY_CHARGE_HOLD);
    }

    #[test]
    fn settings_saved_before_power_fields_use_safe_defaults() {
        let settings: DuoSettings = serde_json::from_str("{}").expect("empty settings");
        assert_eq!(settings.power_mode, PowerMode::Equilibrated);
        assert_eq!(settings.battery_charge_low, 75);
        assert_eq!(settings.battery_charge_mode, BatteryMode::Normal);
        assert_eq!(settings.battery_charge_hold, 80);
        assert!(!settings.battery_charge_limited);
    }

    #[test]
    fn legacy_battery_limit_toggle_migrates_to_long_session() {
        let settings: DuoSettings = serde_json::from_str(
            r#"{"batteryChargeLow":75,"batteryChargeLimited":true}"#,
        )
        .expect("legacy settings");
        assert!(settings.battery_charge_limited);
        assert_eq!(settings.battery_charge_low, 75);
    }

    #[test]
    fn settings_saved_before_dock_notifications_keep_them_on() {
        let settings: DuoSettings = serde_json::from_str("{}").expect("empty settings");
        assert!(settings.dock_notifications);
    }
}
