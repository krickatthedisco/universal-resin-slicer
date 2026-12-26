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
    /// True when files of this kind say how bright the UV light is, so the
    /// light power settings reach the printer.
    pub fn keeps_light_power(self) -> bool {
        matches!(
            self,
            PrintFormat::Ctb
                | PrintFormat::CtbEncrypted
                | PrintFormat::Goo
                | PrintFormat::Cbddlp
                | PrintFormat::Phz
                | PrintFormat::Fdg
                | PrintFormat::NanoDlp
                | PrintFormat::Cws
                | PrintFormat::Cxdlp
                | PrintFormat::CxdlpV4
                | PrintFormat::ChituZip
                | PrintFormat::KlipperZip
                | PrintFormat::Osf
                | PrintFormat::Jxs
                | PrintFormat::Zcode
        )
    }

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

    /// True when the file gives every layer its own height or position and
    /// its own time, so it can carry variable layer heights. The rest keep
    /// one layer height in the header and step by it, or, like ZCODEX, one
    /// time for every layer after the bottom ones.
    pub fn keeps_layer_heights(self) -> bool {
        !matches!(
            self,
            Self::Lgs
                | Self::NanoDlp
                | Self::Cxdlp
                | Self::Sl1
                | Self::Osf
                | Self::Svgx
                | Self::Anet
                | Self::Qdt
                | Self::Zcodex
        )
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
    /// GOO version to write: 51 for the Jupiter 2, which reads no other,
    /// else 30.
    pub goo_version: u32,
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
            goo_version: if profile.format_name == "GOO" && profile.file_version == 51 {
                51
            } else {
                30
            },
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

    /// True when a file of `format` for this printer keeps each layer's
    /// wait before the cure, so a longer one on the first layers reaches
    /// the printer.
    pub fn keeps_first_rest(self, format: PrintFormat) -> bool {
        match format {
            PrintFormat::Ctb => self.ctb_kind(format).version() >= 3,
            PrintFormat::CtbEncrypted
            | PrintFormat::Goo
            | PrintFormat::CxdlpV4
            | PrintFormat::ChituZip
            | PrintFormat::KlipperZip
            | PrintFormat::Cws
            | PrintFormat::Jxs
            | PrintFormat::Zcode => true,
            _ => false,
        }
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

    /// What a file of `format` for this printer keeps of the lift: two
    /// stages, each layer's own, or one lift for the whole print.
    pub fn lift_support(self, format: PrintFormat) -> LiftSupport {
        match format {
            // Version 3 stores each layer's lift; version 4 adds the second
            // stages (Chitu's TSMC).
            PrintFormat::Ctb => {
                let v = self.ctb_kind(format).version();
                LiftSupport {
                    two_stage: v >= 4,
                    per_layer: v >= 3,
                    per_layer_two_stage: v >= 4,
                }
            }
            PrintFormat::CtbEncrypted | PrintFormat::Goo | PrintFormat::CxdlpV4 => LiftSupport::ALL,
            // The stages are global, and each layer's lift is one height and
            // one speed: per layer only while the lift is one stage.
            PrintFormat::Photon => LiftSupport {
                two_stage: self.photon_file_version() >= 516,
                per_layer: true,
                per_layer_two_stage: false,
            },
            PrintFormat::AnycubicZip => LiftSupport {
                two_stage: true,
                per_layer: true,
                per_layer_two_stage: false,
            },
            // Scripts move the plate themselves, one command per stage.
            PrintFormat::ChituZip
            | PrintFormat::KlipperZip
            | PrintFormat::Cws
            | PrintFormat::Jxs
            | PrintFormat::Zcode
            | PrintFormat::Zcodex => LiftSupport::ALL,
            _ => LiftSupport::NONE,
        }
    }

    /// True when a file of `format` for this printer can cure a layer in
    /// steps, as models with their own exposure need: it keeps each
    /// layer's own position, exposure and lift, so steps can share a
    /// height and stay put between them. Photon Workshop files count
    /// layer heights rather than positions, and Anycubic printers have
    /// their own exposure test instead.
    pub fn stacks_exposures(self, format: PrintFormat) -> bool {
        !matches!(format, PrintFormat::Photon | PrintFormat::AnycubicZip)
            && format.keeps_layer_heights()
            && self.lift_support(format).per_layer
    }

    pub fn pixel_mm(self) -> f32 {
        self.pixel_um / 1000.0
    }

    pub fn pixel_mm_y(self) -> f32 {
        self.pixel_um_y / 1000.0
    }
}

fn default_aa_exclude_supports() -> bool {
    true
}

fn yes() -> bool {
    true
}

fn one() -> f32 {
    1.0
}

fn full_pct() -> u8 {
    100
}

fn match_outer() -> f32 {
    -1.0
}

fn default_min_wall_mm() -> f32 {
    0.15
}

fn default_first_rest_height_mm() -> f32 {
    0.8
}

/// What elephant's foot compensation does to the edge of the first layers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum FootMode {
    /// Pulls the edge in, so the extra light of the burn-in layers spreads
    /// it back out to where it belongs.
    #[default]
    #[serde(rename = "erode")]
    Erode,
    /// Keeps the edge where it is and lights a band along it more dimly,
    /// which keeps fine detail the inset would take away.
    #[serde(rename = "dim")]
    Dim,
    /// Pulls the edge in halfway and lights the rest of the band dimly.
    #[serde(rename = "hybrid")]
    Hybrid,
}

impl FootMode {
    pub const ALL: [FootMode; 3] = [FootMode::Erode, FootMode::Dim, FootMode::Hybrid];

    pub fn label(self) -> &'static str {
        match self {
            FootMode::Erode => "Inset",
            FootMode::Dim => "Dim edge",
            FootMode::Hybrid => "Both",
        }
    }
}

/// How elephant's foot compensation fades out after the bottom layers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum FootTaper {
    /// Full on the bottom layers, then easing out over the transition
    /// layers as their exposure comes down, with no step where it stops.
    #[default]
    #[serde(rename = "smooth")]
    Smooth,
    /// Falls off evenly over the transition layers.
    #[serde(rename = "linear")]
    Linear,
    /// The bottom layers only, stopping at once.
    #[serde(rename = "bottom_only")]
    BottomOnly,
}

impl FootTaper {
    pub const ALL: [FootTaper; 3] = [FootTaper::Smooth, FootTaper::Linear, FootTaper::BottomOnly];

