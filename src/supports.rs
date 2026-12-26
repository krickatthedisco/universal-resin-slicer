//! Resin supports: where they go, how they reach the plate, and their meshes.
//!
//! * [`detect`] finds islands, downward ridges and overhangs on a model and
//!   thins them into tip positions.
//! * [`route`] grows those tips into trees: necks along the surface normal,
//!   branches that merge into trunks, sidesteps around the model and, when
//!   allowed, trunks that rest on the model itself. Every piece is checked
//!   against the model with a BVH.
//! * [`Forest::parts`] turns a routed forest into meshes for the view and
//!   the slicer.
//!
//! A [`Support`] stores only the contact: where it touches the model, the
//! surface normal there and the tip size, all in the model's own coordinates,
//! so the support follows the model through every move, turn and scale. The
//! rest of the structure is recomputed from the contacts.

pub mod detect;
pub mod fin;
mod geom;
pub(crate) use geom::tapered as rod;
mod raft;
pub mod route;

pub use raft::{RaftKind, raft, support_raft};
pub use route::{Forest, ManualTipIn, Part, PillarInfo, RouteParams, TipIn};

use crate::mesh::Mesh;
use geom::{ball, section_ring, shaft, sphere, tapered};
use glam::Vec3;
use serde::{Deserialize, Serialize};

/// Cross section of trunks, necks, branches, braces, and feet.
/// The diameter is measured flat to flat, so a hexagon and a square
/// are as wide across the flats as a round pillar of the same diameter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SectionShape {
    #[default]
    #[serde(rename = "hexagon")]
    Hexagon,
    #[serde(rename = "round")]
    Round,
    #[serde(rename = "square")]
    Square,
}

impl SectionShape {
    pub fn label(self) -> &'static str {
        match self {
            Self::Hexagon => "Hexagon",
            Self::Round => "Round",
            Self::Square => "Square",
        }
    }
}

/// How tips reach the plate.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SupportMode {
    /// Nearby tips merge into shared trunks.
    #[default]
    #[serde(rename = "tree")]
    Tree,
    /// Every tip gets its own trunk.
    #[serde(rename = "pillars")]
    Pillars,
}

impl SupportMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Tree => "Tree",
            Self::Pillars => "Pillars",
        }
    }
}

/// Size of one tip relative to the model's support style.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TipSize {
    #[serde(rename = "fine")]
    Fine,
    #[default]
    #[serde(rename = "normal")]
    Normal,
    #[serde(rename = "strong")]
    Strong,
}

impl TipSize {
    pub const ALL: [TipSize; 3] = [TipSize::Fine, TipSize::Normal, TipSize::Strong];

    pub fn factor(self) -> f32 {
        match self {
            TipSize::Fine => 0.7,
            TipSize::Normal => 1.0,
            TipSize::Strong => 1.45,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            TipSize::Fine => "Fine",
            TipSize::Normal => "Normal",
            TipSize::Strong => "Strong",
        }
    }
}

/// How a manual support routes from its tip to the plate or model.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SupportKind {
    /// Follow the model's support mode (tree or pillars).
    #[default]
    #[serde(rename = "auto")]
    Auto,
    /// Direct column from the knee to the plate or pinned base.
    #[serde(rename = "straight")]
    Straight,
    /// Branch into a nearby existing pillar, or drop its own column.
    #[serde(rename = "tree")]
    Tree,
    /// Short strut onto the model below.
    #[serde(rename = "mini")]
    Mini,
    /// Diagonal brace to a nearby pillar or pinned base.
    #[serde(rename = "brace")]
    Brace,
}

impl SupportKind {
    pub const ALL: [SupportKind; 5] = [
        SupportKind::Auto,
        SupportKind::Straight,
        SupportKind::Tree,
        SupportKind::Mini,
        SupportKind::Brace,
    ];

    pub fn label(self) -> &'static str {
        match self {
            SupportKind::Auto => "Auto",
            SupportKind::Straight => "Straight",
            SupportKind::Tree => "Tree",
            SupportKind::Mini => "Mini",
            SupportKind::Brace => "Brace",
        }
    }
}

/// User-configurable continuous thin-fin edge support along sharp downward
/// convex edges (for blades, bases, armor plates and crisp geometric rims).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EdgeFin {
    /// Generate continuous thin fins along sharp downward edges of this model.
    pub enabled: bool,
    /// Minimum dihedral angle (degrees) between adjacent faces treated as sharp.
    pub min_angle_deg: f32,
    /// Breakaway knife-edge thickness where the fin touches the model edge (mm).
    pub contact_mm: f32,
    /// Rigid fin body thickness below the upper taper (mm).
    pub body_mm: f32,
    /// Height over which the fin tapers from `body_mm` to `contact_mm` (mm).
    pub taper_mm: f32,
    /// Overlap into the sharp model edge for reliable adhesion (mm).
    pub penetration_mm: f32,
    /// Flared base foot width where the fin meets the build plate (mm).
    pub base_mm: f32,
    /// Add micro-perforated breakaway notches along the top contact neck so
    /// the fin peels off in one clean strip.
    pub perforated: bool,
    /// Spacing between breakaway teeth when `perforated` is enabled (mm).
    pub tooth_spacing_mm: f32,
    /// Open 45° self-supporting suction-relief vent arches along the bottom of
    /// bed-touching fins so closed rings never form a suction cup.
    pub vent_enabled: bool,
    /// Maximum height of bottom suction-relief vent arches (mm).
    pub vent_height_mm: f32,
    /// Target width of bottom suction-relief vent arches (mm).
    pub vent_width_mm: f32,
}

