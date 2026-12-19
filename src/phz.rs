//! Two older Chitu containers that share one body under different headers:
//!
//! * `.phz` for Phrozen's first printers (Sonic Mini), magic `0x9FDA83AE`.
//! * `.fdg` for Voxelab's printers (Polaris, Proxima, Ceres), magic
//!   `0xBD3C7AC8`.
//!
//! Both hold a 216-byte header, two RGB565 previews, the machine name, a
//! table of 36-byte layer records and the layers. A layer is 7-bit gray
//! runs: a byte with the top bit set starts a run of its gray and counts one
//! pixel, the bytes after it without that bit add up to 125 pixels each.
//! Runs stop at the end of every row and at the middle of the row.
//!
//! Layout as documented by UVtools.

use crate::ctb::preview_rle15;
use crate::printer::{Machine, PrintSettings};
use crate::slice::{Slice, rle_runs};
use rayon::prelude::*;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{self, BufWriter, Cursor, Seek, SeekFrom, Write};
use std::path::Path;

const HEADER: usize = 216;
const PREVIEW: usize = 32;
const LAYER_DEF: usize = 36;
const PAGE: u64 = 1 << 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Phz,
    Fdg,
}

impl Kind {
    fn magic(self) -> u32 {
        match self {
            Self::Phz => 0x9FDA_83AE,
            Self::Fdg => 0xBD3C_7AC8,
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Phz => "phz",
            Self::Fdg => "fdg",
        }
    }
}

pub fn write(
    path: &Path,
    slice: &Slice,
    machine: Machine,
    settings: &PrintSettings,
    kind: Kind,
) -> io::Result<()> {
    let file = std::fs::File::create(path)?;
    let mut out = BufWriter::with_capacity(1 << 20, file);
    encode_into(&mut out, slice, machine, settings, kind)?;
    out.flush()
}

pub fn encode(
    slice: &Slice,
    machine: Machine,
    settings: &PrintSettings,
    kind: Kind,
) -> io::Result<Vec<u8>> {
    let mut out = Cursor::new(Vec::new());
    encode_into(&mut out, slice, machine, settings, kind)?;
    Ok(out.into_inner())
}

/// A layer's runs, split at row ends and mid-row.
pub(crate) fn encode_layer(rle: &[u8], width: usize) -> Vec<u8> {
    fn push(out: &mut Vec<u8>, gray: u8, n: usize) {
        out.push(gray | 0x80);
        let mut rest = n - 1;
        while rest > 0 {
            let take = rest.min(0x7D);
            out.push(take as u8);
            rest -= take;
        }
    }
    let half = width / 2;
    let mut out = Vec::new();
    let mut x = 0usize;
    let mut run: Option<(u8, usize)> = None;
    for (gray, mut len) in rle_runs(rle) {
        let g = (gray >> 1).min(0x7C);
        while len > 0 {
            let stop = if x < half { half } else { width };
            let take = len.min(stop - x);
            run = match run {
                Some((c, n)) if c == g => Some((c, n + take)),
                Some((c, n)) => {
                    push(&mut out, c, n);
                    Some((g, take))
                }
                None => Some((g, take)),
            };
            x += take;
            len -= take;
            if x == half || x == width {
                if let Some((c, n)) = run.take() {
                    push(&mut out, c, n);
                }
                if x == width {
                    x = 0;
                }
            }
        }
    }
    if let Some((c, n)) = run {
        push(&mut out, c, n);
    }
    out
}

