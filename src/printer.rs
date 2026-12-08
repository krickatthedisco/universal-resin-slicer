//! The selected printer and the exposure settings for the current job.

use crate::catalog::{self, PrinterProfile};
use crate::ctb::CtbKind;
use crate::photon;
use crate::resins::{self, Resin, ResinProfile};
use serde::{Deserialize, Serialize};

/// A file Amber can actually write. The printer's own suffix is used when
/// that container is the one the machine reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrintFormat {
    /// Anycubic Photon Workshop (`.pwmx`, `.pm3m`, `.pm5s` and the rest).
    Photon,
    /// Anycubic's zip of settings and layer images (`.pm7`, `.pwsz`, `.pp1`
    /// and the rest).
    AnycubicZip,
    /// Chitubox `.ctb`, versions 2 to 5 (and UniFormation's GKtwo variant).
    Ctb,
    /// The signed Chitubox `.ctb` newer Chitu boards require.
    CtbEncrypted,
    /// Elegoo `.goo`.
    Goo,
    /// Chitubox `.cbddlp`, and the original Anycubic Photon's `.photon`.
    Cbddlp,
    /// Phrozen `.phz` (Sonic Mini).
    Phz,
    /// Voxelab `.fdg` (Polaris, Proxima, Ceres).
    Fdg,
    /// Longer Orange `.lgs`, `.lgs30`, `.lgs120` and `.lgs4k`.
    Lgs,
    /// NanoDLP plate archive (Concepts3D Athena).
    NanoDlp,
    /// NovaMaker and Creation Workshop `.cws` (Nova3D, Wanhao D7).
    Cws,
    /// Creality HALOT `.cxdlp`, version 2 or 3.
    Cxdlp,
    /// Creality `.cxdlpv4` (HALOT Mage, Mage Pro, X1).
    CxdlpV4,
    /// Chitubox `.zip`: `run.gcode` and numbered PNG layers.
    ChituZip,
    /// Klipper `.zip`: a G-code script calling MSLA macros, and PNG layers.
    KlipperZip,
    /// Prusa `.sl1` zip of PNG layers.
    Sl1,
    /// Peopoly `.osf` (Phenom Forge, Phenom XXL V2).
    Osf,
    /// FlashForge `.svgx`: vector outlines (Hunter, Explorer MAX, Foto).
    Svgx,
    /// Anet `.n4` and `.n7`.
    Anet,
    /// UniFormation GKone `.jxs`: PNG layers and the action list the board runs.
    Jxs,
    /// Zortrax Z-SUITE `.zcodex` (Inkspire).
    Zcodex,
    /// Emake3D `.qdt` (Galaxy 1): vertical runs of lit pixels as text.
    Qdt,
    /// Uniz `.zcode` (IBEE): PNG layers and a signed G-code script.
    Zcode,
}

impl PrintFormat {
    /// Every container Amber writes, in the order the export menu lists them.
    pub const ALL: [PrintFormat; 23] = [
        Self::Photon,
        Self::AnycubicZip,
        Self::Ctb,
        Self::CtbEncrypted,
        Self::Goo,
        Self::Cbddlp,
        Self::Phz,
        Self::Fdg,
        Self::Lgs,
        Self::NanoDlp,
        Self::Cws,
        Self::Cxdlp,
        Self::CxdlpV4,
        Self::ChituZip,
        Self::KlipperZip,
        Self::Sl1,
        Self::Osf,
        Self::Svgx,
        Self::Anet,
        Self::Jxs,
        Self::Zcodex,
        Self::Qdt,
        Self::Zcode,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Photon => "Anycubic Photon Workshop",
            Self::AnycubicZip => "Anycubic ZIP (M7, P1, Mono 4 Ultra)",
            Self::Ctb => "Chitubox CTB",
            Self::CtbEncrypted => "Chitubox CTB (encrypted)",
            Self::Goo => "Elegoo GOO",
            Self::Cbddlp => "Chitubox CBDDLP / Photon",
            Self::Phz => "Phrozen PHZ",
            Self::Fdg => "Voxelab FDG",
            Self::Lgs => "Longer LGS",
            Self::NanoDlp => "NanoDLP plate",
            Self::Cws => "NovaMaker / Creation Workshop CWS",
            Self::Cxdlp => "Creality CXDLP",
            Self::CxdlpV4 => "Creality CXDLP v4",
            Self::ChituZip => "Chitubox ZIP",
            Self::KlipperZip => "Klipper ZIP",
            Self::Sl1 => "Prusa SL1",
            Self::Osf => "Peopoly OSF",
            Self::Svgx => "FlashForge SVGX",
            Self::Anet => "Anet N4 / N7",
            Self::Jxs => "UniFormation JXS",
            Self::Zcodex => "Zortrax ZCODEX",
            Self::Qdt => "Emake3D QDT",
            Self::Zcode => "Uniz ZCODE",
        }
    }
}

