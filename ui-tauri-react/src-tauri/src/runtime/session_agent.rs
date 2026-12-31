use std::env;
use std::fs;
use std::os::unix::fs::FileTypeExt;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

pub(crate) mod backlight_idle;
pub(crate) mod brightness_sync;
pub(crate) mod external_screens;
pub(crate) mod kde_layout;
pub(crate) mod kde_osd;
pub(crate) mod kde_shortcuts;
mod lying_flat;
pub(crate) mod mic_mute;
pub(crate) mod rotation;
pub(crate) mod screen_cycle;
pub(crate) mod touch_mapping;

use crate::hardware::duo::{
    is_internal_connector, PRIMARY_INTERNAL_CONNECTOR, SECONDARY_INTERNAL_CONNECTOR,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::process::Command as TokioCommand;

use crate::ipc::protocol::{
    DaemonRequest, DaemonResponse, Envelope, SessionBackend, SessionCommand, SessionResponse,
};
use crate::models::{DisplayInfo, DisplayLayout, Orientation};
use crate::runtime::{
    compositor, paths, session, session_display_planner::DockModePlanner, session_ipc,
    session_watchers, state::RuntimeState,
};

/// Exit status the agent uses when the desktop it follows has ended; systemd
/// restarts it and the new process adopts whichever desktop logs in next.
pub const SESSION_ENDED_EXIT_CODE: i32 = 75;
const SESSION_POLL_INTERVAL: Duration = Duration::from_secs(1);

/// Wait until a desktop session is running for this user and point the
/// process environment at it. Call from `main` before the async runtime starts,
/// because it writes the process environment.
pub fn adopt_live_session_blocking() -> session::LiveSession {
    let runtime_dir = user_runtime_root();
    let mut announced_wait = false;
    loop {
        let manager_env = session::user_manager_environment();
        if let Some(live) = session::discover_live_session(&runtime_dir, &manager_env) {
            live.adopt_into_process_env();
            session_agent_log_info(format!("following desktop session: {}", live.describe()));
            return live;
        }
        if !announced_wait {
            session_agent_log_info("no desktop session is running; waiting for a login");
            announced_wait = true;
        }
        std::thread::sleep(SESSION_POLL_INTERVAL);
    }
}

fn user_runtime_root() -> std::path::PathBuf {
    env::var_os("XDG_RUNTIME_DIR")
        .map(std::path::PathBuf::from)
        .or_else(|| paths::current_user_runtime_dir().parent().map(Path::to_path_buf))
        .unwrap_or_else(|| std::path::PathBuf::from("/run/user"))
}

/// Exit once the followed desktop stops answering (the user logged out), so
/// systemd restarts the agent for the next login. Two misses in a row are
/// required so one slow accept does not restart a live session.
fn exit_when_session_ends(live: session::LiveSession) {
    tokio::spawn(async move {
        let runtime_dir = user_runtime_root();
        let mut misses = 0;
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            if session::session_is_live(&live, &runtime_dir) {
                misses = 0;
                continue;
            }
            misses += 1;
            if misses >= 2 {
                session_agent_log_info(format!(
                    "desktop session ended ({}); restarting to follow the next login",
                    live.desktop_name
                ));
                std::process::exit(SESSION_ENDED_EXIT_CODE);
            }
        }
    });
}

pub async fn run(live: session::LiveSession) -> Result<(), String> {
    ensure_user_runtime_dir()?;
    let listener = bind_session_listener(paths::current_user_session_socket_path().as_path())?;
    exit_when_session_ends(live.clone());

    let Some(backend) = BackendReadiness::wait_for_ready_backend().await else {
        // Unregistered, the daemon can neither replay the saved layout nor
        // read it, so start over and find the desktop again.
        session_agent_log_warn(format!(
            "{} did not answer within {}s; restarting to find the desktop again",
            live.describe(),
            READY_GIVE_UP_AFTER.as_secs()
        ));
        std::process::exit(SESSION_ENDED_EXIT_CODE);
    };
    if backend != live.backend {
        session_agent_log_warn(format!(
            "followed desktop is {:?} but the ready backend is {:?}",
            live.backend, backend
        ));
    }
    register_with_daemon(backend).await?;
    apply_touch_mapping_best_effort("session startup", backend);
    reapply_touch_mapping_after_hyprland_reloads(&live);
    session_watchers::start_all();

    loop {
        let (stream, _) = listener
            .accept()
            .await
            .map_err(|e| format!("Failed to accept session-agent client: {e}"))?;
        tokio::spawn(async move {
            if let Err(err) = session_ipc::handle_session_command(stream).await {
                log::warn!("session-agent client error: {err}");
            }
        });
    }
}

async fn register_with_daemon(backend: SessionBackend) -> Result<(), String> {
    let stream = UnixStream::connect(paths::daemon_socket_path())
        .await
        .map_err(|e| format!("Failed to connect to daemon socket: {e}"))?;
    let (reader, mut writer) = stream.into_split();

    let request = Envelope::new(DaemonRequest::RegisterSessionAgent {
        session_id: detect_session_id(),
        backend,
        socket_path: paths::current_user_session_socket_path()
            .to_string_lossy()
            .into_owned(),
    });
    let line = serde_json::to_string(&request)
        .map_err(|e| format!("Failed to encode registration: {e}"))?;
    writer
        .write_all(line.as_bytes())
        .await
        .map_err(|e| format!("Failed to send registration: {e}"))?;
    writer
        .write_all(b"\n")
        .await
        .map_err(|e| format!("Failed to terminate registration: {e}"))?;

    let mut lines = BufReader::new(reader).lines();
    let reply = lines
        .next_line()
        .await
        .map_err(|e| format!("Failed reading daemon registration reply: {e}"))?
        .ok_or_else(|| "Daemon closed before replying to session registration".to_string())?;

    let envelope: Envelope<DaemonResponse> = serde_json::from_str(&reply)
        .map_err(|e| format!("Invalid daemon registration response: {e}"))?;
    match envelope.payload {
        DaemonResponse::Ack => Ok(()),
        DaemonResponse::Error { message } => Err(message),
        other => Err(format!(
            "Unexpected daemon registration response: {other:?}"
        )),
    }
}

