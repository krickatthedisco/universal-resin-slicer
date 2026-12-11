//! Anycubic Photon Workshop files: `.pws`, `.pw0`, `.pwx`, `.pwmo`, `.pwms`,
//! `.pwmx`, `.pwma`, `.pwmb`, `.pmsq`, `.pm3`, `.pm3m`, `.pm3r`, `.pm3n`,
//! `.pmx2`, `.px6s`, `.pm4n`, `.pm5`, `.pm5s`, `.m5sp`, `.dlp`, `.dl2p`.
//!
//! One container in five versions. Version 1 has a header, a preview and the
//! layer table; 515 adds a grey table; 516 adds EXTRA (lift stages) and
//! MACHINE; 517 adds SOFTWARE and MODEL; 518 adds a second layer table and a
//! second preview. Layers are `pw0Img` 4-bit runs, which is also how Amber
//! keeps them, except `.pws`, which stores one 1-bit plane per AA level.
//!
//! Table layout as written by Photon Workshop and documented by UVtools.

use crate::printer::{LiftSupport, Machine, Move, PrintSettings};
use crate::slice::{Slice, TripAt, rle_runs};
use crate::thumbs;
use rayon::prelude::*;
use std::io::{self, BufWriter, Cursor, Seek, SeekFrom, Write};
use std::path::Path;

const NAME: usize = 12;
const LAYER_DEF: usize = 32;
const SUB_LAYER_DEF: usize = 44;
const PREVIEW: (u32, u32) = (224, 168);
const PREVIEW2: (u32, u32) = (330, 190);
/// The run limit of a 1-bit plane byte.
pub const PLANE_RUN: usize = 125;

/// Container versions Amber writes.
pub const VERSIONS: [u32; 5] = [1, 515, 516, 517, 518];

/// Every Photon Workshop suffix Amber writes.
pub const EXTENSIONS: [&str; 21] = [
    "pws", "pw0", "pwx", "dlp", "dl2p", "pwmx", "pmx2", "pwmb", "px6s", "pwmo", "pm3n", "pm4n",
    "pwms", "pwma", "pmsq", "pm3", "pm3m", "pm3r", "pm5", "pm5s", "m5sp",
];

/// The versions a printer's suffix accepts, oldest first. The firmware
/// refuses a file whose version its suffix never used.
pub fn versions_for_extension(ext: &str) -> &'static [u32] {
    match ext.to_ascii_lowercase().as_str() {
        "pws" | "pw0" | "pwx" => &[1],
        "pwmx" | "pwmo" | "pwms" | "pmsq" | "dlp" => &[1, 515, 516],
        "pwma" | "pm3" | "pm3m" => &[515, 516],
        "pwmb" | "dl2p" | "pmx2" | "pm3r" => &[515, 516, 517],
        "pm3n" | "pm5" | "px6s" => &[517],
        "pm5s" | "m5sp" => &[518],
        _ => &VERSIONS,
    }
}

/// The newest version a printer's suffix accepts.
pub fn version_for_extension(ext: &str) -> u32 {
    *versions_for_extension(ext).last().unwrap_or(&516)
}

/// `version` when the suffix accepts it, else the newest the suffix does.
pub fn fit_version(ext: &str, version: u32) -> u32 {
    if versions_for_extension(ext).contains(&version) {
        version
    } else {
        version_for_extension(ext)
    }
}

pub fn write_photon(
    path: &Path,
    slice: &Slice,
    machine: Machine,
    settings: &PrintSettings,
    version: u32,
) -> io::Result<()> {
    let ext = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("pm3m")
        .to_ascii_lowercase();
    let file = std::fs::File::create(path)?;
    let mut out = BufWriter::with_capacity(1 << 20, file);
    encode_into(&mut out, slice, machine, settings, version, &ext)?;
    out.flush()
}

pub fn encode_photon(
    slice: &Slice,
    machine: Machine,
    settings: &PrintSettings,
    version: u32,
    ext: &str,
) -> io::Result<Vec<u8>> {
    let mut out = Cursor::new(Vec::new());
    encode_into(&mut out, slice, machine, settings, version, ext)?;
    Ok(out.into_inner())
}

