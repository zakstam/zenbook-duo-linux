use serde::{Deserialize, Serialize};

use crate::commands::usb_media_remap::UsbMediaRemapStatus;
use crate::models::{
    BatteryMode, DaemonVersionInfo, DisplayLayout, DuoSettings, DuoStatus, HardwareEvent,
    Orientation, PowerMode, PowerStatus,
};

pub const PROTOCOL_VERSION: u32 = 1;

/// The daemon's answer when no session agent is connected to a desktop. The
/// daemon is a system service with no desktop of its own, so a client running
/// in the desktop reads the layout itself when it sees this.
pub const SESSION_AGENT_NOT_CONNECTED: &str =
    "The Zenbook Duo session agent is not connected to your desktop yet";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Envelope<T> {
    pub protocol_version: u32,
    pub payload: T,
}

impl<T> Envelope<T> {
    pub fn new(payload: T) -> Self {
        Self {
            protocol_version: PROTOCOL_VERSION,
            payload,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DaemonRequest {
    Ping,
    HandleLifecycle {
        phase: LifecyclePhase,
    },
    GetStatus,
    GetVersion,
    GetDisplayLayout,
    GetSettings,
    SaveSettings {
        settings: DuoSettings,
    },
    GetPowerStatus,
    CyclePowerMode,
    SetPowerMode {
        mode: PowerMode,
    },
    CycleBatteryMode,
    SetBatteryMode {
        mode: BatteryMode,
    },
    SetBacklight {
        level: u8,
    },
    SetOrientation {
        orientation: Orientation,
    },
    ApplyDisplayLayout {
        layout: DisplayLayout,
    },
    UsbMediaRemapStatus,
    UsbMediaRemapStart,
    UsbMediaRemapStop,
    UsbMediaRemapTogglePause,
    RestartService,
    RegisterSessionAgent {
        session_id: String,
        backend: SessionBackend,
        socket_path: String,
    },
    AppendLog {
        line: String,
    },
    TailLogs {
        lines: usize,
    },
    ClearLogs,
    GetRecentEvents {
        limit: usize,
    },
    ListTouchscreens,
    SetTouchscreenEnabled {
        connector: String,
        enabled: bool,
    },
    /// The ASUS key (F12): turn all touchscreens on or off.
    ToggleTouchscreens,
    /// The lower-screen key: toggle the secondary internal screen.
    ToggleSecondaryScreen,
    /// Fn lock, shared by the USB remap helper and the Bluetooth hotkey
    /// watcher, which pick up a change within a second.
    SetFnLock {
        locked: bool,
    },
    /// From the session agent: the default microphone was muted or unmuted;
    /// the LED on the mic-mute key follows.
    SetMicMute {
        muted: bool,
    },
    /// Mic key + Up/Down, from the keyboard watchers: the session agent
    /// changes the microphone volume.
    StepMicVolume {
        up: bool,
    },
    /// From the session agent: no input for the backlight sleep time (idle),
    /// or input again; the keyboard backlight goes off or back to its level.
    SetBacklightIdle {
        idle: bool,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DaemonResponse {
    Pong,
    Ack,
    Status {
        status: DuoStatus,
    },
    Version {
        version: DaemonVersionInfo,
    },
    DisplayLayout {
        layout: DisplayLayout,
    },
    Settings {
        settings: DuoSettings,
    },
    PowerStatus {
        status: PowerStatus,
    },
    UsbMediaRemapStatus {
        status: UsbMediaRemapStatus,
    },
    Logs {
        lines: Vec<String>,
    },
    Events {
        events: Vec<HardwareEvent>,
    },
    Touchscreens {
        devices: Vec<crate::hardware::touchscreen::TouchscreenDevice>,
    },
    Error {
        message: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LifecyclePhase {
    Pre,
    Post,
    Hibernate,
    Thaw,
    Boot,
    Shutdown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DaemonEvent {
    StatusChanged {
        status: DuoStatus,
    },
    HardwareEvent {
        event: HardwareEvent,
    },
    SessionAgentChanged {
        connected: bool,
        backend: Option<SessionBackend>,
    },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SessionBackend {
    Gnome,
    Kde,
    Hyprland,
    Niri,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionCommand {
    GetDisplayLayout,
    SetDockMode {
        attached: bool,
        scale: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        layout: Option<DisplayLayout>,
    },
    ApplyDisplayLayout {
        layout: DisplayLayout,
    },
    SetOrientation {
        orientation: Orientation,
    },
    /// Detached onto a saved layout: turn the screens the way the Duo is held
    /// (rotation is ignored while docked, so it may have turned meanwhile).
    RotateToHeld,
    ShowNotification {
        title: String,
        message: String,
        urgent: bool,
    },
    OpenEmojiPicker,
    ToggleSecondaryScreen {
        scale: f64,
    },
    ShowTouchToast {
        enabled: bool,
    },
    /// A floating power/battery-limit message shown by the session agent.
    ShowPowerToast {
        label: String,
    },
    /// Mic key + Up/Down: one step of the microphone volume.
    StepMicVolume {
        up: bool,
    },
    /// The detached keyboard's battery is low: a pop-up and a notification.
    KeyboardBatteryWarning {
        level: u8,
        critical: bool,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionResponse {
    Ack,
    DisplayLayout { layout: DisplayLayout },
    Error { message: String },
}