pub(crate) fn dispatch_session_command(payload: SessionCommand) -> SessionResponse {
    match payload {
        SessionCommand::GetDisplayLayout => {
            match crate::hardware::display_layout::get_display_layout() {
                Ok(layout) => SessionResponse::DisplayLayout { layout },
                Err(message) => SessionResponse::Error { message },
            }
        }
        SessionCommand::SetDockMode {
            attached,
            scale,
            layout,
        } => match DockModePlanner::apply(attached, scale, layout) {
            Ok(()) => {
                apply_touch_mapping_best_effort("dock mode", session::detect_backend_from_env());
                SessionResponse::Ack
            }
            Err(message) => SessionResponse::Error { message },
        },
        SessionCommand::ApplyDisplayLayout { layout } => {
            match crate::hardware::display_layout::apply_display_layout(&layout) {
                Ok(()) => {
                    apply_touch_mapping_best_effort(
                        "display layout",
                        session::detect_backend_from_env(),
                    );
                    SessionResponse::Ack
                }
                Err(message) => SessionResponse::Error { message },
            }
        }
        SessionCommand::RotateToHeld => {
            rotation::apply_last_orientation();
            apply_touch_mapping_best_effort("rotation", session::detect_backend_from_env());
            SessionResponse::Ack
        }
        SessionCommand::SetOrientation { orientation } => {
            match crate::hardware::display_layout::set_orientation(&orientation) {
                Ok(()) => SessionResponse::Ack,
                Err(message) => SessionResponse::Error { message },
            }
        }
        SessionCommand::ShowNotification {
            title,
            message,
            urgent,
        } => match send_runtime_notification(&title, &message, urgent) {
            Ok(()) => SessionResponse::Ack,
            Err(message) => SessionResponse::Error { message },
        },
        SessionCommand::OpenEmojiPicker => {
            let user = env::var("USER").ok();
            crate::usb_media_remap_helper::open_emoji_picker(user.as_deref());
            SessionResponse::Ack
        }
        SessionCommand::KeyboardBatteryWarning { level, critical } => {
            match crate::runtime::keyboard_battery::show_warning(level, critical) {
                Ok(()) => SessionResponse::Ack,
                Err(message) => SessionResponse::Error { message },
            }
        }
        SessionCommand::StepMicVolume { up } => match mic_mute::step_volume(up) {
            Ok(()) => SessionResponse::Ack,
            Err(message) => SessionResponse::Error { message },
        },
        SessionCommand::ToggleSecondaryScreen { scale } => {
            if brightness_sync::keyboard_attached_from_runtime() {
                show_osd_feedback(
                    "input-keyboard-symbolic",
                    "Detach keyboard to toggle the second screen",
                );
                return SessionResponse::Ack;
            }
            match screen_cycle::toggle_secondary_screen(
                scale,
                session::detect_backend_from_env(),
            ) {
                Ok(enabled) => {
                    show_osd_feedback(
                        "video-display-symbolic",
                        if enabled {
                            "Second screen on"
                        } else {
                            "Second screen off"
                        },
                    );
                    SessionResponse::Ack
                }
                Err(message) => SessionResponse::Error { message },
            }
        }
        SessionCommand::ShowTouchToast { enabled } => {
            show_osd_feedback(
                "input-touchscreen-symbolic",
                if enabled {
                    "Touchscreens on"
                } else {
                    "Touchscreens off"
                },
            );
            SessionResponse::Ack
        }
        SessionCommand::ShowPowerToast { label } => {
            show_osd_feedback("battery-good-symbolic", &label);
            SessionResponse::Ack
        }
    }
}

fn bind_session_listener(path: &Path) -> Result<UnixListener, String> {
    remove_stale_socket(path);
    UnixListener::bind(path).map_err(|e| format!("Failed to bind session agent socket: {e}"))
}

fn ensure_user_runtime_dir() -> Result<(), String> {
    crate::runtime::runtime_dir::ensure_current_user_runtime_dir()
}

fn remove_stale_socket(path: &Path) {
    if let Ok(metadata) = fs::symlink_metadata(path) {
        if metadata.file_type().is_socket() {
            let _ = fs::remove_file(path);
        }
    }
}

fn detect_session_id() -> String {
    env::var("XDG_SESSION_ID").unwrap_or_else(|_| "unknown-session".to_string())
}

fn apply_touch_mapping_best_effort(context: &str, backend: SessionBackend) {
    match touch_mapping::apply_for_backend(backend) {
        Ok(0) => {}
        Ok(count) => session_agent_log_info(format!(
            "applied {count} {backend:?} touch/tablet output mappings after {context}"
        )),
        Err(err) => session_agent_log_warn(format!(
            "failed to apply {backend:?} touch/tablet output mappings after {context}: {err}"
        )),
    }
}

/// Hyprland forgets runtime device mappings on every config reload, so map
/// touch again after each one. Ends with the session.
fn reapply_touch_mapping_after_hyprland_reloads(live: &session::LiveSession) {
    if live.backend != SessionBackend::Hyprland {
        return;
    }
    let Some(signature) = live.hyprland_signature.clone() else {
        return;
    };
    let runtime_dir = user_runtime_root();
    std::thread::spawn(move || {
        let result = touch_mapping::watch_hyprland_config_reloads(&runtime_dir, &signature, || {
            apply_touch_mapping_best_effort("Hyprland config reload", SessionBackend::Hyprland)
        });
        if let Err(err) = result {
            session_agent_log_warn(format!("stopped watching Hyprland config reloads: {err}"));
        }
    });
}