    pub fn label(self) -> &'static str {
        match self {
            FootTaper::Smooth => "Ease out",
            FootTaper::Linear => "Even",
            FootTaper::BottomOnly => "Bottom only",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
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
    /// A longer wait before the cure on the first layers, while the resin
    /// the plate pressed out is still flowing away, easing back to
    /// `rest_before_s` by `bottom_rest_height_mm`. Curing before it settles
    /// sets a lip around the base. 0 keeps `rest_before_s` throughout.
    #[serde(default)]
    pub bottom_rest_before_s: f32,
    #[serde(default = "default_first_rest_height_mm")]
    pub bottom_rest_height_mm: f32,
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
    /// Keep supports sharp (no anti-aliasing, blur, or XY inset) for stronger tips and fins.
    #[serde(default = "default_aa_exclude_supports")]
    pub aa_exclude_supports: bool,
    /// Hard edges on the bottom layers: no anti-aliasing or blur, which the
    /// long burn-in exposure would only cure into a soft rim.
    #[serde(default = "yes")]
    pub aa_exclude_bottom: bool,
    /// The dimmest grey an edge pixel is lit with (0 to 240). Grey below
    /// the resin's cure threshold gels into loose film instead of edge.
    #[serde(default)]
    pub aa_gray_floor: u8,
    /// The curve from how much of a pixel the part covers to its grey above
    /// the floor: under 1 lifts faint edge pixels, over 1 lowers them.
    #[serde(default = "one")]
    pub aa_gamma: f32,
    /// Grey at or below this is not lit at all (0 keeps every edge pixel).
    #[serde(default)]
    pub aa_heal_cutoff: u8,
    /// How bright the model is lit on normal layers, in percent of full.
    /// Dims the model only; supports stay at full strength.
    #[serde(default = "full_pct")]
    pub image_gray_pct: u8,
    /// A smooth (Gaussian) blur in place of the box blur.
    #[serde(default)]
    pub blur_smooth: bool,
    pub density_g_ml: f32,
    /// Positive grows the solid (and shrinks holes). Millimetres.
    #[serde(default)]
    pub xy_offset_mm: f32,
    /// Extra inset on the bottom layers, against elephant's foot.
    #[serde(default)]
    pub elephant_foot_mm: f32,
    /// Inset the edge, dim it, or both.
    #[serde(default)]
    pub elephant_foot_mode: FootMode,
    /// The same for the edges of holes; below zero, as much as the outside.
    #[serde(default = "match_outer")]
    pub elephant_foot_inner_mm: f32,
    /// How the compensation fades out after the bottom layers.
    #[serde(default)]
    pub elephant_foot_taper: FootTaper,
    /// Layers the compensation reaches up to; 0 is the bottom and transition layers.
    #[serde(default)]
    pub elephant_foot_layers: u32,
    /// How bright a dimmed edge is lit, in percent; 0 follows the normal
    /// exposure over the layer's own.
    #[serde(default)]
    pub elephant_foot_dim_pct: f32,
    /// The narrowest a feature of the first layers is kept, however far the
    /// compensation pulls the edge in; 0 lets thin features go.
    #[serde(default = "default_min_wall_mm")]
    pub elephant_foot_min_wall_mm: f32,
    /// Leave supports, rafts and their feet out of the compensation, so
    /// what holds the print to the plate keeps its full size.
    #[serde(default = "yes")]
    pub elephant_foot_exclude_supports: bool,
    /// UV light power on normal layers, in percent, for files that store it.
    #[serde(default = "full_pct")]
    pub light_pwm_pct: u8,
    /// UV light power on the bottom layers, in percent.
    #[serde(default = "full_pct")]
    pub bottom_light_pwm_pct: u8,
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
    /// The first part of the lift, taken slowly at `peel_speed` to peel the
    /// layer off the film; the rest goes at `lift_speed`. Zero lifts at one
    /// speed. Chitu calls this two-stage motion (TSMC).
    #[serde(default)]
    pub peel_mm: f32,
    #[serde(default)]
    pub peel_speed: f32,
    /// The last part of the way down, taken slowly at `approach_speed` so
    /// the plate settles onto the resin; the rest goes at `retract_speed`.
    /// Zero retracts at one speed.
    #[serde(default)]
    pub approach_mm: f32,
    #[serde(default)]
    pub approach_speed: f32,
    #[serde(default)]
    pub bottom_peel_mm: f32,
    #[serde(default)]
    pub bottom_peel_speed: f32,
    #[serde(default)]
    pub bottom_approach_mm: f32,
    #[serde(default)]
    pub bottom_approach_speed: f32,
    /// Lift each normal layer by its area: the largest layer of the print
    /// gets the full lift, a tiny one `small_lift_mm` at `small_lift_speed`.
    #[serde(default)]
    pub dynamic_lift: bool,
    #[serde(default)]
    pub small_lift_mm: f32,
    #[serde(default)]
    pub small_lift_speed: f32,
    /// Thin layers where the model's surface is shallow and thick ones up
    /// its upright walls, between `min_layer_mm` and `max_layer_mm`. The
    /// bottom and transition layers keep `layer_mm`.
    #[serde(default)]
    pub variable_layers: bool,
    #[serde(default = "default_min_layer_mm")]
    pub min_layer_mm: f32,
    #[serde(default = "default_max_layer_mm")]
    pub max_layer_mm: f32,
    /// How closely variable layers follow slopes: 0 favours speed, 1 detail.
    #[serde(default = "default_layer_detail")]
    pub layer_detail: f32,
    /// How deep the light reaches into the resin before it fades to a
    /// third: the slope of the resin's working curve. A layer `d` mm thicker
    /// than `layer_mm` gets its exposure times e^(d / cure_depth_mm).
    #[serde(default = "default_cure_depth_mm")]
    pub cure_depth_mm: f32,
}

fn default_min_layer_mm() -> f32 {
    0.02
}

fn default_max_layer_mm() -> f32 {
    0.1
}

fn default_layer_detail() -> f32 {
    0.5
}

/// The median of the resin tables that list one bottle at two heights:
/// a 0.10 mm layer takes about 1.4 times the light of a 0.05 mm one.
pub const DEFAULT_CURE_DEPTH_MM: f32 = 0.15;

fn default_cure_depth_mm() -> f32 {
    DEFAULT_CURE_DEPTH_MM
}

/// One layer's trip up off the film and back down to the next layer.
///
/// `lift_mm` is the whole height. With a slow peel the first `peel_mm` go
/// at `peel_speed` and the rest at `lift_speed`; with a slow approach the
/// last `approach_mm` of the way down go at `approach_speed`, after the rest
/// at `retract_speed`. Zero for either leaves that way in one stage. Speeds
/// are mm/s.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Move {
    pub lift_mm: f32,
    pub lift_speed: f32,
    pub peel_mm: f32,
    pub peel_speed: f32,
    pub retract_speed: f32,
    pub approach_mm: f32,
    pub approach_speed: f32,
}

/// Which part of a trip a move is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Leg {
    Peel,
    Lift,
    Retract,
    Approach,
}

impl Move {
    pub fn one_stage(lift_mm: f32, lift_speed: f32, retract_speed: f32) -> Self {
        Self {
            lift_mm,
            lift_speed,
            peel_mm: 0.0,
            peel_speed: lift_speed,
            retract_speed,
            approach_mm: 0.0,
            approach_speed: retract_speed,
        }
    }

    /// The same trip with the speed of a slow part that is not there set
    /// to the speed that takes its place, so equal trips compare equal.
    /// No trip at all: the next layer cures where this one did, at the
    /// same speeds should a printer lift anyway.
    pub fn stay(self) -> Self {
        Self {
            lift_mm: 0.0,
            peel_mm: 0.0,
            approach_mm: 0.0,
            ..self
        }
        .canonical()
    }

