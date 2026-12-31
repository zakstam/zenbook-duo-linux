//! The lower-screen key (right of F12) and KDE's Super+P selector.
//!
//! The lower-screen key toggles only the secondary (bottom) screen: off while
//! it is on, and back on below the primary screen while it is off.
//!
//! KDE's Super+P cycles the three visible layouts: both -> top only -> bottom
//! only -> both. The session agent shows a small clickable OSD while doing so.

use std::process::Command;
use std::sync::atomic::AtomicBool;

use crate::hardware::duo::{PRIMARY_INTERNAL_CONNECTOR, SECONDARY_INTERNAL_CONNECTOR};
use crate::ipc::protocol::SessionBackend;
use crate::models::DisplayLayout;
use crate::runtime::compositor;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ScreenTarget {
    TopOnly,
    BottomOnly,
    Both,
}

impl ScreenTarget {
    pub(crate) fn label(self) -> &'static str {
        match self {
            ScreenTarget::TopOnly => "Top screen only",
            ScreenTarget::BottomOnly => "Bottom screen only",
            ScreenTarget::Both => "Both screens",
        }
    }

    pub(crate) fn osd_arg(self) -> &'static str {
        match self {
            ScreenTarget::TopOnly => "top",
            ScreenTarget::BottomOnly => "bottom",
            ScreenTarget::Both => "both",
        }
    }

    pub(crate) fn from_osd_code(code: i32) -> Option<Self> {
        match code {
            1 => Some(ScreenTarget::TopOnly),
            2 => Some(ScreenTarget::BottomOnly),
            3 => Some(ScreenTarget::Both),
            _ => None,
        }
    }
}

/// Both -> top only -> bottom only -> both, and back to top only from no panels.
pub(crate) fn next_three_state_target(top_on: bool, bottom_on: bool) -> ScreenTarget {
    match (top_on, bottom_on) {
        (true, true) => ScreenTarget::TopOnly,
        (true, false) => ScreenTarget::BottomOnly,
        (false, true) => ScreenTarget::Both,
        (false, false) => ScreenTarget::TopOnly,
    }
}

/// Cycle one highlighted OSD option without changing the display.
pub(crate) fn next_osd_target(current: ScreenTarget) -> ScreenTarget {
    match current {
        ScreenTarget::TopOnly => ScreenTarget::BottomOnly,
        ScreenTarget::BottomOnly => ScreenTarget::Both,
        ScreenTarget::Both => ScreenTarget::TopOnly,
    }
}

/// What the next three-state step would be, without applying it.
pub(crate) fn preview_next_three_state() -> Result<ScreenTarget, String> {
    let backend = crate::runtime::session::detect_backend_from_env();
    let snapshot = panels_snapshot(backend)?;
    Ok(next_three_state_target(
        snapshot.top_on(),
        snapshot.bottom_on(),
    ))
}

pub(crate) fn screen_layout(
    base: &DisplayLayout,
    target: ScreenTarget,
    scale: f64,
) -> Option<DisplayLayout> {
    match target {
        ScreenTarget::TopOnly => {
            let mut both = super::dock_layout_from_base(base, false, scale)?;
            let index = both
                .displays
                .iter()
                .position(|display| display.connector == PRIMARY_INTERNAL_CONNECTOR)?;
            let primary = both.displays.remove(index);
            Some(DisplayLayout {
                displays: vec![primary],
            })
        }
        ScreenTarget::Both => super::dock_layout_from_base(base, false, scale),
        ScreenTarget::BottomOnly => {
            let both = super::dock_layout_from_base(base, false, scale)?;
            let mut bottom = both
                .displays
                .into_iter()
                .find(|display| display.connector == SECONDARY_INTERNAL_CONNECTOR)?;
            bottom.x = 0;
            bottom.y = 0;
            bottom.primary = true;
            Some(DisplayLayout {
                displays: vec![bottom],
            })
        }
    }
}

struct PanelsSnapshot {
    layout: DisplayLayout,
    active: Vec<String>,
    backend: SessionBackend,
}

