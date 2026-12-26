//! Zips of layer pictures: Prusa `.sl1`, Chitubox `.zip` and Klipper `.zip`
//! with their G-code, UniFormation `.jxs` with its action list, and
//! Anycubic's zip (read in [`super::anycubic`]).

use super::{Parts, Pixels, Runs, Step, anti_alias, base_settings, picture_file};
use crate::printer::{Move, PrintFormat};
use anyhow::{Context, Result, bail, ensure};
use rayon::prelude::*;
use serde_json::Value;
use std::collections::HashMap;
use std::io::{Cursor, Read};
use zip::ZipArchive;

/// No entry of a print file unpacks past this.
const ENTRY_LIMIT: u64 = 1 << 30;

/// What all its entries may unpack to: this and a few times the file's own
/// size. Layer pictures are packed already and hardly grow, so a real file
/// stays far below it.
const TOTAL_LIMIT: u64 = 2 << 30;

/// A zip's entries by name.
pub(crate) struct Archive<'a> {
    zip: ZipArchive<Cursor<&'a [u8]>>,
    names: Vec<String>,
    /// How much more may still be unpacked.
    left: u64,
}

impl<'a> Archive<'a> {
    pub fn new(data: &'a [u8]) -> Result<Self> {
        let zip = ZipArchive::new(Cursor::new(data)).context("the zip is damaged")?;
        let names = zip
            .file_names()
            .filter_map(|n| n.ok().map(|n| n.into_owned()))
            .collect();
        let left = TOTAL_LIMIT + 4 * data.len() as u64;
        Ok(Self { zip, names, left })
    }

    pub fn has(&self, name: &str) -> bool {
        self.names.iter().any(|n| n == name)
    }

    pub fn names(&self) -> &[String] {
        &self.names
    }

    pub fn bytes(&mut self, name: &str) -> Result<Vec<u8>> {
        let mut entry = self
            .zip
            .by_name(name)
            .with_context(|| format!("the zip holds no {name}"))?;
        let limit = ENTRY_LIMIT.min(self.left);
        ensure!(
            entry.size() <= limit,
            "{name} unpacks to {} bytes",
            entry.size()
        );
        // The size in the zip's directory is only a claim: room for a
        // little of it to start, and a part that unpacks past the limit
        // is refused rather than cut short.
        let mut out = Vec::with_capacity(entry.size().min(16 << 20) as usize);
        entry
            .by_ref()
            .take(limit + 1)
            .read_to_end(&mut out)
            .with_context(|| format!("could not unpack {name}"))?;
        ensure!(
            out.len() as u64 <= limit,
            "{name} unpacks past {limit} bytes"
        );
        self.left -= out.len() as u64;
        Ok(out)
    }
}

pub(super) fn read(data: &[u8], ext: &str) -> Result<Parts> {
    let mut zip = Archive::new(data)?;
    if zip.has("anycubic_photon_resins.pwsp") {
        return super::anycubic::read_zip(&mut zip, ext);
    }
    // A JXS keeps a config.ini too, beside the action list.
    if zip.has("control.json") {
        return jxs(&mut zip);
    }
    if zip.has("config.ini") {
        return sl1(&mut zip, ext);
    }
    if zip.has("run.gcode") {
        let script = String::from_utf8_lossy(&zip.bytes("run.gcode")?).into_owned();
        return gcode(&mut zip, &script, PrintFormat::ChituZip);
    }
    if super::zcode::is_zcodex(&zip) {
        return super::zcode::read_zcodex(&mut zip);
    }
    if super::zcode::is_zcode(&zip) {
        return super::zcode::read_zcode(&mut zip);
    }
    if super::nanodlp::recognizes(&zip) {
        return super::nanodlp::read(&mut zip);
    }
    if super::cws::recognizes(&zip) {
        return super::cws::read(&mut zip);
    }
    let klipper = zip
        .names
        .iter()
        .find(|n| n.ends_with(".gcode") && !n.contains('/'))
        .cloned();
    if let Some(name) = klipper {
        let script = String::from_utf8_lossy(&zip.bytes(&name)?).into_owned();
        if ext == "cws" || super::cws::is_cws_script(&script) {
            return super::cws::read(&mut zip);
        }
        return gcode(&mut zip, &script, PrintFormat::KlipperZip);
    }
    bail!(
        "the zip holds no print Amber knows: no layer settings, config.ini, action list or G-code"
    )
}