/// One printer from the catalog, plus the orientation toggles for this job.
///
/// `extension` is what Amber writes by default. `printer_extension` is the
/// suffix the machine's own slicer would use.
#[derive(Clone, Copy, Debug)]
pub struct Machine {
    pub id: &'static str,
    pub name: &'static str,
    pub vendor: &'static str,
    pub extension: &'static str,
    pub printer_extension: &'static str,
    pub format_name: &'static str,
    /// CTB version to write: the catalog's for a Chitu printer, else 3.
    pub ctb_version: u32,
    /// Photon Workshop version to write: the catalog's for an Anycubic
    /// printer, else 516.
    pub photon_version: u32,
    /// CXDLP version to write, 2 or 3.
    pub cxdlp_version: u32,
    pub native_photon: bool,
    pub size_x: f32,
    pub size_y: f32,
    pub size_z: f32,
    pub res_x: u32,
    pub res_y: u32,
    pub pixel_um: f32,
    pub pixel_um_y: f32,
    pub rotate_180: bool,
    pub mirror_x: bool,
    pub mirror_y: bool,
}

impl Machine {
    pub fn photon_m3_max() -> Self {
        Self::from_profile(
            catalog::find("anycubic-photon-m3-max")
                .expect("Photon M3 Max is in the printer catalog"),
        )
    }

    pub fn from_profile(profile: &PrinterProfile) -> Self {
        // The M3 Max file the printer accepts is rotated 180°, matching
        // Photonic Etcher. The community mirror flag is a different convention.
        let m3 = profile.id == "anycubic-photon-m3-max";
        let native = profile.native_photon;
        let mut machine = Self {
            id: profile.id,
            name: profile.name,
            vendor: profile.vendor,
            extension: "sl1",
            printer_extension: profile.printer_extension,
            format_name: profile.format_name,
            ctb_version: match profile.format_name {
                "CTB" | "GKTWO" | "ENCRYPTED" if (2..=5).contains(&profile.file_version) => {
                    profile.file_version
                }
                "ENCRYPTED" => 4,
                "PHOTON" | "CBDDLP" if (1..=2).contains(&profile.file_version) => {
                    profile.file_version
                }
                _ => 3,
            },
            photon_version: if native {
                photon::fit_version(profile.printer_extension, profile.file_version)
            } else {
                516
            },
            cxdlp_version: 3,
            native_photon: native,
            size_x: profile.size_x,
            size_y: profile.size_y,
            size_z: profile.size_z,
            res_x: profile.res_x,
            res_y: profile.res_y,
            pixel_um: profile.pixel_x_um,
            pixel_um_y: profile.pixel_y_um,
            rotate_180: m3 || catalog::own_rotates(profile.id),
            mirror_x: if m3 { false } else { profile.mirror_x },
            mirror_y: if m3 { false } else { profile.mirror_y },
        };
        machine.extension = machine.format_extension(machine.default_format());
        machine
    }

    /// The file the printer reads itself, when Amber can write it.
    pub fn native_format(self) -> Option<PrintFormat> {
        let format = self.default_format();
        self.reads_format(format).then_some(format)
    }

