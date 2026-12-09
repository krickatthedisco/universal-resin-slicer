//! NovaMaker and Creation Workshop `.cws`. The print-wide settings are in
//! NovaMaker's `slice.conf`, Creation Workshop's `.slicing` build profile or
//! the header of the script; the layers are pictures, and the script moves
//! the plate by distances, shows a layer with `;<Slice> n` and waits with
//! `;<Delay> ms`. NovaMaker lifts before each cure and Creation Workshop
//! after it, so whatever happens between two cures belongs to the second.

use super::zips::{Archive, Packing, ScriptLayer, ini, png_layers_as, png_size, script_move};
use super::{Parts, Step, anti_alias, base_settings, times_from_steps};
use crate::printer::{Move, PrintFormat};
use anyhow::{Context, Result, bail, ensure};
use std::collections::HashMap;

/// True for a zip with a `.cws` print's settings in it.
pub(super) fn recognizes(zip: &Archive) -> bool {
    zip.has("slice.conf") || zip.has("manifest.xml") || profile_name(zip).is_some()
}

/// True for a script that shows and times layers the Creation Workshop way.
pub(super) fn is_cws_script(script: &str) -> bool {
    script.contains(";<Slice>") || script.contains(";<Delay>")
}

fn profile_name(zip: &Archive) -> Option<String> {
    zip.names()
        .iter()
        .find(|n| n.ends_with(".slicing") && !n.contains('/'))
        .cloned()
}

fn text(zip: &mut Archive, name: &str) -> String {
    zip.bytes(name)
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default()
}

