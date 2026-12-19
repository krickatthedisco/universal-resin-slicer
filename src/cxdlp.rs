//! Creality HALOT files: `.cxdlp` (versions 2 and 3) and `.cxdlpv4`.
//!
//! `.cxdlp` is big-endian. Each layer is a list of vertical lines: column,
//! first and last row, and one gray value, packed in six bytes and ordered
//! column by column. The file ends with a footer and a checksum the printer
//! verifies before it lists the file.
//!
//! `.cxdlpv4` keeps the magic but is otherwise a little-endian table file in
//! the style of CTB: header, two run-length previews, print and slicer
//! blocks, a layer table, then each layer's motion block and image. The
//! HALOT-X1 stores images as runs of pixel pairs with 3-bit gray; the other
//! v4 printers use CTB's 7-bit gray runs.
//!
//! Both formats name the printer by its model code (`CL-89`, `CT-005`,
//! `HALOT-X1`) and the firmware refuses a file made for another model.
//!
//! Layout as documented by UVtools.

use crate::ctb::{preview_rle15, rle7_from_runs};
use crate::printer::{LiftSupport, Machine, PrintSettings};
use crate::slice::{Slice, TripAt, for_each_row, rle_bounds, rle_parts, rle_runs};
use crate::thumbs;
use rayon::prelude::*;
use std::io::{self, BufWriter, Write};
use std::path::Path;

pub(crate) const MAGIC: &[u8; 9] = b"CXSW3DV2\0";
const BREAK: [u8; 2] = [0x0D, 0x0A];
/// Version-3 previews, RGB565 big-endian, each followed by a line break.
const PREVIEWS: [(u32, u32); 3] = [(116, 116), (290, 290), (290, 290)];
const V4_PREVIEWS: [(u32, u32); 2] = [(120, 120), (300, 300)];
const V4_LAYER_DEF: usize = 40;
const V4_LAYER_EX: usize = 44;

/// The model code the firmware checks: `CL-89L` from "Creality Halot Lite
/// CL-89L", `CT-005` from "Creality CT-005 Pro", `HALOT-X1` for the X1, and
/// `R006` for the HALOT-MAGE S, the code its firmware accepts (Formware's
/// profile thread). Larger X1 siblings use codes of their own, so only the
/// X1 itself gets `HALOT-X1`.
pub fn model_code(name: &str) -> String {
    let upper = name.to_ascii_uppercase();
    let squashed = upper.replace([' ', '-'], "");
    if squashed.ends_with("HALOTX1") {
        return "HALOT-X1".into();
    }
    if squashed.ends_with("HALOTMAGES") {
        return "R006".into();
    }
    let bytes = upper.as_bytes();
    for i in 0..bytes.len().saturating_sub(2) {
        let word_start = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
        if !word_start || !(bytes[i..].starts_with(b"CL") || bytes[i..].starts_with(b"CT")) {
            continue;
        }
        let mut j = i + 2;
        if bytes.get(j) == Some(&b'-') {
            j += 1;
        }
        let digits = bytes[j..].iter().take_while(|b| b.is_ascii_digit()).count();
        if digits == 0 {
            continue;
        }
        j += digits;
        if bytes.get(j).is_some_and(|b| b.is_ascii_alphabetic()) {
            j += 1;
        }
        return upper[i..j].to_string();
    }
    upper
}

/// Version 2 checks a byte-wise XOR; version 3 and 4 a CRC-32 that starts
/// from zero and is not inverted at the end.
fn checksum(bytes: &[u8], version: u16) -> u32 {
    if version <= 2 {
        return bytes.iter().fold(0u8, |a, b| a ^ b) as u32;
    }
    let mut table = [0u32; 256];
    for (i, slot) in table.iter_mut().enumerate() {
        let mut v = i as u32;
        for _ in 0..8 {
            v = if v & 1 == 1 {
                (v >> 1) ^ 0xEDB8_8320
            } else {
                v >> 1
            };
        }
        *slot = v;
    }
    let mut crc = 0u32;
    for &b in bytes {
        crc = table[((crc as u8) ^ b) as usize] ^ (crc >> 8);
    }
    crc
}

/// Append the checksum of everything written so far.
fn with_checksum(mut bytes: Vec<u8>, version: u16) -> Vec<u8> {
    let sum = checksum(&bytes, version);
    bytes.extend_from_slice(&sum.to_be_bytes());
    bytes
}

fn invalid(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
}

