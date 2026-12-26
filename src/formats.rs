//! Pick the file a printer should receive, and write one of the containers
//! Amber can encode.

use crate::anet;
use crate::anycubic_zip::{self, write_anycubic_zip};
use crate::ctb::write_ctb;
use crate::cws::write_cws;
use crate::cxdlp::{write_cxdlp, write_cxdlp_v4};
use crate::gcode_zip::{Flavor, write_gcode_zip};
use crate::goo::write_goo;
use crate::jxs;
use crate::lgs;
use crate::nanodlp;
use crate::osf;
use crate::photon::{self, write_photon};
use crate::phz;
use crate::printer::{Machine, PrintFormat, PrintSettings};
use crate::qdt;
use crate::sl1::write_sl1;
use crate::slice::Slice;
use crate::svgx;
use crate::zcode;
use crate::zcodex;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

pub fn write_print(
    path: &Path,
    slice: &Slice,
    machine: Machine,
    settings: &PrintSettings,
    format: PrintFormat,
) -> std::io::Result<()> {
    if let Some(why) = cannot_hold(slice, machine, format) {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, why));
    }
    match format {
        PrintFormat::Photon => write_photon(
            path,
            slice,
            machine,
            settings,
            machine.photon_file_version(),
        ),
        PrintFormat::AnycubicZip => write_anycubic_zip(path, slice, machine, settings),
        PrintFormat::Ctb | PrintFormat::CtbEncrypted | PrintFormat::Cbddlp => {
            write_ctb(path, slice, machine, settings, machine.ctb_kind(format))
        }
        PrintFormat::Phz => phz::write(path, slice, machine, settings, phz::Kind::Phz),
        PrintFormat::Fdg => phz::write(path, slice, machine, settings, phz::Kind::Fdg),
        PrintFormat::Lgs => lgs::write_lgs(path, slice, machine, settings),
        PrintFormat::NanoDlp => nanodlp::write_nanodlp(path, slice, machine, settings),
        PrintFormat::Goo => write_goo(path, slice, machine, settings),
        PrintFormat::Cws => write_cws(path, slice, machine, settings),
        PrintFormat::Cxdlp => write_cxdlp(
            path,
            slice,
            machine,
            settings,
            machine.cxdlp_version.clamp(2, 3) as u16,
        ),
        PrintFormat::CxdlpV4 => write_cxdlp_v4(path, slice, machine, settings),
        PrintFormat::ChituZip => write_gcode_zip(path, slice, machine, settings, Flavor::Chitubox),
        PrintFormat::KlipperZip => write_gcode_zip(path, slice, machine, settings, Flavor::Klipper),
        PrintFormat::Sl1 => write_sl1(path, slice, machine, settings),
        PrintFormat::Osf => osf::write_osf(path, slice, machine, settings),
        PrintFormat::Svgx => svgx::write_svgx(path, slice, machine, settings),
        PrintFormat::Anet => anet::write_anet(path, slice, machine, settings),
        PrintFormat::Jxs => jxs::write_jxs(path, slice, machine, settings),
        PrintFormat::Zcodex => zcodex::write_zcodex(path, slice, machine, settings),
        PrintFormat::Qdt => qdt::write_qdt(path, slice, settings),
        PrintFormat::Zcode => zcode::write_zcode(path, slice, machine, settings),
    }
}

/// Why `format` cannot hold `slice` for `machine`, if it cannot: a file
/// with one layer height for the whole print cannot hold variable layers,
/// and only some files can cure a layer in steps.
pub fn cannot_hold(slice: &Slice, machine: Machine, format: PrintFormat) -> Option<String> {
    if slice.stacks_exposures() && !machine.stacks_exposures(format) {
        return Some(no_steps(machine, format));
    }
    if slice.heights_vary() && !format.keeps_layer_heights() {
        let (thin, thick) = slice.thickness_range();
        return Some(format!(
            "{} keeps one layer height or time for the whole print, and these layers run from {thin:.3} to {thick:.3} mm · turn off variable layer height and slice again, or save in a format that keeps each layer's height",
            format.label()
        ));
    }
    None
}

/// The files `machine` reads that can cure a layer in steps.
pub fn stacking_formats(machine: Machine) -> Vec<PrintFormat> {
    PrintFormat::ALL
        .into_iter()
        .filter(|&f| machine.reads_format(f) && machine.stacks_exposures(f))
        .collect()
}