pub(super) fn read(zip: &mut Archive) -> Result<Parts> {
    let manifest = text(zip, "manifest.xml");
    let profile = profile_name(zip)
        .map(|name| text(zip, &name))
        .unwrap_or_default();
    let conf = ini(&text(zip, "slice.conf"));
    let script_name = xml_value(&manifest, "GCode")
        .and_then(|g| xml_value(&g, "name"))
        .filter(|name| zip.has(name))
        .or_else(|| {
            zip.names()
                .iter()
                .find(|n| n.ends_with(".gcode") && !n.contains('/'))
                .cloned()
        })
        .context("the .cws holds no script")?;
    let script = text(zip, &script_name);
    let v = values(&conf, &profile, &header(&script));
    let cures = cures(&script);
    ensure!(!cures.is_empty(), "the script cures no layers");

    // The pictures in the order the slice numbers count them.
    let listed = xml_value(&manifest, "Slices")
        .map(|slices| xml_values(&slices, "name"))
        .unwrap_or_default();
    let pictures: Vec<(usize, String)> = if listed.is_empty() {
        let mut found: Vec<(usize, String)> = zip
            .names()
            .iter()
            .filter(|n| !n.contains('/'))
            .filter_map(|n| Some((trailing_number(n.strip_suffix(".png")?)?, n.clone())))
            .collect();
        found.sort();
        found
    } else {
        listed.into_iter().enumerate().collect()
    };
    let by_number: HashMap<usize, usize> = pictures
        .iter()
        .enumerate()
        .map(|(at, (n, _))| (*n, at))
        .collect();
    let mut blobs = Vec::with_capacity(cures.len());
    for (k, cure) in cures.iter().enumerate() {
        let at = match cure.slice {
            Some(n) => by_number.get(&n).copied().unwrap_or(n),
            None => k,
        };
        let Some((_, name)) = pictures.get(at) else {
            bail!(
                "layer {} shows picture {}, which the .cws does not hold",
                k + 1,
                cure.slice.unwrap_or(k)
            );
        };
        blobs.push(zip.bytes(name)?);
    }
    // A monochrome screen driven as a color one: three pixels a picture
    // pixel, blue first.
    let screen_x = v.get("res_x").copied().unwrap_or(0.0) as u32;
    let packing = match png_size(&blobs[0]) {
        Some((w, _)) if w > 0 && w * 3 == screen_x => Packing::Bgr,
        _ => Packing::One,
    };
    let (width, height, pixels) = png_layers_as(&blobs, packing)?;

    let mut s = base_settings();
    let get = |key: &str| v.get(key).copied();
    if let Some(t) = get("layer_mm").filter(|t| *t > 0.0) {
        s.layer_mm = t;
    }
    // A plate homed to the screen cures the first layer at zero.
    let shift = if cures[0].layer.z <= 1e-4 {
        s.layer_mm
    } else {
        0.0
    };
    let moved = cures.iter().any(|c| !c.layer.moves.is_empty());
    let mut steps = Vec::with_capacity(cures.len());
    let mut below = 0.0f32;
    for cure in &cures {
        let z = cure.layer.z + shift;
        let moves: Vec<(f32, f32)> = cure
            .layer
            .moves
            .iter()
            .map(|&(at, feed)| (at + shift, feed))
            .collect();
        // Creation Workshop lifts from the layer it cured; NovaMaker to
        // the lift above the layer it is about to cure.
        let base = if cure.lift_after_cure { below } else { z };
        steps.push(Step {
            z_top_mm: z,
            exposure_s: cure.layer.exposure_ms / 1000.0,
            motion: script_move(below, z, base, &moves),
        });
        below = z;
    }

    if let Some(ms) = get("exposure_ms") {
        s.exposure_s = ms / 1000.0;
        s.bottom_exposure_s = get("bottom_ms").map_or(s.exposure_s, |ms| ms / 1000.0);
        s.bottom_layers = get("bottom_layers").unwrap_or(1.0).max(0.0) as u32;
    } else {
        times_from_steps(&mut s, &steps);
        if let Some(n) = get("bottom_layers") {
            s.bottom_layers = n.max(0.0) as u32;
        }
    }
    if let Some(aa) = get("aa") {
        s.anti_alias = anti_alias(aa as u32);
    }
    let normal_at = (s.bottom_layers as usize).min(steps.len() - 1);
    if moved {
        s.set_moves(steps[0].motion, steps[normal_at].motion);
        s.light_off_s = cures[normal_at].layer.before_cure_ms / 1000.0;
        s.rest_after_lift_s = cures[normal_at].layer.after_lift_ms / 1000.0;
    } else {
        // A script that leaves the lifts to the printer: the settings'.
        let mm_s = |feed: Option<f32>| feed.filter(|f| *f > 0.0).map_or(1.0, |f| f / 60.0);
        let lift = get("lift_mm").unwrap_or(0.0).max(0.0);
        let up = mm_s(get("lift_feed"));
        let bottom_up = mm_s(get("bottom_lift_feed").or(get("lift_feed")));
        let down = mm_s(get("retract_feed"));
        s.set_moves(
            Move::one_stage(lift, bottom_up, down),
            Move::one_stage(lift, up, down),
        );
        for (i, step) in steps.iter_mut().enumerate() {
            step.motion = s.layer_move(i as u32);
        }
    }
    if s.light_off_s <= 0.0 {
        s.light_off_s = get("wait_ms").map_or(0.0, |ms| ms / 1000.0);
    }
    if s.rest_after_lift_s <= 0.0 {
        s.rest_after_lift_s = get("top_ms").map_or(0.0, |ms| ms / 1000.0);
    }

    let per_mm = |key: &str, px: u32| get(key).filter(|p| *p > 0.0).map_or(0.0, |p| px as f32 / p);
    let kind = if conf.is_empty() && !(manifest.is_empty() && profile.is_empty()) {
        "Creation Workshop CWS"
    } else if packing == Packing::Bgr {
        "NovaMaker CWS (RGB)"
    } else {
        "NovaMaker CWS"
    };
    Ok(Parts {
        format: PrintFormat::Cws,
        kind: kind.into(),
        printer: String::new(),
        size_mm: [
            per_mm("ppm_x", width),
            per_mm("ppm_y", height),
            get("size_z").unwrap_or(0.0),
        ],
        version: 0,
        settings: s,
        width,
        height,
        steps,
        pixels,
        preview: None,
    })
}