// The agent runs as the user and daemon.log is root-owned, so append_line
// usually fails here; stderr always reaches the user journal
// (journalctl --user -u zenbook-duo-session-agent).
fn session_agent_log_info(message: impl AsRef<str>) {
    let text = message.as_ref();
    let _ = crate::runtime::logger::append_line(format!("session-agent: {text}"));
    eprintln!("session-agent: {text}");
}

fn session_agent_log_warn(message: impl AsRef<str>) {
    let text = message.as_ref();
    let _ = crate::runtime::logger::append_line(format!("session-agent: {text}"));
    eprintln!("session-agent: warning: {text}");
}

pub(crate) struct BackendReadiness;

impl BackendReadiness {
    async fn wait_for_ready_backend() -> Option<SessionBackend> {
        wait_for_ready_backend().await
    }

    #[cfg(test)]
    fn detect_ready_backend_from<F>(hinted: SessionBackend, is_ready: F) -> SessionBackend
    where
        F: FnMut(&session::BackendProbe) -> bool,
    {
        detect_ready_backend_from(hinted, is_ready)
    }
}

fn detect_backend() -> SessionBackend {
    session::detect_backend_from_env()
}

fn detect_ready_backend() -> SessionBackend {
    detect_ready_backend_from(detect_backend(), backend_is_ready)
}

fn detect_ready_backend_from<F>(hinted: SessionBackend, mut is_ready: F) -> SessionBackend
where
    F: FnMut(&session::BackendProbe) -> bool,
{
    for probe in session::backend_probe_sequence(&hinted) {
        if is_ready(&probe) {
            return probe.backend;
        }
    }
    SessionBackend::Unknown
}

fn backend_is_ready(probe: &session::BackendProbe) -> bool {
    if probe.requires_gui_session && !gui_session_env_ready() {
        return false;
    }
    if probe.backend == SessionBackend::Hyprland
        && env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_none()
    {
        return false;
    }

    match probe.readiness_runner {
        session::BackendCommandRunner::Compositor => {
            compositor::command_succeeds(probe.readiness_program, probe.readiness_args)
        }
        session::BackendCommandRunner::Niri => {
            compositor::niri_command_succeeds(probe.readiness_args)
        }
    }
}

fn gui_session_env_ready() -> bool {
    let has_runtime_dir = env::var_os("XDG_RUNTIME_DIR").is_some();
    let has_wayland = env::var_os("WAYLAND_DISPLAY").is_some();
    let has_x11 = env::var_os("DISPLAY").is_some();
    has_runtime_dir && (has_wayland || has_x11)
}

/// How long the followed desktop gets to answer before the agent restarts.
const READY_GIVE_UP_AFTER: Duration = Duration::from_secs(30);

async fn wait_for_ready_backend() -> Option<SessionBackend> {
    wait_for_ready_backend_with(
        detect_backend,
        backend_is_ready,
        Duration::from_secs(15),
        READY_GIVE_UP_AFTER,
        Duration::from_millis(500),
    )
    .await
}

/// The first backend that answers, or None once `give_up_after` has passed.
async fn wait_for_ready_backend_with<D, R>(
    mut detect_hint: D,
    mut is_ready: R,
    first_notice_after: Duration,
    give_up_after: Duration,
    retry_delay: Duration,
) -> Option<SessionBackend>
where
    D: FnMut() -> SessionBackend,
    R: FnMut(&session::BackendProbe) -> bool,
{
    let started = tokio::time::Instant::now();
    let mut warned_after_first_timeout = false;

    loop {
        let hinted_backend = detect_hint();
        let backend = detect_ready_backend_from(hinted_backend, &mut is_ready);
        if backend != SessionBackend::Unknown {
            return Some(backend);
        }

        let waited = started.elapsed();
        if waited >= give_up_after {
            return None;
        }
        if !warned_after_first_timeout && waited >= first_notice_after {
            session_agent_log_warn(
                "no supported desktop backend is ready yet; continuing to wait",
            );
            warned_after_first_timeout = true;
        }

        tokio::time::sleep(retry_delay).await;
    }
}

/// The keyboard state this agent last applied. The daemon replays the current
/// state on session start, lid open and resume; those replays must not
/// announce an attach or detach that never happened.
static LAST_DOCK_STATE: std::sync::Mutex<Option<bool>> = std::sync::Mutex::new(None);

/// Records `attached` and returns whether it differs from the last applied
/// state. The first apply after the agent starts only records it.
fn dock_state_changed(last: &mut Option<bool>, attached: bool) -> bool {
    let changed = last.is_some_and(|previous| previous != attached);
    *last = Some(attached);
    changed
}

pub(crate) fn apply_dock_mode(
    attached: bool,
    scale: f64,
    layout: Option<DisplayLayout>,
) -> Result<(), String> {
    apply_dock_layout(attached, scale, layout)?;

    let changed = dock_state_changed(
        &mut LAST_DOCK_STATE.lock().unwrap_or_else(|poisoned| poisoned.into_inner()),
        attached,
    );
    if changed && crate::commands::settings::load_settings_local().dock_notifications {
        if let Err(err) = send_dock_mode_notification(attached) {
            log::warn!("failed to send dock-mode notification: {err}");
        }
    }

    Ok(())
}

/// The screen layout for the keyboard's state, without the notification.
pub(crate) fn apply_dock_layout(
    attached: bool,
    scale: f64,
    layout: Option<DisplayLayout>,
) -> Result<(), String> {
    apply_dock_layout_unrotated(attached, scale, layout)?;
    if !attached {
        rotation::apply_last_orientation();
    }
    Ok(())
}