/// Why models with their own exposure cannot go in a `format` file.
pub fn no_steps(machine: Machine, format: PrintFormat) -> String {
    let can: Vec<&str> = stacking_formats(machine)
        .into_iter()
        .filter(|&f| f != format)
        .map(|f| f.label())
        .collect();
    if can.is_empty() {
        return format!(
            "{} cannot cure a layer in steps, so models cannot have their own exposure, and {} reads no file that can · give every model the plate's exposure",
            format.label(),
            machine.name
        );
    }
    format!(
        "{} cannot cure a layer in steps, so models cannot have their own exposure · save as {} or give every model the plate's exposure",
        format.label(),
        can.join(" or ")
    )
}

/// Write the print in a hidden folder beside `path`, then move it into
/// place once it is whole, so a failed or interrupted export never leaves
/// half a file under the name the printer lists. The file keeps its own name
/// while it is written, since some containers record it inside. Where no
/// folder can be made, the file is written in place.
pub fn save_print(
    path: &Path,
    slice: &Slice,
    machine: Machine,
    settings: &PrintSettings,
    format: PrintFormat,
) -> std::io::Result<()> {
    static STAGES: AtomicU64 = AtomicU64::new(0);
    let Some(name) = path.file_name() else {
        return write_print(path, slice, machine, settings, format);
    };
    let dir = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let stage = dir.join(format!(
        ".amber-{}-{}",
        std::process::id(),
        STAGES.fetch_add(1, Ordering::Relaxed)
    ));
    if std::fs::create_dir(&stage).is_err() {
        return write_print(path, slice, machine, settings, format);
    }
    let staged = stage.join(name);
    let result = write_print(&staged, slice, machine, settings, format)
        .and_then(|()| std::fs::rename(&staged, path));
    let _ = std::fs::remove_file(&staged);
    let _ = std::fs::remove_dir(&stage);
    result
}

/// The container for a path the user typed. A suffix several containers
/// share (`.ctb`, `.zip`) keeps the one that was picked.
pub fn format_for_path(path: &Path, chosen: PrintFormat) -> PrintFormat {
    let ext = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let shared: &[PrintFormat] = match ext.as_str() {
        "ctb" => &[PrintFormat::Ctb, PrintFormat::CtbEncrypted],
        "zip" => &[PrintFormat::ChituZip, PrintFormat::KlipperZip],
        // The GK3 lists encrypted CTB under this name too.
        "jxs" => &[PrintFormat::Jxs, PrintFormat::CtbEncrypted],
        _ => &[],
    };
    if shared.contains(&chosen) {
        return chosen;
    }
    format_from_extension(&ext).unwrap_or(chosen)
}

pub fn format_from_extension(ext: &str) -> Option<PrintFormat> {
    let ext = ext.trim_start_matches('.').to_ascii_lowercase();
    match ext.as_str() {
        "sl1" => Some(PrintFormat::Sl1),
        "ctb" => Some(PrintFormat::Ctb),
        "goo" | "prz" => Some(PrintFormat::Goo),
        "cbddlp" | "photon" => Some(PrintFormat::Cbddlp),
        "phz" => Some(PrintFormat::Phz),
        "fdg" => Some(PrintFormat::Fdg),
        "cxdlp" => Some(PrintFormat::Cxdlp),
        "cxdlpv4" => Some(PrintFormat::CxdlpV4),
        "zip" => Some(PrintFormat::ChituZip),
        "cws" => Some(PrintFormat::Cws),
        "nanodlp" => Some(PrintFormat::NanoDlp),
        "osf" => Some(PrintFormat::Osf),
        "svgx" => Some(PrintFormat::Svgx),
        "n4" | "n7" => Some(PrintFormat::Anet),
        "jxs" => Some(PrintFormat::Jxs),
        "zcodex" => Some(PrintFormat::Zcodex),
        "qdt" => Some(PrintFormat::Qdt),
        "zcode" => Some(PrintFormat::Zcode),
        other if photon::EXTENSIONS.contains(&other) => Some(PrintFormat::Photon),
        other if lgs::EXTENSIONS.contains(&other) => Some(PrintFormat::Lgs),
        other if anycubic_zip::EXTENSIONS.contains(&other) => Some(PrintFormat::AnycubicZip),
        _ => None,
    }
}

