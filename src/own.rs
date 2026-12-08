//! The person's own printers, and the print settings they saved.
//!
//! A printer that is not in the catalog can be added by its screen (pixels
//! and size), its build height and the file it reads. The file is picked
//! from the files the catalog's printers read, so Amber writes it the way
//! it writes theirs. Own printers are kept in `my-printers.json`, saved
//! settings in `my-settings.json`, both in Amber's data folder.

use crate::catalog::{self, PrinterProfile};
use crate::printer::{Machine, PrintFormat, PrintSettings};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// A printer the person added.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OwnPrinter {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub vendor: String,
    pub res_x: u32,
    pub res_y: u32,
    /// The lit area of the screen, in millimetres.
    pub size_x: f32,
    pub size_y: f32,
    /// How far the plate can rise.
    pub size_z: f32,
    #[serde(default)]
    pub mirror_x: bool,
    #[serde(default)]
    pub mirror_y: bool,
    #[serde(default)]
    pub rotate_180: bool,
    /// The file it reads, as the catalog names it.
    pub format_name: String,
    pub printer_extension: String,
    #[serde(default)]
    pub file_version: u32,
    #[serde(default)]
    pub native_photon: bool,
    pub light_off_s: f32,
    pub lift_mm: f32,
    /// Millimetres per second.
    pub lift_speed: f32,
    pub retract_speed: f32,
}

impl OwnPrinter {
    /// A printer that reads the same file as `like`, starting from its
    /// screen and lift.
    pub fn like(like: &PrinterProfile) -> Self {
        let mut printer = Self {
            id: String::new(),
            name: String::new(),
            vendor: like.vendor.to_string(),
            res_x: like.res_x,
            res_y: like.res_y,
            size_x: like.size_x,
            size_y: like.size_y,
            size_z: like.size_z,
            mirror_x: like.mirror_x,
            mirror_y: like.mirror_y,
            rotate_180: false,
            format_name: String::new(),
            printer_extension: String::new(),
            file_version: 0,
            native_photon: false,
            light_off_s: like.light_off_s,
            lift_mm: like.lift_mm,
            lift_speed: like.lift_speed,
            retract_speed: like.retract_speed,
        };
        printer.reads_like(like);
        printer
    }

    /// Reads the file `like` reads, flips included.
    pub fn reads_like(&mut self, like: &PrinterProfile) {
        self.format_name = like.format_name.to_string();
        self.printer_extension = like.printer_extension.to_string();
        self.file_version = like.file_version;
        self.native_photon = like.native_photon;
        // As Amber writes for that printer: the M3 Max, for one, turns its
        // image instead of mirroring it.
        let machine = Machine::from_profile(like);
        self.mirror_x = machine.mirror_x;
        self.mirror_y = machine.mirror_y;
        self.rotate_180 = machine.rotate_180;
    }

    /// The size of one pixel, across and along, in micrometres.
    pub fn pixel_um(&self) -> (f32, f32) {
        (
            self.size_x * 1000.0 / self.res_x.max(1) as f32,
            self.size_y * 1000.0 / self.res_y.max(1) as f32,
        )
    }

