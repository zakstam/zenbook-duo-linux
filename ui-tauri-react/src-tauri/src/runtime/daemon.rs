use std::fs;
use std::io;
use std::os::unix::fs::FileTypeExt;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

pub(crate) mod session_bridge;
mod notification_sink;
pub(crate) use notification_sink::notify_runtime_error;
use notification_sink::NotificationSink;
use session_bridge::SessionBridge;

use chrono::{Duration as ChronoDuration, Utc};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::RwLock;
use tokio::time::{timeout, Duration};

use crate::ipc::protocol::{
    DaemonRequest, DaemonResponse, Envelope, LifecyclePhase, SessionBackend, SessionCommand,
    SessionResponse, PROTOCOL_VERSION,
};
use crate::models::DaemonVersionInfo;
use crate::runtime::{logger, paths, router, service_control::ServiceController, state::RuntimeState};
use crate::{
    commands, hardware,
    models::{DisplayLayout, EventCategory, HardwareEvent, Orientation},
};

pub async fn run() -> Result<(), String> {
    crate::runtime::runtime_dir::ensure_target_user_runtime_dir()?;
    ensure_parent(paths::daemon_socket_path().as_path())
        .map_err(|e| format!("Failed to prepare daemon runtime dir: {e}"))?;
    remove_stale_socket(paths::daemon_socket_path().as_path());

    let listener = UnixListener::bind(paths::daemon_socket_path())
        .map_err(|e| format!("Failed to bind daemon socket: {e}"))?;
    configure_daemon_socket(paths::daemon_socket_path().as_path())
        .map_err(|e| format!("Failed to configure daemon socket: {e}"))?;
    let state = Arc::new(RwLock::new(initialize_state()));
    crate::runtime::key_overrides::publish(&state.read().await.settings.key_overrides);
    crate::runtime::bluetooth_hotkeys::start(state.clone());
    crate::runtime::monitor::start(state.clone());
    crate::runtime::logind::start(state.clone());
    crate::runtime::keyboard_battery::start(state.clone());
    crate::runtime::power::start(state.clone());

    loop {
        let (stream, _) = listener
            .accept()
            .await
            .map_err(|e| format!("Failed to accept daemon client: {e}"))?;
        let state = state.clone();
        tokio::spawn(async move {
            if let Err(err) = router::handle_client(stream, state).await {
                log::warn!("daemon client error: {err}");
            }
        });
    }
}

fn configure_daemon_socket(path: &Path) -> Result<(), String> {
    let uid = std::env::var("ZENBOOK_DUO_UID")
        .ok()
        .and_then(|value| value.parse::<u32>().ok());
    let gid = std::env::var("ZENBOOK_DUO_GID")
        .ok()
        .and_then(|value| value.parse::<u32>().ok());

    if let (Some(uid), Some(gid)) = (uid, gid) {
        let path_cstr = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())
            .map_err(|_| format!("Socket path contains interior NUL: {}", path.display()))?;
        let result = unsafe { libc::chown(path_cstr.as_ptr(), uid, gid) };
        if result != 0 {
            return Err(format!(
                "chown({}, {}, {}) failed: {}",
                path.display(),
                uid,
                gid,
                io::Error::last_os_error()
            ));
        }
    }

    fs::set_permissions(path, fs::Permissions::from_mode(0o660))
        .map_err(|e| format!("chmod {} failed: {e}", path.display()))?;

    Ok(())
}

fn initialize_state() -> RuntimeState {
    let mut state = RuntimeState::load();
    state.status = crate::runtime::probe::current_status();
    state.status.service_active = false;
    state.settings = commands::settings::load_settings_local();
    state.session_agent = Default::default();
    state.touch();
    persist_state(&state);
    let _ = logger::append_line("rust-daemon: initialized runtime state");
    state
}

pub(super) async fn dispatch_request(
    payload: DaemonRequest,
    state: Arc<RwLock<RuntimeState>>,
) -> DaemonResponse {
match payload {
    DaemonRequest::Ping => DaemonResponse::Pong,
    DaemonRequest::HandleLifecycle { phase } => match DisplayReplayPolicy::handle_lifecycle(&state, phase).await
    {
        Ok(()) => DaemonResponse::Ack,
        Err(message) => DaemonResponse::Error { message },
    },
    DaemonRequest::GetStatus => {
        let guard = state.read().await;
        let mut status = guard.status.clone();
        status.service_active = true;
        status.hardware_fn_lock = hardware::hid::captured_keyboard_seen();
        status.desktop = guard
            .session_agent
            .connected
            .then_some(guard.session_agent.backend)
            .flatten();
        DaemonResponse::Status { status }
    }
    DaemonRequest::GetVersion => DaemonResponse::Version {
        version: DaemonVersionInfo {
            version: env!("CARGO_PKG_VERSION").to_string(),
            protocol_version: PROTOCOL_VERSION,
        },
    },
    DaemonRequest::GetDisplayLayout => {
        match SessionBridge::request(state.clone(), SessionCommand::GetDisplayLayout, true).await {
            Ok(SessionResponse::DisplayLayout { layout }) => {
                DaemonResponse::DisplayLayout { layout }
            }
            Ok(SessionResponse::Error { message }) => DaemonResponse::Error { message },
            Ok(_) => DaemonResponse::Error {
                message: "Unexpected session-agent response while reading display layout"
                    .into(),
            },
            // The daemon has no desktop to ask; the caller reads it itself.
            Err(_) => DaemonResponse::Error {
                message: crate::ipc::protocol::SESSION_AGENT_NOT_CONNECTED.into(),
            },
        }
    }
    DaemonRequest::GetSettings => {
        let guard = state.read().await;
        DaemonResponse::Settings {
            settings: guard.settings.clone(),
        }
    }
    DaemonRequest::UsbMediaRemapStatus => DaemonResponse::UsbMediaRemapStatus {
        status: commands::usb_media_remap::get_status(),
    },
    DaemonRequest::SaveSettings { mut settings } => {
        crate::runtime::power::sanitize_settings(
            &mut settings,
            crate::runtime::power::ac_online(),
            crate::runtime::power::battery_percent(),
        );
        let applied = {
            let mut guard = state.write().await;
            crate::runtime::key_overrides::publish(&settings.key_overrides);
            guard.settings = settings;
            guard.touch();
            save_user_settings(&guard);
            persist_state(&guard);
            let snapshot = guard.settings.clone();
            drop(guard);
            crate::runtime::power::apply_settings(&snapshot)
        };
        crate::runtime::mic_led::refresh();
        match applied {
            Ok(()) => DaemonResponse::Ack,
            Err(message) => DaemonResponse::Error { message },
        }
    }
    DaemonRequest::GetPowerStatus => {
        let status = crate::runtime::power::get_status(&state).await;
        DaemonResponse::PowerStatus { status }
    }
    DaemonRequest::CyclePowerMode => match crate::runtime::power::cycle_mode(&state).await {
        Ok(status) => DaemonResponse::PowerStatus { status },
        Err(message) => DaemonResponse::Error { message },
    },
    DaemonRequest::SetPowerMode { mode } => {
        match crate::runtime::power::set_mode(&state, mode).await {
            Ok(status) => DaemonResponse::PowerStatus { status },
            Err(message) => DaemonResponse::Error { message },
        }
    }
    DaemonRequest::CycleBatteryMode => {
        match crate::runtime::power::cycle_battery_mode(&state).await {
            Ok(status) => DaemonResponse::PowerStatus { status },
            Err(message) => DaemonResponse::Error { message },
        }
    }
    DaemonRequest::SetBatteryMode { mode } => {
        match crate::runtime::power::set_battery_mode(&state, mode).await {
            Ok(status) => DaemonResponse::PowerStatus { status },
            Err(message) => DaemonResponse::Error { message },
        }
    }
    DaemonRequest::SetBacklight { level } => match hardware::hid::set_backlight(level) {
        Ok(()) => {
            crate::runtime::backlight_idle::level_set();
            let mut guard = state.write().await;
            guard.status.backlight_level = level;
            let _ = logger::append_line(format!(
                "rust-daemon: set backlight request -> {level}"
            ));
            guard.push_recent_event(HardwareEvent::info(
                EventCategory::Keyboard,
                format!("Backlight set to {level}"),
                "rust-daemon",
            ));
            guard.touch();
            persist_state(&guard);
            DaemonResponse::Ack
        }
        Err(message) => DaemonResponse::Error { message },
    },
    DaemonRequest::SetOrientation { orientation } => {
        apply_orientation(&state, orientation).await
    }
    DaemonRequest::SetFnLock { locked } => {
        crate::usb_media_remap_helper::save_fn_lock(locked);
        let mut guard = state.write().await;
        guard.status.fn_lock = locked;
        let _ = logger::append_line(format!(
            "rust-daemon: set Fn lock request -> {}",
            if locked { "on" } else { "off" }
        ));
        guard.touch();
        persist_state(&guard);
        DaemonResponse::Ack
    }
    DaemonRequest::SetMicMute { muted } => {
        let result = tokio::task::spawn_blocking(move || crate::runtime::mic_led::set_muted(muted))
            .await
            .map_err(|e| e.to_string())
            .and_then(|r| r);
        let mut guard = state.write().await;
        guard.status.mic_muted = Some(muted);
        let state_label = if muted { "muted" } else { "unmuted" };
        let _ = logger::append_line(match &result {
            Ok(()) => format!("rust-daemon: microphone {state_label}; mic LED set"),
            // Detached and asleep, or not connected: sent again on connect.
            Err(err) => format!("rust-daemon: microphone {state_label}; mic LED not set: {err}"),
        });
        guard.touch();
        // The settings app refreshes when the state file changes.
        persist_state(&guard);
        DaemonResponse::Ack
    }
    DaemonRequest::SetBacklightIdle { idle } => {
        let level = state.read().await.status.backlight_level;
        let result = tokio::task::spawn_blocking(move || {
            crate::runtime::backlight_idle::set_idle(idle, level)
        })
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r);
        match result {
            Ok(()) => DaemonResponse::Ack,
            Err(message) => DaemonResponse::Error { message },
        }
    }
    DaemonRequest::StepMicVolume { up } => {
        match forward_session_command(&state, SessionCommand::StepMicVolume { up }).await {
            Ok(()) => DaemonResponse::Ack,
            Err(message) => DaemonResponse::Error { message },
        }
    }
    DaemonRequest::ToggleSecondaryScreen => {
        // Same scale as the attach/detach layouts, so the toggle never rescales.
        let (scale, backend) = {
            let guard = state.read().await;
            (guard.settings.default_scale, guard.session_agent.backend)
        };
        // Elsewhere the key does nothing unless it is set to something in
        // Function Keys.
        if !matches!(backend, Some(SessionBackend::Gnome) | Some(SessionBackend::Kde)) {
            let _ = logger::append_line(format!(
                "rust-daemon: screen key ignored, the screen toggle is GNOME/KDE only (desktop {backend:?})"
            ));
            return DaemonResponse::Ack;
        }
        match forward_session_command(
            &state,
            SessionCommand::ToggleSecondaryScreen { scale },
        )
        .await
        {
            Ok(()) => DaemonResponse::Ack,
            Err(message) => DaemonResponse::Error { message },
        }
    }
    DaemonRequest::ApplyDisplayLayout { layout } => {
        apply_display_layout_request(&state, layout).await
    }
    DaemonRequest::UsbMediaRemapStart => {
        let _ = logger::append_line("rust-daemon: start usb media remap request");
        match commands::usb_media_remap::start_remap() {
            Ok(()) => DaemonResponse::Ack,
            Err(message) => DaemonResponse::Error { message },
        }
    }
    DaemonRequest::UsbMediaRemapStop => {
        let _ = logger::append_line("rust-daemon: stop usb media remap request");
        match commands::usb_media_remap::stop_remap() {
            Ok(()) => DaemonResponse::Ack,
            Err(message) => DaemonResponse::Error { message },
        }
    }
    DaemonRequest::UsbMediaRemapTogglePause => {
        let _ = logger::append_line("rust-daemon: toggle usb media remap pause request");
        match commands::usb_media_remap::toggle_pause() {
            Ok(()) => DaemonResponse::Ack,
            Err(message) => DaemonResponse::Error { message },
        }
    }
    DaemonRequest::RestartService => match ServiceController::restart_owned_services() {
        Ok(()) => DaemonResponse::Ack,
        Err(message) => DaemonResponse::Error { message },
    },
    DaemonRequest::RegisterSessionAgent {
        session_id,
        backend,
        socket_path,
    } => {
        match handle_session_registration(&state, session_id, backend, socket_path).await {
            Ok(()) => DaemonResponse::Ack,
            Err(message) => DaemonResponse::Error { message },
        }
    }
    DaemonRequest::AppendLog { line } => match logger::append_line(line) {
        Ok(()) => DaemonResponse::Ack,
        Err(message) => DaemonResponse::Error { message },
    },
    DaemonRequest::TailLogs { lines } => DaemonResponse::Logs {
        lines: hardware::sysfs::read_log_lines(lines),
    },
    DaemonRequest::ClearLogs => match logger::clear() {
        Ok(()) => DaemonResponse::Ack,
        Err(message) => DaemonResponse::Error { message },
    },
    DaemonRequest::GetRecentEvents { limit } => {
        let guard = state.read().await;
        let events = guard
            .recent_events
            .iter()
            .rev()
            .take(limit)
            .cloned()
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        DaemonResponse::Events { events }
    }
    DaemonRequest::ListTouchscreens => {
        let devices = hardware::touchscreen::list_touchscreens();
        DaemonResponse::Touchscreens { devices }
    }
    DaemonRequest::SetTouchscreenEnabled { connector, enabled } => {
        let devices = hardware::touchscreen::list_touchscreens();
        match devices.iter().find(|d| d.connector == connector) {
            Some(dev) => {
                match hardware::touchscreen::set_touchscreen_enabled(&dev.i2c_id, enabled) {
                    Ok(()) => {
                        let mut guard = state.write().await;
                        let disabled = &mut guard.settings.touchscreen_disabled;
                        if enabled {
                            disabled.retain(|c| c != &connector);
                        } else if !disabled.contains(&connector) {
                            disabled.push(connector);
                        }
                        guard.touch();
                        save_user_settings(&guard);
                        persist_state(&guard);
                        DaemonResponse::Ack
                    }
                    Err(message) => DaemonResponse::Error { message },
                }
            }
            None => DaemonResponse::Error {
                message: format!("No touchscreen found for connector {}", connector),
            },
        }
    }
    DaemonRequest::ToggleTouchscreens => match toggle_touchscreens(&state).await {
        Ok(()) => DaemonResponse::Ack,
        Err(message) => DaemonResponse::Error { message },
    },
}
}