pub fn describe(machine: Machine, format: PrintFormat) -> String {
    let ext = machine.format_extension(format);
    if machine.reads_format(format) {
        let flavour = match format {
            PrintFormat::Ctb | PrintFormat::CtbEncrypted | PrintFormat::Cbddlp => {
                format!(" ({})", machine.ctb_kind(format).label())
            }
            PrintFormat::Photon => format!(" (version {})", machine.photon_file_version()),
            PrintFormat::Cxdlp => format!(" (version {})", machine.cxdlp_version.clamp(2, 3)),
            _ => String::new(),
        };
        format!(
            "{} reads .{ext}{flavour} directly · copy it to a USB stick",
            machine.name
        )
    } else if let Some(native) = machine.native_format() {
        format!(
            "{} itself reads .{} ({}) · export that to print on it",
            machine.name,
            machine.format_extension(native),
            native.label()
        )
    } else if format == PrintFormat::Sl1 {
        format!(
            "{} reads .{} ({}), which Amber does not encode · this .{ext} is an open layer stack",
            machine.name, machine.printer_extension, machine.format_name
        )
    } else {
        format!(
            "{} itself reads .{} ({})",
            machine.name, machine.printer_extension, machine.format_name
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::PRINTERS;

    #[test]
    fn every_printer_gets_a_file_it_reads() {
        for p in PRINTERS {
            let m = Machine::from_profile(p);
            let format = m.default_format();
            assert!(m.reads_format(format), "{}: {}", p.name, p.format_name);
        }
    }

    /// Each printer's own file comes out under the suffix its firmware
    /// lists, and saving to that suffix keeps the printer's container.
    #[test]
    fn every_printer_saves_under_the_name_it_reads() {
        let mut checked = 0;
        for p in PRINTERS {
            let machine = Machine::from_profile(p);
            let format = machine.default_format();
            assert!(
                machine.reads_format(format),
                "{} reads {}, which Amber does not write",
                p.id,
                p.format_name
            );
            let ext = machine.format_extension(format);
            let path = Path::new("print").with_extension(ext);
            assert_eq!(format_for_path(&path, format), format, "{}", p.id);
            assert_eq!(machine.extension, ext, "{}", p.id);
            checked += 1;
        }
        assert_eq!(checked, PRINTERS.len());
        let mini = Machine::from_profile(crate::catalog::find("phrozen-sonic-mini-8k-s").unwrap());
        assert_eq!(mini.extension, "prz");
        assert_eq!(format_from_extension("PRZ"), Some(PrintFormat::Goo));
        // A GK3 file saved as .jxs stays encrypted CTB; the GKone's is the zip.
        let jxs = Path::new("print.jxs");
        assert_eq!(
            format_for_path(jxs, PrintFormat::CtbEncrypted),
            PrintFormat::CtbEncrypted
        );
        assert_eq!(format_for_path(jxs, PrintFormat::Sl1), PrintFormat::Jxs);
        let gkone = Machine::from_profile(crate::catalog::find("uniformation-gkone").unwrap());
        assert_eq!(gkone.default_format(), PrintFormat::Jxs);
        assert!(gkone.reads_format(PrintFormat::Jxs));
    }

    /// The finished file replaces the old one whole; a failed write leaves
    /// the old file and no stray folder behind.
    #[test]
    fn saving_replaces_the_file_only_when_it_is_whole() {
        let dir = std::env::temp_dir().join(format!("amber-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("cube.sl1");
        std::fs::write(&path, b"old").unwrap();
        let (slice, _) = crate::ctb::tests::sample_slice();
        let machine = Machine::photon_m3_max();
        let settings = PrintSettings::default();
        save_print(&path, &slice, machine, &settings, PrintFormat::Sl1).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert!(bytes.starts_with(b"PK"), "a zip replaced the old file");
        let empty = crate::slice::Slice {
            layers: Vec::new(),
            ..slice
        };
        std::fs::write(&path, b"old").unwrap();
        assert!(save_print(&path, &empty, machine, &settings, PrintFormat::Qdt).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"old");
        let left: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(left, vec![std::ffi::OsString::from("cube.sl1")]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn notices_point_to_the_file_the_printer_reads() {
        let galaxy = Machine::from_profile(crate::catalog::find("emake3d-galaxy-1").unwrap());
        assert_eq!(galaxy.native_format(), Some(PrintFormat::Qdt));
        assert!(describe(galaxy, PrintFormat::Qdt).contains("reads .qdt directly"));
        assert_eq!(
            describe(galaxy, PrintFormat::Sl1),
            "Emake3D Galaxy 1 itself reads .qdt (Emake3D QDT) · export that to print on it"
        );
        let mut custom = galaxy;
        custom.format_name = "SOMETHING";
        assert_eq!(custom.native_format(), None);
        assert!(describe(custom, PrintFormat::Sl1).contains("which Amber does not encode"));
    }
}