/// A u32 length (counting the terminator), the text, and a NUL.
fn put_string_be(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(&(s.len() as u32 + 1).to_be_bytes());
    out.extend_from_slice(s.as_bytes());
    out.push(0);
}

/// A u32 byte length, then the text as UTF-16 big-endian.
fn put_utf16_be(out: &mut Vec<u8>, s: &str) {
    let units: Vec<u16> = s.encode_utf16().collect();
    out.extend_from_slice(&(units.len() as u32 * 2).to_be_bytes());
    for u in units {
        out.extend_from_slice(&u.to_be_bytes());
    }
}

/// Like C#'s float formatting: shortest form, no trailing zeros.
fn short(v: f32) -> String {
    crate::archive::num(v, 3)
}

/// Area of each layer's largest part in mm² × 1000, as the printer reads it.
fn largest_areas(slice: &Slice, machine: Machine) -> Vec<u32> {
    let pixel = machine.pixel_mm() as f64 * machine.pixel_mm_y() as f64;
    slice
        .layers
        .par_iter()
        .map(|layer| {
            let largest = rle_parts(&layer.rle, slice.width).largest_px;
            (largest * pixel * 1000.0).round() as u32
        })
        .collect()
}

pub fn write_cxdlp(
    path: &Path,
    slice: &Slice,
    machine: Machine,
    settings: &PrintSettings,
    version: u16,
) -> io::Result<()> {
    let bytes = encode_cxdlp(slice, machine, settings, version)?;
    let mut out = BufWriter::new(std::fs::File::create(path)?);
    out.write_all(&bytes)?;
    out.flush()
}

/// Encode in memory: the checksum reads the whole file back anyway, and a
/// CXDLP printer's files stay well inside memory.
pub fn encode_cxdlp(
    slice: &Slice,
    machine: Machine,
    settings: &PrintSettings,
    version: u16,
) -> io::Result<Vec<u8>> {
    if slice.layers.is_empty() {
        return Err(invalid("nothing to export"));
    }
    let n = slice.layers.len();
    if n > u16::MAX as usize {
        return Err(invalid("a CXDLP file holds at most 65535 layers"));
    }
    if slice.width >= 1 << 14 || slice.height >= 1 << 13 {
        return Err(invalid(format!(
            "CXDLP stores columns below 16384 and rows below 8192; this printer is {}x{}",
            slice.width, slice.height
        )));
    }
    let version = version.clamp(2, 3);
    let s = settings.sanitized().one_stage();
    let mut out = Vec::with_capacity(1 << 20);

    // Header.
    out.extend_from_slice(&(MAGIC.len() as u32).to_be_bytes());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&version.to_be_bytes());
    put_string_be(&mut out, &model_code(machine.name));
    out.extend_from_slice(&(n as u16).to_be_bytes());
    out.extend_from_slice(&(slice.width as u16).to_be_bytes());
    out.extend_from_slice(&(slice.height as u16).to_be_bytes());
    out.extend_from_slice(&[0u8; 64]);

    // Previews.
    for (w, h) in PREVIEWS {
        for px in slice.thumbnail.fit(w, h) {
            out.extend_from_slice(&thumbs::rgb565(px).to_be_bytes());
        }
        out.extend_from_slice(&BREAK);
    }

    // Print settings: whole seconds, millimetres and mm/s, exposure in
    // tenths. A zero wait or lift stops the print, so both are at least 1.
    let round16 = |v: f32| v.round().clamp(0.0, u16::MAX as f32) as u16;
    put_utf16_be(&mut out, &short(machine.size_x));
    put_utf16_be(&mut out, &short(machine.size_y));
    put_utf16_be(&mut out, &short(s.layer_mm));
    for v in [
        round16(s.exposure_s * 10.0),
        round16(s.wait_s()).max(1),
        round16(s.bottom_exposure_s),
        s.bottom_layers.min(u16::MAX as u32) as u16,
        round16(s.bottom_lift_mm).max(1),
        round16(s.bottom_lift_speed).max(1),
        round16(s.lift_mm).max(1),
        round16(s.lift_speed).max(1),
        round16(s.retract_speed).max(1),
        s.light_pwm(true),
        s.light_pwm(false),
    ] {
        out.extend_from_slice(&v.to_be_bytes());
    }

    // Per-layer areas, then the version-3 block.
    let areas = largest_areas(slice, machine);
    for area in &areas {
        out.extend_from_slice(&area.to_be_bytes());
    }
    out.extend_from_slice(&BREAK);
    if version >= 3 {
        put_string_be(&mut out, &format!("Amber {}", crate::VERSION));
        put_string_be(&mut out, &s.resin);
        out.push(0); // distortion compensation off
        out.extend_from_slice(&600u32.to_le_bytes());
        out.extend_from_slice(&300_000u32.to_le_bytes());
        out.push(1); // XY profile compensation on, at zero
        out.extend_from_slice(&0u16.to_le_bytes());
        out.push(0); // Z penetration compensation off
        out.extend_from_slice(&1000u16.to_le_bytes());
        out.push(u8::from(s.anti_alias > 1));
        out.push(1); // gray from
        out.push(255); // gray to
        out.push(0); // image blur off
        out.push(2);
        out.extend_from_slice(&BREAK);
    }

    // Layers, encoded in parallel batches.
    let batch = (rayon::current_num_threads() * 4).max(8);
    for start in (0..n).step_by(batch) {
        let end = (start + batch).min(n);
        let blobs: Vec<Vec<u8>> = slice.layers[start..end]
            .par_iter()
            .zip(&areas[start..end])
            .map(|(layer, area)| {
                let lines = column_lines(&layer.rle, slice.width, slice.height);
                let mut blob = Vec::with_capacity(lines.len() + 10);
                blob.extend_from_slice(&area.to_be_bytes());
                blob.extend_from_slice(&((lines.len() / 6) as u32).to_be_bytes());
                blob.extend_from_slice(&lines);
                blob.extend_from_slice(&BREAK);
                blob
            })
            .collect();
        for blob in blobs {
            out.extend_from_slice(&blob);
        }
    }

    // Footer and checksum.
    out.extend_from_slice(&(MAGIC.len() as u32).to_be_bytes());
    out.extend_from_slice(MAGIC);
    Ok(with_checksum(out, version))
}