impl Default for EdgeFin {
    fn default() -> Self {
        Self {
            enabled: false,
            min_angle_deg: 30.0,
            contact_mm: 0.20,
            body_mm: 0.55,
            taper_mm: 1.8,
            penetration_mm: 0.10,
            base_mm: 2.0,
            perforated: false,
            tooth_spacing_mm: 2.5,
            vent_enabled: true,
            vent_height_mm: 2.4,
            vent_width_mm: 5.0,
        }
    }
}

impl EdgeFin {
    pub fn sanitized(mut self) -> Self {
        let fix = |v: f32, lo: f32, hi: f32, d: f32| {
            if v.is_finite() { v.clamp(lo, hi) } else { d }
        };
        let d = Self::default();
        self.min_angle_deg = fix(self.min_angle_deg, 15.0, 120.0, d.min_angle_deg);
        self.contact_mm = fix(self.contact_mm, 0.10, 1.0, d.contact_mm);
        self.body_mm = fix(self.body_mm, self.contact_mm.max(0.25), 2.5, d.body_mm);
        self.taper_mm = fix(self.taper_mm, 0.3, 8.0, d.taper_mm);
        self.penetration_mm = fix(self.penetration_mm, 0.0, 0.8, d.penetration_mm);
        self.base_mm = fix(self.base_mm, self.body_mm, 8.0, d.base_mm);
        self.tooth_spacing_mm = fix(self.tooth_spacing_mm, 0.8, 8.0, d.tooth_spacing_mm);
        self.vent_height_mm = fix(self.vent_height_mm, 0.5, 10.0, d.vent_height_mm);
        self.vent_width_mm = fix(self.vent_width_mm, 1.0, 16.0, d.vent_width_mm);
        self
    }