    pub fn canonical(mut self) -> Self {
        if self.peel() <= 0.0 {
            self.peel_mm = 0.0;
            self.peel_speed = self.lift_speed;
        }
        if self.approach() <= 0.0 {
            self.approach_mm = 0.0;
            self.approach_speed = self.retract_speed;
        }
        self
    }

    /// The slow first part of the lift, at most the whole lift.
    pub fn peel(&self) -> f32 {
        self.peel_mm.clamp(0.0, self.lift_mm.max(0.0))
    }

    /// The slow last part of the way down, at most the whole way.
    pub fn approach(&self) -> f32 {
        self.approach_mm.clamp(0.0, self.lift_mm.max(0.0))
    }

    pub fn two_stage(&self) -> bool {
        self.peel() > 0.0 || self.approach() > 0.0
    }

    /// The lift as two stages of (height, speed), in the order the printer
    /// takes them. The second is zero high when the lift is one stage.
    pub fn lift_stages(&self) -> [(f32, f32); 2] {
        let peel = self.peel();
        if peel > 0.0 {
            [
                (peel, self.peel_speed),
                (self.lift_mm - peel, self.lift_speed),
            ]
        } else {
            [(self.lift_mm, self.lift_speed), (0.0, self.lift_speed)]
        }
    }

    /// The way down as two stages of (height, speed): the fast part, then
    /// the slow approach. The second is zero high when it is one stage.
    pub fn retract_stages(&self) -> [(f32, f32); 2] {
        let slow = self.approach();
        if slow > 0.0 {
            [
                (self.lift_mm - slow, self.retract_speed),
                (slow, self.approach_speed),
            ]
        } else {
            [
                (self.lift_mm, self.retract_speed),
                (0.0, self.retract_speed),
            ]
        }
    }

    /// The trip a file describes as two lift stages and two retract stages
    /// of (height, mm/s), in the order the printer takes them: the inverse
    /// of [`Move::lift_stages`] and [`Move::retract_stages`]. A file that
    /// keeps one stage has zero second heights. The lift's height is the
    /// two lift stages together; the way down covers the same height, its
    /// second stage being the slow approach.
    pub fn from_stages(lift: [(f32, f32); 2], retract: [(f32, f32); 2]) -> Self {
        let speed = |v: f32, or: f32| if v > 0.0 { v } else { or };
        let [(l1, u1), (l2, u2)] = lift.map(|(mm, v)| (mm.max(0.0), v));
        let [(r1, d1), (r2, d2)] = retract.map(|(mm, v)| (mm.max(0.0), v));
        let up = speed(u1, speed(u2, 1.0));
        let down = speed(d1, speed(d2, up));
        let lift_mm = l1 + l2;
        let mut m = Self::one_stage(lift_mm, up, down);
        if l1 > 0.0 && l2 > 0.0 && speed(u2, up) != up {
            m.peel_mm = l1;
            m.peel_speed = up;
            m.lift_speed = speed(u2, up);
        } else if l1 <= 0.0 {
            m.lift_speed = speed(u2, up);
        }
        let slow = r2.min(lift_mm);
        if slow > 0.0 && speed(d2, down) != down {
            if r1 > 0.0 || slow < lift_mm {
                m.approach_mm = slow;
                m.approach_speed = speed(d2, down);
            } else {
                // All of the way down at the second speed.
                m.retract_speed = speed(d2, down);
            }
        }
        m.canonical()
    }

    /// Seconds up and back down.
    pub fn seconds(&self) -> f32 {
        let leg = |(mm, speed): (f32, f32)| {
            if mm > 0.0 { mm / speed.max(0.05) } else { 0.0 }
        };
        self.lift_stages()
            .into_iter()
            .chain(self.retract_stages())
            .map(leg)
            .sum()
    }

    /// The same trip in one stage each way, for a file that holds one: the
    /// whole height at the slower speed, so the peel is never faster than
    /// asked.
    pub fn single(&self) -> Self {
        let up = if self.peel() > 0.0 {
            self.lift_speed.min(self.peel_speed)
        } else {
            self.lift_speed
        };
        let down = if self.approach() > 0.0 {
            self.retract_speed.min(self.approach_speed)
        } else {
            self.retract_speed
        };
        Self::one_stage(self.lift_mm, up, down)
    }

    /// Up from `from` to `top`, then down to `to`, split where the slow
    /// parts begin and end: (height to move to, mm/s, which leg).
    pub fn path(&self, from: f32, top: f32, to: f32) -> Vec<(f32, f32, Leg)> {
        const EPS: f32 = 1e-4;
        let mut legs = Vec::with_capacity(4);
        let peel = self.peel();
        if peel > 0.0 && from + peel < top - EPS {
            legs.push((from + peel, self.peel_speed, Leg::Peel));
            legs.push((top, self.lift_speed, Leg::Lift));
        } else if peel > 0.0 {
            legs.push((top, self.peel_speed, Leg::Peel));
        } else {
            legs.push((top, self.lift_speed, Leg::Lift));
        }
        let slow = self.approach();
        if slow > 0.0 && top - slow > to + EPS {
            legs.push((to + slow, self.retract_speed, Leg::Retract));
            legs.push((to, self.approach_speed, Leg::Approach));
        } else if slow > 0.0 {
            legs.push((to, self.approach_speed, Leg::Approach));
        } else {
            legs.push((to, self.retract_speed, Leg::Retract));
        }
        legs
    }
}

/// What a print file keeps of the lift.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LiftSupport {
    /// A slow first part of the lift and a slow last part of the way down.
    pub two_stage: bool,
    /// Its own lift for each layer.
    pub per_layer: bool,
    /// Both at once. Anycubic's files keep the stages for the whole print,
    /// so a two-stage print there lifts every layer alike.
    pub per_layer_two_stage: bool,
}

impl LiftSupport {
    pub const NONE: Self = Self {
        two_stage: false,
        per_layer: false,
        per_layer_two_stage: false,
    };
    pub const ALL: Self = Self {
        two_stage: true,
        per_layer: true,
        per_layer_two_stage: true,
    };

    /// The trip a layer gets in the file: `wanted` is its own, `global` the
    /// bottom or normal one every layer of its kind shares.
    pub fn written(self, wanted: Move, global: Move) -> Move {
        let two = self.two_stage && (global.two_stage() || wanted.two_stage());
        let own = self.per_layer && (!two || self.per_layer_two_stage);
        let m = if own { wanted } else { global };
        if self.two_stage { m } else { m.single() }
    }