/// How a layer picture holds the screen's pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Packing {
    /// One pixel each. Color pictures give their red channel, which a gray
    /// layer stored as color copies into all three.
    One,
    /// Three pixels in each picture pixel, left to right as red, green and
    /// blue: monochrome screens driven as color ones.
    Rgb,
    /// As [`Packing::Rgb`], blue first.
    Bgr,
}

impl Packing {
    fn per_pixel(self) -> usize {
        if self == Self::One { 1 } else { 3 }
    }

    /// One row of picture samples, `channels` a pixel, as screen grays.
    fn unpack(self, data: &[u8], channels: usize, out: &mut Vec<u8>) {
        out.clear();
        for px in data.chunks_exact(channels) {
            match self {
                Self::One => out.push(px[0]),
                Self::Rgb => out.extend_from_slice(&px[..3]),
                Self::Bgr => out.extend_from_slice(&[px[2], px[1], px[0]]),
            }
        }
    }
}

/// A PNG's width and height, from its header.
pub(super) fn png_size(bytes: &[u8]) -> Option<(u32, u32)> {
    let reader = png::Decoder::new(Cursor::new(bytes)).read_info().ok()?;
    let info = reader.info();
    Some((info.width, info.height))
}

/// A layer picture, row by row into runs, so a 16K layer never needs a
/// full bitmap. It holds its pixels as `packing` says; the width is the
/// screen's.
pub(super) fn png_layer_as(bytes: &[u8], packing: Packing) -> Result<(u32, u32, Pixels)> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().context("not a PNG picture")?;
    let (png_width, height, interlaced) = {
        let info = reader.info();
        (info.width, info.height, info.interlaced)
    };
    super::check_size(png_width, height)?;
    let width = png_width * packing.per_pixel() as u32;
    super::check_size(width, height)?;
    let total = width as usize * height as usize;
    let mut runs = Runs::new(total);
    let mut gray = Vec::with_capacity(width as usize);
    if interlaced {
        let img = image::load_from_memory(bytes).context("could not decode an interlaced PNG")?;
        if packing == Packing::One {
            runs.push_image(img.to_luma8().as_raw());
        } else {
            let rgb = img.to_rgb8();
            for row in rgb.as_raw().chunks_exact(png_width as usize * 3) {
                packing.unpack(row, 3, &mut gray);
                runs.push_image(&gray);
            }
        }
        return Ok((width, height, runs.finish()));
    }
    let channels = reader.output_color_type().0.samples();
    ensure!(
        packing == Packing::One || channels >= 3,
        "the layers pack three pixels into each, but they are gray pictures"
    );
    while let Some(row) = reader.next_row().context("the PNG is damaged")? {
        let data = row.data();
        if channels == 1 {
            runs.push_image(data);
        } else {
            packing.unpack(data, channels, &mut gray);
            runs.push_image(&gray);
        }
    }
    Ok((width, height, runs.finish()))
}

/// Decode layer pictures in parallel; every one must have the size of the
/// first.
fn png_layers(blobs: &[Vec<u8>]) -> Result<(u32, u32, Vec<Pixels>)> {
    png_layers_as(blobs, Packing::One)
}