    /// What is wrong with it, if anything, before it can be saved.
    /// `others` are the rest of the person's printers.
    pub fn problem(&self, others: &[OwnPrinter]) -> Option<String> {
        let name = self.name.trim();
        if name.is_empty() {
            return Some("Give it a name.".into());
        }
        if others
            .iter()
            .any(|o| o.id != self.id && o.name.trim().eq_ignore_ascii_case(name))
        {
            return Some(format!("You already have a printer called {name}."));
        }
        if catalog::PRINTERS
            .iter()
            .any(|p| p.name.eq_ignore_ascii_case(name))
        {
            return Some(format!(
                "{name} is already in the list. Pick it there, or give yours another name."
            ));
        }
        if !(16..=65_536).contains(&self.res_x) || !(16..=65_536).contains(&self.res_y) {
            return Some("The screen should be between 16 and 65 536 pixels each way.".into());
        }
        let ok = |v: f32, lo: f32, hi: f32| v.is_finite() && (lo..=hi).contains(&v);
        if !ok(self.size_x, 5.0, 2000.0) || !ok(self.size_y, 5.0, 2000.0) {
            return Some("The screen should be between 5 and 2000 mm each way.".into());
        }
        if !ok(self.size_z, 5.0, 2000.0) {
            return Some("The build height should be between 5 and 2000 mm.".into());
        }
        let (px, py) = self.pixel_um();
        if !(5.0..=500.0).contains(&px) || !(5.0..=500.0).contains(&py) {
            return Some(format!(
                "That makes pixels {px:.1} × {py:.1} µm. Check the pixel count and the screen size."
            ));
        }
        if self.format_name.is_empty() {
            return Some("Pick the file it reads.".into());
        }
        if !ok(self.lift_mm, 0.5, 50.0)
            || !ok(self.lift_speed, 0.05, 50.0)
            || !ok(self.retract_speed, 0.05, 50.0)
            || !ok(self.light_off_s, 0.0, 60.0)
        {
            return Some("Check the lift: 0.5 to 50 mm, at 0.05 to 50 mm/s.".into());
        }
        None
    }

    /// The printer as the catalog keeps one. Its words are leaked: the
    /// catalog keeps them for as long as Amber runs.
    fn profile(&self) -> PrinterProfile {
        let (px, py) = self.pixel_um();
        PrinterProfile {
            id: leak(&self.id),
            name: leak(self.name.trim()),
            vendor: leak(self.vendor.trim()),
            res_x: self.res_x,
            res_y: self.res_y,
            size_x: self.size_x,
            size_y: self.size_y,
            size_z: self.size_z,
            pixel_x_um: px,
            pixel_y_um: py,
            mirror_x: self.mirror_x,
            mirror_y: self.mirror_y,
            printer_extension: leak(&self.printer_extension),
            file_version: self.file_version,
            native_photon: self.native_photon,
            format_name: leak(&self.format_name),
            light_off_s: self.light_off_s,
            lift_mm: self.lift_mm,
            lift_speed: self.lift_speed,
            retract_speed: self.retract_speed,
        }
    }
}

fn leak(text: &str) -> &'static str {
    Box::leak(text.to_owned().into_boxed_str())
}

/// An id for a printer called `name` that no other printer has:
/// "my-saturn-clone", "my-saturn-clone-2".
pub fn id_for(name: &str, taken: impl Fn(&str) -> bool) -> String {
    let mut slug = String::new();
    for c in name.trim().chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
    }
    let slug = slug.trim_end_matches('-');
    let base = if slug.is_empty() {
        "my-printer".to_string()
    } else {
        format!("my-{slug}")
    };
    let mut id = base.clone();
    let mut n = 2;
    while taken(&id) {
        id = format!("{base}-{n}");
        n += 1;
    }
    id
}

/// One file the catalog's printers read, and the first printer that reads it.
#[derive(Clone, Debug)]
pub struct FileKind {
    pub label: String,
    pub example: &'static PrinterProfile,
}

impl FileKind {
    /// This printer reads this kind of file.
    pub fn fits(&self, printer: &OwnPrinter) -> bool {
        let e = self.example;
        e.format_name == printer.format_name
            && e.printer_extension == printer.printer_extension
            && e.file_version == printer.file_version
            && e.native_photon == printer.native_photon
    }
}

/// Each kind of file Amber can write for a printer, once, by name.
pub fn file_kinds() -> Vec<FileKind> {
    let mut kinds: Vec<FileKind> = Vec::new();
    for p in catalog::PRINTERS {
        let machine = Machine::from_profile(p);
        let Some(format) = machine.native_format() else {
            continue;
        };
        let ext = machine.format_extension(format);
        let version = match format {
            PrintFormat::Ctb | PrintFormat::CtbEncrypted | PrintFormat::Cbddlp => {
                format!(" v{}", machine.ctb_version)
            }
            PrintFormat::Photon => format!(" v{}", machine.photon_version),
            PrintFormat::Cxdlp => format!(" v{}", machine.cxdlp_version),
            _ => String::new(),
        };
        let label = format!("{}{version} · .{ext}", format.label());
        if !kinds.iter().any(|k| k.label == label) {
            kinds.push(FileKind { label, example: p });
        }
    }
    kinds.sort_by_key(|a| a.label.to_lowercase());
    kinds
}

