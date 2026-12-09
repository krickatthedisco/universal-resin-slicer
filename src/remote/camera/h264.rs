//! H.264 pictures decoded, put in the order they are shown, and turned into
//! RGBA. The decoder is pure Rust; this wraps it for a live stream, where
//! packets go missing and the decoder must start over at a key frame.

use super::Frame;
use super::rtp::AccessUnit;
use rusty_h264_decoder::Decoder;
use std::panic::{AssertUnwindSafe, catch_unwind};

/// Turns a camera's pictures into frames to show.
pub(super) struct Pictures {
    decoder: Option<Decoder>,
    sps: Option<Vec<u8>>,
    pps: Option<Vec<u8>>,
    /// Holding off until a key frame, after a loss or a picture that would
    /// not decode.
    waiting: bool,
    order: Reorder,
    /// Key frames in a row that would not decode.
    failed_keys: u32,
    /// Pictures not shown because something before them went missing.
    pub skipped: u64,
}

impl Pictures {
    /// Starts with the SPS and PPS the stream's description gave, if any.
    pub fn new(parameter_sets: &[Vec<u8>]) -> Self {
        let mut p = Pictures {
            decoder: None,
            sps: None,
            pps: None,
            waiting: true,
            order: Reorder::default(),
            failed_keys: 0,
            skipped: 0,
        };
        for nal in parameter_sets {
            p.remember(nal);
        }
        p
    }

    fn remember(&mut self, nal: &[u8]) {
        match nal.first().map(|b| b & 0x1F) {
            Some(7) => self.sps = Some(nal.to_vec()),
            Some(8) => self.pps = Some(nal.to_vec()),
            _ => {}
        }
    }

    /// Decodes one picture and adds the frames now due on screen to `out`.
    /// Fails only when the stream is one this decoder cannot read at all.
    pub fn push(&mut self, au: &AccessUnit, out: &mut Vec<Frame>) -> Result<(), String> {
        if au.gap_before {
            self.waiting = true;
        }
        for nal in &au.nals {
            self.remember(nal);
        }
        let key = au.key();
        if au.damaged || (self.waiting && !key) {
            self.waiting = true;
            self.skipped += 1;
            return Ok(());
        }
        // A key frame after trouble starts a fresh decoder, with the
        // parameter sets cameras often send only once.
        let mut before: Vec<&[u8]> = Vec::new();
        if key && (self.waiting || self.decoder.is_none()) {
            self.decoder = Some(Decoder::new());
            self.order.flush(out);
            let kinds: Vec<u8> = au.kinds().collect();
            if !kinds.contains(&7)
                && let Some(sps) = &self.sps
            {
                before.push(sps);
            }
            if !kinds.contains(&8)
                && let Some(pps) = &self.pps
            {
                before.push(pps);
            }
        }
        let data = au.annex_b(&before);
        let Some(decoder) = self.decoder.as_mut() else {
            return Ok(());
        };
        match catch_unwind(AssertUnwindSafe(|| {
            decoder
                .decode(&data)
                .map(|f| f.map(|f| (f, decoder.last_poc())))
        })) {
            Ok(Ok(Some((picture, poc)))) => {
                self.waiting = false;
                self.failed_keys = 0;
                let frame = to_rgba(
                    picture.width,
                    picture.height,
                    &picture.y,
                    &picture.u,
                    &picture.v,
                );
                self.order.push(poc, key, frame, out);
            }
            Ok(Ok(None)) => {}
            Ok(Err(err)) => {
                self.waiting = true;
                self.skipped += 1;
                if key {
                    self.failed_keys += 1;
                    if self.failed_keys >= 3 {
                        return Err(format!(
                            "The camera's video does not decode ({err:?}). Amber reads H.264 in the Baseline, Main and High profiles."
                        ));
                    }
                }
            }
            Err(_) => {
                self.decoder = None;
                self.waiting = true;
                self.skipped += 1;
            }
        }
        Ok(())
    }
}

impl Pictures {
    /// Hands over the pictures still held back for reordering. A live
    /// stream has no end to wait for, so only tests need this.
    #[cfg(test)]
    pub fn flush(&mut self, out: &mut Vec<Frame>) {
        self.order.flush(out);
    }
}

/// Puts pictures back in the order they are shown when the stream sends
/// them out of it (B-frames), holding no more of them than it must.
#[derive(Default)]
struct Reorder {
    held: Vec<(i32, Frame)>,
    depth: usize,
    last: Option<i32>,
}

impl Reorder {
    fn push(&mut self, poc: i32, key: bool, frame: Frame, out: &mut Vec<Frame>) {
        if key {
            self.flush(out);
            self.last = None;
        }
        if self.last.is_some_and(|last| poc < last) {
            // It came too late to show: hold one more from now on.
            self.depth = (self.depth + 1).min(4);
            return;
        }
        self.held.push((poc, frame));
        while self.held.len() > self.depth {
            self.pop(out);
        }
    }

    fn pop(&mut self, out: &mut Vec<Frame>) {
        if let Some(i) = (0..self.held.len()).min_by_key(|&i| self.held[i].0) {
            let (poc, frame) = self.held.remove(i);
            self.last = Some(poc);
            out.push(frame);
        }
    }

    fn flush(&mut self, out: &mut Vec<Frame>) {
        while !self.held.is_empty() {
            self.pop(out);
        }
    }
}

/// 4:2:0 YUV in the limited range most cameras use (BT.601), to RGBA.
pub(super) fn to_rgba(width: usize, height: usize, y: &[u8], u: &[u8], v: &[u8]) -> Frame {
    let chroma_rows = height.div_ceil(2).max(1);
    let cw = (u.len().min(v.len()) / chroma_rows).max(1);
    let mut rgba = vec![255u8; width * height * 4];
    for row in 0..height {
        let luma = &y[row * width..(row + 1) * width];
        let c = (row / 2).min(chroma_rows - 1) * cw;
        let line = &mut rgba[row * width * 4..(row + 1) * width * 4];
        for (x, px) in line.chunks_exact_mut(4).enumerate() {
            let cx = c + (x / 2).min(cw - 1);
            let l = (i32::from(luma[x]) - 16) * 1192;
            let cb = i32::from(u.get(cx).copied().unwrap_or(128)) - 128;
            let cr = i32::from(v.get(cx).copied().unwrap_or(128)) - 128;
            px[0] = ((l + 1634 * cr + 512) >> 10).clamp(0, 255) as u8;
            px[1] = ((l - 401 * cb - 832 * cr + 512) >> 10).clamp(0, 255) as u8;
            px[2] = ((l + 2066 * cb + 512) >> 10).clamp(0, 255) as u8;
        }
    }
    Frame {
        width,
        height,
        rgba,
    }
}
