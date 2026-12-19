//! Uniz IBEE `.zcode`: a zip of `preview.png` (640 x 480), gray PNG layers
//! `1.png`, `2.png`, ..., `task.xml` with the device, the profile and the
//! job, and `lcd.gcode`, the script the printer runs.
//!
//! The script is absolute (`G90`) with Z in millimetres, feed rates in
//! cm/min, waits in milliseconds and the light from `M106 S0` to `S300`.
//! Each line is signed on its own: its UTF-8 bytes end a 64-byte block that
//! starts `00 01` and is padded with `FF` bytes and one `00`, the block is
//! raised to the private exponent of the RSA-512 key whose public half the
//! printer checks it with, and the result is written in base64, one block
//! per line. The key pair is a fixed part of the format, as published by
//! UVtools.
//!
//! Layout as documented by UVtools.

use crate::archive::{self, PngKind, num, xml_escape};
use crate::printer::{Leg, LiftSupport, Machine, PrintSettings};
use crate::slice::{Slice, TripAt};
use rayon::prelude::*;
use std::fmt::Write as _;
use std::io::{self, BufWriter, Seek, Write};
use std::path::Path;
use zip::ZipWriter;

const PREVIEW: (u32, u32) = (640, 480);
/// Full light: the IBEE's LED power runs from 0 to 300.
const LED_POWER: u32 = 300;
/// The longest line a 64-byte block can carry.
const MAX_LINE: usize = 61;

const MODULUS: [u8; 64] = [
    0xe8, 0x19, 0xc5, 0xde, 0x84, 0xfd, 0x02, 0x9f, 0x8e, 0xc9, 0x91, 0x6c, 0xa7, 0x4d, 0x99, 0x46,
    0xd4, 0xe9, 0x6c, 0xc5, 0x00, 0xf7, 0xa3, 0xe9, 0x72, 0xd4, 0xd7, 0x7a, 0xfd, 0x5c, 0x3c, 0x27,
    0x25, 0x2e, 0xea, 0x30, 0x5d, 0x63, 0x5a, 0xdd, 0xfd, 0x89, 0x06, 0x93, 0xdb, 0x3e, 0xbc, 0xcc,
    0xc0, 0xb6, 0xa6, 0xdc, 0x94, 0x90, 0x37, 0x71, 0xe3, 0xbd, 0x87, 0xd2, 0x57, 0x1e, 0xde, 0xeb,
];
const PRIVATE_EXPONENT: [u8; 64] = [
    0x62, 0x6c, 0x23, 0x73, 0x43, 0xf3, 0xc2, 0x7c, 0x04, 0xe1, 0xc7, 0x10, 0x4b, 0x35, 0xe5, 0xcc,
    0x9a, 0x96, 0xcd, 0xb0, 0x10, 0xc3, 0xf2, 0xb7, 0x19, 0x21, 0xd6, 0xaa, 0x69, 0xec, 0x05, 0xf9,
    0x48, 0xd4, 0x96, 0xa2, 0x3b, 0x78, 0x8d, 0x18, 0xa7, 0x65, 0x76, 0x13, 0x3d, 0xbc, 0x16, 0x32,
    0x82, 0x12, 0x23, 0x37, 0xe0, 0x3c, 0x54, 0xf4, 0xf6, 0x53, 0xcd, 0x84, 0xb7, 0xac, 0x24, 0xa1,
];

pub fn write_zcode(
    path: &Path,
    slice: &Slice,
    machine: Machine,
    settings: &PrintSettings,
) -> io::Result<()> {
    let name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("print")
        .to_string();
    let bytes = encode_zcode(slice, machine, settings, &name)?;
    let mut out = BufWriter::new(std::fs::File::create(path)?);
    out.write_all(&bytes)?;
    out.flush()
}

pub fn encode_zcode(
    slice: &Slice,
    machine: Machine,
    settings: &PrintSettings,
    name: &str,
) -> io::Result<Vec<u8>> {
    let mut out = io::Cursor::new(Vec::new());
    encode_into(&mut out, slice, machine, settings, name)?;
    Ok(out.into_inner())
}