    /// The container this printer should get unless the user picks another.
    pub fn default_format(self) -> PrintFormat {
        if self.native_photon {
            return PrintFormat::Photon;
        }
        match self.format_name {
            "CTB" | "GKTWO" => PrintFormat::Ctb,
            "ENCRYPTED" => PrintFormat::CtbEncrypted,
            "GOO" => PrintFormat::Goo,
            "PHOTON" | "CBDDLP" => PrintFormat::Cbddlp,
            "PHZ" => PrintFormat::Phz,
            "FDG" => PrintFormat::Fdg,
            "LGS" | "LGS30" | "LGS120" | "LGS4K" => PrintFormat::Lgs,
            "PM4U" | "PM7" | "PM7M" | "PWSZ" | "PP1" | "PP1M" => PrintFormat::AnycubicZip,
            "CXDLP" => PrintFormat::Cxdlp,
            "CXDLPV4" => PrintFormat::CxdlpV4,
            "ZIP" => PrintFormat::ChituZip,
            "KLIPPER" => PrintFormat::KlipperZip,
            "SL1" => PrintFormat::Sl1,
            "CWS" | "RGB" | "XML" => PrintFormat::Cws,
            "NANODLP" => PrintFormat::NanoDlp,
            "OSF" => PrintFormat::Osf,
            "SVGX" => PrintFormat::Svgx,
            "N4" | "N7" => PrintFormat::Anet,
            "JXS" => PrintFormat::Jxs,
            "ZCODEX" => PrintFormat::Zcodex,
            "QDT" => PrintFormat::Qdt,
            "ZCODE" => PrintFormat::Zcode,
            _ => PrintFormat::Sl1,
        }
    }