impl PanelsSnapshot {
    fn top_on(&self) -> bool {
        self.active
            .iter()
            .any(|connector| connector == PRIMARY_INTERNAL_CONNECTOR)
    }

    fn bottom_on(&self) -> bool {
        self.active
            .iter()
            .any(|connector| connector == SECONDARY_INTERNAL_CONNECTOR)
    }
}

fn panels_snapshot(backend: SessionBackend) -> Result<PanelsSnapshot, String> {
    let active = match backend {
        SessionBackend::Gnome => gnome_active_connectors()?,
        SessionBackend::Kde => kde_active_connectors()?,
        _ => {
            return Err(
                "The lower-screen key and screen selector are only supported on GNOME and KDE"
                    .into(),
            )
        }
    };
    Ok(PanelsSnapshot {
        layout: crate::hardware::display_layout::get_display_layout()?,
        active,
        backend,
    })
}

fn apply_target(
    snapshot: &PanelsSnapshot,
    target: ScreenTarget,
    scale: f64,
) -> Result<(), String> {
    let panels = screen_layout(&snapshot.layout, target, scale)
        .ok_or_else(|| format!("No internal display layout for {}", target.label()))?;
    let next = super::external_screens::with_externals(panels, &snapshot.layout, &snapshot.active);
    crate::hardware::display_layout::apply_display_layout(&next)?;
    super::apply_touch_mapping_best_effort("screen cycle", snapshot.backend);
    Ok(())
}

/// The OSD was clicked: apply that state directly.
pub(crate) fn select_three_state(target: ScreenTarget) -> Result<(), String> {
    let backend = crate::runtime::session::detect_backend_from_env();
    let snapshot = panels_snapshot(backend)?;
    let scale = crate::commands::settings::load_settings_local().default_scale;
    apply_target(&snapshot, target, scale)
}

/// The lower-screen key: toggle only the secondary panel. Returns whether it
/// is now on.
pub(crate) fn toggle_secondary_screen(
    scale: f64,
    backend: SessionBackend,
) -> Result<bool, String> {
    let snapshot = panels_snapshot(backend)?;
    let was_on = snapshot.bottom_on();
    let target = if was_on {
        ScreenTarget::TopOnly
    } else {
        ScreenTarget::Both
    };
    apply_target(&snapshot, target, scale)?;
    Ok(!was_on)
}

/// Connectors that are part of a logical monitor, i.e. turned on.
pub(crate) fn gnome_active_connectors() -> Result<Vec<String>, String> {
    let output = Command::new("gdctl")
        .arg("show")
        .output()
        .map_err(|e| format!("Failed to run gdctl: {e}"))?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_string());
    }
    Ok(parse_active_connectors(&String::from_utf8_lossy(
        &output.stdout,
    )))
}

/// The connectors listed under "Logical monitors:" in `gdctl show`.
fn parse_active_connectors(output: &str) -> Vec<String> {
    output
        .lines()
        .skip_while(|line| !line.starts_with("Logical monitors"))
        .filter_map(|line| {
            let item = line.trim_start_matches(|c: char| !c.is_ascii_alphanumeric());
            let connector = item.split_whitespace().next()?;
            let looks_like_connector = connector.contains('-')
                && connector.chars().last().is_some_and(|c| c.is_ascii_digit());
            (looks_like_connector && item.contains('(')).then(|| connector.to_string())
        })
        .collect()
}

/// Whether KDE has the secondary internal panel enabled.
pub(crate) fn kde_secondary_screen_on() -> Result<bool, String> {
    Ok(kde_active_connectors()?
        .iter()
        .any(|connector| connector == SECONDARY_INTERNAL_CONNECTOR))
}