/// A layer as vertical lines of one gray each, column by column and top to
/// bottom within a column. Built in a single pass over the rows, keeping
/// only the line still open in each column.
pub fn column_lines(rle: &[u8], width: u32, height: u32) -> Vec<u8> {
    let Some([x0, y0, x1, y1]) = rle_bounds(rle, width) else {
        return Vec::new();
    };
    let (x0, x1) = (x0 as usize, x1 as usize);
    let cols = x1 - x0 + 1;
    // Open line per column: (first row, gray). Gray 0 means none.
    let mut open: Vec<(u16, u8)> = vec![(0, 0); cols];
    let mut lines: Vec<(u16, u16, u16, u8)> = Vec::new();
    for_each_row(rle, width, height, |y, row| {
        if y < y0 || y > y1 {
            return;
        }
        let y = y as u16;
        for (c, (slot, &gray)) in open.iter_mut().zip(&row[x0..=x1]).enumerate() {
            if gray != slot.1 {
                if slot.1 != 0 {
                    lines.push(((x0 + c) as u16, slot.0, y - 1, slot.1));
                }
                *slot = (y, gray);
            }
        }
    });
    for (c, slot) in open.iter().enumerate() {
        if slot.1 != 0 {
            lines.push(((x0 + c) as u16, slot.0, y1 as u16, slot.1));
        }
    }
    lines.sort_unstable_by_key(|&(x, start, _, _)| (x, start));
    let mut out = Vec::with_capacity(lines.len() * 6);
    for (x, start, end, gray) in lines {
        out.extend_from_slice(&pack_line(start, end, x, gray));
    }
    out
}

/// 13 bits first row, 13 bits last row, 14 bits column, then the gray.
pub fn pack_line(start_y: u16, end_y: u16, x: u16, gray: u8) -> [u8; 6] {
    let bits =
        ((start_y as u64 & 0x1FFF) << 27) | ((end_y as u64 & 0x1FFF) << 14) | (x as u64 & 0x3FFF);
    [
        (bits >> 32) as u8,
        (bits >> 24) as u8,
        (bits >> 16) as u8,
        (bits >> 8) as u8,
        bits as u8,
        gray,
    ]
}