fn encode_into<W: Write + Seek>(
    w: &mut W,
    slice: &Slice,
    machine: Machine,
    settings: &PrintSettings,
    name: &str,
) -> io::Result<()> {
    if slice.layers.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "nothing to export",
        ));
    }
    let s = settings.sanitized();
    let signed = sign_script(&gcode(slice, machine, &s))?;
    let mut zip = ZipWriter::new(w);
    zip.start_file("preview.png", archive::png_entry())?;
    zip.write_all(&archive::preview_png(slice, PREVIEW.0, PREVIEW.1)?)?;
    archive::write_layers(&mut zip, slice, PngKind::Gray, |i| format!("{}.png", i + 1))?;
    archive::write_text(
        &mut zip,
        "task.xml",
        task_xml(slice, machine, &s, name).as_bytes(),
    )?;
    archive::write_text(&mut zip, "lcd.gcode", signed.as_bytes())?;
    zip.finish()?;
    Ok(())
}

fn ms(seconds: f32) -> u32 {
    (seconds.max(0.0) * 1000.0).round() as u32
}

/// A speed in mm/s as the script's cm/min.
fn cm_min(mm_s: f32) -> String {
    num(mm_s.max(0.05) * 6.0, 2)
}

/// The plain script, one command per line, each ending in `;`.
pub fn gcode(slice: &Slice, machine: Machine, s: &PrintSettings) -> String {
    let before_cure = ms(s.light_off_s + s.rest_before_s);
    let after_lift = ms(s.rest_after_lift_s);
    let mut g = String::with_capacity(slice.layers.len() * 160 + 256);
    g.push_str("G21;\nG90;\nM106 S0;\nM17;\nG28 Z0;\n");
    let mut z = 0.0f32;
    let mut last_lift = s.lift_mm;
    for (i, layer) in slice.layers.iter().enumerate() {
        let exposure_s = layer.exposure_s;
        let trip = slice.written_move(layer, s, LiftSupport::ALL, TripAt::Before);
        let lift_mm = trip.lift_mm;
        let at = layer.z_top_mm;
        let _ = writeln!(g, "M6054 \"{}.png\";", i + 1);
        if lift_mm > 0.0 {
            let legs = trip.path(z, at + lift_mm, at);
            for (k, &(to, speed, leg)) in legs.iter().enumerate() {
                let _ = writeln!(g, "G0 Z{} F{};", num(to, 3), cm_min(speed));
                let top = matches!(leg, Leg::Peel | Leg::Lift)
                    && legs
                        .get(k + 1)
                        .is_some_and(|next| matches!(next.2, Leg::Retract | Leg::Approach));
                if top && after_lift > 0 {
                    let _ = writeln!(g, "G4 P{after_lift};");
                }
            }
        } else if at != z {
            let _ = writeln!(g, "G0 Z{} F{};", num(at, 3), cm_min(trip.lift_speed));
        }
        let rest = before_cure + ms(s.extra_rest_at(layer.index, layer.z_top_mm));
        let _ = writeln!(g, "G4 P{rest};");
        let _ = writeln!(g, "M106 S{};", led_power(s, layer.index < s.bottom_layers));
        let _ = writeln!(g, "G4 P{};", ms(exposure_s));
        g.push_str("M106 S0;\n");
        z = at;
        last_lift = lift_mm;
    }
    // Lift clear of the vat, then park at the top of the axis.
    g.push_str("M106 S0;\n");
    let clear = (z + last_lift.max(4.0)).min(machine.size_z);
    if clear > z {
        let _ = writeln!(
            g,
            "G0 Z{} F{};",
            num(clear, 3),
            cm_min(s.one_stage().lift_speed)
        );
    }
    if machine.size_z > clear {
        let _ = writeln!(
            g,
            "G1 Z{} F{};",
            num(machine.size_z, 3),
            cm_min(s.retract_speed.max(s.lift_speed))
        );
    }
    g.push_str("M18;\n");
    g
}

/// Every command line signed into a base64 block; blank lines and comments
/// are left out.
fn sign_script(script: &str) -> io::Result<String> {
    let lines: Vec<&str> = script
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with(';'))
        .collect();
    if let Some(long) = lines.iter().find(|l| l.len() > MAX_LINE) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("the IBEE cannot read a G-code line over {MAX_LINE} bytes: {long}"),
        ));
    }
    let key = Modulus::new(&MODULUS);
    let blocks: Vec<String> = lines
        .par_iter()
        .map(|line| base64(&key.pow(&block(line), &PRIVATE_EXPONENT)))
        .collect();
    let mut out = String::with_capacity(blocks.len() * 90);
    for b in blocks {
        out.push_str(&b);
        out.push_str("\r\n");
    }
    Ok(out)
}

