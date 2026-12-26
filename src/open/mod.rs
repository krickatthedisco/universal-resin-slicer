//! Open a print file: the layers, settings and printer of a file that Amber
//! or another slicer wrote, to look through, change and save again in any
//! format Amber writes.
//!
//! Each reader undoes its writer (the writer modules describe the layouts)
//! and also takes the fields other slicers fill in differently. Layers come
//! back as the slice's own 4-bit runs, so an opened file goes through every
//! writer like a fresh slice. Gray finer than sixteen steps is rounded to the
//! nearest of the sixteen, finer than any printer's anti-aliasing shows.

mod anet;
mod anycubic;
mod chitu;
mod creality;
mod cws;
mod elegoo;
mod lgs;
mod nanodlp;
mod osf;
mod phz;
mod qdt;
mod script;
mod svgx;
mod zcode;
mod zips;

use crate::catalog;
use crate::printer::{Machine, Move, PrintFormat, PrintSettings};
use crate::slice::{Layer, Slice, TripAt, rle_runs};
use crate::thumbs::Picture;
use anyhow::{Context, Result, bail, ensure};
use rayon::prelude::*;
use std::path::Path;

/// What a print file holds.
pub struct PrintFile {
    pub format: PrintFormat,
    /// The container and its version as people know it: "CTB v4".
    pub kind: String,
    /// The suffix the file was opened with, lower case.
    pub extension: String,
    /// The printer the file names, if it names one.
    pub printer: String,
    /// Screen width and depth and the build height in millimetres; zero
    /// where the file does not say.
    pub size_mm: [f32; 3],
    /// Container version: CTB 1 to 5, Photon Workshop 1 or 515 to 518,
    /// CXDLP 2 to 4. Zero for formats without one.
    pub version: u32,
    /// The bottom, normal, exposure, lift and rest settings the file keeps
    /// for the whole print.
    pub settings: PrintSettings,
    /// Every layer as the file has it, and the file's own picture.
    pub slice: Slice,
}

/// The suffixes Amber opens as print files.
pub fn extensions() -> Vec<&'static str> {
    let mut list = vec![
        "ctb", "cbddlp", "photon", "gktwo", "goo", "prz", "cxdlp", "cxdlpv4", "sl1", "sl1s", "zip",
        "jxs", "cws", "phz", "fdg", "nanodlp", "osf", "zcodex", "zcode", "qdt", "svgx",
    ];
    for ext in crate::photon::EXTENSIONS
        .iter()
        .chain(&crate::anycubic_zip::EXTENSIONS)
        .chain(&crate::lgs::EXTENSIONS)
        .chain(&crate::anet::EXTENSIONS)
    {
        if !list.contains(ext) {
            list.push(ext);
        }
    }
    list
}

/// True for a file Amber opens as a print file, by its suffix.
pub fn can_open(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| extensions().contains(&e.to_ascii_lowercase().as_str()))
}

pub fn open(path: &Path) -> Result<PrintFile> {
    let data = std::fs::read(path).with_context(|| format!("could not read {}", path.display()))?;
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    open_bytes(&data, &ext).with_context(|| format!("could not open {}", path.display()))
}

/// Read a print file from memory. The container is told by its first bytes;
/// the suffix only settles what the bytes leave open.
pub fn open_bytes(data: &[u8], ext: &str) -> Result<PrintFile> {
    read_bytes(data, ext).map_err(|err| match crate::formats::format_from_extension(ext) {
        Some(format) if !READS.contains(&format) => {
            let names: Vec<&str> = READS.iter().map(|f| f.label()).collect();
            anyhow::anyhow!(
                "Cannot open .{ext} files yet, only save them · opens {}",
                names.join(", ")
            )
        }
        _ => err,
    })
}

/// The containers [`open`] reads.
pub const READS: &[PrintFormat] = &[
    PrintFormat::Ctb,
    PrintFormat::CtbEncrypted,
    PrintFormat::Cbddlp,
    PrintFormat::Goo,
    PrintFormat::Photon,
    PrintFormat::AnycubicZip,
    PrintFormat::Cxdlp,
    PrintFormat::CxdlpV4,
    PrintFormat::Sl1,
    PrintFormat::ChituZip,
    PrintFormat::KlipperZip,
    PrintFormat::Jxs,
    PrintFormat::Cws,
    PrintFormat::Phz,
    PrintFormat::Fdg,
    PrintFormat::Lgs,
    PrintFormat::NanoDlp,
    PrintFormat::Osf,
    PrintFormat::Anet,
    PrintFormat::Zcodex,
    PrintFormat::Zcode,
    PrintFormat::Qdt,
    PrintFormat::Svgx,
];

fn read_bytes(data: &[u8], ext: &str) -> Result<PrintFile> {
    let parts = if data.starts_with(b"PK\x03\x04") {
        zips::read(data, ext)?
    } else if chitu::recognizes(data) {
        chitu::read(data, ext)?
    } else if elegoo::recognizes(data) {
        elegoo::read(data)?
    } else if anycubic::recognizes(data) {
        anycubic::read(data, ext)?
    } else if creality::recognizes(data) {
        creality::read(data)?
    } else if phz::recognizes(data) {
        phz::read(data)?
    } else if lgs::recognizes(data) {
        lgs::read(data)?
    } else if osf::recognizes(data, ext) {
        osf::read(data)?
    } else if anet::recognizes(data, ext) {
        anet::read(data, ext)?
    } else if qdt::recognizes(data) {
        qdt::read(data)?
    } else if svgx::recognizes(data) {
        svgx::read(data)?
    } else {
        bail!("this is not a print file Amber knows (.{ext})");
    };
    finish(parts, ext)
}