/// Little-endian fields written in order.
struct Le(Vec<u8>);

impl Le {
    fn new() -> Self {
        Self(Vec::new())
    }
    fn u16(&mut self, v: u16) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn u32(&mut self, v: u32) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn f32(&mut self, v: f32) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn bytes(&mut self, v: &[u8]) -> &mut Self {
        self.0.extend_from_slice(v);
        self
    }
    /// A zero-padded text field, cut to leave a terminator.
    fn text(&mut self, v: &str, len: usize) -> &mut Self {
        let mut field = vec![0u8; len];
        let n = v.len().min(len - 1);
        field[..n].copy_from_slice(&v.as_bytes()[..n]);
        self.0.extend_from_slice(&field);
        self
    }
    fn zeros(&mut self, n: usize) -> &mut Self {
        self.0.resize(self.0.len() + n, 0);
        self
    }
}

fn pos32<W: Seek>(w: &mut W) -> io::Result<u32> {
    u32::try_from(w.stream_position()?).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "a Photon Workshop file is limited to 4 GiB",
        )
    })
}

/// A trip in Anycubic's two stages: (height, up speed, down speed) each,
/// mm/s. Going down retraces them in reverse, so the slow last part of the
/// way down is as long as the first stage. With both a slow peel and a slow
/// approach the first stage is the peel.
pub(crate) fn anycubic_stages(m: Move) -> [(f32, f32, f32); 2] {
    let (peel, approach) = (m.peel(), m.approach());
    let first = if peel > 0.0 { peel } else { approach };
    let first_up = if peel > 0.0 {
        m.peel_speed
    } else {
        m.lift_speed
    };
    let first_down = if approach > 0.0 {
        m.approach_speed
    } else {
        m.retract_speed
    };
    if first > 0.0 && first < m.lift_mm {
        [
            (first, first_up, first_down),
            (m.lift_mm - first, m.lift_speed, m.retract_speed),
        ]
    } else {
        // One stage: the whole height, at the slow speeds when the slow part
        // is all of it.
        [
            (m.lift_mm, first_up, first_down),
            (0.0, m.lift_speed, m.retract_speed),
        ]
    }
}

struct Rec {
    addr: u32,
    len: u32,
    lift: f32,
    speed: f32,
    exposure: f32,
    thickness: f32,
    nonzero: u32,
}

