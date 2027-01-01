//! KDE layer-shell OSD: a clickable Super+P screen selector and floating toasts
//! for the screen key and touchscreen toggle.

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};

use tokio::sync::mpsc::UnboundedSender;

use crate::models::{CustomTheme, ThemePreference};

fn valid_hex(value: &str, fallback: &str) -> String {
    let value = value.trim();
    if value.len() == 7
        && value.starts_with('#')
        && value[1..].chars().all(|c| c.is_ascii_hexdigit())
    {
        value.to_string()
    } else {
        fallback.to_string()
    }
}

fn normalized_theme(theme: CustomTheme, base: &CustomTheme) -> CustomTheme {
    CustomTheme {
        background: valid_hex(&theme.background, &base.background),
        surface: valid_hex(&theme.surface, &base.surface),
        foreground: valid_hex(&theme.foreground, &base.foreground),
        muted: valid_hex(&theme.muted, &base.muted),
        accent: valid_hex(&theme.accent, &base.accent),
        on_accent: valid_hex(&theme.on_accent, &base.on_accent),
        border: valid_hex(&theme.border, &base.border),
        danger: valid_hex(&theme.danger, &base.danger),
        success: valid_hex(&theme.success, &base.success),
    }
}

fn active_theme() -> CustomTheme {
    let settings = crate::commands::settings::load_settings_local();
    match settings.theme {
        ThemePreference::Custom => {
            let base = CustomTheme::default();
            normalized_theme(settings.custom_theme.unwrap_or_default(), &base)
        }
        ThemePreference::Light => CustomTheme::light(),
        ThemePreference::Dark => CustomTheme::default(),
        ThemePreference::System => {
            let light = matches!(
                crate::commands::theme::get_system_theme(),
                Some(ThemePreference::Light)
            );
            if light {
                CustomTheme::light()
            } else {
                CustomTheme::default()
            }
        }
    }
}

/// `background|surface|foreground|muted|accent|onAccent|border|danger|success`
fn palette_arg() -> String {
    let theme = active_theme();
    [
        theme.background,
        theme.surface,
        theme.foreground,
        theme.muted,
        theme.accent,
        theme.on_accent,
        theme.border,
        theme.danger,
        theme.success,
    ]
    .join("|")
}

fn script_path() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| format!("current executable: {e}"))?;
    let path = exe
        .parent()
        .ok_or_else(|| "executable has no parent directory".to_string())?
        .join("zenbook-duo-osd.qml");
    if path.is_file() {
        Ok(path)
    } else {
        Err(format!("OSD script missing: {}", path.display()))
    }
}

fn spawn_qml(args: &[&str]) -> Result<Child, String> {
    let script = script_path()?;
    let mut last_error = None;
    for program in ["qml6", "qml"] {
        match Command::new(program)
            .env("QT_QPA_PLATFORM", "wayland")
            .env("QT_WAYLAND_SHELL_INTEGRATION", "layer-shell")
            .arg(&script)
            .arg("--")
            .args(args)
            .arg(palette_arg())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(child) => return Ok(child),
            Err(err) => last_error = Some(err),
        }
    }
    Err(format!(
        "could not start QML runtime: {}",
        last_error.map(|e| e.to_string()).unwrap_or_default()
    ))
}

/// Start the interactive screen selector. `mode` is `"chooser"` (stays open
/// until the session agent closes it) or `"display"` (brief feedback). The
/// exit code is 1/2/3 when an option is clicked (top/bottom/both) and 0 when
/// it times out.
pub(crate) fn spawn_display_osd(
    mode: &str,
    state: &str,
    generation: u64,
    sender: UnboundedSender<(u64, Option<i32>)>,
) -> Result<u32, String> {
    let mut child = spawn_qml(&[mode, state])?;
    let pid = child.id();
    std::thread::spawn(move || {
        let code = child.wait().ok().and_then(|status| status.code());
        let _ = sender.send((generation, code));
    });
    Ok(pid)
}

pub(crate) fn kill(pid: u32) {
    let _ = nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(pid as i32),
        nix::sys::signal::Signal::SIGTERM,
    );
}

pub(crate) fn show_toast(label: &str) -> Result<(), String> {
    let mut child = spawn_qml(&["toast", label])?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// Power-mode selector. `value` is `<mode>|<raw_available 0/1>`. The exit code
/// is 1..4 when a tile is clicked (Eco/Equilibrated/Supremacy/RAW) and 0 when
/// the 3 s timer expires.
pub(crate) fn spawn_power_osd(
    value: &str,
    generation: u64,
    sender: UnboundedSender<(u64, Option<i32>)>,
) -> Result<u32, String> {
    let mut child = spawn_qml(&["power", value])?;
    let pid = child.id();
    std::thread::spawn(move || {
        let code = child.wait().ok().and_then(|status| status.code());
        let _ = sender.send((generation, code));
    });
    Ok(pid)
}

/// Battery-mode selector. `value` is `<mode>|<limit>|<low>|<dir>`. Exit codes
/// 1..3 select Normal / AC only / Long session; 0 is the idle timeout.
pub(crate) fn spawn_battery_osd(
    value: &str,
    generation: u64,
    sender: UnboundedSender<(u64, Option<i32>)>,
) -> Result<u32, String> {
    let mut child = spawn_qml(&["battery", value])?;
    let pid = child.id();
    std::thread::spawn(move || {
        let code = child.wait().ok().and_then(|status| status.code());
        let _ = sender.send((generation, code));
    });
    Ok(pid)
}
