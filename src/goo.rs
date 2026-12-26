//! Elegoo `.goo`, the open format of Elegoo's newer printers (Saturn 3/4,
//! Mars 4/5 and their Ultra models, Jupiter 2) and a few Phrozen machines.
//!
//! Everything is big-endian. A fixed header carries two raw RGB565 previews
//! (116×116 and 290×290) and the print settings. Each layer follows as a
//! definition block and a run-length image that starts with `0x55` and ends
//! with a one-byte checksum. An 11-byte footer closes the file.
//!
//! Layout per Elegoo's published description of the format, as also
//! implemented by UVtools.
//!
//! The Jupiter 2 reads version 5.1 instead: see [`v5`].

use crate::printer::{LiftSupport, Machine, Move, PrintSettings};
use crate::slice::{Slice, TripAt, rle_runs};
use crate::thumbs;
use rayon::prelude::*;
use std::io::{self, BufWriter, Write};
use std::path::Path;

pub(crate) mod v5;

const VERSION: &[u8; 4] = b"V3.0";
pub(crate) const MAGIC: [u8; 8] = [0x07, 0x00, 0x00, 0x00, 0x44, 0x4C, 0x50, 0x00];
const DELIMITER: [u8; 2] = [0x0D, 0x0A];
const LAYER_MAGIC: u8 = 0x55;
const SMALL: u32 = 116;
const BIG: u32 = 290;
/// Size of the fixed header; the first layer starts here.
pub const HEADER: usize = 195_477;
const LAYER_DEF: usize = 70;

pub fn write_goo(
    path: &Path,
    slice: &Slice,
    machine: Machine,
    settings: &PrintSettings,
) -> io::Result<()> {
    let file = std::fs::File::create(path)?;
    let mut out = BufWriter::with_capacity(1 << 20, file);
    encode_into(&mut out, slice, machine, settings)?;
    out.flush()
}

pub fn encode_goo(
    slice: &Slice,
    machine: Machine,
    settings: &PrintSettings,
) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    encode_into(&mut out, slice, machine, settings)?;
    Ok(out)
}

/// Fields written in order: big-endian, or little-endian as version 5 has
/// them.
struct Fields {
    out: Vec<u8>,
    little: bool,
}

impl Fields {
    fn new(size: usize, little: bool) -> Self {
        Self {
            out: Vec::with_capacity(size),
            little,
        }
    }
    fn number<const N: usize>(&mut self, mut big: [u8; N]) -> &mut Self {
        if self.little {
            big.reverse();
        }
        self.bytes(&big)
    }
    fn u8(&mut self, v: u8) -> &mut Self {
        self.bytes(&[v])
    }
    fn u16(&mut self, v: u16) -> &mut Self {
        self.number(v.to_be_bytes())
    }
    fn u32(&mut self, v: u32) -> &mut Self {
        self.number(v.to_be_bytes())
    }
    fn f32(&mut self, v: f32) -> &mut Self {
        self.number(v.to_be_bytes())
    }
    fn bytes(&mut self, v: &[u8]) -> &mut Self {
        self.out.extend_from_slice(v);
        self
    }
    /// A zero-terminated string in a fixed field, cut to fit.
    fn text(&mut self, v: &str, len: usize) -> &mut Self {
        let mut field = vec![0u8; len];
        let bytes = v.as_bytes();
        let n = bytes.len().min(len - 1);
        field[..n].copy_from_slice(&bytes[..n]);
        self.bytes(&field)
    }
}

/// Seconds the lift and retract take for one layer.
/// A trip as GOO stores it: the first and second lift stage, then the
/// first (fast) and second (slow) retract stage, each a distance and a
/// speed in mm/min.
fn stages(m: Move) -> [f32; 8] {
    let [(l1, u1), (l2, u2)] = m.lift_stages();
    let [(r1, d1), (r2, d2)] = m.retract_stages();
    [l1, u1 * 60.0, l2, u2 * 60.0, r1, d1 * 60.0, r2, d2 * 60.0]
}