pub(super) fn save_user_settings(state: &RuntimeState) {
    if let Err(err) = crate::commands::settings::save_settings_local(state.settings.clone()) {
        log::warn!("failed to save user settings: {err}");
        let _ = logger::append_line(format!("rust-daemon: failed to save settings: {err}"));
    }
}

/// The ASUS key: turn every touchscreen off when any is on, else all on.
async fn toggle_touchscreens(state: &Arc<RwLock<RuntimeState>>) -> Result<(), String> {
    let devices = hardware::touchscreen::list_touchscreens();
    if devices.is_empty() {
        return Err("No touchscreen found".into());
    }
    let enable = !devices.iter().any(|device| device.enabled);
    let mut first_error = None;
    for device in &devices {
        if device.enabled == enable {
            continue;
        }
        if let Err(err) =
            hardware::touchscreen::set_touchscreen_enabled(&device.i2c_id, enable)
        {
            log::warn!("failed to toggle touchscreen {}: {err}", device.connector);
            first_error.get_or_insert(err);
        }
    }
    let disabled: Vec<String> = hardware::touchscreen::list_touchscreens()
        .into_iter()
        .filter(|device| !device.enabled)
        .map(|device| device.connector)
        .collect();
    {
        let mut guard = state.write().await;
        guard.settings.touchscreen_disabled = disabled.clone();
        guard.touch();
        save_user_settings(&guard);
        persist_state(&guard);
        let _ = logger::append_line(format!(
            "rust-daemon: touchscreens toggled {} (disabled: {})",
            if enable { "on" } else { "off" },
            disabled.join(", ")
        ));
    }
    let _ = forward_session_command(state, SessionCommand::ShowTouchToast { enabled: enable }).await;
    match first_error {
        Some(err) => Err(err),
        None => Ok(()),
    }
}

fn ensure_parent(path: &Path) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    Ok(())
}

fn remove_stale_socket(path: &Path) {
    if let Ok(metadata) = fs::symlink_metadata(path) {
        if metadata.file_type().is_socket() {
            let _ = fs::remove_file(path);
        }
    }
}

pub(super) fn persist_state(state: &RuntimeState) {
    if let Err(err) = state.save() {
        log::warn!("failed to persist runtime state: {err}");
        let _ = logger::append_line(format!("rust-daemon: failed to persist state: {err}"));
    }
}

pub(crate) struct DisplayReplayPolicy;

impl DisplayReplayPolicy {
    async fn handle_lifecycle(state: &Arc<RwLock<RuntimeState>>, phase: LifecyclePhase) -> Result<(), String> {
        handle_lifecycle(state, phase).await
    }

    pub(crate) async fn handle_lid_closed_change(
        state: &Arc<RwLock<RuntimeState>>,
        lid_closed: bool,
    ) -> Result<(), String> {
        handle_lid_closed_change(state, lid_closed).await
    }
}

async fn handle_lifecycle(
    state: &Arc<RwLock<RuntimeState>>,
    phase: LifecyclePhase,
) -> Result<(), String> {
    match phase {
        LifecyclePhase::Pre | LifecyclePhase::Hibernate | LifecyclePhase::Shutdown => {
            logger::append_line(format!("rust-daemon: lifecycle -> {:?}", phase)).ok();
            if lifecycle_should_stop_usb_media_remap(&phase) {
                if let Err(err) = commands::usb_media_remap::stop_remap() {
                    log::warn!(
                        "failed to stop usb media remap for lifecycle {:?}: {err}",
                        phase
                    );
                    logger::append_line(format!(
                        "rust-daemon: lifecycle usb media remap stop skipped: {}",
                        err
                    ))
                    .ok();
                }
            }
            if let Some(warning) = hardware::hid::set_backlight_if_keyboard_present(0) {
                logger::append_line(format!("rust-daemon: lifecycle {:?}: {warning}", phase)).ok();
            }
            crate::runtime::mic_led::set_dark(true);

            let mut guard = state.write().await;
            guard.push_recent_event(HardwareEvent::info(
                EventCategory::Service,
                format!("Lifecycle event: {:?}", phase),
                "rust-daemon",
            ));
            guard.touch();
            persist_state(&guard);
            Ok(())
        }
        LifecyclePhase::Post | LifecyclePhase::Thaw | LifecyclePhase::Boot => {
            logger::append_line(format!("rust-daemon: lifecycle -> {:?}", phase)).ok();
            if lifecycle_should_queue_usb_media_remap_retry(&phase) {
                crate::runtime::monitor::queue_usb_media_remap_resume_retry(state.clone());
            }

            let (restore_level, scale) = {
                let guard = state.read().await;
                (guard.status.backlight_level, guard.settings.default_scale)
            };
            if let Some(warning) = hardware::hid::set_backlight_if_keyboard_present(restore_level) {
                logger::append_line(format!("rust-daemon: lifecycle {:?}: {warning}", phase)).ok();
            }
            crate::runtime::mic_led::set_dark(false);

            let refreshed = crate::runtime::probe::current_status();
            let attached = refreshed.keyboard_attached;

            {
                let mut guard = state.write().await;
                let previous_level = guard.status.backlight_level;
                guard.status = refreshed;
                guard.status.backlight_level = previous_level;
                guard.status.service_active = true;
                guard.push_recent_event(HardwareEvent::info(
                    EventCategory::Service,
                    format!("Lifecycle event: {:?}", phase),
                    "rust-daemon",
                ));
                guard.touch();
                persist_state(&guard);
            }

            // Restore touchscreen disabled state
            {
                let guard = state.read().await;
                let disabled = guard.settings.touchscreen_disabled.clone();
                drop(guard);
                for connector in &disabled {
                    let devices = hardware::touchscreen::list_touchscreens();
                    if let Some(dev) = devices.iter().find(|d| &d.connector == connector) {
                        if let Err(e) =
                            hardware::touchscreen::set_touchscreen_enabled(&dev.i2c_id, false)
                        {
                            eprintln!(
                                "rust-daemon: failed to restore touchscreen disabled for {}: {}",
                                connector, e
                            );
                        }
                    }
                }
            }

            refresh_lifecycle_display_mode(state, attached, scale).await
        }
    }
}

fn lifecycle_should_stop_usb_media_remap(phase: &LifecyclePhase) -> bool {
    matches!(
        phase,
        LifecyclePhase::Pre | LifecyclePhase::Hibernate | LifecyclePhase::Shutdown
    )
}

fn lifecycle_should_queue_usb_media_remap_retry(phase: &LifecyclePhase) -> bool {
    matches!(phase, LifecyclePhase::Post | LifecyclePhase::Thaw)
}

async fn refresh_lifecycle_display_mode(
    state: &Arc<RwLock<RuntimeState>>,
    attached: bool,
    scale: f64,
) -> Result<(), String> {
    match replay_current_display_mode_with_disconnect(state, attached, scale, false).await {
        Ok(()) => Ok(()),
        Err(err) if is_display_session_deferral(&err) => {
            logger::append_line(format!(
                "rust-daemon: lifecycle dock refresh deferred: {}",
                err
            ))
            .ok();
            queue_lifecycle_display_retry(state.clone());
            Ok(())
        }
        Err(err) => {
            NotificationSink::runtime_error(
                state,
                "Zenbook Duo Runtime Error",
                &format!("Lifecycle dock refresh skipped: {err}"),
            )
            .await;
            logger::append_line(format!(
                "rust-daemon: lifecycle dock refresh skipped: {}",
                err
            ))
            .ok();
            Ok(())
        }
    }
}

async fn handle_session_registration(
    state: &Arc<RwLock<RuntimeState>>,
    session_id: String,
    backend: crate::ipc::protocol::SessionBackend,
    socket_path: String,
) -> Result<(), String> {
    {
        let mut guard = state.write().await;
        guard.session_agent.connected = true;
        guard.session_agent.session_id = Some(session_id);
        guard.session_agent.backend = Some(backend);
        guard.session_agent.socket_path = Some(socket_path);
        guard.status.service_active = true;
        let _ = logger::append_line(format!(
            "rust-daemon: session agent registered ({:?})",
            guard.session_agent.backend
        ));
        guard.touch();
        persist_state(&guard);
    }

    let state = Arc::clone(state);
    tokio::spawn(async move {
        if let Err(err) = replay_current_display_mode_from_state(&state).await {
            if is_display_session_deferral(&err) {
                let _ = logger::append_line(format!(
                    "rust-daemon: session registration dock replay deferred: {}",
                    err
                ));
                queue_lifecycle_display_retry(state.clone());
                return;
            }

            log::warn!("session registration dock replay failed: {err}");
            NotificationSink::runtime_error(
                &state,
                "Zenbook Duo Runtime Error",
                &format!("Session registration dock replay skipped: {err}"),
            )
            .await;
            let _ = logger::append_line(format!(
                "rust-daemon: session registration dock replay skipped: {}",
                err
            ));
        }
    });

    Ok(())
}

pub(crate) async fn replay_current_display_mode(
    state: &Arc<RwLock<RuntimeState>>,
    attached: bool,
    scale: f64,
) -> Result<(), String> {
    replay_current_display_mode_with_disconnect(state, attached, scale, true).await
}

async fn current_display_replay_inputs(state: &Arc<RwLock<RuntimeState>>) -> (bool, f64) {
    let guard = state.read().await;
    (guard.status.keyboard_attached, guard.settings.default_scale)
}

async fn replay_current_display_mode_from_state(
    state: &Arc<RwLock<RuntimeState>>,
) -> Result<(), String> {
    let (attached, scale) = current_display_replay_inputs(state).await;
    replay_current_display_mode(state, attached, scale).await
}

async fn replay_current_display_mode_with_disconnect(
    state: &Arc<RwLock<RuntimeState>>,
    attached: bool,
    scale: f64,
    disconnect_on_failure: bool,
) -> Result<(), String> {
    let backend = state.read().await.session_agent.backend;
    let _ = logger::append_line(format!(
        "rust-daemon: display replay requested keyboard_attached={} scale={} backend={:?}",
        attached, scale, backend
    ));
    if attached && state.read().await.lid_closed {
        if apply_external_only_clamshell_layout(state, disconnect_on_failure).await? {
            let _ = logger::append_line(
                "rust-daemon: enforced external-only display layout while lid is closed",
            );
        } else {
            let _ = logger::append_line(
                "rust-daemon: skipped display replay while lid is closed and no external display is active",
            );
        }
        return Ok(());
    }

    let saved_layout = saved_layout_base(state).await;
    let exact_saved_layout = saved_layout
        .clone()
        .filter(|layout| saved_layout_matches_display_mode(layout, attached));

    let external_active = active_external_display_connected(state, attached).await;
    let saved_internal_only = saved_layout
        .as_ref()
        .map(layout_manages_only_internal_displays)
        .unwrap_or(true);
    if should_skip_internal_replay_for_external(backend, external_active, saved_internal_only) {
        let _ = logger::append_line(
            "rust-daemon: skipped internal display replay while an external display is active",
        );
        return Ok(());
    }

    // On GNOME the dock mode keeps external screens as they are, while a saved
    // layout of the panels alone would turn them off.
    let exact_saved_layout = exact_saved_layout.filter(|_| {
        !(external_active && saved_internal_only && backend == Some(SessionBackend::Gnome))
    });
    if let Some(layout) = exact_saved_layout {
        forward_session_command_with_disconnect(
            state,
            SessionCommand::ApplyDisplayLayout { layout },
            disconnect_on_failure,
        )
        .await?;
        // The dock mode path rotates after detaching; the saved layout is
        // upright, so turn it the way the Duo is held too.
        if !attached {
            if let Err(err) = forward_session_command_with_disconnect(
                state,
                SessionCommand::RotateToHeld,
                false,
            )
            .await
            {
                let _ = logger::append_line(format!(
                    "rust-daemon: rotating after detaching onto the saved layout failed: {err}"
                ));
            }
        }
        return Ok(());
    }

    replay_current_dock_mode_with_disconnect(
        state,
        attached,
        scale,
        saved_layout,
        disconnect_on_failure,
    )
    .await
}

