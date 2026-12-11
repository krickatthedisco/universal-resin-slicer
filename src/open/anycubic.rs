//! Anycubic files: Photon Workshop's tables (`.pwmx`, `.pm3m` and the
//! rest), as [`crate::photon`] writes them, and the zip of JSON settings and
//! layer images the newer printers read (`.pm7`, `.pwsz` and the rest), as
//! [`crate::anycubic_zip`] writes it.

use super::zips::Archive;
use super::{
    Bytes, Parts, Pixels, Runs, Step, anti_alias, base_settings, decode_all, picture_565,
    picture_file,
};
use crate::printer::{Move, PrintFormat, PrintSettings};
use crate::slice::rle_runs;
use anyhow::{Context, Result, ensure};
use serde_json::Value;

pub(super) fn recognizes(data: &[u8]) -> bool {
    data.starts_with(b"ANYCUBIC")
}

/// Anycubic's two stages, (height, up speed, down speed) in mm/s, as a
/// trip. The way down retraces them in reverse.
fn stages_move([(h1, u1, d1), (h2, u2, d2)]: [(f32, f32, f32); 2]) -> Move {
    if h2 <= 0.0 {
        return Move::one_stage(h1, u1, d1).canonical();
    }
    Move::from_stages([(h1, u1), (h2, u2)], [(h2, d2), (h1, d1)])
}

pub(super) fn read(data: &[u8], ext: &str) -> Result<Parts> {
    let b = Bytes(data);
    let version = b.u32(12)?;
    let header = b.u32(20)? as usize;
    let preview = b.u32(28)? as usize;
    let layerdef = b.u32(36)? as usize;
    let extra = if version >= 516 {
        b.u32(40)? as usize
    } else {
        0
    };
    let machine = if version >= 516 {
        b.u32(44)? as usize
    } else {
        0
    };
    let preview2 = if version >= 518 {
        b.u32(60)? as usize
    } else {
        0
    };

    let h = header + 16;
    let mut s = base_settings();
    let pixel_um = b.f32(h)?;
    s.layer_mm = b.f32(h + 4)?;
    s.exposure_s = b.f32(h + 8)?;
    s.light_off_s = b.f32(h + 12)?.max(0.0);
    s.bottom_exposure_s = b.f32(h + 16)?;
    s.bottom_layers = b.f32(h + 20)?.round().max(0.0) as u32;
    let flat = Move::one_stage(b.f32(h + 24)?, b.f32(h + 28)?, b.f32(h + 32)?).canonical();
    s.anti_alias = anti_alias(b.u32(h + 40)?);
    let (width, height) = (b.u32(h + 44)?, b.u32(h + 48)?);
    ensure!(
        width > 0 && height > 0 && width <= 1 << 16 && height <= 1 << 16,
        "the file gives a {width}×{height} screen"
    );
    let per_layer = b.u32(h + 64)? != 0;
    s.transition_layers = b.u32(h + 72).unwrap_or(0).min(1000);
    s.set_moves(flat, flat);
    if extra > 0 && b.u32(extra + 16).unwrap_or(0) >= 2 {
        let stage = |at: usize| -> Result<[(f32, f32, f32); 2]> {
            Ok([
                (b.f32(at)?, b.f32(at + 4)?, b.f32(at + 8)?),
                (b.f32(at + 12)?, b.f32(at + 16)?, b.f32(at + 20)?),
            ])
        };
        let bottom = stages_move(stage(extra + 20)?);
        let normal = stages_move(stage(extra + 48)?);
        if bottom.lift_mm > 0.0 && normal.lift_mm > 0.0 {
            s.set_moves(bottom, normal);
        }
    }
    let mut printer = String::new();
    let mut size = [
        width as f32 * pixel_um / 1000.0,
        height as f32 * pixel_um / 1000.0,
        0.0,
    ];
    let mut planes = ext == "pws";
    if machine > 0 {
        printer = b.text(machine + 16, 96).unwrap_or_default();
        planes = b.text(machine + 112, 16).unwrap_or_default() == "pwsImg";
        let (x, y, z) = (
            b.f32(machine + 136)?,
            b.f32(machine + 140)?,
            b.f32(machine + 144)?,
        );
        if x > 0.0 && y > 0.0 {
            size = [x, y, z];
        }
    }

    let count = b.u32(layerdef + 16)? as usize;
    ensure!(
        count > 0 && count < 1_000_000,
        "the file claims {count} layers"
    );
    let mut steps = Vec::with_capacity(count);
    let mut sources = Vec::with_capacity(count);
    let mut z = 0.0f32;
    for i in 0..count {
        let at = layerdef + 20 + i * 32;
        let thickness = b.f32(at + 20)?;
        z += if thickness > 0.0 {
            thickness
        } else {
            s.layer_mm
        };
        let motion = if per_layer {
            let base = s.layer_move(i as u32);
            Move::one_stage(b.f32(at + 8)?, b.f32(at + 12)?, base.retract_speed)
        } else {
            s.layer_move(i as u32)
        };
        steps.push(Step {
            z_top_mm: z,
            exposure_s: b.f32(at + 16)?,
            motion,
        });
        sources.push((b.u32(at)? as usize, b.u32(at + 4)? as usize));
    }
    let pixels = width as usize * height as usize;
    // A .pws layer holds one plane for each level the header names.
    let level = b.u32(h + 40)?.clamp(1, 16) as usize;
    let decoded = decode_all(&sources, |_, &(at, len)| {
        let data = b.get(at, len)?;
        if planes {
            planes_layer(data, pixels, level)
        } else {
            pw0(data, pixels)
        }
    })?;
    let picture = |at: usize| {
        if at == 0 {
            return None;
        }
        let (w, h) = (b.u32(at + 16).ok()?, b.u32(at + 24).ok()?);
        if w == 0 || h == 0 || w > 4096 || h > 4096 {
            return None;
        }
        let bytes = b.get(at + 28, w as usize * h as usize * 2).ok()?;
        let words: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        picture_565(&words, w, h)
    };
    Ok(Parts {
        format: PrintFormat::Photon,
        kind: format!("Photon Workshop {}", version_label(version)),
        printer,
        size_mm: size,
        version,
        settings: s,
        width,
        height,
        steps,
        pixels: decoded,
        preview: picture(preview2).or_else(|| picture(preview)),
    })
}