fn encode_into<W: Write>(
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
    let (rx, ry) = (u16::try_from(machine.res_x), u16::try_from(machine.res_y));
    let (Ok(rx), Ok(ry)) = (rx, ry) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "a .goo file holds at most 65535 pixels per side",
        ));
    };
    let s = settings.sanitized();
    if machine.goo_version >= 50 {
        return v5::encode_into(w, slice, machine, &s);
    }
    let h = header(slice, machine, &s, [rx, ry], false);
    debug_assert_eq!(h.out.len(), HEADER);
    w.write_all(&h.out)?;

    let n = slice.layers.len();
    let pixels = slice.width as usize * slice.height as usize;
    let batch = (rayon::current_num_threads() * 4).max(8);
    for start in (0..n).step_by(batch) {
        let end = (start + batch).min(n);
        let blobs: Vec<Vec<u8>> = slice.layers[start..end]
            .par_iter()
            .map(|layer| encode_layer(rle_runs(&layer.rle), pixels))
            .collect();
        for (layer, blob) in slice.layers[start..end].iter().zip(&blobs) {
            let mut d = Fields::new(LAYER_DEF, false);
            layer_settings(&mut d, slice, layer, machine, &s);
            d.u32(blob.len() as u32);
            w.write_all(&d.out)?;
            w.write_all(blob)?;
            w.write_all(&DELIMITER)?;
        }
    }
    w.write_all(&[0, 0, 0])?;
    w.write_all(&MAGIC)
}

/// One layer's height, times and trip, up to the delimiter that ends them.
fn layer_settings(
    d: &mut Fields,
    slice: &Slice,
    layer: &crate::slice::Layer,
    machine: Machine,
    s: &PrintSettings,
) {
    let m = slice.written_move(layer, s, LiftSupport::ALL, TripAt::After);
    // The first layers' longer wait before the cure.
    let extra = s.extra_rest_at(layer.index, layer.z_top_mm);
    d.u16(0)
        .f32(machine.size_z)
        .f32(layer.z_top_mm)
        .f32(layer.exposure_s)
        .f32(s.wait_s() + extra + m.seconds())
        .f32(0.0)
        .f32(s.rest_after_lift_s)
        .f32(s.light_off_s + s.rest_before_s + extra);
    for v in stages(m) {
        d.f32(v);
    }
    d.u16(s.light_pwm(layer.index < s.bottom_layers))
        .bytes(&DELIMITER);
}

/// The fields every version starts with, the two pictures among them.
fn header(
    slice: &Slice,
    machine: Machine,
    s: &PrintSettings,
    [rx, ry]: [u16; 2],
    v5: bool,
) -> Fields {
    let n = slice.layers.len();
    let bottom = s.layer_move(0);
    let normal = s.layer_move(s.bottom_layers);
    let [
        b_lift,
        b_up,
        b_lift2,
        b_up2,
        b_down_mm,
        b_down,
        b_retract2,
        b_down2,
    ] = stages(bottom);
    let [lift, up, lift2, up2, down_mm, down, retract2, down2] = stages(normal);
    // Each layer's own values are read in advanced mode, which exposure
    // ramps and dynamic lift need.
    let advanced = slice.layers_vary(s, LiftSupport::ALL);
    // Pauses are absolute waits (wait-time mode). The light-off field gets
    // the equivalent "including motion" figure for readers that use it.
    let before_cure = s.light_off_s + s.rest_before_s;
    let after_lift = s.rest_after_lift_s;
    let light_off = s.wait_s() + normal.seconds();
    let created = created_stamp();

    let names = v5.then(|| v5::names(machine));
    let mut h = Fields::new(HEADER, v5);
    if let Some([software, printer, profile]) = &names {
        h.bytes(v5::VERSION)
            .bytes(&MAGIC)
            .text(software, 32)
            .text(crate::VERSION, 24)
            .text(&created, 24)
            .text(printer, 32)
            .text(printer, 32)
            .text(profile, 32)
            .u16(s.anti_alias as u16)
            .u16(0)
            .u16(0);
    } else {
        h.bytes(VERSION)
            .bytes(&MAGIC)
            .text("Amber", 32)
            .text(crate::VERSION, 24)
            .text(&created, 24)
            .text(machine.name, 32)
            .text("DLP", 32)
            .text(&s.resin, 32)
            .u16(s.anti_alias as u16)
            .u16(1)
            .u16(s.image_blur as u16);
    }
    for px in slice.thumbnail.fit(SMALL, SMALL) {
        h.u16(thumbs::rgb565(px));
    }
    h.bytes(&DELIMITER);
    for px in slice.thumbnail.fit(BIG, BIG) {
        h.u16(thumbs::rgb565(px));
    }
    h.bytes(&DELIMITER)
        .u32(n as u32)
        .u16(rx)
        .u16(ry)
        .u8(u8::from(machine.mirror_x))
        .u8(u8::from(machine.mirror_y))
        .f32(machine.size_x)
        .f32(machine.size_y)
        .f32(machine.size_z)
        .f32(s.layer_mm)
        .f32(s.exposure_s)
        // 1: the waits below are absolute times.
        .u8(1)
        .f32(light_off)
        .f32(0.0)
        .f32(after_lift)
        .f32(before_cure)
        .f32(0.0)
        .f32(after_lift)
        .f32(before_cure)
        .f32(s.bottom_exposure_s)
        .u32(s.bottom_layers)
        .f32(b_lift)
        .f32(b_up)
        .f32(lift)
        .f32(up)
        .f32(b_down_mm)
        .f32(b_down)
        .f32(down_mm)
        .f32(down)
        .f32(b_lift2)
        .f32(b_up2)
        .f32(lift2)
        .f32(up2)
        .f32(b_retract2)
        .f32(b_down2)
        .f32(retract2)
        .f32(down2)
        .u16(s.light_pwm(true))
        .u16(s.light_pwm(false))
        .u8(u8::from(advanced))
        .u32(slice.seconds)
        .f32(slice.cured_ml * 1000.0)
        .f32(slice.weight_g)
        .f32(slice.cured_ml * s.price_per_liter / 1000.0)
        .text("$", 8)
        .u32(HEADER as u32)
        // 1: gray runs carry full 8-bit values.
        .u8(1)
        .u16(s.transition_layers.min(u16::MAX as u32) as u16);
    h
}