/// No screen has more pixels than this: well over twice the largest there
/// is, and still few enough to draw a layer in memory.
const MOST_PIXELS: u64 = 1 << 28;

/// Refuses a screen size no printer has, before any memory is set aside
/// for its layers.
pub(super) fn check_size(width: u32, height: u32) -> Result<()> {
    ensure!(
        width > 0
            && height > 0
            && width <= 1 << 16
            && height <= 1 << 16
            && u64::from(width) * u64::from(height) <= MOST_PIXELS,
        "the file gives a {width}×{height} screen"
    );
    Ok(())
}

/// A file's fields at fixed places, each checked against its end.
#[derive(Clone, Copy)]
pub(crate) struct Bytes<'a>(pub &'a [u8]);

impl<'a> Bytes<'a> {
    pub fn get(&self, at: usize, len: usize) -> Result<&'a [u8]> {
        at.checked_add(len)
            .and_then(|end| self.0.get(at..end))
            .with_context(|| {
                format!(
                    "the file ends at byte {} before {} bytes at {at}",
                    self.0.len(),
                    len
                )
            })
    }
    fn array<const N: usize>(&self, at: usize) -> Result<[u8; N]> {
        Ok(self.get(at, N)?.try_into().expect("N bytes"))
    }
    pub fn u8(&self, at: usize) -> Result<u8> {
        Ok(self.get(at, 1)?[0])
    }
    pub fn u16(&self, at: usize) -> Result<u16> {
        Ok(u16::from_le_bytes(self.array(at)?))
    }
    pub fn u32(&self, at: usize) -> Result<u32> {
        Ok(u32::from_le_bytes(self.array(at)?))
    }
    pub fn f32(&self, at: usize) -> Result<f32> {
        Ok(finite(f32::from_le_bytes(self.array(at)?)))
    }
    pub fn u16be(&self, at: usize) -> Result<u16> {
        Ok(u16::from_be_bytes(self.array(at)?))
    }
    pub fn u32be(&self, at: usize) -> Result<u32> {
        Ok(u32::from_be_bytes(self.array(at)?))
    }
    pub fn f32be(&self, at: usize) -> Result<f32> {
        Ok(finite(f32::from_be_bytes(self.array(at)?)))
    }
    /// Text in a fixed field, up to its first NUL.
    pub fn text(&self, at: usize, len: usize) -> Result<String> {
        Ok(text(self.get(at, len)?))
    }
}

/// A float a file left unset or garbled reads as zero.
fn finite(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}

/// Bytes up to the first NUL as text, trimmed.
pub(crate) fn text(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).trim().to_string()
}

/// One layer's pixels in the slice's own runs, and what they light.
pub(crate) struct Pixels {
    pub rle: Vec<u8>,
    pub nonzero: u32,
    /// Lit pixels, each counted by its gray.
    pub coverage: f64,
    /// False when the file's runs covered more or fewer pixels than the
    /// screen has; the layer is cut or filled with black to fit.
    pub fits: bool,
}

/// Packs pixels as a file hands them over, run by run, into 4-bit runs.
pub(crate) struct Runs {
    out: Vec<u8>,
    code: u8,
    len: usize,
    seen: usize,
    total: usize,
    over: bool,
    nonzero: u32,
    coverage: f64,
}

impl Runs {
    pub fn new(total: usize) -> Self {
        Self {
            out: Vec::new(),
            code: 0,
            len: 0,
            seen: 0,
            total,
            over: false,
            nonzero: 0,
            coverage: 0.0,
        }
    }

    /// `len` pixels of `gray`.
    pub fn push(&mut self, gray: u8, len: usize) {
        let room = self.total - self.seen;
        if len > room {
            self.over = true;
        }
        let len = len.min(room);
        if len == 0 {
            return;
        }
        self.seen += len;
        if gray > 0 {
            self.nonzero += len as u32;
            self.coverage += gray as f64 / 255.0 * len as f64;
        }
        let code = ((gray as u32 * 15 + 127) / 255) as u8;
        if code == self.code {
            self.len += len;
        } else {
            push_pw0(&mut self.out, self.code, self.len);
            self.code = code;
            self.len = len;
        }
    }

    /// Every pixel of a row-major image.
    pub fn push_image(&mut self, pixels: &[u8]) {
        let mut i = 0;
        while i < pixels.len() {
            let v = pixels[i];
            let mut j = i + 1;
            while j < pixels.len() && pixels[j] == v {
                j += 1;
            }
            self.push(v, j - i);
            i = j;
        }
    }

    pub fn finish(mut self) -> Pixels {
        let fits = !self.over && self.seen == self.total;
        let rest = self.total - self.seen;
        self.push(0, rest);
        push_pw0(&mut self.out, self.code, self.len);
        Pixels {
            rle: self.out,
            nonzero: self.nonzero,
            coverage: self.coverage,
            fits,
        }
    }
}

