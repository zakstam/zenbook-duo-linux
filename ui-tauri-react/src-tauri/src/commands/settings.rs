use std::env;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::ipc::protocol::{DaemonRequest, DaemonResponse};
use crate::models::{
    clamp_battery_charge_hold, clamp_battery_charge_low, BatteryMode, DuoSettings,
};
use crate::runtime::client;

const AUTOSTART_FILE_NAME: &str = "zenbook-duo-control.desktop";

#[cfg(test)]
pub(crate) fn test_env_lock() -> &'static std::sync::Mutex<()> {
    static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| std::sync::Mutex::new(()))
}

pub(crate) fn config_base_dir() -> PathBuf {
    if let Ok(home_override) = env::var("ZENBOOK_DUO_HOME") {
        PathBuf::from(home_override).join(".config")
    } else {
        dirs::config_dir().unwrap_or_else(|| PathBuf::from("~/.config"))
    }
}

fn settings_path() -> PathBuf {
    config_base_dir().join("zenbook-duo").join("settings.json")
}

fn autostart_path() -> PathBuf {
    config_base_dir()
        .join("autostart")
        .join(AUTOSTART_FILE_NAME)
}

fn autostart_enabled() -> bool {
    autostart_path().is_file()
}

fn desktop_exec_path() -> String {
    let executable = env::current_exe().unwrap_or_else(|_| PathBuf::from("zenbook-duo-control"));
    let executable = executable.to_string_lossy();
    let escaped = executable.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\" --start-minimized")
}

fn write_autostart_entry() -> Result<(), String> {
    let path = autostart_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Create autostart dir error: {e}"))?;
    }

    let entry = format!(
        "[Desktop Entry]\n\
Type=Application\n\
Name=Zenbook Duo Control\n\
Comment=Start Zenbook Duo Control hidden in the system tray\n\
Exec={}\n\
Icon=zenbook-duo-control\n\
Terminal=false\n\
Categories=Utility;Settings;\n\
NoDisplay=true\n\
X-GNOME-Autostart-enabled=true\n",
        desktop_exec_path()
    );

    fs::write(&path, entry).map_err(|e| format!("Write autostart entry error: {e}"))
}

fn remove_autostart_entry() -> Result<(), String> {
    match fs::remove_file(autostart_path()) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("Remove autostart entry error: {e}")),
    }
}

fn sync_autostart_entry(settings: &DuoSettings) -> Result<(), String> {
    if settings.start_on_boot_minimized {
        write_autostart_entry()
    } else {
        remove_autostart_entry()
    }
}

pub fn load_settings_local() -> DuoSettings {
    let path = settings_path();
    let raw = match fs::read_to_string(&path) {
        Ok(s) => s,
        Err(_) => return DuoSettings::default(), // no settings file => show setup
    };

    // Merge defaults + file contents.
    // Important behavior: when upgrading an existing install, we don't want to force the setup
    // screen to appear just because `setupCompleted` is a new field.
    let mut settings: DuoSettings = serde_json::from_str(&raw).unwrap_or_default();

    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) {
        if v.get("setupCompleted").is_none() {
            settings.setup_completed = true;
        }
        if v.get("batteryChargeMode").is_none() && settings.battery_charge_limited {
            settings.battery_charge_mode = BatteryMode::LongSession;
        }
    }

    crate::features::display_layout::scale::migrate_settings_scales(&mut settings);
    settings.battery_charge_low = clamp_battery_charge_low(settings.battery_charge_low);
    settings.battery_charge_hold = clamp_battery_charge_hold(settings.battery_charge_hold);
    settings.battery_charge_limited = false;
    settings
}

pub fn save_settings_local(mut settings: DuoSettings) -> Result<(), String> {
    settings.battery_charge_low = clamp_battery_charge_low(settings.battery_charge_low);
    settings.battery_charge_hold = clamp_battery_charge_hold(settings.battery_charge_hold);
    settings.battery_charge_limited = false;
    let path = settings_path();
    let json =
        serde_json::to_string_pretty(&settings).map_err(|e| format!("Serialize error: {e}"))?;
    write_settings_file(&path, &json)
}

