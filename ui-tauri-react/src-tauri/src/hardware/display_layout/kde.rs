use super::*;

fn kde_refresh_rate_hz(rate: f64) -> f64 {
    // Current kscreen JSON reports Hz; older versions reported milliHz.
    if rate > 1000.0 {
        rate / 1000.0
    } else {
        rate
    }
}

fn parse_kde_mode(value: &serde_json::Value) -> Option<DisplayMode> {
    let width = value
        .get("size")
        .and_then(|size| size.get("width"))
        .and_then(|v| v.as_u64())
        .or_else(|| value.get("width").and_then(|v| v.as_u64()))? as u32;
    let height = value
        .get("size")
        .and_then(|size| size.get("height"))
        .and_then(|v| v.as_u64())
        .or_else(|| value.get("height").and_then(|v| v.as_u64()))? as u32;
    let refresh_rate = value
        .get("refreshRate")
        .and_then(|v| v.as_f64())
        .map(kde_refresh_rate_hz)?;
    let backend_mode_id = value.get("id").and_then(|id| match id {
        serde_json::Value::String(id) => Some(id.clone()),
        serde_json::Value::Number(id) => Some(id.to_string()),
        _ => None,
    });
    Some(make_display_mode_with_backend_id(
        width,
        height,
        refresh_rate,
        backend_mode_id,
    ))
}

fn parse_kde_layout(value: &serde_json::Value) -> Result<DisplayLayout, String> {
    let outputs = compositor::kde_outputs_from_value(value)?;
    let mut displays = Vec::new();
    for output in outputs {
        if !output
            .get("enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            continue;
        }

        let connector = output
            .get("name")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "Missing KDE output name".to_string())?;
        let size = output
            .get("size")
            .and_then(|v| v.as_object())
            .ok_or_else(|| format!("Missing KDE size for {connector}"))?;
        let pos = output
            .get("pos")
            .and_then(|v| v.as_object())
            .ok_or_else(|| format!("Missing KDE position for {connector}"))?;
        let transform = kde_output_transform(&output);
        let scale = output.get("scale").and_then(|v| v.as_f64()).unwrap_or(1.0);
        let parsed_modes: Vec<DisplayMode> = output
            .get("modes")
            .and_then(|v| v.as_array())
            .map(|modes| modes.iter().filter_map(parse_kde_mode).collect())
            .unwrap_or_default();
        let current_mode_id = output.get("currentModeId").and_then(|id| match id {
            serde_json::Value::String(id) => Some(id.clone()),
            serde_json::Value::Number(id) => Some(id.to_string()),
            _ => None,
        });
        let current_mode = current_mode_id
            .as_deref()
            .and_then(|id| {
                parsed_modes
                    .iter()
                    .find(|mode| mode.backend_mode_id.as_deref() == Some(id))
                    .cloned()
            })
            .or_else(|| output.get("currentMode").and_then(parse_kde_mode))
            .unwrap_or_else(|| {
                make_display_mode(
                    size.get("width").and_then(|v| v.as_u64()).unwrap_or(0) as u32,
                    size.get("height").and_then(|v| v.as_u64()).unwrap_or(0) as u32,
                    output
                        .get("currentMode")
                        .and_then(|mode| mode.get("refreshRate"))
                        .and_then(|v| v.as_f64())
                        .map(kde_refresh_rate_hz)
                        .unwrap_or(60.0),
                )
            });
        let mut available_modes = dedupe_modes(if parsed_modes.is_empty() {
            vec![current_mode.clone()]
        } else {
            parsed_modes
        });
        if !available_modes
            .iter()
            .any(|mode| mode.mode_id == current_mode.mode_id)
        {
            available_modes.insert(0, current_mode.clone());
        }

        displays.push(DisplayInfo {
            connector: connector.to_string(),
            width: current_mode.width,
            height: current_mode.height,
            refresh_rate: current_mode.refresh_rate,
            scale,
            x: pos.get("x").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
            y: pos.get("y").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
            transform,
            primary: output.get("priority").and_then(|v| v.as_i64()).unwrap_or(0) == 1,
            current_mode,
            available_modes,
            refresh_policy: RefreshPolicy::Fixed,
            supports_dynamic_refresh: false,
        });
    }

    Ok(DisplayLayout { displays })
}

pub(super) fn get_kde_display_layout() -> Result<DisplayLayout, String> {
    parse_kde_layout(&compositor::kscreen_json()?)
}