/// Where the person's printers are kept.
pub fn printers_path() -> Option<PathBuf> {
    eframe::storage_dir("Amber").map(|dir| dir.join("my-printers.json"))
}

/// Where saved settings are kept.
pub fn settings_path() -> Option<PathBuf> {
    eframe::storage_dir("Amber").map(|dir| dir.join("my-settings.json"))
}

fn read_list<T: for<'de> Deserialize<'de>>(path: Option<PathBuf>) -> Vec<T> {
    path.and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn write_list<T: Serialize>(path: Option<PathBuf>, list: &[T]) -> Result<(), String> {
    let path = path.ok_or("There is no folder to keep settings in.")?;
    write_json(&path, list)
}

fn write_json<T: Serialize + ?Sized>(path: &Path, value: &T) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|err| format!("Cannot make {}: {err}", dir.display()))?;
    }
    let text = serde_json::to_string_pretty(value).map_err(|err| err.to_string())?;
    let part = path.with_extension("json.part");
    std::fs::write(&part, text).map_err(|err| format!("Cannot write {}: {err}", part.display()))?;
    std::fs::rename(&part, path).map_err(|err| format!("Cannot write {}: {err}", path.display()))
}

/// The person's printers, as saved.
pub fn load_printers() -> Vec<OwnPrinter> {
    read_list(printers_path())
}

/// Saves the person's printers and makes them the catalog's own.
pub fn save_printers(list: &[OwnPrinter]) -> Result<(), String> {
    install_printers(list);
    write_list(printers_path(), list)
}

/// Makes these the person's printers in the catalog, so every list and
/// every lookup finds them. Ones with a problem are left out.
pub fn install_printers(list: &[OwnPrinter]) {
    let good: Vec<(PrinterProfile, bool)> = list
        .iter()
        .filter(|p| !p.id.is_empty() && p.problem(list).is_none())
        .map(|p| (p.profile(), p.rotate_180))
        .collect();
    catalog::set_own(&good);
}

/// Loads the person's printers into the catalog. Call once at start.
pub fn startup() {
    install_printers(&load_printers());
}

/// Print settings the person saved under a name.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SavedSettings {
    pub name: String,
    /// The printer they were made on; empty for any.
    #[serde(default)]
    pub machine_id: String,
    pub settings: PrintSettings,
}

impl SavedSettings {
    /// They are for this printer, or for any.
    pub fn suits(&self, machine_id: &str) -> bool {
        self.machine_id.is_empty() || self.machine_id == machine_id
    }
}

pub fn load_settings() -> Vec<SavedSettings> {
    read_list(settings_path())
}