    /// The global trip as the file keeps it.
    pub fn global(self, global: Move) -> Move {
        if self.two_stage {
            global
        } else {
            global.single()
        }
    }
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
            bottom_rest_before_s: 0.0,
            bottom_rest_height_mm: default_first_rest_height_mm(),
            lift_mm: preset.lift_mm,
            lift_speed: preset.lift_speed,
            retract_speed: preset.retract_speed,
            bottom_lift_mm: preset.lift_mm,
            bottom_lift_speed: preset.lift_speed,
            bottom_retract_speed: preset.retract_speed,
            anti_alias: 4,
            image_blur: 0,
            aa_exclude_supports: true,
            aa_exclude_bottom: true,
            aa_gray_floor: 0,
            aa_gamma: 1.0,
            aa_heal_cutoff: 0,
            image_gray_pct: 100,
            blur_smooth: false,
            density_g_ml: 1.10,
            xy_offset_mm: 0.0,
            elephant_foot_mm: 0.0,
            elephant_foot_mode: FootMode::Erode,
            elephant_foot_inner_mm: -1.0,
            elephant_foot_taper: FootTaper::Smooth,
            elephant_foot_layers: 0,
            elephant_foot_dim_pct: 0.0,
            elephant_foot_min_wall_mm: default_min_wall_mm(),
            elephant_foot_exclude_supports: true,
            light_pwm_pct: 100,
            bottom_light_pwm_pct: 100,
            shrink_xy_pct: 0.0,
            shrink_z_pct: 0.0,
            price_per_liter: 0.0,
            fill_voids: false,
            peel_mm: 0.0,
            peel_speed: preset.lift_speed,
            approach_mm: 0.0,
            approach_speed: preset.retract_speed,
            bottom_peel_mm: 0.0,
            bottom_peel_speed: preset.lift_speed,
            bottom_approach_mm: 0.0,
            bottom_approach_speed: preset.retract_speed,
            dynamic_lift: false,
            small_lift_mm: (preset.lift_mm * 0.5).max(1.0),
            small_lift_speed: (preset.lift_speed * 2.0).min(FAST_MM_S),
            variable_layers: false,
            min_layer_mm: default_min_layer_mm(),
            max_layer_mm: default_max_layer_mm(),
            layer_detail: default_layer_detail(),
            cure_depth_mm: DEFAULT_CURE_DEPTH_MM,
        }
    }

    /// The printer's own lift and light-off, as its maker ships them.
    pub fn follow_printer(&mut self, profile: &PrinterProfile) {
        let two = self.two_stage();
        self.set_two_stage(false);
        self.light_off_s = profile.light_off_s;
        self.lift_mm = profile.lift_mm.max(1.0);
        self.lift_speed = profile.lift_speed;
        self.retract_speed = profile.retract_speed;
        self.bottom_lift_mm = self.lift_mm;
        self.bottom_lift_speed = profile.lift_speed;
        self.bottom_retract_speed = profile.retract_speed;
        self.set_two_stage(two);
    }

    /// True when any lift or retract is split into a slow and a fast part.
    pub fn two_stage(&self) -> bool {
        [
            self.peel_mm,
            self.approach_mm,
            self.bottom_peel_mm,
            self.bottom_approach_mm,
        ]
        .iter()
        .any(|&mm| mm > 0.0)
    }

    /// Split each lift into a slow peel and a fast rest, and each retract
    /// into a fast part and a slow approach, or put them back to one speed.
    ///
    /// Turning it on keeps the one-stage speed for the first and last
    /// 2 mm, which is the speed the layer was known to peel at, and doubles
    /// it in between, up to 6 mm/s. Turning it off goes back to the slower
    /// speed for the whole way.
    pub fn set_two_stage(&mut self, on: bool) {
        if on == self.two_stage() {
            return;
        }
        let normal = (
            self.lift_mm,
            &mut self.lift_speed,
            &mut self.peel_mm,
            &mut self.peel_speed,
            &mut self.retract_speed,
            &mut self.approach_mm,
            &mut self.approach_speed,
        );
        let bottom = (
            self.bottom_lift_mm,
            &mut self.bottom_lift_speed,
            &mut self.bottom_peel_mm,
            &mut self.bottom_peel_speed,
            &mut self.bottom_retract_speed,
            &mut self.bottom_approach_mm,
            &mut self.bottom_approach_speed,
        );
        for (lift, up, peel, peel_speed, down, approach, approach_speed) in [normal, bottom] {
            if on {
                let slow = SLOW_PART_MM.min(lift * 0.5);
                *peel = slow;
                *peel_speed = *up;
                *up = (*up * 2.0).min(FAST_MM_S).max(*up);
                *approach = slow;
                *approach_speed = *down;
                *down = (*down * 2.0).min(FAST_MM_S).max(*down);
            } else {
                if *peel > 0.0 {
                    *up = up.min(*peel_speed);
                }
                if *approach > 0.0 {
                    *down = down.min(*approach_speed);
                }
                *peel = 0.0;
                *approach = 0.0;
            }
        }
    }

    /// These settings with every lift and retract in one stage, at the
    /// slower speed: what a file that keeps one lift speed gets.
    pub fn one_stage(&self) -> Self {
        let mut s = self.clone();
        s.set_two_stage(false);
        s
    }

    /// A layer's bottom or normal trip, before dynamic lift.
    pub fn layer_move(&self, index: u32) -> Move {
        self.stored_move(index).canonical()
    }

    /// Take the bottom layers' and the normal layers' trips from a file.
    pub fn set_moves(&mut self, bottom: Move, normal: Move) {
        let (b, n) = (bottom.canonical(), normal.canonical());
        self.bottom_lift_mm = b.lift_mm;
        self.bottom_lift_speed = b.lift_speed;
        self.bottom_peel_mm = b.peel_mm;
        self.bottom_peel_speed = b.peel_speed;
        self.bottom_retract_speed = b.retract_speed;
        self.bottom_approach_mm = b.approach_mm;
        self.bottom_approach_speed = b.approach_speed;
        self.lift_mm = n.lift_mm;
        self.lift_speed = n.lift_speed;
        self.peel_mm = n.peel_mm;
        self.peel_speed = n.peel_speed;
        self.retract_speed = n.retract_speed;
        self.approach_mm = n.approach_mm;
        self.approach_speed = n.approach_speed;
    }

    fn stored_move(&self, index: u32) -> Move {
        if index < self.bottom_layers {
            Move {
                lift_mm: self.bottom_lift_mm,
                lift_speed: self.bottom_lift_speed,
                peel_mm: self.bottom_peel_mm,
                peel_speed: self.bottom_peel_speed,
                retract_speed: self.bottom_retract_speed,
                approach_mm: self.bottom_approach_mm,
                approach_speed: self.bottom_approach_speed,
            }
        } else {
            Move {
                lift_mm: self.lift_mm,
                lift_speed: self.lift_speed,
                peel_mm: self.peel_mm,
                peel_speed: self.peel_speed,
                retract_speed: self.retract_speed,
                approach_mm: self.approach_mm,
                approach_speed: self.approach_speed,
            }
        }
    }

    /// A layer's trip when its cured area is `share` of the largest normal
    /// layer's. With dynamic lift a smaller layer lifts less and faster; the
    /// slow peel's speed scales when there is one, else the lift's. Bottom
    /// layers always get their full lift.
    pub fn dynamic_move(&self, index: u32, share: f32) -> Move {
        let mut m = self.layer_move(index);
        if !self.dynamic_lift || index < self.bottom_layers || share >= 1.0 {
            return m;
        }
        let t = share.clamp(0.0, 1.0);
        let lerp = |small: f32, full: f32| small + (full - small) * t;
        m.lift_mm = lerp(self.small_lift_mm.min(m.lift_mm), m.lift_mm);
        if m.peel() > 0.0 {
            m.peel_speed = lerp(self.small_lift_speed, m.peel_speed);
        } else {
            m.lift_speed = lerp(self.small_lift_speed, m.lift_speed);
        }
        m.canonical()
    }

    /// How much of the elephant's foot compensation layer `index` gets:
    /// all of it on the bottom layers, then fading out over the transition
    /// layers (or `elephant_foot_layers`) as the taper says, and none above.
    /// Stopping at once where the bottom layers end leaves a step in the
    /// wall there.
    pub fn elephant_foot_factor(&self, index: u32) -> f32 {
        let b = self.bottom_layers;
        if index < b {
            return 1.0;
        }
        let total = if self.elephant_foot_layers > 0 {
            self.elephant_foot_layers.max(b)
        } else {
            b + self.transition_layers
        };
        if self.elephant_foot_taper == FootTaper::BottomOnly || index >= total {
            return 0.0;
        }
        let span = (total - b) as f32;
        let u = ((index - b + 1) as f32 / (span + 1.0)).clamp(0.0, 1.0);
        match self.elephant_foot_taper {
            FootTaper::Smooth => 1.0 - u * u * (3.0 - 2.0 * u),
            FootTaper::Linear => 1.0 - u,
            FootTaper::BottomOnly => 0.0,
        }
    }

    /// The wait before the cure at layer `index`, whose top is `z_top_mm`
    /// above the plate: `bottom_rest_before_s` on the bottom layers, easing
    /// to `rest_before_s` by `bottom_rest_height_mm`, then `rest_before_s`.
    pub fn rest_before_at(&self, index: u32, z_top_mm: f32) -> f32 {
        let base = self.rest_before_s;
        let first = self.bottom_rest_before_s;
        if first <= base {
            return base;
        }
        if index < self.bottom_layers {
            return first;
        }
        let start = self.bottom_layers as f32 * self.layer_mm;
        let end = self.bottom_rest_height_mm.max(start);
        if z_top_mm >= end || end - start < 1e-4 {
            return base;
        }
        let u = ((z_top_mm - start) / (end - start)).clamp(0.0, 1.0);
        first + (base - first) * u
    }

    /// How much longer than `rest_before_s` layer `index`, whose top is
    /// `z_top_mm` above the plate, waits before its cure: the first
    /// layers' extra rest, or 0.
    pub fn extra_rest_at(&self, index: u32, z_top_mm: f32) -> f32 {
        (self.rest_before_at(index, z_top_mm) - self.rest_before_s).max(0.0)
    }

    /// UV light power as print files store it, 0 to 255: on the bottom
    /// layers, or on the rest. Full power is 255.
    pub fn light_pwm(&self, bottom: bool) -> u16 {
        let pct = if bottom {
            self.bottom_light_pwm_pct
        } else {
            self.light_pwm_pct
        };
        (pct.clamp(20, 100) as f32 * 2.55).round() as u16
    }

    /// A layer's exposure: the bottom time, a ramp through the transition
    /// layers, then the normal time.
    pub fn layer_exposure(&self, index: u32) -> f32 {
        if index < self.bottom_layers {
            return self.bottom_exposure_s;
        }
        if self.transition_layers > 0 && index < self.bottom_layers + self.transition_layers {
            let t = (index - self.bottom_layers + 1) as f32 / (self.transition_layers as f32 + 1.0);
            return self.bottom_exposure_s + (self.exposure_s - self.bottom_exposure_s) * t;
        }
        self.exposure_s
    }

    /// A layer's exposure at its own thickness. Bottom and transition
    /// layers keep their times; a normal layer thicker or thinner than
    /// `layer_mm` gets more or less light, so it cures through just as far
    /// into the layer below.
    pub fn exposure_at(&self, index: u32, thickness_mm: f32) -> f32 {
        let base = self.layer_exposure(index);
        if index < self.bottom_layers + self.transition_layers {
            return base;
        }
        base * self.thickness_factor(thickness_mm)
    }

    /// How much longer than the normal exposure a layer `thickness_mm`
    /// thick needs: e^((thickness - layer height) / cure depth), from the
    /// working curve of a photopolymer (cure depth grows with the log of
    /// the light).
    pub fn thickness_factor(&self, thickness_mm: f32) -> f32 {
        let d = thickness_mm - self.layer_mm;
        if !d.is_finite() || d.abs() < 1e-5 {
            return 1.0;
        }
        let depth = if self.cure_depth_mm.is_finite() {
            self.cure_depth_mm.max(0.03)
        } else {
            DEFAULT_CURE_DEPTH_MM
        };
        (d / depth).clamp(-4.0, 4.0).exp()
    }

    /// The step variable layers may leave on a slope, in mm. Halfway it is
    /// the layer height's own: no slope comes out coarser than with even
    /// layers, and upright walls go faster. Toward no detail it grows to
    /// the thickest layer, toward full detail it shrinks to the thinnest;
    /// evenly on a log scale.
    pub fn cusp_mm(&self) -> f32 {
        let fine = self.min_layer_mm.max(0.01);
        let coarse = self.max_layer_mm.max(fine);
        let (fine, coarse) = (fine.ln(), coarse.ln());
        let middle = self.layer_mm.max(0.01).ln().clamp(fine, coarse);
        let t = self.layer_detail.clamp(0.0, 1.0);
        let c = if t <= 0.5 {
            coarse + (middle - coarse) * t * 2.0
        } else {
            middle + (fine - middle) * (t - 0.5) * 2.0
        };
        c.exp()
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
        self.cure_depth_mm =
            resins::cure_depth(resin.id, machine_id).unwrap_or(DEFAULT_CURE_DEPTH_MM);
        let profile = resins::profile_for(resin.id, machine_id, self.layer_mm)?;
        let two = self.two_stage();
        self.set_two_stage(false);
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
        self.set_two_stage(two);
        Some(profile)
    }

    /// The thinnest layer this print cuts above the bottom layers, which
    /// decides where islands start: a bump that a thicker layer swallows
    /// whole starts a piece of its own on a thinner one.
    pub fn finest_layer_mm(&self) -> f32 {
        let s = self.sanitized();
        if s.variable_layers {
            s.min_layer_mm.min(s.layer_mm)
        } else {
            s.layer_mm
        }
    }

    pub fn sanitized(&self) -> Self {
        let mut s = self.clone();
        // A value that is not a number takes the default first: a broken
        // file or a typed "nan" would otherwise slip through every clamp
        // below and end up as the bound of the next one.
        let d = PrintSettings::default();
        macro_rules! numbers {
            ($($field:ident,)*) => {
                $(
                    if !s.$field.is_finite() {
                        s.$field = d.$field;
                    }
                )*
            };
        }
        numbers!(
            layer_mm,
            exposure_s,
            bottom_exposure_s,
            light_off_s,
            rest_before_s,
            rest_after_lift_s,
            bottom_rest_before_s,
            bottom_rest_height_mm,
            lift_mm,
            lift_speed,
            retract_speed,
            bottom_lift_mm,
            bottom_lift_speed,
            bottom_retract_speed,
            density_g_ml,
            xy_offset_mm,
            elephant_foot_mm,
            elephant_foot_inner_mm,
            elephant_foot_dim_pct,
            elephant_foot_min_wall_mm,
            aa_gamma,
            shrink_xy_pct,
            shrink_z_pct,
            price_per_liter,
            peel_mm,
            peel_speed,
            approach_mm,
            approach_speed,
            bottom_peel_mm,
            bottom_peel_speed,
            bottom_approach_mm,
            bottom_approach_speed,
            small_lift_mm,
            small_lift_speed,
            min_layer_mm,
            max_layer_mm,
            layer_detail,
            cure_depth_mm,
        );
        s.layer_mm = s.layer_mm.clamp(0.01, 0.20);
        s.min_layer_mm = s.min_layer_mm.clamp(0.01, 0.20);
        s.max_layer_mm = s.max_layer_mm.clamp(s.min_layer_mm, 0.20);
        s.layer_detail = s.layer_detail.clamp(0.0, 1.0);
        s.cure_depth_mm = s.cure_depth_mm.clamp(0.03, 1.0);
        s.exposure_s = s.exposure_s.clamp(0.5, 30.0);
        s.bottom_exposure_s = s.bottom_exposure_s.clamp(1.0, 120.0);
        s.bottom_layers = s.bottom_layers.clamp(1, 30);
        s.transition_layers = s.transition_layers.min(40);
        s.light_off_s = s.light_off_s.clamp(0.0, 30.0);
        s.rest_before_s = s.rest_before_s.clamp(0.0, 30.0);
        s.rest_after_lift_s = s.rest_after_lift_s.clamp(0.0, 30.0);
        s.bottom_rest_before_s = s.bottom_rest_before_s.clamp(0.0, 60.0);
        s.bottom_rest_height_mm = s.bottom_rest_height_mm.clamp(0.0, 3.0);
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
        s.elephant_foot_inner_mm = if s.elephant_foot_inner_mm < 0.0 {
            -1.0
        } else {
            s.elephant_foot_inner_mm.min(1.0)
        };
        s.elephant_foot_layers = s.elephant_foot_layers.min(60);
        s.elephant_foot_dim_pct = s.elephant_foot_dim_pct.clamp(0.0, 90.0);
        s.elephant_foot_min_wall_mm = s.elephant_foot_min_wall_mm.clamp(0.0, 1.0);
        s.aa_gray_floor = s.aa_gray_floor.min(240);
        s.aa_gamma = s.aa_gamma.clamp(0.25, 3.0);
        s.aa_heal_cutoff = s.aa_heal_cutoff.min(220);
        s.image_gray_pct = s.image_gray_pct.clamp(50, 100);
        s.light_pwm_pct = s.light_pwm_pct.clamp(20, 100);
        s.bottom_light_pwm_pct = s.bottom_light_pwm_pct.clamp(20, 100);
        s.shrink_xy_pct = s.shrink_xy_pct.clamp(-2.0, 8.0);
        s.shrink_z_pct = s.shrink_z_pct.clamp(-2.0, 8.0);
        s.price_per_liter = s.price_per_liter.clamp(0.0, 500.0);
        s.peel_mm = s.peel_mm.clamp(0.0, s.lift_mm);
        s.approach_mm = s.approach_mm.clamp(0.0, s.lift_mm);
        s.bottom_peel_mm = s.bottom_peel_mm.clamp(0.0, s.bottom_lift_mm);
        s.bottom_approach_mm = s.bottom_approach_mm.clamp(0.0, s.bottom_lift_mm);
        for speed in [
            &mut s.peel_speed,
            &mut s.approach_speed,
            &mut s.bottom_peel_speed,
            &mut s.bottom_approach_speed,
            &mut s.small_lift_speed,
        ] {
            *speed = speed.clamp(0.2, 10.0);
        }
        s.small_lift_mm = s.small_lift_mm.clamp(0.5, s.lift_mm);
        s
    }
}