/// Black and white runs reach 4095 pixels in two bytes; gray ones 15 in one.
fn push_pw0(out: &mut Vec<u8>, code: u8, mut len: usize) {
    while len > 0 {
        if code == 0 || code == 15 {
            let take = len.min(0xFFF);
            let packed = take as u16 | (code as u16) << 12;
            out.extend_from_slice(&packed.to_be_bytes());
            len -= take;
        } else {
            let take = len.min(0xF);
            out.push(take as u8 | code << 4);
            len -= take;
        }
    }
}

/// A layer's height and timing as a file keeps them.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Step {
    /// Top of the layer above the plate; zero when the file only counts
    /// layers.
    pub z_top_mm: f32,
    pub exposure_s: f32,
    pub motion: Move,
}

/// Everything a reader takes out of a file, before the common finish.
pub(crate) struct Parts {
    pub format: PrintFormat,
    pub kind: String,
    pub printer: String,
    pub size_mm: [f32; 3],
    pub version: u32,
    pub settings: PrintSettings,
    pub width: u32,
    pub height: u32,
    pub steps: Vec<Step>,
    pub pixels: Vec<Pixels>,
    pub preview: Option<Picture>,
}

/// The steps a file without its own per-layer values gets from its
/// settings, with the layer tops `z` when it keeps them.
pub(crate) fn steps_from_settings(s: &PrintSettings, count: usize) -> Vec<Step> {
    (0..count as u32)
        .map(|i| Step {
            z_top_mm: 0.0,
            exposure_s: s.layer_exposure(i),
            motion: s.layer_move(i),
        })
        .collect()
}

/// The bottom, transition and normal times of a file that keeps only each
/// layer's own: the first layer's time for the bottom layers, as many as
/// share it; the time most later layers have for the rest; and the layers
/// between, whose times step from one to the other, as transition layers.
pub(crate) fn times_from_steps(s: &mut PrintSettings, steps: &[Step]) {
    let Some(first) = steps.first() else {
        return;
    };
    let ms = |t: f32| (t * 1000.0).round() as i64;
    let bottom = ms(first.exposure_s);
    let n = steps
        .iter()
        .take_while(|st| ms(st.exposure_s) == bottom)
        .count();
    s.bottom_exposure_s = first.exposure_s;
    s.transition_layers = 0;
    if n == steps.len() {
        s.exposure_s = first.exposure_s;
        return;
    }
    let mut counts: std::collections::HashMap<i64, usize> = Default::default();
    for st in &steps[n..] {
        *counts.entry(ms(st.exposure_s)).or_default() += 1;
    }
    let normal = counts
        .into_iter()
        .max_by_key(|&(t, count)| (count, std::cmp::Reverse(t)))
        .map_or(bottom, |(t, _)| t);
    s.exposure_s = normal as f32 / 1000.0;
    s.bottom_layers = n as u32;
    let (lo, hi) = (bottom.min(normal), bottom.max(normal));
    s.transition_layers = steps[n..]
        .iter()
        .take_while(|st| (lo + 1..hi).contains(&ms(st.exposure_s)))
        .count() as u32;
}

/// Decode every layer in parallel, in order.
pub(crate) fn decode_all<T: Sync>(
    sources: &[T],
    decode: impl Fn(usize, &T) -> Result<Pixels> + Sync,
) -> Result<Vec<Pixels>> {
    sources
        .par_iter()
        .enumerate()
        .map(|(i, source)| decode(i, source).with_context(|| format!("layer {}", i + 1)))
        .collect()
}

