//! Chitubox `.ctb` files for every Chitu board.
//!
//! * Classic CTB, versions 2 to 5 (magic `0x12FD0086`, or `0x12FD0106` from
//!   version 4 on). Version 3 adds per-layer motion; version 4 adds rest
//!   times; version 5 adds a resin block.
//! * UniFormation's GKtwo variant of version 4 (its own magic and notice).
//! * Encrypted CTB (magic `0x12FD0107`), which newer Chitu boards require.
//!   The settings block is AES-256-CBC encrypted, a checksum is signed with
//!   the same key, and every layer is XORed with a keystream.
//! * CBDDLP (magic `0x12FD0019`), also the original Anycubic Photon's
//!   `.photon`: one-bit layers, with anti-aliasing stored as one bit plane
//!   per gray threshold.
//!
//! CTB layer pixels are 7-bit gray runs. Field layouts follow the community notes
//! on the format (Catibo, UVtools). The key, IV and notices are fixed parts of
//! the format that every reading printer expects.

use crate::printer::{LiftSupport, Machine, Move, PrintSettings};
use crate::slice::{Slice, TripAt, rle_runs};
use crate::thumbs;
use aes::Aes256;
use aes::cipher::{Array, BlockCipherEncrypt, KeyInit};
use rayon::prelude::*;
use sha2::{Digest, Sha256};
use std::io::{self, BufWriter, Cursor, Seek, SeekFrom, Write};
use std::path::Path;

pub(crate) const MAGIC_CBDDLP: u32 = 0x12FD_0019;
pub(crate) const MAGIC_CTB: u32 = 0x12FD_0086;
pub(crate) const MAGIC_CTB_V4: u32 = 0x12FD_0106;
pub(crate) const MAGIC_GKTWO: u32 = 0xFF22_0810;
pub(crate) const MAGIC_ENCRYPTED: u32 = 0x12FD_0107;

/// Layer data past 4 GiB is addressed as page and offset.
const PAGE: u64 = 1 << 32;

const HEADER: usize = 112;
const PREVIEW: usize = 32;
const PRINT_PARAMS: usize = 60;
const SLICER_INFO: usize = 76;
const PARAMS_V4: usize = 464;
const LAYER_DEF: usize = 36;
const LAYER_DEF_EX: usize = 84;

pub(crate) const ENC_HEADER: usize = 48;
pub(crate) const ENC_SETTINGS: usize = 288;
const ENC_PREVIEW: usize = 16;
const ENC_POINTER: usize = 16;
pub(crate) const ENC_LAYER: usize = 88;
const ENC_LAYER_KEY: u32 = 0xEFBE_ADDE;
const ENC_CHECKSUM: u64 = 0xCAFE_BABE;

const RESIN_BLOCK: usize = 40;

/// Chitu boards clamp a zero per-layer lift back to the global lift,
/// forcing a full peel between same-Z steps. A 0.1 mm lift satisfies the
/// firmware while keeping the part on the film between exposures.
const CHITU_STEP_LIFT_MM: f32 = 0.1;

/// Maximum rest before cure (and light-off) on an intermediate same-Z step.
const CHITU_STEP_WAIT_S: f32 = 1.0;

const KEY: [u8; 32] = [
    0xd0, 0x5b, 0x8e, 0x33, 0x71, 0xde, 0x3d, 0x1a, 0xe5, 0x4f, 0x22, 0xdd, 0xdf, 0x5b, 0xfd, 0x94,
    0xab, 0x5d, 0x64, 0x3a, 0x9d, 0x7e, 0xbf, 0xaf, 0x42, 0x03, 0xf3, 0x10, 0xd8, 0x52, 0x2a, 0xea,
];
const IV: [u8; 16] = [
    0x0f, 0x01, 0x0a, 0x05, 0x05, 0x0b, 0x06, 0x07, 0x08, 0x06, 0x0a, 0x0c, 0x0c, 0x0d, 0x09, 0x0f,
];

const NOTICE: &str = "Layout and record format for the ctb and cbddlp file types are the copyrighted programs or codes of CBD Technology (China) Inc..The Customer or User shall not in any manner reproduce, distribute, modify, decompile, disassemble, decrypt, extract, reverse engineer, lease, assign, or sublicense the said programs or codes.";
const GKTWO_NOTICE: &str = "Layout and record format for the jxs,ctb and cbddlp file types are the copyrighted programs or codes of CBD Technology (China) Inc.The Customer or User shall not in any manner reproduce, distribute, modify, decompile, disassemble, decrypt, extract, reverse engineer, lease, assign, or sublicense the said programs or codes.";

/// Which CTB container to write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CtbKind {
    /// Plain CTB, version 2 to 5.
    Classic(u32),
    /// UniFormation GKtwo: version 4 with its own magic.
    GkTwo,
    /// The signed container, version 4 or 5.
    Encrypted(u32),
    /// CBDDLP or `.photon`, version 1 or 2.
    Cbddlp(u32),
}

impl CtbKind {
    pub fn version(self) -> u32 {
        match self {
            Self::Classic(v) => v.clamp(2, 5),
            Self::GkTwo => 4,
            Self::Encrypted(v) => v.clamp(4, 5),
            Self::Cbddlp(v) => v.clamp(1, 2),
        }
    }

    pub fn label(self) -> String {
        match self {
            Self::Classic(_) => format!("CTB v{}", self.version()),
            Self::GkTwo => "CTB v4 (GKtwo)".into(),
            Self::Encrypted(_) => format!("encrypted CTB v{}", self.version()),
            Self::Cbddlp(_) => format!("CBDDLP v{}", self.version()),
        }
    }
}

pub fn write_ctb(
    path: &Path,
    slice: &Slice,
    machine: Machine,
    settings: &PrintSettings,
    kind: CtbKind,
) -> io::Result<()> {
    let file = std::fs::File::create(path)?;
    let mut out = BufWriter::with_capacity(1 << 20, file);
    encode_into(&mut out, slice, machine, settings, kind)?;
    out.flush()
}

pub fn encode_ctb(
    slice: &Slice,
    machine: Machine,
    settings: &PrintSettings,
    kind: CtbKind,
) -> io::Result<Vec<u8>> {
    let mut out = Cursor::new(Vec::new());
    encode_into(&mut out, slice, machine, settings, kind)?;
    Ok(out.into_inner())
}

fn encode_into<W: Write + Seek>(
    w: &mut W,
    slice: &Slice,
    machine: Machine,
    settings: &PrintSettings,
    kind: CtbKind,
) -> io::Result<()> {
    if slice.layers.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "nothing to export",
        ));
    }
    let job = Job::new(slice, machine, settings, kind);
    let mut out = Out { w, pos: 0 };
    match kind {
        CtbKind::Encrypted(_) => write_encrypted(&mut out, &job),
        CtbKind::Cbddlp(_) => write_cbddlp(&mut out, &job),
        _ => write_classic(&mut out, &job),
    }
}

/// A trip in the file's terms, speeds in mm/min as it stores them: the
/// first and second lift stage, the fast retract speed, and the slow last
/// part of the retract. One-stage trips have zero second heights.
#[derive(Clone, Copy)]
struct Stages {
    lift: f32,
    lift_speed: f32,
    lift2: f32,
    lift2_speed: f32,
    retract_speed: f32,
    retract2: f32,
    retract2_speed: f32,
}

impl Stages {
    fn of(m: Move) -> Self {
        let [(lift, up), (lift2, up2)] = m.lift_stages();
        let [(_, down), (retract2, down2)] = m.retract_stages();
        Self {
            lift,
            lift_speed: up * 60.0,
            lift2,
            lift2_speed: up2 * 60.0,
            retract_speed: down * 60.0,
            retract2,
            retract2_speed: down2 * 60.0,
        }
    }
}

/// Pauses as the file stores them. Version 4 and up keep rest times apart
/// from the light-off delay; the printer uses one or the other, so only one
/// is ever non-zero and the total matches the time estimate.
#[derive(Clone, Copy)]
struct Waits {
    light_off: f32,
    before_cure: f32,
    after_lift: f32,
}

struct Job<'a> {
    slice: &'a Slice,
    machine: Machine,
    s: PrintSettings,
    version: u32,
    support: LiftSupport,
    bottom: Stages,
    normal: Stages,
    waits: Waits,
    /// The waits go in the rest times, not the light-off.
    rests: bool,
    per_layer: bool,
    stamp: u32,
}