fn apply_dock_layout_unrotated(
    attached: bool,
    scale: f64,
    layout: Option<DisplayLayout>,
) -> Result<(), String> {
    let base_layout = layout.or_else(|| crate::hardware::display_layout::get_display_layout().ok());

    if let Some(layout) = base_layout
        .as_ref()
        .and_then(|layout| dock_layout_from_base(layout, attached, scale))
    {
        let backend = detect_ready_backend();
        let layout = if attached {
            with_physical_upright(
                layout,
                backend,
                crate::hardware::duo::primary_panel_mounted_inverted(),
            )
        } else {
            layout
        };
        // The rules are for the panels; external screens stay as they are.
        let layout = match backend {
            SessionBackend::Gnome => external_screens::gnome_with_active_externals(layout),
            SessionBackend::Kde => external_screens::kde_with_active_externals(layout),
            _ => layout,
        };
        crate::hardware::display_layout::apply_display_layout(&layout)?;
    } else {
        log::warn!(
            "No saved or current display layout available for dock replay; using degraded mode-less dock fallback"
        );
        match detect_ready_backend() {
            SessionBackend::Gnome => apply_gnome_dock_mode(attached, scale),
            SessionBackend::Kde => apply_kde_dock_mode(attached),
            SessionBackend::Hyprland => Err("Hyprland dock fallback requires a monitor layout".into()),
            SessionBackend::Niri => apply_niri_dock_mode(attached),
            SessionBackend::Unknown => Err("Unsupported session backend for dock mode".into()),
        }?;
    }
    Ok(())
}

/// Attached, [`dock_layout_from_base`] turns the top panel upright (transform
/// 0). On the UX8407AA that panel is mounted 180° rotated and KWin does not
/// compensate (see `primary_panel_mounted_inverted`), so there upright is 180.
fn with_physical_upright(
    mut layout: DisplayLayout,
    backend: SessionBackend,
    mounted_inverted: bool,
) -> DisplayLayout {
    if mounted_inverted && backend == SessionBackend::Kde {
        for display in &mut layout.displays {
            if display.connector == PRIMARY_INTERNAL_CONNECTOR {
                display.transform = 180;
            }
        }
    }
    layout
}

fn stacked_logical_height(display: &DisplayInfo) -> i32 {
    let rotated = display.transform == 90 || display.transform == 270;
    let physical_height = if rotated {
        display.width
    } else {
        display.height
    };
    crate::features::display_layout::scale::ceil_logical_pixels(
        physical_height as f64,
        display.scale,
    ) as i32
}

pub(crate) fn dock_layout_from_base(
    layout: &DisplayLayout,
    attached: bool,
    scale: f64,
) -> Option<DisplayLayout> {
    let target_scale = scale.max(0.1);
    let mut primary = layout
        .displays
        .iter()
        .find(|display| display.connector == PRIMARY_INTERNAL_CONNECTOR)
        .cloned()
        .or_else(|| {
            layout
                .displays
                .iter()
                .find(|display| is_internal_connector(&display.connector))
                .cloned()
        })?;
    if primary.connector == SECONDARY_INTERNAL_CONNECTOR {
        // Only the bottom panel is on (screen cycle): the top panel has the
        // same mode, and the bottom one is rebuilt below for detached mode.
        primary.connector = PRIMARY_INTERNAL_CONNECTOR.to_string();
    }
    primary.scale = target_scale;
    primary.x = 0;
    primary.y = 0;
    primary.primary = true;

    if attached {
        // A laptop again: back to normal, even if the screen was rotated
        // while detached (rotation is ignored while attached).
        primary.transform = 0;
        return Some(DisplayLayout {
            displays: vec![primary],
        });
    }

    let mut secondary = layout
        .displays
        .iter()
        .find(|display| display.connector == SECONDARY_INTERNAL_CONNECTOR)
        .cloned()
        .or_else(|| {
            if primary.connector == SECONDARY_INTERNAL_CONNECTOR {
                None
            } else {
                let mut cloned = primary.clone();
                cloned.connector = SECONDARY_INTERNAL_CONNECTOR.to_string();
                cloned.primary = false;
                Some(cloned)
            }
        })?;
    secondary.scale = target_scale;
    secondary.x = 0;
    secondary.y = stacked_logical_height(&primary);
    secondary.primary = false;

    Some(DisplayLayout {
        displays: vec![primary, secondary],
    })
}

fn gnome_dock_mode_args(attached: bool, scale: f64) -> Vec<String> {
    let scale_str = format!("{scale:.6}");
    if attached {
        vec![
            "set".to_string(),
            "--logical-monitor".to_string(),
            "--primary".to_string(),
            "--scale".to_string(),
            scale_str,
            "--monitor".to_string(),
            PRIMARY_INTERNAL_CONNECTOR.to_string(),
        ]
    } else {
        vec![
            "set".to_string(),
            "--logical-monitor".to_string(),
            "--primary".to_string(),
            "--scale".to_string(),
            scale_str.clone(),
            "--monitor".to_string(),
            PRIMARY_INTERNAL_CONNECTOR.to_string(),
            "--logical-monitor".to_string(),
            "--scale".to_string(),
            scale_str,
            "--monitor".to_string(),
            SECONDARY_INTERNAL_CONNECTOR.to_string(),
            "--below".to_string(),
            PRIMARY_INTERNAL_CONNECTOR.to_string(),
        ]
    }
}

fn apply_gnome_dock_mode(attached: bool, scale: f64) -> Result<(), String> {
    run_command("gdctl", &gnome_dock_mode_args(attached, scale))
}

fn kde_dock_mode_args(attached: bool, primary_logical_height: i64) -> Vec<String> {
    if attached {
        vec![
            format!("output.{PRIMARY_INTERNAL_CONNECTOR}.enable"),
            format!("output.{SECONDARY_INTERNAL_CONNECTOR}.disable"),
        ]
    } else {
        vec![
            format!("output.{PRIMARY_INTERNAL_CONNECTOR}.enable"),
            format!("output.{SECONDARY_INTERNAL_CONNECTOR}.enable"),
            format!("output.{PRIMARY_INTERNAL_CONNECTOR}.position.0,0"),
            format!("output.{SECONDARY_INTERNAL_CONNECTOR}.position.0,{primary_logical_height}"),
        ]
    }
}