/// KScreen's `rotation` field is a numeric enum (None=1, Left=2, Inverted=4,
/// Right=8); older JSON used the names. Returns degrees clockwise.
fn kde_output_transform(output: &serde_json::Value) -> u32 {
    match output.get("rotation") {
        Some(serde_json::Value::Number(value)) => match value.as_i64() {
            Some(8) => 90,
            Some(4) => 180,
            Some(2) => 270,
            _ => 0,
        },
        Some(serde_json::Value::String(rotation)) => match rotation.as_str() {
            "right" => 90,
            "inverted" => 180,
            "left" => 270,
            _ => 0,
        },
        _ => 0,
    }
}

fn kde_apply_args(
    layout: &DisplayLayout,
    available_outputs: &[String],
) -> Result<Vec<String>, String> {
    if layout.displays.is_empty() {
        return Err("No displays in layout".into());
    }

    let mut args: Vec<String> = Vec::new();
    for connector in omitted_output_names(layout, available_outputs) {
        args.push(format!("output.{connector}.disable"));
    }

    let primary_index = layout
        .displays
        .iter()
        .position(|display| display.primary)
        .unwrap_or(0);
    for (index, display) in layout.displays.iter().enumerate() {
        if display.refresh_policy == RefreshPolicy::Dynamic {
            return Err(format!(
                "Dynamic refresh is not supported for {} on KDE",
                display.connector
            ));
        }

        let mode_id = display
            .current_mode
            .backend_mode_id
            .as_deref()
            .unwrap_or(&display.current_mode.mode_id);
        args.push(format!("output.{}.enable", display.connector));
        args.push(format!("output.{}.mode.{mode_id}", display.connector));
        args.push(format!(
            "output.{}.position.{},{}",
            display.connector, display.x, display.y
        ));
        args.push(format!(
            "output.{}.rotation.{}",
            display.connector,
            match display.transform {
                90 => "right",
                180 => "inverted",
                270 => "left",
                _ => "none",
            }
        ));
        args.push(format!(
            "output.{}.scale.{:.6}",
            display.connector,
            display.scale.max(0.1)
        ));
        let priority = if index == primary_index {
            1
        } else if index < primary_index {
            index + 2
        } else {
            index + 1
        };
        args.push(format!("output.{}.priority.{priority}", display.connector));
    }

    Ok(args)
}

pub(super) fn apply_kde_display_layout(layout: &DisplayLayout) -> Result<(), String> {
    if layout.displays.is_empty() {
        return Err("No displays in layout".into());
    }
    let available_outputs = kde_output_names()?;
    let args = kde_apply_args(layout, &available_outputs)?;
    run_command("kscreen-doctor", &args)
}

fn kde_output_logical_size(name: &str) -> Result<(i64, i64), String> {
    compositor::kde_output_logical_size_from_value(&compositor::kscreen_json()?, name)
}

fn kde_enabled_output_count() -> Result<usize, String> {
    compositor::kde_enabled_output_count_from_value(&compositor::kscreen_json()?)
}

fn kde_rotation_token(orientation: &Orientation) -> &'static str {
    match orientation {
        Orientation::Left => "right",
        Orientation::Right => "left",
        Orientation::Inverted => "inverted",
        Orientation::Normal => "none",
    }
}

use crate::hardware::duo::{is_duo_2026, primary_panel_mounted_inverted};

fn kde_primary_rotation_token(orientation: &Orientation, panel_inverted: bool) -> &'static str {
    if !panel_inverted {
        return kde_rotation_token(orientation);
    }
    match orientation {
        Orientation::Left => "left",
        Orientation::Right => "right",
        Orientation::Inverted => "none",
        Orientation::Normal => "inverted",
    }
}

