import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import type {
  DuoStatus,
  DuoSettings,
  ThemePreference,
  DisplayLayout,
  Orientation,
  Profile,
  HardwareEvent,
  EvdevDevice,
  EvdevEvent,
  EvdevEventMulti,
  HidDevice,
  ReportDescriptor,
  HidrawCapture,
  UsbMediaRemapStatus,
  TouchscreenDevice,
  VersionInfo,
} from "@/types/duo";

// Status
export const getStatus = () => invoke<DuoStatus>("get_status");

// Backlight
export const getBacklight = () => invoke<number>("get_backlight");
export const setBacklight = (level: number) =>
  invoke<void>("set_backlight", { level });
export const getPanelBrightness = () =>
  invoke<{ panel: "top" | "bottom"; percent: number }[]>("get_panel_brightness");
export const setPanelBrightness = (panel: "top" | "bottom" | "both", percent: number) =>
  invoke<void>("set_panel_brightness", { panel, percent });

// Keyboard
export const setFnLock = (locked: boolean) =>
  invoke<void>("set_fn_lock", { locked });
export const openKeyboardShortcuts = () =>
  invoke<void>("open_keyboard_shortcuts");

// Display
export const getMonitorNames = () =>
  invoke<Record<string, string>>("get_monitor_names");
export const getDisplayLayout = () =>
  invoke<DisplayLayout>("get_display_layout");
export const applyDisplayLayout = (layout: DisplayLayout) =>
  invoke<void>("apply_display_layout", { layout });
export const setOrientation = (orientation: Orientation) =>
  invoke<void>("set_orientation", { orientation });

// Service
export const isServiceActive = () => invoke<boolean>("is_service_active");
export const getVersionInfo = () => invoke<VersionInfo>("get_version_info");
export const restartService = () => invoke<void>("restart_service");

// Settings
export const loadSettings = () => invoke<DuoSettings>("load_settings");
export const saveSettings = (settings: DuoSettings) =>
  invoke<void>("save_settings", { settings });
export const getSystemTheme = () => invoke<ThemePreference | null>("get_system_theme");
export const notifyUiReady = () => invoke<void>("ui_ready");
export const updateSettings = async (
  updater: (settings: DuoSettings) => DuoSettings | void | Promise<DuoSettings | void>,
) => {
  const current = await loadSettings();
  const next = (await updater(current)) ?? current;
  await saveSettings(next);
  return next;
};
export const saveTouchscreenPreference = (connector: string, enabled: boolean) =>
  updateSettings((settings) => {
    const disabled = settings.touchscreenDisabled ?? [];
    return {
      ...settings,
      touchscreenDisabled: enabled
        ? disabled.filter((item) => item !== connector)
        : [...disabled.filter((item) => item !== connector), connector],
    };
  });
export const saveDisplayLayoutPreference = (layout: DisplayLayout) =>
  updateSettings((settings) => ({ ...settings, savedDisplayLayout: layout }));

// Logs
export const readLog = (lines: number) =>
  invoke<string[]>("read_log", { lines });
export const clearLog = () => invoke<void>("clear_log");

// Profiles
export const listProfiles = () => invoke<Profile[]>("list_profiles");
export const saveProfile = (profile: Profile) =>
  invoke<void>("save_profile", { profile });
export const saveCurrentProfile = (name: string, backlightLevel: number) =>
  invoke<Profile>("save_current_profile", { name, backlightLevel });
export const deleteProfile = (id: string) =>
  invoke<void>("delete_profile", { id });
export const activateProfile = (id: string) =>
  invoke<void>("activate_profile", { id });

// Events
export const getRecentEvents = (count: number) =>
  invoke<HardwareEvent[]>("get_recent_events", { count });

// Diagnostics
export const diagListEvdev = () => invoke<EvdevDevice[]>("diag_list_evdev");
export const diagCaptureEvdev = (eventPath: string, seconds: number) =>
  invoke<EvdevEvent[]>("diag_capture_evdev", { eventPath, seconds });
export const diagCaptureEvdevMulti = (eventPaths: string[], seconds: number) =>
  invoke<EvdevEventMulti[]>("diag_capture_evdev_multi", { eventPaths, seconds });
export const diagListHid = (vid: string, pid: string) =>
  invoke<HidDevice[]>("diag_list_hid", { vid, pid });
export const diagReadReportDescriptor = (hidDeviceId: string) =>
  invoke<ReportDescriptor>("diag_read_report_descriptor", { hidDeviceId });
export const diagCaptureHidrawPkexec = (hidrawPath: string, seconds: number) =>
  invoke<HidrawCapture>("diag_capture_hidraw_pkexec", { hidrawPath, seconds });

// Touchscreen
export const listTouchscreens = () =>
  invoke<TouchscreenDevice[]>("list_touchscreens");
export const setTouchscreenEnabled = (connector: string, enabled: boolean) =>
  invoke<void>("set_touchscreen_enabled", { connector, enabled });

// USB media remap
export const usbMediaRemapStatus = () =>
  invoke<UsbMediaRemapStatus>("usb_media_remap_status");
export const usbMediaRemapStart = () => invoke<void>("usb_media_remap_start");
export const usbMediaRemapStop = () => invoke<void>("usb_media_remap_stop");
export const usbMediaRemapTogglePause = () =>
  invoke<void>("usb_media_remap_toggle_pause");

// Tauri event listeners
export const onStatusChanged = (cb: () => void): Promise<UnlistenFn> =>
  listen("duo://status-changed", cb);

export const onLogUpdated = (cb: () => void): Promise<UnlistenFn> =>
  listen("duo://log-updated", cb);

export const onKeyboardChanged = (cb: () => void): Promise<UnlistenFn> =>
  listen("duo://keyboard-changed", cb);

export const onHardwareEvent = (cb: () => void): Promise<UnlistenFn> =>
  listen("duo://hardware-event", cb);

export const statusApi = {
  getStatus,
  getVersionInfo,
  onStatusChanged,
  onKeyboardChanged,
};

export const settingsApi = {
  loadSettings,
  saveSettings,
  getSystemTheme,
  updateSettings,
};

export const displayApi = {
  getMonitorNames,
  getDisplayLayout,
  applyDisplayLayout,
  setOrientation,
  saveDisplayLayoutPreference,
};

export const diagnosticsApi = {
  diagListEvdev,
  diagCaptureEvdev,
  diagCaptureEvdevMulti,
  diagListHid,
  diagReadReportDescriptor,
  diagCaptureHidrawPkexec,
};

export const eventsApi = {
  getRecentEvents,
  onHardwareEvent,
};

export const logsApi = {
  readLog,
  clearLog,
  onLogUpdated,
};

export const profilesApi = {
  listProfiles,
  saveProfile,
  saveCurrentProfile,
  deleteProfile,
  activateProfile,
};

export const controlsApi = {
  getBacklight,
  setBacklight,
  getPanelBrightness,
  setPanelBrightness,
  setFnLock,
  openKeyboardShortcuts,
  isServiceActive,
  restartService,
  listTouchscreens,
  setTouchscreenEnabled,
  saveTouchscreenPreference,
  usbMediaRemapStatus,
  usbMediaRemapStart,
  usbMediaRemapStop,
  usbMediaRemapTogglePause,
};