fn apply_kde_dock_mode(attached: bool) -> Result<(), String> {
    ensure_gui_session_env("KDE display control")?;
    let primary_logical_height = if attached {
        0
    } else {
        kde_output_logical_size(PRIMARY_INTERNAL_CONNECTOR)?.1
    };
    run_command(
        "kscreen-doctor",
        &kde_dock_mode_args(attached, primary_logical_height),
    )
}

fn string_args(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| (*arg).to_string()).collect()
}

fn niri_dock_mode_commands(attached: bool, primary_logical_height: i64) -> Vec<Vec<String>> {
    if attached {
        return vec![
            string_args(&["msg", "output", PRIMARY_INTERNAL_CONNECTOR, "on"]),
            string_args(&["msg", "output", SECONDARY_INTERNAL_CONNECTOR, "off"]),
        ];
    }

    vec![
        string_args(&["msg", "output", PRIMARY_INTERNAL_CONNECTOR, "on"]),
        string_args(&["msg", "output", SECONDARY_INTERNAL_CONNECTOR, "on"]),
        string_args(&[
            "msg",
            "output",
            PRIMARY_INTERNAL_CONNECTOR,
            "position",
            "set",
            "0",
            "0",
        ]),
        vec![
            "msg".to_string(),
            "output".to_string(),
            SECONDARY_INTERNAL_CONNECTOR.to_string(),
            "position".to_string(),
            "set".to_string(),
            "0".to_string(),
            primary_logical_height.to_string(),
        ],
    ]
}

fn apply_niri_dock_mode(attached: bool) -> Result<(), String> {
    let primary_logical_height = if attached {
        0
    } else {
        niri_output_logical_size(PRIMARY_INTERNAL_CONNECTOR)?.1
    };
    for args in niri_dock_mode_commands(attached, primary_logical_height) {
        run_niri_command_args(&args)?;
    }
    Ok(())
}

fn kde_output_logical_size(name: &str) -> Result<(i64, i64), String> {
    ensure_gui_session_env("KDE display query")?;
    compositor::kde_output_logical_size_from_value(&compositor::kscreen_json()?, name)
}

fn niri_output_logical_size(name: &str) -> Result<(i64, i64), String> {
    compositor::niri_output_logical_size_from_value(&compositor::niri_outputs_json()?, name)
}

fn run_command<S: AsRef<str>>(program: &str, args: &[S]) -> Result<(), String> {
    compositor::run_command(program, args)
}

fn ensure_gui_session_env(action: &str) -> Result<(), String> {
    if gui_session_env_ready() {
        Ok(())
    } else {
        Err(format!(
            "{action} requires XDG_RUNTIME_DIR and either WAYLAND_DISPLAY or DISPLAY"
        ))
    }
}

fn run_niri_command(args: &[&str]) -> Result<(), String> {
    compositor::run_niri_command(args)
}

fn run_niri_command_args(args: &[String]) -> Result<(), String> {
    let borrowed_args: Vec<&str> = args.iter().map(String::as_str).collect();
    run_niri_command(&borrowed_args)
}

fn dock_mode_notification_message(attached: bool) -> &'static str {
    if attached {
        "Keyboard attached: bottom screen disabled"
    } else {
        "Keyboard detached: bottom screen enabled"
    }
}

fn send_dock_mode_notification(attached: bool) -> Result<(), String> {
    let label = if attached {
        "Keyboard attached"
    } else {
        "Keyboard detached"
    };
    if crate::runtime::osd::show_in_session(&crate::runtime::osd::Osd::new(
        "input-keyboard-symbolic",
        label,
    )) {
        return Ok(());
    }
    // Transient with a timeout, so it pops up and leaves no entry behind in
    // notification history (Noctalia, swaync, ...).
    spawn_notify_send(
        "Zenbook Duo Control",
        dock_mode_notification_message(attached),
        false,
        true,
    )
}

pub(crate) fn send_runtime_notification(
    title: &str,
    message: &str,
    urgent: bool,
) -> Result<(), String> {
    spawn_notify_send(title, message, urgent, false)
}

/// Short floating feedback for the screen key and the touchscreen key.
pub(crate) fn show_osd_feedback(icon: &'static str, label: &str) {
    let osd = crate::runtime::osd::Osd::new(icon, label);
    if crate::runtime::osd::show_in_session(&osd) {
        return;
    }
    if session::detect_backend_from_env() == SessionBackend::Kde {
        match kde_osd::show_toast(label) {
            Ok(()) => return,
            Err(err) => session_agent_log_warn(format!("KDE toast unavailable: {err}")),
        }
    }
    let _ = spawn_notify_send("Zenbook Duo", label, false, true);
}

/// Timeout for transient notifications, in milliseconds.
const TRANSIENT_NOTIFICATION_TIMEOUT_MS: &str = "4000";

fn notify_send_args<'a>(title: &'a str, message: &'a str, urgent: bool, transient: bool) -> Vec<&'a str> {
    let mut args = vec![
        "-a",
        "Zenbook Duo Control",
        "-u",
        if urgent { "critical" } else { "normal" },
        "-i",
        "input-keyboard",
    ];
    if transient {
        args.extend(["--transient", "-t", TRANSIENT_NOTIFICATION_TIMEOUT_MS]);
    }
    args.extend([title, message]);
    args
}

