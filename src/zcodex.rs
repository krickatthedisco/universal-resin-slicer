//! Zortrax Z-SUITE `.zcodex` for the Inkspire: a zip of three JSON
//! manifests (`ResinMetadata`, `UserSettingsData`, `ZCodeMetadata`), a
//! 320 x 180 `Preview.png`, gray PNG layers `ResinSlicesData/Slice00000.png`
//! and `ResinGCodeData`, the script the printer runs.
//!
//! The script moves Z relative to the last layer and leaves the timing to
//! the printer: `<Delay_blank>` waits the blanking time from `ResinMetadata`
//! and `<Delay_model>` exposes for the layer or bottom-layer time, so those
//! values live in the manifest, not in the script.
//!
//! Layout as documented by UVtools.

use crate::archive::{self, PngKind, num, one_line};
use crate::printer::{LiftSupport, Machine, PrintSettings};
use crate::slice::{Slice, TripAt};
use serde_json::json;
use std::fmt::Write as _;
use std::io::{self, BufWriter, Seek, Write};
use std::path::Path;
use zip::ZipWriter;

const PREVIEW: (u32, u32) = (320, 180);
/// The material record Z-SUITE writes for resin prints.
const RESIN_GUID: &str = "07452AC2-7494-4576-BA60-BFEA8815F917";
/// How far the part rises after the last layer, if the axis allows.
const PARK_MM: f32 = 40.0;

pub fn write_zcodex(
    path: &Path,
    slice: &Slice,
    machine: Machine,
    settings: &PrintSettings,
) -> io::Result<()> {
    let bytes = encode_zcodex(slice, machine, settings)?;
    let mut out = BufWriter::new(std::fs::File::create(path)?);
    out.write_all(&bytes)?;
    out.flush()
}

pub fn encode_zcodex(
    slice: &Slice,
    machine: Machine,
    settings: &PrintSettings,
) -> io::Result<Vec<u8>> {
    let mut out = io::Cursor::new(Vec::new());
    encode_into(&mut out, slice, machine, settings)?;
    Ok(out.into_inner())
}

fn ms(seconds: f32) -> u32 {
    (seconds.max(0.0) * 1000.0).round() as u32
}

/// A distance the way Z-SUITE prints it: always with a decimal point.
fn z_num(v: f32) -> String {
    let s = num(v, 3);
    if s.contains('.') { s } else { format!("{s}.0") }
}

/// An `f32` setting as the decimal it was typed as, without float noise.
fn dec(v: f32, places: i32) -> f64 {
    let scale = 10f64.powi(places);
    (v as f64 * scale).round() / scale
}

fn um(mm: f32) -> i64 {
    (mm as f64 * 1000.0).round() as i64
}

fn json_text(value: &serde_json::Value) -> io::Result<Vec<u8>> {
    serde_json::to_vec_pretty(value).map_err(io::Error::other)
}

