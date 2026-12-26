//! RTP packets, and the H.264 inside them put back together (RFC 3550 and
//! RFC 6184).

/// The parts of an RTP header that Amber uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Header {
    /// Set on the last packet of a picture.
    pub marker: bool,
    pub payload_type: u8,
    pub sequence: u16,
    pub timestamp: u32,
}

/// Splits a packet into its header and payload, stepping over contributing
/// sources, a header extension and padding.
pub(super) fn parse(packet: &[u8]) -> Option<(Header, &[u8])> {
    if packet.len() < 12 || packet[0] >> 6 != 2 {
        return None;
    }
    let padded = packet[0] & 0x20 != 0;
    let extended = packet[0] & 0x10 != 0;
    let sources = usize::from(packet[0] & 0x0F);
    let header = Header {
        marker: packet[1] & 0x80 != 0,
        payload_type: packet[1] & 0x7F,
        sequence: u16::from_be_bytes([packet[2], packet[3]]),
        timestamp: u32::from_be_bytes([packet[4], packet[5], packet[6], packet[7]]),
    };
    let mut start = 12 + 4 * sources;
    if extended {
        let words = u16::from_be_bytes([*packet.get(start + 2)?, *packet.get(start + 3)?]);
        start += 4 + 4 * usize::from(words);
    }
    let mut end = packet.len();
    if padded {
        end = end.checked_sub(usize::from(*packet.last()?))?;
    }
    (start <= end).then(|| (header, &packet[start..end]))
}

/// One picture's NAL units, without start codes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct AccessUnit {
    pub nals: Vec<Vec<u8>>,
    /// Packets of this picture went missing, so it cannot be shown.
    pub damaged: bool,
    /// Pictures before this one were thrown away, so the ones that refer
    /// back to them cannot be shown either until the next key frame.
    pub gap_before: bool,
}

impl AccessUnit {
    /// The NAL unit types it holds.
    pub fn kinds(&self) -> impl Iterator<Item = u8> + '_ {
        self.nals.iter().filter_map(|n| n.first()).map(|b| b & 0x1F)
    }

    /// Holds a key frame (an IDR slice).
    pub fn key(&self) -> bool {
        self.kinds().any(|k| k == 5)
    }

    /// In Annex B form, with start codes, as decoders take it.
    pub fn annex_b(&self, before: &[&[u8]]) -> Vec<u8> {
        let size = before.iter().map(|n| n.len() + 4).sum::<usize>()
            + self.nals.iter().map(|n| n.len() + 4).sum::<usize>();
        let mut out = Vec::with_capacity(size);
        for nal in before
            .iter()
            .copied()
            .chain(self.nals.iter().map(Vec::as_slice))
        {
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(nal);
        }
        out
    }
}

/// The most a picture may take. A key frame from a 4K camera is a few
/// megabytes.
const MOST_PICTURE: usize = 32 << 20;

/// Gathers RTP payloads into NAL units, and NAL units into pictures.
#[derive(Debug, Default)]
pub(super) struct Depacketizer {
    /// Bytes that came for the picture being gathered.
    size: usize,
    nals: Vec<Vec<u8>>,
    /// A NAL unit arriving in fragments.
    fragment: Option<Vec<u8>>,
    timestamp: Option<u32>,
    sequence: Option<u16>,
    /// Packets of the picture being gathered went missing.
    damaged: bool,
    /// Packets went missing before the picture being gathered began.
    gap: bool,
    /// Packets that never came.
    pub lost: u64,
}

impl Depacketizer {
    /// Takes the next packet's payload, and adds any picture it finishes to
    /// `out`.
    pub fn push(&mut self, header: Header, payload: &[u8], out: &mut Vec<AccessUnit>) {
        let mut gap = false;
        if let Some(last) = self.sequence {
            let step = header.sequence.wrapping_sub(last);
            if step == 0 || step > 0x8000 {
                // Again, or late: already given up on.
                return;
            }
            if step > 1 {
                self.lost += u64::from(step - 1);
                gap = true;
            }
        }
        self.sequence = Some(header.sequence);
        let same = self.timestamp == Some(header.timestamp);
        if !same && self.timestamp.is_some() {
            // A new picture, though the last one never said it had ended:
            // if packets are missing, its end was among them.
            if gap && (!self.nals.is_empty() || self.fragment.is_some()) {
                self.damaged = true;
            }
            self.finish(out);
        }
        if gap {
            self.fragment = None;
            if same {
                self.damaged = true;
            } else {
                self.gap = true;
            }
        }
        self.timestamp = Some(header.timestamp);
        self.take(payload);
        if header.marker {
            self.finish(out);
        }
    }