fn encode_into<W: Write + Seek>(
    w: &mut W,
    slice: &Slice,
    machine: Machine,
    settings: &PrintSettings,
    version: u32,
    ext: &str,
) -> io::Result<()> {
    if slice.layers.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "nothing to export",
        ));
    }
    let version = fit_version(ext, version);
    // Only `.pws` keeps one bit plane per AA level.
    let planes = ext.eq_ignore_ascii_case("pws");
    let s = settings.sanitized();
    let n = slice.layers.len();
    let support = LiftSupport {
        two_stage: version >= 516,
        per_layer: true,
        per_layer_two_stage: false,
    };
    // The header and each layer hold one height and one speed: the whole
    // lift, at the slower speed when there are two stages, so a reader that
    // skips the stages still lifts clear and peels gently.
    let normal = support.global(s.layer_move(s.bottom_layers)).single();
    // Each layer's own lift counts only when the file says so.
    let per_layer =
        slice.moves_vary(&s, support) || slice.exposures_vary(&s) || slice.heights_vary();
    let tables = match version {
        1 => 4,
        515 => 5,
        516 => 8,
        517 => 9,
        _ => 11,
    };
    let mark_len = match version {
        1 | 515 => 48,
        516 => 52,
        517 => 56,
        _ => 64,
    };
    let aa = s.anti_alias.max(1);

    // File mark: written last, once every address is known.
    w.write_all(&vec![0u8; mark_len])?;
    let header_at = pos32(w)?;
    let header_len = match version {
        518 => 96,
        517 => 92,
        516 => 84,
        _ => 80,
    };
    let mut h = Le::new();
    h.text("HEADER", NAME)
        .u32(header_len)
        .f32(machine.pixel_um.max(machine.pixel_um_y))
        .f32(s.layer_mm)
        .f32(s.exposure_s)
        .f32(s.wait_s())
        .f32(s.bottom_exposure_s)
        .f32(s.bottom_layers as f32)
        .f32(normal.lift_mm)
        .f32(normal.lift_speed)
        .f32(normal.retract_speed)
        .f32(slice.cured_ml)
        .u32(aa as u32)
        .u32(machine.res_x)
        .u32(machine.res_y)
        .f32(slice.weight_g)
        .f32(slice.cured_ml * s.price_per_liter / 1000.0)
        .bytes(&[b'$', 0, 0, 0])
        .u32(u32::from(per_layer))
        .u32(slice.seconds)
        .u32(s.transition_layers)
        .u32(0);
    if version >= 516 {
        h.u32(0);
    }
    if version >= 517 {
        h.u16(0).u16(0).u32(0);
    }
    if version >= 518 {
        h.u32(0);
    }
    debug_assert_eq!(h.0.len(), NAME + 4 + header_len as usize);
    w.write_all(&h.0)?;

    let preview_at = pos32(w)?;
    let mut p = Le::new();
    let data = rgb565_le(&slice.thumbnail, PREVIEW.0, PREVIEW.1);
    p.text("PREVIEW", NAME)
        .u32((NAME + 16) as u32 + data.len() as u32)
        .u32(PREVIEW.0)
        .bytes(&[b'x', 0, 0, 0])
        .u32(PREVIEW.1)
        .bytes(&data);
    w.write_all(&p.0)?;

    let mut color_at = 0;
    if version >= 515 {
        color_at = pos32(w)?;
        let step = 255.0 / aa as f32;
        let mut c = Le::new();
        c.u32(0).u32(16);
        for i in 0..16 {
            c.bytes(&[((i as f32 + 1.0) * step).round().min(255.0) as u8]);
        }
        c.u32(0);
        w.write_all(&c.0)?;
    }

    let layerdef_at = pos32(w)?;
    w.write_all(&vec![0u8; NAME + 8 + LAYER_DEF * n])?;

    let (mut extra_at, mut machine_at, mut software_at, mut model_at) = (0, 0, 0, 0);
    let (mut sub_at, mut preview2_at) = (0, 0);
    if version == 515 {
        extra_at = pos32(w)?;
    }
    if version >= 516 {
        extra_at = pos32(w)?;
        let mut e = Le::new();
        // Photon Workshop writes 24 here although the block is longer.
        e.text("EXTRA", NAME).u32(24);
        for global in [s.layer_move(0), s.layer_move(s.bottom_layers)] {
            e.u32(2);
            for (height, up, down) in anycubic_stages(global) {
                e.f32(height).f32(up).f32(down);
            }
        }
        w.write_all(&e.0)?;

        machine_at = pos32(w)?;
        let machine_len: u32 = if version >= 518 { 224 } else { 156 };
        let mut m = Le::new();
        m.text("MACHINE", NAME)
            .u32(machine_len)
            .text(machine.name, 96)
            .text(if planes { "pwsImg" } else { "pw0Img" }, 16)
            .u32(16)
            .u32(match version {
                518 => 15,
                517 => 7,
                _ => 1,
            })
            .f32(machine.size_x)
            .f32(machine.size_y)
            .f32(machine.size_z)
            .u32(version_for_extension(ext))
            .u32(6_506_241);
        if version >= 518 {
            m.f32(machine.pixel_um)
                .f32(machine.pixel_um_y)
                .zeros(32)
                .u32(1)
                .u32(0)
                .u16(machine.res_x.min(u16::MAX as u32) as u16)
                .u16(machine.res_y.min(u16::MAX as u32) as u16)
                .zeros(16);
        }
        debug_assert_eq!(m.0.len(), machine_len as usize);
        w.write_all(&m.0)?;

        if version >= 517 {
            software_at = pos32(w)?;
            let mut sw = Le::new();
            sw.text("Amber", 32)
                .u32(164)
                .text(crate::VERSION, 32)
                .text(std::env::consts::OS, 64)
                .text("3.3-CoreProfile", 32);
            w.write_all(&sw.0)?;

            model_at = pos32(w)?;
            let [x0, y0, x1, y1] = model_bounds(slice, machine);
            let top = slice.layers.last().map(|l| l.z_top_mm).unwrap_or(0.0);
            let mut md = Le::new();
            md.text("MODEL", NAME)
                .u32(48)
                .f32(x0)
                .f32(y0)
                .f32(0.0)
                .f32(x1)
                .f32(y1)
                .f32(top)
                .u32(0)
                .f32(0.0);
            w.write_all(&md.0)?;
        }
        if version >= 518 {
            sub_at = pos32(w)?;
            w.write_all(&vec![0u8; NAME + 4 + 8 + SUB_LAYER_DEF * n])?;
            preview2_at = pos32(w)?;
            let data = rgb565_le(&slice.thumbnail, PREVIEW2.0, PREVIEW2.1);
            let mut p2 = Le::new();
            p2.text("PREVIEW2", NAME)
                .u32((NAME + 16) as u32 + data.len() as u32)
                .u32(PREVIEW2.0)
                .u16(4293)
                .u16(0)
                .u32(PREVIEW2.1)
                .bytes(&data);
            w.write_all(&p2.0)?;
        }
    }

    let images_at = pos32(w)?;
    let pixels = slice.width as usize * slice.height as usize;
    let mut recs = Vec::with_capacity(n);
    let batch = (rayon::current_num_threads() * 4).max(8);
    for start in (0..n).step_by(batch) {
        let end = (start + batch).min(n);
        let planes_blobs: Vec<Option<Vec<u8>>> = slice.layers[start..end]
            .par_iter()
            .map(|layer| planes.then(|| bit_planes(&layer.rle, pixels, aa)))
            .collect();
        for (layer, blob) in slice.layers[start..end].iter().zip(&planes_blobs) {
            let addr = pos32(w)?;
            let data: &[u8] = blob.as_deref().unwrap_or(&layer.rle);
            w.write_all(data)?;
            let m = slice
                .written_move(layer, &s, support, TripAt::After)
                .single();
            recs.push(Rec {
                addr,
                len: data.len() as u32,
                lift: m.lift_mm,
                speed: m.lift_speed,
                exposure: layer.exposure_s,
                thickness: layer.thickness_mm,
                nonzero: layer.nonzero,
            });
        }
    }
    let end = w.stream_position()?;

    let mut table = Le::new();
    table
        .text("LAYERDEF", NAME)
        .u32(4 + (LAYER_DEF * n) as u32)
        .u32(n as u32);
    for r in &recs {
        table
            .u32(r.addr)
            .u32(r.len)
            .f32(r.lift)
            .f32(r.speed)
            .f32(r.exposure)
            .f32(r.thickness)
            .u32(r.nonzero)
            .u32(0);
    }
    w.seek(SeekFrom::Start(layerdef_at as u64))?;
    w.write_all(&table.0)?;

    if version >= 518 {
        let mut sub = Le::new();
        sub.text("SUBIMGS", NAME)
            .u32((NAME + 4 + 8 + SUB_LAYER_DEF * n) as u32)
            .u32(n as u32)
            .u32(1);
        for r in &recs {
            sub.u32(r.addr).u32(r.len).u32(r.nonzero).zeros(32);
        }
        w.seek(SeekFrom::Start(sub_at as u64))?;
        w.write_all(&sub.0)?;
    }

    let mut mark = Le::new();
    mark.text("ANYCUBIC", NAME)
        .u32(version)
        .u32(tables)
        .u32(header_at)
        .u32(software_at)
        .u32(preview_at)
        .u32(color_at)
        .u32(layerdef_at)
        .u32(extra_at);
    if version >= 516 {
        mark.u32(machine_at);
    }
    mark.u32(images_at);
    if version >= 517 {
        mark.u32(model_at);
    }
    if version >= 518 {
        mark.u32(sub_at).u32(preview2_at);
    }
    debug_assert_eq!(mark.0.len(), mark_len);
    w.seek(SeekFrom::Start(0))?;
    w.write_all(&mark.0)?;
    w.seek(SeekFrom::Start(end))?;
    Ok(())
}