/// Positions for (primary, secondary) in dual-screen mode.
///
/// Other models keep the original layout: primary at 0,0 and the secondary
/// placed next to it, using negative coordinates when it sits left or above.
///
/// On the UX8407AA, KWin does not reliably apply layouts with negative
/// coordinates, so the pair is anchored with the leftmost/topmost output at
/// 0,0. Its primary panel is also mounted 180° rotated, so it physically ends
/// up on the opposite side of the secondary in portrait and the left/right
/// pair is mirrored; stacked (Normal/Inverted) order is unaffected. There
/// `primary_size` must be the panel's *unrotated* logical size, since the
/// rotation swap is applied here from the target orientation.
fn dual_screen_positions(
    orientation: &Orientation,
    primary_size: Result<(i64, i64), String>,
    duo_2026: bool,
) -> Result<((i64, i64), (i64, i64)), String> {
    let (width, height) = primary_size?;
    let (rot_w, rot_h) = match orientation {
        Orientation::Left | Orientation::Right => (height, width),
        Orientation::Normal | Orientation::Inverted => (width, height),
    };
    if !duo_2026 {
        let secondary = match orientation {
            Orientation::Left => (-rot_w, 0),
            Orientation::Right => (rot_w, 0),
            Orientation::Inverted => (0, -rot_h),
            Orientation::Normal => (0, rot_h),
        };
        return Ok(((0, 0), secondary));
    }
    Ok(match orientation {
        Orientation::Left => ((0, 0), (rot_w, 0)),
        Orientation::Right => ((rot_w, 0), (0, 0)),
        Orientation::Inverted => ((0, rot_h), (0, 0)),
        Orientation::Normal => ((0, 0), (0, rot_h)),
    })
}