/// Runs of pixel pairs, row by row. A unit byte holds both pixels' gray in
/// three bits each with the top bit set; any following bytes without the
/// top bit give the repeat count less one, seven bits at a time.
pub fn pixel_pair_rle(rle: &[u8], width: u32, height: u32) -> Vec<u8> {
    let mut out = Vec::new();
    let pairs = width as usize / 2;
    for_each_row(rle, width, height, |_, row| {
        let unit = |i: usize| 0x80 | (row[2 * i] >> 5) | ((row[2 * i + 1] >> 5) << 3);
        let mut i = 0;
        while i < pairs {
            let u = unit(i);
            let mut count = 1;
            while i + count < pairs && unit(i + count) == u {
                count += 1;
            }
            out.push(u);
            let repeat = count - 1;
            if repeat > 0 {
                let groups = (usize::BITS - repeat.leading_zeros()).div_ceil(7);
                for g in (0..groups).rev() {
                    out.push(((repeat >> (7 * g)) & 0x7F) as u8);
                }
            }
            i += count;
        }
    });
    out
}

/// True when the printer reads its v4 layers as pixel pairs.
fn uses_pixel_pairs(machine: Machine) -> bool {
    machine.res_x.is_multiple_of(2)
        && (model_code(machine.name) == "HALOT-X1"
            || (machine.res_x == 15120 && machine.res_y == 6230))
}

pub fn write_cxdlp_v4(
    path: &Path,
    slice: &Slice,
    machine: Machine,
    settings: &PrintSettings,
) -> io::Result<()> {
    let bytes = encode_cxdlp_v4(slice, machine, settings)?;
    let mut out = BufWriter::new(std::fs::File::create(path)?);
    out.write_all(&bytes)?;
    out.flush()
}