fn encode_into<W: Write + Seek>(
    w: &mut W,
    slice: &Slice,
    machine: Machine,
    settings: &PrintSettings,
) -> io::Result<()> {
    if slice.layers.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "nothing to export",
        ));
    }
    let s = settings.sanitized();
    let n = slice.layers.len();
    let blanking = ms(s.light_off_s + s.rest_before_s);
    let resin = one_line(&s.resin);
    let pixel_mm2 = machine.pixel_mm() * machine.pixel_mm_y();
    let layers: Vec<_> = slice
        .layers
        .iter()
        .enumerate()
        .map(|(i, layer)| {
            let ml = layer.coverage as f32 * pixel_mm2 * layer.thickness_mm / 1000.0;
            json!({ "Layer": i, "UsedMaterialVolume": dec(ml, 5) })
        })
        .collect();
    let resin_metadata = json!({
        "Guid": RESIN_GUID,
        "Material": resin,
        "MaterialId": null,
        "LayerThickness": dec(s.layer_mm, 4),
        "PrintTime": slice.seconds,
        "LayerTime": ms(s.exposure_s),
        "BottomLayersTime": ms(s.bottom_exposure_s),
        "AdditionalSupportLayerTime": 0,
        "BottomLayersNumber": s.bottom_layers,
        "BlankingLayerTime": blanking,
        "TotalMaterialVolumeUsed": dec(slice.cured_ml, 3),
        "TotalMaterialWeightUsed": dec(slice.weight_g, 3),
        "TotalLayersCount": n,
        "DisableSettingsChanges": false,
        "Layers": layers,
    });
    let user_settings = json!({
        "MaxLayer": n - 1,
        "PrintTime": format!("{}h {}m", slice.seconds / 3600, slice.seconds / 60 % 60),
        "MaterialVolume": dec(slice.cured_ml, 3),
        "IsAdvanced": 0,
        "Printer": "Zortrax Inkspire",
        "MaterialType": resin,
        "MaterialId": 0,
        "LayerThickness": format!("{} mm", num(s.layer_mm, 3)),
        "RaftEnabled": 0,
        "RaftHeight": 0.0,
        "RaftOffset": 0.0,
        "ModelLiftEnabled": 0,
        "ModelLiftHeight": 0.0,
        "CrossSupportEnabled": 0,
        "LayerExposureTime": ms(s.exposure_s),
        "ExposureOffTime": blanking,
        "BottomLayerExposureTime": ms(s.bottom_exposure_s),
        "BottomLayersCount": s.bottom_layers,
        "SupportAdditionalExposureEnabled": 0,
        "SupportAdditionalExposureTime": 0,
        "ZLiftDistance": dec(s.lift_mm, 3),
        "ZLiftRetractRate": dec(s.one_stage().retract_speed * 60.0, 2),
        "ZLiftFeedRate": dec(s.one_stage().lift_speed * 60.0, 2),
        "AntiAliasing": s.anti_alias,
        "XCorrection": 0.0,
        "YCorrection": 0.0,
        "HollowEnabled": 0,
        "HollowThickness": 0.0,
        "InfillDensity": 0,
    });
    let script = gcode(slice, machine, &s);
    let zcode_metadata = json!({
        "ZCodexVersion": "2.0.0.0",
        "SoftwareVersion": "2.12.2.0",
        "MinFirmwareVersion": "20013",
        "PrinterModelEnumId": 40,
        "PrinterName": "Inkspire",
        "Materials": [{
            "ExtruderType": "MAIN",
            "Id": 0,
            "Name": "",
            "Usage": 0,
            "Temperature": 0,
        }],
        "HeatbedTemperature": 0,
        "ChamberTemperature": 0,
        "CommandCount": script.lines().count(),
        "PrintTime": slice.seconds,
        "NozzleDiameter": 0.0,
        "PrintBoundingBox": null,
        "Pauses": null,
        "MaterialUsages": null,
    });

    let mut zip = ZipWriter::new(w);
    archive::write_text(&mut zip, "ResinMetadata", &json_text(&resin_metadata)?)?;
    archive::write_text(&mut zip, "UserSettingsData", &json_text(&user_settings)?)?;
    archive::write_text(&mut zip, "ZCodeMetadata", &json_text(&zcode_metadata)?)?;
    zip.start_file("Preview.png", archive::png_entry())?;
    zip.write_all(&archive::preview_png(slice, PREVIEW.0, PREVIEW.1)?)?;
    archive::write_layers(&mut zip, slice, PngKind::Gray, |i| {
        format!("ResinSlicesData/Slice{i:05}.png")
    })?;
    archive::write_text(&mut zip, "ResinGCodeData", script.as_bytes())?;
    zip.finish()?;
    Ok(())
}