    pub fn format_extension(self, format: PrintFormat) -> &'static str {
        match format {
            PrintFormat::Photon => {
                if self.native_photon {
                    self.printer_extension
                } else {
                    "pm3m"
                }
            }
            PrintFormat::AnycubicZip => {
                if crate::anycubic_zip::EXTENSIONS.contains(&self.printer_extension) {
                    self.printer_extension
                } else {
                    "pwsz"
                }
            }
            PrintFormat::Ctb | PrintFormat::CtbEncrypted => "ctb",
            PrintFormat::Goo => {
                // The Sonic Mini 8K S reads GOO layers only under its own name.
                if self.printer_extension == "prz" {
                    "prz"
                } else {
                    "goo"
                }
            }
            PrintFormat::Cbddlp => {
                if self.printer_extension == "photon" {
                    "photon"
                } else {
                    "cbddlp"
                }
            }
            PrintFormat::Phz => "phz",
            PrintFormat::Fdg => "fdg",
            PrintFormat::Lgs => {
                if crate::lgs::EXTENSIONS.contains(&self.printer_extension) {
                    self.printer_extension
                } else {
                    "lgs"
                }
            }
            PrintFormat::NanoDlp => "nanodlp",
            PrintFormat::Cws => "cws",
            PrintFormat::Cxdlp => "cxdlp",
            PrintFormat::CxdlpV4 => "cxdlpv4",
            PrintFormat::ChituZip | PrintFormat::KlipperZip => "zip",
            PrintFormat::Sl1 => "sl1",
            PrintFormat::Osf => "osf",
            PrintFormat::Svgx => "svgx",
            PrintFormat::Anet => {
                if crate::anet::EXTENSIONS.contains(&self.printer_extension) {
                    self.printer_extension
                } else {
                    "n7"
                }
            }
            PrintFormat::Jxs => "jxs",
            PrintFormat::Zcodex => "zcodex",
            PrintFormat::Qdt => "qdt",
            PrintFormat::Zcode => "zcode",
        }
    }

    /// True when this container is the one the machine's own slicer writes.
    /// A fallback `.sl1` for a printer that wants another file is not that file.
    pub fn reads_format(self, format: PrintFormat) -> bool {
        match format {
            PrintFormat::Photon => self.native_photon,
            PrintFormat::AnycubicZip => {
                matches!(
                    self.format_name,
                    "PM4U" | "PM7" | "PM7M" | "PWSZ" | "PP1" | "PP1M"
                )
            }
            PrintFormat::Ctb => matches!(self.format_name, "CTB" | "GKTWO"),
            PrintFormat::CtbEncrypted => self.format_name == "ENCRYPTED",
            PrintFormat::Goo => self.format_name == "GOO",
            PrintFormat::Cbddlp => matches!(self.format_name, "PHOTON" | "CBDDLP"),
            PrintFormat::Phz => self.format_name == "PHZ",
            PrintFormat::Fdg => self.format_name == "FDG",
            PrintFormat::Lgs => matches!(self.format_name, "LGS" | "LGS30" | "LGS120" | "LGS4K"),
            PrintFormat::Cws => matches!(self.format_name, "CWS" | "RGB" | "XML"),
            PrintFormat::Cxdlp => self.format_name == "CXDLP",
            PrintFormat::CxdlpV4 => self.format_name == "CXDLPV4",
            PrintFormat::ChituZip => self.format_name == "ZIP",
            PrintFormat::KlipperZip => self.format_name == "KLIPPER",
            PrintFormat::Sl1 => self.format_name == "SL1",
            PrintFormat::NanoDlp => self.format_name == "NANODLP",
            PrintFormat::Osf => self.format_name == "OSF",
            PrintFormat::Svgx => self.format_name == "SVGX",
            PrintFormat::Anet => matches!(self.format_name, "N4" | "N7"),
            PrintFormat::Jxs => self.format_name == "JXS",
            PrintFormat::Zcodex => self.format_name == "ZCODEX",
            PrintFormat::Qdt => self.format_name == "QDT",
            PrintFormat::Zcode => self.format_name == "ZCODE",
        }
    }

    /// The CTB flavour to write. The catalog's file version picks it for a
    /// Chitu printer; any other printer gets the widely read version 3, or
    /// encrypted version 4.
    pub fn ctb_kind(self, format: PrintFormat) -> CtbKind {
        if format == PrintFormat::CtbEncrypted {
            return CtbKind::Encrypted(self.ctb_version.clamp(4, 5));
        }
        if format == PrintFormat::Cbddlp {
            return CtbKind::Cbddlp(self.ctb_version.clamp(1, 2));
        }
        if self.format_name == "GKTWO" {
            return CtbKind::GkTwo;
        }
        CtbKind::Classic(self.ctb_version.clamp(2, 5))
    }

    /// The Photon Workshop version a file with this machine's suffix gets.
    pub fn photon_file_version(self) -> u32 {
        photon::fit_version(
            self.format_extension(PrintFormat::Photon),
            self.photon_version,
        )
    }

    pub fn pixel_mm(self) -> f32 {
        self.pixel_um / 1000.0
    }

    pub fn pixel_mm_y(self) -> f32 {
        self.pixel_um_y / 1000.0
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PrintSettings {
    pub resin: String,
    pub layer_mm: f32,
    pub exposure_s: f32,
    pub bottom_exposure_s: f32,
    pub bottom_layers: u32,
    pub transition_layers: u32,
    pub light_off_s: f32,
    /// Wait after the lift, before the cure. Added to the file's light-off.
    #[serde(default)]
    pub rest_before_s: f32,
    /// Wait at the top of the lift, before the retract. Added to the
    /// light-off in files that have no rest times of their own.
    #[serde(default)]
    pub rest_after_lift_s: f32,
    pub lift_mm: f32,
    pub lift_speed: f32,
    pub retract_speed: f32,
    pub bottom_lift_mm: f32,
    pub bottom_lift_speed: f32,
    pub bottom_retract_speed: f32,
    /// 1, 2, 4, or 8. 1 is a hard edge.
    pub anti_alias: u8,
    /// Extra box blur in pixels. Zero leaves the anti-aliased edge alone.
    #[serde(default)]
    pub image_blur: u8,
    pub density_g_ml: f32,
    /// Positive grows the solid (and shrinks holes). Millimetres.
    #[serde(default)]
    pub xy_offset_mm: f32,
    /// Extra inset on the bottom layers, against elephant's foot.
    #[serde(default)]
    pub elephant_foot_mm: f32,
    /// How much the resin shrinks in XY. The slice is scaled up to match.
    #[serde(default)]
    pub shrink_xy_pct: f32,
    /// How much the resin shrinks in Z.
    #[serde(default)]
    pub shrink_z_pct: f32,
    /// Currency per litre. Zero hides the cost.
    #[serde(default)]
    pub price_per_liter: f32,
    /// Close a one-pixel crack. Modeled holes stay open.
    #[serde(default)]
    pub fill_voids: bool,
}

impl Default for PrintSettings {
    fn default() -> Self {
        Self::from_preset(&RESIN_PRESETS[0])
    }
}

impl PrintSettings {
    pub fn from_preset(preset: &ResinPreset) -> Self {
        Self {
            resin: preset.name.to_string(),
            layer_mm: preset.layer_mm,
            exposure_s: preset.exposure_s,
            bottom_exposure_s: preset.bottom_exposure_s,
            bottom_layers: preset.bottom_layers,
            transition_layers: 0,
            light_off_s: preset.light_off_s,
            rest_before_s: 0.0,
            rest_after_lift_s: 0.0,
            lift_mm: preset.lift_mm,
            lift_speed: preset.lift_speed,
            retract_speed: preset.retract_speed,
            bottom_lift_mm: preset.lift_mm,
            bottom_lift_speed: preset.lift_speed,
            bottom_retract_speed: preset.retract_speed,
            anti_alias: 4,
            image_blur: 0,
            density_g_ml: 1.10,
            xy_offset_mm: 0.0,
            elephant_foot_mm: 0.0,
            shrink_xy_pct: 0.0,
            shrink_z_pct: 0.0,
            price_per_liter: 0.0,
            fill_voids: false,
        }
    }

    /// The printer's own lift and light-off, as its maker ships them.
    pub fn follow_printer(&mut self, profile: &PrinterProfile) {
        self.light_off_s = profile.light_off_s;
        self.lift_mm = profile.lift_mm.max(1.0);
        self.lift_speed = profile.lift_speed;
        self.retract_speed = profile.retract_speed;
        self.bottom_lift_mm = self.lift_mm;
        self.bottom_lift_speed = profile.lift_speed;
        self.bottom_retract_speed = profile.retract_speed;
    }

    /// The bottle's density, and its published times on this printer at the
    /// nearest layer height. Returns the row used; with none, the times stay
    /// as they are.
    pub fn follow_resin(
        &mut self,
        resin: &Resin,
        machine_id: &str,
    ) -> Option<&'static ResinProfile> {
        self.resin = resin.name.to_string();
        self.density_g_ml = resin.density_g_ml;
        let profile = resins::profile_for(resin.id, machine_id, self.layer_mm)?;
        self.layer_mm = profile.layer_mm;
        self.exposure_s = profile.exposure_s;
        self.bottom_exposure_s = profile.bottom_exposure_s;
        self.bottom_layers = profile.bottom_layers;
        self.light_off_s = profile.light_off_s;
        self.lift_mm = profile.lift_mm;
        self.lift_speed = profile.lift_speed;
        self.retract_speed = profile.retract_speed;
        self.bottom_lift_mm = profile.lift_mm;
        self.bottom_lift_speed = profile.lift_speed;
        self.bottom_retract_speed = profile.retract_speed;
        Some(profile)
    }

    pub fn sanitized(&self) -> Self {
        let mut s = self.clone();
        s.layer_mm = s.layer_mm.clamp(0.01, 0.20);
        s.exposure_s = s.exposure_s.clamp(0.5, 30.0);
        s.bottom_exposure_s = s.bottom_exposure_s.clamp(1.0, 120.0);
        s.bottom_layers = s.bottom_layers.clamp(1, 30);
        s.transition_layers = s.transition_layers.min(40);
        s.light_off_s = s.light_off_s.clamp(0.0, 30.0);
        s.rest_before_s = s.rest_before_s.clamp(0.0, 30.0);
        s.rest_after_lift_s = s.rest_after_lift_s.clamp(0.0, 30.0);
        s.lift_mm = s.lift_mm.clamp(1.0, 20.0);
        s.bottom_lift_mm = s.bottom_lift_mm.clamp(1.0, 20.0);
        s.lift_speed = s.lift_speed.clamp(0.2, 10.0);
        s.retract_speed = s.retract_speed.clamp(0.2, 10.0);
        s.bottom_lift_speed = s.bottom_lift_speed.clamp(0.2, 10.0);
        s.bottom_retract_speed = s.bottom_retract_speed.clamp(0.2, 10.0);
        s.anti_alias = match s.anti_alias {
            2 => 2,
            4 => 4,
            8 => 8,
            _ => 1,
        };
        s.image_blur = s.image_blur.min(4);
        s.density_g_ml = s.density_g_ml.clamp(0.8, 2.0);
        s.xy_offset_mm = s.xy_offset_mm.clamp(-1.0, 1.0);
        s.elephant_foot_mm = s.elephant_foot_mm.clamp(0.0, 1.0);
        s.shrink_xy_pct = s.shrink_xy_pct.clamp(-2.0, 8.0);
        s.shrink_z_pct = s.shrink_z_pct.clamp(-2.0, 8.0);
        s.price_per_liter = s.price_per_liter.clamp(0.0, 500.0);
        s
    }
}