fn rgb565_le(thumbnail: &thumbs::Picture, w: u32, h: u32) -> Vec<u8> {
    thumbnail
        .fit(w, h)
        .into_iter()
        .flat_map(|px| thumbs::rgb565(px).to_le_bytes())
        .collect()
}

/// The lit area in millimetres, centred on the screen as Workshop expects.
fn model_bounds(slice: &Slice, machine: Machine) -> [f32; 4] {
    let Some([x0, y0, x1, y1]) = slice.lit_bounds() else {
        return [0.0; 4];
    };
    let (px, py) = (machine.pixel_mm(), machine.pixel_mm_y());
    let (cx, cy) = (machine.size_x * 0.5, machine.size_y * 0.5);
    [
        x0 as f32 * px - cx,
        y0 as f32 * py - cy,
        (x1 + 1) as f32 * px - cx,
        (y1 + 1) as f32 * py - cy,
    ]
}

/// One 1-bit plane per AA level, each a run list of `count | lit << 7`
/// bytes. A pixel is lit in plane `a` when its gray reaches the plane's
/// threshold, so stacking the planes rebuilds the gray.
pub fn bit_planes(rle: &[u8], pixels: usize, aa: u8) -> Vec<u8> {
    let aa = aa.max(1) as u32;
    let mut out = Vec::new();
    for level in 1..=aa {
        let threshold = (255 * level / (aa + 1) + 1) as u8;
        plane_from_runs(rle_runs(rle), pixels, threshold, &mut out);
    }
    out
}