    pub fn fingerprint(&self) -> u64 {
        let s = self.sanitized();
        let mut h = Fnv::new();
        h.u64(s.enabled as u64);
        if s.enabled {
            h.f32(s.min_angle_deg);
            h.f32(s.contact_mm);
            h.f32(s.body_mm);
            h.f32(s.taper_mm);
            h.f32(s.penetration_mm);
            h.f32(s.base_mm);
            h.u64(s.perforated as u64);
            h.f32(s.tooth_spacing_mm);
            h.u64(s.vent_enabled as u64);
            h.f32(s.vent_height_mm);
            h.f32(s.vent_width_mm);
        }
        h.finish()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SupportStyle {
    /// Faces steeper than this from vertical get support. A higher angle
    /// leaves steeper walls alone.
    pub overhang_deg: f32,
    /// Distance between tips on a flat ceiling. Steeper faces get up to 60 % more.
    pub spacing_mm: f32,
    pub contact_mm: f32,
    pub contact_depth: f32,
    pub ball: bool,
    pub tip_upper_mm: f32,
    pub tip_lower_mm: f32,
    pub tip_len_mm: f32,
    pub trunk_mm: f32,
    /// Hexagon unless an older file, or the user, picked something else.
    #[serde(default)]
    pub section: SectionShape,
    /// Steepest lean of a branch, from vertical.
    pub branch_deg: f32,
    /// How far a branch reaches sideways to join another.
    pub cluster_mm: f32,
    pub foot_mm: f32,
    /// Bottom diameter of a foot on the bed. 0 keeps a little over twice the trunk.
    #[serde(default = "default_foot_diam")]
    pub foot_diam_mm: f32,
    pub brace_mm: f32,
    /// Gap kept between any branch or trunk and the model.
    #[serde(default = "default_clearance")]
    pub clearance_mm: f32,
    /// Most tips one trunk carries.
    #[serde(default = "default_max_tips")]
    pub max_tips_per_trunk: u32,
    #[serde(default)]
    pub mode: SupportMode,
    /// Steepest lean of a tip from vertical. Tips follow the surface normal up to this.
    #[serde(default = "default_tip_tilt")]
    pub tip_tilt_deg: f32,
    /// The tallest a pillar may stand on its own. A thin pillar taller than
    /// this sways under the peel and snaps, so it is braced into a group.
    /// 0, as in styles saved before there was a choice, means ten times
    /// the trunk's width.
    #[serde(default)]
    pub lone_pillar_mm: f32,
    /// The fewest pillars in a group that a tall pillar is braced into:
    /// three make a triangular tower. Where too few stand near, more are
    /// added beside it.
    #[serde(default = "default_pillar_group")]
    pub pillar_group: u32,
}

impl Default for SupportStyle {
    fn default() -> Self {
        PRESETS[1].style
    }
}

fn default_foot_diam() -> f32 {
    0.0
}
fn default_clearance() -> f32 {
    0.6
}
fn default_max_tips() -> u32 {
    8
}
fn default_tip_tilt() -> f32 {
    50.0
}
fn default_pillar_group() -> u32 {
    3
}

#[derive(Clone, Copy, Debug)]
pub struct SupportPreset {
    pub name: &'static str,
    pub blurb: &'static str,
    pub style: SupportStyle,
}

pub const PRESETS: &[SupportPreset] = &[
    SupportPreset {
        name: "Light",
        blurb: "Small figures and fine detail · thin tips that snap off cleanly",
        style: SupportStyle {
            overhang_deg: 35.0,
            spacing_mm: 2.0,
            contact_mm: 0.25,
            contact_depth: 0.20,
            ball: true,
            tip_upper_mm: 0.30,
            tip_lower_mm: 0.55,
            tip_len_mm: 2.0,
            trunk_mm: 0.85,
            section: SectionShape::Hexagon,
            branch_deg: 40.0,
            cluster_mm: 5.5,
            foot_mm: 0.6,
            foot_diam_mm: 1.8,
            brace_mm: 0.30,
            clearance_mm: 0.5,
            max_tips_per_trunk: 6,
            mode: SupportMode::Tree,
            tip_tilt_deg: 45.0,
            lone_pillar_mm: 8.5,
            pillar_group: 3,
        },
    },
    SupportPreset {
        name: "Medium",
        blurb: "Everyday figures, props and parts",
        style: SupportStyle {
            overhang_deg: 45.0,
            spacing_mm: 3.0,
            contact_mm: 0.40,
            contact_depth: 0.30,
            ball: true,
            tip_upper_mm: 0.45,
            tip_lower_mm: 0.70,
            tip_len_mm: 2.4,
            trunk_mm: 1.05,
            section: SectionShape::Hexagon,
            branch_deg: 45.0,
            cluster_mm: 7.0,
            foot_mm: 0.8,
            foot_diam_mm: 2.2,
            brace_mm: 0.36,
            clearance_mm: 0.6,
            max_tips_per_trunk: 8,
            mode: SupportMode::Tree,
            tip_tilt_deg: 50.0,
            lone_pillar_mm: 10.5,
            pillar_group: 3,
        },
    },
    SupportPreset {
        name: "Heavy",
        blurb: "Large or heavy parts · fast, strong peels",
        style: SupportStyle {
            overhang_deg: 55.0,
            spacing_mm: 4.2,
            contact_mm: 0.60,
            contact_depth: 0.40,
            ball: true,
            tip_upper_mm: 0.65,
            tip_lower_mm: 0.95,
            tip_len_mm: 2.8,
            trunk_mm: 1.35,
            section: SectionShape::Hexagon,
            branch_deg: 50.0,
            cluster_mm: 9.0,
            foot_mm: 1.0,
            foot_diam_mm: 2.8,
            brace_mm: 0.45,
            clearance_mm: 0.8,
            max_tips_per_trunk: 10,
            mode: SupportMode::Tree,
            tip_tilt_deg: 50.0,
            lone_pillar_mm: 13.5,
            pillar_group: 3,
        },
    },
    SupportPreset {
        name: "Hairpin",
        blurb: "Miniatures and jewelry masters · many tiny, dense tips",
        style: SupportStyle {
            overhang_deg: 30.0,
            spacing_mm: 1.2,
            contact_mm: 0.15,
            contact_depth: 0.12,
            ball: true,
            tip_upper_mm: 0.18,
            tip_lower_mm: 0.32,
            tip_len_mm: 1.2,
            trunk_mm: 0.50,
            section: SectionShape::Hexagon,
            branch_deg: 35.0,
            cluster_mm: 3.5,
            foot_mm: 0.4,
            foot_diam_mm: 1.05,
            brace_mm: 0.30,
            clearance_mm: 0.35,
            max_tips_per_trunk: 6,
            mode: SupportMode::Tree,
            tip_tilt_deg: 40.0,
            lone_pillar_mm: 5.0,
            pillar_group: 3,
        },
    },
];

impl SupportStyle {
    pub fn from_preset(preset: &SupportPreset) -> Self {
        preset.style
    }

    pub fn sanitized(self) -> Self {
        let fin = |v: f32, lo: f32, hi: f32, dflt: f32| {
            if v.is_finite() { v.clamp(lo, hi) } else { dflt }
        };
        Self {
            overhang_deg: fin(self.overhang_deg, 5.0, 85.0, 45.0),
            spacing_mm: fin(self.spacing_mm, 0.6, 12.0, 3.0),
            contact_mm: fin(self.contact_mm, 0.08, 2.0, 0.4),
            contact_depth: fin(self.contact_depth, 0.05, 1.5, 0.3),
            ball: self.ball,
            tip_upper_mm: fin(self.tip_upper_mm, 0.1, 3.0, 0.45),
            tip_lower_mm: fin(self.tip_lower_mm, 0.15, 4.0, 0.8),
            tip_len_mm: fin(self.tip_len_mm, 0.4, 8.0, 2.4),
            trunk_mm: fin(self.trunk_mm, 0.3, 5.0, 1.2),
            section: self.section,
            branch_deg: fin(self.branch_deg, 10.0, 50.0, 45.0),
            cluster_mm: fin(self.cluster_mm, 1.5, 20.0, 7.0),
            foot_mm: fin(self.foot_mm, 0.2, 3.0, 0.8),
            foot_diam_mm: if !self.foot_diam_mm.is_finite() || self.foot_diam_mm <= 0.05 {
                0.0
            } else {
                self.foot_diam_mm.clamp(0.4, 12.0)
            },
            brace_mm: fin(self.brace_mm, 0.1, 2.0, 0.42),
            clearance_mm: fin(self.clearance_mm, 0.1, 5.0, 0.6),
            max_tips_per_trunk: self.max_tips_per_trunk.clamp(1, 64),
            mode: self.mode,
            tip_tilt_deg: fin(self.tip_tilt_deg, 0.0, 75.0, 50.0),
            lone_pillar_mm: if self.lone_pillar_mm.is_finite() && self.lone_pillar_mm > 0.0 {
                self.lone_pillar_mm.clamp(2.0, 300.0)
            } else {
                (fin(self.trunk_mm, 0.3, 5.0, 1.2) * 10.0).clamp(2.0, 300.0)
            },
            pillar_group: self.pillar_group.clamp(1, 6),
        }
    }

    /// A stable fingerprint, so cached routes notice any change.
    pub fn fingerprint(&self) -> u64 {
        let s = self.sanitized();
        let mut h = Fnv::new();
        for v in [
            s.overhang_deg,
            s.spacing_mm,
            s.contact_mm,
            s.contact_depth,
            s.tip_upper_mm,
            s.tip_lower_mm,
            s.tip_len_mm,
            s.trunk_mm,
            s.branch_deg,
            s.cluster_mm,
            s.foot_mm,
            s.foot_diam_mm,
            s.brace_mm,
            s.clearance_mm,
            s.tip_tilt_deg,
            s.lone_pillar_mm,
        ] {
            h.f32(v);
        }
        h.u64(s.ball as u64);
        h.u64(s.section as u64);
        h.u64(s.mode as u64);
        h.u64(s.max_tips_per_trunk as u64);
        h.u64(s.pillar_group as u64);
        h.finish()
    }
}

/// FNV-1a, enough to key caches.
#[derive(Clone, Copy)]
pub struct Fnv(u64);

impl Fnv {
    pub fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }
    pub fn u64(&mut self, v: u64) {
        for b in v.to_le_bytes() {
            self.0 ^= b as u64;
            self.0 = self.0.wrapping_mul(0x0100_0000_01b3);
        }
    }
    pub fn f32(&mut self, v: f32) {
        self.u64(v.to_bits() as u64);
    }
    pub fn vec3(&mut self, v: Vec3) {
        self.f32(v.x);
        self.f32(v.y);
        self.f32(v.z);
    }
    pub fn finish(&self) -> u64 {
        self.0
    }
}

impl Default for Fnv {
    fn default() -> Self {
        Self::new()
    }
}

fn down() -> [f32; 3] {
    [0.0, 0.0, -1.0]
}

/// One contact on a model.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Support {
    pub id: u64,
    /// Model this tip belongs to. It moves, turns and scales with it.
    pub object_id: u64,
    /// Contact point. In the model's own coordinates when `local` is set,
    /// else in plate coordinates (plates saved before 1.0).
    pub x: f32,
    pub y: f32,
    pub z_top: f32,
    /// Legacy: where a straight column under the tip landed.
    #[serde(default)]
    pub z_base: f32,
    /// Outward surface normal at the contact, same space as the point.
    #[serde(default = "down")]
    pub normal: [f32; 3],
    #[serde(default)]
    pub tip: TipSize,
    /// Placed by hand. Auto supports leave these alone.
    #[serde(default)]
    pub manual: bool,
    #[serde(default)]
    pub local: bool,
    /// Holds an island, where the print would otherwise start a piece in
    /// mid-air. Such a tip may not be moved or dropped, and its support may
    /// stand on the model however short it is.
    #[serde(default)]
    pub island: bool,
    /// How a manual support routes from its tip to the plate or model.
    #[serde(default)]
    pub kind: SupportKind,
    /// Pinned base position (same space as the tip) when dragged by hand.
    #[serde(default)]
    pub base: Option<[f32; 3]>,
    /// Shared group id for tips placed together (Line, Area, Continuous);
    /// 0 means this tip is in a group of its own.
    #[serde(default)]
    pub group: u64,
    /// Place along a fin drawn by hand, from 1; 0 is an ordinary tip. Points
    /// of one group whose places follow one another carry one thin wall.
    #[serde(default)]
    pub fin: u32,
}