impl<'a> Job<'a> {
    fn new(slice: &'a Slice, machine: Machine, settings: &PrintSettings, kind: CtbKind) -> Self {
        let s = settings.sanitized();
        let version = kind.version();
        // Version 3 keeps each layer's lift; version 4 adds second stages.
        let support = LiftSupport {
            two_stage: version >= 4,
            per_layer: version >= 3,
            per_layer_two_stage: version >= 4,
        };
        let bottom = Stages::of(support.global(s.layer_move(0)));
        let normal = Stages::of(support.global(s.layer_move(s.bottom_layers)));
        let rests = version >= 4
            && (s.rest_before_s > 0.0 || s.rest_after_lift_s > 0.0 || s.bottom_rest_before_s > 0.0);
        let waits = if rests {
            Waits {
                light_off: 0.0,
                before_cure: s.light_off_s + s.rest_before_s,
                after_lift: s.rest_after_lift_s,
            }
        } else {
            Waits {
                light_off: s.wait_s(),
                before_cure: 0.0,
                after_lift: 0.0,
            }
        };
        // Exposure ramps and dynamic lift only reach the printer when it
        // reads each layer's own values; otherwise it uses the bottom/normal
        // pair.
        let per_layer = version >= 3 && slice.layers_vary(&s, support);
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| (d.as_secs() / 60) as u32)
            .unwrap_or(0);
        Self {
            slice,
            machine,
            version,
            support,
            bottom,
            normal,
            waits,
            rests,
            per_layer,
            stamp,
            s,
        }
    }

    /// The trip a layer gets in the file.
    fn stages(&self, layer: &crate::slice::Layer) -> Stages {
        Stages::of(
            self.slice
                .written_move(layer, &self.s, self.support, TripAt::After),
        )
    }

    /// The trip and pauses written for one layer record. Intermediate steps
    /// of a stacked layer get a minimal 0.1 mm lift (so Chitu firmware does
    /// not fall back to the full global lift), zero second stage, zero
    /// after-lift pause, and a capped settle wait before the next exposure.
    fn layer_motion(&self, layer: &crate::slice::Layer) -> (Stages, Waits) {
        let mut m = self.stages(layer);
        let mut w = self.waits;
        // The first layers' longer wait, in each layer's own record.
        let extra = self.s.extra_rest_at(layer.index, layer.z_top_mm);
        if extra > 0.0 {
            if self.rests {
                w.before_cure += extra;
            } else {
                w.light_off += extra;
            }
        }
        if self.support.per_layer && m.lift <= 0.0 {
            m.lift = CHITU_STEP_LIFT_MM;
            m.lift2 = 0.0;
            m.retract2 = 0.0;
            w.after_lift = 0.0;
            w.before_cure = w.before_cure.min(CHITU_STEP_WAIT_S);
            w.light_off = w.light_off.min(CHITU_STEP_WAIT_S);
        }
        (m, w)
    }

    fn total_height(&self) -> f32 {
        self.slice.layers.last().map(|l| l.z_top_mm).unwrap_or(0.0)
    }

    fn cost(&self) -> f32 {
        self.slice.cured_ml * self.s.price_per_liter / 1000.0
    }

    fn projector(&self) -> u32 {
        u32::from(self.machine.mirror_x || self.machine.mirror_y)
    }

    fn name(&self) -> &'static [u8] {
        self.machine.name.as_bytes()
    }

    /// Encode every layer, a batch at a time so memory stays bounded, and hand
    /// each one over in order.
    fn for_each_layer(
        &self,
        xor_key: u32,
        mut f: impl FnMut(usize, &[u8]) -> io::Result<()>,
    ) -> io::Result<()> {
        let layers = &self.slice.layers;
        let pixels = self.slice.width as usize * self.slice.height as usize;
        let batch = (rayon::current_num_threads() * 4).max(8);
        for start in (0..layers.len()).step_by(batch) {
            let end = (start + batch).min(layers.len());
            let blobs: Vec<Vec<u8>> = layers[start..end]
                .par_iter()
                .enumerate()
                .map(|(k, layer)| {
                    let mut blob = rle7_from_runs(rle_runs(&layer.rle), pixels);
                    xor_layer(xor_key, (start + k) as u32, &mut blob);
                    blob
                })
                .collect();
            for (k, blob) in blobs.iter().enumerate() {
                f(start + k, blob)?;
            }
        }
        Ok(())
    }
}

struct Out<'w, W: Write + Seek> {
    w: &'w mut W,
    pos: u64,
}

impl<W: Write + Seek> Out<'_, W> {
    fn put(&mut self, bytes: &[u8]) -> io::Result<u64> {
        let at = self.pos;
        self.w.write_all(bytes)?;
        self.pos += bytes.len() as u64;
        Ok(at)
    }

    /// Overwrite bytes already written, then return to the end.
    fn patch(&mut self, at: u64, bytes: &[u8]) -> io::Result<()> {
        self.w.seek(SeekFrom::Start(at))?;
        self.w.write_all(bytes)?;
        self.w.seek(SeekFrom::Start(self.pos))?;
        Ok(())
    }

    fn here32(&self) -> io::Result<u32> {
        u32::try_from(self.pos).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "CTB tables must sit below 4 GiB",
            )
        })
    }
}

/// A little-endian record filled field by field.
struct Rec(Vec<u8>);

impl Rec {
    fn new(size: usize) -> Self {
        Self(vec![0; size])
    }
    fn u8(&mut self, at: usize, v: u8) -> &mut Self {
        self.0[at] = v;
        self
    }
    fn u16(&mut self, at: usize, v: u16) -> &mut Self {
        self.0[at..at + 2].copy_from_slice(&v.to_le_bytes());
        self
    }
    fn u32(&mut self, at: usize, v: u32) -> &mut Self {
        self.0[at..at + 4].copy_from_slice(&v.to_le_bytes());
        self
    }
    fn u64(&mut self, at: usize, v: u64) -> &mut Self {
        self.0[at..at + 8].copy_from_slice(&v.to_le_bytes());
        self
    }
    fn f32(&mut self, at: usize, v: f32) -> &mut Self {
        self.0[at..at + 4].copy_from_slice(&v.to_le_bytes());
        self
    }
}

fn write_classic<W: Write + Seek>(out: &mut Out<W>, job: &Job) -> io::Result<()> {
    let v = job.version;
    let s = &job.s;
    let gktwo = job.machine.format_name == "GKTWO";
    let magic = if gktwo {
        MAGIC_GKTWO
    } else if v >= 4 {
        MAGIC_CTB_V4
    } else {
        MAGIC_CTB
    };
    let notice = if gktwo { GKTWO_NOTICE } else { NOTICE };
    let n = job.slice.layers.len();

    out.put(&[0; HEADER])?;
    let (large, small) = previews(&job.slice.thumbnail);
    let large_at = put_preview(out, &large, 400, 300, PREVIEW)?;
    let small_at = put_preview(out, &small, 200, 125, PREVIEW)?;

    let params_at = out.here32()?;
    let mut params = Rec::new(PRINT_PARAMS);
    params
        .f32(0, job.bottom.lift)
        .f32(4, job.bottom.lift_speed)
        .f32(8, job.normal.lift)
        .f32(12, job.normal.lift_speed)
        .f32(16, job.normal.retract_speed)
        .f32(20, job.slice.cured_ml)
        .f32(24, job.slice.weight_g)
        .f32(28, job.cost())
        .f32(32, job.waits.light_off)
        .f32(36, job.waits.light_off)
        .u32(40, s.bottom_layers);
    if v <= 2 {
        params.u32(56, 0x1234);
    }
    out.put(&params.0)?;

    let slicer_at = out.here32()?;
    let name = job.name();
    let name_at = slicer_at + SLICER_INFO as u32;
    let notice_at = name_at + name.len() as u32;
    let v4_at = notice_at + notice.len() as u32;
    let resin_at = v4_at + PARAMS_V4 as u32;
    let mut info = Rec::new(SLICER_INFO);
    let second = |value: f32| if v >= 4 { value } else { 0.0 };
    info.f32(0, second(job.bottom.lift2))
        .f32(4, second(job.bottom.lift2_speed))
        .f32(8, second(job.normal.lift2))
        .f32(12, second(job.normal.lift2_speed))
        .f32(16, second(job.normal.retract2))
        .f32(20, second(job.normal.retract2_speed))
        .f32(24, job.waits.after_lift)
        .u32(28, name_at)
        .u32(32, name.len() as u32)
        .u8(36, 0x0F)
        .u8(39, if job.per_layer { (v * 0x10) as u8 } else { 0 })
        .u32(40, job.stamp)
        .u32(44, s.anti_alias as u32)
        .u32(
            48,
            match v {
                2 | 3 => 0x0106_0300,
                4 => 0x0109_0000,
                _ => 0x0200_0000,
            },
        )
        .f32(52, job.waits.before_cure)
        .f32(56, job.waits.after_lift)
        .u32(60, s.transition_layers);
    if v >= 4 {
        info.u32(64, v4_at);
    }
    out.put(&info.0)?;
    out.put(name)?;

    if v >= 4 {
        out.put(notice.as_bytes())?;
        let mut p4 = Rec::new(PARAMS_V4);
        p4.f32(0, job.bottom.retract_speed)
            .f32(4, job.bottom.retract2_speed)
            .f32(12, 4.0)
            .f32(20, 4.0)
            .f32(24, job.waits.before_cure)
            .f32(28, job.waits.after_lift)
            .f32(36, job.bottom.retract2)
            .u32(48, 5)
            .u32(52, n as u32 - 1)
            .u32(72, notice_at)
            .u32(76, notice.len() as u32);
        if v >= 5 {
            p4.u32(80, resin_at);
        }
        out.put(&p4.0)?;
        if v >= 5 {
            out.put(&resin_block(resin_at, &s.resin, name, s.density_g_ml))?;
        }
    }

    let table_at = out.here32()?;
    let def_size = if v >= 3 { LAYER_DEF_EX } else { LAYER_DEF };
    out.put(&vec![0; LAYER_DEF * n])?;

    let mut table = Vec::with_capacity(LAYER_DEF * n);
    job.for_each_layer(0, |i, blob| {
        let layer = &job.slice.layers[i];
        let (m, w) = job.layer_motion(layer);
        let data_at = out.pos + if v >= 3 { LAYER_DEF_EX as u64 } else { 0 };
        let mut def = Rec::new(LAYER_DEF);
        def.f32(0, layer.z_top_mm)
            .f32(4, layer.exposure_s)
            .f32(8, w.light_off)
            .u32(12, (data_at % PAGE) as u32)
            .u32(16, blob.len() as u32)
            .u32(20, (data_at / PAGE) as u32)
            .u32(24, def_size as u32);
        if v >= 3 {
            let mut ex = Rec::new(LAYER_DEF_EX);
            ex.0[..LAYER_DEF].copy_from_slice(&def.0);
            ex.u32(36, (LAYER_DEF_EX + blob.len()) as u32)
                .f32(40, m.lift)
                .f32(44, m.lift_speed)
                .f32(56, m.retract_speed)
                .f32(80, s.light_pwm(layer.index < s.bottom_layers) as f32);
            if v >= 4 {
                ex.f32(48, m.lift2)
                    .f32(52, m.lift2_speed)
                    .f32(60, m.retract2)
                    .f32(64, m.retract2_speed)
                    .f32(72, w.after_lift)
                    .f32(76, w.before_cure);
            }
            out.put(&ex.0)?;
        }
        out.put(blob)?;
        table.extend_from_slice(&def.0);
        Ok(())
    })?;
    out.patch(table_at as u64, &table)?;

    let mut head = Rec::new(HEADER);
    head.u32(0x00, magic)
        .u32(0x04, v)
        .f32(0x08, job.machine.size_x)
        .f32(0x0C, job.machine.size_y)
        .f32(0x10, job.machine.size_z)
        .f32(0x1C, job.total_height())
        .f32(0x20, s.layer_mm)
        .f32(0x24, s.exposure_s)
        .f32(0x28, s.bottom_exposure_s)
        .f32(0x2C, job.waits.light_off)
        .u32(0x30, s.bottom_layers)
        .u32(0x34, job.machine.res_x)
        .u32(0x38, job.machine.res_y)
        .u32(0x3C, large_at)
        .u32(0x40, table_at)
        .u32(0x44, n as u32)
        .u32(0x48, small_at)
        .u32(0x4C, job.slice.seconds)
        .u32(0x50, job.projector())
        .u32(0x54, params_at)
        .u32(0x58, PRINT_PARAMS as u32)
        // The real level is in the slicer block; 1 here means one layer table.
        .u32(0x5C, 1)
        .u16(0x60, s.light_pwm(false))
        .u16(0x62, s.light_pwm(true))
        .u32(0x64, 0)
        .u32(0x68, slicer_at)
        .u32(0x6C, SLICER_INFO as u32);
    out.patch(0, &head.0)
}

