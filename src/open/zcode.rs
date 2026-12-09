//! Zortrax Z-SUITE `.zcodex` and Uniz `.zcode`, two zips of gray layer
//! pictures and the script the printer runs.
//!
//! * ZCODEX: JSON manifests hold the times, which the script leaves to the
//!   printer; its moves are distances, and each lift counts from the layer
//!   just cured.
//! * ZCODE: `task.xml` holds the profile; the script moves to heights at
//!   cm/min and times every wait, and each of its lines is signed, so it is
//!   read the way the printer reads it, with the format's public key.

use super::script::{Cure, Dialect, Shown, cures};
use super::zips::{Archive, Packing, png_layers_as, script_move};
use super::{Parts, Step, anti_alias, base_settings, picture_file};
use crate::printer::{Move, PrintFormat, PrintSettings};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::collections::HashMap;

pub(super) fn is_zcodex(zip: &Archive) -> bool {
    zip.has("ResinMetadata") && zip.has("ResinGCodeData")
}

pub(super) fn is_zcode(zip: &Archive) -> bool {
    zip.has("task.xml") && zip.has("lcd.gcode")
}

fn text(zip: &mut Archive, name: &str) -> String {
    zip.bytes(name)
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default()
}

fn json(zip: &mut Archive, name: &str) -> Value {
    zip.bytes(name)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(Value::Null)
}

/// The digits a name ends with, as a number.
fn trailing_number(stem: &str) -> Option<usize> {
    let digits = stem.len() - stem.chars().rev().take_while(char::is_ascii_digit).count();
    stem[digits..].parse().ok()
}

/// The archive's numbered pictures under `folder`, in number order.
fn numbered(zip: &Archive, folder: &str) -> Vec<(usize, String)> {
    let mut found: Vec<(usize, String)> = zip
        .names()
        .iter()
        .filter_map(|n| {
            let stem = n.strip_prefix(folder)?.strip_suffix(".png")?;
            (!stem.contains('/')).then_some(())?;
            Some((trailing_number(stem)?, n.clone()))
        })
        .collect();
    found.sort();
    found
}

/// The picture each cure shows: by its number, by its name, or in order.
fn pictures_for(cures: &[Cure], pictures: &[(usize, String)]) -> Result<Vec<String>> {
    let by_number: HashMap<usize, usize> = pictures
        .iter()
        .enumerate()
        .map(|(at, (n, _))| (*n, at))
        .collect();
    let mut by_name: HashMap<&str, usize> = HashMap::new();
    for (at, (_, name)) in pictures.iter().enumerate() {
        by_name.insert(name, at);
        by_name.insert(name.rsplit('/').next().unwrap_or(name), at);
    }
    cures
        .iter()
        .enumerate()
        .map(|(k, cure)| {
            let at = match &cure.shown {
                Some(Shown::Number(n)) => by_number.get(n).copied().unwrap_or(*n),
                Some(Shown::Name(name)) => by_name.get(name.as_str()).copied().unwrap_or(k),
                None => k,
            };
            pictures
                .get(at)
                .map(|(_, name)| name.clone())
                .with_context(|| format!("layer {} shows a picture the file does not hold", k + 1))
        })
        .collect()
}

/// Each cure's height, time and trip. `from_below`: lifts count from the
/// layer just cured, else from the one about to be.
fn steps(cures: &[Cure], from_below: bool, s: &PrintSettings, timed: bool) -> Vec<Step> {
    let mut below = 0.0f32;
    cures
        .iter()
        .enumerate()
        .map(|(i, cure)| {
            let z = cure.layer.z;
            let step = Step {
                z_top_mm: z,
                exposure_s: if timed {
                    cure.layer.exposure_ms / 1000.0
                } else {
                    s.layer_exposure(i as u32)
                },
                motion: script_move(
                    below,
                    z,
                    if from_below { below } else { z },
                    &cure.layer.moves,
                ),
            };
            below = z;
            step
        })
        .collect()
}

/// The bottom and normal trips and waits as the script runs them.
fn script_settings(s: &mut PrintSettings, cures: &[Cure], steps: &[Step]) {
    let normal_at = (s.bottom_layers as usize).min(steps.len() - 1);
    s.set_moves(steps[0].motion, steps[normal_at].motion);
    let layer = &cures[normal_at].layer;
    if layer.before_cure_ms > 0.0 {
        s.light_off_s = layer.before_cure_ms / 1000.0;
    }
    s.rest_after_lift_s = layer.after_lift_ms / 1000.0;
}

