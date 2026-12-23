use super::layout_cache::LAYOUT;
use crate::hardware::duo::{PRIMARY_INTERNAL_CONNECTOR, SECONDARY_INTERNAL_CONNECTOR};
use crate::ipc::protocol::SessionBackend;
use crate::runtime::compositor;
use std::collections::HashSet;
use std::fs;
use std::io::{BufRead, BufReader};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;

const PROC_INPUT_DEVICES: &str = "/proc/bus/input/devices";
const DRM_CLASS_DIR: &str = "/sys/class/drm";
const GNOME_TOUCH_DEVICE_SCHEMAS: [&str; 2] = ["touchscreens", "tablets"];

#[derive(Debug, Clone, PartialEq, Eq)]
struct DuoTouchInput {
    device_id: String,
    connector: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct GnomeOutputMapping {
    vendor: String,
    product: String,
    serial: String,
    connector: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DconfWrite {
    path: String,
    value: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct NamedTouchInput {
    /// Kernel/libinput device name, e.g. "ELAN9008:00 04F3:425B Stylus".
    name: String,
    connector: String,
}

/// Maps each internal panel's touchscreen and stylus to the screen it sits on.
/// Returns how many mappings were written; 0 on desktops that need none.
pub(crate) fn apply_for_backend(backend: SessionBackend) -> Result<usize, String> {
    match backend {
        SessionBackend::Gnome => apply_gnome_touch_mappings(),
        SessionBackend::Hyprland => apply_hyprland_touch_mappings(),
        SessionBackend::Cinnamon => apply_x11_touch_mappings(),
        // niri cannot map touch per device until upstream niri-wm/niri#1856 (or its
        // successor) lands; KDE keeps its own per-device mapping in System Settings.
        _ => Ok(0),
    }
}

/// By connector through xinput: Cinnamon's own `output` setting names a screen by
/// vendor, product and serial, which are the same for both panels.
fn apply_x11_touch_mappings() -> Result<usize, String> {
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        return Ok(0);
    }
    let xinput = |args: &[&str]| -> Result<String, String> {
        let output = compositor::command_output("xinput", args)?;
        if !output.status.success() {
            return Err(format!(
                "xinput {} failed: {}",
                args.join(" "),
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    };

    // xinput cannot map to a screen that is off.
    let active = super::screen_cycle::active_connectors(compositor::GDCTL_MUFFIN)?;
    let mut mapped = 0;
    let mut first_error = None;
    for (id, connector) in x11_duo_touch_devices(&xinput(&["list", "--short"])?) {
        if !active.iter().any(|name| name == connector) {
            continue;
        }
        match xinput(&["map-to-output", &id, connector]) {
            Ok(_) => mapped += 1,
            // One device can vanish between listing and mapping; do the others.
            Err(err) => first_error = first_error.or(Some(err)),
        }
    }
    match first_error {
        Some(err) => Err(err),
        None => Ok(mapped),
    }
}

/// The panels' touchscreens and pens in `xinput list --short`, as (id, screen).
fn x11_duo_touch_devices(list: &str) -> Vec<(String, &'static str)> {
    list.lines()
        .filter_map(|line| {
            let (name, rest) = line.split_once("id=")?;
            if name.contains("Touchpad") || !rest.contains("pointer") {
                return None;
            }
            // "ELAN9008:00 04F3:425B Stylus stylus": the product follows the vendor.
            let product = name
                .split_once("04F3:")
                .and_then(|(_, tail)| tail.split_whitespace().next())?
                .to_ascii_lowercase();
            let connector = connector_for_touch_device(name, &product)?;
            Some((rest.split_whitespace().next()?.to_string(), connector))
        })
        .collect()
}

/// Calls `on_change` after every Muffin layout change, whoever made it, and
/// after Muffin restarts. Meanwhile the layout is remembered between changes.
/// Returns when the bus connection closes.
pub(crate) async fn watch_muffin_layout_changes(
    on_change: impl Fn() + Clone + Send + 'static,
) -> Result<(), String> {
    use futures_util::StreamExt;

    let connection = zbus::Connection::session()
        .await
        .map_err(|e| format!("session bus: {e}"))?;
    let proxy = zbus::Proxy::new(
        &connection,
        compositor::MUFFIN_DISPLAY_CONFIG,
        compositor::MUFFIN_DISPLAY_CONFIG_PATH,
        compositor::MUFFIN_DISPLAY_CONFIG,
    )
    .await
    .map_err(|e| format!("Muffin DisplayConfig: {e}"))?;
    let mut changes = proxy
        .receive_signal("MonitorsChanged")
        .await
        .map_err(|e| format!("MonitorsChanged: {e}"))?;
    let mut owners = proxy
        .receive_owner_changed()
        .await
        .map_err(|e| format!("Muffin DisplayConfig owner: {e}"))?;
    let _watched = LAYOUT.watch();

    loop {
        tokio::select! {
            change = changes.next() => if change.is_none() {
                break;
            },
            Some(owner) = owners.next() => {
                LAYOUT.forget();
                if owner.is_none() {
                    continue; // It stopped; wait for the new one.
                }
            }
        }
        LAYOUT.forget();
        // One change can signal more than once; map after the last of them.
        while let Ok(Some(_)) =
            tokio::time::timeout(std::time::Duration::from_millis(300), changes.next()).await
        {
            LAYOUT.forget();
        }
        let on_change = on_change.clone();
        let _ = tokio::task::spawn_blocking(move || on_change()).await;
    }
    Ok(())
}

fn apply_hyprland_touch_mappings() -> Result<usize, String> {
    let proc_input = fs::read_to_string(PROC_INPUT_DEVICES)
        .map_err(|e| format!("Failed to read {PROC_INPUT_DEVICES}: {e}"))?;
    let devices = discover_named_duo_touch_inputs_from_proc_input(&proc_input);
    let Some(batch) = hyprland_device_output_batch(&devices) else {
        return Ok(0);
    };
    let lua = hyprland_device_output_lua(&devices);
    compositor::hyprland_write(&lua, &["--batch", batch.as_str()])?;
    Ok(devices.len())
}

/// Hyprland names input devices by their kernel name, lowercased with spaces
/// turned into dashes ("ELAN9008:00 04F3:425B Stylus" -> "elan9008:00-04f3:425b-stylus").
fn hyprland_device_name(name: &str) -> String {
    name.replace([' ', '\n'], "-").to_lowercase()
}

/// `hl.device` calls setting each device's output (Hyprland 0.57+). Hyprland
/// keeps these until its config reloads, so the caller re-applies after each reload.
fn hyprland_device_output_lua(devices: &[NamedTouchInput]) -> String {
    devices
        .iter()
        .map(|device| {
            format!(
                "hl.device({{ name = {}, output = {} }})",
                compositor::lua_string(&hyprland_device_name(&device.name)),
                compositor::lua_string(&device.connector)
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The same mappings as one `hyprctl --batch` argument, for Hyprland before 0.57.
fn hyprland_device_output_batch(devices: &[NamedTouchInput]) -> Option<String> {
    if devices.is_empty() {
        return None;
    }
    let commands = devices
        .iter()
        .map(|device| {
            format!(
                "keyword device[{}]:output {}",
                hyprland_device_name(&device.name),
                device.connector
            )
        })
        .collect::<Vec<_>>();
    Some(commands.join(" ; "))
}

/// Watches Hyprland's event socket and calls `on_reload` after every config
/// reload, which drops mappings set at runtime. Returns when the
/// socket closes (the session ended).
pub(crate) fn watch_hyprland_config_reloads(
    runtime_dir: &Path,
    signature: &str,
    on_reload: impl Fn(),
) -> Result<(), String> {
    let path = runtime_dir
        .join("hypr")
        .join(signature)
        .join(".socket2.sock");
    let stream = UnixStream::connect(&path)
        .map_err(|e| format!("Failed to connect to {}: {e}", path.display()))?;
    for line in BufReader::new(stream).lines() {
        let line = line.map_err(|e| format!("Failed to read Hyprland events: {e}"))?;
        if is_hyprland_config_reload_event(&line) {
            on_reload();
        }
    }
    Ok(())
}

fn is_hyprland_config_reload_event(line: &str) -> bool {
    line.split_once(">>")
        .is_some_and(|(event, _)| event == "configreloaded")
}

fn apply_gnome_touch_mappings() -> Result<usize, String> {
    let proc_input = fs::read_to_string(PROC_INPUT_DEVICES)
        .map_err(|e| format!("Failed to read {PROC_INPUT_DEVICES}: {e}"))?;
    let devices = discover_duo_touch_inputs_from_proc_input(&proc_input);
    if devices.is_empty() {
        return Ok(0);
    }

    let outputs = read_internal_output_mappings()?;
    let writes = gnome_dconf_writes(&devices, &outputs);
    for write in &writes {
        run_dconf_write(write)?;
    }
    Ok(writes.len())
}

fn read_internal_output_mappings() -> Result<Vec<GnomeOutputMapping>, String> {
    let mut mappings = Vec::new();
    for connector in [PRIMARY_INTERNAL_CONNECTOR, SECONDARY_INTERNAL_CONNECTOR] {
        let Some(path) = edid_path_for_connector(connector) else {
            continue;
        };
        let edid =
            fs::read(&path).map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
        if let Some(mapping) = parse_edid_output(connector, &edid) {
            mappings.push(mapping);
        }
    }
    Ok(mappings)
}

fn edid_path_for_connector(connector: &str) -> Option<PathBuf> {
    let suffix = format!("-{connector}");
    let mut candidates = fs::read_dir(DRM_CLASS_DIR)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.ends_with(&suffix) {
                Some(entry.path().join("edid"))
            } else {
                None
            }
        })
        .collect::<Vec<_>>();
    candidates.sort();
    candidates.into_iter().find(|path| path.exists())
}

fn parse_edid_output(connector: &str, edid: &[u8]) -> Option<GnomeOutputMapping> {
    if edid.len() < 16 || edid.get(0..8)? != [0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00] {
        return None;
    }

    let manufacturer = u16::from_be_bytes([edid[8], edid[9]]);
    let vendor = edid_manufacturer_code(manufacturer)?;
    let product = u16::from_le_bytes([edid[10], edid[11]]);
    let serial = u32::from_le_bytes([edid[12], edid[13], edid[14], edid[15]]);

    Some(GnomeOutputMapping {
        vendor,
        product: format!("0x{product:04x}"),
        serial: format!("0x{serial:08x}"),
        connector: connector.to_string(),
    })
}

fn edid_manufacturer_code(raw: u16) -> Option<String> {
    let chars = [
        ((raw >> 10) & 0x1f) as u8,
        ((raw >> 5) & 0x1f) as u8,
        (raw & 0x1f) as u8,
    ];
    if chars.iter().any(|value| !(1..=26).contains(value)) {
        return None;
    }

    Some(
        chars
            .into_iter()
            .map(|value| (b'A' + value - 1) as char)
            .collect(),
    )
}

fn discover_duo_touch_inputs_from_proc_input(input: &str) -> Vec<DuoTouchInput> {
    let mut seen = HashSet::new();
    let mut devices = Vec::new();

    for block in input.split("\n\n") {
        let Some((vendor, product)) = input_block_vendor_product(block) else {
            continue;
        };
        if !vendor.eq_ignore_ascii_case("04f3") {
            continue;
        }

        let name = input_block_name(block).unwrap_or_default();
        if name.contains("Touchpad") {
            continue;
        }

        let product = product.to_ascii_lowercase();
        let Some(connector) = connector_for_touch_device(&name, &product) else {
            continue;
        };
        let device_id = format!("{}:{}", vendor.to_ascii_lowercase(), product);
        if seen.insert(device_id.clone()) {
            devices.push(DuoTouchInput {
                device_id,
                connector: connector.to_string(),
            });
        }
    }

    devices.sort_by(|left, right| {
        connector_sort_key(&left.connector).cmp(&connector_sort_key(&right.connector))
    });
    devices
}

/// Every Duo panel touchscreen and stylus by kernel name, each paired with its
/// screen. Skips the panels' touchpad and unnamed ("UNKNOWN") HID collections.
fn discover_named_duo_touch_inputs_from_proc_input(input: &str) -> Vec<NamedTouchInput> {
    let mut devices: Vec<NamedTouchInput> = Vec::new();
    for block in input.split("\n\n") {
        let Some((vendor, product)) = input_block_vendor_product(block) else {
            continue;
        };
        if !vendor.eq_ignore_ascii_case("04f3") {
            continue;
        }
        let Some(name) = input_block_name(block) else {
            continue;
        };
        if name.contains("Touchpad") || name.ends_with("UNKNOWN") {
            continue;
        }
        let Some(connector) = connector_for_touch_device(&name, &product.to_ascii_lowercase())
        else {
            continue;
        };
        if devices.iter().all(|device| device.name != name) {
            devices.push(NamedTouchInput {
                name,
                connector: connector.to_string(),
            });
        }
    }
    devices
}

fn input_block_vendor_product(block: &str) -> Option<(String, String)> {
    let line = block
        .lines()
        .find(|line| line.trim_start().starts_with("I:"))?;
    let mut vendor = None;
    let mut product = None;
    for token in line.split_whitespace() {
        if let Some(value) = token.strip_prefix("Vendor=") {
            vendor = Some(value.to_string());
        } else if let Some(value) = token.strip_prefix("Product=") {
            product = Some(value.to_string());
        }
    }
    Some((vendor?, product?))
}

fn input_block_name(block: &str) -> Option<String> {
    let line = block
        .lines()
        .find(|line| line.trim_start().starts_with("N:"))?;
    let (_, value) = line.split_once("Name=")?;
    Some(value.trim().trim_matches('"').to_string())
}

fn connector_for_touch_device(name: &str, product: &str) -> Option<&'static str> {
    if name.contains("ELAN9008") || matches!(product, "425b" | "4447") {
        Some(PRIMARY_INTERNAL_CONNECTOR)
    } else if name.contains("ELAN9009") || matches!(product, "425a" | "4448") {
        Some(SECONDARY_INTERNAL_CONNECTOR)
    } else {
        None
    }
}

fn connector_sort_key(connector: &str) -> (u8, &str) {
    match connector {
        PRIMARY_INTERNAL_CONNECTOR => (0, connector),
        SECONDARY_INTERNAL_CONNECTOR => (1, connector),
        _ => (2, connector),
    }
}

fn gnome_dconf_writes(
    devices: &[DuoTouchInput],
    outputs: &[GnomeOutputMapping],
) -> Vec<DconfWrite> {
    let mut writes = Vec::new();
    for device in devices {
        let Some(output) = outputs
            .iter()
            .find(|mapping| mapping.connector == device.connector)
        else {
            continue;
        };

        for schema in GNOME_TOUCH_DEVICE_SCHEMAS {
            writes.push(DconfWrite {
                path: format!(
                    "/org/gnome/desktop/peripherals/{schema}/{}/output",
                    device.device_id
                ),
                value: output.dconf_value(),
            });
        }
    }
    writes
}

fn run_dconf_write(write: &DconfWrite) -> Result<(), String> {
    let output = Command::new("dconf")
        .args(["write", write.path.as_str(), write.value.as_str()])
        .output()
        .map_err(|e| format!("Failed to run dconf write {}: {e}", write.path))?;

    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        Err(format!("dconf write {} failed: {stderr}", write.path))
    }
}

impl GnomeOutputMapping {
    fn dconf_value(&self) -> String {
        format!(
            "['{}', '{}', '{}', '{}']",
            self.vendor, self.product, self.serial, self.connector
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_edid() -> Vec<u8> {
        let mut edid = vec![0_u8; 128];
        edid[0..16].copy_from_slice(&[
            0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00, 0x4c, 0x83, 0x9d, 0x41, 0x00, 0x00,
            0x00, 0x00,
        ]);
        edid
    }

    #[test]
    fn parses_gnome_edid_tuple_from_internal_panel() {
        let mapping = parse_edid_output(PRIMARY_INTERNAL_CONNECTOR, &sample_edid())
            .expect("EDID should parse");

        assert_eq!(mapping.vendor, "SDC");
        assert_eq!(mapping.product, "0x419d");
        assert_eq!(mapping.serial, "0x00000000");
        assert_eq!(mapping.connector, PRIMARY_INTERNAL_CONNECTOR);
        assert_eq!(
            mapping.dconf_value(),
            "['SDC', '0x419d', '0x00000000', 'eDP-1']"
        );
    }

    #[test]
    fn discovers_duo_touch_inputs_and_deduplicates_stylus_siblings() {
        let proc_input = r#"
I: Bus=0018 Vendor=04f3 Product=4447 Version=0100
N: Name="ELAN9008:00 04F3:4447"
P: Phys=i2c-ELAN9008:00
H: Handlers=event16 mouse5

I: Bus=0018 Vendor=04f3 Product=4447 Version=0100
N: Name="ELAN9008:00 04F3:4447 Stylus"
P: Phys=i2c-ELAN9008:00
H: Handlers=event19 mouse6

I: Bus=0018 Vendor=04f3 Product=4447 Version=0100
N: Name="ELAN9008:00 04F3:4447 Touchpad"
P: Phys=i2c-ELAN9008:00
H: Handlers=event20 mouse7

I: Bus=0018 Vendor=04f3 Product=4448 Version=0100
N: Name="ELAN9009:00 04F3:4448"
P: Phys=i2c-ELAN9009:00
H: Handlers=event11 mouse2
"#;

        assert_eq!(
            discover_duo_touch_inputs_from_proc_input(proc_input),
            vec![
                DuoTouchInput {
                    device_id: "04f3:4447".into(),
                    connector: PRIMARY_INTERNAL_CONNECTOR.into(),
                },
                DuoTouchInput {
                    device_id: "04f3:4448".into(),
                    connector: SECONDARY_INTERNAL_CONNECTOR.into(),
                },
            ]
        );
    }

    #[test]
    fn generates_touchscreen_and_tablet_dconf_writes() {
        let devices = vec![
            DuoTouchInput {
                device_id: "04f3:4447".into(),
                connector: PRIMARY_INTERNAL_CONNECTOR.into(),
            },
            DuoTouchInput {
                device_id: "04f3:4448".into(),
                connector: SECONDARY_INTERNAL_CONNECTOR.into(),
            },
        ];
        let outputs = vec![
            GnomeOutputMapping {
                vendor: "SDC".into(),
                product: "0x419d".into(),
                serial: "0x00000000".into(),
                connector: PRIMARY_INTERNAL_CONNECTOR.into(),
            },
            GnomeOutputMapping {
                vendor: "SDC".into(),
                product: "0x419d".into(),
                serial: "0x00000000".into(),
                connector: SECONDARY_INTERNAL_CONNECTOR.into(),
            },
        ];

        assert_eq!(
            gnome_dconf_writes(&devices, &outputs),
            vec![
                DconfWrite {
                    path: "/org/gnome/desktop/peripherals/touchscreens/04f3:4447/output".into(),
                    value: "['SDC', '0x419d', '0x00000000', 'eDP-1']".into(),
                },
                DconfWrite {
                    path: "/org/gnome/desktop/peripherals/tablets/04f3:4447/output".into(),
                    value: "['SDC', '0x419d', '0x00000000', 'eDP-1']".into(),
                },
                DconfWrite {
                    path: "/org/gnome/desktop/peripherals/touchscreens/04f3:4448/output".into(),
                    value: "['SDC', '0x419d', '0x00000000', 'eDP-2']".into(),
                },
                DconfWrite {
                    path: "/org/gnome/desktop/peripherals/tablets/04f3:4448/output".into(),
                    value: "['SDC', '0x419d', '0x00000000', 'eDP-2']".into(),
                },
            ]
        );
    }

    const UX8406MA_PROC_INPUT: &str = r#"
I: Bus=0018 Vendor=04f3 Product=425a Version=0100
N: Name="ELAN9009:00 04F3:425A"

I: Bus=0018 Vendor=04f3 Product=425a Version=0100
N: Name="ELAN9009:00 04F3:425A UNKNOWN"

I: Bus=0018 Vendor=04f3 Product=425a Version=0100
N: Name="ELAN9009:00 04F3:425A Stylus"

I: Bus=0018 Vendor=04f3 Product=425a Version=0100
N: Name="ELAN9009:00 04F3:425A Touchpad"

I: Bus=0018 Vendor=04f3 Product=425b Version=0100
N: Name="ELAN9008:00 04F3:425B"

I: Bus=0018 Vendor=04f3 Product=425b Version=0100
N: Name="ELAN9008:00 04F3:425B Stylus"

I: Bus=0003 Vendor=0b05 Product=1b2c Version=0110
N: Name="ASUSTeK Computer Inc. ASUS Zenbook Duo Keyboard"
"#;

    #[test]
    fn x11_maps_touch_and_pens_but_not_touchpads() {
        // `xinput list --short` on a UX8406MA with Mint 27, shortened.
        let list = "\
⎡ Virtual core pointer                    \tid=2\t[master pointer  (3)]
⎜   ↳ ELAN9008:00 04F3:425B                   \tid=10\t[slave  pointer  (2)]
⎜   ↳ ELAN9008:00 04F3:425B Stylus stylus     \tid=11\t[slave  pointer  (2)]
⎜   ↳ ELAN9008:00 04F3:425B Touchpad          \tid=12\t[slave  pointer  (2)]
⎜   ↳ ELAN9009:00 04F3:425A                   \tid=13\t[slave  pointer  (2)]
⎜   ↳ ELAN9009:00 04F3:425A Stylus eraser     \tid=24\t[slave  pointer  (2)]
⎣ Virtual core keyboard                   \tid=3\t[master keyboard (2)]
    ↳ ASUS Zenbook Duo Keyboard               \tid=9\t[slave  keyboard (3)]
";
        let devices = x11_duo_touch_devices(list);
        let expected = [("10", "eDP-1"), ("11", "eDP-1"), ("13", "eDP-2"), ("24", "eDP-2")]
            .map(|(id, connector)| (id.to_string(), connector));
        assert_eq!(devices, expected);
    }

    #[test]
    fn hyprland_maps_each_panel_touch_and_stylus_to_its_own_screen() {
        let devices = discover_named_duo_touch_inputs_from_proc_input(UX8406MA_PROC_INPUT);
        let batch = hyprland_device_output_batch(&devices).expect("Duo panels found");

        let mut commands = batch.split(" ; ").collect::<Vec<_>>();
        commands.sort_unstable();
        assert_eq!(
            commands,
            vec![
                "keyword device[elan9008:00-04f3:425b-stylus]:output eDP-1",
                "keyword device[elan9008:00-04f3:425b]:output eDP-1",
                "keyword device[elan9009:00-04f3:425a-stylus]:output eDP-2",
                "keyword device[elan9009:00-04f3:425a]:output eDP-2",
            ]
        );

        let lua = hyprland_device_output_lua(&devices);
        let mut calls = lua.lines().collect::<Vec<_>>();
        calls.sort_unstable();
        assert_eq!(
            calls,
            vec![
                r#"hl.device({ name = "elan9008:00-04f3:425b", output = "eDP-1" })"#,
                r#"hl.device({ name = "elan9008:00-04f3:425b-stylus", output = "eDP-1" })"#,
                r#"hl.device({ name = "elan9009:00-04f3:425a", output = "eDP-2" })"#,
                r#"hl.device({ name = "elan9009:00-04f3:425a-stylus", output = "eDP-2" })"#,
            ]
        );
    }

    #[test]
    fn hyprland_batch_is_skipped_without_duo_panels() {
        let devices = discover_named_duo_touch_inputs_from_proc_input(
            "I: Bus=0003 Vendor=046d Product=c548 Version=0111\nN: Name=\"Logitech USB Receiver\"\n",
        );
        assert_eq!(hyprland_device_output_batch(&devices), None);
    }

    #[test]
    fn recognizes_hyprland_config_reload_events_only() {
        assert!(is_hyprland_config_reload_event("configreloaded>>"));
        assert!(!is_hyprland_config_reload_event("monitoradded>>eDP-2"));
        assert!(!is_hyprland_config_reload_event("activewindow>>configreloaded,x"));
    }
}