/// The exponent the printer checks signed lines with.
const PUBLIC_EXPONENT: [u8; 3] = [0x01, 0x00, 0x01];

/// A signed script as the printer reads it, one command a line. Lines that
/// are not signed with the format's key are taken as they are.
pub(crate) fn unsign_script(text: &str) -> Vec<String> {
    let key = Modulus::new(&MODULUS);
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    lines
        .par_iter()
        .map(|line| unsign(&key, line).unwrap_or_else(|| line.to_string()))
        .collect()
}

/// One signed line: decoded from base64, raised to the public exponent and
/// its padding taken off.
fn unsign(key: &Modulus, line: &str) -> Option<String> {
    let bytes: [u8; 64] = unbase64(line)?.try_into().ok()?;
    let plain = key.pow(&bytes, &PUBLIC_EXPONENT);
    let text = plain.strip_prefix(&[0, 1])?;
    let start = text.iter().position(|&b| b != 0xFF)?;
    let rest = text[start..].strip_prefix(&[0])?;
    String::from_utf8(rest.to_vec()).ok()
}

fn unbase64(s: &str) -> Option<Vec<u8>> {
    let value = |c: u8| match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    };
    if s.is_empty() || !s.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity(s.len() / 4 * 3);
    for chunk in s.as_bytes().chunks(4) {
        let pad = chunk.iter().rev().take_while(|&&c| c == b'=').count();
        if pad > 2 {
            return None;
        }
        let mut v = 0u32;
        for &c in &chunk[..4 - pad] {
            v = v << 6 | u32::from(value(c)?);
        }
        v <<= 6 * pad as u32;
        out.extend_from_slice(&v.to_be_bytes()[1..4 - pad]);
    }
    Some(out)
}