fn should_skip_internal_replay_for_external(
    backend: Option<SessionBackend>,
    external_active: bool,
    saved_internal_only: bool,
) -> bool {
    // Hyprland applies outputs one by one, and the GNOME session agent adds the
    // external screens to the panel layout.
    external_active
        && saved_internal_only
        && !matches!(
            backend,
            Some(SessionBackend::Hyprland) | Some(SessionBackend::Gnome)
        )
}

pub(crate) async fn handle_lid_closed_change(
    state: &Arc<RwLock<RuntimeState>>,
    lid_closed: bool,
) -> Result<(), String> {
    let Some((attached, scale)) = record_lid_closed_state(state, lid_closed).await else {
        let _ = logger::append_line(format!(
            "rust-daemon: ignored duplicate lid {} signal",
            if lid_closed { "closed" } else { "opened" }
        ));
        return Ok(());
    };

    let result = apply_lid_display_state(state, lid_closed, attached, scale, true).await;
    if let Err(err) = &result {
        if is_display_session_deferral(err) {
            queue_lid_display_retry(state.clone(), lid_closed);
        }
    }
    result
}

async fn record_lid_closed_state(
    state: &Arc<RwLock<RuntimeState>>,
    lid_closed: bool,
) -> Option<(bool, f64)> {
    let mut guard = state.write().await;
    if guard.lid_closed == lid_closed {
        return None;
    }

    guard.lid_closed = lid_closed;
    guard.push_recent_event(HardwareEvent::info(
        EventCategory::Display,
        if lid_closed {
            "Lid closed"
        } else {
            "Lid opened"
        },
        "rust-daemon",
    ));
    guard.touch();
    persist_state(&guard);
    Some((guard.status.keyboard_attached, guard.settings.default_scale))
}

async fn apply_lid_display_state(
    state: &Arc<RwLock<RuntimeState>>,
    lid_closed: bool,
    attached: bool,
    scale: f64,
    log_transition: bool,
) -> Result<(), String> {
    if lid_closed {
        if apply_external_only_clamshell_layout(state, false).await? {
            if log_transition {
                let _ = logger::append_line(
                    "rust-daemon: lid closed with external display; applied external-only layout",
                );
            }
        } else if log_transition {
            let _ = logger::append_line(
                "rust-daemon: lid closed without an active external display; no display layout change applied",
            );
        }
        Ok(())
    } else {
        if log_transition {
            let _ =
                logger::append_line("rust-daemon: lid opened; replaying current dock display mode");
        }
        replay_current_display_mode_with_disconnect(state, attached, scale, false).await
    }
}

fn queue_lid_display_retry(state: Arc<RwLock<RuntimeState>>, lid_closed: bool) {
    tokio::spawn(async move {
        const RETRY_ATTEMPTS: usize = 6;
        const RETRY_DELAY: Duration = Duration::from_secs(1);

        for attempt in 1..=RETRY_ATTEMPTS {
            tokio::time::sleep(RETRY_DELAY).await;

            let (current_lid_closed, attached, scale) = {
                let guard = state.read().await;
                (
                    guard.lid_closed,
                    guard.status.keyboard_attached,
                    guard.settings.default_scale,
                )
            };
            if current_lid_closed != lid_closed {
                let _ = logger::append_line(
                    "rust-daemon: cancelled lid display retry after lid state changed",
                );
                return;
            }

            match apply_lid_display_state(&state, lid_closed, attached, scale, false).await {
                Ok(()) => {
                    let _ = logger::append_line(format!(
                        "rust-daemon: lid display retry succeeded on attempt {attempt}"
                    ));
                    return;
                }
                Err(err) if is_display_session_deferral(&err) => {
                    let _ = logger::append_line(format!(
                        "rust-daemon: lid display retry deferred on attempt {attempt}: {err}"
                    ));
                }
                Err(err) => {
                    log::warn!("lid display retry failed: {err}");
                    let _ = logger::append_line(format!(
                        "rust-daemon: lid display retry failed on attempt {attempt}: {err}"
                    ));
                    return;
                }
            }
        }
    });
}

pub(crate) fn queue_lifecycle_display_retry(state: Arc<RwLock<RuntimeState>>) {
    tokio::spawn(async move {
        const RETRY_ATTEMPTS: usize = 6;
        const RETRY_DELAY: Duration = Duration::from_secs(1);

        for attempt in 1..=RETRY_ATTEMPTS {
            tokio::time::sleep(RETRY_DELAY).await;

            let (attached, scale) = current_display_replay_inputs(&state).await;
            match replay_current_display_mode_with_disconnect(&state, attached, scale, false).await
            {
                Ok(()) => {
                    let _ = logger::append_line(format!(
                        "rust-daemon: lifecycle dock refresh retry succeeded on attempt {attempt}"
                    ));
                    return;
                }
                Err(err) if is_display_session_deferral(&err) => {
                    let _ = logger::append_line(format!(
                        "rust-daemon: lifecycle dock refresh retry deferred on attempt {attempt}: {err}"
                    ));
                }
                Err(err) => {
                    log::warn!("lifecycle dock refresh retry failed: {err}");
                    let _ = logger::append_line(format!(
                        "rust-daemon: lifecycle dock refresh retry failed on attempt {attempt}: {err}"
                    ));
                    return;
                }
            }
        }
    });
}

pub(crate) fn is_display_session_deferral(message: &str) -> bool {
    message == "No session agent registered"
        || message.starts_with("Timed out ")
        || message.starts_with("Failed to connect to session agent")
        || message == "Session agent closed before replying"
        || is_niri_socket_refused(message)
}

fn is_niri_socket_refused(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    message.contains("error connecting to the niri socket")
        && message.contains("connection refused")
}

async fn apply_external_only_clamshell_layout(
    state: &Arc<RwLock<RuntimeState>>,
    disconnect_on_failure: bool,
) -> Result<bool, String> {
    let current_layout =
        session_display_layout_result(state.clone(), disconnect_on_failure).await?;
    let Some(layout) = external_only_layout(&current_layout) else {
        return Ok(false);
    };

    forward_session_command_with_disconnect(
        state,
        SessionCommand::ApplyDisplayLayout { layout },
        disconnect_on_failure,
    )
    .await?;
    Ok(true)
}

fn external_only_layout(layout: &DisplayLayout) -> Option<DisplayLayout> {
    let mut displays: Vec<_> = layout
        .displays
        .iter()
        .filter(|display| !hardware::duo::is_internal_connector(&display.connector))
        .cloned()
        .collect();

    if displays.is_empty() {
        return None;
    }

    if !displays.iter().any(|display| display.primary) {
        displays[0].primary = true;
    }
    for display in displays.iter_mut().skip(1) {
        display.primary = false;
    }

    Some(DisplayLayout { displays })
}

async fn saved_layout_base(state: &Arc<RwLock<RuntimeState>>) -> Option<DisplayLayout> {
    state
        .read()
        .await
        .settings
        .saved_display_layout
        .clone()
        .filter(|layout| !layout.displays.is_empty())
}

fn saved_layout_matches_display_mode(layout: &DisplayLayout, attached: bool) -> bool {
    if attached {
        return layout.displays.len() == 1
            && layout
                .displays
                .iter()
                .any(|display| display.connector == hardware::duo::PRIMARY_INTERNAL_CONNECTOR);
    }

    let has_primary = layout
        .displays
        .iter()
        .any(|display| display.connector == hardware::duo::PRIMARY_INTERNAL_CONNECTOR);
    let has_secondary = layout
        .displays
        .iter()
        .any(|display| display.connector == hardware::duo::SECONDARY_INTERNAL_CONNECTOR);
    has_primary && has_secondary
}

fn layout_manages_only_internal_displays(layout: &DisplayLayout) -> bool {
    layout
        .displays
        .iter()
        .all(|display| hardware::duo::is_internal_connector(&display.connector))
}

fn layout_has_external_display(layout: &DisplayLayout) -> bool {
    layout
        .displays
        .iter()
        .any(|display| !hardware::duo::is_internal_connector(&display.connector))
}

async fn active_external_display_connected(
    state: &Arc<RwLock<RuntimeState>>,
    attached: bool,
) -> bool {
    let expected_internal_count = if attached { 1 } else { 2 };
    if state.read().await.status.monitor_count <= expected_internal_count {
        return false;
    }

    session_display_layout(state.clone())
        .await
        .as_ref()
        .is_some_and(layout_has_external_display)
}

async fn replay_current_dock_mode_with_disconnect(
    state: &Arc<RwLock<RuntimeState>>,
    attached: bool,
    scale: f64,
    layout: Option<DisplayLayout>,
    disconnect_on_failure: bool,
) -> Result<(), String> {
    forward_session_command_with_disconnect(
        state,
        SessionCommand::SetDockMode {
            attached,
            scale,
            layout,
        },
        disconnect_on_failure,
    )
    .await
}

pub(crate) async fn forward_session_command(
    state: &Arc<RwLock<RuntimeState>>,
    command: SessionCommand,
) -> Result<(), String> {
    forward_session_command_with_disconnect(state, command, true).await
}

async fn forward_session_command_with_disconnect(
    state: &Arc<RwLock<RuntimeState>>,
    command: SessionCommand,
    disconnect_on_failure: bool,
) -> Result<(), String> {
    match SessionBridge::request(state.clone(), command, disconnect_on_failure).await? {
        SessionResponse::Ack => Ok(()),
        SessionResponse::Error { message } => Err(message),
        SessionResponse::DisplayLayout { .. } => {
            Err("Unexpected display-layout response for command request".into())
        }
    }
}

pub(crate) async fn session_display_layout(
    state: Arc<RwLock<RuntimeState>>,
) -> Option<DisplayLayout> {
    session_display_layout_result(state, false).await.ok()
}

pub(crate) async fn session_display_layout_for_liveness(
    state: Arc<RwLock<RuntimeState>>,
) -> Option<DisplayLayout> {
    session_display_layout_result(state, true).await.ok()
}

async fn session_display_layout_result(
    state: Arc<RwLock<RuntimeState>>,
    disconnect_on_failure: bool,
) -> Result<DisplayLayout, String> {
    match session_bridge::request_session(
        state,
        SessionCommand::GetDisplayLayout,
        disconnect_on_failure,
    )
    .await?
    {
        SessionResponse::DisplayLayout { layout } => Ok(layout),
        SessionResponse::Error { message } => Err(message),
        SessionResponse::Ack => Err("Unexpected ack response for display-layout request".into()),
    }
}

async fn apply_orientation(
    state: &Arc<RwLock<RuntimeState>>,
    orientation: Orientation,
) -> DaemonResponse {
    match forward_session_command(
        state,
        SessionCommand::SetOrientation {
            orientation: orientation.clone(),
        },
    )
    .await
    {
        Ok(()) => {
            let mut guard = state.write().await;
            guard.status.orientation = orientation;
            let _ = logger::append_line(format!(
                "rust-daemon: applied orientation -> {:?}",
                guard.status.orientation
            ));
            guard.touch();
            persist_state(&guard);
            DaemonResponse::Ack
        }
        Err(message) => DaemonResponse::Error { message },
    }
}

