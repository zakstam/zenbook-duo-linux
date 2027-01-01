pub mod commands;
pub mod features;
pub mod hardware;
pub mod ipc;
pub mod models;
pub mod runtime;
pub mod usb_media_remap_helper;
mod watchers;

use tauri::{
    menu::{Menu, MenuItem, PredefinedMenuItem, Submenu},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    Manager,
};

use commands::events::create_event_buffer;

const TRAY_ID: &str = "zenbook-duo";
static ALLOW_EXIT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static WINDOW_READY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static WINDOW_PENDING_SHOW: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // WebKitGTK's DMABUF renderer costs ~100 MB more RSS on Wayland while
    // this mostly-static UI gains nothing from it; let users override it.
    if std::env::var_os("WAYLAND_DISPLAY").is_some()
        && std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_none()
    {
        std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
    }

    env_logger::init();

    let event_buffer = create_event_buffer();

    let app = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, argv, _cwd| {
            if argv.iter().any(|arg| arg == "--start-minimized") {
                return;
            }

            show_main_window(app);
        }))
        .plugin(tauri_plugin_shell::init())
        .manage(event_buffer.clone())
        .setup(move |app| {
            let handle = app.handle().clone();
            let start_minimized = std::env::args().any(|arg| arg == "--start-minimized");
            let settings = crate::commands::settings::load_settings_local();

            // No tray and no window means nothing to reopen: don't linger hidden.
            if start_minimized && settings.hide_tray_icon {
                std::process::exit(0);
            }

            // Build tray menu
            build_tray(&handle)?;
            apply_tray_visibility(&handle, !settings.hide_tray_icon);

            // Start background watchers
            watchers::start_all_watchers(&handle, event_buffer.clone());

            if !start_minimized {
                show_main_window(&handle);
            }

            Ok(())
        })
        .on_window_event(|window, event| {
            // Minimize to tray on close, unless the tray icon is hidden: then
            // closing the window is how the user quits.
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                if crate::commands::settings::load_settings_local().hide_tray_icon {
                    ALLOW_EXIT.store(true, std::sync::atomic::Ordering::SeqCst);
                } else {
                    api.prevent_close();
                    let _ = window.hide();
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::status::get_status,
            commands::backlight::get_backlight,
            commands::backlight::set_backlight,
            commands::backlight::get_panel_brightness,
            commands::backlight::set_panel_brightness,
            commands::display::get_monitor_names,
            commands::keyboard::set_fn_lock,
            commands::keyboard::open_keyboard_shortcuts,
            commands::display::get_display_layout,
            commands::display::apply_display_layout,
            commands::display::set_orientation,
            commands::service::is_service_active,
            commands::service::get_version_info,
            commands::service::restart_service,
            commands::settings::load_settings,
            commands::settings::save_settings,
            commands::theme::get_system_theme,
            commands::logs::read_log,
            commands::logs::clear_log,
            features::profiles::commands::list_profiles,
            features::profiles::commands::save_profile,
            features::profiles::commands::save_current_profile,
            features::profiles::commands::delete_profile,
            features::profiles::commands::activate_profile,
            commands::events::get_recent_events,
            commands::diagnostics::diag_list_evdev,
            commands::diagnostics::diag_capture_evdev,
            commands::diagnostics::diag_capture_evdev_multi,
            commands::diagnostics::diag_list_hid,
            commands::diagnostics::diag_read_report_descriptor,
            commands::diagnostics::diag_capture_hidraw_pkexec,
            commands::usb_media_remap::usb_media_remap_status,
            commands::usb_media_remap::usb_media_remap_start,
            commands::usb_media_remap::usb_media_remap_stop,
            commands::usb_media_remap::usb_media_remap_toggle_pause,
            commands::touchscreen::list_touchscreens,
            commands::touchscreen::set_touchscreen_enabled,
            ui_ready,
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application");

    // A tray app keeps running when its window is closed; only the tray Quit
    // action (code Some) should end the process.
    app.run(|_app, event| {
        if let tauri::RunEvent::ExitRequested { api, code, .. } = event {
            if code.is_none() && !ALLOW_EXIT.load(std::sync::atomic::Ordering::SeqCst) {
                api.prevent_exit();
            }
        }
    });
}

pub(crate) fn apply_tray_visibility(app: &tauri::AppHandle, visible: bool) {
    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        let _ = tray.set_visible(visible);
    }
}

/// Show the window, creating it on first use so a tray-only start does not
/// load a hidden WebKit view (kept for the rest of the process afterwards).
fn show_main_window(app: &tauri::AppHandle) {
    let ready = std::sync::atomic::Ordering::SeqCst;
    if let Some(window) = app.get_webview_window("main") {
        if WINDOW_READY.load(ready) {
            reveal_main_window(&window);
        } else {
            WINDOW_PENDING_SHOW.store(true, ready);
        }
        return;
    }

    let Some(config) = app.config().app.windows.first().cloned() else {
        log::error!("No main window config found");
        return;
    };
    match tauri::WebviewWindowBuilder::from_config(app, &config) {
        Ok(builder) => match builder.build() {
            Ok(_window) => {
                // Keep the window hidden until the frontend has loaded the
                // saved theme; showing it earlier flashes the default theme.
                WINDOW_PENDING_SHOW.store(true, ready);
            }
            Err(err) => log::error!("Failed to create main window: {err}"),
        },
        Err(err) => log::error!("Failed to prepare main window: {err}"),
    }
}

fn reveal_main_window(window: &tauri::WebviewWindow) {
    let _ = window.show();
    let _ = window.unminimize();
    let _ = window.set_focus();
}

#[tauri::command]
fn ui_ready(app: tauri::AppHandle) {
    let ordering = std::sync::atomic::Ordering::SeqCst;
    WINDOW_READY.store(true, ordering);
    if WINDOW_PENDING_SHOW.swap(false, ordering) {
        if let Some(window) = app.get_webview_window("main") {
            reveal_main_window(&window);
        }
    }
}

fn build_tray(app: &tauri::AppHandle) -> Result<(), Box<dyn std::error::Error>> {
    let show = MenuItem::with_id(app, "show", "Show Window", true, None::<&str>)?;
    let separator1 = PredefinedMenuItem::separator(app)?;

    let profile_docked = MenuItem::with_id(app, "profile_docked", "Docked", true, None::<&str>)?;
    let profile_tablet = MenuItem::with_id(app, "profile_tablet", "Tablet", true, None::<&str>)?;
    let profile_presentation = MenuItem::with_id(
        app,
        "profile_presentation",
        "Presentation",
        true,
        None::<&str>,
    )?;
    let profiles_submenu = Submenu::with_items(
        app,
        "Profiles",
        true,
        &[&profile_docked, &profile_tablet, &profile_presentation],
    )?;

    let bl_0 = MenuItem::with_id(app, "bl_0", "Backlight Off", true, None::<&str>)?;
    let bl_1 = MenuItem::with_id(app, "bl_1", "Backlight Low", true, None::<&str>)?;
    let bl_2 = MenuItem::with_id(app, "bl_2", "Backlight Medium", true, None::<&str>)?;
    let bl_3 = MenuItem::with_id(app, "bl_3", "Backlight High", true, None::<&str>)?;
    let backlight_submenu =
        Submenu::with_items(app, "Backlight", true, &[&bl_0, &bl_1, &bl_2, &bl_3])?;

    let separator2 = PredefinedMenuItem::separator(app)?;
    let usb_media_remap = MenuItem::with_id(
        app,
        "usb_media_remap",
        "Toggle USB Media Remap",
        true,
        None::<&str>,
    )?;
    let usb_media_remap_pause = MenuItem::with_id(
        app,
        "usb_media_remap_pause",
        "Pause/Resume Remap",
        true,
        None::<&str>,
    )?;
    let separator3 = PredefinedMenuItem::separator(app)?;
    let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;

    let menu = Menu::with_items(
        app,
        &[
            &show,
            &separator1,
            &profiles_submenu,
            &backlight_submenu,
            &separator2,
            &usb_media_remap,
            &usb_media_remap_pause,
            &separator3,
            &quit,
        ],
    )?;

    let tray_builder = TrayIconBuilder::with_id(TRAY_ID)
        .menu(&menu)
        .tooltip("Zenbook Duo Control")
        .on_menu_event(move |app, event| {
            let id = event.id().as_ref();
            match id {
                "show" => show_main_window(app),
                "quit" => {
                    app.exit(0);
                }
                "profile_docked" | "profile_tablet" | "profile_presentation" => {
                    let profile_id = id.strip_prefix("profile_").unwrap_or(id);
                    let _ = features::profiles::commands::activate_profile(profile_id.to_string());
                }
                id if id.starts_with("bl_") => {
                    if let Ok(level) = id[3..].parse::<u8>() {
                        let _ = commands::backlight::set_backlight_daemon_first(level);
                    }
                }
                "usb_media_remap" => {
                    let status = commands::usb_media_remap::daemon_first_status();
                    if status.running {
                        let _ = commands::usb_media_remap::daemon_first_stop();
                    } else {
                        let _ = commands::usb_media_remap::daemon_first_start();
                    }
                }
                "usb_media_remap_pause" => {
                    let _ = commands::usb_media_remap::daemon_first_toggle_pause();
                }
                _ => {}
            }
        });

    let tray_builder = if let Some(icon) = app.default_window_icon() {
        tray_builder.icon(icon.clone())
    } else {
        tray_builder
    };

    let _tray = tray_builder
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_main_window(tray.app_handle());
            }
        })
        .build(app)?;

    Ok(())
}