/// The layer script. Distances are whole microns so the relative moves add
/// up to each layer's height exactly.
pub fn gcode(slice: &Slice, machine: Machine, s: &PrintSettings) -> String {
    let mut g = String::with_capacity(slice.layers.len() * 96 + 64);
    let mut z = 0i64;
    for (i, layer) in slice.layers.iter().enumerate() {
        let trip = slice.written_move(layer, s, LiftSupport::ALL, TripAt::Before);
        let up = trip.lift_speed;
        let target = um(layer.z_top_mm);
        let step = target - z;
        let lift = um(trip.lift_mm);
        let _ = writeln!(g, "<Slice> {i}");
        if step != 0 {
            if lift > step {
                let mm = |v: i64| v as f32 / 1000.0;
                let mut at = z;
                for (to, speed, _) in trip.path(mm(z), mm(z + lift), mm(target)) {
                    let to = um(to);
                    let _ = writeln!(
                        g,
                        "G1 Z{} F{}",
                        z_num((to - at) as f32 / 1000.0),
                        z_num(speed * 60.0)
                    );
                    at = to;
                }
            } else {
                let _ = writeln!(
                    g,
                    "G1 Z{} F{}",
                    z_num(step as f32 / 1000.0),
                    z_num(up * 60.0)
                );
            }
        }
        g.push_str("<Delay_blank>\nM106 S255\n<Delay_model>\nM106 S0\n");
        z = target;
    }
    let park = PARK_MM.min(machine.size_z - z as f32 / 1000.0);
    if park > 0.0 {
        let _ = writeln!(
            g,
            "G1 Z{} F{}",
            z_num(um(park) as f32 / 1000.0),
            z_num(s.one_stage().lift_speed * 60.0)
        );
    }
    g.push_str("M18\n");
    g
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ctb::tests::sample_slice;
    use crate::printer::PrintFormat;
    use std::io::Read;

    fn inkspire() -> Machine {
        Machine::from_profile(crate::catalog::find("zortrax-inkspire").unwrap())
    }

    #[test]
    fn what_needs_a_time_for_each_layer_is_refused() {
        // The file keeps one time for the bottom layers and one for the rest.
        let m = inkspire();
        assert!(!m.stacks_exposures(PrintFormat::Zcodex));
        assert!(!PrintFormat::Zcodex.keeps_layer_heights());
        let (mut slice, _) = sample_slice();
        assert!(crate::formats::cannot_hold(&slice, m, PrintFormat::Zcodex).is_none());
        slice.layers[1].thickness_mm *= 2.0;
        assert!(crate::formats::cannot_hold(&slice, m, PrintFormat::Zcodex).is_some());
    }

    #[test]
    fn archive_holds_manifests_preview_layers_and_script() {
        let (slice, images) = sample_slice();
        let mut m = inkspire();
        m.res_x = slice.width;
        m.res_y = slice.height;
        let s = PrintSettings {
            bottom_layers: 1,
            ..Default::default()
        };
        let bytes = encode_zcodex(&slice, m, &s).unwrap();
        let mut zip = zip::ZipArchive::new(io::Cursor::new(&bytes[..])).unwrap();
        let mut text = |name: &str| {
            let mut t = String::new();
            zip.by_name(name).unwrap().read_to_string(&mut t).unwrap();
            t
        };
        let meta: serde_json::Value = serde_json::from_str(&text("ResinMetadata")).unwrap();
        assert_eq!(meta["TotalLayersCount"], 3);
        assert_eq!(meta["BottomLayersNumber"], 1);
        assert_eq!(meta["LayerTime"], ms(s.exposure_s));
        assert_eq!(meta["BottomLayersTime"], ms(s.bottom_exposure_s));
        assert_eq!(meta["Layers"].as_array().unwrap().len(), 3);
        assert_eq!(meta["LayerThickness"], 0.05);
        let user: serde_json::Value = serde_json::from_str(&text("UserSettingsData")).unwrap();
        assert_eq!(user["MaxLayer"], 2);
        assert_eq!(user["Printer"], "Zortrax Inkspire");
        let zmeta: serde_json::Value = serde_json::from_str(&text("ZCodeMetadata")).unwrap();
        assert_eq!(zmeta["PrinterName"], "Inkspire");
        let script = text("ResinGCodeData");
        assert_eq!(script.matches("<Slice> ").count(), 3);
        assert!(script.ends_with("M18\n"));
        for (i, want) in images.iter().enumerate() {
            let mut png = Vec::new();
            zip.by_name(&format!("ResinSlicesData/Slice{i:05}.png"))
                .unwrap()
                .read_to_end(&mut png)
                .unwrap();
            let mut reader = png::Decoder::new(io::Cursor::new(&png[..]))
                .read_info()
                .unwrap();
            let mut buf = vec![0; reader.output_buffer_size().unwrap()];
            let info = reader.next_frame(&mut buf).unwrap();
            assert_eq!(info.color_type, png::ColorType::Grayscale);
            assert_eq!(&buf[..want.len()], &want[..], "layer {i}");
        }
        let mut preview = Vec::new();
        zip.by_name("Preview.png")
            .unwrap()
            .read_to_end(&mut preview)
            .unwrap();
        let info = png::Decoder::new(io::Cursor::new(&preview[..]))
            .read_info()
            .unwrap()
            .info()
            .clone();
        assert_eq!((info.width, info.height), PREVIEW);
    }

    /// Follow the relative moves: every exposure starts at its layer's
    /// height, even when heights are not whole microns.
    #[test]
    fn script_reaches_each_layer_height() {
        let (mut slice, _) = sample_slice();
        let template = slice.layers[0].clone();
        slice.layers = (0..40)
            .map(|i| {
                let mut l = template.clone();
                l.index = i;
                l.z_top_mm = (i as f32 + 1.0) * 0.0333;
                l
            })
            .collect();
        let s = PrintSettings {
            bottom_layers: 4,
            bottom_lift_mm: 7.0,
            lift_mm: 5.0,
            ..Default::default()
        };
        let mut two = s.clone();
        two.set_two_stage(true);
        slice.apply_moves(&two);
        let staged = gcode(&slice, inkspire(), &two);
        let mut z = 0.0f64;
        let mut layer = None;
        let mut moves = 0;
        for line in staged.lines() {
            if let Some(i) = line.strip_prefix("<Slice> ") {
                layer = Some(i.parse::<usize>().unwrap());
            } else if let Some(rest) = line.strip_prefix("G1 Z") {
                z += rest.split_once(" F").unwrap().0.parse::<f64>().unwrap();
                moves += 1;
            } else if line == "M106 S255" {
                let i = layer.unwrap();
                let want = (slice.layers[i].z_top_mm as f64 * 1000.0).round() / 1000.0;
                assert!((z - want).abs() < 1e-6, "layer {i}: {z} vs {want}");
            }
        }
        assert_eq!(moves, 40 * 4 + 1, "four legs a layer, then the park");
        slice.apply_moves(&s);
        let script = gcode(&slice, inkspire(), &s);
        let mut z = 0.0f64;
        let mut layer = None;
        let mut first_move = None;
        for line in script.lines() {
            if let Some(i) = line.strip_prefix("<Slice> ") {
                layer = Some(i.parse::<usize>().unwrap());
            } else if let Some(rest) = line.strip_prefix("G1 Z") {
                let (dz, f) = rest.split_once(" F").unwrap();
                assert!(dz.contains('.') && f.contains('.'), "{line}");
                z += dz.parse::<f64>().unwrap();
                first_move.get_or_insert(line.to_string());
            } else if line == "M106 S255" {
                let i = layer.unwrap();
                let want = (slice.layers[i].z_top_mm as f64 * 1000.0).round() / 1000.0;
                assert!((z - want).abs() < 1e-6, "layer {i}: {z} vs {want}");
            }
        }
        assert_eq!(first_move.unwrap(), "G1 Z7.0 F120.0");
        // Parked 40 mm above the last layer.
        let top = (slice.layers[39].z_top_mm as f64 * 1000.0).round() / 1000.0;
        assert!((z - top - 40.0).abs() < 1e-6, "{z}");
    }
}