/// Gray threshold of each CBDDLP bit plane: a pixel is lit in a plane when
/// it is at least this bright. A reader adds the planes back up.
pub(crate) fn plane_thresholds(planes: u32) -> Vec<u8> {
    if planes <= 1 {
        return vec![127];
    }
    (0..planes)
        .map(|b| ((256 / planes * b) as i32 - 1) as u8)
        .collect()
}

/// One bit plane: every byte holds up to 125 pixels in its low seven bits
/// and whether they are lit in its top bit.
pub(crate) fn bit_plane(rle: &[u8], threshold: u8) -> Vec<u8> {
    fn push(out: &mut Vec<u8>, on: bool, mut n: usize) {
        let flag = if on { 0x80 } else { 0 };
        while n > 0 {
            let take = n.min(125);
            out.push(take as u8 | flag);
            n -= take;
        }
    }
    let mut out = Vec::new();
    let (mut lit, mut count) = (false, 0usize);
    for (gray, len) in rle_runs(rle) {
        let on = gray >= threshold;
        if on != lit && count > 0 {
            push(&mut out, lit, count);
            count = 0;
        }
        lit = on;
        count += len;
    }
    push(&mut out, lit, count);
    out
}

fn write_cbddlp<W: Write + Seek>(out: &mut Out<W>, job: &Job) -> io::Result<()> {
    let v = job.version;
    let s = &job.s;
    let n = job.slice.layers.len();
    // Version 1 has a single plane; version 2 one per anti-aliasing level.
    let planes = if v >= 2 {
        u32::from(s.anti_alias).clamp(1, 16)
    } else {
        1
    };
    let thresholds = plane_thresholds(planes);

    out.put(&[0; HEADER])?;
    let (large, small) = previews(&job.slice.thumbnail);
    let large_at = put_preview(out, &large, 400, 300, PREVIEW)?;
    let small_at = put_preview(out, &small, 200, 125, PREVIEW)?;

    let params_at = if v >= 2 {
        let at = out.here32()?;
        let mut params = Rec::new(PRINT_PARAMS);
        params
            .f32(0, job.bottom.lift)
            .f32(4, job.bottom.lift_speed)
            .f32(8, job.normal.lift)
            .f32(12, job.normal.lift_speed)
            .f32(16, job.normal.retract_speed)
            .f32(20, job.slice.cured_ml)
            .f32(24, job.slice.weight_g)
            .f32(28, job.cost())
            .f32(32, job.waits.light_off)
            .f32(36, job.waits.light_off)
            .u32(40, s.bottom_layers);
        out.put(&params.0)?;
        at
    } else {
        0
    };

    // One table of layers per plane, plane after plane.
    let table_at = out.here32()?;
    let defs = n * planes as usize;
    out.put(&vec![0; LAYER_DEF * defs])?;
    let mut table = vec![0u8; LAYER_DEF * defs];
    // Identical planes, such as empty ones, share their data.
    let mut seen: std::collections::HashMap<[u8; 32], (u64, u32)> =
        std::collections::HashMap::new();
    let layers = &job.slice.layers;
    let batch = (rayon::current_num_threads() * 4).max(8);
    for start in (0..n).step_by(batch) {
        let end = (start + batch).min(n);
        let encoded: Vec<Vec<Vec<u8>>> = layers[start..end]
            .par_iter()
            .map(|layer| {
                thresholds
                    .iter()
                    .map(|&t| bit_plane(&layer.rle, t))
                    .collect()
            })
            .collect();
        for (k, blobs) in encoded.iter().enumerate() {
            let i = start + k;
            let layer = &layers[i];
            for (plane, blob) in blobs.iter().enumerate() {
                let key: [u8; 32] = Sha256::digest(blob).into();
                let (at, size) = match seen.get(&key) {
                    Some(&found) => found,
                    None => {
                        let at = out.put(blob)?;
                        seen.insert(key, (at, blob.len() as u32));
                        (at, blob.len() as u32)
                    }
                };
                let mut def = Rec::new(LAYER_DEF);
                def.f32(0, layer.z_top_mm)
                    .f32(4, layer.exposure_s)
                    .f32(8, job.waits.light_off)
                    .u32(12, (at % PAGE) as u32)
                    .u32(16, size)
                    .u32(20, (at / PAGE) as u32)
                    .u32(24, LAYER_DEF as u32);
                let slot = (plane * n + i) * LAYER_DEF;
                table[slot..slot + LAYER_DEF].copy_from_slice(&def.0);
            }
        }
    }
    out.patch(table_at as u64, &table)?;

    let mut head = Rec::new(HEADER);
    head.u32(0x00, MAGIC_CBDDLP)
        .u32(0x04, v)
        .f32(0x08, job.machine.size_x)
        .f32(0x0C, job.machine.size_y)
        .f32(0x10, job.machine.size_z)
        .f32(0x1C, job.total_height())
        .f32(0x20, s.layer_mm)
        .f32(0x24, s.exposure_s)
        .f32(0x28, s.bottom_exposure_s)
        .f32(0x2C, job.waits.light_off)
        .u32(0x30, s.bottom_layers)
        .u32(0x34, job.machine.res_x)
        .u32(0x38, job.machine.res_y)
        .u32(0x3C, large_at)
        .u32(0x40, table_at)
        .u32(0x44, n as u32)
        .u32(0x48, small_at)
        .u32(0x4C, job.slice.seconds)
        .u32(0x50, job.projector())
        .u32(0x54, params_at)
        .u32(0x58, PRINT_PARAMS as u32)
        .u32(0x5C, planes)
        .u16(0x60, s.light_pwm(false))
        .u16(0x62, s.light_pwm(true));
    out.patch(0, &head.0)
}

