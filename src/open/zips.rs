//! Zips of layer pictures: Prusa `.sl1`, Chitubox `.zip` and Klipper `.zip`
//! with their G-code, and Anycubic's zip (read in [`super::anycubic`]).

use super::{Parts, Pixels, Runs, Step, anti_alias, base_settings, picture_file};
use crate::printer::{Move, PrintFormat};
use anyhow::{Context, Result, bail, ensure};
use rayon::prelude::*;
use std::collections::HashMap;
use std::io::{Cursor, Read};
use zip::ZipArchive;

/// No entry of a print file unpacks past this.
const ENTRY_LIMIT: u64 = 1 << 30;

/// A zip's entries by name.
pub(crate) struct Archive<'a> {
    zip: ZipArchive<Cursor<&'a [u8]>>,
    names: Vec<String>,
}

impl<'a> Archive<'a> {
    pub fn new(data: &'a [u8]) -> Result<Self> {
        let zip = ZipArchive::new(Cursor::new(data)).context("the zip is damaged")?;
        let names = zip
            .file_names()
            .filter_map(|n| n.ok().map(|n| n.into_owned()))
            .collect();
        Ok(Self { zip, names })
    }

    pub fn has(&self, name: &str) -> bool {
        self.names.iter().any(|n| n == name)
    }

    pub fn bytes(&mut self, name: &str) -> Result<Vec<u8>> {
        let mut entry = self
            .zip
            .by_name(name)
            .with_context(|| format!("the zip holds no {name}"))?;
        ensure!(
            entry.size() <= ENTRY_LIMIT,
            "{name} unpacks to {} bytes",
            entry.size()
        );
        let mut out = Vec::with_capacity(entry.size() as usize);
        entry
            .by_ref()
            .take(ENTRY_LIMIT)
            .read_to_end(&mut out)
            .with_context(|| format!("could not unpack {name}"))?;
        Ok(out)
    }
}

pub(super) fn read(data: &[u8], ext: &str) -> Result<Parts> {
    let mut zip = Archive::new(data)?;
    if zip.has("anycubic_photon_resins.pwsp") {
        return super::anycubic::read_zip(&mut zip, ext);
    }
    if zip.has("config.ini") {
        return sl1(&mut zip, ext);
    }
    if zip.has("run.gcode") {
        let script = String::from_utf8_lossy(&zip.bytes("run.gcode")?).into_owned();
        return gcode(&mut zip, &script, PrintFormat::ChituZip);
    }
    let klipper = zip
        .names
        .iter()
        .find(|n| n.ends_with(".gcode") && !n.contains('/'))
        .cloned();
    if let Some(name) = klipper {
        let script = String::from_utf8_lossy(&zip.bytes(&name)?).into_owned();
        return gcode(&mut zip, &script, PrintFormat::KlipperZip);
    }
    bail!("the zip holds no print Amber knows: no layer settings, config.ini or G-code")
}

/// A layer picture, row by row into runs, so a 16K layer never needs a
/// full bitmap. Color pictures give the red channel, which a gray layer
/// stored as color copies into all three.
pub(super) fn png_layer(bytes: &[u8]) -> Result<(u32, u32, Pixels)> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().context("not a PNG picture")?;
    let (width, height, interlaced) = {
        let info = reader.info();
        (info.width, info.height, info.interlaced)
    };
    let total = width as usize * height as usize;
    if interlaced {
        let img = image::load_from_memory(bytes)
            .context("could not decode an interlaced PNG")?
            .to_luma8();
        let mut runs = Runs::new(total);
        runs.push_image(img.as_raw());
        return Ok((width, height, runs.finish()));
    }
    let channels = reader.output_color_type().0.samples();
    let mut runs = Runs::new(total);
    let mut gray = Vec::with_capacity(width as usize);
    while let Some(row) = reader.next_row().context("the PNG is damaged")? {
        let data = row.data();
        if channels == 1 {
            runs.push_image(data);
        } else {
            gray.clear();
            gray.extend(data.chunks_exact(channels).map(|px| px[0]));
            runs.push_image(&gray);
        }
    }
    Ok((width, height, runs.finish()))
}