async fn apply_display_layout_request(
    state: &Arc<RwLock<RuntimeState>>,
    layout: DisplayLayout,
) -> DaemonResponse {
    match forward_session_command(
        state,
        SessionCommand::ApplyDisplayLayout {
            layout: layout.clone(),
        },
    )
    .await
    {
        Ok(()) => {
            let mut guard = state.write().await;
            crate::runtime::probe::apply_layout_to_status(&mut guard.status, Some(&layout));
            let _ = logger::append_line(format!(
                "rust-daemon: applied display layout with {} displays",
                guard.status.monitor_count
            ));
            guard.touch();
            persist_state(&guard);
            DaemonResponse::Ack
        }
        Err(message) => DaemonResponse::Error { message },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hardware::duo::{PRIMARY_INTERNAL_CONNECTOR, SECONDARY_INTERNAL_CONNECTOR};
    use crate::ipc::protocol::SessionBackend;
    use crate::models::{DisplayInfo, DisplayLayout, DisplayMode, RefreshPolicy};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static NEXT_ID: AtomicU64 = AtomicU64::new(0);

    const NIRI_SOCKET_REFUSED: &str = "Error: error connecting to the niri socket\n\nCaused by:\n    Connection refused (os error 111)";

    async fn state_with_connected_session_agent(socket_path: &std::path::Path) -> Arc<RwLock<RuntimeState>> {
        let state = Arc::new(RwLock::new(RuntimeState::default()));
        {
            let mut guard = state.write().await;
            guard.session_agent.connected = true;
            guard.session_agent.socket_path = Some(socket_path.to_string_lossy().into_owned());
            guard.status.service_active = true;
        }
        state
    }

    #[tokio::test]
    async fn command_write_timeout_clears_dead_session_agent() {
        let socket_path = unique_test_socket_path("write-timeout-command");
        let state = state_with_connected_session_agent(&socket_path).await;

        let result: Result<(), String> = session_bridge::handle_session_write_timeout(
            &state,
            "Timed out writing session command",
            true,
        )
        .await;

        assert_eq!(
            result.expect_err("write timeout should fail"),
            "Timed out writing session command"
        );
        let guard = state.read().await;
        assert!(!guard.session_agent.connected);
        assert!(guard.session_agent.socket_path.is_none());
        assert!(!guard.status.service_active);
    }

    #[tokio::test]
    async fn newline_write_timeout_clears_dead_session_agent() {
        let socket_path = unique_test_socket_path("write-timeout-newline");
        let state = state_with_connected_session_agent(&socket_path).await;

        let result: Result<(), String> = session_bridge::handle_session_write_timeout(
            &state,
            "Timed out terminating session command",
            true,
        )
        .await;

        assert_eq!(
            result.expect_err("newline write timeout should fail"),
            "Timed out terminating session command"
        );
        let guard = state.read().await;
        assert!(!guard.session_agent.connected);
        assert!(guard.session_agent.socket_path.is_none());
        assert!(!guard.status.service_active);
    }

    #[tokio::test]
    async fn liveness_display_layout_probe_clears_dead_session_agent() {
        let socket_path = unique_test_socket_path("dead-session-agent");
        let state = Arc::new(RwLock::new(RuntimeState::default()));
        {
            let mut guard = state.write().await;
            guard.session_agent.connected = true;
            guard.session_agent.socket_path = Some(socket_path.to_string_lossy().into_owned());
            guard.status.service_active = true;
        }

        let layout = session_display_layout_for_liveness(state.clone()).await;

        assert!(layout.is_none());
        let guard = state.read().await;
        assert!(!guard.session_agent.connected);
        assert!(guard.session_agent.socket_path.is_none());
        assert!(!guard.status.service_active);
    }

    #[tokio::test]
    async fn get_status_names_the_desktop_only_while_the_session_agent_is_connected() {
        let state = Arc::new(RwLock::new(RuntimeState::default()));
        {
            let mut guard = state.write().await;
            guard.session_agent.connected = true;
            guard.session_agent.backend = Some(SessionBackend::Niri);
        }
        match dispatch_request(DaemonRequest::GetStatus, state.clone()).await {
            DaemonResponse::Status { status } => {
                assert_eq!(status.desktop, Some(SessionBackend::Niri))
            }
            other => panic!("unexpected response: {other:?}"),
        }

        state.write().await.session_agent.connected = false;
        match dispatch_request(DaemonRequest::GetStatus, state).await {
            DaemonResponse::Status { status } => assert_eq!(status.desktop, None),
            other => panic!("unexpected response: {other:?}"),
        }
    }

    #[tokio::test]
    async fn display_layout_without_a_session_agent_says_it_is_not_connected() {
        let state = Arc::new(RwLock::new(RuntimeState::default()));
        match dispatch_request(DaemonRequest::GetDisplayLayout, state).await {
            DaemonResponse::Error { message } => {
                assert_eq!(message, crate::ipc::protocol::SESSION_AGENT_NOT_CONNECTED)
            }
            other => panic!("unexpected response: {other:?}"),
        }
    }

    #[tokio::test]
    async fn screen_key_does_nothing_off_gnome_and_kde() {
        let state = Arc::new(RwLock::new(RuntimeState::default()));
        {
            let mut guard = state.write().await;
            guard.session_agent.connected = true;
            guard.session_agent.backend = Some(SessionBackend::Hyprland);
        }
        // No session socket: forwarding would fail, so an Ack means it was skipped.
        assert!(matches!(
            dispatch_request(DaemonRequest::ToggleSecondaryScreen, state).await,
            DaemonResponse::Ack
        ));
    }

    #[tokio::test]
    async fn get_status_reports_daemon_reachable_without_session_agent() {
        let state = Arc::new(RwLock::new(RuntimeState::default()));
        {
            let mut guard = state.write().await;
            guard.session_agent.connected = false;
            guard.status.service_active = false;
        }

        let response = dispatch_request(DaemonRequest::GetStatus, state).await;

        match response {
            DaemonResponse::Status { status } => assert!(status.service_active),
            other => panic!("unexpected response: {other:?}"),
        }
    }

    #[tokio::test]
    async fn apply_orientation_does_not_deadlock_and_updates_state() {
        let socket_path = unique_test_socket_path("orientation");
        let listener = UnixListener::bind(&socket_path).expect("bind test session socket");

        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept test session client");
            let (reader, mut writer) = stream.into_split();
            let mut lines = BufReader::new(reader).lines();
            let line = lines
                .next_line()
                .await
                .expect("read test request")
                .expect("session request line");
            let envelope: Envelope<SessionCommand> =
                serde_json::from_str(&line).expect("decode session request");
            match envelope.payload {
                SessionCommand::SetOrientation { orientation } => {
                    assert_eq!(orientation, Orientation::Left);
                }
                other => panic!("unexpected session command: {other:?}"),
            }
            let reply =
                serde_json::to_string(&Envelope::new(SessionResponse::Ack)).expect("encode ack");
            writer.write_all(reply.as_bytes()).await.expect("write ack");
            writer.write_all(b"\n").await.expect("terminate ack");
        });

        let state = Arc::new(RwLock::new(RuntimeState::default()));
        {
            let mut guard = state.write().await;
            guard.session_agent.connected = true;
            guard.session_agent.socket_path = Some(socket_path.to_string_lossy().into_owned());
        }

        let response = timeout(
            Duration::from_secs(1),
            apply_orientation(&state, Orientation::Left),
        )
        .await
        .expect("orientation request should not hang");

        assert!(matches!(response, DaemonResponse::Ack));
        assert_eq!(state.read().await.status.orientation, Orientation::Left);

        server.await.expect("join session server");
        let _ = fs::remove_file(&socket_path);
    }

    #[tokio::test]
    async fn display_replay_from_state_uses_current_attachment_and_scale() {
        let socket_path = unique_test_socket_path("replay-from-current-state");
        let listener = UnixListener::bind(&socket_path).expect("bind test session socket");

        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept test session client");
            let (reader, mut writer) = stream.into_split();
            let mut lines = BufReader::new(reader).lines();
            let line = lines
                .next_line()
                .await
                .expect("read test request")
                .expect("session request line");
            let envelope: Envelope<SessionCommand> =
                serde_json::from_str(&line).expect("decode session request");
            match envelope.payload {
                SessionCommand::SetDockMode {
                    attached,
                    scale,
                    layout,
                } => {
                    assert!(!attached);
                    assert_eq!(scale, 1.25);
                    assert!(layout.is_none());
                }
                other => panic!("unexpected session command: {other:?}"),
            }
            let reply =
                serde_json::to_string(&Envelope::new(SessionResponse::Ack)).expect("encode ack");
            writer.write_all(reply.as_bytes()).await.expect("write ack");
            writer.write_all(b"\n").await.expect("terminate ack");
        });

        let state = Arc::new(RwLock::new(RuntimeState::default()));
        {
            let mut guard = state.write().await;
            guard.session_agent.connected = true;
            guard.session_agent.socket_path = Some(socket_path.to_string_lossy().into_owned());
            guard.status.keyboard_attached = false;
            guard.settings.default_scale = 1.25;
        }

        replay_current_display_mode_from_state(&state)
            .await
            .expect("replay should succeed");

        server.await.expect("join session server");
        let _ = fs::remove_file(&socket_path);
    }

    #[tokio::test]
    async fn session_registration_replays_current_detached_dock_state() {
        let socket_path = unique_test_socket_path("register-detached");
        let listener = UnixListener::bind(&socket_path).expect("bind test session socket");

        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept test session client");
            let (reader, mut writer) = stream.into_split();
            let mut lines = BufReader::new(reader).lines();
            let line = lines
                .next_line()
                .await
                .expect("read test request")
                .expect("session request line");
            let envelope: Envelope<SessionCommand> =
                serde_json::from_str(&line).expect("decode session request");
            match envelope.payload {
                SessionCommand::SetDockMode {
                    attached,
                    scale,
                    layout,
                } => {
                    assert!(!attached);
                    assert_eq!(scale, 1.66);
                    assert!(layout.is_none());
                }
                other => panic!("unexpected session command: {other:?}"),
            }
            let reply =
                serde_json::to_string(&Envelope::new(SessionResponse::Ack)).expect("encode ack");
            writer.write_all(reply.as_bytes()).await.expect("write ack");
            writer.write_all(b"\n").await.expect("terminate ack");
        });

        let state = Arc::new(RwLock::new(RuntimeState::default()));
        {
            let mut guard = state.write().await;
            guard.status.keyboard_attached = false;
            guard.settings.default_scale = 1.66;
        }

        handle_session_registration(
            &state,
            "test-session".into(),
            SessionBackend::Gnome,
            socket_path.to_string_lossy().into_owned(),
        )
        .await
        .expect("registration should succeed");

        let guard = state.read().await;
        assert!(guard.session_agent.connected);
        assert_eq!(
            guard.session_agent.session_id.as_deref(),
            Some("test-session")
        );
        drop(guard);

        server.await.expect("join session server");
        let _ = fs::remove_file(&socket_path);
    }

    #[tokio::test]
    async fn detaching_onto_a_saved_layout_then_rotates_to_how_the_duo_is_held() {
        let socket_path = unique_test_socket_path("detached-saved-rotates");
        let listener = UnixListener::bind(&socket_path).expect("bind test session socket");

        let server = tokio::spawn(async move {
            let mut seen = Vec::new();
            for _ in 0..2 {
                let (stream, _) = listener.accept().await.expect("accept test session client");
                let (reader, mut writer) = stream.into_split();
                let line = BufReader::new(reader)
                    .lines()
                    .next_line()
                    .await
                    .expect("read test request")
                    .expect("session request line");
                let envelope: Envelope<SessionCommand> =
                    serde_json::from_str(&line).expect("decode session request");
                seen.push(match envelope.payload {
                    SessionCommand::ApplyDisplayLayout { .. } => "apply",
                    SessionCommand::RotateToHeld => "rotate",
                    other => panic!("unexpected session command: {other:?}"),
                });
                let reply = serde_json::to_string(&Envelope::new(SessionResponse::Ack))
                    .expect("encode ack");
                writer.write_all(reply.as_bytes()).await.expect("write ack");
                writer.write_all(b"\n").await.expect("terminate ack");
            }
            seen
        });

        let state = Arc::new(RwLock::new(RuntimeState::default()));
        {
            let mut guard = state.write().await;
            guard.session_agent.connected = true;
            guard.session_agent.backend = Some(SessionBackend::Hyprland);
            guard.session_agent.socket_path = Some(socket_path.to_string_lossy().into_owned());
            guard.status.monitor_count = 2;
            guard.settings.saved_display_layout = Some(DisplayLayout {
                displays: vec![display("eDP-1", 0, 0, true), display("eDP-2", 0, 1080, false)],
            });
        }

        replay_current_display_mode(&state, false, 5.0 / 3.0)
            .await
            .expect("replay should succeed");

        assert_eq!(server.await.expect("join session server"), vec!["apply", "rotate"]);
        let _ = fs::remove_file(&socket_path);
    }

    #[tokio::test]
    async fn attached_replay_does_not_apply_single_external_saved_layout_as_exact_match() {
        let socket_path = unique_test_socket_path("attached-single-external-saved");
        let listener = UnixListener::bind(&socket_path).expect("bind test session socket");

        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept test session client");
            let (reader, mut writer) = stream.into_split();
            let mut lines = BufReader::new(reader).lines();
            let line = lines
                .next_line()
                .await
                .expect("read test request")
                .expect("session request line");
            let envelope: Envelope<SessionCommand> =
                serde_json::from_str(&line).expect("decode session request");
            match envelope.payload {
                SessionCommand::SetDockMode {
                    attached,
                    layout,
                    ..
                } => {
                    assert!(attached);
                    assert_eq!(layout.expect("saved layout forwarded as dock base").displays[0].connector, "HDMI-A-1");
                }
                SessionCommand::ApplyDisplayLayout { layout } => {
                    panic!("single external layout should not be exact-applied: {layout:?}")
                }
                other => panic!("unexpected session command: {other:?}"),
            }
            let reply =
                serde_json::to_string(&Envelope::new(SessionResponse::Ack)).expect("encode ack");
            writer.write_all(reply.as_bytes()).await.expect("write ack");
            writer.write_all(b"\n").await.expect("terminate ack");
        });

        let state = Arc::new(RwLock::new(RuntimeState::default()));
        {
            let mut guard = state.write().await;
            guard.session_agent.connected = true;
            guard.session_agent.socket_path = Some(socket_path.to_string_lossy().into_owned());
            guard.status.keyboard_attached = true;
            guard.settings.saved_display_layout = Some(DisplayLayout {
                displays: vec![display("HDMI-A-1", 0, 0, true)],
            });
        }

        replay_current_display_mode(&state, true, 1.66)
            .await
            .expect("replay should succeed");

        server.await.expect("join session server");
        let _ = fs::remove_file(&socket_path);
    }

    #[tokio::test]
    async fn attached_replay_does_not_apply_secondary_only_saved_layout_as_exact_match() {
        let socket_path = unique_test_socket_path("attached-secondary-only-saved");
        let listener = UnixListener::bind(&socket_path).expect("bind test session socket");

        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept test session client");
            let (reader, mut writer) = stream.into_split();
            let mut lines = BufReader::new(reader).lines();
            let line = lines
                .next_line()
                .await
                .expect("read test request")
                .expect("session request line");
            let envelope: Envelope<SessionCommand> =
                serde_json::from_str(&line).expect("decode session request");
            match envelope.payload {
                SessionCommand::SetDockMode { attached, layout, .. } => {
                    assert!(attached);
                    assert_eq!(
                        layout.expect("saved layout forwarded as dock base").displays[0].connector,
                        SECONDARY_INTERNAL_CONNECTOR
                    );
                }
                SessionCommand::ApplyDisplayLayout { layout } => {
                    panic!("secondary-only layout should not be exact-applied: {layout:?}")
                }
                other => panic!("unexpected session command: {other:?}"),
            }
            let reply =
                serde_json::to_string(&Envelope::new(SessionResponse::Ack)).expect("encode ack");
            writer.write_all(reply.as_bytes()).await.expect("write ack");
            writer.write_all(b"\n").await.expect("terminate ack");
        });

        let state = Arc::new(RwLock::new(RuntimeState::default()));
        {
            let mut guard = state.write().await;
            guard.session_agent.connected = true;
            guard.session_agent.socket_path = Some(socket_path.to_string_lossy().into_owned());
            guard.status.keyboard_attached = true;
            guard.settings.saved_display_layout = Some(DisplayLayout {
                displays: vec![display(SECONDARY_INTERNAL_CONNECTOR, 0, 0, true)],
            });
        }

        replay_current_display_mode(&state, true, 1.66)
            .await
            .expect("replay should succeed");

        server.await.expect("join session server");
        let _ = fs::remove_file(&socket_path);
    }

    #[tokio::test]
    async fn session_registration_replays_saved_display_layout_when_detached() {
        let socket_path = unique_test_socket_path("register-saved-layout");
        let listener = UnixListener::bind(&socket_path).expect("bind test session socket");
        let saved_layout = dual_display_layout();

        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept test session client");
            let (reader, mut writer) = stream.into_split();
            let mut lines = BufReader::new(reader).lines();
            let line = lines
                .next_line()
                .await
                .expect("read test request")
                .expect("session request line");
            let envelope: Envelope<SessionCommand> =
                serde_json::from_str(&line).expect("decode session request");
            match envelope.payload {
                SessionCommand::ApplyDisplayLayout { layout } => {
                    assert_eq!(layout.displays.len(), 2);
                    assert_eq!(layout.displays[0].connector, PRIMARY_INTERNAL_CONNECTOR);
                    assert_eq!(layout.displays[1].connector, SECONDARY_INTERNAL_CONNECTOR);
                    assert_eq!(layout.displays[1].y, 1200);
                }
                other => panic!("unexpected session command: {other:?}"),
            }
            let reply =
                serde_json::to_string(&Envelope::new(SessionResponse::Ack)).expect("encode ack");
            writer.write_all(reply.as_bytes()).await.expect("write ack");
            writer.write_all(b"\n").await.expect("terminate ack");
        });

        let state = Arc::new(RwLock::new(RuntimeState::default()));
        {
            let mut guard = state.write().await;
            guard.status.keyboard_attached = false;
            guard.settings.default_scale = 1.66;
            guard.settings.saved_display_layout = Some(saved_layout);
        }

        handle_session_registration(
            &state,
            "test-session".into(),
            SessionBackend::Gnome,
            socket_path.to_string_lossy().into_owned(),
        )
        .await
        .expect("registration should succeed");

        server.await.expect("join session server");
        let _ = fs::remove_file(&socket_path);
    }

    #[tokio::test]
    async fn session_registration_passes_saved_layout_through_dock_replay_when_mode_shape_differs()
    {
        let socket_path = unique_test_socket_path("register-fallback-layout");
        let listener = UnixListener::bind(&socket_path).expect("bind test session socket");

        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept test session client");
            let (reader, mut writer) = stream.into_split();
            let mut lines = BufReader::new(reader).lines();
            let line = lines
                .next_line()
                .await
                .expect("read test request")
                .expect("session request line");
            let envelope: Envelope<SessionCommand> =
                serde_json::from_str(&line).expect("decode session request");
            match envelope.payload {
                SessionCommand::SetDockMode {
                    attached,
                    scale,
                    layout,
                } => {
                    assert!(attached);
                    assert_eq!(scale, 1.5);
                    let layout = layout.expect("fallback layout should be forwarded");
                    assert_eq!(layout.displays.len(), 2);
                    assert_eq!(layout.displays[0].current_mode.refresh_rate, 120.0);
                    assert_eq!(layout.displays[1].current_mode.refresh_rate, 120.0);
                }
                other => panic!("unexpected session command: {other:?}"),
            }
            let reply =
                serde_json::to_string(&Envelope::new(SessionResponse::Ack)).expect("encode ack");
            writer.write_all(reply.as_bytes()).await.expect("write ack");
            writer.write_all(b"\n").await.expect("terminate ack");
        });

        let state = Arc::new(RwLock::new(RuntimeState::default()));
        {
            let mut guard = state.write().await;
            guard.status.keyboard_attached = true;
            guard.settings.default_scale = 1.5;
            guard.settings.saved_display_layout = Some(dual_display_layout_with_refresh(120.0));
        }

        handle_session_registration(
            &state,
            "test-session".into(),
            SessionBackend::Gnome,
            socket_path.to_string_lossy().into_owned(),
        )
        .await
        .expect("registration should succeed");

        server.await.expect("join session server");
        let _ = fs::remove_file(&socket_path);
    }

    #[tokio::test]
    async fn niri_socket_refused_session_registration_replay_defers_and_retries() {
        let socket_path = unique_test_socket_path("register-niri-refused");
        let listener = UnixListener::bind(&socket_path).expect("bind test session socket");

        let server = tokio::spawn(async move {
            let (stream, _) = listener
                .accept()
                .await
                .expect("accept initial replay command");
            let (reader, mut writer) = stream.into_split();
            let mut lines = BufReader::new(reader).lines();
            let line = lines
                .next_line()
                .await
                .expect("read initial replay command")
                .expect("initial replay command line");
            let envelope: Envelope<SessionCommand> =
                serde_json::from_str(&line).expect("decode initial replay command");
            assert!(matches!(
                envelope.payload,
                SessionCommand::SetDockMode { .. }
            ));
            let reply = serde_json::to_string(&Envelope::new(SessionResponse::Error {
                message: NIRI_SOCKET_REFUSED.into(),
            }))
            .expect("encode niri refusal response");
            writer
                .write_all(reply.as_bytes())
                .await
                .expect("write niri refusal response");
            writer
                .write_all(b"\n")
                .await
                .expect("terminate niri refusal response");

            let (stream, _) = listener
                .accept()
                .await
                .expect("accept retry replay command");
            let (reader, mut writer) = stream.into_split();
            let mut lines = BufReader::new(reader).lines();
            let line = lines
                .next_line()
                .await
                .expect("read retry replay command")
                .expect("retry replay command line");
            let envelope: Envelope<SessionCommand> =
                serde_json::from_str(&line).expect("decode retry replay command");
            assert!(matches!(
                envelope.payload,
                SessionCommand::SetDockMode { .. }
            ));
            let reply =
                serde_json::to_string(&Envelope::new(SessionResponse::Ack)).expect("encode ack");
            writer.write_all(reply.as_bytes()).await.expect("write ack");
            writer.write_all(b"\n").await.expect("terminate ack");
        });

        let state = Arc::new(RwLock::new(RuntimeState::default()));
        {
            let mut guard = state.write().await;
            guard.status.keyboard_attached = true;
            guard.settings.default_scale = 1.5;
        }

        handle_session_registration(
            &state,
            "test-session".into(),
            SessionBackend::Niri,
            socket_path.to_string_lossy().into_owned(),
        )
        .await
        .expect("registration should succeed");

        assert!(state.read().await.session_agent.connected);

        timeout(Duration::from_secs(3), server)
            .await
            .expect("registration replay retry should finish")
            .expect("join retry server");
        let _ = fs::remove_file(&socket_path);
    }

    #[tokio::test]
    async fn replay_skips_internal_saved_layout_when_external_display_is_active() {
        let socket_path = unique_test_socket_path("replay-external-skip");
        let listener = UnixListener::bind(&socket_path).expect("bind test session socket");

        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept test session client");
            let (reader, mut writer) = stream.into_split();
            let mut lines = BufReader::new(reader).lines();
            let line = lines
                .next_line()
                .await
                .expect("read test request")
                .expect("session request line");
            let envelope: Envelope<SessionCommand> =
                serde_json::from_str(&line).expect("decode session request");
            assert!(matches!(envelope.payload, SessionCommand::GetDisplayLayout));
            let reply = serde_json::to_string(&Envelope::new(SessionResponse::DisplayLayout {
                layout: external_display_layout(),
            }))
            .expect("encode layout response");
            writer
                .write_all(reply.as_bytes())
                .await
                .expect("write layout");
            writer.write_all(b"\n").await.expect("terminate layout");
        });

        let state = Arc::new(RwLock::new(RuntimeState::default()));
        {
            let mut guard = state.write().await;
            guard.session_agent.connected = true;
            guard.session_agent.socket_path = Some(socket_path.to_string_lossy().into_owned());
            guard.status.keyboard_attached = false;
            guard.status.monitor_count = 3;
            guard.settings.saved_display_layout = Some(dual_display_layout());
        }

        timeout(
            Duration::from_secs(1),
            replay_current_display_mode(&state, false, 1.66),
        )
        .await
        .expect("display replay should not hang")
        .expect("external display should cause a safe no-op");

        server.await.expect("join session server");
        let _ = fs::remove_file(&socket_path);
    }

    #[tokio::test]
    async fn replay_applies_saved_external_layout_with_refresh_when_external_display_is_active() {
        let socket_path = unique_test_socket_path("replay-external-saved");
        let listener = UnixListener::bind(&socket_path).expect("bind test session socket");

        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept layout query client");
            let (reader, mut writer) = stream.into_split();
            let mut lines = BufReader::new(reader).lines();
            let line = lines
                .next_line()
                .await
                .expect("read layout query")
                .expect("layout query line");
            let envelope: Envelope<SessionCommand> =
                serde_json::from_str(&line).expect("decode layout query");
            assert!(matches!(envelope.payload, SessionCommand::GetDisplayLayout));
            let reply = serde_json::to_string(&Envelope::new(SessionResponse::DisplayLayout {
                layout: external_display_layout(),
            }))
            .expect("encode layout response");
            writer
                .write_all(reply.as_bytes())
                .await
                .expect("write layout");
            writer.write_all(b"\n").await.expect("terminate layout");

            let (stream, _) = listener.accept().await.expect("accept layout apply client");
            let (reader, mut writer) = stream.into_split();
            let mut lines = BufReader::new(reader).lines();
            let line = lines
                .next_line()
                .await
                .expect("read layout apply")
                .expect("layout apply line");
            let envelope: Envelope<SessionCommand> =
                serde_json::from_str(&line).expect("decode layout apply");
            match envelope.payload {
                SessionCommand::ApplyDisplayLayout { layout } => {
                    assert_eq!(layout.displays.len(), 3);
                    let external = layout
                        .displays
                        .iter()
                        .find(|display| display.connector == "HDMI-A-1")
                        .expect("external display should be preserved");
                    assert_eq!(external.current_mode.refresh_rate, 144.0);
                }
                other => panic!("unexpected session command: {other:?}"),
            }
            let reply =
                serde_json::to_string(&Envelope::new(SessionResponse::Ack)).expect("encode ack");
            writer.write_all(reply.as_bytes()).await.expect("write ack");
            writer.write_all(b"\n").await.expect("terminate ack");
        });

        let state = Arc::new(RwLock::new(RuntimeState::default()));
        {
            let mut guard = state.write().await;
            guard.session_agent.connected = true;
            guard.session_agent.socket_path = Some(socket_path.to_string_lossy().into_owned());
            guard.status.keyboard_attached = false;
            guard.status.monitor_count = 3;
            guard.settings.saved_display_layout = Some(external_display_layout_with_refresh(144.0));
        }

        timeout(
            Duration::from_secs(1),
            replay_current_display_mode(&state, false, 1.66),
        )
        .await
        .expect("display replay should not hang")
        .expect("saved external layout should apply");

        server.await.expect("join session server");
        let _ = fs::remove_file(&socket_path);
    }

    #[tokio::test]
    async fn lid_close_applies_external_only_layout() {
        let socket_path = unique_test_socket_path("lid-close-external");
        let listener = UnixListener::bind(&socket_path).expect("bind test session socket");

        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept layout query client");
            let (reader, mut writer) = stream.into_split();
            let mut lines = BufReader::new(reader).lines();
            let line = lines
                .next_line()
                .await
                .expect("read layout query")
                .expect("layout query line");
            let envelope: Envelope<SessionCommand> =
                serde_json::from_str(&line).expect("decode layout query");
            assert!(matches!(envelope.payload, SessionCommand::GetDisplayLayout));
            let reply = serde_json::to_string(&Envelope::new(SessionResponse::DisplayLayout {
                layout: external_display_layout(),
            }))
            .expect("encode layout response");
            writer
                .write_all(reply.as_bytes())
                .await
                .expect("write layout response");
            writer.write_all(b"\n").await.expect("terminate layout");

            let (stream, _) = listener.accept().await.expect("accept layout apply client");
            let (reader, mut writer) = stream.into_split();
            let mut lines = BufReader::new(reader).lines();
            let line = lines
                .next_line()
                .await
                .expect("read layout apply")
                .expect("layout apply line");
            let envelope: Envelope<SessionCommand> =
                serde_json::from_str(&line).expect("decode layout apply");
            match envelope.payload {
                SessionCommand::ApplyDisplayLayout { layout } => {
                    assert_eq!(layout.displays.len(), 1);
                    assert_eq!(layout.displays[0].connector, "HDMI-A-1");
                    assert!(layout.displays[0].primary);
                }
                other => panic!("unexpected session command: {other:?}"),
            }
            let reply =
                serde_json::to_string(&Envelope::new(SessionResponse::Ack)).expect("encode ack");
            writer.write_all(reply.as_bytes()).await.expect("write ack");
            writer.write_all(b"\n").await.expect("terminate ack");
        });

        let state = Arc::new(RwLock::new(RuntimeState::default()));
        {
            let mut guard = state.write().await;
            guard.session_agent.connected = true;
            guard.session_agent.socket_path = Some(socket_path.to_string_lossy().into_owned());
        }

        timeout(
            Duration::from_secs(1),
            handle_lid_closed_change(&state, true),
        )
        .await
        .expect("lid close handling should not hang")
        .expect("external-only layout should apply");

        assert!(state.read().await.lid_closed);

        server.await.expect("join session server");
        let _ = fs::remove_file(&socket_path);
    }

    #[tokio::test]
    async fn keyboard_detach_replays_dock_mode_even_when_lid_state_is_stale_closed() {
        let socket_path = unique_test_socket_path("detach-stale-lid-closed");
        let listener = UnixListener::bind(&socket_path).expect("bind test session socket");

        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept dock replay client");
            let (reader, mut writer) = stream.into_split();
            let mut lines = BufReader::new(reader).lines();
            let line = lines
                .next_line()
                .await
                .expect("read dock replay")
                .expect("dock replay line");
            let envelope: Envelope<SessionCommand> =
                serde_json::from_str(&line).expect("decode dock replay");
            match envelope.payload {
                SessionCommand::SetDockMode {
                    attached,
                    scale,
                    layout,
                } => {
                    assert!(!attached);
                    assert_eq!(scale, 1.5);
                    assert!(layout.is_none());
                }
                other => panic!("unexpected session command: {other:?}"),
            }
            let reply =
                serde_json::to_string(&Envelope::new(SessionResponse::Ack)).expect("encode ack");
            writer.write_all(reply.as_bytes()).await.expect("write ack");
            writer.write_all(b"\n").await.expect("terminate ack");
        });

        let state = Arc::new(RwLock::new(RuntimeState::default()));
        {
            let mut guard = state.write().await;
            guard.session_agent.connected = true;
            guard.session_agent.socket_path = Some(socket_path.to_string_lossy().into_owned());
            guard.lid_closed = true;
            guard.status.keyboard_attached = false;
            guard.settings.default_scale = 1.5;
        }

        timeout(
            Duration::from_secs(1),
            replay_current_display_mode(&state, false, 1.5),
        )
        .await
        .expect("detach replay should not hang")
        .expect("detach dock replay should succeed");

        server.await.expect("join session server");
        let _ = fs::remove_file(&socket_path);
    }

    #[tokio::test]
    async fn session_registration_does_not_reenable_internal_displays_when_lid_is_closed() {
        let socket_path = unique_test_socket_path("register-lid-closed");
        let listener = UnixListener::bind(&socket_path).expect("bind test session socket");

        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept layout query client");
            let (reader, mut writer) = stream.into_split();
            let mut lines = BufReader::new(reader).lines();
            let line = lines
                .next_line()
                .await
                .expect("read layout query")
                .expect("layout query line");
            let envelope: Envelope<SessionCommand> =
                serde_json::from_str(&line).expect("decode layout query");
            assert!(matches!(envelope.payload, SessionCommand::GetDisplayLayout));
            let reply = serde_json::to_string(&Envelope::new(SessionResponse::DisplayLayout {
                layout: external_display_layout(),
            }))
            .expect("encode layout response");
            writer
                .write_all(reply.as_bytes())
                .await
                .expect("write layout response");
            writer.write_all(b"\n").await.expect("terminate layout");

            let (stream, _) = listener.accept().await.expect("accept layout apply client");
            let (reader, mut writer) = stream.into_split();
            let mut lines = BufReader::new(reader).lines();
            let line = lines
                .next_line()
                .await
                .expect("read layout apply")
                .expect("layout apply line");
            let envelope: Envelope<SessionCommand> =
                serde_json::from_str(&line).expect("decode layout apply");
            match envelope.payload {
                SessionCommand::ApplyDisplayLayout { layout } => {
                    assert_eq!(layout.displays.len(), 1);
                    assert_eq!(layout.displays[0].connector, "HDMI-A-1");
                }
                other => panic!("unexpected session command: {other:?}"),
            }
            let reply =
                serde_json::to_string(&Envelope::new(SessionResponse::Ack)).expect("encode ack");
            writer.write_all(reply.as_bytes()).await.expect("write ack");
            writer.write_all(b"\n").await.expect("terminate ack");
        });

        let state = Arc::new(RwLock::new(RuntimeState::default()));
        {
            let mut guard = state.write().await;
            guard.lid_closed = true;
            guard.status.keyboard_attached = true;
            guard.settings.default_scale = 1.25;
        }

        handle_session_registration(
            &state,
            "test-session".into(),
            SessionBackend::Gnome,
            socket_path.to_string_lossy().into_owned(),
        )
        .await
        .expect("registration should succeed");

        server.await.expect("join session server");
        let _ = fs::remove_file(&socket_path);
    }

    #[tokio::test]
    async fn duplicate_lid_open_signal_is_ignored_without_display_replay() {
        let state = Arc::new(RwLock::new(RuntimeState::default()));
        {
            let mut guard = state.write().await;
            guard.session_agent.connected = true;
            guard.session_agent.socket_path = Some("/tmp/zenbook-duo-missing-session.sock".into());
            guard.lid_closed = false;
            guard.status.keyboard_attached = true;
            guard.settings.default_scale = 1.5;
        }

        handle_lid_closed_change(&state, false)
            .await
            .expect("duplicate lid-open signal should be ignored");

        let guard = state.read().await;
        assert!(!guard.lid_closed);
        assert!(guard.recent_events.is_empty());
    }

    #[tokio::test]
    async fn duplicate_lid_closed_signal_is_ignored_without_display_replay() {
        let state = Arc::new(RwLock::new(RuntimeState::default()));
        {
            let mut guard = state.write().await;
            guard.session_agent.connected = true;
            guard.session_agent.socket_path = Some("/tmp/zenbook-duo-missing-session.sock".into());
            guard.lid_closed = true;
        }

        handle_lid_closed_change(&state, true)
            .await
            .expect("duplicate lid-closed signal should be ignored");

        let guard = state.read().await;
        assert!(guard.lid_closed);
        assert!(guard.recent_events.is_empty());
    }

    #[tokio::test]
    async fn lid_open_replays_saved_layout_as_refresh_preserving_dock_base() {
        let socket_path = unique_test_socket_path("lid-open-replay");
        let listener = UnixListener::bind(&socket_path).expect("bind test session socket");

        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept replay client");
            let (reader, mut writer) = stream.into_split();
            let mut lines = BufReader::new(reader).lines();
            let line = lines
                .next_line()
                .await
                .expect("read replay request")
                .expect("replay request line");
            let envelope: Envelope<SessionCommand> =
                serde_json::from_str(&line).expect("decode replay request");
            match envelope.payload {
                SessionCommand::SetDockMode {
                    attached,
                    scale,
                    layout,
                } => {
                    assert!(attached);
                    assert_eq!(scale, 1.5);
                    let layout = layout.expect("saved layout should be forwarded as dock base");
                    assert_eq!(layout.displays.len(), 2);
                    assert_eq!(layout.displays[0].current_mode.refresh_rate, 120.0);
                    assert_eq!(layout.displays[1].current_mode.refresh_rate, 120.0);
                }
                other => panic!("unexpected session command: {other:?}"),
            }
            let reply =
                serde_json::to_string(&Envelope::new(SessionResponse::Ack)).expect("encode ack");
            writer.write_all(reply.as_bytes()).await.expect("write ack");
            writer.write_all(b"\n").await.expect("terminate ack");
        });

        let state = Arc::new(RwLock::new(RuntimeState::default()));
        {
            let mut guard = state.write().await;
            guard.session_agent.connected = true;
            guard.session_agent.socket_path = Some(socket_path.to_string_lossy().into_owned());
            guard.lid_closed = true;
            guard.status.keyboard_attached = true;
            guard.settings.default_scale = 1.5;
            guard.settings.saved_display_layout = Some(dual_display_layout_with_refresh(120.0));
        }

        timeout(
            Duration::from_secs(1),
            handle_lid_closed_change(&state, false),
        )
        .await
        .expect("lid open handling should not hang")
        .expect("dock replay should succeed");

        assert!(!state.read().await.lid_closed);

        server.await.expect("join session server");
        let _ = fs::remove_file(&socket_path);
    }

    #[tokio::test]
    async fn missing_session_agent_during_lid_transition_defers_without_disconnect() {
        let state = Arc::new(RwLock::new(RuntimeState::default()));
        {
            let mut guard = state.write().await;
            guard.status.service_active = true;
        }

        let result = handle_lid_closed_change(&state, true).await;

        assert_eq!(result, Err("No session agent registered".into()));
        assert!(is_display_session_deferral(
            result.as_ref().expect_err("lid update should defer")
        ));
        let guard = state.read().await;
        assert!(guard.lid_closed);
        assert!(guard.status.service_active);
    }

    #[tokio::test]
    async fn timed_out_lid_transition_keeps_session_agent_connected_and_retries() {
        let socket_path = unique_test_socket_path("lid-timeout-retry");
        let listener = UnixListener::bind(&socket_path).expect("bind test session socket");

        let server = tokio::spawn(async move {
            let (stream, _) = listener
                .accept()
                .await
                .expect("accept initial layout query client");
            let held_stream = stream;

            let (stream, _) = listener
                .accept()
                .await
                .expect("accept retry layout query client");
            let (reader, mut writer) = stream.into_split();
            let mut lines = BufReader::new(reader).lines();
            let line = lines
                .next_line()
                .await
                .expect("read retry layout query")
                .expect("retry layout query line");
            let envelope: Envelope<SessionCommand> =
                serde_json::from_str(&line).expect("decode retry layout query");
            assert!(matches!(envelope.payload, SessionCommand::GetDisplayLayout));
            let reply = serde_json::to_string(&Envelope::new(SessionResponse::DisplayLayout {
                layout: external_display_layout(),
            }))
            .expect("encode retry layout response");
            writer
                .write_all(reply.as_bytes())
                .await
                .expect("write retry layout response");
            writer
                .write_all(b"\n")
                .await
                .expect("terminate retry layout");

            let (stream, _) = listener
                .accept()
                .await
                .expect("accept retry layout apply client");
            let (reader, mut writer) = stream.into_split();
            let mut lines = BufReader::new(reader).lines();
            let line = lines
                .next_line()
                .await
                .expect("read retry layout apply")
                .expect("retry layout apply line");
            let envelope: Envelope<SessionCommand> =
                serde_json::from_str(&line).expect("decode retry layout apply");
            match envelope.payload {
                SessionCommand::ApplyDisplayLayout { layout } => {
                    assert_eq!(layout.displays.len(), 1);
                    assert_eq!(layout.displays[0].connector, "HDMI-A-1");
                }
                other => panic!("unexpected session command: {other:?}"),
            }
            let reply =
                serde_json::to_string(&Envelope::new(SessionResponse::Ack)).expect("encode ack");
            writer.write_all(reply.as_bytes()).await.expect("write ack");
            writer.write_all(b"\n").await.expect("terminate ack");

            drop(held_stream);
        });

        let state = Arc::new(RwLock::new(RuntimeState::default()));
        {
            let mut guard = state.write().await;
            guard.session_agent.connected = true;
            guard.session_agent.socket_path = Some(socket_path.to_string_lossy().into_owned());
            guard.status.service_active = true;
        }

        let result = timeout(
            Duration::from_secs(4),
            handle_lid_closed_change(&state, true),
        )
        .await
        .expect("lid close handling should return after the session timeout");

        assert_eq!(result, Err("Timed out waiting for session response".into()));
        assert!(is_display_session_deferral(
            result.as_ref().expect_err("lid update should defer")
        ));
        {
            let guard = state.read().await;
            assert!(guard.session_agent.connected);
            assert!(guard.status.service_active);
        }

        timeout(Duration::from_secs(5), server)
            .await
            .expect("lid retry should finish")
            .expect("join retry server");
        let _ = fs::remove_file(&socket_path);
    }

    #[tokio::test]
    async fn niri_socket_refused_lifecycle_refresh_defers_without_disconnect_and_retries() {
        let socket_path = unique_test_socket_path("lifecycle-niri-refused");
        let listener = UnixListener::bind(&socket_path).expect("bind test session socket");

        let server = tokio::spawn(async move {
            let (stream, _) = listener
                .accept()
                .await
                .expect("accept initial display command");
            let (reader, mut writer) = stream.into_split();
            let mut lines = BufReader::new(reader).lines();
            let line = lines
                .next_line()
                .await
                .expect("read initial display command")
                .expect("initial display command line");
            let envelope: Envelope<SessionCommand> =
                serde_json::from_str(&line).expect("decode initial display command");
            assert!(matches!(
                envelope.payload,
                SessionCommand::SetDockMode { .. }
            ));
            let reply = serde_json::to_string(&Envelope::new(SessionResponse::Error {
                message: NIRI_SOCKET_REFUSED.into(),
            }))
            .expect("encode niri refusal response");
            writer
                .write_all(reply.as_bytes())
                .await
                .expect("write niri refusal response");
            writer
                .write_all(b"\n")
                .await
                .expect("terminate niri refusal response");

            let (stream, _) = listener
                .accept()
                .await
                .expect("accept retry display command");
            let (reader, mut writer) = stream.into_split();
            let mut lines = BufReader::new(reader).lines();
            let line = lines
                .next_line()
                .await
                .expect("read retry display command")
                .expect("retry display command line");
            let envelope: Envelope<SessionCommand> =
                serde_json::from_str(&line).expect("decode retry display command");
            assert!(matches!(
                envelope.payload,
                SessionCommand::SetDockMode { .. }
            ));
            let reply =
                serde_json::to_string(&Envelope::new(SessionResponse::Ack)).expect("encode ack");
            writer.write_all(reply.as_bytes()).await.expect("write ack");
            writer.write_all(b"\n").await.expect("terminate ack");
        });

        let state = Arc::new(RwLock::new(RuntimeState::default()));
        {
            let mut guard = state.write().await;
            guard.session_agent.connected = true;
            guard.session_agent.socket_path = Some(socket_path.to_string_lossy().into_owned());
            guard.status.service_active = true;
        }

        refresh_lifecycle_display_mode(&state, true, 1.66)
            .await
            .expect("niri refusal should defer lifecycle refresh");

        let guard = state.read().await;
        assert!(guard.session_agent.connected);
        assert!(guard.status.service_active);
        drop(guard);

        timeout(Duration::from_secs(3), server)
            .await
            .expect("lifecycle niri retry should finish")
            .expect("join retry server");
        let _ = fs::remove_file(&socket_path);
    }

    #[tokio::test]
    async fn lifecycle_refresh_forwards_saved_layout_as_refresh_preserving_dock_base() {
        let socket_path = unique_test_socket_path("lifecycle-saved-layout");
        let listener = UnixListener::bind(&socket_path).expect("bind test session socket");

        let server = tokio::spawn(async move {
            let (stream, _) = listener
                .accept()
                .await
                .expect("accept lifecycle replay client");
            let (reader, mut writer) = stream.into_split();
            let mut lines = BufReader::new(reader).lines();
            let line = lines
                .next_line()
                .await
                .expect("read lifecycle replay request")
                .expect("lifecycle replay request line");
            let envelope: Envelope<SessionCommand> =
                serde_json::from_str(&line).expect("decode lifecycle replay request");
            match envelope.payload {
                SessionCommand::SetDockMode {
                    attached,
                    scale,
                    layout,
                } => {
                    assert!(attached);
                    assert_eq!(scale, 1.25);
                    let layout = layout.expect("saved layout should be forwarded as dock base");
                    assert_eq!(layout.displays.len(), 2);
                    assert!(layout
                        .displays
                        .iter()
                        .all(|display| display.current_mode.refresh_rate == 120.0));
                }
                other => panic!("unexpected session command: {other:?}"),
            }
            let reply =
                serde_json::to_string(&Envelope::new(SessionResponse::Ack)).expect("encode ack");
            writer.write_all(reply.as_bytes()).await.expect("write ack");
            writer.write_all(b"\n").await.expect("terminate ack");
        });

        let state = Arc::new(RwLock::new(RuntimeState::default()));
        {
            let mut guard = state.write().await;
            guard.session_agent.connected = true;
            guard.session_agent.socket_path = Some(socket_path.to_string_lossy().into_owned());
            guard.settings.saved_display_layout = Some(dual_display_layout_with_refresh(120.0));
        }

        timeout(
            Duration::from_secs(1),
            refresh_lifecycle_display_mode(&state, true, 1.25),
        )
        .await
        .expect("lifecycle replay should not hang")
        .expect("lifecycle replay should succeed");

        server.await.expect("join session server");
        let _ = fs::remove_file(&socket_path);
    }

    #[tokio::test]
    async fn lifecycle_display_timeout_defers_without_disconnect() {
        let socket_path = unique_test_socket_path("lifecycle-timeout");
        let listener = UnixListener::bind(&socket_path).expect("bind test session socket");

        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept test session client");
            let (_reader, _writer) = stream.into_split();
            tokio::time::sleep(Duration::from_secs(4)).await;
        });

        let state = Arc::new(RwLock::new(RuntimeState::default()));
        {
            let mut guard = state.write().await;
            guard.session_agent.connected = true;
            guard.session_agent.socket_path = Some(socket_path.to_string_lossy().into_owned());
            guard.status.service_active = true;
        }

        timeout(
            Duration::from_secs(4),
            refresh_lifecycle_display_mode(&state, true, 1.66),
        )
        .await
        .expect("lifecycle refresh should return after session timeout")
        .expect("retryable lifecycle refresh should be handled");

        let guard = state.read().await;
        assert!(guard.session_agent.connected);
        assert!(guard.status.service_active);
        drop(guard);

        server.abort();
        let _ = fs::remove_file(&socket_path);
    }

    #[test]
    fn niri_socket_refused_is_display_session_deferral_but_other_compositor_errors_are_not() {
        assert!(is_display_session_deferral(NIRI_SOCKET_REFUSED));
        assert!(!is_display_session_deferral("gdctl set failed"));
        assert!(!is_display_session_deferral(
            "Dynamic refresh is disabled on Niri because it is unstable on this hardware (eDP-1)"
        ));
    }

    #[test]
    fn retryable_session_disconnect_reasons_are_not_directly_notified() {
        assert!(!session_bridge::should_notify_session_agent_disconnect(
            "Timed out waiting for session response"
        ));
        assert!(!session_bridge::should_notify_session_agent_disconnect(
            "No session agent registered"
        ));
        assert!(session_bridge::should_notify_session_agent_disconnect(
            "Failed to decode session response"
        ));
    }

    #[tokio::test]
    async fn passive_display_layout_timeout_keeps_session_agent_connected() {
        let socket_path = unique_test_socket_path("passive-layout-timeout");
        let listener = UnixListener::bind(&socket_path).expect("bind test session socket");

        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept test session client");
            let (_reader, _writer) = stream.into_split();
            tokio::time::sleep(Duration::from_secs(4)).await;
        });

        let state = Arc::new(RwLock::new(RuntimeState::default()));
        {
            let mut guard = state.write().await;
            guard.session_agent.connected = true;
            guard.session_agent.socket_path = Some(socket_path.to_string_lossy().into_owned());
            guard.status.service_active = true;
        }

        let layout = timeout(
            Duration::from_secs(4),
            session_display_layout(state.clone()),
        )
        .await
        .expect("passive layout probe should return after session timeout");

        assert!(layout.is_none());
        let guard = state.read().await;
        assert!(guard.session_agent.connected);
        assert!(guard.status.service_active);
        drop(guard);

        server.abort();
        let _ = fs::remove_file(&socket_path);
    }

    #[tokio::test]
    async fn active_session_command_timeout_marks_session_agent_disconnected() {
        let socket_path = unique_test_socket_path("active-command-timeout");
        let listener = UnixListener::bind(&socket_path).expect("bind test session socket");

        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept test session client");
            let (_reader, _writer) = stream.into_split();
            tokio::time::sleep(Duration::from_secs(4)).await;
        });

        let state = Arc::new(RwLock::new(RuntimeState::default()));
        {
            let mut guard = state.write().await;
            guard.session_agent.connected = true;
            guard.session_agent.socket_path = Some(socket_path.to_string_lossy().into_owned());
            guard.status.service_active = true;
        }

        let result = timeout(
            Duration::from_secs(4),
            forward_session_command(
                &state,
                SessionCommand::SetDockMode {
                    attached: true,
                    scale: 1.66,
                    layout: None,
                },
            ),
        )
        .await
        .expect("active session command should return after session timeout");

        assert_eq!(result, Err("Timed out waiting for session response".into()));
        let guard = state.read().await;
        assert!(!guard.session_agent.connected);
        assert!(!guard.status.service_active);
        drop(guard);

        server.abort();
        let _ = fs::remove_file(&socket_path);
    }

    #[tokio::test]
    async fn session_registration_acknowledges_before_dock_replay_completes() {
        let socket_path = unique_test_socket_path("register-async");
        let listener = UnixListener::bind(&socket_path).expect("bind test session socket");

        let state = Arc::new(RwLock::new(RuntimeState::default()));
        {
            let mut guard = state.write().await;
            guard.status.keyboard_attached = true;
            guard.settings.default_scale = 1.5;
        }

        timeout(
            Duration::from_millis(500),
            handle_session_registration(
                &state,
                "test-session".into(),
                SessionBackend::Niri,
                socket_path.to_string_lossy().into_owned(),
            ),
        )
        .await
        .expect("registration should return before replay finishes")
        .expect("registration should succeed");

        let (stream, _) = timeout(Duration::from_secs(1), listener.accept())
            .await
            .expect("replay should connect after registration")
            .expect("accept replay connection");
        let (reader, mut writer) = stream.into_split();
        let mut lines = BufReader::new(reader).lines();
        let line = lines
            .next_line()
            .await
            .expect("read replay request")
            .expect("session request line");
        let envelope: Envelope<SessionCommand> =
            serde_json::from_str(&line).expect("decode session request");
        match envelope.payload {
            SessionCommand::SetDockMode {
                attached,
                scale,
                layout,
            } => {
                assert!(attached);
                assert_eq!(scale, 1.5);
                assert!(layout.is_none());
            }
            other => panic!("unexpected session command: {other:?}"),
        }
        let reply =
            serde_json::to_string(&Envelope::new(SessionResponse::Ack)).expect("encode ack");
        writer.write_all(reply.as_bytes()).await.expect("write ack");
        writer.write_all(b"\n").await.expect("terminate ack");

        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(state.read().await.session_agent.connected);

        let _ = fs::remove_file(&socket_path);
    }

    #[tokio::test]
    async fn session_registration_succeeds_even_if_dock_replay_fails() {
        let socket_path = unique_test_socket_path("register-fail");
        let listener = UnixListener::bind(&socket_path).expect("bind test session socket");

        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept test session client");
            let (reader, mut writer) = stream.into_split();
            let mut lines = BufReader::new(reader).lines();
            let line = lines
                .next_line()
                .await
                .expect("read test request")
                .expect("session request line");
            let envelope: Envelope<SessionCommand> =
                serde_json::from_str(&line).expect("decode session request");
            match envelope.payload {
                SessionCommand::SetDockMode {
                    attached,
                    scale,
                    layout,
                } => {
                    assert!(attached);
                    assert_eq!(scale, 2.0);
                    assert!(layout.is_none());
                }
                other => panic!("unexpected session command: {other:?}"),
            }
            let reply = serde_json::to_string(&Envelope::new(SessionResponse::Error {
                message: "display replay failed".into(),
            }))
            .expect("encode error");
            writer
                .write_all(reply.as_bytes())
                .await
                .expect("write error");
            writer.write_all(b"\n").await.expect("terminate error");
        });

        let state = Arc::new(RwLock::new(RuntimeState::default()));
        {
            let mut guard = state.write().await;
            guard.status.keyboard_attached = true;
            guard.settings.default_scale = 2.0;
        }

        let result = handle_session_registration(
            &state,
            "test-session".into(),
            SessionBackend::Kde,
            socket_path.to_string_lossy().into_owned(),
        )
        .await;

        assert!(
            result.is_ok(),
            "registration should ignore dock replay errors"
        );
        assert!(state.read().await.session_agent.connected);

        server.await.expect("join session server");
        let _ = fs::remove_file(&socket_path);
    }

    #[tokio::test]
    async fn session_registration_replays_current_attached_dock_state() {
        let socket_path = unique_test_socket_path("register-attached");
        let listener = UnixListener::bind(&socket_path).expect("bind test session socket");

        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept test session client");
            let (reader, mut writer) = stream.into_split();
            let mut lines = BufReader::new(reader).lines();
            let line = lines
                .next_line()
                .await
                .expect("read test request")
                .expect("session request line");
            let envelope: Envelope<SessionCommand> =
                serde_json::from_str(&line).expect("decode session request");
            match envelope.payload {
                SessionCommand::SetDockMode {
                    attached,
                    scale,
                    layout,
                } => {
                    assert!(attached);
                    assert_eq!(scale, 1.25);
                    assert!(layout.is_none());
                }
                other => panic!("unexpected session command: {other:?}"),
            }
            let reply =
                serde_json::to_string(&Envelope::new(SessionResponse::Ack)).expect("encode ack");
            writer.write_all(reply.as_bytes()).await.expect("write ack");
            writer.write_all(b"\n").await.expect("terminate ack");
        });

        let state = Arc::new(RwLock::new(RuntimeState::default()));
        {
            let mut guard = state.write().await;
            guard.status.keyboard_attached = true;
            guard.settings.default_scale = 1.25;
        }

        handle_session_registration(
            &state,
            "test-session".into(),
            SessionBackend::Niri,
            socket_path.to_string_lossy().into_owned(),
        )
        .await
        .expect("registration should succeed");

        assert!(state.read().await.session_agent.connected);

        server.await.expect("join session server");
        let _ = fs::remove_file(&socket_path);
    }

    #[tokio::test]
    async fn runtime_error_notification_forwards_show_notification_command() {
        let socket_path = unique_test_socket_path("notify-runtime-error");
        let listener = UnixListener::bind(&socket_path).expect("bind test session socket");

        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept test session client");
            let (reader, mut writer) = stream.into_split();
            let mut lines = BufReader::new(reader).lines();
            let line = lines
                .next_line()
                .await
                .expect("read test request")
                .expect("session request line");
            let envelope: Envelope<SessionCommand> =
                serde_json::from_str(&line).expect("decode session request");
            match envelope.payload {
                SessionCommand::ShowNotification {
                    title,
                    message,
                    urgent,
                } => {
                    assert_eq!(title, "Zenbook Duo Runtime Error");
                    assert_eq!(message, "Dock-mode replay skipped");
                    assert!(urgent);
                }
                other => panic!("unexpected session command: {other:?}"),
            }
            let reply =
                serde_json::to_string(&Envelope::new(SessionResponse::Ack)).expect("encode ack");
            writer.write_all(reply.as_bytes()).await.expect("write ack");
            writer.write_all(b"\n").await.expect("terminate ack");
        });

        let state = Arc::new(RwLock::new(RuntimeState::default()));
        {
            let mut guard = state.write().await;
            guard.session_agent.connected = true;
            guard.session_agent.socket_path = Some(socket_path.to_string_lossy().into_owned());
        }

        notification_sink::notify_runtime_error(
            &state,
            "Zenbook Duo Runtime Error",
            "Dock-mode replay skipped",
        )
        .await;

        server.await.expect("join session server");
        let _ = fs::remove_file(&socket_path);
    }

    #[tokio::test]
    async fn runtime_error_notification_suppresses_duplicate_messages() {
        let socket_path = unique_test_socket_path("notify-runtime-dedupe");
        let listener = UnixListener::bind(&socket_path).expect("bind test session socket");

        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept first test client");
            let (reader, mut writer) = stream.into_split();
            let mut lines = BufReader::new(reader).lines();
            let line = lines
                .next_line()
                .await
                .expect("read first request")
                .expect("first session request line");
            let envelope: Envelope<SessionCommand> =
                serde_json::from_str(&line).expect("decode first session request");
            assert!(matches!(
                envelope.payload,
                SessionCommand::ShowNotification { .. }
            ));
            let reply =
                serde_json::to_string(&Envelope::new(SessionResponse::Ack)).expect("encode ack");
            writer.write_all(reply.as_bytes()).await.expect("write ack");
            writer.write_all(b"\n").await.expect("terminate ack");

            timeout(Duration::from_millis(250), listener.accept())
                .await
                .expect_err("duplicate notification should be suppressed");
        });

        let state = Arc::new(RwLock::new(RuntimeState::default()));
        {
            let mut guard = state.write().await;
            guard.session_agent.connected = true;
            guard.session_agent.socket_path = Some(socket_path.to_string_lossy().into_owned());
        }

        notification_sink::notify_runtime_error(
            &state,
            "Zenbook Duo Runtime Error",
            "Session agent disconnected",
        )
        .await;
        notification_sink::notify_runtime_error(
            &state,
            "Zenbook Duo Runtime Error",
            "Session agent disconnected",
        )
        .await;

        server.await.expect("join session server");
        let _ = fs::remove_file(&socket_path);
    }

    #[test]
    fn retryable_display_session_errors_are_not_notifiable() {
        assert!(!notification_sink::should_notify_runtime_error(
            "Zenbook Duo Runtime Error",
            "Lifecycle dock refresh skipped: No session agent registered",
        ));
        assert!(!notification_sink::should_notify_runtime_error(
            "Zenbook Duo Runtime Error",
            "Display-mode policy action failed: No session agent registered",
        ));
        assert!(!notification_sink::should_notify_runtime_error(
            "Zenbook Duo Runtime Error",
            "Lifecycle dock refresh skipped: Timed out waiting for session response",
        ));
        assert!(!notification_sink::should_notify_runtime_error(
            "Zenbook Duo Runtime Error",
            "Display-mode policy action failed: Timed out waiting for session response",
        ));
        assert!(!notification_sink::should_notify_runtime_error(
            "Zenbook Duo Runtime Error",
            &format!("Lifecycle dock refresh skipped: {NIRI_SOCKET_REFUSED}"),
        ));
        assert!(!notification_sink::should_notify_runtime_error(
            "Zenbook Duo Runtime Error",
            &format!("Display-mode policy action failed: {NIRI_SOCKET_REFUSED}"),
        ));
        assert!(!notification_sink::should_notify_runtime_error(
            "Zenbook Duo Runtime Error",
            &format!("Session registration dock replay skipped: {NIRI_SOCKET_REFUSED}"),
        ));
        assert!(!notification_sink::should_notify_runtime_error(
            "Zenbook Duo Runtime Error",
            &format!("Lid state display update failed: {NIRI_SOCKET_REFUSED}"),
        ));
    }

    #[test]
    fn real_runtime_errors_remain_notifiable() {
        assert!(notification_sink::should_notify_runtime_error(
            "Zenbook Duo Runtime Error",
            "Display-mode policy action failed: gdctl set failed",
        ));
    }

    #[test]
    fn lifecycle_sleep_phases_stop_usb_media_remap_before_suspend() {
        assert!(lifecycle_should_stop_usb_media_remap(&LifecyclePhase::Pre));
        assert!(lifecycle_should_stop_usb_media_remap(
            &LifecyclePhase::Hibernate
        ));
        assert!(lifecycle_should_stop_usb_media_remap(
            &LifecyclePhase::Shutdown
        ));
        assert!(!lifecycle_should_stop_usb_media_remap(
            &LifecyclePhase::Post
        ));
        assert!(!lifecycle_should_stop_usb_media_remap(
            &LifecyclePhase::Thaw
        ));
        assert!(!lifecycle_should_stop_usb_media_remap(
            &LifecyclePhase::Boot
        ));
    }

    #[test]
    fn lifecycle_resume_phases_queue_usb_media_remap_retry() {
        assert!(lifecycle_should_queue_usb_media_remap_retry(
            &LifecyclePhase::Post
        ));
        assert!(lifecycle_should_queue_usb_media_remap_retry(
            &LifecyclePhase::Thaw
        ));
        assert!(!lifecycle_should_queue_usb_media_remap_retry(
            &LifecyclePhase::Pre
        ));
        assert!(!lifecycle_should_queue_usb_media_remap_retry(
            &LifecyclePhase::Hibernate
        ));
        assert!(!lifecycle_should_queue_usb_media_remap_retry(
            &LifecyclePhase::Boot
        ));
        assert!(!lifecycle_should_queue_usb_media_remap_retry(
            &LifecyclePhase::Shutdown
        ));
    }

    #[test]
    fn saved_layout_matching_respects_internal_dock_connectors() {
        let single = single_display_layout();
        let dual = dual_display_layout();
        let single_external = DisplayLayout {
            displays: vec![display("HDMI-A-1", 0, 0, true)],
        };
        let single_secondary = DisplayLayout {
            displays: vec![display(SECONDARY_INTERNAL_CONNECTOR, 0, 0, true)],
        };
        let primary_with_external = DisplayLayout {
            displays: vec![
                display(PRIMARY_INTERNAL_CONNECTOR, 0, 0, true),
                display("HDMI-A-1", 1920, 0, false),
            ],
        };

        assert!(saved_layout_matches_display_mode(&single, true));
        assert!(!saved_layout_matches_display_mode(&single, false));
        assert!(!saved_layout_matches_display_mode(&single_external, true));
        assert!(!saved_layout_matches_display_mode(&single_secondary, true));
        assert!(!saved_layout_matches_display_mode(&dual, true));
        assert!(saved_layout_matches_display_mode(&dual, false));
        assert!(!saved_layout_matches_display_mode(&primary_with_external, false));
    }

    #[test]
    fn hyprland_replay_is_not_skipped_when_external_output_is_active() {
        assert!(!should_skip_internal_replay_for_external(
            Some(SessionBackend::Hyprland),
            true,
            true,
        ));
    }

    #[test]
    fn full_layout_backends_keep_external_display_replay_guard() {
        for backend in [SessionBackend::Kde, SessionBackend::Niri] {
            assert!(should_skip_internal_replay_for_external(
                Some(backend),
                true,
                true,
            ));
        }
        assert!(!should_skip_internal_replay_for_external(
            Some(SessionBackend::Kde),
            false,
            true,
        ));
    }

    #[test]
    fn gnome_replay_is_not_skipped_when_external_output_is_active() {
        assert!(!should_skip_internal_replay_for_external(
            Some(SessionBackend::Gnome),
            true,
            true,
        ));
    }

    #[test]
    fn display_replay_helpers_detect_external_outputs() {
        let internal = dual_display_layout();
        let external = external_display_layout();

        assert!(layout_manages_only_internal_displays(&internal));
        assert!(!layout_has_external_display(&internal));
        assert!(!layout_manages_only_internal_displays(&external));
        assert!(layout_has_external_display(&external));
    }

    fn single_display_layout() -> DisplayLayout {
        DisplayLayout {
            displays: vec![display(PRIMARY_INTERNAL_CONNECTOR, 0, 0, true)],
        }
    }

    fn dual_display_layout() -> DisplayLayout {
        dual_display_layout_with_refresh(60.0)
    }

    fn dual_display_layout_with_refresh(refresh_rate: f64) -> DisplayLayout {
        DisplayLayout {
            displays: vec![
                display_with_refresh(PRIMARY_INTERNAL_CONNECTOR, 0, 0, true, refresh_rate),
                display_with_refresh(SECONDARY_INTERNAL_CONNECTOR, 0, 1200, false, refresh_rate),
            ],
        }
    }

    fn external_display_layout() -> DisplayLayout {
        external_display_layout_with_refresh(60.0)
    }

    fn external_display_layout_with_refresh(external_refresh_rate: f64) -> DisplayLayout {
        DisplayLayout {
            displays: vec![
                display(PRIMARY_INTERNAL_CONNECTOR, 0, 0, true),
                display(SECONDARY_INTERNAL_CONNECTOR, 0, 1200, false),
                display_with_refresh("HDMI-A-1", 1920, 0, false, external_refresh_rate),
            ],
        }
    }

    fn display(connector: &str, x: i32, y: i32, primary: bool) -> DisplayInfo {
        display_with_refresh(connector, x, y, primary, 60.0)
    }

    fn display_with_refresh(
        connector: &str,
        x: i32,
        y: i32,
        primary: bool,
        refresh_rate: f64,
    ) -> DisplayInfo {
        let mode = DisplayMode {
            mode_id: format!("{connector}-mode-{refresh_rate}"),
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

    fn unique_test_socket_path(label: &str) -> PathBuf {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock before unix epoch")
            .as_nanos();
        std::env::temp_dir().join(format!("zenbook-duo-{label}-{nanos}-{id}.sock"))
    }
}