/// The print-wide values a `.cws` keeps, from whichever of its files names
/// them first: `slice.conf`, the `.slicing` profile, the script's header.
/// Times are milliseconds and speeds mm/min.
fn values(
    conf: &HashMap<String, String>,
    profile: &str,
    header: &HashMap<String, String>,
) -> HashMap<&'static str, f32> {
    const NAMES: [(&str, &str, &str, &str); 16] = [
        ("ppm_x", "xppm", "DotsPermmX", "Pix per mm X"),
        ("ppm_y", "yppm", "DotsPermmY", "Pix per mm Y"),
        ("res_x", "xres", "XResolution", "X Resolution"),
        ("res_y", "yres", "YResolution", "Y Resolution"),
        ("layer_mm", "thickness", "", "Layer Thickness"),
        ("exposure_ms", "layers_expo_ms", "", "Layer Time"),
        ("bottom_ms", "head_layers_expo_ms", "", "Bottom Layers Time"),
        (
            "bottom_layers",
            "head_layers_num",
            "",
            "Number of Bottom Layers",
        ),
        (
            "wait_ms",
            "wait_before_expo_ms",
            "BlankTime",
            "Blanking Layer Time",
        ),
        ("top_ms", "", "TopTime", ""),
        ("lift_mm", "lift_distance", "LiftDistance", "Lift Distance"),
        (
            "lift_feed",
            "lift_up_speed",
            "LiftFeedRate",
            "Z Lift Feed Rate",
        ),
        (
            "bottom_lift_feed",
            "",
            "BottomLiftFeedRate",
            "Z Bottom Lift Feed Rate",
        ),
        (
            "retract_feed",
            "lift_down_speed",
            "LiftRetractRate",
            "Z Lift Retract Rate",
        ),
        ("aa", "", "AntiAliasingValue", "Anti Aliasing Value"),
        ("size_z", "", "", "Platform Z Size"),
    ];
    let mut out = HashMap::new();
    for (key, in_conf, in_profile, in_header) in NAMES {
        let found = [
            conf.get(in_conf).cloned(),
            (!in_profile.is_empty())
                .then(|| xml_value(profile, in_profile))
                .flatten(),
            header.get(in_header).cloned(),
        ]
        .into_iter()
        .flatten()
        .find_map(|v| lead_number(&v));
        if let Some(v) = found {
            out.insert(key, v);
        }
    }
    out
}

/// The `;(Name = value unit)` lines Creation Workshop heads its scripts
/// with.
fn header(script: &str) -> HashMap<String, String> {
    script
        .lines()
        .take_while(|line| !line.contains("<Slice>"))
        .filter_map(|line| {
            let body = line.trim().strip_prefix(';')?.trim();
            let body = body.trim_start_matches('(').trim_end_matches(')');
            let (k, v) = body.split_once('=')?;
            Some((k.trim().to_string(), v.trim().to_string()))
        })
        .collect()
}

/// The number a value starts with: "19.69 px/mm" is 19.69.
fn lead_number(text: &str) -> Option<f32> {
    let text = text.trim();
    let end = text
        .char_indices()
        .find(|&(i, c)| !(c.is_ascii_digit() || c == '.' || (i == 0 && (c == '-' || c == '+'))))
        .map_or(text.len(), |(i, _)| i);
    text[..end].parse::<f32>().ok().filter(|v| v.is_finite())
}

/// The digits a name ends with, as a number.
fn trailing_number(stem: &str) -> Option<usize> {
    let digits = stem.len() - stem.chars().rev().take_while(char::is_ascii_digit).count();
    stem[digits..].parse().ok()
}

/// The text inside the first `<tag>…</tag>`, its entities undone.
fn xml_value(xml: &str, tag: &str) -> Option<String> {
    xml_values(xml, tag).into_iter().next()
}

/// The text inside every `<tag>…</tag>`, in order.
fn xml_values(xml: &str, tag: &str) -> Vec<String> {
    let (open, close) = (format!("<{tag}>"), format!("</{tag}>"));
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find(&open) {
        let inside = &rest[start + open.len()..];
        let Some(end) = inside.find(&close) else {
            break;
        };
        out.push(
            inside[..end]
                .replace("&lt;", "<")
                .replace("&gt;", ">")
                .replace("&quot;", "\"")
                .replace("&apos;", "'")
                .replace("&amp;", "&")
                .trim()
                .to_string(),
        );
        rest = &inside[end + close.len()..];
    }
    out
}

/// One cure of a script and the trip and waits since the cure before.
struct Cure {
    layer: ScriptLayer,
    /// The `;<Slice>` number shown for it.
    slice: Option<usize>,
    /// The plate moved before the layer was shown: the trip follows the
    /// cure before, as Creation Workshop runs it.
    lift_after_cure: bool,
}

fn cures(script: &str) -> Vec<Cure> {
    let mut run = Run::default();
    for line in script.lines() {
        run.line(line);
    }
    if run.light {
        run.close();
    }
    run.cures
}

/// Where a script has got to.
#[derive(Default)]
struct Run {
    cures: Vec<Cure>,
    /// The trip and waits toward the next cure.
    next: ScriptLayer,
    /// Waits in the dark at a height, sorted into after the lift or before
    /// the cure once the cure's height is known.
    rests: Vec<(f32, f32)>,
    shown: Option<usize>,
    moved_unshown: bool,
    light: bool,
    relative: bool,
    /// Kept in double precision: thousands of relative moves add up to it.
    z: f64,
    /// mm/min.
    feed: f32,
}