/// Decode layer pictures in parallel; every one must have the size of the
/// first.
fn png_layers(blobs: &[Vec<u8>]) -> Result<(u32, u32, Vec<Pixels>)> {
    ensure!(!blobs.is_empty(), "the zip holds no layer pictures");
    let decoded = blobs
        .par_iter()
        .enumerate()
        .map(|(i, blob)| png_layer(blob).with_context(|| format!("layer {}", i + 1)))
        .collect::<Result<Vec<_>>>()?;
    let (width, height) = (decoded[0].0, decoded[0].1);
    let mut pixels = Vec::with_capacity(decoded.len());
    for (i, (w, h, px)) in decoded.into_iter().enumerate() {
        ensure!(
            (w, h) == (width, height),
            "layer {} is {w}×{h}, the first {width}×{height}",
            i + 1
        );
        pixels.push(px);
    }
    Ok((width, height, pixels))
}

/// `key = value` lines.
fn ini(text: &str) -> HashMap<String, String> {
    text.lines()
        .filter_map(|line| {
            let (k, v) = line.split_once('=')?;
            Some((k.trim().to_string(), v.trim().to_string()))
        })
        .collect()
}

fn number(map: &HashMap<String, String>, keys: &[&str]) -> Option<f32> {
    keys.iter()
        .find_map(|k| map.get(*k))
        .and_then(|v| v.trim().trim_end_matches("mm").parse::<f32>().ok())
        .filter(|v| v.is_finite())
}

fn sl1(zip: &mut Archive, ext: &str) -> Result<Parts> {
    let config = ini(&String::from_utf8_lossy(&zip.bytes("config.ini")?));
    let printer_ini = zip
        .bytes("prusaslicer.ini")
        .map(|b| ini(&String::from_utf8_lossy(&b)))
        .unwrap_or_default();
    let mut s = base_settings();
    s.layer_mm = number(&config, &["layerHeight"]).unwrap_or(0.05);
    s.exposure_s = number(&config, &["expTime"]).unwrap_or(s.exposure_s);
    s.bottom_exposure_s = number(&config, &["expTimeFirst"]).unwrap_or(s.bottom_exposure_s);
    // The printer cures the first layer at the first time, then fades
    // over the faded layers.
    s.bottom_layers = 1;
    s.transition_layers = number(&config, &["numFade"]).unwrap_or(0.0).max(0.0) as u32;
    s.resin = config.get("materialName").cloned().unwrap_or_default();
    if let Some(d) = number(&printer_ini, &["material_density"]).filter(|d| (0.5..=3.0).contains(d))
    {
        s.density_g_ml = d;
    }
    let job = config.get("jobDir").cloned().unwrap_or_default();
    let mut layers: Vec<(u32, String)> = zip
        .names
        .iter()
        .filter_map(|name| {
            let stem = name.strip_suffix(".png")?;
            if name.contains('/') {
                return None;
            }
            let digits = stem.strip_prefix(job.as_str()).unwrap_or(stem);
            let digits = &digits[digits.len()
                - digits
                    .chars()
                    .rev()
                    .take_while(char::is_ascii_digit)
                    .count()..];
            Some((digits.parse().ok()?, name.clone()))
        })
        .collect();
    layers.sort();
    ensure!(!layers.is_empty(), "the archive holds no layer pictures");
    let blobs = layers
        .iter()
        .map(|(_, name)| zip.bytes(name))
        .collect::<Result<Vec<_>>>()?;
    let (width, height, pixels) = png_layers(&blobs)?;
    // The screen's size, turned when the pictures are.
    let (px, py) = (
        number(&printer_ini, &["display_pixels_x"]).unwrap_or(0.0) as u32,
        number(&printer_ini, &["display_pixels_y"]).unwrap_or(0.0) as u32,
    );
    let (mut sx, mut sy) = (
        number(&printer_ini, &["display_width"]).unwrap_or(0.0),
        number(&printer_ini, &["display_height"]).unwrap_or(0.0),
    );
    if (px, py) == (height, width) && px != py {
        std::mem::swap(&mut sx, &mut sy);
    }
    let sz = number(&printer_ini, &["max_print_height"]).unwrap_or(0.0);
    let printer = config
        .get("printerProfile")
        .or_else(|| printer_ini.get("printer_settings_id"))
        .cloned()
        .unwrap_or_default();
    let preview = [
        "thumbnail/thumbnail800x480.png",
        "thumbnail/thumbnail400x400.png",
    ]
    .iter()
    .find_map(|name| zip.bytes(name).ok())
    .and_then(|png| picture_file(&png));
    let count = pixels.len();
    Ok(Parts {
        format: PrintFormat::Sl1,
        kind: if ext == "sl1s" {
            "SL1S".into()
        } else {
            "SL1".into()
        },
        printer,
        size_mm: [sx, sy, sz],
        version: 0,
        settings: s.clone(),
        width,
        height,
        steps: super::steps_from_settings(&s, count),
        pixels,
        preview,
    })
}