fn finish(parts: Parts, extension: &str) -> Result<PrintFile> {
    let Parts {
        format,
        kind,
        printer,
        mut size_mm,
        version,
        settings,
        width,
        height,
        steps,
        pixels,
        preview,
    } = parts;
    if steps.is_empty() {
        bail!("the file holds no layers");
    }
    if steps.len() != pixels.len() {
        bail!(
            "the file lists {} layers but holds {} images",
            steps.len(),
            pixels.len()
        );
    }
    if width == 0 || height == 0 {
        bail!("the file gives no screen resolution");
    }
    // Missing sizes come from a catalog printer with the same screen, or
    // 50 µm pixels.
    if size_mm[0] <= 0.0 || size_mm[1] <= 0.0 {
        let twin = catalog::all()
            .into_iter()
            .find(|p| p.res_x == width && p.res_y == height);
        size_mm[0] = twin.map_or(width as f32 * 0.05, |p| p.size_x);
        size_mm[1] = twin.map_or(height as f32 * 0.05, |p| p.size_y);
        if size_mm[2] <= 0.0 {
            size_mm[2] = twin.map_or(200.0, |p| p.size_z);
        }
    }
    let pixel_mm2 = (size_mm[0] / width as f32) as f64 * (size_mm[1] / height as f32) as f64;
    let layer_mm = if settings.layer_mm > 0.0 {
        settings.layer_mm
    } else {
        0.05
    };
    // Tops that never rise are not tops: count layers instead. A top the
    // same as the one before is another step of that layer, cured in parts
    // for models with their own exposure.
    let rising = steps.windows(2).all(|w| w[1].z_top_mm >= w[0].z_top_mm)
        && steps[0].z_top_mm > 0.0
        && (steps.len() < 2 || steps[steps.len() - 1].z_top_mm > steps[0].z_top_mm);
    let mut layers = Vec::with_capacity(steps.len());
    let mut below = 0.0f32;
    let mut misfits = 0usize;
    for (i, (step, px)) in steps.into_iter().zip(pixels).enumerate() {
        let top = if rising {
            step.z_top_mm
        } else {
            layer_mm * (i + 1) as f32
        };
        misfits += usize::from(!px.fits);
        let thickness_mm = if top > below {
            top - below
        } else if rising && i > 0 {
            0.0
        } else {
            layer_mm
        };
        layers.push(Layer {
            index: i as u32,
            z_top_mm: top,
            thickness_mm,
            exposure_s: if step.exposure_s > 0.0 {
                step.exposure_s
            } else {
                settings.exposure_at(i as u32, thickness_mm)
            },
            motion: step.motion.canonical(),
            rle: px.rle,
            nonzero: px.nonzero,
            coverage: px.coverage,
            islands: Vec::new(),
            seals_cavity_px: 0,
        });
        below = top;
    }
    let mut warnings = Vec::new();
    if misfits > 0 {
        warnings.push(format!(
            "{misfits} layers did not match the {width}×{height} screen · cut or padded with black to fit"
        ));
    }
    let cured_ml = layers
        .iter()
        .map(|l| l.coverage * pixel_mm2 * l.thickness_mm as f64)
        .sum::<f64>() as f32
        / 1000.0;
    let thumbnail = preview.unwrap_or_else(|| footprint(&layers, width, height));
    let mut slice = Slice {
        width,
        height,
        layers,
        cured_ml,
        weight_g: cured_ml * settings.density_g_ml,
        seconds: 0,
        warnings,
        thumbnail,
        cavity_ml: 0.0,
        sealed_layers: 0,
        cups: Vec::new(),
    };
    slice.seconds = estimate_seconds(&slice, &settings);
    let mut settings = settings;
    if slice.heights_vary() {
        note_variable_layers(&slice, &mut settings);
    }
    Ok(PrintFile {
        format,
        kind,
        extension: extension.to_string(),
        printer,
        size_mm,
        version,
        settings,
        slice,
    })
}

/// Settings for a print whose layers are not all one thickness: variable
/// layers over the range it holds, and the cure depth its own times follow
/// when they grow with thickness, so new times keep that curve.
fn note_variable_layers(slice: &Slice, s: &mut PrintSettings) {
    let (thin, thick) = slice.thickness_range();
    s.variable_layers = true;
    s.min_layer_mm = thin;
    s.max_layer_mm = thick;
    let first = s.bottom_layers + s.transition_layers;
    let mut depths: Vec<f32> = slice
        .layers
        .iter()
        .filter(|l| l.index >= first && s.exposure_s > 0.0 && l.exposure_s > 0.0)
        .filter_map(|l| {
            let d = l.thickness_mm - s.layer_mm;
            let fold = (l.exposure_s / s.exposure_s).ln();
            // Only layers clearly off the layer height, timed the way their
            // thickness says.
            (d.abs() > 0.002 && fold.abs() > 1e-3 && d.signum() == fold.signum()).then(|| d / fold)
        })
        .collect();
    if depths.is_empty() {
        return;
    }
    depths.sort_by(f32::total_cmp);
    s.cure_depth_mm = depths[depths.len() / 2].clamp(0.03, 1.0);
}

/// Exposure, waits and every layer's own trip, as the slicer counts them.
pub fn estimate_seconds(slice: &Slice, s: &PrintSettings) -> u32 {
    slice
        .layers
        .iter()
        .map(|l| l.exposure_s + s.wait_s() + slice.trip_at(l, TripAt::After).seconds())
        .sum::<f32>()
        .round() as u32
}

/// A top view of the print for a file without a picture: every screen
/// cell the print lights, brighter where more layers light it.
fn footprint(layers: &[Layer], width: u32, height: u32) -> Picture {
    const SIDE: f32 = 320.0;
    let scale = (width.max(height) as f32 / SIDE).max(1.0);
    let gw = ((width as f32 / scale).ceil() as usize).max(1);
    let gh = ((height as f32 / scale).ceil() as usize).max(1);
    let w = width as usize;
    let cell = |x: usize| ((x as f32 / scale) as usize).min(gw - 1);
    let counts = layers
        .par_iter()
        .fold(
            || vec![0u32; gw * gh],
            |mut acc, layer| {
                let mut lit = vec![false; gw * gh];
                let mut p = 0usize;
                for (gray, len) in rle_runs(&layer.rle) {
                    if gray > 0 {
                        let end = p + len;
                        let mut q = p;
                        while q < end {
                            let y = q / w;
                            let row_end = ((y + 1) * w).min(end);
                            let gy = ((y as f32 / scale) as usize).min(gh - 1);
                            for gx in cell(q - y * w)..=cell(row_end - 1 - y * w) {
                                lit[gy * gw + gx] = true;
                            }
                            q = row_end;
                        }
                    }
                    p += len;
                }
                for (a, &l) in acc.iter_mut().zip(&lit) {
                    *a += u32::from(l);
                }
                acc
            },
        )
        .reduce(
            || vec![0u32; gw * gh],
            |mut a, b| {
                for (x, y) in a.iter_mut().zip(b) {
                    *x += y;
                }
                a
            },
        );
    let most = counts.iter().copied().max().unwrap_or(0).max(1) as f32;
    let rgba = counts
        .iter()
        .map(|&c| {
            if c == 0 {
                [0, 0, 0, 0]
            } else {
                let t = 0.45 + 0.55 * (c as f32 / most);
                [(238.0 * t) as u8, (156.0 * t) as u8, (44.0 * t) as u8, 255]
            }
        })
        .collect();
    Picture {
        width: gw as u32,
        height: gh as u32,
        rgba,
    }
}