pub fn plane_from_runs(
    runs: impl Iterator<Item = (u8, usize)>,
    pixels: usize,
    threshold: u8,
    out: &mut Vec<u8>,
) {
    let mut current: Option<(bool, usize)> = None;
    let mut seen = 0usize;
    let flush = |out: &mut Vec<u8>, on: bool, mut n: usize| {
        let flag = if on { 0x80 } else { 0 };
        while n > 0 {
            let take = n.min(PLANE_RUN);
            out.push(take as u8 | flag);
            n -= take;
        }
    };
    for (gray, len) in runs {
        let len = len.min(pixels - seen);
        if len == 0 {
            if seen == pixels {
                break;
            }
            continue;
        }
        seen += len;
        let on = gray >= threshold;
        current = match current {
            Some((c, k)) if c == on => Some((c, k + len)),
            Some((c, k)) => {
                flush(out, c, k);
                Some((on, len))
            }
            None => Some((on, len)),
        };
    }
    if let Some((c, k)) = current {
        flush(out, c, k);
    }
    if seen < pixels {
        flush(out, false, pixels - seen);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ctb::tests::sample_slice;
    use crate::slice::decode_rle;

    fn rd32(b: &[u8], at: usize) -> u32 {
        u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
    }
    fn rdf(b: &[u8], at: usize) -> f32 {
        f32::from_le_bytes(b[at..at + 4].try_into().unwrap())
    }
    fn name(b: &[u8], at: usize) -> String {
        String::from_utf8_lossy(&b[at..at + NAME])
            .trim_end_matches('\0')
            .to_string()
    }

    fn machine() -> Machine {
        let mut m = Machine::photon_m3_max();
        m.res_x = 64;
        m.res_y = 40;
        m
    }

    /// Read every table the way a printer finds it, from the file mark.
    fn walk(b: &[u8], planes: bool) -> (u32, Vec<Vec<u8>>) {
        assert_eq!(name(b, 0), "ANYCUBIC");
        let version = rd32(b, 12);
        let header = rd32(b, 20) as usize;
        assert_eq!(name(b, header), "HEADER");
        let header_len = rd32(b, header + 12);
        assert_eq!(
            header_len,
            match version {
                518 => 96,
                517 => 92,
                516 => 84,
                _ => 80,
            }
        );
        let (rx, ry) = (rd32(b, header + 16 + 44), rd32(b, header + 16 + 48));
        let aa = rd32(b, header + 16 + 40);
        let preview = rd32(b, 28) as usize;
        assert_eq!(name(b, preview), "PREVIEW");
        assert_eq!(rd32(b, preview + 12) as usize, 28 + 224 * 168 * 2);
        let color = rd32(b, 32) as usize;
        if version >= 515 {
            assert_eq!(rd32(b, color + 4), 16);
        } else {
            assert_eq!(color, 0);
        }
        let layerdef = rd32(b, 36) as usize;
        assert_eq!(name(b, layerdef), "LAYERDEF");
        let count = rd32(b, layerdef + 16) as usize;
        assert_eq!(rd32(b, layerdef + 12) as usize, 4 + 32 * count);
        if version >= 516 {
            assert_eq!(name(b, rd32(b, 40) as usize), "EXTRA");
            let machine = rd32(b, 44) as usize;
            assert_eq!(name(b, machine), "MACHINE");
            assert_eq!(
                rd32(b, machine + 12),
                if version >= 518 { 224 } else { 156 }
            );
            assert!(rd32(b, machine + 148) >= version);
        }
        if version >= 517 {
            let software = rd32(b, 24) as usize;
            assert_eq!(&b[software..software + 5], b"Amber");
            assert_eq!(rd32(b, software + 32), 164);
            let model = rd32(b, 52) as usize;
            assert_eq!(name(b, model), "MODEL");
            assert!(rdf(b, model + 16) < rdf(b, model + 28), "min x below max x");
        }
        if version >= 518 {
            let sub = rd32(b, 56) as usize;
            assert_eq!(name(b, sub), "SUBIMGS");
            assert_eq!(rd32(b, sub + 16) as usize, count);
            let p2 = rd32(b, 60) as usize;
            assert_eq!(name(b, p2), "PREVIEW2");
            assert_eq!(rd32(b, p2 + 16), 330);
        }
        let mut layers = Vec::new();
        for i in 0..count {
            let at = layerdef + 20 + i * 32;
            let (addr, len) = (rd32(b, at) as usize, rd32(b, at + 4) as usize);
            let data = &b[addr..addr + len];
            if version >= 518 {
                let sub = rd32(b, 56) as usize + 24 + i * 44;
                assert_eq!(rd32(b, sub) as usize, addr);
            }
            let img = if planes {
                let mut counts = vec![0u8; (rx * ry) as usize];
                let mut k = 0;
                for _ in 0..aa {
                    let mut p = 0;
                    while p < counts.len() {
                        let byte = data[k];
                        k += 1;
                        let run = (byte & 0x7F) as usize;
                        if byte & 0x80 != 0 {
                            counts[p..p + run].iter_mut().for_each(|c| *c += 1);
                        }
                        p += run;
                    }
                }
                assert_eq!(k, data.len());
                counts
            } else {
                decode_rle(data, rx, ry).unwrap()
            };
            layers.push(img);
        }
        (version, layers)
    }

    #[test]
    fn every_version_has_its_tables_and_layers() {
        let (slice, images) = sample_slice();
        let settings = PrintSettings::default();
        for version in VERSIONS {
            let ext = match version {
                1 => "pwmx",
                515 | 516 => "pwmb",
                _ => "pm4n",
            };
            let b = encode_photon(&slice, machine(), &settings, version, ext).unwrap();
            let (v, layers) = walk(&b, false);
            assert_eq!(v, version);
            assert_eq!(layers, images, "v{version}");
        }
    }

    #[test]
    fn stages_go_in_extra_and_one_lift_in_each_layer() {
        let (mut slice, _) = sample_slice();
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
            ..PrintSettings::default()
        };
        slice.apply_moves(&s);
        slice.apply_exposures(&s);
        let b = encode_photon(&slice, machine(), &s, 516, "pwmb").unwrap();
        let extra = rd32(&b, 40) as usize;
        let f = |k: usize| rdf(&b, extra + 20 + 4 * k);
        assert_eq!(rd32(&b, extra + 16), 2, "two bottom stages");
        // Bottom: the peel, then the rest; down retraces them.
        assert_eq!(
            (0..6).map(f).collect::<Vec<_>>(),
            [1.5, 0.25, 2.0, 6.5, 2.0, 2.0]
        );
        assert_eq!(rd32(&b, extra + 44), 2);
        assert_eq!(
            (7..13).map(f).collect::<Vec<_>>(),
            [2.0, 0.5, 1.0, 5.0, 4.0, 5.0]
        );
        // The header and layers keep one lift: all of it, at the slow speed.
        let header = rd32(&b, 20) as usize + 16;
        assert_eq!(
            (
                rdf(&b, header + 24),
                rdf(&b, header + 28),
                rdf(&b, header + 32)
            ),
            (7.0, 0.5, 1.0)
        );
        assert_eq!(rd32(&b, header + 64), 0, "layers follow the header");
        let layerdef = rd32(&b, 36) as usize;
        let lift = |b: &[u8], i: usize| {
            let at = layerdef + 20 + i * 32;
            (rdf(b, at + 8), rdf(b, at + 12))
        };
        assert_eq!(lift(&b, 0), (8.0, 0.25));
        assert_eq!(lift(&b, 2), (7.0, 0.5));
        // One stage with dynamic lift: each layer its own, and marked so.
        s.set_two_stage(false);
        s.dynamic_lift = true;
        s.small_lift_mm = 3.0;
        s.small_lift_speed = 2.0;
        slice.layers[1].coverage = 10.0;
        slice.layers[2].coverage = 40.0;
        slice.apply_moves(&s);
        let b = encode_photon(&slice, machine(), &s, 516, "pwmb").unwrap();
        assert_eq!(rd32(&b, header + 64), 1);
        assert_eq!(lift(&b, 2), (7.0, 0.5));
        assert_eq!(lift(&b, 1), (4.0, 1.625));
    }

    #[test]
    fn pws_planes_count_up_to_the_gray() {
        let (slice, images) = sample_slice();
        let settings = PrintSettings {
            anti_alias: 4,
            ..PrintSettings::default()
        };
        let b = encode_photon(&slice, machine(), &settings, 1, "pws").unwrap();
        let (_, layers) = walk(&b, true);
        for (counts, img) in layers.iter().zip(&images) {
            for (c, g) in counts.iter().zip(img) {
                let expect = (1..=4u32)
                    .filter(|&a| *g >= (255 * a / 5 + 1) as u8)
                    .count() as u8;
                assert_eq!(*c, expect);
            }
        }
    }

    #[test]
    fn suffixes_pick_the_newest_version_they_accept() {
        assert_eq!(version_for_extension("pws"), 1);
        assert_eq!(version_for_extension("pm3m"), 516);
        assert_eq!(version_for_extension("pm3n"), 517);
        assert_eq!(version_for_extension("pm5s"), 518);
        assert_eq!(version_for_extension("pm4n"), 518);
        assert_eq!(fit_version("pws", 516), 1);
        assert_eq!(fit_version("pwmb", 516), 516);
        assert_eq!(fit_version("pm5s", 516), 518);
    }

    #[test]
    fn m3_max_header_matches_the_printer() {
        let (slice, _) = sample_slice();
        let m = Machine::photon_m3_max();
        let b = encode_photon(&slice, m, &PrintSettings::default(), 516, "pm3m").unwrap();
        assert_eq!(rd32(&b, 20), 52);
        assert_eq!(rdf(&b, 68), 46.0, "pixel size");
        assert_eq!(rd32(&b, 68 + 44), 6480);
        assert_eq!(rd32(&b, 68 + 48), 3600);
    }
}