fn created_stamp() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let (days, rem) = (secs / 86_400, secs % 86_400);
    let (y, m, d) = civil_from_days(days as i64);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// Days since 1970-01-01 to a calendar date (proleptic Gregorian).
pub(crate) fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

/// One layer: the magic byte, runs, and a checksum (the inverted sum of the
/// run bytes). A run byte's top two bits say black, gray or white; the next
/// two say how many extra bytes hold the length.
fn encode_layer(runs: impl Iterator<Item = (u8, usize)>, pixels: usize) -> Vec<u8> {
    let mut out = vec![LAYER_MAGIC];
    let mut current: Option<(u8, usize)> = None;
    let mut seen = 0usize;
    for (gray, len) in runs {
        let len = len.min(pixels - seen);
        if len == 0 {
            if seen == pixels {
                break;
            }
            continue;
        }
        seen += len;
        current = match current {
            Some((c, n)) if c == gray => Some((c, n + len)),
            Some((c, n)) => {
                push_run(&mut out, c, n);
                Some((gray, len))
            }
            None => Some((gray, len)),
        };
    }
    if let Some((c, n)) = current {
        push_run(&mut out, c, n);
    }
    if seen < pixels {
        push_run(&mut out, 0, pixels - seen);
    }
    let sum = out[1..].iter().fold(0u8, |a, &b| a.wrapping_add(b));
    out.push(!sum);
    out
}