/// Write the settings file. The system daemon runs as root, so it hands the
/// whole write to the target desktop user (via runuser) instead of writing a
/// user-controlled path as root. This also avoids pathname-based chown.
fn write_settings_file(path: &Path, json: &str) -> Result<(), String> {
    #[cfg(unix)]
    if unsafe { libc::geteuid() } == 0 {
        let user = env::var("ZENBOOK_DUO_USER")
            .map_err(|_| "ZENBOOK_DUO_USER is not set; refusing root settings write".to_string())?;
        let parent = path
            .parent()
            .ok_or_else(|| "settings path has no parent directory".to_string())?;
        if !parent.is_dir() {
            let status = Command::new("runuser")
                .args(["-u", &user, "--", "mkdir", "-p", "--"])
                .arg(parent)
                .status()
                .map_err(|e| format!("Create settings directory as {user}: {e}"))?;
            if !status.success() {
                return Err(format!(
                    "Create settings directory as {user} failed: {status}"
                ));
            }
        }
        let mut child = Command::new("runuser")
            .args(["-u", &user, "--", "tee", "--"])
            .arg(path)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("Write settings as {user}: {e}"))?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(json.as_bytes())
                .map_err(|e| format!("Write settings stdin as {user}: {e}"))?;
        }
        let status = child
            .wait()
            .map_err(|e| format!("Wait for settings write as {user}: {e}"))?;
        if !status.success() {
            return Err(format!("Write settings as {user} failed: {status}"));
        }
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Create settings directory: {e}"))?;
    }
    fs::write(path, json).map_err(|e| format!("Write error: {e}"))
}

#[tauri::command]
pub fn load_settings() -> DuoSettings {
    let mut settings = load_settings_local();
    settings.start_on_boot_minimized = autostart_enabled();
    settings
}

fn save_settings_daemon_result(response: Result<DaemonResponse, String>) -> Result<(), String> {
    match response {
        Ok(DaemonResponse::Ack) => Ok(()),
        Ok(DaemonResponse::Error { message }) => Err(message),
        Ok(other) => Err(format!(
            "Unexpected daemon response while saving settings: {other:?}"
        )),
        Err(_) => Ok(()),
    }
}

#[tauri::command]
pub fn save_settings(settings: DuoSettings, app: tauri::AppHandle) -> Result<(), String> {
    sync_autostart_entry(&settings)?;
    save_settings_local(settings.clone())?;
    crate::apply_tray_visibility(&app, !settings.hide_tray_icon);

    save_settings_daemon_result(client::request(DaemonRequest::SaveSettings { settings }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TestHome {
        path: PathBuf,
        previous_home: Option<String>,
    }

    impl TestHome {
        fn new() -> Self {
            let unique = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("system clock before unix epoch")
                .as_nanos();
            let path = env::temp_dir().join(format!(
                "zenbook-duo-settings-test-{}-{unique}",
                std::process::id()
            ));
            fs::create_dir_all(&path).expect("create test home");
            let previous_home = env::var("ZENBOOK_DUO_HOME").ok();
            env::set_var("ZENBOOK_DUO_HOME", &path);
            Self {
                path,
                previous_home,
            }
        }
    }

    impl Drop for TestHome {
        fn drop(&mut self) {
            if let Some(previous_home) = &self.previous_home {
                env::set_var("ZENBOOK_DUO_HOME", previous_home);
            } else {
                env::remove_var("ZENBOOK_DUO_HOME");
            }
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn save_settings_daemon_result_surfaces_error_and_unexpected_response() {
        assert!(save_settings_daemon_result(Ok(DaemonResponse::Ack)).is_ok());
        assert_eq!(
            save_settings_daemon_result(Ok(DaemonResponse::Error {
                message: "daemon rejected".into(),
            }))
            .expect_err("daemon error should fail"),
            "daemon rejected"
        );
        assert!(save_settings_daemon_result(Ok(DaemonResponse::Pong))
            .expect_err("unexpected response should fail")
            .contains("Unexpected daemon response"));
    }

    #[test]
    fn save_settings_daemon_result_allows_transport_failure_after_local_save() {
        assert!(save_settings_daemon_result(Err("socket missing".into())).is_ok());
    }

    #[test]
    fn local_settings_roundtrip_preserves_issue_17_switch_fields() {
        let _guard = test_env_lock().lock().expect("settings env lock");
        let _home = TestHome::new();
        let mut settings = DuoSettings::default();
        settings.start_on_boot_minimized = true;
        settings.invert_sensor_rotation = true;
        settings.setup_completed = true;

        save_settings_local(settings).expect("save settings");
        let loaded = load_settings_local();

        assert!(loaded.start_on_boot_minimized);
        assert!(loaded.invert_sensor_rotation);
        assert!(loaded.setup_completed);
    }

    #[test]
    fn load_settings_uses_autostart_file_as_start_on_boot_source_of_truth() {
        let _guard = test_env_lock().lock().expect("settings env lock");
        let _home = TestHome::new();
        let mut settings = DuoSettings::default();
        settings.start_on_boot_minimized = true;
        settings.invert_sensor_rotation = true;

        save_settings_local(settings).expect("save settings");
        assert!(!load_settings().start_on_boot_minimized);

        let path = autostart_path();
        fs::create_dir_all(path.parent().expect("autostart parent")).expect("create autostart dir");
        fs::write(&path, "[Desktop Entry]\nType=Application\n").expect("write autostart file");

        let loaded = load_settings();
        assert!(loaded.start_on_boot_minimized);
        assert!(loaded.invert_sensor_rotation);
    }
}