pub fn save_settings(list: &[SavedSettings]) -> Result<(), String> {
    write_list(settings_path(), list)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clone_of(id: &str, name: &str) -> OwnPrinter {
        let mut p = OwnPrinter::like(catalog::find(id).unwrap());
        p.name = name.into();
        p.id = id_for(name, |id| catalog::find(id).is_some());
        p
    }

    #[test]
    fn ids_are_plain_and_never_taken() {
        assert_eq!(id_for("Saturn Clone!", |_| false), "my-saturn-clone");
        assert_eq!(id_for("  ", |_| false), "my-printer");
        assert_eq!(
            id_for("Box", |id| id == "my-box" || id == "my-box-2"),
            "my-box-3"
        );
    }

    #[test]
    fn a_printer_of_your_own_slices_like_the_one_it_copies() {
        let mut mine = clone_of("elegoo-saturn-4-ultra-16k", "Test Saturn Twin");
        mine.res_x = 8000;
        mine.res_y = 4000;
        mine.size_x = 200.0;
        mine.size_y = 100.0;
        assert_eq!(mine.problem(&[]), None);
        install_printers(std::slice::from_ref(&mine));
        let profile = catalog::find(&mine.id).expect("installed");
        assert!(catalog::is_own(&mine.id));
        assert!(catalog::all().iter().any(|p| p.id == mine.id));
        assert!((profile.pixel_x_um - 25.0).abs() < 1e-3);
        let machine = Machine::from_profile(profile);
        let theirs = Machine::from_profile(catalog::find("elegoo-saturn-4-ultra-16k").unwrap());
        assert_eq!(machine.default_format(), theirs.default_format());
        assert_eq!(machine.ctb_version, theirs.ctb_version);
        assert_eq!((machine.res_x, machine.res_y), (8000, 4000));
        // Saving again with nothing changed keeps the same profile.
        install_printers(std::slice::from_ref(&mine));
        assert!(std::ptr::eq(profile, catalog::find(&mine.id).unwrap()));
        // A rotated M3 Max clone keeps its turn.
        let m3 = clone_of("anycubic-photon-m3-max", "Test M3 Twin");
        assert!(m3.rotate_180 && !m3.mirror_x && !m3.mirror_y);
        install_printers(&[mine.clone(), m3.clone()]);
        assert!(Machine::from_profile(catalog::find(&m3.id).unwrap()).rotate_180);
        assert!(!Machine::from_profile(catalog::find(&mine.id).unwrap()).rotate_180);
        install_printers(&[]);
        assert!(catalog::find(&mine.id).is_none());
    }

    #[test]
    fn bad_printers_are_turned_down() {
        let good = clone_of("elegoo-mars-4", "Bench printer");
        let mut p = good.clone();
        p.name = " ".into();
        assert!(p.problem(&[]).is_some());
        p = good.clone();
        p.name = "Elegoo Mars 4".into();
        assert!(p.problem(&[]).unwrap().contains("already in the list"));
        p = good.clone();
        p.res_x = 3;
        assert!(p.problem(&[]).is_some());
        p = good.clone();
        p.size_x = 20_000.0;
        assert!(p.problem(&[]).is_some());
        p = good.clone();
        p.size_x = 6.0; // 6 mm over thousands of pixels: under a micron each
        assert!(p.problem(&[]).unwrap().contains("µm"));
        let mut twin = good.clone();
        twin.id = "my-other".into();
        assert!(
            twin.problem(std::slice::from_ref(&good))
                .unwrap()
                .contains("already have")
        );
    }

    #[test]
    fn every_file_amber_writes_is_offered_once() {
        let kinds = file_kinds();
        assert!(kinds.len() >= 15, "{} kinds", kinds.len());
        let mut seen = std::collections::HashSet::new();
        for kind in &kinds {
            assert!(seen.insert(kind.label.clone()), "{}", kind.label);
            let printer = OwnPrinter::like(kind.example);
            assert!(kind.fits(&printer));
        }
        assert!(kinds.iter().any(|k| k.label.starts_with("Elegoo GOO")));
        assert!(
            kinds
                .iter()
                .any(|k| k.label.starts_with("Chitubox CTB (encrypted)"))
        );
    }

    #[test]
    fn printers_and_settings_survive_a_round_trip() {
        let dir = std::env::temp_dir().join(format!("amber-own-{}", std::process::id()));
        let path = dir.join("my-printers.json");
        let mine = vec![clone_of("elegoo-mars-4", "Round trip printer")];
        write_json(&path, &mine).unwrap();
        let back: Vec<OwnPrinter> = read_list(Some(path.clone()));
        assert_eq!(back, mine);
        let saved = vec![SavedSettings {
            name: "Grey, tuned".into(),
            machine_id: "elegoo-mars-4".into(),
            settings: PrintSettings::default(),
        }];
        let spath = dir.join("my-settings.json");
        write_json(&spath, &saved).unwrap();
        let back: Vec<SavedSettings> = read_list(Some(spath));
        assert_eq!(back[0].name, "Grey, tuned");
        assert!(back[0].suits("elegoo-mars-4") && !back[0].suits("elegoo-mars-5"));
        let _ = std::fs::remove_dir_all(dir);
    }
}