/// 5-6-5 color widened to eight bits a channel.
pub(crate) fn rgb565(v: u16) -> [u8; 4] {
    let (r, g, b) = ((v >> 11) & 0x1F, (v >> 5) & 0x3F, v & 0x1F);
    [
        ((r << 3) | (r >> 2)) as u8,
        ((g << 2) | (g >> 4)) as u8,
        ((b << 3) | (b >> 2)) as u8,
        255,
    ]
}

/// A picture of `width`×`height` 5-6-5 words, row by row; none when the
/// words fall short or the size is empty.
pub(crate) fn picture_565(words: &[u16], width: u32, height: u32) -> Option<Picture> {
    let n = width as usize * height as usize;
    if n == 0 || words.len() < n {
        return None;
    }
    Some(Picture {
        width,
        height,
        rgba: words[..n].iter().map(|&v| rgb565(v)).collect(),
    })
}

/// A PNG or other picture file as a picture.
pub(crate) fn picture_file(bytes: &[u8]) -> Option<Picture> {
    let img = image::load_from_memory(bytes).ok()?.to_rgba8();
    let (width, height) = img.dimensions();
    if width == 0 || height == 0 {
        return None;
    }
    Some(Picture {
        width,
        height,
        rgba: img.pixels().map(|p| p.0).collect(),
    })
}

/// Anti-aliasing as a file states it, as the nearest level Amber offers.
pub(crate) fn anti_alias(level: u32) -> u8 {
    match level {
        0 | 1 => 1,
        2 | 3 => 2,
        4..=6 => 4,
        _ => 8,
    }
}

/// Settings to fill from a file: the defaults, with the trips set by the
/// reader and nothing the slicer alone uses switched on.
pub(crate) fn base_settings() -> PrintSettings {
    PrintSettings {
        resin: String::new(),
        transition_layers: 0,
        rest_before_s: 0.0,
        rest_after_lift_s: 0.0,
        dynamic_lift: false,
        ..PrintSettings::default()
    }
}

/// The printer to save an opened file for: the catalog printer with the
/// file's screen whose name the file carries, else one with that screen
/// that reads the same format, else a printer made from the file itself.
pub fn machine_for(file: &PrintFile) -> Machine {
    let (w, h) = (file.slice.width, file.slice.height);
    let wanted = words(&file.printer);
    let code = file.printer.trim().to_ascii_uppercase();
    let mut best: Option<(i64, Machine)> = None;
    for profile in catalog::all() {
        if profile.res_x != w || profile.res_y != h {
            continue;
        }
        let machine = Machine::from_profile(profile);
        let mut score = 0i64;
        let have = words(profile.name);
        if !wanted.is_empty() && !have.is_empty() {
            let hits = have.iter().filter(|t| wanted.contains(t)).count();
            if hits == have.len() {
                // Every word of the catalog name is in the file's: the
                // longest such name is the closest.
                score += 1000 + 10 * hits as i64;
            } else {
                score += 10 * hits as i64 - 5 * (have.len() - hits) as i64;
            }
        }
        if matches!(file.format, PrintFormat::Cxdlp | PrintFormat::CxdlpV4)
            && crate::cxdlp::model_code(profile.name) == code
        {
            score += 2000;
        }
        if machine.default_format() == file.format {
            score += 50;
        }
        if machine.format_extension(file.format) == file.extension {
            score += 20;
        }
        if (profile.size_x - file.size_mm[0]).abs() < 0.5
            && (profile.size_y - file.size_mm[1]).abs() < 0.5
        {
            score += 5;
        }
        if best.as_ref().is_none_or(|(s, _)| score > *s) {
            best = Some((score, machine));
        }
    }
    let mut machine = match best {
        Some((_, machine)) => machine,
        None => own_machine(file),
    };
    // Keep the container version the file has, which its printer took.
    match file.format {
        PrintFormat::Ctb | PrintFormat::CtbEncrypted | PrintFormat::Cbddlp if file.version > 0 => {
            machine.ctb_version = file.version;
        }
        PrintFormat::Photon if file.version > 0 => {
            machine.photon_version = crate::photon::fit_version(&file.extension, file.version);
        }
        PrintFormat::Cxdlp if (2..=3).contains(&file.version) => {
            machine.cxdlp_version = file.version;
        }
        _ => {}
    }
    machine
}

/// Lower-case words of letters and digits.
fn words(name: &str) -> Vec<String> {
    name.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| w.to_ascii_lowercase())
        .collect()
}