/// `00 01`, `FF` padding, `00`, then the line.
fn block(line: &str) -> [u8; 64] {
    let bytes = line.as_bytes();
    let mut out = [0xFFu8; 64];
    out[0] = 0;
    out[1] = 1;
    out[63 - bytes.len()] = 0;
    out[64 - bytes.len()..].copy_from_slice(bytes);
    out
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let v = u32::from(b[0]) << 16 | u32::from(b[1]) << 8 | u32::from(b[2]);
        for k in 0..4 {
            if k <= chunk.len() {
                out.push(ALPHABET[(v >> (18 - 6 * k) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// A 512-bit number, least significant limb first.
type Limbs = [u64; 8];

fn from_be(bytes: &[u8; 64]) -> Limbs {
    let mut out = [0u64; 8];
    for (i, limb) in out.iter_mut().enumerate() {
        let at = 56 - 8 * i;
        *limb = u64::from_be_bytes(bytes[at..at + 8].try_into().expect("8 bytes"));
    }
    out
}

fn to_be(limbs: &Limbs) -> [u8; 64] {
    let mut out = [0u8; 64];
    for (i, limb) in limbs.iter().enumerate() {
        let at = 56 - 8 * i;
        out[at..at + 8].copy_from_slice(&limb.to_be_bytes());
    }
    out
}

fn at_least(a: &Limbs, b: &Limbs) -> bool {
    for i in (0..8).rev() {
        if a[i] != b[i] {
            return a[i] > b[i];
        }
    }
    true
}

/// `a -= b`, wrapping at 2^512.
fn subtract(a: &mut Limbs, b: &Limbs) {
    let mut borrow = false;
    for (x, &y) in a.iter_mut().zip(b) {
        let (d, o1) = x.overflowing_sub(y);
        let (d, o2) = d.overflowing_sub(u64::from(borrow));
        *x = d;
        borrow = o1 | o2;
    }
}

/// Arithmetic modulo an odd 512-bit number, in Montgomery form (R = 2^512).
struct Modulus {
    n: Limbs,
    /// -n^-1 mod 2^64.
    n_inv: u64,
    /// R^2 mod n.
    r2: Limbs,
}

impl Modulus {
    fn new(n: &[u8; 64]) -> Modulus {
        let n = from_be(n);
        // Each Newton step doubles the bits of n^-1 mod 2^64 that are right.
        let mut inv = 1u64;
        for _ in 0..6 {
            inv = inv.wrapping_mul(2u64.wrapping_sub(n[0].wrapping_mul(inv)));
        }
        // 2^1024 mod n, doubling from 1.
        let mut r = [0u64; 8];
        r[0] = 1;
        for _ in 0..1024 {
            let carry = r[7] >> 63;
            for i in (1..8).rev() {
                r[i] = (r[i] << 1) | (r[i - 1] >> 63);
            }
            r[0] <<= 1;
            if carry == 1 || at_least(&r, &n) {
                subtract(&mut r, &n);
            }
        }
        Modulus {
            n,
            n_inv: inv.wrapping_neg(),
            r2: r,
        }
    }

    /// a * b / R mod n, for a * b < n * R.
    fn mul(&self, a: &Limbs, b: &Limbs) -> Limbs {
        let n = &self.n;
        let mut t = [0u64; 10];
        for &ai in a {
            let mut carry = 0u128;
            for j in 0..8 {
                let s = u128::from(t[j]) + u128::from(ai) * u128::from(b[j]) + carry;
                t[j] = s as u64;
                carry = s >> 64;
            }
            let s = u128::from(t[8]) + carry;
            t[8] = s as u64;
            t[9] = (s >> 64) as u64;
            let m = t[0].wrapping_mul(self.n_inv);
            let mut carry = (u128::from(t[0]) + u128::from(m) * u128::from(n[0])) >> 64;
            for j in 1..8 {
                let s = u128::from(t[j]) + u128::from(m) * u128::from(n[j]) + carry;
                t[j - 1] = s as u64;
                carry = s >> 64;
            }
            let s = u128::from(t[8]) + carry;
            t[7] = s as u64;
            t[8] = t[9] + (s >> 64) as u64;
        }
        let mut r: Limbs = t[..8].try_into().expect("8 limbs");
        if t[8] != 0 || at_least(&r, n) {
            subtract(&mut r, n);
        }
        r
    }

    /// base^exp mod n; the exponent is big-endian.
    fn pow(&self, base: &[u8; 64], exp: &[u8]) -> [u8; 64] {
        let mut one = [0u64; 8];
        one[0] = 1;
        let a = self.mul(&from_be(base), &self.r2);
        let mut x = self.mul(&one, &self.r2);
        for &byte in exp {
            for bit in (0..8).rev() {
                x = self.mul(&x, &x);
                if byte >> bit & 1 == 1 {
                    x = self.mul(&x, &a);
                }
            }
        }
        to_be(&self.mul(&x, &one))
    }
}

/// The light power the script sets, on the IBEE's scale up to 300.
fn led_power(s: &PrintSettings, bottom: bool) -> u32 {
    (LED_POWER as f32 * s.light_pwm(bottom) as f32 / 255.0).round() as u32
}

fn task_xml(slice: &Slice, machine: Machine, s: &PrintSettings, name: &str) -> String {
    let before_cure = ms(s.light_off_s + s.rest_before_s);
    let power = led_power(s, false);
    let price = slice.cured_ml / 1000.0 * s.price_per_liter;
    let mut x = String::with_capacity(1024);
    x.push_str("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<Print>\n");
    let _ = writeln!(
        x,
        "  <Device z=\"{}\" height=\"{}\" width=\"{}\" type=\"IBEE\" pixel_size=\"{}\" />",
        num(machine.size_z, 2),
        slice.height,
        slice.width,
        num(machine.pixel_um, 2),
    );
    let _ = writeln!(x, "  <Profile name=\"{}\">", xml_escape(&s.resin));
    let _ = writeln!(
        x,
        "    <Slice bottom_layers=\"{}\" exposure_bottom=\"{}\" exposure=\"{}\" height_bottom=\"{}\" speed_bottom=\"{}\" height=\"{}\" speed=\"{}\" cooldown_bottom=\"{before_cure}\" cooldown=\"{before_cure}\" thickness=\"{}\" anti_aliasing_level=\"{}\" anti_aliasing_grey_level=\"0\" led_power=\"{power}\" />",
        s.bottom_layers,
        ms(s.bottom_exposure_s),
        ms(s.exposure_s),
        num(s.bottom_lift_mm, 2),
        num(s.one_stage().bottom_lift_speed * 60.0, 2),
        num(s.lift_mm, 2),
        num(s.one_stage().lift_speed * 60.0, 2),
        num(s.layer_mm, 4),
        s.anti_alias.clamp(1, 16),
    );
    x.push_str("  </Profile>\n  <Job>\n");
    let _ = writeln!(x, "    <name>{}</name>", xml_escape(name));
    x.push_str("    <previewImage>preview.png</previewImage>\n");
    let _ = writeln!(x, "    <layers>{}</layers>", slice.layers.len());
    let _ = writeln!(x, "    <time>{}</time>", slice.seconds);
    let _ = writeln!(x, "    <volumn>{}</volumn>", num(slice.cured_ml, 3));
    let _ = writeln!(x, "    <thickness>{}</thickness>", num(s.layer_mm, 4));
    let _ = writeln!(x, "    <price>{}</price>", num(price, 3));
    let _ = writeln!(x, "    <weight>{}</weight>", num(slice.weight_g, 3));
    x.push_str("  </Job>\n</Print>\n");
    x
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ctb::tests::sample_slice;
    use std::io::Read;

    fn ibee() -> Machine {
        Machine::from_profile(crate::catalog::find("uniz-ibee").unwrap())
    }

    /// A signed line read back the way the printer does.
    fn verify(line: &str) -> String {
        unsign(&Modulus::new(&MODULUS), line).expect("a signed line")
    }

    #[test]
    fn base64_matches_the_standard_alphabet() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64(&[0xFB, 0xFF, 0xBF]), "+/+/");
        assert_eq!(unbase64("Zm9vYmE=").unwrap(), b"fooba");
        assert_eq!(unbase64("Zm9v!"), None);
    }

    #[test]
    fn signing_matches_independent_results() {
        // Signatures computed separately with Python's pow(m, d, n).
        let key = Modulus::new(&MODULUS);
        let sign = |line: &str| base64(&key.pow(&block(line), &PRIVATE_EXPONENT));
        assert_eq!(
            sign("G21;"),
            "oJC+T84AdLSP+3Jaca6Zhh3wT2SRrPyfDTzqyx0GnxlRQHNc2bE58NJW7asZHVKzkUnv3xxo4NmSEizN8b0n+Q=="
        );
        assert_eq!(
            sign("M6054 \"1.png\";"),
            "M2FrZm0r0XeIgx+uRpG7jfCp3C42+8M9QEUm01//Vz64ytVDVLylrd5quslm/M+IRPLtqWEBFeyZNF8AMJtbuQ=="
        );
        let mut two = [0u8; 64];
        two[63] = 2;
        assert_eq!(
            key.pow(&two, &PRIVATE_EXPONENT)[..8],
            [0xe6, 0x65, 0x0f, 0xf4, 0x1d, 0x98, 0x90, 0x17]
        );
        // Small powers stay below the modulus, so they come out exact.
        let mut three = [0u8; 64];
        three[63] = 3;
        let mut want = [0u8; 64];
        want[63] = 243;
        assert_eq!(key.pow(&three, &[5]), want);
        want[63] = 1;
        assert_eq!(key.pow(&three, &[0]), want);
        // The public exponent undoes the private one, up to the longest line.
        let mut big = [0xFFu8; 64];
        big[0] = 0;
        big[1] = 1;
        for base in [two, three, big, block(&"x".repeat(MAX_LINE))] {
            let signed = key.pow(&base, &PRIVATE_EXPONENT);
            assert_ne!(signed, base);
            assert_eq!(key.pow(&signed, &PUBLIC_EXPONENT), base);
        }
    }

    #[test]
    fn every_script_line_verifies_with_the_public_key() {
        let (slice, _) = sample_slice();
        let s = PrintSettings {
            bottom_layers: 1,
            rest_after_lift_s: 0.5,
            ..Default::default()
        };
        let plain = gcode(&slice, ibee(), &s.sanitized());
        let signed = sign_script(&plain).unwrap();
        assert!(signed.ends_with("\r\n"));
        let lines: Vec<&str> = signed.split("\r\n").filter(|l| !l.is_empty()).collect();
        let want: Vec<&str> = plain.lines().collect();
        assert_eq!(lines.len(), want.len());
        for (got, want) in lines.iter().zip(&want) {
            assert_eq!(got.len(), 88);
            assert!(got.ends_with("=="));
            assert_eq!(verify(got), *want);
        }
        assert!(sign_script(&format!("G4 P{};", "9".repeat(60))).is_err());
        assert_eq!(
            sign_script("; comment\n\n  G21;  \n")
                .unwrap()
                .lines()
                .count(),
            1
        );
    }

    #[test]
    fn light_power_and_the_first_layers_rest_reach_the_script() {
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
        // The IBEE's light runs up to S300.
        let g = gcode(&slice, ibee(), &s);
        assert_eq!(g.matches("G4 P20500;\nM106 S180;").count(), 1, "{g}");
        assert_eq!(g.matches("G4 P1500;\nM106 S225;").count(), 2, "{g}");
        assert!(task_xml(&slice, ibee(), &s, "x").contains("led_power=\"225\""));
    }

    #[test]
    fn script_runs_each_layer_at_its_height() {
        let (mut slice, _) = sample_slice();
        let s = PrintSettings {
            bottom_layers: 1,
            exposure_s: 2.5,
            bottom_exposure_s: 30.0,
            lift_mm: 6.0,
            bottom_lift_mm: 6.0,
            lift_speed: 2.0,
            bottom_lift_speed: 1.0,
            retract_speed: 3.0,
            bottom_retract_speed: 3.0,
            light_off_s: 1.0,
            rest_before_s: 0.5,
            rest_after_lift_s: 0.0,
            ..Default::default()
        }
        .sanitized();
        slice.apply_moves(&s);
        let g = gcode(&slice, ibee(), &s);
        let lines: Vec<&str> = g.lines().collect();
        assert_eq!(lines[..5], ["G21;", "G90;", "M106 S0;", "M17;", "G28 Z0;"]);
        let first: Vec<&str> = lines[5..13].to_vec();
        assert_eq!(
            first,
            [
                "M6054 \"1.png\";",
                "G0 Z6.05 F6;",
                "G0 Z0.05 F18;",
                "G4 P1500;",
                "M106 S300;",
                "G4 P30000;",
                "M106 S0;",
                "M6054 \"2.png\";",
            ]
        );
        assert!(g.contains("G0 Z6.1 F12;\nG0 Z0.1 F18;\nG4 P1500;\nM106 S300;\nG4 P2500;\n"));
        // Light off, clear of the vat, parked at the top, motors off.
        assert!(
            g.ends_with("M106 S0;\nM106 S0;\nG0 Z6.15 F12;\nG1 Z220 F18;\nM18;\n"),
            "{g}"
        );
        assert!(
            lines
                .iter()
                .all(|l| l.ends_with(';') && l.len() <= MAX_LINE)
        );
    }

    #[test]
    fn archive_holds_preview_layers_task_and_signed_script() {
        let (slice, _) = sample_slice();
        let bytes =
            encode_zcode(&slice, ibee(), &PrintSettings::default(), "boat & <hull>").unwrap();
        let mut zip = zip::ZipArchive::new(io::Cursor::new(&bytes[..])).unwrap();
        assert_eq!(zip.len(), 3 + slice.layers.len());
        for name in [
            "preview.png",
            "1.png",
            "2.png",
            "3.png",
            "task.xml",
            "lcd.gcode",
        ] {
            assert!(zip.by_name(name).is_ok(), "{name}");
        }
        let mut preview = Vec::new();
        zip.by_name("preview.png")
            .unwrap()
            .read_to_end(&mut preview)
            .unwrap();
        let info = png::Decoder::new(io::Cursor::new(&preview[..]))
            .read_info()
            .unwrap()
            .info()
            .clone();
        assert_eq!((info.width, info.height), PREVIEW);
        let mut task = String::new();
        zip.by_name("task.xml")
            .unwrap()
            .read_to_string(&mut task)
            .unwrap();
        assert!(
            task.contains(
                r#"<Device z="220" height="40" width="64" type="IBEE" pixel_size="50" />"#
            ),
            "{task}"
        );
        assert!(task.contains("<name>boat &amp; &lt;hull&gt;</name>"));
        assert!(task.contains("<layers>3</layers>"));
        assert!(task.contains("led_power=\"300\""));
        let mut script = String::new();
        zip.by_name("lcd.gcode")
            .unwrap()
            .read_to_string(&mut script)
            .unwrap();
        let shown: Vec<String> = script
            .lines()
            .map(verify)
            .filter(|l| l.starts_with("M6054"))
            .collect();
        assert_eq!(
            shown,
            ["M6054 \"1.png\";", "M6054 \"2.png\";", "M6054 \"3.png\";"]
        );
    }
}