/// 516 reads as 5.16, as Photon Workshop shows it.
fn version_label(version: u32) -> String {
    if version >= 100 {
        format!("{}.{}", version / 100, version % 100)
    } else {
        version.to_string()
    }
}

/// A layer in Photon Workshop's own runs, the slice's encoding.
pub(super) fn pw0(data: &[u8], pixels: usize) -> Result<Pixels> {
    let mut runs = Runs::new(pixels);
    for (gray, len) in rle_runs(data) {
        runs.push(gray, len);
    }
    Ok(runs.finish())
}

/// `.pws` layers: one 1-bit plane per anti-aliasing level, each a list of
/// `count | lit << 7` bytes. A pixel's gray is the share of planes it is lit
/// in.
fn planes_layer(data: &[u8], pixels: usize, levels: usize) -> Result<Pixels> {
    let mut counts = vec![0u8; pixels];
    let mut i = 0;
    for _ in 0..levels {
        let mut p = 0usize;
        while p < pixels && i < data.len() {
            let byte = data[i];
            i += 1;
            let end = (p + (byte & 0x7F) as usize).min(pixels);
            if byte & 0x80 != 0 {
                counts[p..end].iter_mut().for_each(|c| *c += 1);
            }
            p = end;
        }
    }
    let gray: Vec<u8> = counts
        .iter()
        .map(|&k| ((k as usize * 255 + levels / 2) / levels).min(255) as u8)
        .collect();
    let mut runs = Runs::new(pixels);
    runs.push_image(&gray);
    Ok(runs.finish())
}

fn num(v: &Value, key: &str) -> Option<f32> {
    v.get(key)?.as_f64().map(|x| x as f32)
}

/// The resin a manifest marks active, else its first user resin.
fn active_resin(manifest: &Value) -> Option<&Value> {
    let ext = manifest.get("machine_extern")?;
    let active = ext
        .get("active_resins")
        .and_then(|a| a.get(0))
        .and_then(Value::as_str);
    let lists = ["user_resins", "factory_resins"];
    for list in lists {
        if let Some(resins) = ext.get(list).and_then(Value::as_array)
            && let Some(found) = resins.iter().find(|r| {
                active.is_some() && r.pointer("/property/name").and_then(Value::as_str) == active
            })
        {
            return Some(found);
        }
    }
    lists
        .iter()
        .find_map(|list| ext.get(*list).and_then(|r| r.get(0)))
}