/// True when `a` and `b` give one of the first `layers` layers another
/// exposure time, or another for a layer thicker or thinner than the rest.
pub fn times_differ(a: &PrintSettings, b: &PrintSettings, layers: usize) -> bool {
    (a.cure_depth_mm - b.cure_depth_mm).abs() > 1e-6
        || (0..layers as u32).any(|i| (a.layer_exposure(i) - b.layer_exposure(i)).abs() > 1e-4)
}

/// True when `a` and `b` give one of the first `layers` layers another trip.
pub fn trips_differ(a: &PrintSettings, b: &PrintSettings, layers: usize) -> bool {
    a.dynamic_lift != b.dynamic_lift
        || (a.dynamic_lift
            && (a.small_lift_mm != b.small_lift_mm || a.small_lift_speed != b.small_lift_speed))
        || (0..layers as u32).any(|i| a.layer_move(i) != b.layer_move(i))
}

/// True when layers drawn for `from` light the same plate spots on `to`:
/// the same pixels, the same size, turned and mirrored alike.
pub fn same_screen(from: Machine, to: Machine) -> bool {
    let near = |a: f32, b: f32| (a - b).abs() <= 0.005 * a.abs().max(b.abs());
    from.res_x == to.res_x
        && from.res_y == to.res_y
        && near(from.pixel_mm(), to.pixel_mm())
        && near(from.pixel_mm_y(), to.pixel_mm_y())
        && crate::slice::plate_axis_flips(from) == crate::slice::plate_axis_flips(to)
}

/// The print redrawn for another printer's screen. Each new pixel takes the
/// share of it that the old layer lights, found through plate millimetres
/// with the two screens' centres together, so the print keeps its size and
/// place and turns with the new printer's mirroring. What falls beyond the
/// new screen is cut off, with a warning.
pub fn refit(slice: &Slice, from: Machine, to: Machine) -> Slice {
    use crate::slice::{from_px, to_px};
    if same_screen(from, to) && slice.width == to.res_x && slice.height == to.res_y {
        return slice.clone();
    }
    let (sw, sh) = (slice.width as usize, slice.height as usize);
    let (tw, th) = (to.res_x as usize, to.res_y as usize);
    let centre = |m: Machine| {
        [
            m.res_x as f32 * m.pixel_mm() * 0.5,
            m.res_y as f32 * m.pixel_mm_y() * 0.5,
        ]
    };
    let (cf, ct) = (centre(from), centre(to));
    // Turning and mirroring keep the axes apart, so each new column falls
    // on old columns alone and each new row on old rows.
    let old = |x: f32, y: f32| {
        let [mx, my] = from_px(x, y, to);
        to_px([mx - ct[0] + cf[0], my - ct[1] + cf[1]], from)
    };
    let columns = Taps::new(tw, sw, |x| old(x, 0.0)[0]);
    let rows = Taps::new(th, sh, |y| old(0.0, y)[1]);
    let pixel_mm2 = to.pixel_mm() as f64 * to.pixel_mm_y() as f64;
    let results: Vec<(Layer, bool)> = slice
        .layers
        .par_iter()
        .map(|layer| {
            let (px, cut) = refit_layer(&layer.rle, sw, sh, tw, th, &columns, &rows);
            let layer = Layer {
                rle: px.rle,
                nonzero: px.nonzero,
                coverage: px.coverage,
                islands: Vec::new(),
                seals_cavity_px: 0,
                ..*layer
            };
            (layer, cut)
        })
        .collect();
    let cut = results.iter().any(|(_, cut)| *cut);
    let layers: Vec<Layer> = results.into_iter().map(|(layer, _)| layer).collect();
    let cured_ml = layers
        .iter()
        .map(|l| l.coverage * pixel_mm2 * l.thickness_mm as f64)
        .sum::<f64>() as f32
        / 1000.0;
    let mut warnings = slice.warnings.clone();
    if cut {
        warnings.push(format!(
            "Part of the print is beyond the screen of {} · cut off",
            to.name
        ));
    }
    Slice {
        width: to.res_x,
        height: to.res_y,
        weight_g: if slice.cured_ml > 0.0 {
            slice.weight_g * cured_ml / slice.cured_ml
        } else {
            0.0
        },
        cured_ml,
        layers,
        warnings,
        seconds: slice.seconds,
        thumbnail: slice.thumbnail.clone(),
        cavity_ml: slice.cavity_ml,
        sealed_layers: slice.sealed_layers,
        cups: slice.cups.clone(),
    }
}

/// Along one axis, the old pixels each new pixel covers and their shares.
struct Taps {
    /// New pixel i's taps are `list[spans[i].0..spans[i].1]`.
    spans: Vec<(u32, u32)>,
    list: Vec<(u32, f32)>,
    /// True for a new pixel that reaches past the old screen's edge.
    beyond: Vec<bool>,
}