fn push_run(out: &mut Vec<u8>, gray: u8, mut n: usize) {
    const MAX: usize = (1 << 28) - 1;
    let kind: u8 = match gray {
        0 => 0,
        255 => 3,
        _ => 1,
    };
    while n > 0 {
        let take = n.min(MAX);
        let size: u8 = if take < 1 << 4 {
            0
        } else if take < 1 << 12 {
            1
        } else if take < 1 << 20 {
            2
        } else {
            3
        };
        out.push((kind << 6) | (size << 4) | (take & 0xF) as u8);
        if kind == 1 {
            out.push(gray);
        }
        for shift in (1..=size).rev() {
            out.push((take >> (4 + 8 * (shift as usize - 1))) as u8);
        }
        n -= take;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ctb::tests::sample_slice;

    fn be32(b: &[u8], at: usize) -> u32 {
        u32::from_be_bytes(b[at..at + 4].try_into().unwrap())
    }
    fn bef(b: &[u8], at: usize) -> f32 {
        f32::from_be_bytes(b[at..at + 4].try_into().unwrap())
    }

    /// The decoder from the format description, kept independent of the
    /// encoder above.
    fn decode_layer(data: &[u8], n: usize) -> Vec<u8> {
        assert_eq!(data[0], LAYER_MAGIC);
        let last = data.len() - 1;
        let sum = data[1..last].iter().fold(0u8, |a, &b| a.wrapping_add(b));
        assert_eq!(data[last], !sum, "checksum");
        let mut out = Vec::with_capacity(n);
        let mut i = 1;
        while i < last {
            let b0 = data[i];
            let kind = b0 >> 6;
            assert_ne!(kind, 2, "the encoder never writes difference runs");
            let mut j = i + 1;
            let color = match kind {
                0 => 0,
                3 => 255,
                _ => {
                    let g = data[j];
                    j += 1;
                    g
                }
            };
            let low = (b0 & 0xF) as usize;
            let len = match (b0 >> 4) & 3 {
                0 => low,
                1 => ((data[j] as usize) << 4) + low,
                2 => ((data[j] as usize) << 12) + ((data[j + 1] as usize) << 4) + low,
                _ => {
                    ((data[j] as usize) << 20)
                        + ((data[j + 1] as usize) << 12)
                        + ((data[j + 2] as usize) << 4)
                        + low
                }
            };
            j += ((b0 >> 4) & 3) as usize;
            assert!(len > 0);
            out.extend(std::iter::repeat_n(color, len));
            i = j;
        }
        assert_eq!(out.len(), n);
        out
    }

    #[test]
    fn runs_of_every_length_round_trip() {
        for n in [
            1usize,
            15,
            16,
            4095,
            4096,
            (1 << 20) - 1,
            1 << 20,
            (1 << 28) + 7,
        ] {
            for gray in [0u8, 0x77, 255] {
                let enc = encode_layer([(gray, n)].into_iter(), n);
                let dec = decode_layer(&enc, n);
                assert!(dec.iter().all(|&g| g == gray), "{gray} × {n}");
            }
        }
    }

    #[test]
    fn header_is_the_fixed_size_and_layers_decode() {
        let (slice, images) = sample_slice();
        let mut machine = crate::printer::Machine::photon_m3_max();
        machine.res_x = 64;
        machine.res_y = 40;
        machine.name = "Elegoo Saturn 4";
        machine.mirror_x = true;
        machine.mirror_y = false;
        let settings = PrintSettings {
            bottom_layers: 1,
            exposure_s: 2.5,
            bottom_exposure_s: 30.0,
            light_off_s: 1.0,
            lift_mm: 6.0,
            lift_speed: 1.0,
            retract_speed: 2.0,
            bottom_lift_mm: 8.0,
            bottom_lift_speed: 0.5,
            bottom_retract_speed: 1.0,
            ..PrintSettings::default()
        };
        let b = encode_goo(&slice, machine, &settings).unwrap();
        assert_eq!(&b[0..4], b"V3.0");
        assert_eq!(&b[4..12], &MAGIC);
        assert_eq!(&b[92..92 + 15], b"Elegoo Saturn 4");
        assert_eq!(b[92 + 15], 0);
        // The two delimiters after the previews.
        let small_end = 194 + 116 * 116 * 2;
        assert_eq!(&b[small_end..small_end + 2], &DELIMITER);
        let big_end = small_end + 2 + 290 * 290 * 2;
        assert_eq!(&b[big_end..big_end + 2], &DELIMITER);
        let p = big_end + 2;
        assert_eq!(be32(&b, p), 3, "layer count");
        assert_eq!(u16::from_be_bytes([b[p + 4], b[p + 5]]), 64);
        assert_eq!(u16::from_be_bytes([b[p + 6], b[p + 7]]), 40);
        assert_eq!(b[p + 8], 1, "mirror x");
        assert_eq!(bef(&b, p + 22), 0.05, "layer height");
        assert_eq!(bef(&b, p + 26), 2.5, "exposure");
        assert_eq!(b[p + 30], 1, "wait-time mode");
        assert_eq!(bef(&b, p + 55), 1.0, "wait before cure");
        assert_eq!(bef(&b, p + 59), 30.0, "bottom exposure");
        assert_eq!(be32(&b, p + 63), 1, "bottom layers");
        assert_eq!(bef(&b, p + 67), 8.0, "bottom lift");
        assert_eq!(bef(&b, p + 71), 30.0, "bottom lift speed, mm/min");
        assert_eq!(bef(&b, p + 79), 60.0, "lift speed, mm/min");
        assert_eq!(be32(&b, HEADER - 7), HEADER as u32, "layer table address");
        // Walk the layers.
        let mut at = HEADER;
        for (i, img) in images.iter().enumerate() {
            assert_eq!(bef(&b, at + 6), 0.05 * (i + 1) as f32, "z");
            assert_eq!(&b[at + 64..at + 66], &DELIMITER);
            let len = be32(&b, at + 66) as usize;
            let data = &b[at + LAYER_DEF..at + LAYER_DEF + len];
            assert_eq!(&decode_layer(data, 64 * 40), img);
            at += LAYER_DEF + len;
            assert_eq!(&b[at..at + 2], &DELIMITER);
            at += 2;
        }
        assert_eq!(&b[at..], &[0, 0, 0, 0x07, 0, 0, 0, 0x44, 0x4C, 0x50, 0]);
    }

    #[test]
    fn light_power_and_the_first_layers_rest_reach_the_file() {
        let (slice, _) = sample_slice();
        let mut machine = crate::printer::Machine::photon_m3_max();
        machine.res_x = 64;
        machine.res_y = 40;
        let s = PrintSettings {
            bottom_layers: 1,
            light_off_s: 1.0,
            rest_before_s: 1.0,
            bottom_rest_before_s: 20.0,
            bottom_rest_height_mm: 0.0,
            light_pwm_pct: 75,
            bottom_light_pwm_pct: 60,
            ..PrintSettings::default()
        };
        let b = encode_goo(&slice, machine, &s).unwrap();
        let p = 194 + 116 * 116 * 2 + 2 + 290 * 290 * 2 + 2;
        let u16_at = |at: usize| u16::from_be_bytes([b[at], b[at + 1]]);
        assert_eq!(
            (u16_at(p + 131), u16_at(p + 133)),
            (153, 191),
            "bottom, normal"
        );
        assert_eq!(b[p + 135], 1, "each layer's own values are read");
        let mut at = HEADER;
        for layer in &slice.layers {
            let first = layer.index == 0;
            assert_eq!(u16_at(at + 62), if first { 153 } else { 191 });
            assert_eq!(
                bef(&b, at + 26),
                if first { 21.0 } else { 2.0 },
                "rest before cure"
            );
            at += LAYER_DEF + be32(&b, at + 66) as usize + 2;
        }
    }

    #[test]
    fn both_stages_go_in_the_header_and_every_layer() {
        let (mut slice, _) = sample_slice();
        let mut machine = crate::printer::Machine::photon_m3_max();
        machine.res_x = 64;
        machine.res_y = 40;
        let mut s = PrintSettings {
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
            bottom_retract_speed: 2.0,
            bottom_approach_mm: 2.5,
            bottom_approach_speed: 0.75,
            ..PrintSettings::default()
        };
        slice.apply_moves(&s);
        slice.apply_exposures(&s);
        let b = encode_goo(&slice, machine, &s).unwrap();
        let p = 194 + 116 * 116 * 2 + 2 + 290 * 290 * 2 + 2;
        let header: Vec<f32> = (0..16).map(|k| bef(&b, p + 67 + 4 * k)).collect();
        assert_eq!(
            header,
            [
                1.5, 15.0, 2.0, 30.0, // first lift: bottom, normal
                5.5, 120.0, 4.0, 300.0, // first (fast) retract
                6.5, 120.0, 5.0, 240.0, // second lift
                2.5, 45.0, 3.0, 60.0, // second (slow) retract
            ]
        );
        assert_eq!(b[p + 135], 0, "every layer follows the header");
        let mut at = HEADER;
        for layer in &slice.layers {
            let stages: Vec<f32> = (0..8).map(|k| bef(&b, at + 30 + 4 * k)).collect();
            let want = if layer.index == 0 {
                [1.5, 15.0, 6.5, 120.0, 5.5, 120.0, 2.5, 45.0]
            } else {
                [2.0, 30.0, 5.0, 240.0, 4.0, 300.0, 3.0, 60.0]
            };
            assert_eq!(stages, want, "layer {}", layer.index);
            // The light-off field counts the whole trip.
            let trip = s.layer_move(layer.index).seconds();
            assert!((bef(&b, at + 14) - (s.wait_s() + trip)).abs() < 1e-4);
            at += LAYER_DEF + be32(&b, at + 66) as usize + 2;
        }
        // Dynamic lift needs the advanced flag.
        s.dynamic_lift = true;
        slice.layers[1].coverage = 10.0;
        slice.layers[2].coverage = 40.0;
        slice.apply_moves(&s);
        let b = encode_goo(&slice, machine, &s).unwrap();
        assert_eq!(b[p + 135], 1);
    }

    #[test]
    fn dates_are_civil() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(19_723), (2024, 1, 1));
        assert_eq!(civil_from_days(20_427), (2025, 12, 5));
        assert_eq!(created_stamp().len(), 19);
    }
}