/// [`png_layers`] for pictures that hold their pixels as `packing` says.
pub(super) fn png_layers_as(
    blobs: &[Vec<u8>],
    packing: Packing,
) -> Result<(u32, u32, Vec<Pixels>)> {
    ensure!(!blobs.is_empty(), "the zip holds no layer pictures");
    let decoded = blobs
        .par_iter()
        .enumerate()
        .map(|(i, blob)| png_layer_as(blob, packing).with_context(|| format!("layer {}", i + 1)))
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
pub(super) fn ini(text: &str) -> HashMap<String, String> {
    text.lines()
        .filter_map(|line| {
            let (k, v) = line.split_once('=')?;
            Some((k.trim().to_string(), v.trim().to_string()))
        })
        .collect()
}

pub(super) fn number(map: &HashMap<String, String>, keys: &[&str]) -> Option<f32> {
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
pub(super) struct ScriptLayer {
    pub z: f32,
    pub moves: Vec<(f32, f32)>,
    pub exposure_ms: f32,
    pub after_lift_ms: f32,
    pub before_cure_ms: f32,
    pub image: Option<String>,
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

/// The trip of a layer at `z` from its Z moves, starting at the layer below
/// (`from`): up to the top in one or two legs, the first being the slow
/// peel, then down in one or two, the last being the slow approach. The
/// lift counts from `base`: the new layer for scripts that move to heights,
/// the layer just cured for those that move by distances.
pub(super) fn script_move(from: f32, z: f32, base: f32, moves: &[(f32, f32)]) -> Move {
    let mm_s = |feed: f32| feed / 60.0;
    let top = moves.iter().map(|m| m.0).fold(z, f32::max);
    // Not a number, as from "Z nan" in a broken script, counts as no lift,
    // and so does a plate that never rises past the layer.
    if top.is_nan() || top - z <= 1e-4 {
        let speed = mm_s(moves.last().map_or(60.0, |m| m.1));
        return Move::one_stage(0.0, speed, speed);
    }
    // Scripts give heights to the micron, and differences of heights far
    // up the axis carry float noise below that: without it, layers that
    // lift alike compare equal.
    let micron = |mm: f32| (mm * 1000.0).round() / 1000.0;
    let lift = micron(top - base.min(z));
    let peak = moves.iter().position(|m| m.0 >= top - 1e-4).unwrap_or(0);
    let (ups, downs) = (&moves[..=peak], &moves[peak + 1..]);
    let (first, last) = (ups[0], ups[ups.len() - 1]);
    let up = if ups.len() >= 2 {
        let peel = micron(first.0 - from).clamp(0.0, lift);
        [(peel, mm_s(first.1)), (lift - peel, mm_s(last.1))]
    } else {
        [(lift, mm_s(first.1)), (0.0, mm_s(first.1))]
    };
    let down = match downs {
        [] => [(lift, up[0].1), (0.0, up[0].1)],
        [one] => [(lift, mm_s(one.1)), (0.0, mm_s(one.1))],
        [fast, .., slow] => {
            let approach = micron(downs[downs.len() - 2].0 - z).clamp(0.0, lift);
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
            motion: script_move(below, z, z, &layer.moves),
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

/// UniFormation `.jxs`: `config.ini`, layer pictures and `control.json`, the
/// action list the printer runs in order. Z moves are relative after `G91`,
/// lifts count from the layer just cured, and the board does not wait for a
/// move to finish, so a delay as long as the move follows it.
fn jxs(zip: &mut Archive) -> Result<Parts> {
    let config = ini(&String::from_utf8_lossy(&zip.bytes("config.ini")?));
    let control: Value =
        serde_json::from_slice(&zip.bytes("control.json")?).context("control.json is damaged")?;
    let actions = control
        .get("action_list")
        .and_then(Value::as_array)
        .context("control.json has no action list")?;
    let relative = config.get("GcodeHeader").is_some_and(|header| {
        header
            .split('|')
            .any(|code| code.trim().eq_ignore_ascii_case("G91"))
    });
    let layers = jxs_layers(actions, relative);
    ensure!(!layers.is_empty(), "the action list shows no layers");
    let get = |keys: &[&str]| number(&config, keys);
    let mut s = base_settings();
    s.layer_mm = get(&["layerHeight"]).unwrap_or(0.05);
    s.exposure_s = get(&["LayerTime"]).map_or(s.exposure_s, |ms| ms / 1000.0);
    s.bottom_exposure_s = get(&["FirstLayerTime"]).map_or(s.bottom_exposure_s, |ms| ms / 1000.0);
    s.bottom_layers = get(&["NumBottomLayers"]).unwrap_or(1.0).max(0.0) as u32;
    s.transition_layers = get(&["NumFade"]).unwrap_or(0.0).max(0.0) as u32;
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
            motion: script_move(below, z, below, &layer.moves),
        });
        below = z;
    }
    let normal_at = (s.bottom_layers as usize).min(layers.len() - 1);
    s.set_moves(steps[0].motion, steps[normal_at].motion);
    s.light_off_s = layers[normal_at].before_cure_ms / 1000.0;
    s.rest_after_lift_s = layers[normal_at].after_lift_ms / 1000.0;
    if s.light_off_s <= 0.0 {
        s.light_off_s = get(&["ZMoveTimeCompensation"]).map_or(0.0, |ms| ms / 1000.0);
    }
    let blobs = layers
        .iter()
        .map(|layer| zip.bytes(layer.image.as_deref().unwrap_or_default()))
        .collect::<Result<Vec<_>>>()?;
    let (width, height, pixels) = png_layers(&blobs)?;
    Ok(Parts {
        format: PrintFormat::Jxs,
        kind: "JXS".into(),
        printer: String::new(),
        size_mm: [0.0; 3],
        version: 0,
        settings: s,
        width,
        height,
        steps,
        pixels,
        preview: None,
    })
}

/// Every layer a JXS action list cures: the moves into it as heights, its
/// picture, its light time and the waits before it. A move after a cure
/// starts the trip into the next layer.
fn jxs_layers(actions: &[Value], relative: bool) -> Vec<ScriptLayer> {
    let mut run = JxsRun {
        relative,
        ..JxsRun::default()
    };
    for action in actions {
        let (Some(kind), Some(value)) = (action.get(0).and_then(Value::as_str), action.get(1))
        else {
            continue;
        };
        match kind {
            "gcode" => value
                .as_str()
                .unwrap_or_default()
                .lines()
                .for_each(|line| run.gcode(line)),
            "delay" => run.wait(value.as_f64().unwrap_or(0.0) as f32),
            "slice" => {
                if let Some(path) = value.as_str().filter(|p| !p.starts_with('<')) {
                    run.show(path);
                }
            }
            _ => {}
        }
    }
    if run.shown {
        run.layers.push(run.next);
    }
    run.layers
}

/// Where a JXS action list has got to.
#[derive(Default)]
struct JxsRun {
    layers: Vec<ScriptLayer>,
    /// The layer being reached, then cured.
    next: ScriptLayer,
    /// Waits at a height before the picture shows, sorted into after the
    /// lift or before the cure once the layer's height is known.
    rests: Vec<(f32, f32)>,
    /// The next layer's picture is up.
    shown: bool,
    light: bool,
    relative: bool,
    /// Kept in double precision: thousands of relative moves add up to it.
    z: f64,
    /// mm/min.
    feed: f32,
    /// The time the last move takes, which the delay after it covers.
    moving_ms: f32,
}

impl JxsRun {
    fn gcode(&mut self, line: &str) {
        let code = line.split(';').next().unwrap_or("").trim();
        let Some(command) = code.split_whitespace().next() else {
            return;
        };
        let arg = |letter: char| {
            code.split_whitespace()
                .skip(1)
                .find_map(|w| {
                    w.strip_prefix(letter)
                        .or_else(|| w.strip_prefix(letter.to_ascii_lowercase()))
                })
                .and_then(|v| v.parse::<f64>().ok())
                .filter(|v| v.is_finite())
        };
        match command.to_ascii_uppercase().as_str() {
            "G90" => self.relative = false,
            "G91" => self.relative = true,
            "G28" => self.z = 0.0,
            "G0" | "G1" => {
                if let Some(f) = arg('F') {
                    self.feed = f as f32;
                }
                if let Some(v) = arg('Z') {
                    if self.shown {
                        self.layers.push(std::mem::take(&mut self.next));
                        self.shown = false;
                    }
                    let to = if self.relative { self.z + v } else { v };
                    self.next.moves.push((to as f32, self.feed));
                    self.moving_ms = if self.feed > 0.0 {
                        (to - self.z).abs() as f32 / self.feed * 60_000.0
                    } else {
                        f32::INFINITY
                    };
                    self.z = to;
                }
            }
            "M106" => self.light = arg('S').is_some_and(|s| s > 0.0),
            "G4" => self.wait(arg('P').unwrap_or_else(|| arg('S').unwrap_or(0.0) * 1000.0) as f32),
            _ => {}
        }
    }

    fn wait(&mut self, ms: f32) {
        if !ms.is_finite() || ms <= 0.0 {
            return;
        }
        if self.light {
            self.next.exposure_ms += ms;
            return;
        }
        let rest = ms - ms.min(self.moving_ms);
        self.moving_ms = 0.0;
        // The move time rounded up to whole milliseconds is not a rest.
        if rest > 1.0 && !self.shown {
            self.rests.push((self.z as f32, rest));
        }
    }

    fn show(&mut self, path: &str) {
        if self.shown {
            // A second picture at the same height is a layer of its own.
            self.layers.push(std::mem::take(&mut self.next));
        }
        let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
        self.next.image = Some(name.to_string());
        // Heights are whole microns in the files.
        let z = ((self.z * 1000.0).round() / 1000.0) as f32;
        self.next.z = z;
        for (at, ms) in self.rests.drain(..) {
            if at > z + 1e-3 {
                self.next.after_lift_ms += ms;
            } else {
                self.next.before_cure_ms += ms;
            }
        }
        self.shown = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A JXS action list for `count` layers `layer_um` thick, each lifted
    /// `lift_um` from the layer before, as relative moves.
    fn actions(count: usize, layer_um: i64, lift_um: i64) -> Vec<Value> {
        let mm = |um: i64| format!("{:.3}", um as f64 / 1000.0);
        let mut out = vec![json!(["gcode", "G21"]), json!(["gcode", "G91"])];
        for i in 0..count {
            out.push(json!(["gcode", format!("G0 Z{} F120", mm(lift_um))]));
            out.push(json!(["delay", 3000]));
            out.push(json!(["delay", 500]));
            out.push(json!([
                "gcode",
                format!("G0 Z{} F180", mm(layer_um - lift_um))
            ]));
            // 5.95 mm at 3 mm/s, in whole milliseconds rounded up.
            out.push(json!(["delay", 1984]));
            out.push(json!(["delay", 1500]));
            out.push(json!(["layerno", i + 1]));
            out.push(json!(["slice", format!("{{PWD}}/{i:05}.png")]));
            out.push(json!(["gcode", "M106 S255"]));
            out.push(json!(["delay", 2500]));
            out.push(json!(["gcode", "M106 S0"]));
            out.push(json!(["slice", "<BLANK>"]));
        }
        out
    }

    #[test]
    fn a_tall_jxs_keeps_even_layers_and_its_waits() {
        let layers = jxs_layers(&actions(3000, 50, 6000), false);
        assert_eq!(layers.len(), 3000);
        let mut below = 0.0f32;
        for (i, layer) in layers.iter().enumerate() {
            let top = (i + 1) as f32 * 0.05;
            assert!((layer.z - top).abs() < 1e-4, "layer {i} at {}", layer.z);
            assert!(
                (layer.z - below - 0.05).abs() < 1e-4,
                "layer {i} is {} thick",
                layer.z - below
            );
            below = layer.z;
            assert_eq!(layer.image.as_deref(), Some(format!("{i:05}.png").as_str()));
            assert_eq!(layer.exposure_ms, 2500.0);
            // The delays after the moves cover them; the rests are extra.
            assert_eq!(layer.after_lift_ms, 500.0, "layer {i}");
            assert_eq!(layer.before_cure_ms, 1500.0, "layer {i}");
        }
        // Every layer lifts the same 6 mm from the one before.
        let first = script_move(0.0, layers[0].z, 0.0, &layers[0].moves);
        assert_eq!(first.lift_mm, 6.0);
        for pair in layers.windows(2) {
            let (below, layer) = (&pair[0], &pair[1]);
            let m = script_move(below.z, layer.z, below.z, &layer.moves);
            assert_eq!(m, first, "layer at {}", layer.z);
        }
    }
}