fn put_u32(buf: &mut [u8], at: usize, v: u32) {
    buf[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

fn put_f32(buf: &mut [u8], at: usize, v: f32) {
    buf[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

fn put_u16(buf: &mut [u8], at: usize, v: u16) {
    buf[at..at + 2].copy_from_slice(&v.to_le_bytes());
}

fn encode_into<W: Write + Seek>(
    w: &mut W,
    slice: &Slice,
    machine: Machine,
    settings: &PrintSettings,
    kind: Kind,
) -> io::Result<()> {
    let n = slice.layers.len();
    if n == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "nothing to export",
        ));
    }
    let s = settings.sanitized().one_stage();
    let wait = s.wait_s();
    let mut out = Out { w, pos: 0 };
    let small_low = |v: u64| -> io::Result<u32> {
        u32::try_from(v)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "tables must sit below 4 GiB"))
    };

    out.put(&[0; HEADER])?;
    let mut previews = [0u32; 2];
    for (k, (pw, ph)) in [(200u32, 125u32), (400, 300)].into_iter().enumerate() {
        let data = preview_rle15(&slice.thumbnail, pw, ph);
        let at = small_low(out.pos)?;
        let mut rec = [0u8; PREVIEW];
        put_u32(&mut rec, 0, pw);
        put_u32(&mut rec, 4, ph);
        put_u32(&mut rec, 8, at + PREVIEW as u32);
        put_u32(&mut rec, 12, data.len() as u32);
        out.put(&rec)?;
        out.put(&data)?;
        previews[k] = at;
    }
    let name: Vec<u8> = machine.name.bytes().filter(u8::is_ascii).collect();
    let name_at = small_low(out.put(&name)?)?;

    let table_at = small_low(out.pos)?;
    out.put(&vec![0; LAYER_DEF * n])?;
    let mut table = vec![0u8; LAYER_DEF * n];
    let mut seen: HashMap<[u8; 32], (u64, u32)> = HashMap::new();
    let width = slice.width as usize;
    let batch = (rayon::current_num_threads() * 4).max(8);
    for start in (0..n).step_by(batch) {
        let end = (start + batch).min(n);
        let blobs: Vec<Vec<u8>> = slice.layers[start..end]
            .par_iter()
            .map(|layer| encode_layer(&layer.rle, width))
            .collect();
        for (k, blob) in blobs.iter().enumerate() {
            let i = start + k;
            let layer = &slice.layers[i];
            let key: [u8; 32] = Sha256::digest(blob).into();
            let (at, size) = match seen.get(&key) {
                Some(&found) => found,
                None => {
                    let at = out.put(blob)?;
                    seen.insert(key, (at, blob.len() as u32));
                    (at, blob.len() as u32)
                }
            };
            let rec = &mut table[i * LAYER_DEF..(i + 1) * LAYER_DEF];
            put_f32(rec, 0, layer.z_top_mm);
            put_f32(rec, 4, layer.exposure_s);
            put_f32(rec, 8, wait);
            put_u32(rec, 12, (at % PAGE) as u32);
            put_u32(rec, 16, size);
            put_u32(rec, 20, (at / PAGE) as u32);
            if kind == Kind::Fdg {
                put_u32(rec, 24, 84);
            }
        }
    }
    let end = out.pos;
    let w = out.w;
    w.seek(SeekFrom::Start(table_at as u64))?;
    w.write_all(&table)?;

    let total_height = slice.layers.last().map(|l| l.z_top_mm).unwrap_or(0.0);
    let projector = u32::from(machine.mirror_x || machine.mirror_y);
    let cost = slice.cured_ml * s.price_per_liter / 1000.0;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| (d.as_secs() / 60) as u32)
        .unwrap_or(0);
    let mut h = [0u8; HEADER];
    put_u32(&mut h, 0, kind.magic());
    put_u32(&mut h, 4, 2);
    match kind {
        Kind::Phz => {
            put_f32(&mut h, 8, s.layer_mm);
            put_f32(&mut h, 12, s.exposure_s);
            put_f32(&mut h, 16, s.bottom_exposure_s);
            put_u32(&mut h, 20, s.bottom_layers);
            put_u32(&mut h, 24, machine.res_x);
            put_u32(&mut h, 28, machine.res_y);
            put_u32(&mut h, 32, previews[1]);
            put_u32(&mut h, 36, table_at);
            put_u32(&mut h, 40, n as u32);
            put_u32(&mut h, 44, previews[0]);
            put_u32(&mut h, 48, slice.seconds);
            put_u32(&mut h, 52, projector);
            put_u32(&mut h, 56, 1);
            put_u16(&mut h, 60, s.light_pwm(false));
            put_u16(&mut h, 62, s.light_pwm(true));
            put_f32(&mut h, 72, total_height);
            put_f32(&mut h, 76, machine.size_x);
            put_f32(&mut h, 80, machine.size_y);
            put_f32(&mut h, 84, machine.size_z);
            put_f32(&mut h, 92, wait);
            put_f32(&mut h, 96, wait);
            put_u32(&mut h, 100, s.bottom_layers);
            put_f32(&mut h, 108, s.bottom_lift_mm);
            put_f32(&mut h, 112, s.bottom_lift_speed * 60.0);
            put_f32(&mut h, 116, s.lift_mm);
            put_f32(&mut h, 120, s.lift_speed * 60.0);
            put_f32(&mut h, 124, s.retract_speed * 60.0);
            put_f32(&mut h, 128, slice.cured_ml);
            put_f32(&mut h, 132, slice.weight_g);
            put_f32(&mut h, 136, cost);
            put_u32(&mut h, 144, name_at);
            put_u32(&mut h, 148, name.len() as u32);
            put_u32(&mut h, 176, 28);
            put_u32(&mut h, 180, stamp);
            put_u32(&mut h, 184, u32::from(s.anti_alias));
            put_u32(&mut h, 188, 0x0106_0300);
        }
        Kind::Fdg => {
            put_u32(&mut h, 8, n as u32);
            put_u32(&mut h, 12, s.bottom_layers);
            put_u32(&mut h, 16, projector);
            put_u32(&mut h, 20, s.bottom_layers);
            put_u32(&mut h, 24, machine.res_x);
            put_u32(&mut h, 28, machine.res_y);
            put_f32(&mut h, 32, s.layer_mm);
            put_f32(&mut h, 36, s.exposure_s);
            put_f32(&mut h, 40, s.bottom_exposure_s);
            put_u32(&mut h, 44, previews[1]);
            put_u32(&mut h, 48, previews[0]);
            put_u32(&mut h, 52, table_at);
            put_u32(&mut h, 56, slice.seconds);
            put_u32(&mut h, 60, 1);
            put_u16(&mut h, 64, s.light_pwm(false));
            put_u16(&mut h, 66, s.light_pwm(true));
            put_f32(&mut h, 76, total_height);
            put_f32(&mut h, 80, machine.size_x);
            put_f32(&mut h, 84, machine.size_y);
            put_f32(&mut h, 88, machine.size_z);
            put_u32(&mut h, 96, u32::from(s.anti_alias));
            put_u32(&mut h, 100, 0x4C);
            put_f32(&mut h, 104, slice.cured_ml);
            put_f32(&mut h, 108, slice.weight_g);
            put_f32(&mut h, 112, cost);
            put_u32(&mut h, 116, name_at);
            put_u32(&mut h, 120, name.len() as u32);
            put_f32(&mut h, 124, wait);
            put_f32(&mut h, 128, wait);
            put_f32(&mut h, 136, s.bottom_lift_mm);
            put_f32(&mut h, 140, s.bottom_lift_speed * 60.0);
            put_f32(&mut h, 144, s.lift_mm);
            put_f32(&mut h, 148, s.lift_speed * 60.0);
            put_f32(&mut h, 152, s.retract_speed * 60.0);
            put_u32(&mut h, 184, stamp);
            put_u32(&mut h, 188, 0x0106_0300);
        }
    }
    w.seek(SeekFrom::Start(0))?;
    w.write_all(&h)?;
    w.seek(SeekFrom::Start(end))?;
    Ok(())
}