fn write_encrypted<W: Write + Seek>(out: &mut Out<W>, job: &Job) -> io::Result<()> {
    let v = job.version;
    let s = &job.s;
    let n = job.slice.layers.len();

    out.put(&[0; ENC_HEADER + ENC_SETTINGS])?;
    let (large, small) = previews(&job.slice.thumbnail);
    let large_at = put_preview(out, &large, 400, 300, ENC_PREVIEW)?;
    let small_at = put_preview(out, &small, 200, 125, ENC_PREVIEW)?;
    let name = job.name();
    let name_at = out.here32()?;
    out.put(name)?;
    let notice_at = out.here32()?;
    out.put(NOTICE.as_bytes())?;
    let resin_at = out.here32()?;
    if v >= 5 {
        out.put(&resin_block(resin_at, &s.resin, name, s.density_g_ml))?;
    }

    let pointers_at = out.here32()?;
    out.put(&vec![0; ENC_POINTER * n])?;
    let mut pointers = Vec::with_capacity(ENC_POINTER * n);
    job.for_each_layer(ENC_LAYER_KEY, |i, blob| {
        let layer = &job.slice.layers[i];
        let (m, w) = job.layer_motion(layer);
        let at = out.pos;
        let data_at = at + ENC_LAYER as u64;
        let mut pointer = Rec::new(ENC_POINTER);
        pointer
            .u32(0, (at % PAGE) as u32)
            .u32(4, (at / PAGE) as u32)
            .u32(8, ENC_LAYER as u32);
        pointers.extend_from_slice(&pointer.0);
        let mut def = Rec::new(ENC_LAYER);
        def.u32(0, ENC_LAYER as u32)
            .f32(4, layer.z_top_mm)
            .f32(8, layer.exposure_s)
            .f32(12, w.light_off)
            .u32(16, (data_at % PAGE) as u32)
            .u32(20, (data_at / PAGE) as u32)
            .u32(24, blob.len() as u32)
            .f32(40, m.lift)
            .f32(44, m.lift_speed)
            .f32(48, m.lift2)
            .f32(52, m.lift2_speed)
            .f32(56, m.retract_speed)
            .f32(60, m.retract2)
            .f32(64, m.retract2_speed)
            .f32(72, w.after_lift)
            .f32(76, w.before_cure)
            .f32(80, s.light_pwm(layer.index < s.bottom_layers) as f32);
        out.put(&def.0)?;
        out.put(blob)?;
        Ok(())
    })?;
    out.patch(pointers_at as u64, &pointers)?;

    if v >= 5 {
        let mut tail = Rec::new(8);
        tail.u32(0, 1_109_414_650);
        out.put(&tail.0)?;
    }
    let signature = signature(ENC_CHECKSUM);
    let signature_at = out.here32()?;
    out.put(&signature)?;
    if v >= 4 {
        out.put(&1_833_054_899u32.to_le_bytes())?;
    }

    let mut set = Rec::new(ENC_SETTINGS);
    set.u64(0, ENC_CHECKSUM)
        .u32(8, pointers_at)
        .f32(12, job.machine.size_x)
        .f32(16, job.machine.size_y)
        .f32(20, job.machine.size_z)
        .f32(32, job.total_height())
        .f32(36, s.layer_mm)
        .f32(40, s.exposure_s)
        .f32(44, s.bottom_exposure_s)
        .f32(48, job.waits.light_off)
        .u32(52, s.bottom_layers)
        .u32(56, job.machine.res_x)
        .u32(60, job.machine.res_y)
        .u32(64, n as u32)
        .u32(68, large_at)
        .u32(72, small_at)
        .u32(76, job.slice.seconds)
        .u32(80, job.projector())
        .f32(84, job.bottom.lift)
        .f32(88, job.bottom.lift_speed)
        .f32(92, job.normal.lift)
        .f32(96, job.normal.lift_speed)
        .f32(100, job.normal.retract_speed)
        .f32(104, job.slice.cured_ml)
        .f32(108, job.slice.weight_g)
        .f32(112, job.cost())
        .f32(116, job.waits.light_off)
        .u32(120, 1)
        .u16(124, s.light_pwm(false))
        .u16(126, s.light_pwm(true))
        .u32(128, ENC_LAYER_KEY)
        .f32(132, job.bottom.lift2)
        .f32(136, job.bottom.lift2_speed)
        .f32(140, job.normal.lift2)
        .f32(144, job.normal.lift2_speed)
        .f32(148, job.normal.retract2)
        .f32(152, job.normal.retract2_speed)
        .f32(156, job.waits.after_lift)
        .u32(160, name_at)
        .u32(164, name.len() as u32)
        .u8(168, 0x0F)
        .u8(171, if job.per_layer { 0x40 } else { 0 })
        .u32(172, job.stamp)
        .u32(176, s.anti_alias as u32)
        .f32(180, job.waits.before_cure)
        .f32(184, job.waits.after_lift)
        .u32(188, s.transition_layers)
        .f32(192, job.bottom.retract_speed)
        .f32(196, job.bottom.retract2_speed)
        .f32(204, 4.0)
        .f32(212, 4.0)
        .f32(216, job.waits.before_cure)
        .f32(220, job.waits.after_lift)
        .f32(228, job.bottom.retract2)
        .u32(240, 4)
        .u32(244, n as u32 - 1)
        .u32(264, notice_at)
        .u32(268, NOTICE.len() as u32);
    if v >= 5 {
        set.u32(276, resin_at);
    }
    let mut settings = set.0;
    cbc_encrypt(&mut settings);
    out.patch(ENC_HEADER as u64, &settings)?;

    let mut head = Rec::new(ENC_HEADER);
    head.u32(0, MAGIC_ENCRYPTED)
        .u32(4, ENC_SETTINGS as u32)
        .u32(8, ENC_HEADER as u32)
        .u32(16, v)
        .u32(20, signature.len() as u32)
        .u32(24, signature_at)
        .u16(32, 1)
        .u16(34, 1)
        .u32(40, 42);
    out.patch(0, &head.0)
}

/// Resin colour, type, name and density, then the three strings.
fn resin_block(at: u32, resin: &str, machine: &[u8], density: f32) -> Vec<u8> {
    let kind = b"Normal";
    let resin = resin.as_bytes();
    let end = at + (RESIN_BLOCK + kind.len() + resin.len() + machine.len()) as u32;
    let machine_at = end - machine.len() as u32;
    let resin_at = machine_at - resin.len() as u32;
    let kind_at = resin_at - kind.len() as u32;
    let mut rec = Rec::new(RESIN_BLOCK);
    rec.u8(4, 0x30)
        .u8(5, 0x9c)
        .u8(6, 0xf0)
        .u8(7, 0xff)
        .u32(8, machine_at)
        .u32(12, kind.len() as u32)
        .u32(16, kind_at)
        .u32(20, resin.len() as u32)
        .u32(24, resin_at)
        .u32(28, machine.len() as u32)
        .f32(32, density);
    let mut out = rec.0;
    out.extend_from_slice(kind);
    out.extend_from_slice(resin);
    out.extend_from_slice(machine);
    out
}

fn put_preview<W: Write + Seek>(
    out: &mut Out<W>,
    bytes: &[u8],
    w: u32,
    h: u32,
    header: usize,
) -> io::Result<u32> {
    let at = out.here32()?;
    let mut rec = Rec::new(header);
    rec.u32(0, w)
        .u32(4, h)
        .u32(8, at + header as u32)
        .u32(12, bytes.len() as u32);
    out.put(&rec.0)?;
    out.put(bytes)?;
    Ok(at)
}

/// The printer's file list shows these: 400×300 and 200×125.
fn previews(thumbnail: &thumbs::Picture) -> (Vec<u8>, Vec<u8>) {
    (
        preview_rle15(thumbnail, 400, 300),
        preview_rle15(thumbnail, 200, 125),
    )
}

/// The slice picture fitted to `dw`×`dh` and packed as RGB565 runs.
pub(crate) fn preview_rle15(picture: &thumbs::Picture, dw: u32, dh: u32) -> Vec<u8> {
    let pixels: Vec<u16> = picture
        .fit(dw, dh)
        .into_iter()
        .map(thumbs::rgb565)
        .collect();
    encode_rle15(&pixels)
}

/// Bit 5 marks a run; the next word holds `0x3000 | (count - 1)`. Bit 5 is
/// green's lowest bit, so it is dropped from every colour.
fn encode_rle15(pixels: &[u16]) -> Vec<u8> {
    const RUN: u16 = 0x20;
    const MAX: usize = 0xFFF;
    let mut out = Vec::new();
    let mut i = 0;
    while i < pixels.len() {
        let v = pixels[i] & !RUN;
        let mut n = 1;
        while i + n < pixels.len() && n < MAX && pixels[i + n] & !RUN == v {
            n += 1;
        }
        if n <= 2 {
            for _ in 0..n {
                out.extend_from_slice(&v.to_le_bytes());
            }
        } else {
            out.extend_from_slice(&(v | RUN).to_le_bytes());
            out.extend_from_slice(&(0x3000 | (n - 1) as u16).to_le_bytes());
        }
        i += n;
    }
    out
}

/// Re-encode Amber's layer runs as CTB 7-bit runs. A run byte has the gray in
/// its low 7 bits and the high bit set when a length follows.
pub(crate) fn rle7_from_runs(runs: impl Iterator<Item = (u8, usize)>, pixels: usize) -> Vec<u8> {
    let mut out = Vec::new();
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
        let v = gray >> 1;
        current = match current {
            Some((c, n)) if c == v => Some((c, n + len)),
            Some((c, n)) => {
                push_rle7(&mut out, c, n);
                Some((v, len))
            }
            None => Some((v, len)),
        };
    }
    if seen < pixels {
        current = match current {
            Some((0, n)) => Some((0, n + pixels - seen)),
            Some((c, n)) => {
                push_rle7(&mut out, c, n);
                Some((0, pixels - seen))
            }
            None => Some((0, pixels)),
        };
    }
    if let Some((c, n)) = current {
        push_rle7(&mut out, c, n);
    }
    out
}

/// The same encoding from a full gray image.
pub fn encode_rle7(gray: &[u8]) -> Vec<u8> {
    rle7_from_runs(gray.iter().map(|&g| (g, 1)), gray.len())
}

fn push_rle7(out: &mut Vec<u8>, v: u8, mut n: usize) {
    const MAX: usize = 0x0FFF_FFFF;
    while n > 0 {
        let take = n.min(MAX);
        if take == 1 {
            out.push(v);
        } else {
            out.push(v | 0x80);
            if take < 0x80 {
                out.push(take as u8);
            } else if take < 0x4000 {
                out.push(0x80 | (take >> 8) as u8);
                out.push(take as u8);
            } else if take < 0x20_0000 {
                out.push(0xC0 | (take >> 16) as u8);
                out.push((take >> 8) as u8);
                out.push(take as u8);
            } else {
                out.push(0xE0 | (take >> 24) as u8);
                out.push((take >> 16) as u8);
                out.push((take >> 8) as u8);
                out.push(take as u8);
            }
        }
        n -= take;
    }
}