/// One layer of a G-code script: its height, the Z moves from the layer
/// before to this one as (height, mm/min), what it cures for, and the waits
/// at the top of the lift and before the cure.
#[derive(Default)]
struct ScriptLayer {
    z: f32,
    moves: Vec<(f32, f32)>,
    exposure_ms: f32,
    after_lift_ms: f32,
    before_cure_ms: f32,
    image: Option<String>,
}

/// Header `;key:value` lines and every layer between `;LAYER_START` and
/// `;LAYER_END`.
fn parse_script(script: &str) -> (HashMap<String, String>, Vec<ScriptLayer>) {
    let mut header = HashMap::new();
    let mut layers: Vec<ScriptLayer> = Vec::new();
    let mut current: Option<ScriptLayer> = None;
    let mut feed = 0.0f32;
    let mut light = false;
    let mut z_now = 0.0f32;
    for raw in script.lines() {
        let line = raw.trim();
        if line.starts_with(";LAYER_START") {
            if let Some(done) = current.take() {
                layers.push(done);
            }
            current = Some(ScriptLayer::default());
            continue;
        }
        if line.starts_with(";LAYER_END") {
            if let Some(done) = current.take() {
                layers.push(done);
            }
            continue;
        }
        let Some(layer) = current.as_mut() else {
            if let Some((k, v)) = line.strip_prefix(';').and_then(|l| l.split_once(':')) {
                header.insert(k.trim().to_string(), v.trim().to_string());
            }
            continue;
        };
        if let Some(z) = line.strip_prefix(";PositionZ:") {
            layer.z = z.trim().trim_end_matches("mm").parse().unwrap_or(0.0);
            continue;
        }
        let code = line.split(';').next().unwrap_or("").trim();
        let comment = line.split_once(';').map_or("", |(_, c)| c);
        let mut words = code.split_whitespace();
        let Some(command) = words.next() else {
            continue;
        };
        let arg = |letter: char| {
            code.split_whitespace()
                .skip(1)
                .find_map(|w| w.strip_prefix(letter))
                .and_then(|v| v.trim_matches('"').parse::<f32>().ok())
                .filter(|v| v.is_finite())
        };
        match command.to_ascii_uppercase().as_str() {
            "G0" | "G1" => {
                if let Some(f) = arg('F') {
                    feed = f;
                }
                if let Some(z) = arg('Z') {
                    layer.moves.push((z, feed));
                    z_now = z;
                }
            }
            "M106" => light = arg('S').is_some_and(|s| s > 0.0),
            "M1400" => {
                if arg('S').is_some_and(|s| s > 0.0) {
                    layer.exposure_ms += arg('P').unwrap_or(0.0);
                }
            }
            "G4" => {
                let ms = arg('P').unwrap_or_else(|| arg('S').unwrap_or(0.0) * 1000.0);
                if light {
                    layer.exposure_ms += ms;
                } else if comment.to_ascii_lowercase().contains("after lift")
                    || (z_now > layer.z + 1e-3 && layer.z > 0.0)
                {
                    layer.after_lift_ms += ms;
                } else {
                    layer.before_cure_ms += ms;
                }
            }
            "M6054" | "M1451" => {
                let name = code
                    .split('"')
                    .nth(1)
                    .map(str::to_string)
                    .filter(|n| !n.is_empty());
                layer.image = name;
            }
            _ => {}
        }
    }
    if let Some(done) = current.take() {
        layers.push(done);
    }
    (header, layers)
}

/// The trip of a layer from its Z moves, starting at the layer below:
/// up to the top in one or two legs, the first being the slow peel, then
/// down in one or two, the last being the slow approach.
fn script_move(from: f32, z: f32, moves: &[(f32, f32)]) -> Move {
    let mm_s = |feed: f32| feed / 60.0;
    let top = moves.iter().map(|m| m.0).fold(z, f32::max);
    let lift = top - z;
    // Not a number, as from "Z nan" in a broken script, counts as no lift.
    if lift.is_nan() || lift <= 1e-4 {
        let speed = mm_s(moves.last().map_or(60.0, |m| m.1));
        return Move::one_stage(0.0, speed, speed);
    }
    let peak = moves.iter().position(|m| m.0 >= top - 1e-4).unwrap_or(0);
    let (ups, downs) = (&moves[..=peak], &moves[peak + 1..]);
    let (first, last) = (ups[0], ups[ups.len() - 1]);
    let up = if ups.len() >= 2 {
        let peel = (first.0 - from).clamp(0.0, lift);
        [(peel, mm_s(first.1)), (lift - peel, mm_s(last.1))]
    } else {
        [(lift, mm_s(first.1)), (0.0, mm_s(first.1))]
    };
    let down = match downs {
        [] => [(lift, up[0].1), (0.0, up[0].1)],
        [one] => [(lift, mm_s(one.1)), (0.0, mm_s(one.1))],
        [fast, .., slow] => {
            let approach = (downs[downs.len() - 2].0 - z).clamp(0.0, lift);
            [(lift - approach, mm_s(fast.1)), (approach, mm_s(slow.1))]
        }
    };
    Move::from_stages(up, down)
}

