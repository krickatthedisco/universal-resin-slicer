//! NanoDLP plate archives (`.nanodlp`): `slicer.json` with the screen and
//! layer height, `profile.json` with the times, waits and lift heights,
//! and layers `1.png`, `2.png`, ... A display controller set to 1 packs
//! three screen pixels into each picture pixel, red first. The lift speeds
//! live in the printer's own macros, so the file leaves them out.

use super::zips::{Archive, Packing, png_layers_as, png_size};
use super::{Parts, anti_alias, base_settings, picture_file, steps_from_settings};
use crate::printer::{Move, PrintFormat};
use anyhow::{Context, Result, ensure};
use serde_json::Value;

/// True for a zip with a NanoDLP plate's records in it.
pub(super) fn recognizes(zip: &Archive) -> bool {
    zip.has("plate.json") && (zip.has("profile.json") || zip.has("slicer.json"))
}

fn json(zip: &mut Archive, name: &str) -> Value {
    zip.bytes(name)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(Value::Null)
}

pub(super) fn read(zip: &mut Archive) -> Result<Parts> {
    let slicer = json(zip, "slicer.json");
    let profile = json(zip, "profile.json");
    let plate = json(zip, "plate.json");
    // A number from the first record that has it.
    let num = |key: &str| {
        [&profile, &slicer, &plate]
            .into_iter()
            .find_map(|v| v.get(key).and_then(Value::as_f64))
            .filter(|v| v.is_finite())
            .map(|v| v as f32)
    };
    let mut layers: Vec<(u32, String)> = zip
        .names()
        .iter()
        .filter(|n| !n.contains('/'))
        .filter_map(|n| Some((n.strip_suffix(".png")?.parse().ok()?, n.clone())))
        .collect();
    layers.sort();
    ensure!(!layers.is_empty(), "the plate holds no layer pictures");
    let blobs = layers
        .iter()
        .map(|(_, name)| zip.bytes(name))
        .collect::<Result<Vec<_>>>()?;
    let screen_x = slicer.get("PWidth").and_then(Value::as_u64).unwrap_or(0) as u32;
    let controller = slicer
        .get("DisplayController")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let packing = match png_size(&blobs[0]) {
        Some((w, _)) if w * 3 == screen_x => Packing::Rgb,
        Some(_) if screen_x == 0 && controller == 1 => Packing::Rgb,
        _ => Packing::One,
    };
    let (width, height, pixels) =
        png_layers_as(&blobs, packing).context("could not read the layers")?;

    let mut s = base_settings();
    // Thickness in microns.
    if let Some(um) = num("Thickness").or(num("Depth")).filter(|t| *t > 0.0) {
        s.layer_mm = um / 1000.0;
    }
    s.exposure_s = num("CureTime").unwrap_or(s.exposure_s);
    s.bottom_exposure_s = num("SupportCureTime").unwrap_or(s.bottom_exposure_s);
    s.bottom_layers = num("SupportLayerNumber").unwrap_or(0.0).max(0.0) as u32;
    s.transition_layers = num("TransitionalLayer").unwrap_or(0.0).max(0.0) as u32;
    s.light_off_s = num("WaitBeforePrint").unwrap_or(0.0).max(0.0);
    s.rest_after_lift_s = num("TopWait").unwrap_or(0.0).max(0.0);
    if let Some(aa) = num("AntiAlias") {
        s.anti_alias = anti_alias(aa as u32);
    }
    // Lift heights; the speeds stay Amber's.
    let bottom = s.layer_move(0);
    let normal = s.layer_move(s.bottom_layers);
    let lift = |m: Move, mm: Option<f32>| Move {
        lift_mm: mm.filter(|v| *v >= 0.0).unwrap_or(m.lift_mm),
        ..m
    };
    s.set_moves(
        lift(bottom, num("SupportWaitHeight")),
        lift(normal, num("WaitHeight")),
    );
    if let Some(price) = num("ResinPrice").filter(|p| *p > 0.0) {
        s.price_per_liter = price;
    }
    let pixel = |key: &str, px: u32| num(key).filter(|p| *p > 0.0).map_or(0.0, |p| p * px as f32);
    let printer = profile
        .get("Title")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let preview = zip.bytes("3d.png").ok().and_then(|png| picture_file(&png));
    let count = pixels.len();
    Ok(Parts {
        format: PrintFormat::NanoDlp,
        kind: "NanoDLP plate".into(),
        printer,
        size_mm: [pixel("XPixelSize", width), pixel("YPixelSize", height), 0.0],
        version: 0,
        settings: s.clone(),
        width,
        height,
        steps: steps_from_settings(&s, count),
        pixels,
        preview,
    })
}