#[derive(Clone, Copy)]
pub struct ResinPreset {
    pub name: &'static str,
    pub layer_mm: f32,
    pub exposure_s: f32,
    pub light_off_s: f32,
    pub bottom_exposure_s: f32,
    pub bottom_layers: u32,
    pub lift_mm: f32,
    pub lift_speed: f32,
    pub retract_speed: f32,
}

/// Anycubic's published Photon M3 Max table (store guide, Nov 2023).
/// These are starting points. A RERF on the bottle in the vat is the real calibration.
pub const RESIN_PRESETS: &[ResinPreset] = &[
    ResinPreset {
        name: "Colored UV",
        layer_mm: 0.05,
        exposure_s: 3.0,
        light_off_s: 2.5,
        bottom_exposure_s: 50.0,
        bottom_layers: 6,
        lift_mm: 10.0,
        lift_speed: 2.0,
        retract_speed: 3.0,
    },
    ResinPreset {
        name: "Plant-Based",
        layer_mm: 0.05,
        exposure_s: 3.0,
        light_off_s: 2.5,
        bottom_exposure_s: 50.0,
        bottom_layers: 6,
        lift_mm: 10.0,
        lift_speed: 2.0,
        retract_speed: 3.0,
    },
    ResinPreset {
        name: "DLP Craftsman",
        layer_mm: 0.05,
        exposure_s: 2.0,
        light_off_s: 2.5,
        bottom_exposure_s: 35.0,
        bottom_layers: 6,
        lift_mm: 8.0,
        lift_speed: 3.0,
        retract_speed: 4.0,
    },
    ResinPreset {
        name: "UV Tough",
        layer_mm: 0.05,
        exposure_s: 3.0,
        light_off_s: 2.5,
        bottom_exposure_s: 50.0,
        bottom_layers: 6,
        lift_mm: 10.0,
        lift_speed: 2.0,
        retract_speed: 3.0,
    },
    ResinPreset {
        name: "Water-Wash+",
        layer_mm: 0.05,
        exposure_s: 3.0,
        light_off_s: 2.5,
        bottom_exposure_s: 50.0,
        bottom_layers: 6,
        lift_mm: 10.0,
        lift_speed: 2.0,
        retract_speed: 3.0,
    },
    ResinPreset {
        name: "ABS-Like+",
        layer_mm: 0.05,
        exposure_s: 3.0,
        light_off_s: 2.5,
        bottom_exposure_s: 35.0,
        bottom_layers: 6,
        lift_mm: 10.0,
        lift_speed: 2.0,
        retract_speed: 2.0,
    },
    ResinPreset {
        name: "ABS-Like Pro",
        layer_mm: 0.05,
        exposure_s: 3.0,
        light_off_s: 2.5,
        bottom_exposure_s: 35.0,
        bottom_layers: 6,
        lift_mm: 10.0,
        lift_speed: 2.0,
        retract_speed: 3.0,
    },
    ResinPreset {
        name: "High Clear",
        layer_mm: 0.05,
        exposure_s: 4.5,
        light_off_s: 2.5,
        bottom_exposure_s: 30.0,
        bottom_layers: 6,
        lift_mm: 10.0,
        lift_speed: 2.0,
        retract_speed: 3.0,
    },
];