/// How much of a two-stage lift or retract goes slowly, at most.
pub const SLOW_PART_MM: f32 = 2.0;
/// The fastest speed two-stage motion picks on its own for the fast part.
pub const FAST_MM_S: f32 = 6.0;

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

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-4
    }

    #[test]
    fn sanitized_puts_defaults_where_numbers_are_missing() {
        let broken = PrintSettings {
            lift_mm: f32::NAN,
            bottom_lift_mm: f32::INFINITY,
            peel_mm: f32::NAN,
            small_lift_mm: f32::NAN,
            exposure_s: f32::NEG_INFINITY,
            density_g_ml: f32::NAN,
            ..Default::default()
        };
        let fixed = broken.sanitized();
        let plain = PrintSettings::default().sanitized();
        assert_eq!(fixed.lift_mm, plain.lift_mm);
        assert_eq!(fixed.bottom_lift_mm, plain.bottom_lift_mm);
        assert_eq!(fixed.peel_mm, plain.peel_mm);
        assert_eq!(fixed.small_lift_mm, plain.small_lift_mm);
        assert_eq!(fixed.exposure_s, plain.exposure_s);
        assert_eq!(fixed.density_g_ml, plain.density_g_ml);
    }

    #[test]
    fn thicker_layers_get_more_light() {
        let s = PrintSettings {
            layer_mm: 0.05,
            exposure_s: 2.0,
            bottom_exposure_s: 30.0,
            bottom_layers: 3,
            transition_layers: 2,
            cure_depth_mm: 0.15,
            ..Default::default()
        };
        assert_eq!(s.exposure_at(10, 0.05), 2.0);
        assert!(close(s.exposure_at(10, 0.1), 2.0 * (0.05f32 / 0.15).exp()));
        assert!(close(
            s.exposure_at(10, 0.02),
            2.0 * (-0.03f32 / 0.15).exp()
        ));
        // Bottom and transition layers keep their times at any thickness.
        assert_eq!(s.exposure_at(0, 0.1), 30.0);
        assert_eq!(s.exposure_at(4, 0.1), s.layer_exposure(4));
        // Detail runs the step allowed on a slope from the thickest layer,
        // through the layer height halfway, to the thinnest.
        let at = |detail: f32| {
            PrintSettings {
                layer_detail: detail,
                ..s.clone()
            }
            .cusp_mm()
        };
        assert!(close(at(0.0), s.max_layer_mm));
        assert!(close(at(0.5), s.layer_mm));
        assert!(close(at(1.0), s.min_layer_mm));
        assert!(at(0.25) > at(0.5) && at(0.5) > at(0.75));
    }

    #[test]
    fn sanitized_keeps_the_variable_range_in_order() {
        let s = PrintSettings {
            min_layer_mm: 0.08,
            max_layer_mm: 0.03,
            layer_detail: 7.0,
            cure_depth_mm: f32::NAN,
            ..Default::default()
        }
        .sanitized();
        assert!(s.max_layer_mm >= s.min_layer_mm);
        assert_eq!(s.layer_detail, 1.0);
        assert_eq!(s.cure_depth_mm, DEFAULT_CURE_DEPTH_MM);
    }

    #[test]
    fn settings_saved_before_edge_and_foot_controls_still_load() {
        let mut json = serde_json::to_value(PrintSettings::default()).unwrap();
        let map = json.as_object_mut().unwrap();
        for key in [
            "aa_exclude_bottom",
            "aa_gray_floor",
            "aa_gamma",
            "aa_heal_cutoff",
            "image_gray_pct",
            "blur_smooth",
            "elephant_foot_mode",
            "elephant_foot_inner_mm",
            "elephant_foot_taper",
            "elephant_foot_layers",
            "elephant_foot_dim_pct",
            "elephant_foot_min_wall_mm",
            "elephant_foot_exclude_supports",
            "light_pwm_pct",
            "bottom_light_pwm_pct",
            "bottom_rest_before_s",
            "bottom_rest_height_mm",
        ] {
            assert!(map.remove(key).is_some(), "{key}");
        }
        let s: PrintSettings = serde_json::from_value(json).unwrap();
        assert!(s.aa_exclude_bottom && s.elephant_foot_exclude_supports);
        assert_eq!(
            (s.aa_gray_floor, s.aa_heal_cutoff, s.image_gray_pct),
            (0, 0, 100)
        );
        assert_eq!(s.aa_gamma, 1.0);
        assert_eq!(s.elephant_foot_mode, FootMode::Erode);
        assert_eq!(s.elephant_foot_taper, FootTaper::Smooth);
        assert_eq!(s.elephant_foot_inner_mm, -1.0);
        assert_eq!(s.elephant_foot_min_wall_mm, 0.15);
        assert_eq!((s.light_pwm(false), s.light_pwm(true)), (255, 255));
        assert_eq!(s.bottom_rest_before_s, 0.0);
    }

    #[test]
    fn elephant_foot_fades_out_over_the_transition_layers() {
        let s = PrintSettings {
            bottom_layers: 4,
            transition_layers: 5,
            ..PrintSettings::default()
        };
        for i in 0..4 {
            assert_eq!(s.elephant_foot_factor(i), 1.0);
        }
        let fade: Vec<f32> = (4..9).map(|i| s.elephant_foot_factor(i)).collect();
        assert!(fade.windows(2).all(|w| w[1] < w[0]), "{fade:?}");
        assert!(fade[0] < 1.0 && fade[4] > 0.0);
        assert_eq!(s.elephant_foot_factor(9), 0.0);
        let even = PrintSettings {
            elephant_foot_taper: FootTaper::Linear,
            ..s.clone()
        };
        assert!((even.elephant_foot_factor(4) - 5.0 / 6.0).abs() < 1e-6);
        let stop = PrintSettings {
            elephant_foot_taper: FootTaper::BottomOnly,
            ..s.clone()
        };
        assert_eq!(
            (stop.elephant_foot_factor(3), stop.elephant_foot_factor(4)),
            (1.0, 0.0)
        );
        // With no transition layers it is the bottom layers only, as it was.
        let plain = PrintSettings {
            transition_layers: 0,
            ..s
        };
        assert_eq!(plain.elephant_foot_factor(4), 0.0);
    }

    #[test]
    fn the_first_layers_rest_longer_and_ease_back() {
        let s = PrintSettings {
            layer_mm: 0.05,
            bottom_layers: 4,
            rest_before_s: 1.0,
            bottom_rest_before_s: 21.0,
            bottom_rest_height_mm: 0.8,
            ..PrintSettings::default()
        };
        assert_eq!(s.rest_before_at(0, 0.05), 21.0);
        assert_eq!(s.rest_before_at(3, 0.20), 21.0);
        let mid = s.rest_before_at(9, 0.50);
        assert!(mid < 21.0 && mid > 1.0, "{mid}");
        assert_eq!(s.rest_before_at(20, 1.0), 1.0);
        let off = PrintSettings {
            bottom_rest_before_s: 0.0,
            ..s
        };
        assert_eq!(off.rest_before_at(0, 0.05), 1.0);
        let lit = PrintSettings {
            light_pwm_pct: 75,
            bottom_light_pwm_pct: 60,
            ..PrintSettings::default()
        };
        assert_eq!((lit.light_pwm(false), lit.light_pwm(true)), (191, 153));
    }

    #[test]
    fn settings_saved_before_variable_layers_still_load() {
        let mut json = serde_json::to_value(PrintSettings::default()).unwrap();
        let map = json.as_object_mut().unwrap();
        for key in [
            "variable_layers",
            "min_layer_mm",
            "max_layer_mm",
            "layer_detail",
            "cure_depth_mm",
        ] {
            assert!(map.remove(key).is_some(), "{key}");
        }
        let s: PrintSettings = serde_json::from_value(json).unwrap();
        assert!(!s.variable_layers);
        assert_eq!(s.min_layer_mm, 0.02);
        assert_eq!(s.max_layer_mm, 0.1);
        assert_eq!(s.layer_detail, 0.5);
        assert_eq!(s.cure_depth_mm, DEFAULT_CURE_DEPTH_MM);
    }

    #[test]
    fn only_files_with_one_height_turn_variable_layers_away() {
        let single: Vec<PrintFormat> = PrintFormat::ALL
            .into_iter()
            .filter(|f| !f.keeps_layer_heights())
            .collect();
        assert_eq!(single.len(), 9);
        assert!(single.contains(&PrintFormat::Sl1) && single.contains(&PrintFormat::Cxdlp));
        // It has heights for each layer, but one time for all of them.
        assert!(single.contains(&PrintFormat::Zcodex));
        assert!(
            PrintFormat::Ctb.keeps_layer_heights() && PrintFormat::CxdlpV4.keeps_layer_heights()
        );
    }

    #[test]
    fn one_stage_trips_time_and_split_like_before() {
        let m = Move::one_stage(6.0, 2.0, 3.0);
        assert!(!m.two_stage());
        assert!(close(m.seconds(), 6.0 / 2.0 + 6.0 / 3.0));
        assert_eq!(m.lift_stages(), [(6.0, 2.0), (0.0, 2.0)]);
        assert_eq!(m.retract_stages(), [(6.0, 3.0), (0.0, 3.0)]);
        assert_eq!(m.single(), m);
        assert_eq!(
            m.path(1.0, 7.05, 1.05),
            vec![(7.05, 2.0, Leg::Lift), (1.05, 3.0, Leg::Retract)]
        );
    }

    #[test]
    fn two_stage_trips_peel_and_settle_slowly() {
        let m = Move {
            lift_mm: 7.0,
            lift_speed: 5.0,
            peel_mm: 2.0,
            peel_speed: 1.0,
            retract_speed: 6.0,
            approach_mm: 3.0,
            approach_speed: 1.5,
        };
        assert!(m.two_stage());
        assert_eq!(m.lift_stages(), [(2.0, 1.0), (5.0, 5.0)]);
        assert_eq!(m.retract_stages(), [(4.0, 6.0), (3.0, 1.5)]);
        assert!(close(m.seconds(), 2.0 + 1.0 + 4.0 / 6.0 + 2.0));
        // One stage for a file that keeps one: the whole height, never
        // faster than the slow parts.
        assert_eq!(m.single(), Move::one_stage(7.0, 1.0, 1.5));
        assert!(m.single().seconds() > m.seconds());
        let path = m.path(10.0, 17.05, 10.05);
        assert_eq!(path.len(), 4);
        assert_eq!(path[0], (12.0, 1.0, Leg::Peel));
        assert_eq!(path[1], (17.05, 5.0, Leg::Lift));
        assert!(close(path[2].0, 13.05) && path[2].2 == Leg::Retract);
        assert_eq!(path[3], (10.05, 1.5, Leg::Approach));
    }

    #[test]
    fn slow_parts_never_reach_past_the_whole_lift() {
        let m = Move {
            lift_mm: 1.5,
            lift_speed: 4.0,
            peel_mm: 3.0,
            peel_speed: 1.0,
            retract_speed: 4.0,
            approach_mm: 5.0,
            approach_speed: 1.0,
        };
        assert_eq!(m.peel(), 1.5);
        assert_eq!(m.lift_stages(), [(1.5, 1.0), (0.0, 4.0)]);
        assert_eq!(m.retract_stages(), [(0.0, 4.0), (1.5, 1.0)]);
        // The peel is measured from the film; the layer's own height above
        // it goes at the lift speed.
        assert_eq!(
            m.path(0.0, 1.55, 0.05),
            vec![
                (1.5, 1.0, Leg::Peel),
                (1.55, 4.0, Leg::Lift),
                (0.05, 1.0, Leg::Approach)
            ]
        );
    }

    #[test]
    fn two_stage_keeps_the_known_peel_speed_and_goes_back_cleanly() {
        let mut s = PrintSettings::default();
        let (lift, up, down) = (s.lift_mm, s.lift_speed, s.retract_speed);
        let before = s.layer_move(s.bottom_layers).seconds();
        s.set_two_stage(true);
        assert!(s.two_stage());
        let m = s.layer_move(s.bottom_layers);
        assert_eq!(m.lift_mm, lift);
        assert_eq!(m.peel(), SLOW_PART_MM);
        assert_eq!(m.peel_speed, up);
        assert_eq!(m.approach_speed, down);
        assert!(m.lift_speed > up && m.lift_speed <= FAST_MM_S.max(up));
        assert!(m.seconds() < before, "two stages should be quicker");
        assert!(s.layer_move(0).two_stage(), "bottom layers split too");
        s.set_two_stage(false);
        assert!(!s.two_stage());
        let back = s.layer_move(s.bottom_layers);
        assert_eq!(back, Move::one_stage(lift, up, down));
    }

    #[test]
    fn picking_a_resin_keeps_two_stage_on() {
        let mut s = PrintSettings::default();
        s.set_two_stage(true);
        s.follow_printer(catalog::find("elegoo-saturn-4-ultra-16k").unwrap());
        assert!(s.two_stage());
        let m = s.layer_move(s.bottom_layers);
        assert_eq!(m.peel_speed.min(m.lift_speed), m.peel_speed);
    }

    #[test]
    fn dynamic_lift_follows_the_layer_area() {
        let mut s = PrintSettings {
            bottom_layers: 2,
            lift_mm: 8.0,
            lift_speed: 1.0,
            small_lift_mm: 2.0,
            small_lift_speed: 4.0,
            ..PrintSettings::default()
        };
        // Off: every normal layer gets the full lift.
        assert_eq!(s.dynamic_move(5, 0.1), s.layer_move(5));
        s.dynamic_lift = true;
        assert_eq!(s.dynamic_move(5, 1.0), s.layer_move(5));
        let small = s.dynamic_move(5, 0.0);
        assert_eq!((small.lift_mm, small.lift_speed), (2.0, 4.0));
        let half = s.dynamic_move(5, 0.5);
        assert!(close(half.lift_mm, 5.0) && close(half.lift_speed, 2.5));
        // Bottom layers keep their lift.
        assert_eq!(s.dynamic_move(1, 0.0), s.layer_move(1));
        // With a slow peel, the peel's speed is what scales.
        s.set_two_stage(true);
        let small = s.dynamic_move(5, 0.0);
        assert_eq!(small.peel_speed, 4.0);
        assert_eq!(small.lift_speed, s.lift_speed);
    }

    #[test]
    fn files_keep_what_they_can_of_the_lift() {
        let global = Move::one_stage(6.0, 2.0, 3.0);
        let two = Move {
            peel_mm: 2.0,
            peel_speed: 1.0,
            ..Move::one_stage(6.0, 4.0, 4.0)
        };
        let own = Move::one_stage(3.0, 3.0, 3.0);
        assert_eq!(LiftSupport::ALL.written(own, global), own);
        assert_eq!(LiftSupport::NONE.written(own, global), global);
        assert_eq!(LiftSupport::NONE.written(two, two), two.single());
        // Anycubic: own lifts only while the lift is one stage.
        let anycubic = LiftSupport {
            two_stage: true,
            per_layer: true,
            per_layer_two_stage: false,
        };
        assert_eq!(anycubic.written(own, global), own);
        assert_eq!(anycubic.written(own, two), two);
    }

    #[test]
    fn formats_report_the_lift_they_keep() {
        let saturn = Machine::from_profile(catalog::find("elegoo-saturn-4-ultra-16k").unwrap());
        assert_eq!(saturn.lift_support(PrintFormat::Goo), LiftSupport::ALL);
        assert_eq!(saturn.lift_support(PrintFormat::Sl1), LiftSupport::NONE);
        assert!(!saturn.lift_support(PrintFormat::Cbddlp).two_stage);
        assert!(saturn.lift_support(PrintFormat::ChituZip).two_stage);
        let m3 = Machine::photon_m3_max();
        let photon = m3.lift_support(PrintFormat::Photon);
        assert!(photon.per_layer && !photon.per_layer_two_stage);
    }

    #[test]
    fn old_settings_files_load_with_one_stage_lifts() {
        let mut v = serde_json::to_value(PrintSettings::default()).unwrap();
        for key in [
            "peel_mm",
            "peel_speed",
            "approach_mm",
            "approach_speed",
            "bottom_peel_mm",
            "bottom_peel_speed",
            "bottom_approach_mm",
            "bottom_approach_speed",
            "dynamic_lift",
            "small_lift_mm",
            "small_lift_speed",
        ] {
            v.as_object_mut().unwrap().remove(key);
        }
        let s: PrintSettings = serde_json::from_value(v).unwrap();
        let s = s.sanitized();
        assert!(!s.two_stage() && !s.dynamic_lift);
        let m = s.layer_move(s.bottom_layers);
        assert_eq!(m.single(), m);
    }
}