impl Support {
    pub fn new_local(
        id: u64,
        object_id: u64,
        pos: Vec3,
        normal: Vec3,
        tip: TipSize,
        manual: bool,
    ) -> Self {
        Self {
            id,
            object_id,
            x: pos.x,
            y: pos.y,
            z_top: pos.z,
            z_base: 0.0,
            normal: normal.normalize_or(-Vec3::Z).to_array(),
            tip,
            manual,
            local: true,
            island: false,
            kind: SupportKind::Auto,
            base: None,
            group: 0,
            fin: 0,
        }
    }

    pub fn with_kind(mut self, kind: SupportKind) -> Self {
        self.kind = kind;
        self
    }

    pub fn with_group(mut self, group: u64) -> Self {
        self.group = group;
        self
    }

    pub fn with_fin(mut self, place: u32) -> Self {
        self.fin = place;
        self
    }

    pub fn point(&self) -> Vec3 {
        Vec3::new(self.x, self.y, self.z_top)
    }

    pub fn normal(&self) -> Vec3 {
        Vec3::from_array(self.normal).normalize_or(-Vec3::Z)
    }
}

/// The fins drawn by hand among some supports, each as the ids of its points
/// from end to end. Erasing the middle of a fin makes it two.
pub fn fins<'a>(supports: impl IntoIterator<Item = &'a Support>) -> Vec<Vec<u64>> {
    let mut points: Vec<(u64, u64, u32, u64)> = supports
        .into_iter()
        .filter(|s| s.manual && s.fin > 0)
        .map(|s| (s.object_id, s.group, s.fin, s.id))
        .collect();
    points.sort_unstable();
    points
        .chunk_by(|a, b| (a.0, a.1) == (b.0, b.1) && a.2.checked_add(1) == Some(b.2))
        .map(|run| run.iter().map(|p| p.3).collect())
        .collect()
}

