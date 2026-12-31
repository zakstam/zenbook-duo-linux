//! KDE's Share shortcut (Super+P) cycles the Duo's screens in three states:
//! both on -> top only -> bottom only -> both on, with a clickable OSD.
//!
//! KScreen owns Meta+P by default, so the session agent disables KScreen's
//! "Switch Display" action and registers its own KGlobalAccel action on
//! Meta+P. A quick tap applies the next state immediately. Holding opens the
//! OSD without changing the display: release and press again within 500 ms to
//! move the highlight, click an option with the mouse, and the highlighted
//! layout is applied only once the menu closes (idle for 500 ms).

use std::time::Duration;

use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::runtime::session_agent::screen_cycle::ScreenTarget;
use crate::runtime::session_agent::{kde_osd, screen_cycle, session_agent_log_warn};

const COMPONENT: &str = "zenbook-duo-cycle";
const ACTION: &str = "CycleScreens";
const COMPONENT_FRIENDLY: &str = "Zenbook Duo";
const ACTION_FRIENDLY: &str = "Cycle Screens";
const KSCREEN_COMPONENT: &str = "org.kde.kscreen.desktop";
const KSCREEN_ACTION: &str = "ShowOSD";
const KSCREEN_COMPONENT_FRIENDLY: &str = "Display Configuration";
const KSCREEN_ACTION_FRIENDLY: &str = "Switch Display";

/// Meta+P, as KGlobalAccel stores a QKeySequence (modifier bits | Qt key).
const META_P: [i32; 4] = [268435536, 0, 0, 0];
const SET_PRESENT_NO_AUTOLOADING: u32 = 2 | 4;
const NO_AUTOLOADING: u32 = 4;

/// Press shorter than this = tap (instant next state); longer = hold (OSD).
const HOLD_DELAY: Duration = Duration::from_millis(300);
/// Keep the open chooser alive this long after releasing Super+P, so a second
/// press can move the highlight before the menu closes and applies it.
const UNHELD_CLOSE_DELAY: Duration = Duration::from_millis(500);
const DISABLED_TIMER: Duration = Duration::from_secs(3600);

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
    let mut selection = ScreenTarget::Both;
    let hold_timer = tokio::time::sleep(DISABLED_TIMER);
    tokio::pin!(hold_timer);
    let close_timer = tokio::time::sleep(DISABLED_TIMER);
    tokio::pin!(close_timer);

    loop {
        tokio::select! {
            message = pressed.next() => {
                let Some(message) = message else {
                    return Err("KGlobalAccel pressed stream ended".into());
                };
                if !is_our_action(&message) || key_down {
                    continue;
                }
                key_down = true;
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
                if !is_our_action(&message) {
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
            result = osd_rx.recv() => {
                let Some((osd_generation, code)) = result else {
                    return Err("OSD result channel closed".into());
                };
                if osd_generation != generation {
                    continue;
                }
                osd_pid = None;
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

fn is_our_action(message: &zbus::Message) -> bool {
    matches!(
        message.body().deserialize::<(String, String, i64)>(),
        Ok((component, action, _)) if component == COMPONENT && action == ACTION
    )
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