    fn take(&mut self, payload: &[u8]) {
        let Some(&first) = payload.first() else {
            return;
        };
        self.size += payload.len();
        if self.size > MOST_PICTURE {
            // A picture without an end: given up on.
            self.nals.clear();
            self.fragment = None;
            self.damaged = true;
            return;
        }
        match first & 0x1F {
            1..=23 => self.nals.push(payload.to_vec()),
            // STAP-A: several small NAL units, each after its size.
            24 => {
                let mut rest = &payload[1..];
                while rest.len() >= 2 {
                    let len = usize::from(u16::from_be_bytes([rest[0], rest[1]]));
                    rest = &rest[2..];
                    if len == 0 || len > rest.len() {
                        self.damaged = true;
                        break;
                    }
                    self.nals.push(rest[..len].to_vec());
                    rest = &rest[len..];
                }
            }
            // FU-A: one NAL unit in pieces.
            28 => {
                let Some(&fu) = payload.get(1) else {
                    return;
                };
                let (start, end) = (fu & 0x80 != 0, fu & 0x40 != 0);
                if start {
                    if self.fragment.is_some() {
                        self.damaged = true;
                    }
                    let mut nal = Vec::with_capacity(payload.len() * 4);
                    nal.push((first & 0xE0) | (fu & 0x1F));
                    nal.extend_from_slice(&payload[2..]);
                    self.fragment = Some(nal);
                } else if let Some(nal) = &mut self.fragment {
                    nal.extend_from_slice(&payload[2..]);
                } else {
                    // The middle of a NAL unit whose start never came.
                    self.damaged = true;
                }
                if end && let Some(nal) = self.fragment.take() {
                    self.nals.push(nal);
                }
            }
            // STAP-B, MTAP and FU-B belong to a mode cameras do not use.
            _ => self.damaged = true,
        }
    }

    fn finish(&mut self, out: &mut Vec<AccessUnit>) {
        self.size = 0;
        if self.fragment.take().is_some() {
            self.damaged = true;
        }
        if self.nals.is_empty() && !self.damaged {
            return;
        }
        // A picture lost whole still goes, empty and damaged, so the
        // decoder knows to wait for a key frame.
        out.push(AccessUnit {
            nals: std::mem::take(&mut self.nals),
            damaged: self.damaged,
            gap_before: self.gap,
        });
        self.damaged = false;
        self.gap = false;
    }
}

/// Packs NAL units into RTP payloads the way cameras do: small ones alone,
/// SPS and PPS together, and big ones in fragments of at most `mtu` bytes.
#[cfg(test)]
pub(super) fn packetize(nals: &[&[u8]], mtu: usize) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < nals.len() {
        let nal = nals[i];
        let kind = nal[0] & 0x1F;
        // SPS and PPS in one STAP-A.
        if kind == 7 && nals.get(i + 1).is_some_and(|n| n[0] & 0x1F == 8) {
            let pps = nals[i + 1];
            let mut stap = vec![(nal[0] & 0xE0) | 24];
            for n in [nal, pps] {
                stap.extend_from_slice(&(n.len() as u16).to_be_bytes());
                stap.extend_from_slice(n);
            }
            out.push(stap);
            i += 2;
            continue;
        }
        if nal.len() <= mtu {
            out.push(nal.to_vec());
        } else {
            let body = &nal[1..];
            let pieces: Vec<&[u8]> = body.chunks(mtu - 2).collect();
            for (k, piece) in pieces.iter().enumerate() {
                let mut fu = vec![(nal[0] & 0xE0) | 28, nal[0] & 0x1F];
                if k == 0 {
                    fu[1] |= 0x80;
                }
                if k + 1 == pieces.len() {
                    fu[1] |= 0x40;
                }
                fu.extend_from_slice(piece);
                out.push(fu);
            }
        }
        i += 1;
    }
    out
}

/// An RTP packet around a payload.
#[cfg(test)]
pub(super) fn packet(sequence: u16, timestamp: u32, marker: bool, payload: &[u8]) -> Vec<u8> {
    let mut p = vec![0x80, 96 | if marker { 0x80 } else { 0 }];
    p.extend_from_slice(&sequence.to_be_bytes());
    p.extend_from_slice(&timestamp.to_be_bytes());
    p.extend_from_slice(&0x1234_5678u32.to_be_bytes());
    p.extend_from_slice(payload);
    p
}