/// How many supports there are, a fin drawn by hand as one.
pub fn count(supports: &[Support]) -> usize {
    supports.iter().filter(|s| s.fin == 0).count() + fins(supports).len()
}

pub fn needs_support(normal: [f32; 3], overhang_deg: f32) -> bool {
    if normal[2] >= -0.02 {
        return false;
    }
    let down = (-normal[2]).clamp(0.0, 1.0).acos();
    let slope_from_vertical = std::f32::consts::FRAC_PI_2 - down;
    slope_from_vertical.to_degrees() + 0.05 >= overhang_deg
}

/// Support meshes split by part, so the view can color or hide each kind.
#[derive(Clone, Debug)]
pub struct SupportParts {
    pub contacts: Mesh,
    pub necks: Mesh,
    pub trunks: Mesh,
    pub feet: Mesh,
    pub branches: Mesh,
    pub braces: Mesh,
}

impl SupportParts {
    pub fn empty() -> Self {
        Self {
            contacts: Mesh::empty(),
            necks: Mesh::empty(),
            trunks: Mesh::empty(),
            feet: Mesh::empty(),
            branches: Mesh::empty(),
            braces: Mesh::empty(),
        }
    }

    pub fn append(&mut self, other: &SupportParts) {
        self.contacts.append(&other.contacts);
        self.necks.append(&other.necks);
        self.trunks.append(&other.trunks);
        self.feet.append(&other.feet);
        self.branches.append(&other.branches);
        self.braces.append(&other.braces);
    }

    pub fn append_into(&self, mesh: &mut Mesh) {
        mesh.append(&self.contacts);
        mesh.append(&self.necks);
        mesh.append(&self.trunks);
        mesh.append(&self.feet);
        mesh.append(&self.branches);
        mesh.append(&self.braces);
    }

    pub fn triangle_count(&self) -> usize {
        self.contacts.triangle_count()
            + self.necks.triangle_count()
            + self.trunks.triangle_count()
            + self.feet.triangle_count()
            + self.branches.triangle_count()
            + self.braces.triangle_count()
    }
}

/// The cone (or ball) that touches the model.
/// Where a ball contact's middle sits, and its radius: see
/// [`route::ball_radius`] for why it is as wide as it is.
pub fn ball_contact(c: &route::Contact) -> (Vec3, f32) {
    (
        route::ball_middle(c.surface, c.dir, c.r_ball, c.depth),
        c.r_ball,
    )
}

/// How finely the round parts of supports are drawn: the edges of a
/// contact's ball and of a round shaft stay within this of the true round
/// shape, a quarter of a 20 µm pixel, and the middle of a ball's facet
/// within twice it, so a ball prints as a ball and not as a die. Joint
/// balls, mostly hidden inside the shafts that meet in them, are drawn
/// half as finely.
const ROUND_TOL: f32 = 0.005;

/// Sides for a round shaft `r` in radius. A hexagon or square section
/// keeps its own sides whatever this says.
fn shaft_sides(r: f32) -> usize {
    geom::round_sides(r, ROUND_TOL, 12, 48)
}

/// Stacks and slices for a ball `r` in radius, staying within `tol` of the
/// true sphere.
fn ball_grid(r: f32, tol: f32, most: usize) -> (usize, usize) {
    let slices = geom::round_sides(r, tol, 16, most).div_ceil(2) * 2;
    (slices / 2, slices)
}

/// A joint where shafts meet at `at`, swallowing the corners of every cap
/// `r` in radius, `corner` times that at its corners, that ends in it.
fn joint_mesh(at: Vec3, r: f32, corner: f32) -> Mesh {
    let radius = r * corner * 1.02;
    let (stacks, slices) = ball_grid(radius, ROUND_TOL * 2.0, 24);
    ball(at, radius, stacks, slices)
}

fn contact_mesh(c: &route::Contact, section: SectionShape) -> Mesh {
    if c.r_ball > 0.0 {
        let (middle, r) = ball_contact(c);
        let (stacks, slices) = ball_grid(r, ROUND_TOL, 32);
        return sphere(middle, r, stacks, slices);
    }
    let apex = c.surface - c.dir * c.depth;
    shaft(
        apex,
        (c.r_contact * 0.35).max(0.04),
        c.surface + c.dir * 0.02,
        c.r_contact.max(0.06),
        section,
        shaft_sides(c.r_contact),
    )
}