pub fn encode_cxdlp_v4(
    slice: &Slice,
    machine: Machine,
    settings: &PrintSettings,
) -> io::Result<Vec<u8>> {
    if slice.layers.is_empty() {
        return Err(invalid("nothing to export"));
    }
    if slice.width > u16::MAX as u32 || slice.height > u16::MAX as u32 {
        return Err(invalid("CXDLPv4 stores the resolution in 16 bits"));
    }
    let s = settings.sanitized();
    let n = slice.layers.len();
    let pairs = uses_pixel_pairs(machine);
    let model = model_code(machine.name);
    let top = slice.layers.last().map(|l| l.z_top_mm).unwrap_or(0.0);
    let mut out: Vec<u8> = Vec::with_capacity(1 << 20);
    let le32 = |out: &mut Vec<u8>, v: u32| out.extend_from_slice(&v.to_le_bytes());
    let lef = |out: &mut Vec<u8>, v: f32| out.extend_from_slice(&v.to_le_bytes());

    // Header, patched once the addresses are known.
    out.extend_from_slice(&(MAGIC.len() as u32).to_be_bytes());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&4u16.to_be_bytes());
    put_string_be(&mut out, &model);
    out.extend_from_slice(&(slice.width as u16).to_le_bytes());
    out.extend_from_slice(&(slice.height as u16).to_le_bytes());
    for v in [
        machine.size_x,
        machine.size_y,
        machine.size_z,
        top,
        s.layer_mm,
    ] {
        lef(&mut out, v);
    }
    le32(&mut out, s.bottom_layers);
    let addr_preview_small = out.len();
    le32(&mut out, 0);
    let addr_layer_defs = out.len();
    le32(&mut out, 0);
    le32(&mut out, n as u32);
    let addr_preview_large = out.len();
    le32(&mut out, 0);
    le32(&mut out, slice.seconds);
    le32(&mut out, u32::from(machine.mirror_x || machine.mirror_y));
    let addr_params = out.len();
    le32(&mut out, 0);
    le32(&mut out, 68);
    le32(&mut out, s.anti_alias as u32);
    out.extend_from_slice(&s.light_pwm(false).to_le_bytes());
    out.extend_from_slice(&s.light_pwm(true).to_le_bytes());
    le32(&mut out, 0); // no layer encryption
    let addr_slicer = out.len();
    le32(&mut out, 0);
    le32(&mut out, 76);

    // Previews: a 32-byte record, then RGB15 runs.
    for (i, (w, h)) in V4_PREVIEWS.into_iter().enumerate() {
        let at = out.len() as u32;
        let slot = if i == 0 {
            addr_preview_small
        } else {
            addr_preview_large
        };
        out[slot..slot + 4].copy_from_slice(&at.to_le_bytes());
        let data = preview_rle15(&slice.thumbnail, w, h);
        for v in [w, h, at + 32, data.len() as u32, 0, 0, 0, 0] {
            le32(&mut out, v);
        }
        out.extend_from_slice(&data);
    }

    // Print parameters: speeds in mm/min. Lifts are in two stages as CTB v4
    // keeps them: the first here, the second in the slicer block.
    let params_at = out.len() as u32;
    out[addr_params..addr_params + 4].copy_from_slice(&params_at.to_le_bytes());
    let cost = slice.cured_ml * s.price_per_liter / 1000.0;
    let wait = s.light_off_s + s.rest_before_s;
    let [(b_lift, b_up), (b_lift2, b_up2)] = s.layer_move(0).lift_stages();
    let normal = s.layer_move(s.bottom_layers);
    let [(lift, up), (lift2, up2)] = normal.lift_stages();
    let [(_, down), (retract2, down2)] = normal.retract_stages();
    for v in [
        b_lift,
        b_up * 60.0,
        lift,
        up * 60.0,
        down * 60.0,
        slice.cured_ml,
        slice.weight_g,
        cost,
        wait,
        wait,
    ] {
        lef(&mut out, v);
    }
    le32(&mut out, s.bottom_layers);
    lef(&mut out, s.exposure_s);
    lef(&mut out, s.bottom_exposure_s);
    for _ in 0..4 {
        le32(&mut out, 0);
    }

    // Slicer block: second stages, rests, exposure, transitions.
    let slicer_at = out.len() as u32;
    out[addr_slicer..addr_slicer + 4].copy_from_slice(&slicer_at.to_le_bytes());
    for v in [
        b_lift2,
        b_up2 * 60.0,
        lift2,
        up2 * 60.0,
        retract2,
        down2 * 60.0,
        s.rest_after_lift_s,
    ] {
        lef(&mut out, v);
    }
    // Each layer's own values count for exposure ramps and dynamic lift.
    let per_layer = slice.layers_vary(&s, LiftSupport::ALL);
    le32(&mut out, u32::from(per_layer));
    let minutes = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() / 60)
        .unwrap_or(0) as u32;
    le32(&mut out, minutes);
    le32(&mut out, s.anti_alias as u32);
    le32(&mut out, 0);
    lef(&mut out, wait); // rest after retract, i.e. before the cure
    lef(&mut out, 0.0); // rest before lift
    lef(&mut out, s.exposure_s);
    lef(&mut out, s.bottom_exposure_s);
    lef(&mut out, s.rest_after_lift_s);
    le32(&mut out, s.transition_layers);
    le32(&mut out, 0);
    le32(&mut out, 0);

    // Layer table, then each layer's motion block and image.
    let defs_at = out.len();
    out[addr_layer_defs..addr_layer_defs + 4].copy_from_slice(&(defs_at as u32).to_le_bytes());
    out.resize(defs_at + V4_LAYER_DEF * n, 0);
    let areas = largest_areas(slice, machine);
    let pixels = slice.width as usize * slice.height as usize;
    let batch = (rayon::current_num_threads() * 4).max(8);
    for start in (0..n).step_by(batch) {
        let end = (start + batch).min(n);
        let images: Vec<Vec<u8>> = slice.layers[start..end]
            .par_iter()
            .map(|layer| {
                if pairs {
                    pixel_pair_rle(&layer.rle, slice.width, slice.height)
                } else {
                    rle7_from_runs(rle_runs(&layer.rle), pixels)
                }
            })
            .collect();
        for (layer, image) in slice.layers[start..end].iter().zip(images) {
            let i = layer.index as usize;
            let at = out.len() as u32;
            let exposure = layer.exposure_s;
            let m = slice.written_move(layer, &s, LiftSupport::ALL, TripAt::After);
            let [(lift, up), (lift2, up2)] = m.lift_stages();
            let [(_, down), (retract2, down2)] = m.retract_stages();
            // The first layers wait longer before the cure.
            let wait = wait + s.extra_rest_at(layer.index, layer.z_top_mm);
            for v in [
                lift,
                up * 60.0,
                lift2,
                up2 * 60.0,
                down * 60.0,
                retract2,
                down2 * 60.0,
                0.0,
                s.rest_after_lift_s,
                wait,
                s.light_pwm(layer.index < s.bottom_layers) as f32,
            ] {
                lef(&mut out, v);
            }
            out.extend_from_slice(&image);
            let def = defs_at + i * V4_LAYER_DEF;
            let mut rec = Vec::with_capacity(V4_LAYER_DEF);
            lef(&mut rec, layer.z_top_mm);
            lef(&mut rec, exposure);
            lef(&mut rec, wait);
            le32(&mut rec, at);
            le32(&mut rec, (image.len() + V4_LAYER_EX) as u32);
            le32(&mut rec, 0); // data type: image
            le32(&mut rec, 0);
            le32(&mut rec, areas[i]);
            le32(&mut rec, 0);
            le32(&mut rec, 0);
            out[def..def + V4_LAYER_DEF].copy_from_slice(&rec);
        }
    }
    Ok(with_checksum(out, 4))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ctb::tests::{decode_rle7, expect_gray, sample_slice};

    fn be32(b: &[u8], at: usize) -> u32 {
        u32::from_be_bytes(b[at..at + 4].try_into().unwrap())
    }
    fn le32(b: &[u8], at: usize) -> u32 {
        u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
    }
    fn lef(b: &[u8], at: usize) -> f32 {
        f32::from_le_bytes(b[at..at + 4].try_into().unwrap())
    }

    fn machine(id: &str) -> Machine {
        let mut m = Machine::from_profile(crate::catalog::find(id).unwrap());
        m.res_x = 64;
        m.res_y = 40;
        m
    }

    #[test]
    fn model_codes_follow_the_creality_names() {
        assert_eq!(model_code("Creality Halot Lite CL-89L"), "CL-89L");
        assert_eq!(model_code("Creality CT-005 Pro"), "CT-005");
        assert_eq!(model_code("Creality Halot Ray CL925"), "CL925");
        assert_eq!(model_code("Creality HALOT-X1"), "HALOT-X1");
        assert_eq!(model_code("Creality Halot Mage Pro CL-103"), "CL-103");
        assert_eq!(model_code("Creality HALOT-MAGE S"), "R006");
        assert_eq!(model_code("Creality Halot Mage CL-103L"), "CL-103L");
        // Every HALOT in the catalog gets a real code, not its whole name.
        for p in crate::catalog::PRINTERS {
            if p.format_name.starts_with("CXDLP") {
                let code = model_code(p.name);
                assert!(code.len() <= 8 && !code.contains(' '), "{}: {code}", p.name);
            }
        }
    }

    #[test]
    fn checksums_match_their_definitions() {
        // CRC-32 from a zero register without the final inversion.
        assert_eq!(checksum(b"", 3), 0);
        assert_eq!(checksum(b"123456789", 3), 0x2DFD_2D88);
        assert_eq!(checksum(&[1, 2, 3], 2), 0);
        assert_eq!(checksum(&[1, 2, 4], 2), 7);
    }

    #[test]
    fn line_packing_round_trips() {
        let b = pack_line(1234, 5678, 9876, 200);
        let start = (((b[0] as u16) << 8 | b[1] as u16) >> 3) & 0x1FFF;
        let end = ((((b[1] as u32) << 16 | (b[2] as u32) << 8 | b[3] as u32) >> 6) & 0x1FFF) as u16;
        let x = (((b[3] as u16) << 8) | b[4] as u16) & 0x3FFF;
        assert_eq!((start, end, x, b[5]), (1234, 5678, 9876, 200));
    }

    /// Paint the lines back and compare with the layer.
    fn paint(lines: &[u8], w: usize, h: usize) -> Vec<u8> {
        let mut img = vec![0u8; w * h];
        let mut last = (0u16, 0u16);
        for l in lines.chunks_exact(6) {
            let start = ((((l[0] as u16) << 8) | l[1] as u16) >> 3) & 0x1FFF;
            let end =
                ((((l[1] as u32) << 16 | (l[2] as u32) << 8 | l[3] as u32) >> 6) & 0x1FFF) as u16;
            let x = (((l[3] as u16) << 8) | l[4] as u16) & 0x3FFF;
            assert!((x, start) > last || last == (0, 0), "column order");
            last = (x, start);
            assert!(l[5] > 0 && start <= end);
            for y in start..=end {
                img[y as usize * w + x as usize] = l[5];
            }
        }
        img
    }

    #[test]
    fn v3_file_round_trips_every_layer() {
        let (slice, images) = sample_slice();
        let m = machine("creality-halot-one-cl-60");
        let b = encode_cxdlp(&slice, m, &PrintSettings::default(), 3).unwrap();
        // Checksum covers everything before it.
        let body = &b[..b.len() - 4];
        assert_eq!(be32(&b, b.len() - 4), checksum(body, 3));
        assert_eq!(&body[body.len() - 9..], MAGIC);
        assert_eq!(be32(&b, 0), 9);
        assert_eq!(&b[4..13], MAGIC);
        assert_eq!(u16::from_be_bytes([b[13], b[14]]), 3);
        let name_len = be32(&b, 15) as usize;
        assert_eq!(&b[19..19 + name_len], b"CL-60\0");
        let mut at = 19 + name_len;
        assert_eq!(u16::from_be_bytes([b[at], b[at + 1]]), 3);
        assert_eq!(u16::from_be_bytes([b[at + 2], b[at + 3]]), 64);
        assert_eq!(u16::from_be_bytes([b[at + 4], b[at + 5]]), 40);
        at += 6 + 64;
        for (w, h) in PREVIEWS {
            at += (w * h * 2) as usize;
            assert_eq!(&b[at..at + 2], &BREAK);
            at += 2;
        }
        for _ in 0..3 {
            let len = be32(&b, at) as usize;
            at += 4 + len;
        }
        at += 11 * 2;
        at += 4 * 3;
        assert_eq!(&b[at..at + 2], &BREAK);
        at += 2;
        // Version 3 block: two strings, 20 bytes of switches, a break.
        for _ in 0..2 {
            at += 4 + be32(&b, at) as usize;
        }
        at += 22;
        assert_eq!(&b[at - 2..at], &BREAK);
        for img in &images {
            let count = be32(&b, at + 4) as usize;
            let lines = &b[at + 8..at + 8 + count * 6];
            assert_eq!(&paint(lines, 64, 40), img);
            at += 8 + count * 6;
            assert_eq!(&b[at..at + 2], &BREAK);
            at += 2;
        }
        assert_eq!(at + 13 + 4, b.len());
    }

    #[test]
    fn v2_uses_the_xor_checksum() {
        let (slice, _) = sample_slice();
        let b = encode_cxdlp(
            &slice,
            machine("creality-halot-sky-cl-89"),
            &PrintSettings::default(),
            2,
        )
        .unwrap();
        let x = b[..b.len() - 4].iter().fold(0u8, |a, v| a ^ v);
        assert_eq!(be32(&b, b.len() - 4), x as u32);
    }

    #[test]
    fn v4_tables_point_at_decodable_layers() {
        let (slice, images) = sample_slice();
        let m = machine("creality-halot-mage-cl-103l");
        let b = encode_cxdlp_v4(&slice, m, &PrintSettings::default()).unwrap();
        assert_eq!(be32(&b, b.len() - 4), checksum(&b[..b.len() - 4], 4));
        let name_len = be32(&b, 15) as usize;
        assert_eq!(&b[19..19 + name_len], b"CL-103L\0");
        let h = 19 + name_len;
        assert_eq!(u16::from_le_bytes([b[h], b[h + 1]]), 64);
        let defs = le32(&b, h + 4 + 20 + 8) as usize;
        let count = le32(&b, h + 4 + 20 + 12) as usize;
        assert_eq!(count, 3);
        let small = le32(&b, h + 4 + 20 + 4) as usize;
        assert_eq!((le32(&b, small), le32(&b, small + 4)), (120, 120));
        assert_eq!(le32(&b, small + 8) as usize, small + 32);
        for (i, img) in images.iter().enumerate() {
            let d = defs + i * V4_LAYER_DEF;
            assert!((lef(&b, d) - slice.layers[i].z_top_mm).abs() < 1e-6);
            let at = le32(&b, d + 12) as usize;
            let size = le32(&b, d + 16) as usize;
            let data = &b[at + V4_LAYER_EX..at + size];
            assert_eq!(decode_rle7(data, 64 * 40), expect_gray(img));
        }
    }

    #[test]
    fn light_power_and_the_first_layers_rest_reach_both_versions() {
        let (slice, _) = sample_slice();
        let s = PrintSettings {
            bottom_layers: 1,
            light_off_s: 0.5,
            rest_before_s: 1.0,
            bottom_rest_before_s: 20.0,
            bottom_rest_height_mm: 0.0,
            light_pwm_pct: 75,
            bottom_light_pwm_pct: 60,
            ..PrintSettings::default()
        };
        // Versions 2 and 3: bottom, then normal, at the end of the settings.
        let b = encode_cxdlp(&slice, machine("creality-halot-one-cl-60"), &s, 3).unwrap();
        let mut at = 19 + be32(&b, 15) as usize + 6 + 64;
        for (w, h) in PREVIEWS {
            at += (w * h * 2) as usize + 2;
        }
        for _ in 0..3 {
            at += 4 + be32(&b, at) as usize;
        }
        let u16_be = |at: usize| u16::from_be_bytes([b[at], b[at + 1]]);
        assert_eq!((u16_be(at + 18), u16_be(at + 20)), (153, 191));
        // Version 4: normal, then bottom, in the header, and each layer's own.
        let b = encode_cxdlp_v4(&slice, machine("creality-halot-mage-cl-103l"), &s).unwrap();
        let h = 19 + be32(&b, 15) as usize;
        let u16_le = |at: usize| u16::from_le_bytes([b[at], b[at + 1]]);
        assert_eq!((u16_le(h + 64), u16_le(h + 66)), (191, 153));
        let defs = le32(&b, h + 32) as usize;
        for i in 0..3 {
            let def = defs + i * V4_LAYER_DEF;
            let ex = le32(&b, def + 12) as usize;
            let (rest, power) = if i == 0 { (20.5, 153.0) } else { (1.5, 191.0) };
            assert_eq!(
                (lef(&b, def + 8), lef(&b, ex + 36)),
                (rest, rest),
                "layer {i}"
            );
            assert_eq!(lef(&b, ex + 40), power, "layer {i}");
        }
    }

    #[test]
    fn v4_keeps_both_stages_like_ctb_v4() {
        let (mut slice, _) = sample_slice();
        let m = machine("creality-halot-mage-cl-103l");
        let s = PrintSettings {
            bottom_layers: 1,
            lift_mm: 7.0,
            lift_speed: 4.0,
            peel_mm: 2.0,
            peel_speed: 0.5,
            retract_speed: 5.0,
            approach_mm: 3.0,
            approach_speed: 1.0,
            bottom_lift_mm: 8.0,
            bottom_lift_speed: 2.0,
            bottom_peel_mm: 1.5,
            bottom_peel_speed: 0.25,
            ..PrintSettings::default()
        };
        slice.apply_moves(&s);
        slice.apply_exposures(&s);
        let b = encode_cxdlp_v4(&slice, m, &s).unwrap();
        let h = 19 + be32(&b, 15) as usize;
        let params = le32(&b, h + 52) as usize;
        let first: Vec<f32> = (0..5).map(|k| lef(&b, params + 4 * k)).collect();
        assert_eq!(first, [1.5, 15.0, 2.0, 30.0, 300.0]);
        let slicer = le32(&b, h + 72) as usize;
        let second: Vec<f32> = (0..6).map(|k| lef(&b, slicer + 4 * k)).collect();
        assert_eq!(second, [6.5, 120.0, 5.0, 240.0, 3.0, 60.0]);
        assert_eq!(le32(&b, slicer + 28), 0, "layers follow the globals");
        let defs = le32(&b, h + 32) as usize;
        let at = le32(&b, defs + 2 * V4_LAYER_DEF + 12) as usize;
        let layer: Vec<f32> = (0..7).map(|k| lef(&b, at + 4 * k)).collect();
        assert_eq!(layer, [2.0, 30.0, 5.0, 240.0, 300.0, 3.0, 60.0]);
    }

    #[test]
    fn pixel_pairs_round_trip_at_three_bits() {
        let (slice, images) = sample_slice();
        for (layer, img) in slice.layers.iter().zip(&images) {
            let rle = pixel_pair_rle(&layer.rle, 64, 40);
            let mut out = vec![0u8; 64 * 40];
            let mut unit = 0usize;
            let mut i = 0;
            let expand = |g: u8| (g << 5) | (g << 2) | (g >> 1);
            while i < rle.len() {
                let code = rle[i];
                i += 1;
                assert!(code & 0x80 != 0 && code & 0x40 == 0);
                let mut repeat = 0usize;
                while i < rle.len() && rle[i] & 0x80 == 0 {
                    repeat = (repeat << 7) | rle[i] as usize;
                    i += 1;
                }
                assert!(unit % 32 + repeat < 32, "runs stay in their row");
                for k in 0..=repeat {
                    out[2 * (unit + k)] = expand(code & 7);
                    out[2 * (unit + k) + 1] = expand((code >> 3) & 7);
                }
                unit += repeat + 1;
            }
            assert_eq!(unit, 64 * 40 / 2);
            for (a, b) in out.iter().zip(img) {
                assert_eq!(*a >> 5, *b >> 5);
            }
        }
    }
}