fn spawn_notify_send(
    title: &str,
    message: &str,
    urgent: bool,
    transient: bool,
) -> Result<(), String> {
    let runtime_dir = env::var("XDG_RUNTIME_DIR")
        .map_err(|_| "XDG_RUNTIME_DIR is not set for runtime notifications".to_string())?;
    let bus_address = env::var("DBUS_SESSION_BUS_ADDRESS")
        .unwrap_or_else(|_| format!("unix:path={runtime_dir}/bus"));
    Command::new("notify-send")
        .args(notify_send_args(title, message, urgent, transient))
        .env("XDG_RUNTIME_DIR", runtime_dir)
        .env("DBUS_SESSION_BUS_ADDRESS", bus_address)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Failed to launch runtime notification: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{DisplayMode, RefreshPolicy};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static NEXT_ID: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn replays_of_an_unchanged_keyboard_state_stay_silent() {
        let mut last = None;
        // Session start: records the state without announcing it.
        assert!(!dock_state_changed(&mut last, false));
        // Resume and lid-open replays of the same state.
        assert!(!dock_state_changed(&mut last, false));
        assert!(!dock_state_changed(&mut last, false));
        // A real attach, then a replay of it, then a real detach.
        assert!(dock_state_changed(&mut last, true));
        assert!(!dock_state_changed(&mut last, true));
        assert!(dock_state_changed(&mut last, false));
    }

    #[test]
    fn only_dock_notifications_are_transient() {
        let dock = notify_send_args("Zenbook Duo Control", "Keyboard attached", false, true);
        assert!(dock.windows(3).any(|w| w == ["--transient", "-t", "4000"]));
        assert_eq!(&dock[dock.len() - 2..], ["Zenbook Duo Control", "Keyboard attached"]);

        let warning = notify_send_args("Keyboard battery", "10% left", true, false);
        assert!(!warning.contains(&"--transient"));
        assert!(warning.windows(2).any(|w| w == ["-u", "critical"]));
    }

    #[test]
    fn dock_mode_notification_mentions_bottom_screen_enabled_on_detach() {
        assert_eq!(
            dock_mode_notification_message(false),
            "Keyboard detached: bottom screen enabled"
        );
    }

    #[test]
    fn dock_mode_notification_mentions_bottom_screen_disabled_on_attach() {
        assert_eq!(
            dock_mode_notification_message(true),
            "Keyboard attached: bottom screen disabled"
        );
    }

    #[test]
    fn rotation_watcher_restart_delay_is_short_and_nonzero() {
        let delay = rotation::rotation_watcher_restart_delay();
        assert!(delay >= Duration::from_secs(1));
        assert!(delay <= Duration::from_secs(5));
    }

    #[test]
    fn accelerometer_claim_timeouts_use_bounded_backoff() {
        assert_eq!(
            rotation::rotation_watcher_accelerometer_timeout_delay(1),
            Duration::from_secs(30)
        );
        assert_eq!(
            rotation::rotation_watcher_accelerometer_timeout_delay(2),
            Duration::from_secs(60)
        );
        assert_eq!(
            rotation::rotation_watcher_accelerometer_timeout_delay(5),
            Duration::from_secs(480)
        );
        assert_eq!(
            rotation::rotation_watcher_accelerometer_timeout_delay(20),
            Duration::from_secs(480)
        );
    }

    #[test]
    fn recognizes_monitor_sensor_accelerometer_claim_timeout() {
        assert!(rotation::monitor_sensor_accelerometer_claim_timeout(
            "** (monitor-sensor:3388909): WARNING **: Failed to claim accelerometer: Timeout was reached"
        ));
        assert!(!rotation::monitor_sensor_accelerometer_claim_timeout(
            "** (monitor-sensor:3388909): WARNING **: Failed to claim light sensor: Timeout was reached"
        ));
        assert!(!rotation::monitor_sensor_accelerometer_claim_timeout(
            "Accelerometer orientation changed: normal"
        ));
    }

    #[test]
    fn parses_sensor_edge_orientation_as_display_transform() {
        assert_eq!(
            rotation::parse_rotation_line("    Accelerometer orientation changed: left-up"),
            Some(Orientation::Left)
        );
        assert_eq!(
            rotation::parse_rotation_line("    Accelerometer orientation changed: right-up"),
            Some(Orientation::Right)
        );
        assert_eq!(
            rotation::parse_rotation_line("    Accelerometer orientation changed: bottom-up"),
            Some(Orientation::Inverted)
        );
        assert_eq!(
            rotation::parse_rotation_line("    Accelerometer orientation changed: normal"),
            Some(Orientation::Normal)
        );
    }

    #[test]
    fn reads_the_orientation_monitor_sensor_starts_with() {
        assert_eq!(
            rotation::initial_orientation_value("=== Has accelerometer (orientation: left-up, tilt: vertical)"),
            Some("left-up")
        );
        assert_eq!(
            rotation::initial_orientation_value("=== Has accelerometer (orientation: undefined)"),
            None
        );
        assert_eq!(
            rotation::initial_orientation_value("    Accelerometer orientation changed: normal"),
            None
        );
    }

    #[test]
    fn inverted_sensor_rotation_swaps_only_left_and_right() {
        assert_eq!(
            rotation::display_orientation_from_sensor_value("left-up", true),
            Some(Orientation::Right)
        );
        assert_eq!(
            rotation::display_orientation_from_sensor_value("right-up", true),
            Some(Orientation::Left)
        );
        assert_eq!(
            rotation::display_orientation_from_sensor_value("bottom-up", true),
            Some(Orientation::Inverted)
        );
        assert_eq!(
            rotation::display_orientation_from_sensor_value("normal", true),
            Some(Orientation::Normal)
        );
    }

    #[tokio::test]
    async fn bind_session_listener_creates_socket_before_registration() {
        let socket_path = unique_test_socket_path("session-listener");
        let listener = bind_session_listener(&socket_path).expect("bind test session listener");

        assert!(
            socket_path.exists(),
            "listener should create the socket path"
        );

        drop(listener);
        let _ = fs::remove_file(&socket_path);
    }

    #[test]
    fn dock_mode_planner_interface_reuses_existing_refresh_modes_for_attached_replay() {
        let layout = dual_internal_layout(120.0);
        let planned =
            DockModePlanner::layout_from_base(&layout, false, 1.5).expect("planned layout");

        assert_eq!(planned.displays.len(), 2);
        assert_eq!(planned.displays[0].scale, 1.5);
        assert_eq!(planned.displays[1].scale, 1.5);
    }

    #[test]
    fn attaching_turns_a_rotated_screen_back_to_normal() {
        let mut layout = dual_internal_layout(120.0);
        for display in &mut layout.displays {
            display.transform = 90;
        }
        let docked = dock_layout_from_base(&layout, true, 1.5).expect("dock layout");
        assert_eq!(docked.displays.len(), 1);
        assert_eq!(docked.displays[0].transform, 0);
    }

    #[test]
    fn attaching_keeps_an_inverted_mount_panel_upright_on_kde() {
        let mut layout = dual_internal_layout(120.0);
        for display in &mut layout.displays {
            display.transform = 90;
        }
        let docked = dock_layout_from_base(&layout, true, 1.5).expect("dock layout");
        let kde = with_physical_upright(docked.clone(), SessionBackend::Kde, true);
        assert_eq!(kde.displays[0].transform, 180);
        for backend in [SessionBackend::Gnome, SessionBackend::Niri, SessionBackend::Hyprland] {
            assert_eq!(with_physical_upright(docked.clone(), backend, true).displays[0].transform, 0);
        }
        assert_eq!(with_physical_upright(docked, SessionBackend::Kde, false).displays[0].transform, 0);
    }

    #[test]
    fn backend_readiness_interface_prefers_ready_hint() {
        let backend = BackendReadiness::detect_ready_backend_from(SessionBackend::Gnome, |_| true);

        assert_eq!(backend, SessionBackend::Gnome);
    }

    #[test]
    fn dock_layout_reuses_existing_refresh_modes_for_attached_replay() {
        let layout = dual_internal_layout(120.0);
        let docked = dock_layout_from_base(&layout, true, 1.5).expect("dock layout");

        assert_eq!(docked.displays.len(), 1);
        assert_eq!(docked.displays[0].connector, PRIMARY_INTERNAL_CONNECTOR);
        assert_eq!(docked.displays[0].current_mode.refresh_rate, 120.0);
        assert_eq!(docked.displays[0].scale, 1.5);
    }

    #[test]
    fn dock_layout_clones_primary_mode_for_missing_secondary_panel() {
        let layout = DisplayLayout {
            displays: vec![display(PRIMARY_INTERNAL_CONNECTOR, 120.0, 0, 0, true)],
        };
        let docked = dock_layout_from_base(&layout, false, 1.25).expect("dock layout");

        assert_eq!(docked.displays.len(), 2);
        assert_eq!(docked.displays[1].connector, SECONDARY_INTERNAL_CONNECTOR);
        assert_eq!(docked.displays[1].current_mode.refresh_rate, 120.0);
        assert_eq!(docked.displays[1].scale, 1.25);
        assert_eq!(docked.displays[1].y, 960);
    }

    #[test]
    fn degraded_gnome_dock_mode_arguments_are_mode_less_and_only_used_without_layout_base() {
        assert_eq!(
            gnome_dock_mode_args(true, 1.66),
            string_args(&[
                "set",
                "--logical-monitor",
                "--primary",
                "--scale",
                "1.660000",
                "--monitor",
                PRIMARY_INTERNAL_CONNECTOR,
            ])
        );
        let detached_args = gnome_dock_mode_args(false, 1.66);
        assert_eq!(
            detached_args,
            string_args(&[
                "set",
                "--logical-monitor",
                "--primary",
                "--scale",
                "1.660000",
                "--monitor",
                PRIMARY_INTERNAL_CONNECTOR,
                "--logical-monitor",
                "--scale",
                "1.660000",
                "--monitor",
                SECONDARY_INTERNAL_CONNECTOR,
                "--below",
                PRIMARY_INTERNAL_CONNECTOR,
            ])
        );
        assert!(!detached_args.iter().any(|arg| arg == "--mode"));
    }

    #[test]
    fn degraded_kde_dock_mode_arguments_are_mode_less_and_only_used_without_layout_base() {
        assert_eq!(
            kde_dock_mode_args(true, 1200),
            vec![
                format!("output.{PRIMARY_INTERNAL_CONNECTOR}.enable"),
                format!("output.{SECONDARY_INTERNAL_CONNECTOR}.disable"),
            ]
        );
        let detached_args = kde_dock_mode_args(false, 1200);
        assert_eq!(
            detached_args,
            vec![
                format!("output.{PRIMARY_INTERNAL_CONNECTOR}.enable"),
                format!("output.{SECONDARY_INTERNAL_CONNECTOR}.enable"),
                format!("output.{PRIMARY_INTERNAL_CONNECTOR}.position.0,0"),
                format!("output.{SECONDARY_INTERNAL_CONNECTOR}.position.0,1200"),
            ]
        );
        assert!(!detached_args.iter().any(|arg| arg.contains(".mode.")));
    }

    #[test]
    fn degraded_niri_dock_mode_commands_are_mode_less_and_only_used_without_layout_base() {
        assert_eq!(
            niri_dock_mode_commands(true, 1200),
            vec![
                string_args(&["msg", "output", PRIMARY_INTERNAL_CONNECTOR, "on"]),
                string_args(&["msg", "output", SECONDARY_INTERNAL_CONNECTOR, "off"]),
            ]
        );
        let detached_commands = niri_dock_mode_commands(false, 1200);
        assert_eq!(
            detached_commands,
            vec![
                string_args(&["msg", "output", PRIMARY_INTERNAL_CONNECTOR, "on"]),
                string_args(&["msg", "output", SECONDARY_INTERNAL_CONNECTOR, "on"]),
                string_args(&[
                    "msg",
                    "output",
                    PRIMARY_INTERNAL_CONNECTOR,
                    "position",
                    "set",
                    "0",
                    "0",
                ]),
                string_args(&[
                    "msg",
                    "output",
                    SECONDARY_INTERNAL_CONNECTOR,
                    "position",
                    "set",
                    "0",
                    "1200",
                ]),
            ]
        );
        assert!(!detached_commands.iter().flatten().any(|arg| arg == "mode"));
    }

    #[test]
    fn detect_ready_backend_prefers_hint_when_ready() {
        let ready = detect_ready_backend_from(SessionBackend::Kde, |probe| {
            probe.backend == SessionBackend::Kde
        });
        assert_eq!(ready, SessionBackend::Kde);
    }

    #[test]
    fn backend_readiness_metadata_preserves_existing_commands() {
        let gnome = session::backend_probe(&SessionBackend::Gnome).expect("gnome probe");
        assert_eq!(gnome.readiness_program, "gdctl");
        assert_eq!(gnome.readiness_args, ["show"]);
        assert!(gnome.requires_gui_session);

        let kde = session::backend_probe(&SessionBackend::Kde).expect("kde probe");
        assert_eq!(kde.readiness_program, "kscreen-doctor");
        assert_eq!(kde.readiness_args, ["-j"]);
        assert!(kde.requires_gui_session);

        let niri = session::backend_probe(&SessionBackend::Niri).expect("niri probe");
        assert_eq!(niri.readiness_program, "niri");
        assert_eq!(niri.readiness_args, ["msg", "--json", "outputs"]);
        assert!(!niri.requires_gui_session);
    }

    #[test]
    fn detect_ready_backend_falls_through_to_other_ready_backend() {
        let ready = detect_ready_backend_from(SessionBackend::Unknown, |probe| {
            probe.backend == SessionBackend::Niri
        });
        assert_eq!(ready, SessionBackend::Niri);
    }

    #[test]
    fn detect_ready_backend_uses_hinted_order_then_fallback_metadata() {
        let mut seen = Vec::new();
        let ready = detect_ready_backend_from(SessionBackend::Kde, |probe| {
            seen.push(probe.backend);
            probe.backend == SessionBackend::Gnome
        });

        assert_eq!(ready, SessionBackend::Gnome);
        assert_eq!(
            seen,
            vec![
                SessionBackend::Kde,
                SessionBackend::Hyprland,
                SessionBackend::Niri,
                SessionBackend::Gnome,
            ]
        );
    }

    #[test]
    fn detect_ready_backend_returns_unknown_when_nothing_is_ready() {
        let ready = detect_ready_backend_from(SessionBackend::Gnome, |_| false);
        assert_eq!(ready, SessionBackend::Unknown);
    }

    #[tokio::test]
    async fn wait_for_ready_backend_keeps_retrying_after_initial_timeout() {
        let mut attempts = 0;
        let backend = wait_for_ready_backend_with(
            || SessionBackend::Kde,
            |probe| {
                attempts += 1;
                probe.backend == SessionBackend::Kde && attempts >= 3
            },
            Duration::from_millis(1),
            Duration::from_secs(60),
            Duration::from_millis(1),
        )
        .await;

        assert_eq!(backend, Some(SessionBackend::Kde));
        assert!(attempts >= 3);
    }

    #[tokio::test]
    async fn wait_for_ready_backend_gives_up_so_the_agent_can_restart() {
        let backend = wait_for_ready_backend_with(
            || SessionBackend::Hyprland,
            |_| false,
            Duration::from_millis(1),
            Duration::from_millis(20),
            Duration::from_millis(1),
        )
        .await;

        assert_eq!(backend, None);
    }

    fn dual_internal_layout(refresh_rate: f64) -> DisplayLayout {
        DisplayLayout {
            displays: vec![
                display(PRIMARY_INTERNAL_CONNECTOR, refresh_rate, 0, 0, true),
                display(SECONDARY_INTERNAL_CONNECTOR, refresh_rate, 0, 1200, false),
            ],
        }
    }

    fn display(connector: &str, refresh_rate: f64, x: i32, y: i32, primary: bool) -> DisplayInfo {
        let mode = DisplayMode {
            mode_id: format!("1920x1200@{refresh_rate}"),
            backend_mode_id: None,
            width: 1920,
            height: 1200,
            refresh_rate,
        };

        DisplayInfo {
            connector: connector.to_string(),
            width: mode.width,
            height: mode.height,
            refresh_rate: mode.refresh_rate,
            scale: 1.0,
            x,
            y,
            transform: 0,
            primary,
            current_mode: mode.clone(),
            available_modes: vec![mode],
            refresh_policy: RefreshPolicy::Fixed,
            supports_dynamic_refresh: false,
        }
    }

    #[test]
    fn table_mode_is_only_the_top_panel_upside_down() {
        let layout = |top: u32, bottom: Option<u32>| DisplayLayout {
            displays: std::iter::once(DisplayInfo { transform: top, ..display("eDP-1", 120.0, 0, 0, false) })
                .chain(bottom.map(|t| DisplayInfo { transform: t, ..display("eDP-2", 120.0, 0, 1080, true) }))
                .collect(),
        };
        assert!(rotation::is_table_mode(&layout(180, Some(0))));
        assert!(!rotation::is_table_mode(&layout(180, Some(180))), "the whole device turned");
        assert!(!rotation::is_table_mode(&layout(0, Some(0))));
        assert!(!rotation::is_table_mode(&layout(180, None)), "bottom panel off");
    }

    fn unique_test_socket_path(label: &str) -> PathBuf {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock before unix epoch")
            .as_nanos();
        std::env::temp_dir().join(format!("zenbook-duo-{label}-{nanos}-{id}.sock"))
    }
}