impl Run {
    fn line(&mut self, raw: &str) {
        let line = raw.trim();
        if let Some(rest) = line.strip_prefix(";<Slice>") {
            // "Blank" takes the picture down.
            if let Ok(n) = rest.trim().parse::<usize>() {
                self.shown = Some(n);
            }
            return;
        }
        if let Some(rest) = line.strip_prefix(";<Delay>") {
            let value = rest.trim();
            // A delay with a leading zero is the time the move before it
            // takes, not a rest.
            if value.len() > 1 && value.starts_with('0') {
                return;
            }
            if let Ok(ms) = value.parse::<f32>() {
                self.wait(ms);
            }
            return;
        }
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
                    let to = if self.relative { self.z + v } else { v };
                    self.next.moves.push((to as f32, self.feed));
                    self.z = to;
                    if self.shown.is_none() {
                        self.moved_unshown = true;
                    }
                }
            }
            "M106" => {
                if arg('S').is_some_and(|s| s > 0.0) {
                    self.light_on();
                } else if self.light {
                    self.close();
                }
            }
            "M107" if self.light => self.close(),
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
        } else {
            self.rests.push((self.z as f32, ms));
        }
    }

    fn light_on(&mut self) {
        if self.light {
            return;
        }
        self.light = true;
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
    }

    fn close(&mut self) {
        self.light = false;
        self.cures.push(Cure {
            layer: std::mem::take(&mut self.next),
            slice: self.shown.take(),
            lift_after_cure: std::mem::take(&mut self.moved_unshown),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creation_workshop_lifts_after_the_cure() {
        // Creation Workshop's own order: cure, blank, lift, rest at the
        // top, down to the next layer.
        let mut script = String::from(
            ";(Layer Thickness        = 0.05000 mm )\n;(Number of Bottom Layers = 1 )\nG21\nG91\nM17\n",
        );
        for i in 0..3 {
            let exposure = if i == 0 { 30000 } else { 8000 };
            script.push_str(&format!(
                ";<Slice> {i}\nM106 S255\n;<Delay> {exposure}\nM106 S0\n;<Slice> Blank\n;<Delay> 1000\n\
                 G1 Z5.0 F60.0\nG4 P0\n;<Delay> 500\nG1 Z-4.95 F120.0\nG4 P0\n"
            ));
        }
        let cures = cures(&script);
        assert_eq!(cures.len(), 3);
        assert_eq!(cures[0].layer.z, 0.0);
        assert!(cures[0].layer.moves.is_empty());
        assert!((cures[1].layer.z - 0.05).abs() < 1e-6);
        assert!((cures[2].layer.z - 0.10).abs() < 1e-6);
        for (i, cure) in cures.iter().enumerate() {
            assert_eq!(cure.slice, Some(i));
            assert_eq!(
                cure.layer.exposure_ms,
                if i == 0 { 30000.0 } else { 8000.0 }
            );
        }
        let second = &cures[1];
        assert!(second.lift_after_cure);
        assert_eq!(second.layer.after_lift_ms, 500.0);
        assert_eq!(second.layer.before_cure_ms, 1000.0);
        // The lift is 5 mm from the layer cured before.
        let m = script_move(0.0, 0.05, 0.0, &second.layer.moves);
        assert!((m.lift_mm - 5.0).abs() < 1e-4, "{m:?}");
        assert!((m.lift_speed - 1.0).abs() < 1e-4);
        assert!((m.retract_speed - 2.0).abs() < 1e-4);
    }

    #[test]
    fn values_come_from_any_of_the_files() {
        let conf = ini("xppm = 20.0\nthickness = 0.03\n");
        let profile = "<SliceBuildConfig><DotsPermmX>99</DotsPermmX><LiftDistance>6.5</LiftDistance><TopTime>250</TopTime></SliceBuildConfig>";
        let script = ";(Layer Time             = 8000 ms )\n;(Platform Z Size        = 130mm )\n;<Slice> 0\n";
        let v = values(&conf, profile, &header(script));
        assert_eq!(v["ppm_x"], 20.0);
        assert_eq!(v["layer_mm"], 0.03);
        assert_eq!(v["lift_mm"], 6.5);
        assert_eq!(v["top_ms"], 250.0);
        assert_eq!(v["exposure_ms"], 8000.0);
        assert_eq!(v["size_z"], 130.0);
        assert!(!v.contains_key("bottom_ms"));
        assert_eq!(lead_number("-1.5e"), Some(-1.5));
        assert_eq!(trailing_number("job0012"), Some(12));
        assert_eq!(trailing_number("job"), None);
    }
}