impl Taps {
    /// `old(x)` is where position `x` of the new axis, in its pixels, falls
    /// on the old one. A new pixel as big as an old one or bigger averages
    /// the old pixels it covers; a smaller one blends the two nearest.
    fn new(new_len: usize, old_len: usize, old: impl Fn(f32) -> f32) -> Self {
        let scale = (old(1.0) - old(0.0)).abs();
        let mut taps = Taps {
            spans: Vec::with_capacity(new_len),
            list: Vec::with_capacity(new_len * 3),
            beyond: Vec::with_capacity(new_len),
        };
        let n = old_len as f32;
        for i in 0..new_len {
            let start = taps.list.len() as u32;
            let (a, b) = (old(i as f32), old(i as f32 + 1.0));
            let (lo, hi) = (a.min(b), a.max(b));
            taps.beyond.push(lo < -0.01 || hi > n + 0.01);
            if scale >= 1.0 {
                let span = hi - lo;
                let first = lo.floor().max(0.0) as usize;
                let last = (hi.ceil().max(0.0) as usize).min(old_len);
                for k in first..last {
                    let share = (hi.min(k as f32 + 1.0) - lo.max(k as f32)) / span;
                    if share > 1e-6 {
                        taps.list.push((k as u32, share));
                    }
                }
            } else {
                let centre = old(i as f32 + 0.5) - 0.5;
                let k = centre.floor();
                let f = centre - k;
                for (k, share) in [(k, 1.0 - f), (k + 1.0, f)] {
                    if share > 1e-6 && k >= 0.0 && k < n {
                        taps.list.push((k as u32, share));
                    }
                }
            }
            taps.spans.push((start, taps.list.len() as u32));
        }
        taps
    }

    fn of(&self, i: usize) -> &[(u32, f32)] {
        let (a, b) = self.spans[i];
        &self.list[a as usize..b as usize]
    }

    /// The new pixels whose taps reach old pixels `lo..=hi`, as a range.
    fn reaching(&self, lo: usize, hi: usize) -> Option<(usize, usize)> {
        let touches = |i: usize| {
            self.of(i)
                .iter()
                .any(|&(k, _)| (lo..=hi).contains(&(k as usize)))
        };
        let first = (0..self.spans.len()).find(|&i| touches(i))?;
        let last = (first..self.spans.len()).rev().find(|&i| touches(i))?;
        Some((first, last + 1))
    }
}

/// Where each row of a layer's runs begins: the byte of the run it begins
/// in, and how many of that run's pixels lie before it.
fn row_starts(rle: &[u8], width: usize, height: usize) -> Vec<(usize, usize)> {
    let mut starts = Vec::with_capacity(height);
    let (mut i, mut p) = (0usize, 0usize);
    while starts.len() < height {
        let Some((_, len, size)) = run_at(rle, i) else {
            break;
        };
        while starts.len() < height && starts.len() * width < p + len {
            starts.push((i, starts.len() * width - p));
        }
        p += len;
        i += size;
    }
    starts.resize(height, (rle.len(), 0));
    starts
}

/// The run at byte `i`: its gray, length and size in bytes.
fn run_at(rle: &[u8], i: usize) -> Option<(u8, usize, usize)> {
    let b = *rle.get(i)?;
    let (code, low) = (b >> 4, (b & 0x0f) as usize);
    if code == 0 || code == 0x0f {
        let next = *rle.get(i + 1)? as usize;
        Some((if code == 0 { 0 } else { 255 }, (low << 8) | next, 2))
    } else {
        Some((code << 4 | code, low, 1))
    }
}

/// One layer's runs redrawn on the new screen; true when some of it lit
/// pixels that fall beyond the new screen.
fn refit_layer(
    rle: &[u8],
    sw: usize,
    sh: usize,
    tw: usize,
    th: usize,
    columns: &Taps,
    rows: &Taps,
) -> (Pixels, bool) {
    let mut runs = Runs::new(tw * th);
    let Some([x0, y0, x1, y1]) = crate::slice::rle_bounds(rle, sw as u32) else {
        return (runs.finish(), false);
    };
    let (x0, y0, x1, y1) = (x0 as usize, y0 as usize, x1 as usize, y1 as usize);
    let (Some((nx0, nx1)), Some((ny0, ny1))) = (columns.reaching(x0, x1), rows.reaching(y0, y1))
    else {
        return (runs.finish(), true);
    };
    // Old pixels that no new one covers lie beyond the new screen.
    let covered = |taps: &Taps, lo: usize, hi: usize, from: usize, to: usize| {
        let mut seen = vec![false; hi - lo + 1];
        for i in from..to {
            for &(k, _) in taps.of(i) {
                if let Some(s) = (k as usize).checked_sub(lo).and_then(|j| seen.get_mut(j)) {
                    *s = true;
                }
            }
        }
        seen.iter().all(|&s| s)
    };
    let cut = !covered(columns, x0, x1, nx0, nx1) || !covered(rows, y0, y1, ny0, ny1);
    let starts = row_starts(rle, sw, sh);
    let mut old_row = vec![0u8; x1 - x0 + 1];
    // Old rows spread across the new columns, the last few kept: the new
    // rows step through the old ones in order, forward or back.
    let mut spread: std::collections::VecDeque<(usize, Vec<f32>)> = Default::default();
    let mut new_row = vec![0f32; nx1 - nx0];
    let mut gray = vec![0u8; nx1 - nx0];
    runs.push(0, ny0 * tw);
    for y in ny0..ny1 {
        new_row.fill(0.0);
        for &(k, share) in rows.of(y) {
            let k = k as usize;
            if k < y0 || k > y1 {
                continue;
            }
            if !spread.iter().any(|(row, _)| *row == k) {
                decode_row(rle, starts[k], sw, x0, &mut old_row);
                let mut out = vec![0f32; nx1 - nx0];
                if old_row.iter().any(|&v| v > 0) {
                    for (slot, x) in out.iter_mut().zip(nx0..nx1) {
                        *slot = columns
                            .of(x)
                            .iter()
                            .filter(|&&(c, _)| (x0..=x1).contains(&(c as usize)))
                            .map(|&(c, w)| w * old_row[c as usize - x0] as f32)
                            .sum();
                    }
                }
                if spread.len() == 8 {
                    spread.pop_front();
                }
                spread.push_back((k, out));
            }
            if let Some((_, out)) = spread.iter().find(|(row, _)| *row == k) {
                for (a, b) in new_row.iter_mut().zip(out) {
                    *a += share * b;
                }
            }
        }
        for (g, v) in gray.iter_mut().zip(&new_row) {
            *g = v.round().clamp(0.0, 255.0) as u8;
        }
        runs.push(0, nx0);
        runs.push_image(&gray);
        runs.push(0, tw - nx1);
    }
    runs.push(0, (th - ny1) * tw);
    (runs.finish(), cut)
}