pub(super) fn read_zcodex(zip: &mut Archive) -> Result<Parts> {
    let resin = json(zip, "ResinMetadata");
    let user = json(zip, "UserSettingsData");
    let num = |v: &Value, key: &str| v.get(key).and_then(Value::as_f64).map(|v| v as f32);
    let mut s = base_settings();
    s.layer_mm = num(&resin, "LayerThickness").unwrap_or(s.layer_mm);
    s.exposure_s = num(&resin, "LayerTime").map_or(s.exposure_s, |ms| ms / 1000.0);
    s.bottom_exposure_s =
        num(&resin, "BottomLayersTime").map_or(s.bottom_exposure_s, |ms| ms / 1000.0);
    s.bottom_layers = num(&resin, "BottomLayersNumber").unwrap_or(1.0).max(0.0) as u32;
    s.light_off_s = num(&resin, "BlankingLayerTime").map_or(0.0, |ms| ms / 1000.0);
    s.resin = resin
        .get("Material")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if let Some(aa) = num(&user, "AntiAliasing") {
        s.anti_alias = anti_alias(aa as u32);
    }
    let script = text(zip, "ResinGCodeData");
    let cures = cures(script.lines(), Dialect::ZSUITE);
    ensure!(!cures.is_empty(), "the script cures no layers");
    let names = pictures_for(&cures, &numbered(zip, "ResinSlicesData/"))?;
    let blobs = names
        .iter()
        .map(|name| zip.bytes(name))
        .collect::<Result<Vec<_>>>()?;
    let (width, height, pixels) = png_layers_as(&blobs, Packing::One)?;
    // The script times nothing: the printer takes the manifest's times.
    let steps = steps(&cures, true, &s, false);
    if cures.iter().any(|c| !c.layer.moves.is_empty()) {
        script_settings(&mut s, &cures, &steps);
    } else {
        let speed = |key: &str| {
            num(&user, key)
                .filter(|v| *v > 0.0)
                .map_or(1.0, |v| v / 60.0)
        };
        let lift = num(&user, "ZLiftDistance").unwrap_or(0.0).max(0.0);
        let trip = Move::one_stage(lift, speed("ZLiftFeedRate"), speed("ZLiftRetractRate"));
        s.set_moves(trip, trip);
    }
    let printer = user
        .get("Printer")
        .and_then(Value::as_str)
        .unwrap_or("Zortrax Inkspire")
        .to_string();
    let preview = zip
        .bytes("Preview.png")
        .ok()
        .and_then(|png| picture_file(&png));
    Ok(Parts {
        format: PrintFormat::Zcodex,
        kind: "Z-SUITE ZCODEX".into(),
        printer,
        size_mm: [0.0; 3],
        version: 0,
        settings: s,
        width,
        height,
        steps,
        pixels,
        preview,
    })
}

/// An attribute of the first `<element ...>` in some XML, its entities
/// undone.
fn attribute(xml: &str, element: &str, name: &str) -> Option<String> {
    let start = xml.find(&format!("<{element} "))?;
    let tag = &xml[start..start + xml[start..].find('>')?];
    let key = format!(" {name}=\"");
    let from = tag.find(&key)? + key.len();
    let value = &tag[from..from + tag[from..].find('"')?];
    Some(
        value
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'")
            .replace("&amp;", "&"),
    )
}

pub(super) fn read_zcode(zip: &mut Archive) -> Result<Parts> {
    let task = text(zip, "task.xml");
    let get = |element: &str, name: &str| {
        attribute(&task, element, name)
            .and_then(|v| v.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite())
    };
    let mut s = base_settings();
    s.layer_mm = get("Slice", "thickness").unwrap_or(s.layer_mm);
    s.exposure_s = get("Slice", "exposure").map_or(s.exposure_s, |ms| ms / 1000.0);
    s.bottom_exposure_s =
        get("Slice", "exposure_bottom").map_or(s.bottom_exposure_s, |ms| ms / 1000.0);
    s.bottom_layers = get("Slice", "bottom_layers").unwrap_or(1.0).max(0.0) as u32;
    s.light_off_s = get("Slice", "cooldown").map_or(0.0, |ms| ms / 1000.0);
    if let Some(aa) = get("Slice", "anti_aliasing_level") {
        s.anti_alias = anti_alias(aa as u32);
    }
    s.resin = attribute(&task, "Profile", "name").unwrap_or_default();
    let lines = crate::zcode::unsign_script(&text(zip, "lcd.gcode"));
    let cures = cures(lines.iter().map(String::as_str), Dialect::UNIZ);
    ensure!(!cures.is_empty(), "the script cures no layers");
    let names = pictures_for(&cures, &numbered(zip, ""))?;
    let blobs = names
        .iter()
        .map(|name| zip.bytes(name))
        .collect::<Result<Vec<_>>>()?;
    let (width, height, pixels) = png_layers_as(&blobs, Packing::One)?;
    let steps = steps(&cures, false, &s, true);
    script_settings(&mut s, &cures, &steps);
    let pixel_mm = get("Device", "pixel_size").unwrap_or(0.0) / 1000.0;
    let printer = match attribute(&task, "Device", "type") {
        Some(kind) if !kind.is_empty() => format!("Uniz {kind}"),
        _ => String::new(),
    };
    let preview = zip
        .bytes("preview.png")
        .ok()
        .and_then(|png| picture_file(&png));
    Ok(Parts {
        format: PrintFormat::Zcode,
        kind: "Uniz ZCODE".into(),
        printer,
        size_mm: [
            width as f32 * pixel_mm,
            height as f32 * pixel_mm,
            get("Device", "z").unwrap_or(0.0),
        ],
        version: 0,
        settings: s,
        width,
        height,
        steps,
        pixels,
        preview,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attributes_come_out_of_their_element() {
        let xml = "<Print>\n  <Device z=\"220\" type=\"IBEE\" />\n  <Profile name=\"A &amp; B\">\n    <Slice exposure=\"2500\" thickness=\"0.05\" />";
        assert_eq!(attribute(xml, "Device", "z").as_deref(), Some("220"));
        assert_eq!(attribute(xml, "Profile", "name").as_deref(), Some("A & B"));
        assert_eq!(
            attribute(xml, "Slice", "thickness").as_deref(),
            Some("0.05")
        );
        assert_eq!(attribute(xml, "Slice", "z"), None);
        assert_eq!(attribute(xml, "Job", "name"), None);
    }
}
