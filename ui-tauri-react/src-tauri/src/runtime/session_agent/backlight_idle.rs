//! Keyboard backlight sleep: asks the idle monitor of GNOME (Mutter) or
//! Cinnamon (Muffin, the same interface under another name) to report when
//! there has been no input (keys, touchpad, mouse, touch) for the configured
//! time, and when input comes again, and tells the daemon, which turns the
//! keyboard backlight off and back on. Independently of that setting, the
//! backlight also goes off while the desktop has blanked the screens (power saving)
//! and comes back with them.

use std::time::Duration;

use futures_util::StreamExt;

use crate::ipc::protocol::{DaemonRequest, SessionBackend};
use crate::runtime::compositor;

/// How often a changed sleep time is picked up while waiting.
const SETTINGS_CHECK: Duration = Duration::from_secs(10);

/// Where the compositor's idle monitor and display power saving are on the
/// session bus. Each interface has the same name as its bus name.
#[derive(Debug, Clone, Copy)]
pub(crate) struct CompositorBus {
    idle_monitor: &'static str,
    idle_monitor_path: &'static str,
    display_config: &'static str,
    display_config_path: &'static str,
}

impl CompositorBus {
    /// None on desktops without these interfaces.
    pub(crate) fn for_backend(backend: SessionBackend) -> Option<Self> {
        match backend {
            SessionBackend::Gnome => Some(Self {
                idle_monitor: "org.gnome.Mutter.IdleMonitor",
                idle_monitor_path: "/org/gnome/Mutter/IdleMonitor/Core",
                display_config: "org.gnome.Mutter.DisplayConfig",
                display_config_path: "/org/gnome/Mutter/DisplayConfig",
            }),
            SessionBackend::Cinnamon => Some(Self {
                idle_monitor: "org.cinnamon.Muffin.IdleMonitor",
                idle_monitor_path: "/org/cinnamon/Muffin/IdleMonitor/Core",
                display_config: compositor::MUFFIN_DISPLAY_CONFIG,
                display_config_path: compositor::MUFFIN_DISPLAY_CONFIG_PATH,
            }),
            _ => None,
        }
    }
}

/// Why waiting for a watch ended.
#[derive(Debug, PartialEq, Eq)]
enum WatchEnd {
    Fired,
    SettingChanged,
    /// The compositor restarted (Cinnamon can, within an X11 session) and
    /// forgot its watches.
    Restarted,
}

fn idle_secs() -> u32 {
    crate::commands::settings::load_settings_local().keyboard_backlight_idle_secs
}

pub(crate) async fn watch(bus: CompositorBus) -> Result<(), String> {
    let connection = zbus::Connection::session()
        .await
        .map_err(|e| format!("session bus: {e}"))?;
    let monitor = zbus::Proxy::new(
        &connection,
        bus.idle_monitor,
        bus.idle_monitor_path,
        bus.idle_monitor,
    )
    .await
    .map_err(|e| format!("{}: {e}", bus.idle_monitor))?;
    let mut fired = monitor
        .receive_signal("WatchFired")
        .await
        .map_err(|e| format!("WatchFired: {e}"))?;
    let mut owners = monitor
        .receive_owner_changed()
        .await
        .map_err(|e| format!("IdleMonitor owner: {e}"))?;

    loop {
        let secs = idle_secs();
        if secs == 0 {
            tokio::time::sleep(SETTINGS_CHECK).await;
            continue;
        }
        let idle_watch: u32 = monitor
            .call("AddIdleWatch", &(u64::from(secs) * 1000))
            .await
            .map_err(|e| format!("AddIdleWatch: {e}"))?;
        let end = wait_for_watch(&mut fired, &mut owners, idle_watch, Some(secs)).await;
        let _: Result<(), _> = monitor.call("RemoveWatch", &idle_watch).await;
        if end != WatchEnd::Fired {
            continue; // Watch again, with the new sleep time or compositor.
        }

        // A user-active watch fires once, on the next input. If the compositor
        // restarts first, the backlight comes back and the wait starts over.
        let active_watch: u32 = monitor
            .call("AddUserActiveWatch", &())
            .await
            .map_err(|e| format!("AddUserActiveWatch: {e}"))?;
        report(true).await;
        wait_for_watch(&mut fired, &mut owners, active_watch, None).await;
        report(false).await;
    }
}

/// Waits until the watch fires or is lost. With `secs`, also gives up when the
/// sleep time setting no longer matches.
async fn wait_for_watch(
    fired: &mut zbus::proxy::SignalStream<'_>,
    owners: &mut zbus::proxy::OwnerChangedStream<'_>,
    watch: u32,
    secs: Option<u32>,
) -> WatchEnd {
    loop {
        tokio::select! {
            message = fired.next() => {
                let Some(message) = message else {
                    // The session bus went away; the session ends with it.
                    return std::future::pending().await;
                };
                if message.body().deserialize::<u32>().ok() == Some(watch) {
                    return WatchEnd::Fired;
                }
            }
            // None: it stopped; wait for the new one.
            Some(Some(_)) = owners.next() => return WatchEnd::Restarted,
            _ = tokio::time::sleep(SETTINGS_CHECK), if secs.is_some() => {
                if Some(idle_secs()) != secs {
                    return WatchEnd::SettingChanged;
                }
            }
        }
    }
}

/// Follows the compositor's display power saving: screens blanked (any mode but 0,
/// e.g. after the screen-blank delay) turn the keyboard backlight off too.
/// Not when the screen key turned them off: the keyboard is in use then. (On
/// Cinnamon the key uses X directly, so this never sees it.)
pub(crate) async fn watch_screen_power(bus: CompositorBus) -> Result<(), String> {
    let connection = zbus::Connection::session()
        .await
        .map_err(|e| format!("session bus: {e}"))?;
    let display_config = zbus::Proxy::new(
        &connection,
        bus.display_config,
        bus.display_config_path,
        bus.display_config,
    )
    .await
    .map_err(|e| format!("{}: {e}", bus.display_config))?;
    let mut changes = display_config
        .receive_property_changed::<i32>("PowerSaveMode")
        .await;
    let mut blanked = false;
    while let Some(change) = changes.next().await {
        let Ok(mode) = change.get().await else {
            continue;
        };
        let by_key = super::screen_cycle::PANELS_OFF_BY_KEY.load(std::sync::atomic::Ordering::SeqCst);
        if mode == 0 {
            super::screen_cycle::PANELS_OFF_BY_KEY.store(false, std::sync::atomic::Ordering::SeqCst);
        } else if by_key && !blanked {
            continue;
        }
        if (mode != 0) != blanked {
            blanked = mode != 0;
            report(blanked).await;
        }
    }
    Ok(())
}

async fn report(idle: bool) {
    let result = tokio::task::spawn_blocking(move || {
        crate::runtime::client::request(DaemonRequest::SetBacklightIdle { idle })
    })
    .await;
    if !matches!(result, Ok(Ok(crate::ipc::protocol::DaemonResponse::Ack))) {
        log::warn!("keyboard backlight sleep (idle={idle}) failed: {result:?}");
    }
}