impl PrintSettings {
    /// The wait the Photon file can store. Rest before the cure and rest
    /// after the lift are folded in once, so the time estimate and the
    /// exported light-off describe the same pause.
    pub fn wait_s(&self) -> f32 {
        self.light_off_s + self.rest_before_s + self.rest_after_lift_s
    }
}

pub fn layer_motion(settings: &PrintSettings, index: u32) -> (f32, f32, f32, f32) {
    let s = settings;
    if index < s.bottom_layers {
        return (
            s.bottom_exposure_s,
            s.bottom_lift_mm,
            s.bottom_lift_speed,
            s.bottom_retract_speed,
        );
    }
    let exposure = if s.transition_layers > 0 && index < s.bottom_layers + s.transition_layers {
        let t = (index - s.bottom_layers + 1) as f32 / (s.transition_layers as f32 + 1.0);
        s.bottom_exposure_s + (s.exposure_s - s.bottom_exposure_s) * t
    } else {
        s.exposure_s
    };
    (exposure, s.lift_mm, s.lift_speed, s.retract_speed)
}

pub fn move_seconds(lift_mm: f32, lift_speed: f32, retract_speed: f32, light_off: f32) -> f32 {
    light_off + lift_mm / lift_speed.max(0.05) + lift_mm / retract_speed.max(0.05)
}