pub(super) fn set_kde_orientation(orientation: &Orientation) -> Result<(), String> {
    let token = kde_rotation_token(orientation);
    let primary_token = kde_primary_rotation_token(orientation, primary_panel_mounted_inverted());
    let enabled_count = kde_enabled_output_count().unwrap_or(1);

    if enabled_count <= 1 {
        let args = vec![
            format!("output.{PRIMARY_INTERNAL_CONNECTOR}.enable"),
            format!("output.{PRIMARY_INTERNAL_CONNECTOR}.position.0,0"),
            format!("output.{PRIMARY_INTERNAL_CONNECTOR}.rotation.{primary_token}"),
        ];
        return run_command("kscreen-doctor", &args);
    }

    let ((primary_x, primary_y), (secondary_x, secondary_y)) = dual_screen_positions(
        orientation,
        kde_output_logical_size(PRIMARY_INTERNAL_CONNECTOR),
        is_duo_2026(),
    )?;

    let args = vec![
        format!("output.{PRIMARY_INTERNAL_CONNECTOR}.enable"),
        format!("output.{SECONDARY_INTERNAL_CONNECTOR}.enable"),
        format!("output.{PRIMARY_INTERNAL_CONNECTOR}.rotation.{primary_token}"),
        format!("output.{SECONDARY_INTERNAL_CONNECTOR}.rotation.{token}"),
        format!("output.{PRIMARY_INTERNAL_CONNECTOR}.position.{primary_x},{primary_y}"),
        format!("output.{SECONDARY_INTERNAL_CONNECTOR}.position.{secondary_x},{secondary_y}"),
    ];

    run_command("kscreen-doctor", &args)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_kscreen_hz_refresh_rates_and_current_mode_id() {
        let value = serde_json::json!({
            "outputs": [{
                "name": "eDP-1",
                "enabled": true,
                "scale": 5.0 / 3.0,
                "rotation": 1,
                "size": {"width": 2880, "height": 1800},
                "pos": {"x": 0, "y": 0},
                "priority": 1,
                "currentModeId": "2",
                "modes": [
                    {"id": "1", "refreshRate": 120.0, "size": {"width": 2880, "height": 1800}},
                    {
                        "id": "2",
                        "refreshRate": 60.000999450683594,
                        "size": {"width": 2880, "height": 1800}
                    }
                ]
            }]
        });

        let layout = parse_kde_layout(&value).expect("kscreen layout should parse");
        let display = layout.displays.first().expect("display should exist");
        assert!((display.refresh_rate - 60.000999).abs() < 1e-6);
        assert_eq!(display.current_mode.mode_id, "2880x1800@60.001");
        assert_eq!(display.current_mode.backend_mode_id.as_deref(), Some("2"));
        assert_eq!(display.available_modes.len(), 2);
        let high = display
            .available_modes
            .iter()
            .find(|mode| mode.mode_id == "2880x1800@120")
            .expect("120 Hz mode should be available");
        assert_eq!(high.backend_mode_id.as_deref(), Some("1"));
    }

    #[test]
    fn parses_legacy_millihz_refresh_rates() {
        let mode = parse_kde_mode(&serde_json::json!({
            "width": 1920,
            "height": 1080,
            "refreshRate": 60000
        }))
        .expect("mode should parse");
        assert_eq!(mode.refresh_rate, 60.0);
    }

    #[test]
    fn kde_apply_args_use_backend_mode_ids_and_canonical_scale() {
        let mode = make_display_mode_with_backend_id(2880, 1800, 120.0, Some("1".into()));
        let layout = DisplayLayout {
            displays: vec![DisplayInfo {
                connector: "eDP-1".into(),
                width: 2880,
                height: 1800,
                refresh_rate: 120.0,
                scale: 5.0 / 3.0,
                x: 0,
                y: 0,
                transform: 0,
                primary: true,
                current_mode: mode.clone(),
                available_modes: vec![mode],
                refresh_policy: RefreshPolicy::Fixed,
                supports_dynamic_refresh: false,
            }],
        };
        let args = kde_apply_args(&layout, &["eDP-1".to_string(), "eDP-2".to_string()])
            .expect("args should build");
        assert!(args.contains(&"output.eDP-2.disable".to_string()));
        assert!(args.contains(&"output.eDP-1.mode.1".to_string()));
        assert!(args.contains(&"output.eDP-1.scale.1.666667".to_string()));
    }

    #[test]
    fn parses_kscreen_numeric_and_named_rotations() {
        let rotation = |value: serde_json::Value| {
            kde_output_transform(&serde_json::json!({ "rotation": value }))
        };
        assert_eq!(rotation(serde_json::json!(1)), 0);
        assert_eq!(rotation(serde_json::json!(2)), 270);
        assert_eq!(rotation(serde_json::json!(4)), 180);
        assert_eq!(rotation(serde_json::json!(8)), 90);
        assert_eq!(rotation(serde_json::json!("right")), 90);
        assert_eq!(rotation(serde_json::json!("left")), 270);
    }

    #[test]
    fn missing_primary_geometry_is_an_error_for_secondary_positioning() {
        let result =
            dual_screen_positions(&Orientation::Normal, Err("missing geometry".into()), false);

        assert_eq!(
            result.expect_err("missing geometry should fail"),
            "missing geometry"
        );
    }

    #[test]
    fn other_models_keep_the_original_dual_screen_positions() {
        assert_eq!(
            dual_screen_positions(&Orientation::Left, Ok((1200, 800)), false).expect("positions"),
            ((0, 0), (-800, 0))
        );
        assert_eq!(
            dual_screen_positions(&Orientation::Right, Ok((1200, 800)), false).expect("positions"),
            ((0, 0), (800, 0))
        );
        assert_eq!(
            dual_screen_positions(&Orientation::Inverted, Ok((1200, 800)), false)
                .expect("positions"),
            ((0, 0), (0, -800))
        );
        assert_eq!(
            dual_screen_positions(&Orientation::Normal, Ok((1200, 800)), false).expect("positions"),
            ((0, 0), (0, 800))
        );
    }

    #[test]
    fn duo_2026_positions_avoid_negative_coordinates_and_mirror_the_portrait_pair() {
        // Measured on UX8407AA: rotating left puts the primary (eDP-1) on the
        // physical left, the opposite of an ordinarily mounted panel.
        assert_eq!(
            dual_screen_positions(&Orientation::Left, Ok((1200, 800)), true).expect("positions"),
            ((0, 0), (800, 0))
        );
        assert_eq!(
            dual_screen_positions(&Orientation::Right, Ok((1200, 800)), true).expect("positions"),
            ((800, 0), (0, 0))
        );
        assert_eq!(
            dual_screen_positions(&Orientation::Inverted, Ok((1200, 800)), true)
                .expect("positions"),
            ((0, 800), (0, 0))
        );
        assert_eq!(
            dual_screen_positions(&Orientation::Normal, Ok((1200, 800)), true).expect("positions"),
            ((0, 0), (0, 800))
        );
    }

    #[test]
    fn primary_rotation_token_matches_secondary_when_panel_is_not_inverted() {
        for orientation in [
            Orientation::Normal,
            Orientation::Inverted,
            Orientation::Left,
            Orientation::Right,
        ] {
            assert_eq!(
                kde_primary_rotation_token(&orientation, false),
                kde_rotation_token(&orientation)
            );
        }
    }

    #[test]
    fn primary_rotation_token_is_offset_180_when_panel_is_inverted() {
        assert_eq!(
            kde_primary_rotation_token(&Orientation::Normal, true),
            "inverted"
        );
        assert_eq!(
            kde_primary_rotation_token(&Orientation::Inverted, true),
            "none"
        );
        assert_eq!(kde_primary_rotation_token(&Orientation::Left, true), "left");
        assert_eq!(
            kde_primary_rotation_token(&Orientation::Right, true),
            "right"
        );
    }
}
