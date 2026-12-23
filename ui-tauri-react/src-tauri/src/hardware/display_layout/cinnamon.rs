//! Cinnamon on X11, through the bundled gdctl for Muffin.
//!
//! Muffin differs from Mutter on Wayland in two ways: positions are in physical
//! pixels (layout mode 2, which cannot be changed), and all screens share one
//! whole-number scale. The rest of the app works in logical pixels, so
//! positions are converted here, on the way in and out.

use super::*;
use crate::runtime::compositor::GDCTL_MUFFIN;

pub(super) fn get_cinnamon_display_layout() -> Result<DisplayLayout, String> {
    gnome::gdctl_display_layout(GDCTL_MUFFIN).map(to_logical_positions)
}

pub(super) fn apply_cinnamon_display_layout(layout: &DisplayLayout) -> Result<(), String> {
    if layout.displays.is_empty() {
        return Err("No displays in layout".into());
    }
    let current = get_cinnamon_display_layout().ok();
    gnome::run_gdctl_set(GDCTL_MUFFIN, &cinnamon_set_args(layout, current.as_ref())?)
}

pub(super) fn set_cinnamon_orientation(orientation: &Orientation) -> Result<(), String> {
    gnome::set_gdctl_orientation(GDCTL_MUFFIN, orientation)
}

/// The nearest scale Muffin takes: a saved 1.67 or 1.5 becomes 2.
pub(crate) fn whole_scale(scale: f64) -> f64 {
    scale.round().clamp(1.0, 3.0)
}

fn shared_scale(layout: &DisplayLayout) -> f64 {
    layout
        .displays
        .iter()
        .find(|d| d.connector == PRIMARY_INTERNAL_CONNECTOR)
        .or_else(|| layout.displays.first())
        .map_or(1.0, |d| d.scale.max(0.1))
}

pub(super) fn to_logical_positions(mut layout: DisplayLayout) -> DisplayLayout {
    let scale = shared_scale(&layout);
    for display in &mut layout.displays {
        display.x = (display.x as f64 / scale).round() as i32;
        display.y = (display.y as f64 / scale).round() as i32;
    }
    layout
}

pub(super) fn cinnamon_set_args(
    layout: &DisplayLayout,
    current: Option<&DisplayLayout>,
) -> Result<Vec<String>, String> {
    let stacked_secondary = gnome::secondary_stacked_below_primary(layout).is_some();
    // Positions were made with the requested scale, so that one turns them back
    // into physical pixels, whatever whole scale is applied.
    let requested = shared_scale(layout);
    let mut physical = layout.clone();
    for display in &mut physical.displays {
        display.x = (display.x as f64 * requested).round() as i32;
        display.y = (display.y as f64 * requested).round() as i32;
        display.scale = whole_scale(requested);
    }

    // No --layout-mode: Muffin rejects it.
    let mut args = vec!["set".to_string()];
    args.extend(gnome::logical_monitor_args(&physical, current, stacked_secondary)?);
    Ok(args)
}