/// Columns `x0..` of one row, from where the row begins in the runs.
fn decode_row(rle: &[u8], (mut i, skip): (usize, usize), width: usize, x0: usize, out: &mut [u8]) {
    out.fill(0);
    let mut x = 0usize;
    let mut skip = skip;
    while x < width {
        let Some((gray, len, size)) = run_at(rle, i) else {
            break;
        };
        i += size;
        let len = len.saturating_sub(std::mem::take(&mut skip));
        let end = (x + len).min(width);
        if gray > 0 {
            let (a, b) = (x.max(x0), end.min(x0 + out.len()));
            if a < b {
                out[a - x0..b - x0].fill(gray);
            }
        }
        x = end;
    }
}

/// A printer made from what the file says, for a screen the catalog does
/// not know. Its words are leaked: one printer per opened file.
fn own_machine(file: &PrintFile) -> Machine {
    fn leak(text: &str) -> &'static str {
        Box::leak(text.to_owned().into_boxed_str())
    }
    let (w, h) = (file.slice.width, file.slice.height);
    let [sx, sy, sz] = file.size_mm;
    let ext = file.extension.as_str();
    let format_name = match file.format {
        PrintFormat::Ctb => "CTB",
        PrintFormat::CtbEncrypted => "ENCRYPTED",
        PrintFormat::Cbddlp => "CBDDLP",
        PrintFormat::Goo => "GOO",
        PrintFormat::AnycubicZip => match ext {
            "pm4u" => "PM4U",
            "pm7" => "PM7",
            "pm7m" => "PM7M",
            "pp1" => "PP1",
            "pp1m" => "PP1M",
            _ => "PWSZ",
        },
        PrintFormat::Cxdlp => "CXDLP",
        PrintFormat::CxdlpV4 => "CXDLPV4",
        PrintFormat::ChituZip => "ZIP",
        PrintFormat::KlipperZip => "KLIPPER",
        PrintFormat::Cws if file.kind.contains("RGB") => "RGB",
        PrintFormat::Cws if file.kind.starts_with("Creation Workshop") => "XML",
        PrintFormat::Cws => "CWS",
        PrintFormat::Phz => "PHZ",
        PrintFormat::Fdg => "FDG",
        PrintFormat::Lgs => match file.kind.as_str() {
            "LGS30" => "LGS30",
            "LGS120" => "LGS120",
            "LGS4K" => "LGS4K",
            _ => "LGS",
        },
        PrintFormat::NanoDlp => "NANODLP",
        PrintFormat::Osf => "OSF",
        PrintFormat::Anet if ext == "n7" => "N7",
        PrintFormat::Anet => "N4",
        PrintFormat::Zcodex => "ZCODEX",
        PrintFormat::Zcode => "ZCODE",
        PrintFormat::Qdt => "QDT",
        PrintFormat::Svgx => "SVGX",
        _ => "SL1",
    };
    let name = if file.printer.is_empty() {
        format!("Printer of a .{ext} file")
    } else {
        file.printer.clone()
    };
    let mut machine = Machine {
        id: "opened-print-file",
        name: leak(&name),
        vendor: "",
        extension: "sl1",
        printer_extension: leak(ext),
        format_name,
        ctb_version: 3,
        photon_version: 516,
        cxdlp_version: 3,
        goo_version: if file.format == PrintFormat::Goo && file.version == 51 {
            51
        } else {
            30
        },
        native_photon: file.format == PrintFormat::Photon,
        size_x: sx,
        size_y: sy,
        size_z: if sz > 0.0 { sz } else { 200.0 },
        res_x: w,
        res_y: h,
        pixel_um: sx / w as f32 * 1000.0,
        pixel_um_y: sy / h as f32 * 1000.0,
        rotate_180: false,
        mirror_x: false,
        mirror_y: false,
    };
    machine.extension = machine.format_extension(machine.default_format());
    machine
}

#[cfg(test)]
mod tests;