struct Out<'w, W: Write> {
    w: &'w mut W,
    pos: u64,
}

impl<W: Write> Out<'_, W> {
    fn put(&mut self, bytes: &[u8]) -> io::Result<u64> {
        let at = self.pos;
        self.w.write_all(bytes)?;
        self.pos += bytes.len() as u64;
        Ok(at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ctb::tests::sample_slice;

    fn u32_at(b: &[u8], at: usize) -> u32 {
        u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
    }

    fn f32_at(b: &[u8], at: usize) -> f32 {
        f32::from_le_bytes(b[at..at + 4].try_into().unwrap())
    }

    /// Reader for the layer runs, checking that no run crosses a row end or
    /// the middle of a row.
    fn decode(data: &[u8], w: usize, h: usize) -> Vec<u8> {
        let mut out: Vec<u8> = Vec::with_capacity(w * h);
        let mut gray = None;
        let mut run_start = 0;
        for &b in data {
            if b & 0x80 != 0 {
                let g = b & 0x7F;
                gray = Some((g << 1) | (g & 1));
                run_start = out.len();
                out.push(gray.unwrap());
            } else {
                assert!(b > 0 && b <= 0x7D, "count {b}");
                out.extend(std::iter::repeat_n(
                    gray.expect("count before gray"),
                    b as usize,
                ));
            }
            let (row_a, row_b) = (run_start / w, (out.len() - 1) / w);
            assert_eq!(row_a, row_b, "run crosses a row end");
            let half = w / 2;
            let (xa, xb) = (run_start % w, (out.len() - 1) % w);
            assert!(xb < half || xa >= half, "run crosses mid-row");
        }
        assert_eq!(out.len(), w * h);
        out
    }

    fn expect(img: &[u8]) -> Vec<u8> {
        img.iter()
            .map(|&g| {
                let g = (g >> 1).min(0x7C);
                (g << 1) | (g & 1)
            })
            .collect()
    }

    #[test]
    fn light_power_goes_in_the_header() {
        let (slice, _) = sample_slice();
        let mut m = Machine::from_profile(crate::catalog::find("voxelab-polaris-5-5").unwrap());
        m.res_x = 64;
        m.res_y = 40;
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
        let u16_at = |b: &[u8], at: usize| u16::from_le_bytes([b[at], b[at + 1]]);
        for (kind, at) in [(Kind::Phz, 60), (Kind::Fdg, 64)] {
            let bytes = encode(&slice, m, &s, kind).unwrap();
            assert_eq!((u16_at(&bytes, at), u16_at(&bytes, at + 2)), (191, 153));
            let full = encode(&slice, m, &PrintSettings::default(), kind).unwrap();
            assert_eq!((u16_at(&full, at), u16_at(&full, at + 2)), (255, 255));
        }
    }

    #[test]
    fn both_layouts_hold_every_layer() {
        let (slice, images) = sample_slice();
        let mut m = Machine::from_profile(crate::catalog::find("voxelab-polaris-5-5").unwrap());
        m.res_x = 64;
        m.res_y = 40;
        for kind in [Kind::Phz, Kind::Fdg] {
            let bytes = encode(&slice, m, &PrintSettings::default(), kind).unwrap();
            assert_eq!(u32_at(&bytes, 0), kind.magic());
            let (count, table, res, small, large) = match kind {
                Kind::Phz => (40, 36, 24, 44, 32),
                Kind::Fdg => (8, 52, 24, 48, 44),
            };
            assert_eq!(u32_at(&bytes, count), 3);
            assert_eq!((u32_at(&bytes, res), u32_at(&bytes, res + 4)), (64, 40));
            let small = u32_at(&bytes, small) as usize;
            let large = u32_at(&bytes, large) as usize;
            assert_eq!(
                (u32_at(&bytes, small), u32_at(&bytes, small + 4)),
                (200, 125)
            );
            assert_eq!(
                (u32_at(&bytes, large), u32_at(&bytes, large + 4)),
                (400, 300)
            );
            let table = u32_at(&bytes, table) as usize;
            for (i, img) in images.iter().enumerate() {
                let rec = &bytes[table + i * LAYER_DEF..];
                assert!((f32_at(rec, 0) - 0.05 * (i + 1) as f32).abs() < 1e-6);
                let (at, size) = (u32_at(rec, 12) as usize, u32_at(rec, 16) as usize);
                assert_eq!(
                    decode(&bytes[at..at + size], 64, 40),
                    expect(img),
                    "{kind:?} layer {i}"
                );
            }
        }
    }

    #[test]
    fn runs_split_at_rows_and_mid_row() {
        // A fully lit 10×3 image: two runs per row.
        let img = vec![255u8; 30];
        let rle = crate::ctb::tests::pw0(&img);
        let data = encode_layer(&rle, 10);
        assert_eq!(data.len(), 12);
        assert_eq!(decode(&data, 10, 3), expect(&img));
        // A run longer than 126 pixels takes more count bytes.
        let wide = vec![0u8; 600];
        let data = encode_layer(&crate::ctb::tests::pw0(&wide), 600);
        assert_eq!(data, [0x80, 125, 125, 49, 0x80, 125, 125, 49]);
    }
}