fn gcode(zip: &mut Archive, script: &str, format: PrintFormat) -> Result<Parts> {
    let (header, layers) = parse_script(script);
    ensure!(!layers.is_empty(), "the G-code has no layers");
    let get = |keys: &[&str]| number(&header, keys);
    let mut s = base_settings();
    s.layer_mm = get(&["layerHeight", "LayerHeight"]).unwrap_or(0.05);
    s.exposure_s = get(&["normalExposureTime", "ExposureTime"]).unwrap_or(s.exposure_s);
    s.bottom_exposure_s = get(&[
        "bottomLayExposureTime",
        "bottomLayerExposureTime",
        "BottomExposureTime",
    ])
    .unwrap_or(s.bottom_exposure_s);
    s.bottom_layers = get(&["bottomLayerCount", "bottomLayCount", "BottomLayerCount"])
        .unwrap_or(1.0)
        .max(0.0) as u32;
    s.transition_layers = get(&["TransitionLayerCount"]).unwrap_or(0.0).max(0.0) as u32;
    if let Some(aa) = get(&["antiAliasLevel", "AntiAliasing"]) {
        s.anti_alias = anti_alias(aa as u32);
    }
    s.resin = ["resin", "MaterialName"]
        .iter()
        .find_map(|k| header.get(*k))
        .cloned()
        .unwrap_or_default();
    let printer = ["machineType", "MachineName"]
        .iter()
        .find_map(|k| header.get(*k))
        .cloned()
        .unwrap_or_default();
    let size = [
        get(&["machineX", "MachineX", "DisplayWidth"]).unwrap_or(0.0),
        get(&["machineY", "DisplayHeight", "MachineY"]).unwrap_or(0.0),
        get(&["machineZ", "MachineZ"]).unwrap_or(0.0),
    ];
    let mut steps = Vec::with_capacity(layers.len());
    let mut below = 0.0f32;
    for (i, layer) in layers.iter().enumerate() {
        let z = if layer.z > 0.0 {
            layer.z
        } else {
            s.layer_mm * (i + 1) as f32
        };
        steps.push(Step {
            z_top_mm: z,
            exposure_s: layer.exposure_ms / 1000.0,
            motion: script_move(below, z, &layer.moves),
        });
        below = z;
    }
    // The bottom and normal trips and waits are those the script runs.
    let normal_at = (s.bottom_layers as usize).min(layers.len() - 1);
    s.set_moves(steps[0].motion, steps[normal_at].motion);
    s.light_off_s = layers[normal_at].before_cure_ms / 1000.0;
    s.rest_after_lift_s = layers[normal_at].after_lift_ms / 1000.0;
    if s.light_off_s <= 0.0 {
        s.light_off_s = get(&["lightOffTime", "WaitTimeBeforeCure"]).unwrap_or(0.0);
    }

    let blobs = layers
        .iter()
        .enumerate()
        .map(|(i, layer)| {
            let name = layer
                .image
                .clone()
                .unwrap_or_else(|| format!("{}.png", i + 1));
            zip.bytes(&name)
        })
        .collect::<Result<Vec<_>>>()?;
    let (width, height, pixels) = png_layers(&blobs)?;
    let preview = ["preview.png", "preview_cropping.png"]
        .iter()
        .find_map(|name| zip.bytes(name).ok())
        .and_then(|png| picture_file(&png));
    Ok(Parts {
        format,
        kind: match format {
            PrintFormat::KlipperZip => "Klipper zip".into(),
            _ => "Chitubox zip".into(),
        },
        printer,
        size_mm: size,
        version: 0,
        settings: s,
        width,
        height,
        steps,
        pixels,
        preview,
    })
}