/// Outputs KDE has enabled.
pub(crate) fn kde_active_connectors() -> Result<Vec<String>, String> {
    let value = compositor::kscreen_json()?;
    Ok(compositor::kde_outputs_from_value(&value)?
        .iter()
        .filter(|output| {
            output
                .get("enabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
        })
        .filter_map(|output| {
            output
                .get("name")
                .and_then(|v| v.as_str())
                .map(String::from)
        })
        .collect())
}

/// Whether the screen key turned the screens off (Mutter power saving), as
/// opposed to GNOME after the screen-blank delay. The keyboard backlight
/// follows only the latter (see backlight_idle::watch_screen_power).
pub(crate) static PANELS_OFF_BY_KEY: AtomicBool = AtomicBool::new(false);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{DisplayInfo, DisplayMode, RefreshPolicy};

    #[test]
    fn three_state_cycle_goes_both_top_bottom_both() {
        assert_eq!(
            next_three_state_target(true, true),
            ScreenTarget::TopOnly
        );
        assert_eq!(
            next_three_state_target(true, false),
            ScreenTarget::BottomOnly
        );
        assert_eq!(next_three_state_target(false, true), ScreenTarget::Both);
        assert_eq!(next_three_state_target(false, false), ScreenTarget::TopOnly);
    }

    #[test]
    fn osd_selection_cycles_in_three_states() {
        assert_eq!(
            next_osd_target(ScreenTarget::TopOnly),
            ScreenTarget::BottomOnly
        );
        assert_eq!(
            next_osd_target(ScreenTarget::BottomOnly),
            ScreenTarget::Both
        );
        assert_eq!(next_osd_target(ScreenTarget::Both), ScreenTarget::TopOnly);
    }

    #[test]
    fn active_connectors_come_from_the_logical_monitors_only() {
        let output = "Monitors:\n├──Monitor eDP-1 (Built-in display)\n│  └──Vendor: SDC\n└──Monitor eDP-2 (Built-in display)\n\nLogical monitors:\n└──Logical monitor #1\n   ├──Position: (0, 0)\n   ├──Scale: 1.6666666269302368\n   ├──Primary: yes\n   └──Monitors: (1)\n       └──eDP-1 (Built-in display)\n";
        assert_eq!(parse_active_connectors(output), vec!["eDP-1".to_string()]);
        let both = format!("{output}└──Logical monitor #2\n   └──Monitors: (1)\n       └──eDP-2 (Built-in display)\n");
        assert_eq!(
            parse_active_connectors(&both),
            vec!["eDP-1".to_string(), "eDP-2".to_string()]
        );
    }

    fn panel(connector: &str, primary: bool, y: i32) -> DisplayInfo {
        let mode = DisplayMode {
            width: 2880,
            height: 1800,
            refresh_rate: 120.0,
            ..Default::default()
        };
        DisplayInfo {
            connector: connector.into(),
            width: 2880,
            height: 1800,
            refresh_rate: 120.0,
            scale: 1.666667,
            x: 0,
            y,
            transform: 0,
            primary,
            current_mode: mode.clone(),
            available_modes: vec![mode],
            refresh_policy: RefreshPolicy::default(),
            supports_dynamic_refresh: false,
        }
    }

    fn connectors(layout: &DisplayLayout) -> Vec<(String, bool, i32)> {
        layout
            .displays
            .iter()
            .map(|d| (d.connector.clone(), d.primary, d.y))
            .collect()
    }

    #[test]
    fn bottom_only_layout_puts_the_bottom_panel_at_the_origin() {
        let base = DisplayLayout {
            displays: vec![panel("eDP-1", true, 0), panel("eDP-2", false, 1080)],
        };
        let bottom = screen_layout(&base, ScreenTarget::BottomOnly, 1.666667).unwrap();
        assert_eq!(connectors(&bottom), vec![("eDP-2".to_string(), true, 0)]);
    }

    #[test]
    fn top_only_and_both_layouts_restore_the_top_panel_from_bottom_only() {
        let base = DisplayLayout {
            displays: vec![panel("eDP-2", true, 0)],
        };
        let top = screen_layout(&base, ScreenTarget::TopOnly, 1.666667).unwrap();
        assert_eq!(connectors(&top), vec![("eDP-1".to_string(), true, 0)]);
        let both = screen_layout(&base, ScreenTarget::Both, 1.666667).unwrap();
        assert_eq!(both.displays.len(), 2);
        assert_eq!(both.displays[0].connector, "eDP-1");
        assert_eq!(both.displays[1].connector, "eDP-2");
        assert!(both.displays[1].y > 0);
    }
}