impl Forest {
    /// Meshes for every routed piece.
    pub fn parts(&self, style: &SupportStyle) -> SupportParts {
        let section = style.section;
        let mut parts = SupportParts::empty();
        for c in &self.contacts {
            parts.contacts.append(&contact_mesh(c, section));
        }
        for s in &self.segs {
            let piece = shaft(s.a, s.ra, s.b, s.rb, section, shaft_sides(s.ra.max(s.rb)));
            match s.part {
                Part::Neck => parts.necks.append(&piece),
                Part::Branch => parts.branches.append(&piece),
                Part::Trunk => parts.trunks.append(&piece),
                Part::Brace => parts.braces.append(&piece),
            }
        }
        // A joint must contain the corners of every cap that ends in it, or
        // a corner hangs below the ball and prints as a speck in mid-air.
        let (_, corner) = section_ring(section, 10);
        for &(at, r) in &self.joints {
            parts.branches.append(&joint_mesh(at, r, corner));
        }
        for f in &self.feet {
            parts.feet.append(&shaft(
                f.base,
                f.r_base,
                f.top,
                f.r_top,
                section,
                shaft_sides(f.r_base.max(f.r_top)),
            ));
        }
        parts
    }
}

/// The contact and neck of one tip, for hover previews and highlights.
/// `pos` and `normal` are in plate coordinates.
pub fn tip_preview(pos: Vec3, normal: Vec3, size: TipSize, style: &SupportStyle) -> Mesh {
    let st = style.sanitized();
    let dims = route::tip_dims(&st, size);
    let dir = route::tip_direction(normal, st.tip_tilt_deg);
    let c = route::Contact {
        support: 0,
        surface: pos,
        dir,
        r_contact: dims.r_contact,
        r_neck: dims.r_top,
        depth: st.contact_depth,
        r_ball: if st.ball {
            route::ball_radius(dims.r_top, dims.r_contact, dir)
        } else {
            0.0
        },
    };
    let mut mesh = contact_mesh(&c, st.section);
    mesh.append(&shaft(
        pos,
        dims.r_top,
        pos + dir * dims.len,
        dims.r_knee,
        st.section,
        shaft_sides(dims.r_knee),
    ));
    mesh
}

/// A drain or plug. `into` points from the surface into the model.
/// The outer radius is at the mouth, `extend` mm outside the surface.
/// The inner radius is `depth` mm inside the model.
/// A plug standing on its inner end: `length` tall, `end` in radius at
/// the bottom and `face` at the top, the face that shows once it is back
/// in its hole.
pub fn plug_mesh(face: f32, end: f32, length: f32) -> Mesh {
    tapered(
        Vec3::ZERO,
        end.max(0.05),
        Vec3::Z * length.max(0.05),
        face.max(0.05),
        24,
        true,
    )
}

