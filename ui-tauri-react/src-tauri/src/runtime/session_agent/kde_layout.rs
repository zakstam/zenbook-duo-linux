//! Re-applies the Duo's stacked panel layout when KDE/KScreen falls back to
//! its default side-by-side setup (login, hotplug, resume or display reset).

use std::time::{Duration, Instant};

use crate::hardware::duo::{PRIMARY_INTERNAL_CONNECTOR, SECONDARY_INTERNAL_CONNECTOR};
use crate::runtime::compositor;
use crate::runtime::session_agent::session_agent_log_warn;

const CHECK_INTERVAL: Duration = Duration::from_secs(2);
const FULL_CHECK_INTERVAL: Duration = Duration::from_secs(10);

pub(crate) async fn watch() -> Result<(), String> {
    let mut last_mtime = file_mtime();
    let mut last_attached = super::brightness_sync::keyboard_attached_from_runtime();
    let mut last_full_check = Instant::now() - FULL_CHECK_INTERVAL;

    loop {
        tokio::time::sleep(CHECK_INTERVAL).await;
        let mtime = file_mtime();
        let attached = super::brightness_sync::keyboard_attached_from_runtime();
        if mtime == last_mtime
            && attached == last_attached
            && last_full_check.elapsed() < FULL_CHECK_INTERVAL
        {
            continue;
        }
        last_attached = attached;
        last_full_check = Instant::now();

        let result = tokio::task::spawn_blocking(move || check_and_fix(attached))
            .await
            .map_err(|e| e.to_string())
            .and_then(|result| result);
        if let Err(err) = result {
            session_agent_log_warn(format!("KDE layout guard failed: {err}"));
        }
        // Applying the layout rewrites kwinoutputconfig.json.
        last_mtime = file_mtime();
    }
}

fn file_mtime() -> Option<std::time::SystemTime> {
    let path = crate::commands::settings::config_base_dir().join("kwinoutputconfig.json");
    std::fs::metadata(path).and_then(|meta| meta.modified()).ok()
}

fn check_and_fix(attached: bool) -> Result<(), String> {
    let value = compositor::kscreen_json()?;
    let outputs = compositor::kde_outputs_from_value(&value)?;
    let find = |name: &str| {
        outputs
            .iter()
            .find(|output| output.get("name").and_then(|v| v.as_str()) == Some(name))
    };
    let enabled = |output: Option<&serde_json::Value>| {
        output
            .and_then(|output| output.get("enabled"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    };
    let top = find(PRIMARY_INTERNAL_CONNECTOR);
    let bottom = find(SECONDARY_INTERNAL_CONNECTOR);
    let top_on = enabled(top);
    let bottom_on = enabled(bottom);

    let drift = if top_on && bottom_on {
        let top = top.expect("enabled output exists");
        let bottom = bottom.expect("enabled output exists");
        let rotation = |o: &serde_json::Value| {
            o.get("rotation").and_then(|v| v.as_i64()).unwrap_or(1)
        };
        if rotation(top) != 1 || rotation(bottom) != 1 {
            // Portrait or inverted layouts are placed by the rotation logic.
            false
        } else {
            let size = compositor::kde_output_logical_size_from_value(
                &value,
                PRIMARY_INTERNAL_CONNECTOR,
            )?;
            let pos = |o: &serde_json::Value| {
                (
                    o.get("pos")
                        .and_then(|p| p.get("x"))
                        .and_then(|v| v.as_i64())
                        .unwrap_or(0),
                    o.get("pos")
                        .and_then(|p| p.get("y"))
                        .and_then(|v| v.as_i64())
                        .unwrap_or(0),
                )
            };
            let (top_x, top_y) = pos(top);
            let (bottom_x, bottom_y) = pos(bottom);
            !(top_x == bottom_x && (bottom_y - (top_y + size.1)).abs() <= 1)
        }
    } else {
        false
    };

    if !drift {
        return Ok(());
    }
    session_agent_log_warn("KDE reset the Duo layout; re-applying the stacked panels");
    let scale = crate::commands::settings::load_settings_local().default_scale;
    super::apply_dock_layout_unrotated(attached, scale, None)?;
    super::apply_touch_mapping_best_effort(
        "KDE layout guard",
        crate::ipc::protocol::SessionBackend::Kde,
    );
    Ok(())
}