/// XOR a layer with the keystream seeded by the file key and layer index.
/// Applying it twice restores the data. A zero key leaves it plain.
pub(crate) fn xor_layer(seed: u32, index: u32, data: &mut [u8]) {
    if seed == 0 {
        return;
    }
    let step = seed.wrapping_mul(0x2d83_cdac).wrapping_add(0xd8a8_3423);
    let mut key = index
        .wrapping_mul(0x1e15_30cd)
        .wrapping_add(0xec3d_47cd)
        .wrapping_mul(step);
    let mut words = data.chunks_exact_mut(4);
    for word in &mut words {
        for (b, k) in word.iter_mut().zip(key.to_le_bytes()) {
            *b ^= k;
        }
        key = key.wrapping_add(step);
    }
    for (b, k) in words.into_remainder().iter_mut().zip(key.to_le_bytes()) {
        *b ^= k;
    }
}

/// AES-256-CBC without padding; `data` is a whole number of blocks.
fn cbc_encrypt(data: &mut [u8]) {
    debug_assert_eq!(data.len() % 16, 0);
    let cipher = Aes256::new(&Array::from(KEY));
    let mut prev = IV;
    for chunk in data.chunks_exact_mut(16) {
        let mut block = [0u8; 16];
        for (i, b) in block.iter_mut().enumerate() {
            *b = chunk[i] ^ prev[i];
        }
        let mut block = Array::from(block);
        cipher.encrypt_block(&mut block);
        chunk.copy_from_slice(&block);
        prev.copy_from_slice(chunk);
    }
}

/// AES-256-CBC decryption of whole blocks, the inverse of [`cbc_encrypt`].
pub(crate) fn cbc_decrypt(data: &mut [u8]) {
    use aes::cipher::BlockCipherDecrypt;
    let cipher = Aes256::new(&Array::from(KEY));
    let mut prev = IV;
    for chunk in data.chunks_exact_mut(16) {
        let saved: [u8; 16] = chunk.try_into().expect("16 bytes");
        let mut block = Array::from(saved);
        cipher.decrypt_block(&mut block);
        for (b, (d, p)) in chunk.iter_mut().zip(block.iter().zip(prev)) {
            *b = d ^ p;
        }
        prev = saved;
    }
}