pub fn hole_mesh(
    origin: Vec3,
    into: Vec3,
    outer_r: f32,
    inner_r: f32,
    extend: f32,
    depth: f32,
) -> Mesh {
    let axis = into.normalize_or_zero();
    if axis.length_squared() < 0.5 {
        return Mesh::empty();
    }
    let mouth = origin - axis * extend.max(0.0);
    let tip = origin + axis * depth.max(0.05);
    tapered(mouth, outer_r.max(0.05), tip, inner_r.max(0.05), 16, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flat_down_face_wants_a_support_and_a_wall_does_not() {
        assert!(needs_support([0.0, 0.0, -1.0], 45.0));
        assert!(!needs_support([1.0, 0.0, 0.0], 45.0));
        assert!(!needs_support([0.0, 0.0, 1.0], 45.0));
        let n = Vec3::new(1.0, 0.0, -1.0).normalize();
        assert!(needs_support(n.to_array(), 44.0));
        assert!(!needs_support(n.to_array(), 46.0));
    }

    #[test]
    fn styles_saved_before_tall_pillar_groups_match_their_presets() {
        for preset in PRESETS {
            let mut json = serde_json::to_value(preset.style).unwrap();
            let map = json.as_object_mut().unwrap();
            assert!(map.remove("lone_pillar_mm").is_some());
            assert!(map.remove("pillar_group").is_some());
            let old: SupportStyle = serde_json::from_value(json).unwrap();
            assert_eq!(old.sanitized(), preset.style.sanitized(), "{}", preset.name);
        }
    }

    #[test]
    fn old_plates_still_parse_their_supports() {
        let json = r#"{"id":3,"object_id":1,"x":1.0,"y":2.0,"z_top":5.0,"z_base":0.0}"#;
        let s: Support = serde_json::from_str(json).unwrap();
        assert!(!s.local);
        assert_eq!(s.tip, TipSize::Normal);
        assert_eq!(s.normal(), -Vec3::Z);
        let style: SupportStyle = serde_json::from_str(
            r#"{"overhang_deg":45,"spacing_mm":3,"contact_mm":0.4,"contact_depth":0.3,"ball":false,
            "tip_upper_mm":0.45,"tip_lower_mm":0.8,"tip_len_mm":2.4,"trunk_mm":1.2,"branch_deg":45,
            "cluster_mm":7,"foot_mm":0.8,"brace_mm":0.42}"#,
        )
        .unwrap();
        assert_eq!(style.mode, SupportMode::Tree);
        assert_eq!(style.max_tips_per_trunk, 8);
        assert!((style.clearance_mm - 0.6).abs() < 1e-6);
    }

    #[test]
    fn style_fingerprint_changes_with_any_setting() {
        let a = PRESETS[1].style;
        let mut b = a;
        b.cluster_mm += 0.5;
        assert_ne!(a.fingerprint(), b.fingerprint());
        b = a;
        b.mode = SupportMode::Pillars;
        assert_ne!(a.fingerprint(), b.fingerprint());
        assert_eq!(a.fingerprint(), PRESETS[1].style.fingerprint());
    }

    /// Directed edges that are not matched by the same edge running the
    /// other way, with points merged to 0.1 µm. Zero means every piece is a
    /// closed, consistently wound shell.
    pub(super) fn open_edges(m: &Mesh) -> usize {
        use std::collections::HashMap;
        let q = |v: [f32; 3]| {
            (
                (v[0] * 1e4).round() as i64,
                (v[1] * 1e4).round() as i64,
                (v[2] * 1e4).round() as i64,
            )
        };
        let mut count: HashMap<_, i32> = HashMap::new();
        for t in m.indices.chunks_exact(3) {
            for k in 0..3 {
                let a = q(m.vertices[t[k] as usize]);
                let b = q(m.vertices[t[(k + 1) % 3] as usize]);
                if a == b {
                    continue;
                }
                *count.entry((a, b)).or_default() += 1;
                *count.entry((b, a)).or_default() -= 1;
            }
        }
        count.values().filter(|v| **v != 0).count()
    }

    #[test]
    fn every_support_piece_is_a_closed_outward_shell() {
        let style = PRESETS[1].style;
        let check = |m: &Mesh, what: &str| {
            assert!(m.triangle_count() > 0, "{what} is empty");
            assert_eq!(open_edges(m), 0, "{what} has open or flipped edges");
            assert!(m.signed_volume_mm3() > 0.0, "{what} is inside out");
        };
        for section in [
            SectionShape::Hexagon,
            SectionShape::Round,
            SectionShape::Square,
        ] {
            let a = Vec3::new(1.0, 2.0, 9.0);
            let b = Vec3::new(3.0, 1.0, 4.0);
            check(&shaft(a, 0.4, b, 0.7, section, 10), "shaft");
            for ball_tip in [false, true] {
                let c = route::Contact {
                    support: 1,
                    surface: a,
                    dir: (b - a).normalize(),
                    r_contact: 0.2,
                    r_neck: 0.25,
                    depth: 0.3,
                    r_ball: if ball_tip { 0.3 } else { 0.0 },
                };
                check(&contact_mesh(&c, section), "contact");
            }
        }
        check(&geom::ball(Vec3::new(1.0, 1.0, 1.0), 0.6, 6, 12), "joint");
        let raft = support_raft(&[(0.0, 0.0), (6.0, 1.0), (20.0, 20.0)], 2.5, 1.0, 2.0, 30.0)
            .expect("raft");
        check(&raft, "raft");
        let preview = tip_preview(Vec3::new(1.0, 1.0, 5.0), -Vec3::Z, TipSize::Normal, &style);
        assert_eq!(open_edges(&preview), 0, "tip preview");
    }

    #[test]
    fn a_ball_contact_snaps_above_the_face_and_leaves_a_nub() {
        for preset in PRESETS {
            let st = preset.style.sanitized();
            assert!(st.ball, "{} starts with cones", preset.name);
            for size in TipSize::ALL {
                let dims = route::tip_dims(&st, size);
                let dir = Vec3::new(0.3, 0.0, -1.0).normalize();
                let c = route::Contact {
                    support: 1,
                    surface: Vec3::new(3.0, 4.0, 20.0),
                    dir,
                    r_contact: dims.r_contact,
                    r_neck: dims.r_top,
                    depth: st.contact_depth,
                    r_ball: route::ball_radius(dims.r_top, dims.r_contact, dir),
                };
                let (middle, r) = ball_contact(&c);
                let up = (middle - c.surface).dot(c.dir);
                let what = format!("{} {:?}", preset.name, size);
                // Its widest ring is outside the face, and some of it inside.
                assert!(
                    up >= r * 0.29,
                    "{what}: the ball's widest ring is in the model"
                );
                assert!(up < r, "{what}: the ball does not reach the model");
                assert!((middle - c.surface).cross(c.dir).length() < 1e-5);
                // Walk out along the neck to where it comes out of the ball.
                let neck_r = |t: f32| dims.r_top + (dims.r_knee - dims.r_top) * t / dims.len;
                let mut t = up;
                while r * r - (t - up) * (t - up) > neck_r(t) * neck_r(t) {
                    t += 0.0005;
                }
                // The neck is narrower there than the ball is where it meets
                // the face, so that is where it snaps: outside the model.
                let at_face = (r * r - up * up).sqrt();
                assert!(
                    neck_r(t) < at_face * 0.9,
                    "{what}: the neck comes out {} wide, the ball meets the face {} wide",
                    neck_r(t),
                    at_face
                );
                // And it stands out from the face about as far as the
                // ball is wide across, a nub, not a scrape.
                assert!(t > r * 0.8, "{what}: it would snap right at the face");
            }
        }
    }

    #[test]
    fn a_ball_under_a_leaning_tip_hangs_nothing_off_its_neck() {
        // The ball's lowest point lies off the neck's middle line by its
        // radius times the sine of the lean: it must stay inside the neck,
        // or the bottom of the ball prints in mid-air.
        for preset in PRESETS {
            let st = preset.style.sanitized();
            let dims = route::tip_dims(&st, TipSize::Normal);
            for deg in [0.0f32, 20.0, 35.0, 45.0, 50.0, 65.0, 80.0] {
                let (s, co) = deg.to_radians().sin_cos();
                let dir = Vec3::new(s, 0.0, -co);
                let c = route::Contact {
                    support: 1,
                    surface: Vec3::new(0.0, 0.0, 20.0),
                    dir,
                    r_contact: dims.r_contact,
                    r_neck: dims.r_top,
                    depth: st.contact_depth,
                    r_ball: route::ball_radius(dims.r_top, dims.r_contact, dir),
                };
                let (middle, r) = ball_contact(&c);
                let low = middle - Vec3::Z * r;
                let off = (low - c.surface).cross(c.dir).length();
                assert!(
                    off <= dims.r_top * 0.86 + 1e-4 || r <= dims.r_top.max(0.08) + 1e-5,
                    "{} at {deg} degrees: the ball's lowest point is {off} off the neck's line",
                    preset.name
                );
                // Leaning a little, it is as big as ever.
                if deg <= 30.0 {
                    assert!((r - (dims.r_top * 1.5).max(0.08)).abs() < 1e-5);
                }
                // A foot standing on the model keeps the whole ball.
                let up = Vec3::new(s, 0.0, co);
                assert!(
                    (route::ball_radius(dims.r_top, dims.r_contact, up)
                        - (dims.r_top * 1.5).max(0.08))
                    .abs()
                        < 1e-5
                );
            }
        }
    }

    #[test]
    fn a_ball_contact_is_drawn_round_enough_to_print_round() {
        // Every facet of a contact's ball lies within half a 20 µm pixel of
        // the true sphere, from the finest tip to the strongest.
        for preset in PRESETS {
            let st = preset.style.sanitized();
            for size in TipSize::ALL {
                let dims = route::tip_dims(&st, size);
                let dir = -Vec3::Z;
                let c = route::Contact {
                    support: 1,
                    surface: Vec3::new(0.0, 0.0, 10.0),
                    dir,
                    r_contact: dims.r_contact,
                    r_neck: dims.r_top,
                    depth: st.contact_depth,
                    r_ball: route::ball_radius(dims.r_top, dims.r_contact, dir),
                };
                let (middle, r) = ball_contact(&c);
                let ball = contact_mesh(&c, st.section);
                for t in ball.indices.chunks_exact(3) {
                    let [a, b, d] =
                        [0, 1, 2].map(|k| Vec3::from_array(ball.vertices[t[k] as usize]));
                    let inward = r - ((a + b + d) / 3.0 - middle).length();
                    assert!(
                        inward <= ROUND_TOL * 2.2,
                        "{} {:?}: a facet {inward} mm inside the sphere",
                        preset.name,
                        size
                    );
                }
            }
        }
        // A round shaft is round too; a hexagon keeps its six sides.
        assert!(shaft_sides(0.6) >= 24);
        let hex = shaft(
            Vec3::ZERO,
            0.6,
            Vec3::Z * 5.0,
            0.6,
            SectionShape::Hexagon,
            shaft_sides(0.6),
        );
        assert!(
            (12..=14).contains(&hex.vertices.len()),
            "{}",
            hex.vertices.len()
        );
    }

    #[test]
    fn joints_swallow_the_corners_of_the_caps_that_meet_in_them() {
        // A ball's facets sit inside its nominal radius and a hexagon's
        // corners stick out past its own. The joint must still contain them.
        let style = PRESETS[1].style;
        let (seg, corner) = geom::section_ring(style.section, 10);
        assert_eq!(seg, 6);
        let r = 0.5;
        let joint = joint_mesh(Vec3::ZERO, r, corner);
        let bvh = crate::bvh::Bvh::build(&joint.vertices, &joint.indices);
        for i in 0..24 {
            let t = i as f32 / 24.0 * std::f32::consts::TAU;
            for tilt in [0.0f32, 0.6, 1.2] {
                let p =
                    Vec3::new(t.cos() * tilt.cos(), t.sin() * tilt.cos(), tilt.sin()) * r * corner;
                assert!(bvh.inside(p * 0.999), "cap corner {p} pokes out");
            }
        }
    }

    #[test]
    fn a_routed_plate_meshes_every_part() {
        let m = crate::mesh::box_mesh([0.0, 0.0, 10.0], [10.0, 10.0, 12.0]);
        let bvh = crate::bvh::Bvh::build(&m.vertices, &m.indices);
        let style = PRESETS[1].style;
        let tips: Vec<TipIn> = (0..9)
            .map(|i| TipIn {
                id: i as u64 + 1,
                pos: Vec3::new(2.0 + (i % 3) as f32 * 3.0, 2.0 + (i / 3) as f32 * 3.0, 10.0),
                normal: -Vec3::Z,
                size: TipSize::Normal,
                island: false,
            })
            .collect();
        let forest = route::route(
            &tips,
            &bvh,
            &RouteParams {
                style,
                bed_z: 0.0,
                platform_only: false,
                braces: true,
                brace_dist: 8.0,
                brace_angle: 45.0,
            },
        );
        let parts = forest.parts(&style);
        assert!(parts.contacts.triangle_count() > 0);
        assert!(parts.necks.triangle_count() > 0);
        assert!(parts.trunks.triangle_count() > 0);
        assert!(parts.feet.triangle_count() > 0);
        let preview = tip_preview(Vec3::new(1.0, 1.0, 5.0), -Vec3::Z, TipSize::Strong, &style);
        assert!(preview.triangle_count() > 0);
    }
}