fn zip_settings(resin: &Value, s: &mut PrintSettings) -> bool {
    let Some(p) = resin.get("slicepara") else {
        return false;
    };
    let get = |k: &str| num(p, k).unwrap_or(0.0);
    s.layer_mm = get("zthick");
    s.exposure_s = get("exposure_time");
    s.bottom_exposure_s = get("bott_time");
    s.bottom_layers = get("bott_layers").round().max(0.0) as u32;
    s.light_off_s = get("off_time").max(0.0);
    s.rest_after_lift_s = get("wait_after_lift").max(0.0);
    s.rest_before_s = get("wait_before_lift").max(0.0);
    let flat = Move::one_stage(get("zup_height"), get("zup_speed"), get("zdown_speed")).canonical();
    s.set_moves(flat, flat);
    if let Some(density) = resin.pointer("/property/density").and_then(Value::as_f64)
        && (0.5..=3.0).contains(&density)
    {
        s.density_g_ml = density as f32;
    }
    if let Some(ext) = resin.get("slice_extpara") {
        s.transition_layers = num(ext, "transition_layercount").unwrap_or(0.0).max(0.0) as u32;
        let multi = num(ext, "multi_state_used").unwrap_or(0.0) > 0.0;
        if multi && let Some(stages) = ext.get("multi_state_paras") {
            let stage = |k: &str| {
                let v = stages.get(k);
                let f = |key: &str| v.and_then(|v| num(v, key)).unwrap_or(0.0);
                (f("height"), f("up_speed"), f("down_speed"))
            };
            let bottom = stages_move([stage("bott_0"), stage("bott_1")]);
            let normal = stages_move([stage("normal_0"), stage("normal_1")]);
            if bottom.lift_mm > 0.0 && normal.lift_mm > 0.0 {
                s.set_moves(bottom, normal);
            }
        }
    }
    num(p, "use_indivi_layerpara").unwrap_or(0.0) > 0.0
}

pub(super) fn read_zip(zip: &mut Archive, ext: &str) -> Result<Parts> {
    let manifest: Value = serde_json::from_slice(&zip.bytes("anycubic_photon_resins.pwsp")?)
        .context("the settings are not JSON")?;
    let layers: Value = serde_json::from_slice(&zip.bytes("layers_controller.conf")?)
        .context("the layer table is not JSON")?;
    let machine = manifest
        .get("machine_type")
        .context("no machine in the settings")?;
    let width = num(machine, "res_x").unwrap_or(0.0) as u32;
    let height = num(machine, "res_y").unwrap_or(0.0) as u32;
    ensure!(
        width > 0 && height > 0,
        "the file gives a {width}×{height} screen"
    );
    let size = [
        num(machine, "print_xsize").unwrap_or(0.0),
        num(machine, "print_ysize").unwrap_or(0.0),
        num(machine, "print_zsize").unwrap_or(0.0),
    ];
    let printer = machine
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let mut s = base_settings();
    if let Some(aa) = num(machine, "raster_antialiasing") {
        s.anti_alias = anti_alias(aa as u32);
    }
    let per_layer = active_resin(&manifest).is_some_and(|r| zip_settings(r, &mut s));
    let paras = layers
        .get("paras")
        .and_then(Value::as_array)
        .context("the layer table lists no layers")?;
    let mut steps = Vec::with_capacity(paras.len());
    let mut blobs = Vec::with_capacity(paras.len());
    for (i, layer) in paras.iter().enumerate() {
        let index = num(layer, "layer_index").map_or(i, |v| v as usize);
        let bottom = num(layer, "layer_minheight").unwrap_or(0.0);
        let thickness = num(layer, "layer_thickness").unwrap_or(s.layer_mm);
        let motion = if per_layer {
            let base = s.layer_move(i as u32);
            Move::one_stage(
                num(layer, "zup_height").unwrap_or(base.lift_mm),
                num(layer, "zup_speed").unwrap_or(base.lift_speed),
                base.retract_speed,
            )
        } else {
            s.layer_move(i as u32)
        };
        steps.push(Step {
            z_top_mm: bottom + thickness,
            exposure_s: num(layer, "exposure_time").unwrap_or(0.0),
            motion,
        });
        blobs.push(zip.bytes(&format!("layer_images/layer_{index}.pw0Img"))?);
    }
    let pixels = width as usize * height as usize;
    let decoded = decode_all(&blobs, |_, blob| pw0(blob, pixels))?;
    let preview = (0..3)
        .rev()
        .find_map(|i| zip.bytes(&format!("preview_images/preview_{i}.png")).ok())
        .and_then(|png| picture_file(&png));
    Ok(Parts {
        format: PrintFormat::AnycubicZip,
        kind: format!("Anycubic .{ext}"),
        printer,
        size_mm: size,
        version: 0,
        settings: s,
        width,
        height,
        steps,
        pixels: decoded,
        preview,
    })
}