/// The encrypted file ends with the SHA-256 of its checksum, encrypted.
fn signature(checksum: u64) -> Vec<u8> {
    let mut hash = Sha256::digest(checksum.to_le_bytes()).to_vec();
    cbc_encrypt(&mut hash);
    hash
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::printer::PrintSettings;
    use crate::slice::{Layer, decode_rle};
    fn rd32(b: &[u8], at: usize) -> u32 {
        u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
    }
    fn rdf(b: &[u8], at: usize) -> f32 {
        f32::from_le_bytes(b[at..at + 4].try_into().unwrap())
    }

    pub(crate) fn decode_rle7(data: &[u8], n: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(n);
        let mut i = 0;
        while i < data.len() {
            let b = data[i];
            i += 1;
            let v = b & 0x7F;
            let gray = if v == 0 { 0 } else { (v << 1) | 1 };
            let len = if b & 0x80 == 0 {
                1
            } else {
                let lb = data[i];
                i += 1;
                if lb & 0x80 == 0 {
                    lb as usize
                } else if lb & 0xC0 == 0x80 {
                    let next = data[i] as usize;
                    i += 1;
                    (((lb & 0x3F) as usize) << 8) | next
                } else if lb & 0xE0 == 0xC0 {
                    let (a, b) = (data[i] as usize, data[i + 1] as usize);
                    i += 2;
                    (((lb & 0x1F) as usize) << 16) | (a << 8) | b
                } else {
                    let (a, b, c) = (data[i] as usize, data[i + 1] as usize, data[i + 2] as usize);
                    i += 3;
                    (((lb & 0x0F) as usize) << 24) | (a << 16) | (b << 8) | c
                }
            };
            out.extend(std::iter::repeat_n(gray, len));
        }
        assert_eq!(out.len(), n, "a CTB layer must cover every pixel");
        out
    }

    fn decode_rle15(data: &[u8], n: usize) -> Vec<u16> {
        let mut out = Vec::new();
        let mut i = 0;
        while i + 1 < data.len() {
            let v = u16::from_le_bytes([data[i], data[i + 1]]);
            i += 2;
            if v & 0x20 != 0 {
                let run = u16::from_le_bytes([data[i], data[i + 1]]);
                i += 2;
                assert_eq!(run & 0xF000, 0x3000);
                out.extend(std::iter::repeat_n(v & !0x20, (run & 0x0FFF) as usize + 1));
            } else {
                out.push(v);
            }
        }
        assert_eq!(out.len(), n);
        out
    }

    /// A pw0 layer from a gray image, the way the slicer stores it.
    pub(crate) fn pw0(gray: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < gray.len() {
            let c = gray[i] >> 4;
            let mut n = 1;
            while i + n < gray.len() && gray[i + n] >> 4 == c {
                n += 1;
            }
            let mut left = n;
            while left > 0 {
                if c == 0 || c == 15 {
                    let take = left.min(0xFFF);
                    let packed = (take as u16) | ((c as u16) << 12);
                    out.extend_from_slice(&packed.to_be_bytes());
                    left -= take;
                } else {
                    let take = left.min(0xF);
                    out.push(take as u8 | (c << 4));
                    left -= take;
                }
            }
            i += n;
        }
        out
    }

    /// Three layers on a 64×40 plate: a square, a ring with soft edges, and
    /// a layer with a long white run.
    pub(crate) fn sample_slice() -> (Slice, Vec<Vec<u8>>) {
        let (w, h) = (64usize, 40usize);
        let mut images = Vec::new();
        for k in 0..3 {
            let mut img = vec![0u8; w * h];
            for y in 0..h {
                for x in 0..w {
                    let (dx, dy) = (x as f32 - 30.0, y as f32 - 20.0);
                    let r = (dx * dx + dy * dy).sqrt();
                    img[y * w + x] = match k {
                        0 => u8::from((10..50).contains(&x) && (5..35).contains(&y)) * 255,
                        1 => ((1.0 - (r - 12.0).abs() / 3.0).clamp(0.0, 1.0) * 255.0) as u8,
                        _ => u8::from(y >= 10) * 255,
                    };
                }
            }
            images.push(img.iter().map(|&g| (g >> 4) * 0x11).collect::<Vec<u8>>());
        }
        let layers = images
            .iter()
            .enumerate()
            .map(|(i, img)| Layer {
                index: i as u32,
                z_top_mm: 0.05 * (i + 1) as f32,
                thickness_mm: 0.05,
                exposure_s: if i == 0 { 30.0 } else { 2.5 },
                motion: crate::printer::PrintSettings::default().layer_move(i as u32),
                rle: pw0(img),
                nonzero: 0,
                coverage: 0.0,
                islands: Vec::new(),
                seals_cavity_px: 0,
            })
            .collect();
        let thumb = thumbs::Picture::filled(100, 80, [220, 140, 40, 255]);
        let slice = Slice {
            width: w as u32,
            height: h as u32,
            layers,
            cured_ml: 1.5,
            weight_g: 1.65,
            seconds: 600,
            warnings: Vec::new(),
            thumbnail: thumb,
            cavity_ml: 0.0,
            sealed_layers: 0,
            cups: Vec::new(),
        };
        (slice, images)
    }

    fn machine(res_x: u32, res_y: u32) -> Machine {
        let mut m = Machine::photon_m3_max();
        m.res_x = res_x;
        m.res_y = res_y;
        m.name = "Test Printer";
        m.format_name = "CTB";
        m.mirror_x = true;
        m
    }

    pub(crate) fn expect_gray(img: &[u8]) -> Vec<u8> {
        img.iter()
            .map(|&g| if g >> 1 == 0 { 0 } else { ((g >> 1) << 1) | 1 })
            .collect()
    }

    fn settings() -> PrintSettings {
        PrintSettings {
            bottom_layers: 1,
            exposure_s: 2.5,
            bottom_exposure_s: 30.0,
            light_off_s: 1.5,
            lift_mm: 6.0,
            lift_speed: 1.5,
            retract_speed: 3.0,
            bottom_lift_mm: 7.0,
            bottom_lift_speed: 1.0,
            bottom_retract_speed: 2.0,
            ..PrintSettings::default()
        }
    }

    #[test]
    fn notices_have_the_lengths_printers_expect() {
        assert_eq!(NOTICE.len(), 320);
        assert_eq!(GKTWO_NOTICE.len(), 323);
    }

    #[test]
    fn rle7_round_trips_and_keeps_seven_bits() {
        let src = [0u8, 0, 255, 255, 255, 128, 0, 1, 2, 3];
        let enc = encode_rle7(&src);
        assert_eq!(decode_rle7(&enc, src.len()), expect_gray(&src));
        // Long runs use the 2, 3 and 4 byte length forms.
        for n in [
            1usize,
            2,
            127,
            128,
            0x3FFF,
            0x4000,
            0x1F_FFFF,
            0x20_0000,
            0x0FFF_FFFF + 5,
        ] {
            let enc = rle7_from_runs([(255u8, n)].into_iter(), n);
            let dec = decode_rle7(&enc, n);
            assert!(dec.iter().all(|&g| g == 255), "run of {n}");
        }
    }

    #[test]
    fn short_layer_streams_are_padded_with_black() {
        let enc = rle7_from_runs([(255u8, 10)].into_iter(), 25);
        let dec = decode_rle7(&enc, 25);
        assert_eq!(&dec[..10], &[255; 10]);
        assert!(dec[10..].iter().all(|&g| g == 0));
        // An overlong stream is cut to the image.
        let enc = rle7_from_runs([(255u8, 40)].into_iter(), 25);
        assert_eq!(decode_rle7(&enc, 25).len(), 25);
    }

    #[test]
    fn layer_keystream_is_its_own_inverse() {
        let plain: Vec<u8> = (0..37u8).collect();
        let mut data = plain.clone();
        xor_layer(ENC_LAYER_KEY, 7, &mut data);
        assert_ne!(data, plain);
        xor_layer(ENC_LAYER_KEY, 7, &mut data);
        assert_eq!(data, plain);
        let mut other = plain.clone();
        xor_layer(ENC_LAYER_KEY, 8, &mut other);
        xor_layer(ENC_LAYER_KEY, 7, &mut other);
        assert_ne!(other, plain, "each layer has its own stream");
    }

    #[test]
    fn preview_runs_cover_the_image() {
        let (slice, _) = sample_slice();
        let (large, small) = previews(&slice.thumbnail);
        let px = decode_rle15(&large, 400 * 300);
        decode_rle15(&small, 200 * 125);
        // Corner is ground, centre is model.
        assert_ne!(px[0], px[150 * 400 + 200]);
    }

    /// Walk a classic file the way a printer does and return each layer.
    fn read_classic(bytes: &[u8]) -> (u32, Vec<Vec<u8>>, Vec<f32>) {
        let version = rd32(bytes, 4);
        let (rx, ry) = (rd32(bytes, 0x34) as usize, rd32(bytes, 0x38) as usize);
        let table = rd32(bytes, 0x40) as usize;
        let count = rd32(bytes, 0x44) as usize;
        let mut layers = Vec::new();
        let mut exposures = Vec::new();
        for i in 0..count {
            let at = table + i * LAYER_DEF;
            let data = rd32(bytes, at + 12) as usize;
            let size = rd32(bytes, at + 16) as usize;
            assert_eq!(rd32(bytes, at + 20), 0, "page");
            exposures.push(rdf(bytes, at + 4));
            if version >= 3 {
                let ex = data - LAYER_DEF_EX;
                assert_eq!(&bytes[ex..ex + LAYER_DEF], &bytes[at..at + LAYER_DEF]);
                assert_eq!(rd32(bytes, ex + 36) as usize, LAYER_DEF_EX + size);
                assert_eq!(rd32(bytes, at + 24) as usize, LAYER_DEF_EX);
            } else {
                assert_eq!(rd32(bytes, at + 24) as usize, LAYER_DEF);
            }
            layers.push(decode_rle7(&bytes[data..data + size], rx * ry));
        }
        (version, layers, exposures)
    }

    /// Sum a CBDDLP layer's bit planes back to gray, the way readers do.
    fn read_cbddlp(bytes: &[u8]) -> (u32, u32, Vec<Vec<u8>>) {
        assert_eq!(rd32(bytes, 0), MAGIC_CBDDLP);
        let (w, h) = (rd32(bytes, 0x34) as usize, rd32(bytes, 0x38) as usize);
        let table = rd32(bytes, 0x40) as usize;
        let n = rd32(bytes, 0x44) as usize;
        let planes = rd32(bytes, 0x5C) as usize;
        let mut layers = vec![vec![0u8; w * h]; n];
        for plane in 0..planes {
            for (i, counts) in layers.iter_mut().enumerate() {
                let def = table + (plane * n + i) * LAYER_DEF;
                assert_eq!(rd32(bytes, def + 24), LAYER_DEF as u32);
                let (at, size) = (
                    rd32(bytes, def + 12) as usize,
                    rd32(bytes, def + 16) as usize,
                );
                let mut p = 0;
                for &b in &bytes[at..at + size] {
                    let reps = (b & 0x7F) as usize;
                    assert!(reps > 0 && p + reps <= w * h, "plane runs fit the image");
                    if b & 0x80 != 0 {
                        counts[p..p + reps].iter_mut().for_each(|c| *c += 1);
                    }
                    p += reps;
                }
                assert_eq!(p, w * h, "a plane covers every pixel");
            }
        }
        let step = 256 / planes;
        for counts in &mut layers {
            for c in counts.iter_mut() {
                *c = (*c as usize * step).saturating_sub(1) as u8;
            }
        }
        (rd32(bytes, 4), planes as u32, layers)
    }

    #[test]
    fn cbddlp_planes_add_up_to_each_layer() {
        let (slice, images) = sample_slice();
        let m = machine(64, 40);
        for (version, aa, planes) in [(2, 4u8, 4u32), (2, 1, 1), (1, 8, 1)] {
            let s = PrintSettings {
                anti_alias: aa,
                ..settings()
            };
            let bytes = encode_ctb(&slice, m, &s, CtbKind::Cbddlp(version)).unwrap();
            let (v, got_planes, layers) = read_cbddlp(&bytes);
            assert_eq!((v, got_planes), (version, planes));
            assert_eq!(rd32(&bytes, 0x68), 0, "no slicer block");
            assert_eq!(rd32(&bytes, 0x64), 0, "plain layers");
            assert_eq!(
                rd32(&bytes, 0x54) == 0,
                version == 1,
                "print parameters from v2"
            );
            let thresholds = plane_thresholds(planes);
            for (got, img) in layers.iter().zip(&images) {
                let want: Vec<u8> = img
                    .iter()
                    .map(|&g| {
                        let lit = thresholds.iter().filter(|&&t| g >= t).count();
                        (lit * (256 / planes as usize)).saturating_sub(1) as u8
                    })
                    .collect();
                assert_eq!(got, &want, "v{version} aa{aa}");
            }
        }
        assert_eq!(plane_thresholds(4), vec![255, 63, 127, 191]);
    }

    #[test]
    fn classic_files_carry_every_layer_for_each_version() {
        let (slice, images) = sample_slice();
        let m = machine(64, 40);
        for version in 2..=5 {
            let bytes = encode_ctb(&slice, m, &settings(), CtbKind::Classic(version)).unwrap();
            let magic = rd32(&bytes, 0);
            assert_eq!(
                magic,
                if version >= 4 {
                    MAGIC_CTB_V4
                } else {
                    MAGIC_CTB
                }
            );
            assert_eq!(rd32(&bytes, 0x34), 64, "resolution is an integer");
            assert_eq!(rd32(&bytes, 0x38), 40);
            assert_eq!(rd32(&bytes, 0x50), 1, "mirrored LCD");
            assert_eq!(rd32(&bytes, 0x58), PRINT_PARAMS as u32);
            assert_eq!(rd32(&bytes, 0x64), 0, "plain layers");
            let (v, layers, exposures) = read_classic(&bytes);
            assert_eq!(v, version);
            assert_eq!(exposures, vec![30.0, 2.5, 2.5]);
            for (got, img) in layers.iter().zip(&images) {
                assert_eq!(got, &expect_gray(img));
            }
            // Print parameters: lift speeds are stored per minute.
            let params = rd32(&bytes, 0x54) as usize;
            assert_eq!(rdf(&bytes, params), 7.0);
            assert_eq!(rdf(&bytes, params + 4), 60.0);
            assert_eq!(rdf(&bytes, params + 12), 90.0);
            assert_eq!(rdf(&bytes, params + 16), 180.0);
            assert_eq!(rdf(&bytes, 0x2C), 1.5, "light-off");
            // Machine name sits right after the slicer block.
            let info = rd32(&bytes, 0x68) as usize;
            assert_eq!(rd32(&bytes, 0x6C), SLICER_INFO as u32);
            let name_at = rd32(&bytes, info + 28) as usize;
            let name_len = rd32(&bytes, info + 32) as usize;
            assert_eq!(name_at, info + SLICER_INFO);
            assert_eq!(&bytes[name_at..name_at + name_len], b"Test Printer");
            assert_eq!(rd32(&bytes, info + 44), settings().anti_alias as u32);
            if version >= 4 {
                let v4 = rd32(&bytes, info + 64) as usize;
                let notice = rd32(&bytes, v4 + 72) as usize;
                assert_eq!(rd32(&bytes, v4 + 76), 320);
                assert_eq!(&bytes[notice..notice + 320], NOTICE.as_bytes());
                assert_eq!(rdf(&bytes, v4), 120.0, "bottom retract");
                assert_eq!(rd32(&bytes, v4 + 52), 2, "last layer index");
                if version == 5 {
                    let resin = rd32(&bytes, v4 + 80) as usize;
                    assert_eq!(resin, v4 + PARAMS_V4);
                    let machine_at = rd32(&bytes, resin + 8) as usize;
                    let len = rd32(&bytes, resin + 28) as usize;
                    assert_eq!(&bytes[machine_at..machine_at + len], b"Test Printer");
                }
            }
            // Large preview decodes to its size.
            let large = rd32(&bytes, 0x3C) as usize;
            let at = rd32(&bytes, large + 8) as usize;
            let len = rd32(&bytes, large + 12) as usize;
            decode_rle15(&bytes[at..at + len], 400 * 300);
        }
    }

    #[test]
    fn light_power_goes_in_the_header_and_each_layer() {
        let (slice, _) = sample_slice();
        let m = machine(64, 40);
        let u16_at = |b: &[u8], at: usize| u16::from_le_bytes([b[at], b[at + 1]]);
        let full = encode_ctb(&slice, m, &settings(), CtbKind::Classic(4)).unwrap();
        assert_eq!((u16_at(&full, 0x60), u16_at(&full, 0x62)), (255, 255));
        let mut s = settings();
        s.light_pwm_pct = 75;
        s.bottom_light_pwm_pct = 60;
        let v4 = encode_ctb(&slice, m, &s, CtbKind::Classic(4)).unwrap();
        assert_eq!(u16_at(&v4, 0x60), 191, "light power");
        assert_eq!(u16_at(&v4, 0x62), 153, "bottom light power");
        let table = rd32(&v4, 0x40) as usize;
        for i in 0..3 {
            let data = rd32(&v4, table + i * LAYER_DEF + 12) as usize;
            let want = if i == 0 { 153.0 } else { 191.0 };
            assert_eq!(rdf(&v4, data - LAYER_DEF_EX + 80), want, "layer {i}");
        }
    }

    #[test]
    fn the_first_layers_rest_longer_in_their_own_records() {
        let (slice, _) = sample_slice();
        let mut s = settings();
        s.rest_before_s = 1.0;
        s.bottom_rest_before_s = 20.0;
        s.bottom_rest_height_mm = 0.0;
        let v4 = encode_ctb(&slice, machine(64, 40), &s, CtbKind::Classic(4)).unwrap();
        let info = rd32(&v4, 0x68) as usize;
        assert_eq!(rdf(&v4, info + 52), 2.5, "the header keeps the usual rest");
        assert_ne!(v4[info + 39], 0, "each layer's own values are read");
        let table = rd32(&v4, 0x40) as usize;
        let rest = |i: usize| {
            let data = rd32(&v4, table + i * LAYER_DEF + 12) as usize;
            rdf(&v4, data - LAYER_DEF_EX + 76)
        };
        assert_eq!(rest(0), 21.5, "light-off 1.5, rest 20");
        assert_eq!(rest(2), 2.5);
    }

    #[test]
    fn version_four_moves_rest_times_out_of_light_off() {
        let (slice, _) = sample_slice();
        let mut s = settings();
        s.rest_before_s = 1.0;
        s.rest_after_lift_s = 0.5;
        let m = machine(64, 40);
        let v3 = encode_ctb(&slice, m, &s, CtbKind::Classic(3)).unwrap();
        assert_eq!(rdf(&v3, 0x2C), 3.0, "v3 folds every pause into light-off");
        let v4 = encode_ctb(&slice, m, &s, CtbKind::Classic(4)).unwrap();
        assert_eq!(rdf(&v4, 0x2C), 0.0);
        let info = rd32(&v4, 0x68) as usize;
        assert_eq!(rdf(&v4, info + 52), 2.5, "rest before cure");
        assert_eq!(rdf(&v4, info + 56), 0.5, "rest after lift");
        let table = rd32(&v4, 0x40) as usize;
        let data = rd32(&v4, table + 12) as usize;
        let ex = data - LAYER_DEF_EX;
        assert_eq!(rdf(&v4, ex + 76), 2.5);
        assert_eq!(rdf(&v4, ex + 72), 0.5);
    }

    /// Settings with a slow peel and approach, and a slice whose layers
    /// carry them.
    fn two_stage() -> (Slice, PrintSettings) {
        let (mut slice, _) = sample_slice();
        let mut s = settings();
        s.lift_mm = 7.0;
        s.peel_mm = 2.0;
        s.peel_speed = 0.5;
        s.lift_speed = 4.0;
        s.retract_speed = 5.0;
        s.approach_mm = 3.0;
        s.approach_speed = 1.0;
        s.bottom_peel_mm = 1.5;
        s.bottom_peel_speed = 0.25;
        s.bottom_approach_mm = 2.5;
        s.bottom_approach_speed = 0.75;
        slice.apply_moves(&s);
        (slice, s)
    }

    #[test]
    fn two_stage_lifts_reach_version_four_and_up() {
        let (slice, s) = two_stage();
        let m = machine(64, 40);
        let v4 = encode_ctb(&slice, m, &s, CtbKind::Classic(4)).unwrap();
        let params = rd32(&v4, 0x54) as usize;
        // First stage in the print parameters, speeds per minute.
        assert_eq!(rdf(&v4, params), 1.5, "bottom peel");
        assert_eq!(rdf(&v4, params + 4), 15.0);
        assert_eq!(rdf(&v4, params + 8), 2.0, "peel");
        assert_eq!(rdf(&v4, params + 12), 30.0);
        assert_eq!(rdf(&v4, params + 16), 300.0, "fast retract");
        // Second stage in the slicer block.
        let info = rd32(&v4, 0x68) as usize;
        assert_eq!(rdf(&v4, info), 5.5, "bottom lift 2");
        assert_eq!(rdf(&v4, info + 4), 60.0);
        assert_eq!(rdf(&v4, info + 8), 5.0, "lift 2");
        assert_eq!(rdf(&v4, info + 12), 240.0);
        assert_eq!(rdf(&v4, info + 16), 3.0, "slow retract");
        assert_eq!(rdf(&v4, info + 20), 60.0);
        let p4 = rd32(&v4, info + 64) as usize;
        assert_eq!(rdf(&v4, p4), 120.0, "bottom fast retract");
        assert_eq!(rdf(&v4, p4 + 4), 45.0, "bottom slow retract");
        assert_eq!(rdf(&v4, p4 + 36), 2.5, "bottom slow retract height");
        // Each layer carries its own stages.
        let table = rd32(&v4, 0x40) as usize;
        for (i, want) in [
            (0usize, [1.5, 15.0, 5.5, 60.0, 120.0, 2.5, 45.0]),
            (2, [2.0, 30.0, 5.0, 240.0, 300.0, 3.0, 60.0]),
        ] {
            let data = rd32(&v4, table + i * LAYER_DEF + 12) as usize;
            let ex = data - LAYER_DEF_EX;
            let got: Vec<f32> = [40, 44, 48, 52, 56, 60, 64]
                .iter()
                .map(|&o| rdf(&v4, ex + o))
                .collect();
            assert_eq!(got, want, "layer {i}");
        }
        // Version 3 keeps one stage: the whole lift at the slow speeds.
        let v3 = encode_ctb(&slice, m, &s, CtbKind::Classic(3)).unwrap();
        let params = rd32(&v3, 0x54) as usize;
        assert_eq!(rdf(&v3, params + 8), 7.0);
        assert_eq!(rdf(&v3, params + 12), 30.0);
        assert_eq!(rdf(&v3, params + 16), 60.0);
        let info = rd32(&v3, 0x68) as usize;
        assert_eq!(rdf(&v3, info + 8), 0.0, "no second stage");
        let data = rd32(&v3, table_at(&v3, 2) + 12) as usize;
        assert_eq!(rdf(&v3, data - LAYER_DEF_EX + 40), 7.0);
        assert_eq!(rdf(&v3, data - LAYER_DEF_EX + 48), 0.0);
        // Encrypted files keep both stages too.
        let enc = encode_ctb(&slice, m, &s, CtbKind::Encrypted(4)).unwrap();
        let (_, set, _) = read_encrypted(&enc);
        let got: Vec<f32> = [
            84, 88, 92, 96, 100, 132, 136, 140, 144, 148, 152, 192, 196, 228,
        ]
        .iter()
        .map(|&o| rdf(&set, o))
        .collect();
        assert_eq!(
            got,
            [
                1.5, 15.0, 2.0, 30.0, 300.0, 5.5, 60.0, 5.0, 240.0, 3.0, 60.0, 120.0, 45.0, 2.5
            ]
        );
    }

    fn table_at(bytes: &[u8], i: usize) -> usize {
        rd32(bytes, 0x40) as usize + i * LAYER_DEF
    }

    #[test]
    fn dynamic_lift_gives_small_layers_a_short_quick_lift() {
        let (mut slice, _) = sample_slice();
        let mut s = settings();
        s.dynamic_lift = true;
        s.small_lift_mm = 2.0;
        s.small_lift_speed = 4.0;
        slice.layers[1].coverage = 100.0;
        slice.layers[2].coverage = 400.0;
        slice.apply_moves(&s);
        let m = machine(64, 40);
        let bytes = encode_ctb(&slice, m, &s, CtbKind::Classic(4)).unwrap();
        let info = rd32(&bytes, 0x68) as usize;
        assert_eq!(bytes[info + 39], 0x40, "layers carry their own values");
        let lift = |i: usize| {
            let data = rd32(&bytes, table_at(&bytes, i) + 12) as usize;
            (
                rdf(&bytes, data - LAYER_DEF_EX + 40),
                rdf(&bytes, data - LAYER_DEF_EX + 44),
            )
        };
        assert_eq!(lift(0), (7.0, 60.0), "bottom layers keep their lift");
        assert_eq!(lift(2), (6.0, 90.0), "the largest layer gets the full lift");
        // A quarter of the area: a quarter of the way from small to full.
        assert_eq!(lift(1), (3.0, 3.375 * 60.0));
        // Without it, no layer is marked.
        s.dynamic_lift = false;
        slice.apply_moves(&s);
        let plain = encode_ctb(&slice, m, &s, CtbKind::Classic(4)).unwrap();
        assert_eq!(plain[rd32(&plain, 0x68) as usize + 39], 0);
    }

    #[test]
    fn gktwo_uses_its_magic_and_notice() {
        let (slice, _) = sample_slice();
        let mut m = machine(64, 40);
        m.format_name = "GKTWO";
        let bytes = encode_ctb(&slice, m, &settings(), CtbKind::GkTwo).unwrap();
        assert_eq!(rd32(&bytes, 0), MAGIC_GKTWO);
        assert_eq!(rd32(&bytes, 4), 4);
        let info = rd32(&bytes, 0x68) as usize;
        let v4 = rd32(&bytes, info + 64) as usize;
        let notice = rd32(&bytes, v4 + 72) as usize;
        assert_eq!(rd32(&bytes, v4 + 76), 323);
        assert_eq!(&bytes[notice..notice + 323], GKTWO_NOTICE.as_bytes());
        let (_, layers, _) = read_classic(&bytes);
        assert_eq!(layers.len(), 3);
    }

    /// Decrypt and walk an encrypted file the way a printer does.
    pub(crate) fn read_encrypted(bytes: &[u8]) -> (u32, Vec<u8>, Vec<Vec<u8>>) {
        assert_eq!(rd32(bytes, 0), MAGIC_ENCRYPTED);
        let size = rd32(bytes, 4) as usize;
        let at = rd32(bytes, 8) as usize;
        assert_eq!((size, at), (ENC_SETTINGS, ENC_HEADER));
        let version = rd32(bytes, 16);
        let mut settings = bytes[at..at + size].to_vec();
        cbc_decrypt(&mut settings);
        // The signature is the encrypted hash of the checksum.
        let sig_len = rd32(bytes, 20) as usize;
        let sig_at = rd32(bytes, 24) as usize;
        let mut sig = bytes[sig_at..sig_at + sig_len].to_vec();
        cbc_decrypt(&mut sig);
        let checksum = u64::from_le_bytes(settings[0..8].try_into().unwrap());
        assert_eq!(sig, Sha256::digest(checksum.to_le_bytes()).to_vec());
        let (rx, ry) = (rd32(&settings, 56) as usize, rd32(&settings, 60) as usize);
        let count = rd32(&settings, 64) as usize;
        let pointers = rd32(&settings, 8) as usize;
        let key = rd32(&settings, 128);
        let mut layers = Vec::new();
        for i in 0..count {
            let p = pointers + i * ENC_POINTER;
            assert_eq!(rd32(bytes, p + 4), 0, "page");
            assert_eq!(rd32(bytes, p + 8) as usize, ENC_LAYER);
            let def = rd32(bytes, p) as usize;
            assert_eq!(rd32(bytes, def) as usize, ENC_LAYER);
            let data = rd32(bytes, def + 16) as usize;
            let len = rd32(bytes, def + 24) as usize;
            assert_eq!(data, def + ENC_LAYER);
            let mut blob = bytes[data..data + len].to_vec();
            xor_layer(key, i as u32, &mut blob);
            layers.push(decode_rle7(&blob, rx * ry));
        }
        (version, settings, layers)
    }

    #[test]
    fn encrypted_files_decrypt_verify_and_decode() {
        let (slice, images) = sample_slice();
        let m = machine(64, 40);
        for version in [4, 5] {
            let bytes = encode_ctb(&slice, m, &settings(), CtbKind::Encrypted(version)).unwrap();
            let (v, set, layers) = read_encrypted(&bytes);
            assert_eq!(v, version);
            assert_eq!(rd32(&set, 56), 64);
            assert_eq!(rd32(&set, 60), 40);
            assert_eq!(rd32(&set, 64), 3);
            assert_eq!(rdf(&set, 40), 2.5);
            assert_eq!(rdf(&set, 44), 30.0);
            assert_eq!(rd32(&set, 52), 1);
            assert_eq!(rdf(&set, 96), 90.0, "lift speed in mm/min");
            assert_eq!(rdf(&set, 84), 7.0, "bottom lift");
            assert_eq!(rd32(&set, 80), 1, "mirrored LCD");
            assert_eq!(rd32(&set, 128), ENC_LAYER_KEY);
            assert_eq!(rd32(&set, 244), 2);
            let name_at = rd32(&set, 160) as usize;
            let len = rd32(&set, 164) as usize;
            assert_eq!(&bytes[name_at..name_at + len], b"Test Printer");
            let notice = rd32(&set, 264) as usize;
            assert_eq!(&bytes[notice..notice + 320], NOTICE.as_bytes());
            for (got, img) in layers.iter().zip(&images) {
                assert_eq!(got, &expect_gray(img));
            }
            let tail = &bytes[bytes.len() - 4..];
            assert_eq!(u32::from_le_bytes(tail.try_into().unwrap()), 1_833_054_899);
            if version == 5 {
                assert_ne!(rd32(&set, 276), 0, "resin block");
            }
            // The large preview header is the short 16-byte form.
            let large = rd32(&set, 68) as usize;
            assert_eq!(rd32(&bytes, large), 400);
            assert_eq!(rd32(&bytes, large + 8) as usize, large + ENC_PREVIEW);
        }
    }

    #[test]
    fn encrypted_layers_are_not_plain_runs() {
        let (slice, _) = sample_slice();
        let bytes =
            encode_ctb(&slice, machine(64, 40), &settings(), CtbKind::Encrypted(4)).unwrap();
        let plain = rle7_from_runs(rle_runs(&slice.layers[0].rle), 64 * 40);
        assert!(
            !bytes.windows(plain.len()).any(|w| w == plain.as_slice()),
            "layer data must be XORed"
        );
    }

    #[test]
    fn file_written_to_disk_matches_memory() {
        let (slice, _) = sample_slice();
        let m = machine(64, 40);
        let dir = std::env::temp_dir().join(format!("amber-ctb-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.ctb");
        write_ctb(&path, &slice, m, &settings(), CtbKind::Classic(3)).unwrap();
        let disk = std::fs::read(&path).unwrap();
        let mem = encode_ctb(&slice, m, &settings(), CtbKind::Classic(3)).unwrap();
        // Only the timestamp may differ.
        assert_eq!(disk.len(), mem.len());
        let (_, a, _) = read_classic(&disk);
        let (_, b, _) = read_classic(&mem);
        assert_eq!(a, b);
        std::fs::remove_dir_all(&dir).ok();
        // Every pw0 run is honoured even on a plate this small.
        let pixels = decode_rle(&slice.layers[1].rle, 64, 40).unwrap();
        assert_eq!(a[1], expect_gray(&pixels));
    }

    #[test]
    fn stacked_steps_write_a_minimal_lift_so_chitu_boards_do_not_peel() {
        let (mut slice, _) = sample_slice();
        let mut s = settings();
        s.rest_before_s = 2.0;
        s.rest_after_lift_s = 1.5;
        // Two same-Z steps at layer 1 (0.10 mm): intermediate step stays put,
        // final step performs the full peel lift.
        let mut step1 = slice.layers[1].clone();
        step1.exposure_s = 1.5;
        step1.motion = s.layer_move(1);
        let mut step2 = slice.layers[1].clone();
        step2.thickness_mm = 0.0;
        step2.exposure_s = 0.5;
        step2.motion = s.layer_move(1);
        let mut top = slice.layers[2].clone();
        top.index = 3;
        slice.layers = vec![slice.layers[0].clone(), step1, step2, top];
        for (i, l) in slice.layers.iter_mut().enumerate() {
            l.index = i as u32;
        }
        let gk3 = Machine::from_profile(crate::catalog::find("uniformation-gk3-ultra").unwrap());
        assert!(gk3.stacks_exposures(crate::printer::PrintFormat::CtbEncrypted));
        assert_eq!(
            gk3.ctb_kind(crate::printer::PrintFormat::CtbEncrypted),
            CtbKind::Encrypted(5)
        );
        let mut m = machine(64, 40);
        m.format_name = gk3.format_name;
        m.ctb_version = gk3.ctb_version;
        let enc = encode_ctb(&slice, m, &s, CtbKind::Encrypted(5)).unwrap();
        let (_, set, _) = read_encrypted(&enc);
        assert_eq!(set[171], 0x40, "per-layer settings flag must be set");
        let pointers = rd32(&set, 8) as usize;
        let def_at = |i: usize| rd32(&enc, pointers + i * ENC_POINTER) as usize;
        let first = def_at(1);
        let second = def_at(2);
        // Intermediate same-Z step gets minimal 0.1 mm lift, no second stage,
        // no after-lift pause, and capped before-cure rest.
        assert!((rdf(&enc, first + 40) - CHITU_STEP_LIFT_MM).abs() < 1e-5);
        assert_eq!(rdf(&enc, first + 48), 0.0);
        assert_eq!(rdf(&enc, first + 60), 0.0);
        assert_eq!(rdf(&enc, first + 72), 0.0);
        assert!((rdf(&enc, first + 76) - CHITU_STEP_WAIT_S).abs() < 1e-5);
        // Final step of that height keeps the full peel lift and rest times.
        assert!((rdf(&enc, second + 40) - s.lift_mm).abs() < 1e-5);
        assert!((rdf(&enc, second + 72) - s.rest_after_lift_s).abs() < 1e-5);
    }
}
