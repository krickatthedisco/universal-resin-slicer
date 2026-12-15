//! Carrying cases for miniatures: a block to print in soft TPU, open at the
//! top, with a pocket shaped to each mini.
//!
//! Each pocket follows its mini seen from the opening. For every point of
//! the plan, a ray down onto the mini finds its lowest point there, and the
//! pocket's floor goes just under it: the block is a height map, so nothing
//! on the mini can ever be caught below a lip, and the whole case comes out
//! as one closed solid. Around that, the fit is loosened as much as asked,
//! thin TPU is taken away, scoops are cut for fingers, and small bumps are
//! set on the walls that the mini clicks past.
//!
//! Heights run up to the open face at the top of the block. A case may open
//! on another side, in which case the minis are turned so that side is up
//! before anything else happens, and the block prints open side up.

use crate::bvh::{Bvh, Hit};
use crate::csg::{CancelToken, Solid};
use crate::label::{self, Label};
use crate::mesh::{self, Mesh};
use crate::shapes;
use crate::text::TextStyle;
use anyhow::{Context, Result, anyhow, bail};
use glam::{EulerRot, Mat4, Quat, Vec2, Vec3};
use image::{Rgb, RgbImage, Rgba, RgbaImage};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::borrow::Borrow;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The version of the project files this reads and writes.
pub const PROJECT_SCHEMA_VERSION: u32 = 1;

/// The sizes round bases are sold in, in millimetres. A base close to one
/// of these is taken to be exactly that size.
const STANDARD_BASE_MM: &[f32] = &[20.0, 25.0, 28.5, 32.0, 40.0, 50.0, 60.0, 80.0, 100.0];

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

/// The side of the block the minis go in through.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrontFace {
    /// The top, the usual choice: the minis drop in.
    #[default]
    Top,
    /// The underside.
    Bottom,
    /// The side facing the front of the plate.
    Front,
    /// The side facing the back of the plate.
    Back,
    /// The left side.
    Left,
    /// The right side.
    Right,
}

impl FrontFace {
    pub const ALL: [FrontFace; 6] = [
        Self::Top,
        Self::Bottom,
        Self::Front,
        Self::Back,
        Self::Left,
        Self::Right,
    ];

    /// The way the minis move going in.
    pub fn insertion_axis(self) -> Vec3 {
        match self {
            Self::Top => -Vec3::Z,
            Self::Bottom => Vec3::Z,
            Self::Front => Vec3::Y,
            Self::Back => -Vec3::Y,
            Self::Left => Vec3::X,
            Self::Right => -Vec3::X,
        }
    }

    /// The turn that puts the open side on top.
    pub fn world_to_case(self) -> Quat {
        match self {
            Self::Top => Quat::IDENTITY,
            Self::Bottom => Quat::from_rotation_x(std::f32::consts::PI),
            Self::Front => Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2),
            Self::Back => Quat::from_rotation_x(std::f32::consts::FRAC_PI_2),
            Self::Left => Quat::from_rotation_y(std::f32::consts::FRAC_PI_2),
            Self::Right => Quat::from_rotation_y(-std::f32::consts::FRAC_PI_2),
        }
    }
}

/// How big the block is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum BlockSizeMode {
    /// As big as the pockets, their walls and the floor need.
    #[default]
    AutoFit,
    /// Exactly these outside sizes, 20 to 400 mm each.
    Fixed {
        length_mm: f32,
        width_mm: f32,
        height_mm: f32,
    },
    /// To slide into a box or drawer measured on the inside.
    MatchContainer {
        inside_length_mm: f32,
        inside_width_mm: f32,
        inside_height_mm: f32,
        /// Added on each side: -0.5 leaves half a millimetre all round.
        fit_tolerance_mm: f32,
    },
}

/// How firmly bumps in the pocket walls hold the minis in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetentionLevel {
    Off,
    Light,
    #[default]
    Normal,
    Firm,
}

impl RetentionLevel {
    fn interference_scale(self) -> f32 {
        match self {
            Self::Off => 0.0,
            Self::Light => 0.65,
            Self::Normal => 1.0,
            Self::Firm => 1.35,
        }
    }

    fn target_feature_count(self) -> usize {
        match self {
            Self::Off => 0,
            Self::Light => 2,
            Self::Normal => 3,
            Self::Firm => 4,
        }
    }
}

/// How closely a pocket grips a mini's round or square base.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BaseFit {
    Loose,
    #[default]
    Snug,
    /// Touching the base, so it stays by rubbing on the walls.
    Friction,
}

impl BaseFit {
    fn rim_clearance_override(self, base_clearance_mm: f32) -> f32 {
        match self {
            Self::Loose => base_clearance_mm + 0.25,
            Self::Snug => (base_clearance_mm * 0.5).min(0.25),
            Self::Friction => -0.1,
        }
    }
}

/// Letters on the block, sunk in or standing out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LabelStyle {
    #[default]
    None,
    Debossed,
    Embossed,
}

/// What is written on the block, and how.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LabelConfig {
    pub style: LabelStyle,
    pub depth_mm: f32,
    pub font_size_mm: f32,
    pub per_pocket: bool,
    pub side_label: Option<String>,
}

impl Default for LabelConfig {
    fn default() -> Self {
        Self {
            style: LabelStyle::None,
            depth_mm: 0.6,
            font_size_mm: 4.5,
            per_pocket: false,
            side_label: None,
        }
    }
}

/// Holes for magnets in the block's top corners.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct MagnetPockets {
    pub diameter_mm: f32,
    pub depth_mm: f32,
    pub inset_from_edge_mm: f32,
}

impl Default for MagnetPockets {
    fn default() -> Self {
        Self {
            diameter_mm: 6.0,
            depth_mm: 3.0,
            inset_from_edge_mm: 6.0,
        }
    }
}

/// Round holes up from below into the solid parts of the block.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct LighteningGrid {
    pub hole_diameter_mm: f32,
    pub spacing_mm: f32,
    pub min_wall_mm: f32,
    pub min_solid_depth_mm: f32,
}

impl Default for LighteningGrid {
    fn default() -> Self {
        Self {
            hole_diameter_mm: 6.0,
            spacing_mm: 12.0,
            min_wall_mm: 2.4,
            min_solid_depth_mm: 10.0,
        }
    }
}

/// The extras a block can have.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BlockAddons {
    pub labels: LabelConfig,
    pub magnet_pockets: Option<MagnetPockets>,
    pub lightening_grid: Option<LighteningGrid>,
}

/// Every setting for a case. The defaults suit 95A TPU and a 0.4 mm nozzle.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GlobalParams {
    pub front_face: FrontFace,
    pub block_size_mode: BlockSizeMode,
    /// TPU between the pockets and the outside, 1.5 to 30 mm.
    pub side_margin_mm: f32,
    /// How far each mini's highest point sits below the top, 0 to 20 mm.
    pub front_face_margin_mm: f32,
    /// TPU under the deepest pocket, 1.2 to 20 mm.
    pub floor_thickness_mm: f32,
    /// The least TPU between two pockets, 1.2 to 20 mm.
    pub wall_between_voids_mm: f32,
    /// The gap all round each mini, 0 to 3 mm.
    pub clearance_mm: f32,
    /// How closely each pocket follows its mini (0 = a loose, rounded pocket with a
    /// nearly flat floor, 100 = a tight shrink-wrap, default 70).
    pub conformity_pct: f32,
    /// How far the floors and shelves inside the pockets are rounded off, 0
    /// to 5 mm.
    pub smoothing_radius_mm: f32,
    /// TPU thinner than this is left out, 0.8 to 3 mm.
    pub min_feature_size_mm: f32,
    /// How much the pocket walls lean outward toward the opening, 0 to 5
    /// degrees.
    pub draft_angle_deg: f32,
    pub retention_level: RetentionLevel,
    /// How far the TPU gives as a mini clicks past a bump, 0 to 2 mm.
    pub retention_interference_mm: f32,
    /// Bumps and finger scoops keep off parts of a mini thinner than this, 1
    /// to 10 mm.
    pub fragile_part_threshold_mm: f32,
    pub base_fit: BaseFit,
    /// Finger scoops beside each pocket, 0 to 4.
    pub finger_notches: u8,
    /// How wide each finger scoop is, 8 to 40 mm.
    pub notch_width_mm: f32,
    /// How deep each finger scoop goes, as a percentage of its pocket's
    /// depth, 20 to 100.
    pub notch_depth_pct: f32,
    /// The chamfer round each pocket's opening, 0 to 3 mm.
    pub front_edge_chamfer_mm: f32,
    /// How far the block's upright corners are rounded, 0 to 20 mm.
    pub block_corner_radius_mm: f32,
    /// A chamfer round the bottom of the block, 0 to 5 mm.
    pub block_edge_chamfer_mm: f32,
    /// A chamfer round the top of the block, 0 to 5 mm.
    pub block_top_chamfer_mm: f32,
    /// How finely the pockets follow the minis, 0.1 to 1 mm.
    pub mesh_resolution_mm: f32,
    /// The TPU's weight in grams per cubic centimetre, for the weight shown.
    pub tpu_density_g_cm3: f32,
    pub addons: BlockAddons,
}

impl Default for GlobalParams {
    fn default() -> Self {
        Self {
            front_face: FrontFace::Top,
            block_size_mode: BlockSizeMode::AutoFit,
            side_margin_mm: 4.0,
            front_face_margin_mm: 1.0,
            floor_thickness_mm: 2.0,
            wall_between_voids_mm: 2.0,
            clearance_mm: 0.5,
            conformity_pct: 70.0,
            smoothing_radius_mm: 1.0,
            min_feature_size_mm: 1.2,
            draft_angle_deg: 0.0,
            retention_level: RetentionLevel::Normal,
            retention_interference_mm: 0.6,
            fragile_part_threshold_mm: 2.5,
            base_fit: BaseFit::Snug,
            finger_notches: 1,
            notch_width_mm: 18.0,
            notch_depth_pct: 60.0,
            front_edge_chamfer_mm: 0.8,
            block_corner_radius_mm: 3.0,
            block_edge_chamfer_mm: 0.0,
            block_top_chamfer_mm: 0.0,
            mesh_resolution_mm: 0.25,
            tpu_density_g_cm3: 1.21,
            addons: BlockAddons::default(),
        }
    }
}

impl GlobalParams {
    /// These settings with every number brought into its range.
    pub fn sanitized(&self) -> Self {
        let mut p = self.clone();
        p.block_size_mode = match p.block_size_mode {
            BlockSizeMode::AutoFit => BlockSizeMode::AutoFit,
            BlockSizeMode::Fixed {
                length_mm,
                width_mm,
                height_mm,
            } => BlockSizeMode::Fixed {
                length_mm: clamp_finite(length_mm, 20.0, 400.0, 100.0),
                width_mm: clamp_finite(width_mm, 20.0, 400.0, 100.0),
                height_mm: clamp_finite(height_mm, 20.0, 400.0, 50.0),
            },
            BlockSizeMode::MatchContainer {
                inside_length_mm,
                inside_width_mm,
                inside_height_mm,
                fit_tolerance_mm,
            } => BlockSizeMode::MatchContainer {
                inside_length_mm: clamp_finite(inside_length_mm, 20.0, 400.0, 100.0),
                inside_width_mm: clamp_finite(inside_width_mm, 20.0, 400.0, 100.0),
                inside_height_mm: clamp_finite(inside_height_mm, 20.0, 400.0, 50.0),
                fit_tolerance_mm: clamp_finite(fit_tolerance_mm, -5.0, 0.0, -0.5),
            },
        };
        p.side_margin_mm = clamp_finite(p.side_margin_mm, 1.5, 30.0, 4.0);
        p.front_face_margin_mm = clamp_finite(p.front_face_margin_mm, 0.0, 20.0, 1.0);
        p.floor_thickness_mm = clamp_finite(p.floor_thickness_mm, 1.2, 20.0, 2.0);
        p.wall_between_voids_mm = clamp_finite(p.wall_between_voids_mm, 1.2, 20.0, 2.0);
        p.clearance_mm = clamp_finite(p.clearance_mm, 0.0, 3.0, 0.5);
        p.conformity_pct = clamp_finite(p.conformity_pct, 0.0, 100.0, 70.0);
        p.smoothing_radius_mm = clamp_finite(p.smoothing_radius_mm, 0.0, 5.0, 1.0);
        p.min_feature_size_mm = clamp_finite(p.min_feature_size_mm, 0.8, 3.0, 1.2);
        p.draft_angle_deg = clamp_finite(p.draft_angle_deg, 0.0, 5.0, 0.0);
        p.retention_interference_mm = clamp_finite(p.retention_interference_mm, 0.0, 2.0, 0.6);
        p.fragile_part_threshold_mm = clamp_finite(p.fragile_part_threshold_mm, 1.0, 10.0, 2.5);
        p.finger_notches = p.finger_notches.min(4);
        p.notch_width_mm = clamp_finite(p.notch_width_mm, 8.0, 40.0, 18.0);
        p.notch_depth_pct = clamp_finite(p.notch_depth_pct, 20.0, 100.0, 60.0);
        p.front_edge_chamfer_mm = clamp_finite(p.front_edge_chamfer_mm, 0.0, 3.0, 0.8);
        p.block_corner_radius_mm = clamp_finite(p.block_corner_radius_mm, 0.0, 20.0, 3.0);
        p.block_edge_chamfer_mm = clamp_finite(p.block_edge_chamfer_mm, 0.0, 5.0, 0.0);
        p.block_top_chamfer_mm = clamp_finite(p.block_top_chamfer_mm, 0.0, 5.0, 0.0);
        p.mesh_resolution_mm = clamp_finite(p.mesh_resolution_mm, 0.1, 1.0, 0.25);
        p.tpu_density_g_cm3 = clamp_finite(p.tpu_density_g_cm3, 0.5, 3.0, 1.21);
        p
    }
}

/// Settings one mini has for itself, over the case's own.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MiniOverrides {
    pub front_face_margin_mm: Option<f32>,
    pub clearance_mm: Option<f32>,
    pub conformity_pct: Option<f32>,
    pub smoothing_radius_mm: Option<f32>,
    pub draft_angle_deg: Option<f32>,
    pub retention_level: Option<RetentionLevel>,
    pub retention_interference_mm: Option<f32>,
    pub fragile_part_threshold_mm: Option<f32>,
    pub base_fit: Option<BaseFit>,
    pub finger_notches: Option<u8>,
    pub notch_width_mm: Option<f32>,
    pub notch_depth_pct: Option<f32>,
}

/// The settings one mini ends up with.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ResolvedMiniParams {
    pub front_face_margin_mm: f32,
    pub clearance_mm: f32,
    pub conformity_pct: f32,
    pub smoothing_radius_mm: f32,
    pub draft_angle_deg: f32,
    pub retention_level: RetentionLevel,
    pub retention_interference_mm: f32,
    pub fragile_part_threshold_mm: f32,
    pub base_fit: BaseFit,
    pub finger_notches: u8,
    pub notch_width_mm: f32,
    pub notch_depth_pct: f32,
}

impl ResolvedMiniParams {
    pub fn resolve(global: &GlobalParams, ov: &MiniOverrides) -> Self {
        let g = global.sanitized();
        let raw_front_margin = ov.front_face_margin_mm.unwrap_or(g.front_face_margin_mm);
        Self {
            // Kept below 0 if it was set so, for the check to point out.
            front_face_margin_mm: if raw_front_margin.is_finite() {
                raw_front_margin.min(20.0)
            } else {
                g.front_face_margin_mm
            },
            clearance_mm: clamp_finite(
                ov.clearance_mm.unwrap_or(g.clearance_mm),
                0.0,
                3.0,
                g.clearance_mm,
            ),
            conformity_pct: clamp_finite(
                ov.conformity_pct.unwrap_or(g.conformity_pct),
                0.0,
                100.0,
                g.conformity_pct,
            ),
            smoothing_radius_mm: clamp_finite(
                ov.smoothing_radius_mm.unwrap_or(g.smoothing_radius_mm),
                0.0,
                5.0,
                g.smoothing_radius_mm,
            ),
            draft_angle_deg: clamp_finite(
                ov.draft_angle_deg.unwrap_or(g.draft_angle_deg),
                0.0,
                5.0,
                g.draft_angle_deg,
            ),
            retention_level: ov.retention_level.unwrap_or(g.retention_level),
            retention_interference_mm: clamp_finite(
                ov.retention_interference_mm
                    .unwrap_or(g.retention_interference_mm),
                0.0,
                2.0,
                g.retention_interference_mm,
            ),
            fragile_part_threshold_mm: clamp_finite(
                ov.fragile_part_threshold_mm
                    .unwrap_or(g.fragile_part_threshold_mm),
                1.0,
                10.0,
                g.fragile_part_threshold_mm,
            ),
            base_fit: ov.base_fit.unwrap_or(g.base_fit),
            finger_notches: ov.finger_notches.unwrap_or(g.finger_notches).min(4),
            notch_width_mm: clamp_finite(
                ov.notch_width_mm.unwrap_or(g.notch_width_mm),
                8.0,
                40.0,
                g.notch_width_mm,
            ),
            notch_depth_pct: clamp_finite(
                ov.notch_depth_pct.unwrap_or(g.notch_depth_pct),
                20.0,
                100.0,
                g.notch_depth_pct,
            ),
        }
    }
}

/// Ready-made settings to start from.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NamedPreset {
    pub name: String,
    pub description: String,
    pub layers: usize,
    pub params: GlobalParams,
}

impl NamedPreset {
    pub fn built_ins() -> Vec<NamedPreset> {
        vec![
            NamedPreset {
                name: "Everyday".into(),
                description: "Snug pockets for tabletop minis, with one finger scoop each".into(),
                layers: 1,
                params: GlobalParams::default(),
            },
            NamedPreset {
                name: "Display pieces".into(),
                description: "Looser pockets that flare toward the opening, and a light hold kept well away from thin parts".into(),
                layers: 1,
                params: GlobalParams {
                    clearance_mm: 0.8,
                    conformity_pct: 60.0,
                    retention_level: RetentionLevel::Light,
                    retention_interference_mm: 0.45,
                    fragile_part_threshold_mm: 3.5,
                    draft_angle_deg: 2.0,
                    ..GlobalParams::default()
                },
            },
            NamedPreset {
                name: "Travel".into(),
                description: "Thicker walls, a tight fit round each base and a firm hold".into(),
                layers: 2,
                params: GlobalParams {
                    side_margin_mm: 5.0,
                    floor_thickness_mm: 2.5,
                    wall_between_voids_mm: 2.5,
                    retention_level: RetentionLevel::Firm,
                    retention_interference_mm: 0.8,
                    base_fit: BaseFit::Friction,
                    ..GlobalParams::default()
                },
            },
            NamedPreset {
                name: "Simple shapes".into(),
                description: "Plain rounded pockets that print fast, with wide finger scoops".into(),
                layers: 1,
                params: GlobalParams {
                    conformity_pct: 15.0,
                    clearance_mm: 0.8,
                    smoothing_radius_mm: 2.0,
                    finger_notches: 2,
                    mesh_resolution_mm: 0.4,
                    ..GlobalParams::default()
                },
            },
        ]
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let json = serde_json::to_string_pretty(self)?;
        std::fs::write(path, json).with_context(|| format!("writing preset {}", path.display()))
    }

    pub fn load(path: &Path) -> Result<Self> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let preset: Self = serde_json::from_str(&text)?;
        Ok(preset)
    }
}

// ---------------------------------------------------------------------------
// What a case is made from
// ---------------------------------------------------------------------------

/// Where a mini sits and how it is turned and scaled.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Transform3D {
    pub position_mm: [f32; 3],
    /// Turns about X, then Y, then Z, in degrees.
    pub rotation_deg: [f32; 3],
    pub scale: f32,
}

impl Default for Transform3D {
    fn default() -> Self {
        Self {
            position_mm: [0.0; 3],
            rotation_deg: [0.0; 3],
            scale: 1.0,
        }
    }
}

impl Transform3D {
    pub fn matrix(&self) -> Mat4 {
        let rot = Quat::from_euler(
            EulerRot::XYZ,
            self.rotation_deg[0].to_radians(),
            self.rotation_deg[1].to_radians(),
            self.rotation_deg[2].to_radians(),
        );
        let s = if self.scale.is_finite() && self.scale > 1e-5 {
            self.scale
        } else {
            1.0
        };
        Mat4::from_scale_rotation_translation(
            Vec3::splat(s),
            rot,
            Vec3::from_array(self.position_mm),
        )
    }
}

/// What a painted spot on a mini asks of the bumps.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaintZoneKind {
    RetainHere,
    NeverTouch,
}

/// A painted spot on a mini, in the mini's own coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct PaintZone {
    pub kind: PaintZoneKind,
    /// Its middle.
    pub center_mm: [f32; 3],
    pub radius_mm: f32,
}

/// A finger scoop, placed on the case's plan.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct FingerNotch {
    /// Its middle, in millimetres from the block's front left corner.
    pub position_xy_mm: [f32; 2],
    /// How wide it is, 8 to 40 mm.
    pub width_mm: f32,
    /// How deep it goes, as a percentage of the pocket's depth.
    pub depth_pct: f32,
    /// The other mini it serves, when it lies between two pockets.
    pub joined_mini_id: Option<u64>,
}

/// The shape of a mini's base.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BaseShape {
    Round,
    Oval,
    Square,
    Rectangle,
}

/// The base found under a mini.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct DetectedBase {
    pub shape: BaseShape,
    /// Across X, or its diameter, set to the nearest size bases are sold in
    /// when close to it.
    pub size_x_mm: f32,
    /// Across Y.
    pub size_y_mm: f32,
    /// How thick its rim is, at a guess.
    pub thickness_mm: f32,
    /// Its middle, in the mini's own coordinates.
    pub center_local_mm: [f32; 3],
}

/// A mini in a case.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MiniatureEntry {
    pub id: u64,
    pub name: String,
    /// The file it came from.
    pub source_path: Option<PathBuf>,
    pub transform: Transform3D,
    #[serde(default)]
    pub overrides: MiniOverrides,
    #[serde(default)]
    pub paint_zones: Vec<PaintZone>,
    /// Finger scoops put in by hand. Without any, they are placed for it.
    #[serde(default)]
    pub custom_notches: Vec<FingerNotch>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detected_base: Option<DetectedBase>,
}

/// One block of a case. Blocks stack when a case has several.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CaseLayer {
    pub name: String,
    pub params: GlobalParams,
    pub miniatures: Vec<MiniatureEntry>,
}

impl Default for CaseLayer {
    fn default() -> Self {
        Self {
            name: "Layer 1".into(),
            params: GlobalParams::default(),
            miniatures: Vec::new(),
        }
    }
}

/// A saved case project: its blocks, and what they are for.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CaseProject {
    pub schema_version: u32,
    pub name: String,
    pub layers: Vec<CaseLayer>,
    /// Make every block as long and wide as the largest, so they stack.
    pub shared_footprint: bool,
    /// The printer's bed, to warn when a block does not fit on it.
    pub printer_bed_mm: Option<[f32; 3]>,
}

impl Default for CaseProject {
    fn default() -> Self {
        Self {
            schema_version: PROJECT_SCHEMA_VERSION,
            name: "Untitled Case".into(),
            layers: vec![CaseLayer::default()],
            shared_footprint: true,
            printer_bed_mm: None,
        }
    }
}

impl CaseProject {
    pub fn save(&self, path: &Path) -> Result<()> {
        let json = serde_json::to_string_pretty(self)?;
        std::fs::write(path, json).with_context(|| format!("saving project {}", path.display()))
    }

    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading project {}", path.display()))?;
        let project: Self = serde_json::from_str(&text)
            .with_context(|| format!("parsing project {}", path.display()))?;
        Ok(project)
    }
}

// ---------------------------------------------------------------------------
// Reading minis and finding their bases
// ---------------------------------------------------------------------------

/// Advice when a file's size says it is in the wrong units.
#[derive(Clone, Debug, PartialEq)]
pub struct UnitScaleWarning {
    pub largest_dim_mm: f32,
    pub suggested_scale: f32,
    pub message: String,
}

/// A mini read from a file, and a word of advice if its size looks wrong.
#[derive(Clone, Debug)]
pub struct LoadedMiniature {
    pub mesh: Mesh,
    pub unit_warning: Option<UnitScaleWarning>,
}

/// Reads a mini from any model file Amber opens.
pub fn import_miniature(path: &Path) -> Result<LoadedMiniature> {
    let mesh = mesh::load_mesh(path)?;
    Ok(LoadedMiniature {
        unit_warning: check_unit_scale(&mesh),
        mesh,
    })
}

/// Advice for a model too small or too big to be a mini in millimetres.
pub fn check_unit_scale(mesh: &Mesh) -> Option<UnitScaleWarning> {
    let (min, max) = mesh.bounds()?;
    let dims = [max[0] - min[0], max[1] - min[1], max[2] - min[2]];
    let largest = dims[0].max(dims[1]).max(dims[2]);
    if largest < 5.0 {
        let suggested = if largest < 0.2 { 1000.0 } else { 25.4 };
        Some(UnitScaleWarning {
            largest_dim_mm: largest,
            suggested_scale: suggested,
            message: format!(
                "Its longest side is only {largest:.1} mm · the file may be in inches or metres, so try it {suggested}× bigger"
            ),
        })
    } else if largest > 500.0 {
        Some(UnitScaleWarning {
            largest_dim_mm: largest,
            suggested_scale: 0.1,
            message: format!(
                "Its longest side is {largest:.0} mm · the file may be in the wrong units, so try it at a tenth of the size"
            ),
        })
    } else {
        None
    }
}

/// Looks for a flat round, oval, square or rectangular base at the bottom
/// of a mini.
pub fn detect_base(mesh: &Mesh) -> Option<DetectedBase> {
    let (min, max) = mesh.bounds()?;
    let height = max[2] - min[2];
    if height < 2.0 {
        return None;
    }
    // The points in the lowest 1.5 mm are the bottom of the base, and those
    // in the lowest 4.5 mm its rim.
    let bottom_band = min[2] + 0.6;
    let rim_band = min[2] + 4.5_f32.min(height * 0.25);

    let mut pts: Vec<Vec2> = Vec::new();
    let mut rim_z_max = min[2];
    for v in &mesh.vertices {
        if v[2] <= bottom_band {
            pts.push(Vec2::new(v[0], v[1]));
        }
        if v[2] <= rim_band {
            rim_z_max = rim_z_max.max(v[2]);
        }
    }
    if pts.len() < 8 {
        return None;
    }

    let (mut min_x, mut max_x) = (f32::MAX, f32::MIN);
    let (mut min_y, mut max_y) = (f32::MAX, f32::MIN);
    for p in &pts {
        min_x = min_x.min(p.x);
        max_x = max_x.max(p.x);
        min_y = min_y.min(p.y);
        max_y = max_y.max(p.y);
    }
    let sx = max_x - min_x;
    let sy = max_y - min_y;
    if sx < 10.0 || sy < 10.0 {
        return None;
    }

    let cx = 0.5 * (min_x + max_x);
    let cy = 0.5 * (min_y + max_y);
    let rx = (sx * 0.5).max(1e-3);
    let ry = (sy * 0.5).max(1e-3);

    // A square base reaches into the corners that a round one leaves empty.
    let mut outside_ellipse = 0usize;
    let mut near_perimeter = 0usize;
    for p in &pts {
        let nx = (p.x - cx) / rx;
        let ny = (p.y - cy) / ry;
        let ell = nx * nx + ny * ny;
        let box_norm = nx.abs().max(ny.abs());
        if box_norm > 0.85 {
            near_perimeter += 1;
            if ell > 1.08 {
                outside_ellipse += 1;
            }
        }
    }

    let aspect = (sx / sy).max(sy / sx);
    let is_rect = near_perimeter > 0 && (outside_ellipse as f32 / near_perimeter as f32) > 0.12;
    let shape = match (is_rect, aspect <= 1.12) {
        (false, true) => BaseShape::Round,
        (false, false) => BaseShape::Oval,
        (true, true) => BaseShape::Square,
        (true, false) => BaseShape::Rectangle,
    };

    let snap_standard = |d: f32| -> f32 {
        for &std_mm in STANDARD_BASE_MM {
            if (d - std_mm).abs() <= 0.8 {
                return std_mm;
            }
        }
        (d * 10.0).round() / 10.0
    };

    let size_x_mm = snap_standard(sx);
    let size_y_mm = if shape == BaseShape::Round || shape == BaseShape::Square {
        size_x_mm
    } else {
        snap_standard(sy)
    };

    Some(DetectedBase {
        shape,
        size_x_mm,
        size_y_mm,
        thickness_mm: (rim_z_max - min[2]).clamp(1.5, 5.0),
        center_local_mm: [cx, cy, min[2] + 0.5 * (rim_z_max - min[2]).clamp(1.5, 5.0)],
    })
}

// ---------------------------------------------------------------------------
// Laying minis down and packing them
// ---------------------------------------------------------------------------

/// The turn that lays a mini down with its best side up: on its back if it
/// is thinnest from front to back, or on its side if it is thinnest from
/// side to side. Minis are drawn facing the front of the plate, so their front ends up on
/// top, where it can be seen in the case.
pub fn lay_flat_face_up(mesh: &Mesh) -> [f32; 3] {
    let Some((min, max)) = mesh.bounds() else {
        return [0.0; 3];
    };
    let [dx, dy, dz] = [max[0] - min[0], max[1] - min[1], max[2] - min[2]];
    if dz <= dx && dz <= dy {
        [0.0, 0.0, 0.0]
    } else if dy <= dx {
        [-90.0, 0.0, 0.0]
    } else {
        [0.0, 90.0, 0.0]
    }
}

/// How minis are packed side by side.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ArrangeOptions {
    pub fixed_width_mm: Option<f32>,
    pub fixed_length_mm: Option<f32>,
    pub fixed_grid: Option<(usize, usize)>,
    pub keep_rotations: bool,
    pub wall_mm: f32,
}

impl Default for ArrangeOptions {
    fn default() -> Self {
        Self {
            fixed_width_mm: None,
            fixed_length_mm: None,
            fixed_grid: None,
            keep_rotations: false,
            wall_mm: 2.0,
        }
    }
}

/// Moves the minis side by side into a compact plan, turning them a quarter
/// where that packs better, with room for the walls between them.
pub fn auto_arrange<M: Borrow<Mesh> + Sync>(
    layer: &mut CaseLayer,
    meshes: &BTreeMap<u64, M>,
    options: ArrangeOptions,
) -> Result<()> {
    if layer.miniatures.is_empty() {
        return Ok(());
    }
    let global = layer.params.sanitized();
    let wall = options.wall_mm.max(global.wall_between_voids_mm);
    let to_case = global.front_face.world_to_case();

    // The room each mini needs on the plan.
    let mut items: Vec<PackItem> = Vec::with_capacity(layer.miniatures.len());
    for (idx, mini) in layer.miniatures.iter().enumerate() {
        let m: &Mesh = meshes
            .get(&mini.id)
            .ok_or_else(|| anyhow!("missing mesh for miniature `{}`", mini.name))?
            .borrow();
        let resolved = ResolvedMiniParams::resolve(&global, &mini.overrides);
        let xf = Mat4::from_quat(to_case) * mini.transform.matrix();
        let (bmin, bmax) = transformed_bounds(m, xf)
            .ok_or_else(|| anyhow!("empty mesh for miniature `{}`", mini.name))?;
        let flare = (bmax.z - bmin.z) * resolved.draft_angle_deg.to_radians().tan();
        let pad = 2.0 * (resolved.clearance_mm + global.mesh_resolution_mm + flare);
        items.push(PackItem {
            index: idx,
            w: (bmax.x - bmin.x) + pad,
            h: (bmax.y - bmin.y) + pad,
            rot_z_extra: 0.0,
        });
    }

    if let Some((rows, cols)) = options.fixed_grid {
        let cols = cols.max(1);
        let rows = rows.max(1);
        if items.len() > rows * cols {
            bail!(
                "Fixed grid {rows}x{cols} cannot hold {} miniatures",
                items.len()
            );
        }
        let cell_w = items.iter().map(|i| i.w).fold(0.0_f32, f32::max) + wall;
        let cell_h = items.iter().map(|i| i.h).fold(0.0_f32, f32::max) + wall;
        for (k, item) in items.iter().enumerate() {
            let r = k / cols;
            let c = k % cols;
            let cx = (c as f32 + 0.5) * cell_w;
            let cy = (r as f32 + 0.5) * cell_h;
            place_mini_xy(
                &mut layer.miniatures[item.index],
                meshes,
                to_case,
                cx,
                cy,
                0.0,
            );
        }
        return Ok(());
    }

    // The biggest first packs best. Ties keep their order.
    items.sort_by(|a, b| {
        let area_a = a.w * a.h;
        let area_b = b.w * b.h;
        area_b
            .total_cmp(&area_a)
            .then_with(|| a.index.cmp(&b.index))
    });

    if !options.keep_rotations {
        for item in &mut items {
            // Long side along the row, so rows stay low.
            if item.h > item.w {
                std::mem::swap(&mut item.w, &mut item.h);
                item.rot_z_extra = 90.0;
            }
        }
    }

    let total_area: f32 = items.iter().map(|i| (i.w + wall) * (i.h + wall)).sum();
    let max_w = items.iter().map(|i| i.w).fold(0.0_f32, f32::max);
    let target_width = if let Some(fw) = options.fixed_width_mm {
        fw.max(max_w)
    } else if let Some(fl) = options.fixed_length_mm {
        (total_area / fl.max(1.0)).max(max_w)
    } else {
        // Try a few widths round a square and keep the smallest result.
        let base = total_area.sqrt().max(max_w);
        let mut best_w = base;
        let mut best_area = f32::MAX;
        for mult in [0.75_f32, 0.85, 0.95, 1.0, 1.1, 1.25, 1.45, 1.7] {
            let cand_w = (base * mult).max(max_w);
            let (used_w, used_h) = simulate_shelf_pack(&items, cand_w, wall);
            let a = used_w * used_h;
            if a < best_area {
                best_area = a;
                best_w = cand_w;
            }
        }
        best_w
    };

    let placements = pack_shelves(&items, target_width, wall);
    for (item, (cx, cy)) in items.iter().zip(placements) {
        place_mini_xy(
            &mut layer.miniatures[item.index],
            meshes,
            to_case,
            cx,
            cy,
            item.rot_z_extra,
        );
    }
    Ok(())
}

struct PackItem {
    index: usize,
    w: f32,
    h: f32,
    rot_z_extra: f32,
}

fn simulate_shelf_pack(items: &[PackItem], max_width: f32, wall: f32) -> (f32, f32) {
    let mut x = 0.0_f32;
    let mut y = 0.0_f32;
    let mut row_h = 0.0_f32;
    let mut used_w = 0.0_f32;
    for it in items {
        if x > 0.0 && x + it.w > max_width {
            y += row_h + wall;
            x = 0.0;
            row_h = 0.0;
        }
        used_w = used_w.max(x + it.w);
        row_h = row_h.max(it.h);
        x += it.w + wall;
    }
    (used_w, y + row_h)
}

fn pack_shelves(items: &[PackItem], max_width: f32, wall: f32) -> Vec<(f32, f32)> {
    let mut out = Vec::with_capacity(items.len());
    let mut x = 0.0_f32;
    let mut y = 0.0_f32;
    let mut row_h = 0.0_f32;
    for it in items {
        if x > 0.0 && x + it.w > max_width {
            y += row_h + wall;
            x = 0.0;
            row_h = 0.0;
        }
        out.push((x + it.w * 0.5, y + it.h * 0.5));
        row_h = row_h.max(it.h);
        x += it.w + wall;
    }
    out
}

fn place_mini_xy<M: Borrow<Mesh>>(
    mini: &mut MiniatureEntry,
    meshes: &BTreeMap<u64, M>,
    to_case: Quat,
    target_cx: f32,
    target_cy: f32,
    extra_rot_z: f32,
) {
    if extra_rot_z.abs() > 1e-3 {
        // Round the case's upright axis, after the mini's own turns, so a
        // mini laid face up stays face up.
        let turned = Quat::from_rotation_z(extra_rot_z.to_radians())
            * Quat::from_euler(
                EulerRot::XYZ,
                mini.transform.rotation_deg[0].to_radians(),
                mini.transform.rotation_deg[1].to_radians(),
                mini.transform.rotation_deg[2].to_radians(),
            );
        let (x, y, z) = turned.to_euler(EulerRot::XYZ);
        mini.transform.rotation_deg = [x, y, z].map(|a| a.to_degrees().rem_euclid(360.0));
    }
    if let Some(m) = meshes.get(&mini.id) {
        let xf = Mat4::from_quat(to_case) * mini.transform.matrix();
        if let Some((bmin, bmax)) = transformed_bounds(m.borrow(), xf) {
            let cur_cx = 0.5 * (bmin.x + bmax.x);
            let cur_cy = 0.5 * (bmin.y + bmax.y);
            let delta_case = Vec3::new(target_cx - cur_cx, target_cy - cur_cy, 0.0);
            let delta_world = to_case.inverse() * delta_case;
            mini.transform.position_mm[0] += delta_world.x;
            mini.transform.position_mm[1] += delta_world.y;
            mini.transform.position_mm[2] += delta_world.z;
        }
    }
}

/// Two minis too close together for a wall between their pockets.
#[derive(Clone, Debug, PartialEq)]
pub struct CollisionPair {
    pub mini_a: u64,
    pub mini_b: u64,
    pub name_a: String,
    pub name_b: String,
    pub gap_mm: f32,
    pub midpoint_xy_mm: [f32; 2],
}

/// Finds minis too close together, judging by their boxes alone.
pub fn check_footprint_collisions<M: Borrow<Mesh> + Sync>(
    layer: &CaseLayer,
    meshes: &BTreeMap<u64, M>,
) -> Vec<CollisionPair> {
    let global = layer.params.sanitized();
    let to_case = global.front_face.world_to_case();
    let mut rects: Vec<(u64, String, Vec2, Vec2)> = Vec::new();
    for mini in &layer.miniatures {
        let Some(m) = meshes.get(&mini.id) else {
            continue;
        };
        let m: &Mesh = m.borrow();
        let resolved = ResolvedMiniParams::resolve(&global, &mini.overrides);
        let xf = Mat4::from_quat(to_case) * mini.transform.matrix();
        if let Some((bmin, bmax)) = transformed_bounds(m, xf) {
            let pad = Vec2::splat(resolved.clearance_mm);
            rects.push((
                mini.id,
                mini.name.clone(),
                Vec2::new(bmin.x, bmin.y) - pad,
                Vec2::new(bmax.x, bmax.y) + pad,
            ));
        }
    }
    let mut out = Vec::new();
    for i in 0..rects.len() {
        for j in (i + 1)..rects.len() {
            let (_, _, min_a, max_a) = &rects[i];
            let (_, _, min_b, max_b) = &rects[j];
            let dx = (min_b.x - max_a.x).max(min_a.x - max_b.x);
            let dy = (min_b.y - max_a.y).max(min_a.y - max_b.y);
            let gap = if dx <= 0.0 && dy <= 0.0 {
                dx.max(dy)
            } else {
                dx.max(0.0).hypot(dy.max(0.0))
            };
            if gap < global.wall_between_voids_mm {
                let mid = (*min_a + *max_a + *min_b + *max_b) * 0.25;
                out.push(CollisionPair {
                    mini_a: rects[i].0,
                    mini_b: rects[j].0,
                    name_a: rects[i].1.clone(),
                    name_b: rects[j].1.clone(),
                    gap_mm: gap,
                    midpoint_xy_mm: [mid.x, mid.y],
                });
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Checks on a finished case
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckLevel {
    Error,
    Warning,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckKind {
    MeshNotWatertight,
    VoidsTooClose,
    VoidTooCloseToFace,
    FixedBlockTooSmall,
    MiniatureCrossesFrontFace,
    RemovalPathBlocked,
    ExceedsPrinterBed,
    NoRobustRetentionRegion,
    FragilePartNearNotch,
    DeepPocket,
    InputMeshDamaged,
    /// A corner magnet left out to keep clear of a pocket.
    MagnetLeftOut,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ValidationIssue {
    pub kind: CheckKind,
    pub level: CheckLevel,
    pub message: String,
    pub location_mm: Option<[f32; 3]>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ValidationReport {
    pub issues: Vec<ValidationIssue>,
}

impl ValidationReport {
    /// Adds a problem or advice, once however often it comes up: two copies
    /// of a mini would say the same.
    pub fn push(
        &mut self,
        kind: CheckKind,
        level: CheckLevel,
        message: impl Into<String>,
        location_mm: Option<[f32; 3]>,
    ) {
        let message = message.into();
        if self.issues.iter().any(|i| i.message == message) {
            return;
        }
        self.issues.push(ValidationIssue {
            kind,
            level,
            message,
            location_mm,
        });
    }

    /// Whether the case can be saved: problems stop it, advice does not.
    pub fn can_export(&self) -> bool {
        !self.issues.iter().any(|i| i.level == CheckLevel::Error)
    }

    pub fn errors(&self) -> impl Iterator<Item = &ValidationIssue> {
        self.issues.iter().filter(|i| i.level == CheckLevel::Error)
    }

    pub fn warnings(&self) -> impl Iterator<Item = &ValidationIssue> {
        self.issues
            .iter()
            .filter(|i| i.level == CheckLevel::Warning)
    }
}

// ---------------------------------------------------------------------------
// Making the block
// ---------------------------------------------------------------------------

/// How much TPU a case takes, and about how long it prints.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct MaterialEstimate {
    pub volume_mm3: f32,
    pub volume_cm3: f32,
    pub mass_g: f32,
    pub estimated_print_minutes: Option<f32>,
}

/// A bump holding a mini.
#[derive(Clone, Debug, PartialEq)]
pub struct RetentionFeature {
    pub mini_id: u64,
    pub mini_name: String,
    pub center_mm: [f32; 3],
    pub intrusion_mm: f32,
    pub leading_chamfer_deg: f32,
    pub is_base_feature: bool,
}

/// What one pocket came out as.
#[derive(Clone, Debug, PartialEq)]
pub struct PocketSummary {
    pub mini_id: u64,
    pub mini_name: String,
    pub footprint_min_xy_mm: [f32; 2],
    pub footprint_max_xy_mm: [f32; 2],
    pub pocket_depth_mm: f32,
    pub void_volume_mm3: f32,
    pub notches: Vec<FingerNotch>,
    pub retention_features: Vec<RetentionFeature>,
}

/// The finished block as a height map, for drawing it.
#[derive(Clone, Debug)]
pub struct CaseHeightfield {
    pub origin_xy_mm: [f32; 2],
    pub res_mm: f32,
    pub nx: usize,
    pub ny: usize,
    pub block_dims_mm: [f32; 3],
    /// The radius of the block's upright corners, for drawing its outline.
    pub corner_mm: f32,
    /// The height of the block at each point of the plan: its full height
    /// where it is solid.
    pub z_surface: Vec<f32>,
    /// Under each mini, how high the pocket's floor may come without touching
    /// it. Infinite elsewhere.
    pub swept_envelope_z: Vec<f32>,
    /// The mini whose pocket each point is in, or 0.
    pub owner_id: Vec<u64>,
}

/// A finished block, and all there is to know about it.
#[derive(Clone, Debug)]
pub struct CaseOutput {
    pub layer_name: String,
    pub mesh: Mesh,
    pub block_dims_mm: [f32; 3],
    pub pockets: Vec<PocketSummary>,
    pub heightfield: CaseHeightfield,
    pub material: MaterialEstimate,
    pub report: ValidationReport,
}

/// One mini's pocket, worked out on its own. Kept between runs, so a change
/// to one mini leaves the others' pockets as they were.
#[derive(Clone, Debug)]
pub struct CachedMiniVoid {
    pub mini_id: u64,
    pub fingerprint: u64,
    pub origin_xy_mm: [f32; 2],
    pub res_mm: f32,
    pub nx: usize,
    pub ny: usize,
    /// The mini's lowest point at each point of the plan, infinite where
    /// there is none.
    pub mini_z_min: Vec<f32>,
    /// The mini's highest point at each point of the plan, minus infinite
    /// where there is none.
    pub mini_z_max: Vec<f32>,
    /// The pocket's floor with the clearance alone.
    pub swept_z: Vec<f32>,
    /// The pocket's floor once its fit, smoothing and flare are in. Never
    /// higher than `swept_z`.
    pub shaped_z: Vec<f32>,
    /// How thick the mini is at each point, at least.
    pub local_thickness: Vec<f32>,
    /// The pocket's lowest point and the mini's highest.
    pub min_z: f32,
    pub max_mini_z: f32,
    pub detected_base: Option<DetectedBase>,
    /// Open edges in the mini's mesh.
    pub holes: usize,
}

/// Pockets kept between runs.
#[derive(Clone, Debug, Default)]
pub struct VoidCache {
    pub entries: BTreeMap<u64, CachedMiniVoid>,
}

/// Makes every block of a project, all as long and wide as the largest when
/// they are to stack.
pub fn generate_project<M: Borrow<Mesh> + Sync>(
    project: &CaseProject,
    meshes: &BTreeMap<u64, M>,
    cache: Option<&mut VoidCache>,
    cancel: Option<&CancelToken>,
) -> Result<Vec<CaseOutput>> {
    let mut local_cache = VoidCache::default();
    let active_cache = match cache {
        Some(c) => c,
        None => &mut local_cache,
    };

    // Each block on its own first.
    let mut outputs = Vec::with_capacity(project.layers.len());
    for layer in &project.layers {
        if cancel.is_some_and(CancelToken::is_cancelled) {
            bail!("Case generation cancelled");
        }
        outputs.push(generate_layer(
            layer,
            meshes,
            project.printer_bed_mm,
            None,
            Some(active_cache),
            cancel,
        )?);
    }

    // Then those smaller than the largest again at its size.
    if project.shared_footprint && outputs.len() > 1 {
        let shared_x = outputs
            .iter()
            .map(|o| o.block_dims_mm[0])
            .fold(0.0_f32, f32::max);
        let shared_y = outputs
            .iter()
            .map(|o| o.block_dims_mm[1])
            .fold(0.0_f32, f32::max);
        for (idx, layer) in project.layers.iter().enumerate() {
            let cur = outputs[idx].block_dims_mm;
            if (cur[0] - shared_x).abs() > 0.05 || (cur[1] - shared_y).abs() > 0.05 {
                outputs[idx] = generate_layer(
                    layer,
                    meshes,
                    project.printer_bed_mm,
                    Some([shared_x, shared_y]),
                    Some(active_cache),
                    cancel,
                )?;
            }
        }
    }

    Ok(outputs)
}

/// Makes one block: each mini's pocket, put together in a height map as big
/// as they need, then scoops, chamfers and bumps, and at last the closed
/// solid. Problems and advice go in the result's report.
pub fn generate_layer<M: Borrow<Mesh> + Sync>(
    layer: &CaseLayer,
    meshes: &BTreeMap<u64, M>,
    printer_bed_mm: Option<[f32; 3]>,
    forced_footprint_xy: Option<[f32; 2]>,
    mut cache: Option<&mut VoidCache>,
    cancel: Option<&CancelToken>,
) -> Result<CaseOutput> {
    let params = layer.params.sanitized();
    let res = params.mesh_resolution_mm;
    let to_case = params.front_face.world_to_case();
    let mut report = ValidationReport::default();

    if layer.miniatures.is_empty() {
        bail!("Layer `{}` has no miniatures", layer.name);
    }

    // Each mini's pocket on its own, reused when nothing about it changed.
    let mut mini_voids: Vec<(usize, CachedMiniVoid, ResolvedMiniParams)> =
        Vec::with_capacity(layer.miniatures.len());

    for (idx, entry) in layer.miniatures.iter().enumerate() {
        if cancel.is_some_and(CancelToken::is_cancelled) {
            bail!("Case generation cancelled");
        }
        let raw_mesh: &Mesh = meshes
            .get(&entry.id)
            .ok_or_else(|| anyhow!("missing mesh for miniature `{}`", entry.name))?
            .borrow();

        let resolved = ResolvedMiniParams::resolve(&params, &entry.overrides);
        if resolved.front_face_margin_mm < 0.0 {
            report.push(
                CheckKind::MiniatureCrossesFrontFace,
                CheckLevel::Error,
                format!(
                    "{} would stick out above the case by {:.1} mm · set it further below the top",
                    entry.name, -resolved.front_face_margin_mm
                ),
                Some(entry.transform.position_mm),
            );
        }

        let fp = mini_void_fingerprint(entry, &params, &resolved, raw_mesh);
        let cached = cache
            .as_deref()
            .and_then(|c| c.entries.get(&entry.id))
            .filter(|c| c.fingerprint == fp)
            .cloned();

        let mv = match cached {
            Some(hit) => hit,
            None => {
                let built = build_single_mini_void(entry, raw_mesh, to_case, res, &resolved, fp)?;
                if let Some(c) = cache.as_deref_mut() {
                    c.entries.insert(entry.id, built.clone());
                }
                built
            }
        };
        // The pocket comes from rays down onto the mini, so overlapping
        // parts and doubled edges do no harm. Only holes can hide a part.
        if mv.holes > 0 {
            report.push(
                CheckKind::InputMeshDamaged,
                CheckLevel::Warning,
                format!(
                    "{} has holes in its mesh · check its pocket covers all of it, or mend it first in Design → Mesh",
                    entry.name
                ),
                None,
            );
        }

        mini_voids.push((idx, mv, resolved));
    }

    // How far the pockets spread, and how tall the block must be.
    let mut voids_min_x = f32::MAX;
    let mut voids_max_x = f32::MIN;
    let mut voids_min_y = f32::MAX;
    let mut voids_max_y = f32::MIN;
    let mut required_height = 0.0_f32;

    for (_, mv, resolved) in &mini_voids {
        let mut local_min_x = f32::MAX;
        let mut local_max_x = f32::MIN;
        let mut local_min_y = f32::MAX;
        let mut local_max_y = f32::MIN;
        for iy in 0..mv.ny {
            let y = mv.origin_xy_mm[1] + iy as f32 * mv.res_mm;
            for ix in 0..mv.nx {
                if mv.shaped_z[iy * mv.nx + ix].is_finite() {
                    let x = mv.origin_xy_mm[0] + ix as f32 * mv.res_mm;
                    local_min_x = local_min_x.min(x);
                    local_max_x = local_max_x.max(x);
                    local_min_y = local_min_y.min(y);
                    local_max_y = local_max_y.max(y);
                }
            }
        }
        if local_min_x <= local_max_x {
            voids_min_x = voids_min_x.min(local_min_x);
            voids_max_x = voids_max_x.max(local_max_x);
            voids_min_y = voids_min_y.min(local_min_y);
            voids_max_y = voids_max_y.max(local_max_y);
        }
        let pocket_depth = (mv.max_mini_z - mv.min_z) + resolved.front_face_margin_mm.max(0.0);
        required_height = required_height.max(pocket_depth + params.floor_thickness_mm);
    }

    if voids_min_x > voids_max_x {
        bail!("No valid void geometry could be generated from input miniatures");
    }

    let auto_x = (voids_max_x - voids_min_x) + 2.0 * params.side_margin_mm;
    let auto_y = (voids_max_y - voids_min_y) + 2.0 * params.side_margin_mm;
    let auto_z = required_height.max(params.floor_thickness_mm + 2.0);

    // The block's size.
    let (target_x, target_y, target_z) = match params.block_size_mode {
        BlockSizeMode::AutoFit => (auto_x, auto_y, auto_z),
        BlockSizeMode::Fixed {
            length_mm,
            width_mm,
            height_mm,
        } => (length_mm, width_mm, height_mm),
        BlockSizeMode::MatchContainer {
            inside_length_mm,
            inside_width_mm,
            inside_height_mm,
            fit_tolerance_mm,
        } => (
            (inside_length_mm + 2.0 * fit_tolerance_mm).max(20.0),
            (inside_width_mm + 2.0 * fit_tolerance_mm).max(20.0),
            (inside_height_mm + fit_tolerance_mm).max(20.0),
        ),
    };

    let (block_x, block_y, block_z) = match forced_footprint_xy {
        Some([fx, fy]) => (target_x.max(fx), target_y.max(fy), target_z),
        None => (target_x, target_y, target_z),
    };

    // A fixed size or box that cannot hold the pockets.
    let mut too_small = false;
    if !matches!(params.block_size_mode, BlockSizeMode::AutoFit) {
        for (side, needs, has) in [
            ("long along X", auto_x, block_x),
            ("wide along Y", auto_y, block_y),
            ("tall", auto_z, block_z),
        ] {
            if has + 1e-3 < needs {
                too_small = true;
                report.push(
                    CheckKind::FixedBlockTooSmall,
                    CheckLevel::Error,
                    format!(
                        "The case is {:.1} mm too short to hold the minis: it needs to be {needs:.1} mm {side} and is set to {has:.1} mm",
                        needs - has
                    ),
                    None,
                );
            }
        }
    }

    // Bigger than the printer.
    if let Some(bed) = printer_bed_mm {
        let mut overruns = Vec::new();
        if block_x > bed[0] {
            overruns.push(format!("X +{:.2} mm", block_x - bed[0]));
        }
        if block_y > bed[1] {
            overruns.push(format!("Y +{:.2} mm", block_y - bed[1]));
        }
        if block_z > bed[2] {
            overruns.push(format!("Z +{:.2} mm", block_z - bed[2]));
        }
        if !overruns.is_empty() {
            report.push(
                CheckKind::ExceedsPrinterBed,
                CheckLevel::Warning,
                format!(
                    "Block exceeds selected printer bed ({})",
                    overruns.join(", ")
                ),
                None,
            );
        }
    }

    // The pockets sit in the middle of the block.
    let voids_cx = 0.5 * (voids_min_x + voids_max_x);
    let voids_cy = 0.5 * (voids_min_y + voids_max_y);
    let origin_x = voids_cx - 0.5 * block_x;
    let origin_y = voids_cy - 0.5 * block_y;

    let nx = ((block_x / res).ceil() as usize + 1).max(4);
    let ny = ((block_y / res).ceil() as usize + 1).max(4);
    let dx = block_x / (nx - 1) as f32;
    let dy = block_y / (ny - 1) as f32;
    let n_cells = nx * ny;

    let mut z_surface = vec![block_z; n_cells];
    let mut swept_envelope_z = vec![f32::INFINITY; n_cells];
    let mut owner_id = vec![0_u64; n_cells];
    let mut fragile_mask = vec![false; n_cells];

    // Put each pocket into the block's height map.
    let mut pocket_summaries = Vec::with_capacity(mini_voids.len());

    for (entry_idx, mv, resolved) in &mini_voids {
        let entry = &layer.miniatures[*entry_idx];
        // Each mini's highest point goes the same distance below the top.
        let z_shift = (block_z - resolved.front_face_margin_mm) - mv.max_mini_z;
        let pocket_min_z = mv.min_z + z_shift;

        // The floor under the pocket, unless the block's height was already
        // called too small.
        if !too_small && pocket_min_z < params.floor_thickness_mm - 1e-3 {
            report.push(
                CheckKind::VoidTooCloseToFace,
                CheckLevel::Error,
                format!(
                    "The pocket for {} leaves only {:.1} mm of floor, less than the {:.1} mm set",
                    entry.name,
                    pocket_min_z.max(0.0),
                    params.floor_thickness_mm
                ),
                Some([0.5 * block_x, 0.5 * block_y, pocket_min_z]),
            );
        }

        let pocket_depth = (block_z - pocket_min_z).max(0.0);
        if pocket_depth > 50.0 && resolved.finger_notches == 0 {
            report.push(
                CheckKind::DeepPocket,
                CheckLevel::Warning,
                format!(
                    "The pocket for {} is {pocket_depth:.0} mm deep · a finger scoop beside it would help lift the mini out",
                    entry.name
                ),
                None,
            );
        }

        let mut fp_min_x = f32::MAX;
        let mut fp_max_x = f32::MIN;
        let mut fp_min_y = f32::MAX;
        let mut fp_max_y = f32::MIN;
        let mut void_vol = 0.0_f32;

        for iy in 0..ny {
            let world_y = origin_y + iy as f32 * dy;
            let ly = ((world_y - mv.origin_xy_mm[1]) / mv.res_mm).round() as isize;
            if ly < 0 || ly >= mv.ny as isize {
                continue;
            }
            for ix in 0..nx {
                let world_x = origin_x + ix as f32 * dx;
                let lx = ((world_x - mv.origin_xy_mm[0]) / mv.res_mm).round() as isize;
                if lx < 0 || lx >= mv.nx as isize {
                    continue;
                }
                let src = ly as usize * mv.nx + lx as usize;
                let dst = iy * nx + ix;

                let s_env = mv.swept_z[src];
                if s_env.is_finite() {
                    let ez = (s_env + z_shift).clamp(0.5, block_z);
                    swept_envelope_z[dst] = swept_envelope_z[dst].min(ez);
                }

                let sh = mv.shaped_z[src];
                if sh.is_finite() {
                    // Never higher than the mini allows.
                    let clamped_floor = (sh + z_shift).min(swept_envelope_z[dst]).clamp(
                        params.floor_thickness_mm.min(0.5_f32.max(pocket_min_z)),
                        block_z,
                    );
                    if clamped_floor < z_surface[dst] {
                        z_surface[dst] = clamped_floor;
                        owner_id[dst] = entry.id;
                    }
                    let local_x = ix as f32 * dx;
                    let local_y = iy as f32 * dy;
                    fp_min_x = fp_min_x.min(local_x);
                    fp_max_x = fp_max_x.max(local_x);
                    fp_min_y = fp_min_y.min(local_y);
                    fp_max_y = fp_max_y.max(local_y);
                    void_vol += (block_z - clamped_floor).max(0.0) * dx * dy;
                }

                let lt = mv.local_thickness[src];
                if lt > 0.0 && lt < resolved.fragile_part_threshold_mm {
                    fragile_mask[dst] = true;
                }
            }
        }

        // The walls round the pocket, unless the block was already called
        // too small to hold the minis.
        if !too_small && fp_min_x <= fp_max_x {
            let faces = [
                ("left", fp_min_x),
                ("right", block_x - fp_max_x),
                ("front", fp_min_y),
                ("back", block_y - fp_max_y),
            ];
            for (face_name, gap) in faces {
                if gap < params.side_margin_mm - 0.5 * res {
                    report.push(
                        CheckKind::VoidTooCloseToFace,
                        CheckLevel::Error,
                        format!(
                            "The pocket for {} comes within {:.1} mm of the {face_name} side, less than the {:.1} mm wall set",
                            entry.name, gap, params.side_margin_mm
                        ),
                        Some([0.5 * (fp_min_x + fp_max_x), 0.5 * (fp_min_y + fp_max_y), block_z]),
                    );
                }
            }
        }

        pocket_summaries.push(PocketSummary {
            mini_id: entry.id,
            mini_name: entry.name.clone(),
            footprint_min_xy_mm: [fp_min_x, fp_min_y],
            footprint_max_xy_mm: [fp_max_x, fp_max_y],
            pocket_depth_mm: pocket_depth,
            void_volume_mm3: void_vol,
            notches: Vec::new(),
            retention_features: Vec::new(),
        });
    }

    // The walls between pockets.
    check_grid_void_walls(
        &owner_id,
        nx,
        ny,
        dx,
        dy,
        params.wall_between_voids_mm,
        &layer.miniatures,
        &mut report,
    );

    // Finger scoops beside the pockets.
    for (p_idx, (entry_idx, mv, resolved)) in mini_voids.iter().enumerate() {
        let entry = &layer.miniatures[*entry_idx];
        let pocket = &mut pocket_summaries[p_idx];
        let notches = if !entry.custom_notches.is_empty() {
            entry.custom_notches.clone()
        } else {
            let grid = BlockGrid {
                origin: [origin_x, origin_y],
                nx,
                ny,
                dx,
                dy,
                z: &z_surface,
                owner: &owner_id,
                top: block_z,
            };
            auto_place_notches(mv, resolved, &grid, params.side_margin_mm)
        };

        for notch in &notches {
            // Thin parts of the mini a finger in the scoop could bend.
            if fragile_near_point(
                &fragile_mask,
                nx,
                ny,
                dx,
                dy,
                notch.position_xy_mm,
                (notch.width_mm * 0.5).clamp(4.0, 20.0),
            ) {
                report.push(
                    CheckKind::FragilePartNearNotch,
                    CheckLevel::Warning,
                    format!(
                        "The finger scoop beside {} reaches a thin part of it · lift it out by the base",
                        entry.name
                    ),
                    Some([notch.position_xy_mm[0], notch.position_xy_mm[1], block_z]),
                );
            }
            carve_finger_notch(
                &mut z_surface,
                nx,
                ny,
                dx,
                dy,
                block_z,
                params.floor_thickness_mm,
                pocket.pocket_depth_mm,
                *notch,
            );
        }
        pocket.notches = notches;
    }

    // A chamfer round each pocket's opening.
    if params.front_edge_chamfer_mm > 1e-3 {
        apply_front_edge_chamfer(
            &mut z_surface,
            nx,
            ny,
            dx,
            block_z,
            params.front_edge_chamfer_mm,
        );
    }

    // Chamfers round the outside of the block, following its rounded corners.
    let corner = if params.block_corner_radius_mm > 0.1 {
        params
            .block_corner_radius_mm
            .min(block_x * 0.45)
            .min(block_y * 0.45)
    } else {
        0.0
    };
    let mut top_cut = params.block_top_chamfer_mm;
    let mut bottom_cut = params.block_edge_chamfer_mm;
    let room = (block_z - 1.0).max(0.0);
    if top_cut + bottom_cut > room {
        let scale = room / (top_cut + bottom_cut);
        top_cut *= scale;
        bottom_cut *= scale;
    }
    let mut bottom = vec![0.0_f32; n_cells];
    if top_cut > 1e-3 || bottom_cut > 1e-3 {
        for iy in 0..ny {
            for ix in 0..nx {
                let i = iy * nx + ix;
                let inside = (-rounded_rect_distance(
                    ix as f32 * dx,
                    iy as f32 * dy,
                    block_x,
                    block_y,
                    corner,
                ))
                .max(0.0);
                if inside < top_cut {
                    z_surface[i] = z_surface[i].min(block_z - (top_cut - inside));
                }
                if inside < bottom_cut {
                    bottom[i] = (bottom_cut - inside).min(z_surface[i] - 0.4).max(0.0);
                }
            }
        }
    }

    // Then any TPU the pockets, scoops and chamfers left too thin to print.
    // The block's outer walls are the side margin's business: past its edge
    // counts as solid.
    remove_tpu_slivers(
        &mut z_surface,
        nx,
        ny,
        dx,
        params.min_feature_size_mm,
        block_z,
    );

    // Retention bumps go on last, on the finished walls, so none is left
    // hanging where a scoop or chamfer has since cut the wall away.
    let rim_mm = params.front_edge_chamfer_mm;
    let grid = BlockGrid {
        origin: [origin_x, origin_y],
        nx,
        ny,
        dx,
        dy,
        z: &z_surface,
        owner: &owner_id,
        top: block_z,
    };
    let mut retention_solids: Vec<Mesh> = Vec::new();
    for (p_idx, (entry_idx, mv, resolved)) in mini_voids.iter().enumerate() {
        let entry = &layer.miniatures[*entry_idx];
        let z_shift = (block_z - resolved.front_face_margin_mm) - mv.max_mini_z;
        if resolved.retention_level == RetentionLevel::Off
            || resolved.retention_interference_mm <= 1e-4
        {
            continue;
        }
        let (features, meshes_out, warned_no_robust) =
            generate_retention_features(entry, mv, resolved, &grid, z_shift, to_case, rim_mm);
        if warned_no_robust {
            report.push(
                CheckKind::NoRobustRetentionRegion,
                CheckLevel::Warning,
                format!(
                    "No bump fits {}: its sides there are all thinner than {:.1} mm or too low in the case · a tight round base would hold it instead",
                    entry.name, resolved.fragile_part_threshold_mm
                ),
                None,
            );
        }
        // No bump gives more than was set.
        for feat in &features {
            if feat.intrusion_mm > resolved.retention_interference_mm + 1e-3 {
                report.push(
                    CheckKind::RemovalPathBlocked,
                    CheckLevel::Error,
                    format!(
                        "A bump in {}'s pocket gives {:.1} mm, more than the {:.1} mm set",
                        entry.name, feat.intrusion_mm, resolved.retention_interference_mm
                    ),
                    Some(feat.center_mm),
                );
            }
        }
        pocket_summaries[p_idx].retention_features = features;
        retention_solids.extend(meshes_out);
    }

    // Corner magnets sit in solid TPU, a wall clear of every pocket.
    let mut magnets: Vec<[f32; 2]> = Vec::new();
    if let Some(mag) = params.addons.magnet_pockets {
        let r = (mag.diameter_mm * 0.5).clamp(1.0, 10.0);
        let inset = mag.inset_from_edge_mm.max(r + 1.5);
        let wall = params.min_feature_size_mm;
        for [cx, cy] in [
            [inset, inset],
            [block_x - inset, inset],
            [inset, block_y - inset],
            [block_x - inset, block_y - inset],
        ] {
            if region_is_solid(
                &z_surface,
                nx,
                ny,
                [dx, dy],
                [cx, cy],
                r + wall,
                block_z - 0.3,
            ) {
                magnets.push([cx, cy]);
            }
        }
        if magnets.len() < 4 {
            report.push(
                CheckKind::MagnetLeftOut,
                CheckLevel::Warning,
                format!(
                    "Left out {} of 4 corner magnets: the pockets come too close to the corners · widen the side walls",
                    4 - magnets.len()
                ),
                None,
            );
        }
    }

    // The closed solid, with its corners rounded, the bumps joined on, and
    // magnets, holes and letters cut.
    let base_mesh = heightfield_to_watertight_mesh(&z_surface, &bottom, nx, ny, dx, dy);
    let mut final_mesh = combine_block_features(
        base_mesh,
        [block_x, block_y, block_z],
        &params,
        &retention_solids,
        &pocket_summaries,
        &magnets,
        &z_surface,
        nx,
        ny,
        dx,
        dy,
        cancel,
    )?;

    // Closed for certain.
    let final_health = final_mesh.health();
    if !final_health.closed() || final_health.flipped > 0 {
        final_mesh.repair();
        let recheck = final_mesh.health();
        if !recheck.closed() || recheck.flipped > 0 {
            report.push(
                CheckKind::MeshNotWatertight,
                CheckLevel::Error,
                format!(
                    "The case came out with {} open edges in its mesh · try a slightly different Detail",
                    recheck.open_edges + recheck.nonmanifold_edges + recheck.flipped
                ),
                Some([block_x * 0.5, block_y * 0.5, block_z * 0.5]),
            );
        }
    }

    let volume_mm3 = final_mesh.volume_mm3();
    let volume_cm3 = volume_mm3 / 1000.0;
    let mass_g = volume_cm3 * params.tpu_density_g_cm3;
    let material = MaterialEstimate {
        volume_mm3,
        volume_cm3,
        mass_g,
        estimated_print_minutes: Some((volume_cm3 * 3.8).max(5.0)),
    };

    let heightfield = CaseHeightfield {
        origin_xy_mm: [origin_x, origin_y],
        res_mm: res,
        nx,
        ny,
        block_dims_mm: [block_x, block_y, block_z],
        corner_mm: corner,
        z_surface,
        swept_envelope_z,
        owner_id,
    };

    Ok(CaseOutput {
        layer_name: layer.name.clone(),
        mesh: final_mesh,
        block_dims_mm: [block_x, block_y, block_z],
        pockets: pocket_summaries,
        heightfield,
        material,
        report,
    })
}

/// Works out one mini's pocket: where the mini is from above and below, the
/// clearance round it, and then the fit, smoothing and flare.
fn build_single_mini_void(
    entry: &MiniatureEntry,
    raw_mesh: &Mesh,
    to_case: Quat,
    res: f32,
    resolved: &ResolvedMiniParams,
    fingerprint: u64,
) -> Result<CachedMiniVoid> {
    // The mini turned so the open side is up.
    let xf = Mat4::from_quat(to_case) * entry.transform.matrix();
    let placed = raw_mesh.transformed(|p| xf.transform_point3(Vec3::from_array(p)).to_array());
    let (bmin, bmax) = placed
        .bounds()
        .ok_or_else(|| anyhow!("miniature `{}` has no vertices", entry.name))?;

    let bvh = Bvh::build(&placed.vertices, &placed.indices);
    let max_pad = resolved.clearance_mm
        + resolved.smoothing_radius_mm
        + ((bmax[2] - bmin[2]) * resolved.draft_angle_deg.to_radians().tan()).max(0.0)
        + 4.0 * res;

    let origin_x = ((bmin[0] - max_pad) / res).floor() * res;
    let origin_y = ((bmin[1] - max_pad) / res).floor() * res;
    let max_x = ((bmax[0] + max_pad) / res).ceil() * res;
    let max_y = ((bmax[1] + max_pad) / res).ceil() * res;
    let nx = (((max_x - origin_x) / res).round() as usize + 1).max(4);
    let ny = (((max_y - origin_y) / res).round() as usize + 1).max(4);

    // Rays straight down, one for each cell of the plan, find the mini's
    // lowest and highest point there. Any mesh will do: holes, loose parts
    // and parts pushed into each other all come out right.
    let ray_start_z = bmax[2] + 2.0;
    let ray_len = (bmax[2] - bmin[2]) + 4.0;

    let row_results: Vec<(Vec<f32>, Vec<f32>)> = (0..ny)
        .into_par_iter()
        .map(|iy| {
            let y = origin_y + iy as f32 * res;
            let mut z_lo_row = vec![f32::INFINITY; nx];
            let mut z_hi_row = vec![f32::NEG_INFINITY; nx];
            if y < bmin[1] - res || y > bmax[1] + res {
                return (z_lo_row, z_hi_row);
            }
            let mut hits: Vec<Hit> = Vec::new();
            for ix in 0..nx {
                let x = origin_x + ix as f32 * res;
                if x < bmin[0] - res || x > bmax[0] + res {
                    continue;
                }
                hits.clear();
                bvh.ray_all(Vec3::new(x, y, ray_start_z), -Vec3::Z, ray_len, &mut hits);
                if !hits.is_empty() {
                    let mut lo = f32::INFINITY;
                    let mut hi = f32::NEG_INFINITY;
                    for h in &hits {
                        lo = lo.min(h.point.z);
                        hi = hi.max(h.point.z);
                    }
                    z_lo_row[ix] = lo;
                    z_hi_row[ix] = hi;
                }
            }
            (z_lo_row, z_hi_row)
        })
        .collect();

    let mut mini_z_min = vec![f32::INFINITY; nx * ny];
    let mut mini_z_max = vec![f32::NEG_INFINITY; nx * ny];
    for (iy, (lo_r, hi_r)) in row_results.into_iter().enumerate() {
        let base = iy * nx;
        mini_z_min[base..base + nx].copy_from_slice(&lo_r);
        mini_z_max[base..base + nx].copy_from_slice(&hi_r);
    }

    // How thick the mini is at each point: no more than its height there, or
    // twice the way to its edge.
    let occ_mini: Vec<bool> = mini_z_min.iter().map(|z| z.is_finite()).collect();
    let dist_2d = euclidean_distance_inside(&occ_mini, nx, ny, res);
    let mut local_thickness = vec![0.0_f32; nx * ny];
    for i in 0..(nx * ny) {
        if mini_z_min[i].is_finite() && mini_z_max[i].is_finite() {
            let z_span = (mini_z_max[i] - mini_z_min[i]).max(0.0);
            let xy_span = dist_2d[i] * 2.0;
            local_thickness[i] = z_span.min(xy_span);
        }
    }

    // The clearance all round.
    let base_info = entry.detected_base.or_else(|| detect_base(raw_mesh));
    let swept_z = dilate_envelope_z(
        &mini_z_min,
        nx,
        ny,
        res,
        resolved.clearance_mm,
        base_info,
        resolved.base_fit,
        bmin[2],
    );

    // The fit.
    let mut shaped_z = apply_conformity(
        &swept_z,
        nx,
        ny,
        res,
        resolved.conformity_pct,
        bmax[0] - bmin[0],
        bmax[1] - bmin[1],
    );

    // The smoothing.
    if resolved.smoothing_radius_mm > 1e-3 {
        shaped_z = min_preserving_smooth(&shaped_z, nx, ny, res, resolved.smoothing_radius_mm);
    }

    // The flare.
    if resolved.draft_angle_deg > 1e-3 {
        shaped_z = apply_draft_angle(&shaped_z, nx, ny, res, bmax[2], resolved.draft_angle_deg);
    }

    // None of it may bring the floor up against the mini.
    for i in 0..(nx * ny) {
        if swept_z[i].is_finite() {
            shaped_z[i] = shaped_z[i].min(swept_z[i]);
        }
    }

    let min_z = shaped_z
        .iter()
        .copied()
        .filter(|z| z.is_finite())
        .fold(bmin[2] - resolved.clearance_mm, f32::min);
    let max_mini_z = mini_z_max
        .iter()
        .copied()
        .filter(|z| z.is_finite())
        .fold(bmax[2], f32::max);

    Ok(CachedMiniVoid {
        mini_id: entry.id,
        fingerprint,
        origin_xy_mm: [origin_x, origin_y],
        res_mm: res,
        nx,
        ny,
        mini_z_min,
        mini_z_max,
        swept_z,
        shaped_z,
        local_thickness,
        min_z,
        max_mini_z,
        detected_base: base_info,
        holes: raw_mesh.health().open_edges,
    })
}

/// Grows the mini's underside by the clearance, as if a ball of that radius
/// were rolled over it, so the pocket keeps the gap all round. The heights
/// come from rays a cell apart and the mini can reach up to a cell past the
/// last ray that hits it, so the growth is a cell more than the clearance
/// asked for. Around a detected base the sideways gap follows the base fit
/// instead, and a friction fit gets no extra cell so that it stays tight.
#[allow(clippy::too_many_arguments)]
fn dilate_envelope_z(
    mini_z_min: &[f32],
    nx: usize,
    ny: usize,
    res: f32,
    clearance_mm: f32,
    detected_base: Option<DetectedBase>,
    base_fit: BaseFit,
    mini_lowest_z: f32,
) -> Vec<f32> {
    let base_z_cutoff = detected_base.map(|b| mini_lowest_z + b.thickness_mm);
    let body_r = clearance_mm.max(0.0) + res;
    let rim_r = base_fit.rim_clearance_override(clearance_mm).max(0.0)
        + if base_fit == BaseFit::Friction {
            0.0
        } else {
            res
        };
    let most = body_r.max(rim_r);
    let rad = (most / res).ceil() as isize;
    // Every cell within reach, with how far away it is.
    let mut offsets: Vec<(isize, isize, f32)> = Vec::new();
    for oy in -rad..=rad {
        for ox in -rad..=rad {
            let d = (ox as f32).hypot(oy as f32) * res;
            if d <= most + 1e-4 {
                offsets.push((ox, oy, d));
            }
        }
    }
    let mut out = vec![f32::INFINITY; nx * ny];
    for iy in 0..ny {
        for ix in 0..nx {
            let z0 = mini_z_min[iy * nx + ix];
            if !z0.is_finite() {
                continue;
            }
            let r = if base_z_cutoff.is_some_and(|cut| z0 <= cut) {
                rim_r
            } else {
                body_r
            };
            for &(ox, oy, d) in &offsets {
                if d > r + 1e-4 {
                    continue;
                }
                let (tx, ty) = (ix as isize + ox, iy as isize + oy);
                if tx >= 0 && tx < nx as isize && ty >= 0 && ty < ny as isize {
                    let dst = ty as usize * nx + tx as usize;
                    out[dst] = out[dst].min(z0 - (r * r - d * d).max(0.0).sqrt());
                }
            }
        }
    }
    out
}

/// Loosens the pocket's fit by the conformity setting. At 100% the pocket
/// follows the mini's swept outline exactly. Lower settings take away every
/// part of the surrounding TPU narrower than a round patch that grows as the
/// setting falls: the slivers between arms and body, the narrow posts under
/// thin overhangs, the gaps between legs. What is left is a simpler pocket
/// that never comes any closer to the mini, since TPU is only ever taken
/// away. At 0% the patch is close to the mini's own size, which leaves a
/// plain, rounded pocket with a nearly flat floor.
fn apply_conformity(
    swept_z: &[f32],
    nx: usize,
    ny: usize,
    res: f32,
    conformity_pct: f32,
    span_x: f32,
    span_y: f32,
) -> Vec<f32> {
    let loose = 1.0 - conformity_pct.clamp(0.0, 100.0) / 100.0;
    let widest = (span_x.max(span_y) * 0.4).clamp(3.0, 30.0);
    let rad = (loose * widest / res).round() as usize;
    open_heights(swept_z, nx, ny, rad, f32::INFINITY)
}

/// Rounds off the pocket's floor over `radius_mm`, only ever deepening it,
/// so the mini keeps its room.
fn min_preserving_smooth(z_in: &[f32], nx: usize, ny: usize, res: f32, radius_mm: f32) -> Vec<f32> {
    let rad = (radius_mm / res).round() as isize;
    if rad <= 0 {
        return z_in.to_vec();
    }
    let mut out = z_in.to_vec();
    for iy in 0..ny {
        for ix in 0..nx {
            let idx = iy * nx + ix;
            let orig = z_in[idx];
            if !orig.is_finite() {
                continue;
            }
            let mut sum = 0.0_f32;
            let mut wsum = 0.0_f32;
            let y0 = (iy as isize - rad).max(0) as usize;
            let y1 = (iy as isize + rad).min(ny as isize - 1) as usize;
            let x0 = (ix as isize - rad).max(0) as usize;
            let x1 = (ix as isize + rad).min(nx as isize - 1) as usize;
            for ny_i in y0..=y1 {
                for nx_i in x0..=x1 {
                    let z = z_in[ny_i * nx + nx_i];
                    if z.is_finite() {
                        let d2 = ((nx_i as f32 - ix as f32).powi(2)
                            + (ny_i as f32 - iy as f32).powi(2))
                            * res
                            * res;
                        if d2 <= radius_mm * radius_mm {
                            let w = 1.0 - (d2.sqrt() / (radius_mm + 1e-4));
                            sum += z * w;
                            wsum += w;
                        }
                    }
                }
            }
            if wsum > 0.0 {
                // Down to the average, never up.
                out[idx] = orig.min(sum / wsum);
            }
        }
    }
    out
}

/// Leans the pocket's walls outward toward the opening by an angle.
fn apply_draft_angle(
    z_in: &[f32],
    nx: usize,
    ny: usize,
    res: f32,
    top_z: f32,
    draft_angle_deg: f32,
) -> Vec<f32> {
    let tan_a = draft_angle_deg.to_radians().tan();
    if tan_a <= 1e-5 {
        return z_in.to_vec();
    }
    let deepest = z_in
        .iter()
        .copied()
        .filter(|z| z.is_finite())
        .fold(top_z, f32::min);
    let max_depth = (top_z - deepest).max(0.0);
    let max_spread = max_depth * tan_a;
    let rad = (max_spread / res).ceil() as isize;
    if rad <= 0 {
        return z_in.to_vec();
    }

    let mut out = z_in.to_vec();
    for iy in 0..ny {
        for ix in 0..nx {
            let z0 = z_in[iy * nx + ix];
            if !z0.is_finite() {
                continue;
            }
            let y0 = (iy as isize - rad).max(0) as usize;
            let y1 = (iy as isize + rad).min(ny as isize - 1) as usize;
            let x0 = (ix as isize - rad).max(0) as usize;
            let x1 = (ix as isize + rad).min(nx as isize - 1) as usize;
            for ny_i in y0..=y1 {
                for nx_i in x0..=x1 {
                    let dist = ((nx_i as f32 - ix as f32).hypot(ny_i as f32 - iy as f32)) * res;
                    let draft_z = z0 + dist / tan_a;
                    if draft_z < top_z {
                        let dst = ny_i * nx + nx_i;
                        if draft_z < out[dst] {
                            out[dst] = draft_z;
                        }
                    }
                }
            }
        }
    }
    out
}

/// Removes TPU too thin to print or to last: any fin, ridge or post of the
/// block narrower than `min_feature_size_mm`, at any height, not only the
/// walls that reach the open face. Only ever takes TPU away, so it never
/// narrows a pocket.
fn remove_tpu_slivers(
    z_surface: &mut [f32],
    nx: usize,
    ny: usize,
    dx: f32,
    min_feature_size_mm: f32,
    block_z: f32,
) {
    let rad = ((min_feature_size_mm * 0.5) / dx).round() as usize;
    if rad > 0 {
        z_surface.copy_from_slice(&open_heights(z_surface, nx, ny, rad, block_z));
    }
}

/// The faces of a retention bump, as angles from the way the mini goes in
/// and out. The face met going in is the gentler one, so a mini clicks in
/// more easily than it comes out, but it catches neither way.
const BUMP_IN_DEG: f32 = 30.0;
const BUMP_OUT_DEG: f32 = 45.0;
/// The flat at a bump's tip, its width along the wall, and how far its root
/// reaches back into the wall so the join is solid.
const BUMP_TIP_MM: f32 = 0.3;
const BUMP_WIDTH_MM: f32 = 3.5;
const BUMP_ROOT_MM: f32 = 1.0;
/// The gap kept between a bump and the mini resting in its pocket.
const BUMP_GAP_MM: f32 = 0.25;
/// A bump standing further than this out of its wall would be a floppy flap.
const BUMP_MOST_REACH_MM: f32 = 2.5;
/// Bumps in one pocket stay at least this far apart.
const BUMP_SPACING_MM: f32 = 6.0;

/// The block's height map as the later steps of building it see it, in the
/// block's own coordinates: cell `(ix, iy)` sits at `(ix * dx, iy * dy)`,
/// and `origin` is where that corner is in the case's coordinates.
struct BlockGrid<'a> {
    origin: [f32; 2],
    nx: usize,
    ny: usize,
    dx: f32,
    dy: f32,
    z: &'a [f32],
    owner: &'a [u64],
    top: f32,
}

impl BlockGrid<'_> {
    /// The height of the block's surface at a point, if the point is on it.
    fn height_at(&self, p: Vec2) -> Option<f32> {
        let ix = (p.x / self.dx).round();
        let iy = (p.y / self.dy).round();
        (ix >= 0.0 && iy >= 0.0 && (ix as usize) < self.nx && (iy as usize) < self.ny)
            .then(|| self.z[iy as usize * self.nx + ix as usize])
    }
}

/// One place a bump could go, found walking in from a pocket wall.
struct BumpSpot {
    score: f32,
    /// Which way the bump points, from its wall into the pocket.
    angle: f32,
    root: Vec2,
    inward: Vec2,
    z_base: f32,
    reach: f32,
    on_base: bool,
}

/// Places the retention bumps for one mini: small wedges standing out from
/// the pocket walls over the mini, so it clicks past them going in and stays
/// put until it is pulled out. Each bump sits just above the mini where it
/// reaches over it, so it never presses on the mini at rest, and stands out
/// from its wall by the mini's distance from the wall plus the interference,
/// so the TPU gives by exactly the interference as the mini passes. Bumps go
/// only over thick parts of the mini, never over painted never-touch zones,
/// and only on walls at least as tall as they are. They are spread round the
/// pocket so they hold from opposite sides. Returns the bumps, their shapes,
/// and whether bumps were wanted but none fitted.
fn generate_retention_features(
    entry: &MiniatureEntry,
    mv: &CachedMiniVoid,
    resolved: &ResolvedMiniParams,
    grid: &BlockGrid,
    z_shift: f32,
    to_case: Quat,
    rim_mm: f32,
) -> (Vec<RetentionFeature>, Vec<Mesh>, bool) {
    let interference = (resolved.retention_interference_mm
        * resolved.retention_level.interference_scale())
    .min(resolved.retention_interference_mm);
    let count = resolved.retention_level.target_feature_count();
    if interference <= 1e-4 || count == 0 {
        return (Vec::new(), Vec::new(), false);
    }
    let inverse = (Mat4::from_quat(to_case) * entry.transform.matrix()).inverse();
    let base_top = mv
        .detected_base
        .map(|b| mv.min_z + z_shift + b.thickness_mm + resolved.clearance_mm + 1.0);
    // The mini's cell in its own grid under a point of the block.
    let cell_at = |p: Vec2| -> Option<(usize, usize)> {
        let lx = ((p.x + grid.origin[0] - mv.origin_xy_mm[0]) / mv.res_mm).round();
        let ly = ((p.y + grid.origin[1] - mv.origin_xy_mm[1]) / mv.res_mm).round();
        (lx >= 0.0 && ly >= 0.0 && (lx as usize) < mv.nx && (ly as usize) < mv.ny)
            .then_some((lx as usize, ly as usize))
    };
    // The mini at a point of the block: its front-most surface and its
    // lowest point there, as block heights, and its cell in its own grid.
    let mini_at = |p: Vec2| -> Option<(f32, f32, usize)> {
        let (lx, ly) = cell_at(p)?;
        let i = ly * mv.nx + lx;
        let front = mv.mini_z_max[i];
        front
            .is_finite()
            .then(|| (front + z_shift, mv.mini_z_min[i] + z_shift, i))
    };
    // The highest the mini's front reaches anywhere within a cell of a
    // point, so a bump clears the surface between the samples too.
    let front_near = |p: Vec2| -> Option<f32> {
        let (lx, ly) = cell_at(p)?;
        let mut best = f32::NEG_INFINITY;
        for y in ly.saturating_sub(1)..(ly + 2).min(mv.ny) {
            for x in lx.saturating_sub(1)..(lx + 2).min(mv.nx) {
                best = best.max(mv.mini_z_max[y * mv.nx + x]);
            }
        }
        best.is_finite().then_some(best + z_shift)
    };
    let cot_out = 1.0 / BUMP_OUT_DEG.to_radians().tan();
    let cot_in = 1.0 / BUMP_IN_DEG.to_radians().tan();
    let step = mv.res_mm.min(grid.dx) * 0.5;
    let nx = grid.nx;
    let mut spots = Vec::new();
    for iy in 2..grid.ny.saturating_sub(2) {
        for ix in 2..nx.saturating_sub(2) {
            let i = iy * nx + ix;
            let floor = grid.z[i];
            if grid.owner[i] != entry.id || floor >= grid.top - 0.5 {
                continue;
            }
            // A pocket cell beside a wall at least 3 mm tall.
            let near = |ox: isize, oy: isize| {
                grid.z[(iy as isize + oy) as usize * nx + (ix as isize + ox) as usize]
            };
            if ![(-1, 0), (1, 0), (0, -1), (0, 1)]
                .iter()
                .any(|&(ox, oy)| near(ox, oy) >= floor + 3.0)
            {
                continue;
            }
            // Downhill from the wall into the pocket, over a 5 by 5 patch.
            let mut slope = Vec2::ZERO;
            for oy in -2..=2 {
                for ox in -2..=2 {
                    slope += Vec2::new(ox as f32, oy as f32) * near(ox, oy);
                }
            }
            let inward = (-slope).normalize_or_zero();
            if inward == Vec2::ZERO {
                continue;
            }
            let across = Vec2::new(-inward.y, inward.x);
            let root =
                Vec2::new(ix as f32 * grid.dx, iy as f32 * grid.dy) - inward * (0.5 * grid.dx);
            // Walk in from the wall along lines a cell apart across the
            // bump's whole width, to where the mini comes closest.
            let half = BUMP_WIDTH_MM * 0.5 + mv.res_mm;
            let strands = (2.0 * half / mv.res_mm).ceil() as usize;
            let lines: Vec<Vec2> = (0..=strands)
                .map(|k| across * (-half + 2.0 * half * k as f32 / strands as f32))
                .collect();
            let mut nearest = f32::INFINITY;
            for &side in &lines {
                let mut u = 0.0;
                while u <= BUMP_MOST_REACH_MM {
                    if mini_at(root + side + inward * u).is_some() {
                        nearest = nearest.min(u);
                        break;
                    }
                    u += step;
                }
            }
            if !nearest.is_finite() {
                continue;
            }
            let reach = nearest + interference;
            // The lowest the bump can sit and still clear the mini under it.
            let mut z_base = f32::NEG_INFINITY;
            for &side in &lines {
                let mut u = 0.0;
                while u <= reach + mv.res_mm {
                    if let Some(front) = front_near(root + side + inward * u) {
                        z_base = z_base.max(front + BUMP_GAP_MM - u.min(reach) * cot_out);
                    }
                    u += step;
                }
            }
            let z_top = z_base + reach * (cot_out + cot_in) + BUMP_TIP_MM;
            // Below the rim and its chamfer, on a wall standing as tall.
            if !z_base.is_finite() || z_top > grid.top - rim_mm - 0.3 {
                continue;
            }
            let held = [lines[0], lines[strands / 2], lines[strands]]
                .iter()
                .all(|&side| {
                    [0.6 * grid.dx, BUMP_ROOT_MM].iter().all(|&back| {
                        grid.height_at(root + side - inward * back)
                            .is_some_and(|z| z >= z_top)
                    })
                });
            if !held {
                continue;
            }
            let Some((front, low, cell)) =
                mini_at(root + inward * reach).or_else(|| mini_at(root + inward * nearest))
            else {
                continue;
            };
            // Painted zones are kept in the mini's own coordinates.
            let tip = root + inward * reach;
            let local = inverse.transform_point3(Vec3::new(
                tip.x + grid.origin[0],
                tip.y + grid.origin[1],
                front - z_shift,
            ));
            let painted = |kind: PaintZoneKind| {
                entry.paint_zones.iter().any(|z| {
                    z.kind == kind
                        && (local - Vec3::from_array(z.center_mm)).length() <= z.radius_mm
                })
            };
            if painted(PaintZoneKind::NeverTouch) {
                continue;
            }
            let wanted = painted(PaintZoneKind::RetainHere);
            // How thick the part under the bump is: a point near the edge of
            // a thick body looks thin, so walk on inward over the same part
            // until it has had room to show its true thickness.
            let mut thickness = mv.local_thickness[cell];
            let mut u = nearest;
            while u <= reach + resolved.fragile_part_threshold_mm * 0.5 + 1.0 {
                let Some((_, _, i)) = mini_at(root + inward * u) else {
                    break;
                };
                thickness = thickness.max(mv.local_thickness[i]);
                u += step;
            }
            if !wanted && thickness < resolved.fragile_part_threshold_mm {
                continue;
            }
            let on_base = base_top.is_some_and(|top| low <= top);
            let mut score = thickness.min(10.0);
            if on_base {
                score += 20.0;
            }
            if wanted {
                score += 100.0;
            }
            spots.push(BumpSpot {
                score,
                angle: inward.y.atan2(inward.x),
                root,
                inward,
                z_base,
                reach,
                on_base,
            });
        }
    }
    if spots.is_empty() {
        return (Vec::new(), Vec::new(), true);
    }
    spots.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.root.x.total_cmp(&b.root.x))
            .then_with(|| a.root.y.total_cmp(&b.root.y))
    });
    // One bump in each equal share of the directions round the pocket,
    // starting from the best spot, so they hold from opposite sides.
    let share = std::f32::consts::TAU / count as f32;
    let first = spots[0].angle;
    let mut chosen: Vec<&BumpSpot> = Vec::new();
    for k in 0..count {
        let aim = first + k as f32 * share;
        let pick = spots.iter().find(|s| {
            let off = (s.angle - aim + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU)
                - std::f32::consts::PI;
            off.abs() <= share * 0.5
                && chosen
                    .iter()
                    .all(|c| c.root.distance(s.root) >= BUMP_SPACING_MM)
        });
        if let Some(s) = pick {
            chosen.push(s);
        }
    }
    let mut features = Vec::with_capacity(chosen.len());
    let mut solids = Vec::with_capacity(chosen.len());
    for s in chosen {
        solids.push(retention_bump(s.root, s.inward, s.z_base, s.reach));
        let tip = s.root + s.inward * s.reach;
        features.push(RetentionFeature {
            mini_id: entry.id,
            mini_name: entry.name.clone(),
            center_mm: [tip.x, tip.y, s.z_base + s.reach * cot_out],
            intrusion_mm: interference,
            leading_chamfer_deg: BUMP_IN_DEG,
            is_base_feature: s.on_base,
        });
    }
    (features, solids, false)
}

/// Builds one retention bump: a wedge `BUMP_WIDTH_MM` wide along its wall,
/// rooted `BUMP_ROOT_MM` into the wall at `root` and standing `reach` out of
/// it along `inward`. Seen from the side it rises from `z_base` at the wall
/// to a small flat at the tip, with the face underneath at `BUMP_OUT_DEG`
/// from the way out and the face on top at `BUMP_IN_DEG` from the way in.
fn retention_bump(root: Vec2, inward: Vec2, z_base: f32, reach: f32) -> Mesh {
    let cot_out = 1.0 / BUMP_OUT_DEG.to_radians().tan();
    let cot_in = 1.0 / BUMP_IN_DEG.to_radians().tan();
    let tip_low = z_base + reach * cot_out;
    let tip_high = tip_low + BUMP_TIP_MM;
    let top = tip_high + reach * cot_in;
    // The side view, going round: a convex outline, so its ends fan cleanly.
    let outline = [
        (-BUMP_ROOT_MM, z_base),
        (0.0, z_base),
        (reach, tip_low),
        (reach, tip_high),
        (0.0, top),
        (-BUMP_ROOT_MM, top),
    ];
    let n = Vec3::new(inward.x, inward.y, 0.0);
    let t = Vec3::new(-inward.y, inward.x, 0.0);
    let start = Vec3::new(root.x, root.y, 0.0);
    let mut vertices = Vec::with_capacity(outline.len() * 2);
    for side in [-0.5, 0.5] {
        for &(u, z) in &outline {
            vertices.push((start + n * u + t * (side * BUMP_WIDTH_MM) + Vec3::Z * z).to_array());
        }
    }
    let k = outline.len() as u32;
    let mut indices = Vec::new();
    for i in 0..k {
        let j = (i + 1) % k;
        indices.extend_from_slice(&[i, j, k + j, i, k + j, k + i]);
    }
    for i in 1..k - 1 {
        indices.extend_from_slice(&[0, i + 1, i]);
        indices.extend_from_slice(&[k, k + i, k + i + 1]);
    }
    let mut m = Mesh { vertices, indices };
    if m.signed_volume_mm3() < 0.0 {
        m.flip_winding();
    }
    m
}

/// The least wall left between a finger scoop and the side of the block.
const SCOOP_WALL_MM: f32 = 2.0;

/// Picks where the finger scoops go beside one pocket: on its rim, next to
/// a thick part of the mini that a finger can push or lift, out of the other
/// minis' pockets, and with as few thin parts inside the scoop as can be
/// found. Each scoop stays inside the block, behind a wall, and clear of the
/// others.
fn auto_place_notches(
    mv: &CachedMiniVoid,
    resolved: &ResolvedMiniParams,
    grid: &BlockGrid,
    side_margin: f32,
) -> Vec<FingerNotch> {
    let [block_origin_x, block_origin_y] = grid.origin;
    let block_x = (grid.nx - 1) as f32 * grid.dx;
    let block_y = (grid.ny - 1) as f32 * grid.dy;
    let count = resolved.finger_notches as usize;
    if count == 0 {
        return Vec::new();
    }
    let radius = (resolved.notch_width_mm * 0.5).clamp(4.0, 20.0);
    let reach = (radius / mv.res_mm).ceil() as isize;
    // A fingertip reaches a few millimetres past the rim.
    let near = (4.0 / mv.res_mm).ceil() as isize;
    let thin: Vec<bool> = mv
        .local_thickness
        .iter()
        .map(|&t| t > 0.0 && t < resolved.fragile_part_threshold_mm)
        .collect();
    let scoop = (radius / grid.dx).ceil() as isize;
    // (cells of other minis' pockets inside the scoop, thin cells inside it,
    // thickness beside it, x, y)
    let mut spots: Vec<(usize, usize, f32, f32, f32)> = Vec::new();
    for iy in 1..mv.ny.saturating_sub(1) {
        for ix in 1..mv.nx.saturating_sub(1) {
            let idx = iy * mv.nx + ix;
            if !mv.shaped_z[idx].is_finite() {
                continue;
            }
            let on_rim = !mv.shaped_z[idx - 1].is_finite()
                || !mv.shaped_z[idx + 1].is_finite()
                || !mv.shaped_z[idx - mv.nx].is_finite()
                || !mv.shaped_z[idx + mv.nx].is_finite();
            if !on_rim {
                continue;
            }
            let bx = (mv.origin_xy_mm[0] + ix as f32 * mv.res_mm) - block_origin_x;
            let by = (mv.origin_xy_mm[1] + iy as f32 * mv.res_mm) - block_origin_y;
            // The whole scoop stays inside the block, behind a wall.
            let keep = radius + side_margin.min(SCOOP_WALL_MM);
            if bx < keep || bx > block_x - keep || by < keep || by > block_y - keep {
                continue;
            }
            let thick = max_neighbour_thickness(&mv.local_thickness, mv.nx, mv.ny, ix, iy, near);
            if thick < resolved.fragile_part_threshold_mm {
                continue;
            }
            let mut thin_cells = 0usize;
            for oy in -reach..=reach {
                for ox in -reach..=reach {
                    let (sx, sy) = (ix as isize + ox, iy as isize + oy);
                    if sx >= 0
                        && sy >= 0
                        && (sx as usize) < mv.nx
                        && (sy as usize) < mv.ny
                        && ox * ox + oy * oy <= reach * reach
                        && thin[sy as usize * mv.nx + sx as usize]
                    {
                        thin_cells += 1;
                    }
                }
            }
            let (cx, cy) = (
                (bx / grid.dx).round() as isize,
                (by / grid.dy).round() as isize,
            );
            let mut others = 0usize;
            for oy in -scoop..=scoop {
                for ox in -scoop..=scoop {
                    let (sx, sy) = (cx + ox, cy + oy);
                    if ox * ox + oy * oy <= scoop * scoop
                        && sx >= 0
                        && sy >= 0
                        && (sx as usize) < grid.nx
                        && (sy as usize) < grid.ny
                    {
                        let owner = grid.owner[sy as usize * grid.nx + sx as usize];
                        others += usize::from(owner != 0 && owner != mv.mini_id);
                    }
                }
            }
            spots.push((others, thin_cells, thick, bx, by));
        }
    }
    spots.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| b.2.total_cmp(&a.2))
            .then_with(|| a.3.total_cmp(&b.3))
            .then_with(|| a.4.total_cmp(&b.4))
    });
    let mut notches: Vec<FingerNotch> = Vec::new();
    for (_, _, _, bx, by) in spots {
        let apart = notches.iter().all(|n| {
            (n.position_xy_mm[0] - bx).hypot(n.position_xy_mm[1] - by) >= resolved.notch_width_mm
        });
        if apart {
            notches.push(FingerNotch {
                position_xy_mm: [bx, by],
                width_mm: resolved.notch_width_mm,
                depth_pct: resolved.notch_depth_pct,
                joined_mini_id: None,
            });
            if notches.len() >= count {
                break;
            }
        }
    }
    notches
}

/// Cuts a finger scoop: a round bowl beside the pocket, as deep as a share of
/// it, never into the floor.
#[allow(clippy::too_many_arguments)]
fn carve_finger_notch(
    z_surface: &mut [f32],
    nx: usize,
    ny: usize,
    dx: f32,
    dy: f32,
    block_z: f32,
    floor_thickness_mm: f32,
    pocket_depth_mm: f32,
    notch: FingerNotch,
) {
    let radius = (notch.width_mm * 0.5).clamp(4.0, 20.0);
    let scoop_depth =
        (pocket_depth_mm * (notch.depth_pct / 100.0)).min((block_z - floor_thickness_mm).max(0.0));
    let floor_z = (block_z - scoop_depth).max(floor_thickness_mm);

    let cx = notch.position_xy_mm[0];
    let cy = notch.position_xy_mm[1];
    let ix0 = (((cx - radius) / dx).floor() as isize).max(1) as usize;
    let ix1 = (((cx + radius) / dx).ceil() as isize).min(nx as isize - 2) as usize;
    let iy0 = (((cy - radius) / dy).floor() as isize).max(1) as usize;
    let iy1 = (((cy + radius) / dy).ceil() as isize).min(ny as isize - 2) as usize;

    for iy in iy0..=iy1 {
        let y = iy as f32 * dy;
        for ix in ix0..=ix1 {
            let x = ix as f32 * dx;
            let d = (x - cx).hypot(y - cy);
            if d < radius {
                // Round in section, steep at the edge and level in the middle.
                let t = (1.0 - (d / radius).powi(2)).sqrt();
                let notch_z = block_z - scoop_depth * t;
                let idx = iy * nx + ix;
                z_surface[idx] = z_surface[idx].min(notch_z.max(floor_z));
            }
        }
    }
}

/// Cuts a 45 degree chamfer round every pocket's opening.
fn apply_front_edge_chamfer(
    z_surface: &mut [f32],
    nx: usize,
    ny: usize,
    dx: f32,
    block_z: f32,
    chamfer_mm: f32,
) {
    let solid: Vec<bool> = z_surface.iter().map(|&z| z >= block_z - 0.1).collect();
    let dist = euclidean_distance_inside(&solid, nx, ny, dx);
    for iy in 1..(ny - 1) {
        for ix in 1..(nx - 1) {
            let idx = iy * nx + ix;
            if solid[idx] && dist[idx] > 0.0 && dist[idx] < chamfer_mm {
                let drop = chamfer_mm - dist[idx];
                z_surface[idx] = z_surface[idx].min(block_z - drop);
            }
        }
    }
}

/// The biggest flat square filled with one fan, in cells.
const FLAT_SQUARE: usize = 64;

/// Closes the height map into a solid: its top as given, its bottom flat but
/// for any chamfer, and skirts between them round the edge. Flat areas are
/// filled with fans from the middle of large squares to every grid point
/// round their edges. Neighbouring squares of any size so share every point
/// along their common edges, which keeps the solid closed at a fraction of
/// the triangles.
fn heightfield_to_watertight_mesh(
    z_surface: &[f32],
    bottom: &[f32],
    nx: usize,
    ny: usize,
    dx: f32,
    dy: f32,
) -> Mesh {
    let n_grid = nx * ny;
    let tops: Vec<f32> = z_surface.iter().map(|z| z.max(0.2)).collect();
    let mut vertices = Vec::with_capacity(n_grid * 2);
    for heights in [&tops[..], bottom] {
        for iy in 0..ny {
            for ix in 0..nx {
                vertices.push([ix as f32 * dx, iy as f32 * dy, heights[iy * nx + ix]]);
            }
        }
    }
    let mut indices: Vec<u32> = Vec::new();
    // The top faces up and the bottom down, so its triangles turn the other way.
    for (heights, base, up) in [(&tops[..], 0usize, true), (bottom, n_grid, false)] {
        let mut put = |a: usize, b: usize, c: usize| {
            let (b, c) = if up { (b, c) } else { (c, b) };
            indices.extend([(base + a) as u32, (base + b) as u32, (base + c) as u32]);
        };
        let mut squares: Vec<(usize, usize, usize)> = (0..ny - 1)
            .step_by(FLAT_SQUARE)
            .flat_map(|y| {
                (0..nx - 1)
                    .step_by(FLAT_SQUARE)
                    .map(move |x| (x, y, FLAT_SQUARE))
            })
            .collect();
        while let Some((x0, y0, n)) = squares.pop() {
            if x0 + 1 >= nx || y0 + 1 >= ny {
                continue;
            }
            let at = |x: usize, y: usize| y * nx + x;
            if n == 1 {
                let (a, b, c, d) = (
                    at(x0, y0),
                    at(x0 + 1, y0),
                    at(x0 + 1, y0 + 1),
                    at(x0, y0 + 1),
                );
                put(a, b, c);
                put(a, c, d);
                continue;
            }
            let inside = x0 + n < nx && y0 + n < ny;
            let level = heights[at(x0, y0)];
            let flat = inside
                && (y0..=y0 + n).all(|y| {
                    heights[at(x0, y)..=at(x0 + n, y)]
                        .iter()
                        .all(|z| (z - level).abs() < 1e-4)
                });
            if !flat {
                let h = n / 2;
                squares.extend([
                    (x0, y0, h),
                    (x0 + h, y0, h),
                    (x0, y0 + h, h),
                    (x0 + h, y0 + h, h),
                ]);
                continue;
            }
            let mut rim: Vec<usize> = Vec::with_capacity(4 * n);
            rim.extend((0..n).map(|k| at(x0 + k, y0)));
            rim.extend((0..n).map(|k| at(x0 + n, y0 + k)));
            rim.extend((0..n).map(|k| at(x0 + n - k, y0 + n)));
            rim.extend((0..n).map(|k| at(x0, y0 + n - k)));
            let middle = at(x0 + n / 2, y0 + n / 2);
            for (k, &p) in rim.iter().enumerate() {
                put(middle, p, rim[(k + 1) % rim.len()]);
            }
        }
    }
    // The skirts, one quad per cell round the edge.
    let mut wall = |a: usize, b: usize| {
        let (ta, tb, ba, bb) = (a as u32, b as u32, (n_grid + a) as u32, (n_grid + b) as u32);
        indices.extend([ba, bb, tb, ba, tb, ta]);
    };
    for ix in 0..nx - 1 {
        wall(ix, ix + 1);
        wall((ny - 1) * nx + ix + 1, (ny - 1) * nx + ix);
    }
    for iy in 0..ny - 1 {
        wall((iy + 1) * nx, iy * nx);
        wall(iy * nx + nx - 1, (iy + 1) * nx + nx - 1);
    }
    // Only the points the triangles use.
    let mut place = vec![u32::MAX; vertices.len()];
    let mut kept = Vec::new();
    for i in &mut indices {
        let slot = &mut place[*i as usize];
        if *slot == u32::MAX {
            *slot = kept.len() as u32;
            kept.push(vertices[*i as usize]);
        }
        *i = *slot;
    }
    Mesh {
        vertices: kept,
        indices,
    }
}

/// Rounds the block's corners, joins on the bumps, and cuts the magnet and
/// lightening holes and the letters.
#[allow(clippy::too_many_arguments)]
fn combine_block_features(
    base_mesh: Mesh,
    dims: [f32; 3],
    params: &GlobalParams,
    retention_solids: &[Mesh],
    pockets: &[PocketSummary],
    magnets: &[[f32; 2]],
    z_surface: &[f32],
    nx: usize,
    ny: usize,
    dx: f32,
    dy: f32,
    cancel: Option<&CancelToken>,
) -> Result<Mesh> {
    let needs_csg = params.block_corner_radius_mm > 0.1
        || !retention_solids.is_empty()
        || params.addons.magnet_pockets.is_some()
        || params.addons.lightening_grid.is_some()
        || params.addons.labels.style != LabelStyle::None;

    if !needs_csg {
        return Ok(base_mesh);
    }

    let Ok(mut block) = Solid::from_mesh(&base_mesh) else {
        return Ok(base_mesh);
    };

    // Upright corners.
    if params.block_corner_radius_mm > 0.1 {
        let r = params
            .block_corner_radius_mm
            .min(dims[0] * 0.45)
            .min(dims[1] * 0.45);
        let prism = rounded_box_mesh(dims[0], dims[1], dims[2] + 2.0, r, 16);
        let mut shifted = prism;
        shifted.translate([0.0, 0.0, -1.0]);
        if let Ok(prism_solid) = Solid::from_mesh(&shifted)
            && let Ok(clipped) = block.intersect(&prism_solid, cancel)
            && !clipped.is_empty()
        {
            block = clipped;
        }
    }

    // The bumps.
    if !retention_solids.is_empty() {
        let mut r_solids = Vec::new();
        for rm in retention_solids {
            if let Ok(s) = Solid::from_mesh(rm) {
                r_solids.push(s);
            }
        }
        if let Ok(Some(joined_ret)) = Solid::union_all(r_solids, cancel)
            && let Ok(unioned) = block.union(&joined_ret, cancel)
        {
            block = unioned;
        }
    }

    // Magnet holes, a little through the top so they open cleanly.
    let mut cuts: Vec<Solid> = Vec::new();
    if let Some(mag) = params.addons.magnet_pockets {
        let r = (mag.diameter_mm * 0.5).clamp(1.0, 10.0);
        let d = mag.depth_mm.clamp(0.5, dims[2] * 0.8);
        for &[cx, cy] in magnets {
            let mut cyl = shapes::cylinder(r, d + 1.0);
            cyl.translate([cx, cy, dims[2] - d]);
            if let Ok(s) = Solid::from_mesh(&cyl) {
                cuts.push(s);
            }
        }
    }

    // Holes from below wherever there is solid TPU to spare, with a floor
    // left over each.
    if let Some(grid) = params.addons.lightening_grid {
        let r = (grid.hole_diameter_mm * 0.5).clamp(1.5, 15.0);
        let step = grid
            .spacing_mm
            .max(grid.hole_diameter_mm + grid.min_wall_mm);
        let clear = r + grid.min_wall_mm;
        let mut y = clear + params.side_margin_mm;
        while y < dims[1] - clear - params.side_margin_mm {
            let mut x = clear + params.side_margin_mm;
            while x < dims[0] - clear - params.side_margin_mm {
                if region_is_solid(z_surface, nx, ny, [dx, dy], [x, y], clear, dims[2] - 0.2)
                    && dims[2] >= grid.min_solid_depth_mm
                {
                    let hole_h = (dims[2] - params.floor_thickness_mm).max(1.0);
                    let mut cyl = shapes::cylinder(r, hole_h + 1.0);
                    cyl.translate([x, y, -0.5]);
                    if let Ok(s) = Solid::from_mesh(&cyl) {
                        cuts.push(s);
                    }
                }
                x += step;
            }
            y += step;
        }
    }

    if !cuts.is_empty()
        && let Ok(Some(cut_union)) = Solid::union_all(cuts, cancel)
        && let Ok(cut_block) = block.subtract(&cut_union, cancel)
        && !cut_block.is_empty()
    {
        block = cut_block;
    }

    // Letters on the front and in front of the pockets.
    if params.addons.labels.style != LabelStyle::None {
        let engrave = params.addons.labels.style == LabelStyle::Debossed;
        let block_mesh_now = block.to_mesh();
        let bvh = Bvh::build(&block_mesh_now.vertices, &block_mesh_now.indices);

        let mut label_specs: Vec<(String, Vec3, Vec3, Vec3)> = Vec::new();
        let mut sizes: Vec<f32> = Vec::new();
        if let Some(side_text) = &params.addons.labels.side_label
            && !side_text.trim().is_empty()
        {
            sizes.push(params.addons.labels.font_size_mm.clamp(2.5, dims[2] * 0.7));
            label_specs.push((
                side_text.clone(),
                Vec3::new(dims[0] * 0.5, 0.0, dims[2] * 0.5),
                -Vec3::Y,
                Vec3::Z,
            ));
        }
        let size = params.addons.labels.font_size_mm.clamp(2.5, 16.0);
        if params.addons.labels.per_pocket {
            for p in pockets {
                let [x0, y0] = p.footprint_min_xy_mm;
                let x1 = p.footprint_max_xy_mm[0];
                // The rim in front of the pocket reaches to the block's edge,
                // or to the nearest pocket in front of it.
                let front = pockets
                    .iter()
                    .filter(|o| {
                        o.mini_id != p.mini_id
                            && o.footprint_max_xy_mm[1] <= y0
                            && o.footprint_min_xy_mm[0] < x1
                            && o.footprint_max_xy_mm[0] > x0
                    })
                    .map(|o| o.footprint_max_xy_mm[1])
                    .fold(0.0_f32, f32::max);
                let rim = y0 - front;
                let height = size.min(rim * 0.6);
                if height < 1.6 {
                    continue;
                }
                sizes.push(height);
                label_specs.push((
                    p.mini_name.clone(),
                    Vec3::new(0.5 * (x0 + x1), y0 - rim * 0.5, dims[2]),
                    Vec3::Z,
                    Vec3::Y,
                ));
            }
        }

        for ((text, anchor, normal, up), height) in label_specs.into_iter().zip(sizes) {
            let mut lbl = Label {
                text,
                style: TextStyle {
                    height_mm: height,
                    ..TextStyle::default()
                },
                depth_mm: params.addons.labels.depth_mm.clamp(0.3, 2.0),
                follow_surface: false,
                ..Label::default()
            };
            lbl.place(Mat4::IDENTITY, anchor, normal, up);
            if let Ok(built) = label::build(&lbl, engrave, Some((Mat4::IDENTITY, &bvh)))
                && let Ok(lbl_solid) = Solid::from_mesh(&built.mesh)
            {
                let res_op = if engrave {
                    block.subtract(&lbl_solid, cancel)
                } else {
                    block.union(&lbl_solid, cancel)
                };
                if let Ok(updated) = res_op
                    && !updated.is_empty()
                {
                    block = updated;
                }
            }
        }
    }

    Ok(block.to_mesh())
}

// ---------------------------------------------------------------------------
// Trying a case out
// ---------------------------------------------------------------------------

/// How a mini fares at one point on its way out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InsertionContactKind {
    Clear,
    /// Pushing past a bump, as it should.
    RetentionContact,
    /// Pushing further into the case than the bumps give.
    BlockingContact,
}

/// One point on a mini's way out of the case.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InsertionStep {
    pub lift_mm: f32,
    pub max_penetration_mm: f32,
    pub status: InsertionContactKind,
}

/// Lifts a seated mini straight out in steps, and says how far the case
/// presses on it at each.
pub fn insertion_check(
    case_mesh: &Mesh,
    mini_in_case: &Mesh,
    steps: usize,
    retention_interference_mm: f32,
) -> Vec<InsertionStep> {
    let steps = steps.max(2);
    let bvh = Bvh::build(&case_mesh.vertices, &case_mesh.indices);
    let (_, case_max) = case_mesh.bounds().unwrap_or(([0.0; 3], [0.0; 3]));
    let (mini_min, _) = mini_in_case.bounds().unwrap_or(([0.0; 3], [0.0; 3]));
    let travel = (case_max[2] - mini_min[2]).max(5.0);

    // A couple of thousand points of the mini are plenty.
    let stride = (mini_in_case.vertices.len() / 2048).max(1);
    let sample_verts: Vec<Vec3> = mini_in_case
        .vertices
        .iter()
        .step_by(stride)
        .map(|&v| Vec3::from_array(v))
        .collect();

    (0..=steps)
        .map(|s| {
            let lift = travel * (s as f32 / steps as f32);
            let mut max_pen = 0.0_f32;
            for &v in &sample_verts {
                let p = v + Vec3::Z * lift;
                if bvh.inside_wound(p)
                    && let Some((dist, _, _, _)) =
                        bvh.closest_point(p, retention_interference_mm + 5.0)
                {
                    max_pen = max_pen.max(dist);
                }
            }
            let status = if max_pen <= 1e-3 {
                InsertionContactKind::Clear
            } else if max_pen <= retention_interference_mm + 0.05 {
                InsertionContactKind::RetentionContact
            } else {
                InsertionContactKind::BlockingContact
            };
            InsertionStep {
                lift_mm: lift,
                max_penetration_mm: max_pen,
                status,
            }
        })
        .collect()
}

/// The gap between the case and one point of a mini.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClearanceSample {
    pub vertex_index: usize,
    /// To the nearest TPU, below 0 where the point is inside it.
    pub gap_mm: f32,
    pub retention_overlap: bool,
}

/// The gap between the case and every point of a seated mini.
pub fn clearance_heatmap(
    case_mesh: &Mesh,
    mini_in_case: &Mesh,
    max_search_mm: f32,
) -> Vec<ClearanceSample> {
    let bvh = Bvh::build(&case_mesh.vertices, &case_mesh.indices);
    mini_in_case
        .vertices
        .par_iter()
        .enumerate()
        .map(|(idx, &v)| {
            let p = Vec3::from_array(v);
            let inside_tpu = bvh.inside_wound(p);
            let dist = bvh
                .closest_point(p, max_search_mm.max(1.0))
                .map_or(max_search_mm, |(d, _, _, _)| d);
            ClearanceSample {
                vertex_index: idx,
                gap_mm: if inside_tpu { -dist } else { dist },
                retention_overlap: inside_tpu,
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Saving and drawing
// ---------------------------------------------------------------------------

/// Saves a case as 3MF, which keeps its name and units, or as STL. A case
/// with problems is not saved.
pub fn export_case_mesh(output: &CaseOutput, object_name: &str, path: &Path) -> Result<()> {
    if !output.report.can_export() {
        let msgs: Vec<&str> = output.report.errors().map(|e| e.message.as_str()).collect();
        bail!("Export blocked by validation error(s): {}", msgs.join("; "));
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "3mf" => mesh::save_parts(&[(object_name.to_string(), output.mesh.clone())], path),
        "stl" => mesh::save_mesh(&output.mesh, path),
        _ => bail!("Unsupported export extension `{ext}` (expected .3mf or .stl)"),
    }
}

/// A picture of the case seen straight into its open face, a pixel a cell,
/// lit from the top left: walls catch or lose the light, deeper is darker,
/// and green dots mark the bumps that hold the minis. Clear outside the
/// block's rounded corners. The top of the picture is the back of the case.
pub fn top_view(output: &CaseOutput) -> RgbaImage {
    let hf = &output.heightfield;
    let (nx, ny) = (hf.nx, hf.ny);
    let [bx, by, bz] = hf.block_dims_mm;
    let dx = bx / (nx.max(2) - 1) as f32;
    let dy = by / (ny.max(2) - 1) as f32;
    let light = Vec3::new(-0.45, 0.55, 0.7).normalize();
    let mut img = RgbaImage::new(nx as u32, ny as u32);
    img.par_chunks_mut(nx * 4)
        .enumerate()
        .for_each(|(row, line)| {
            let iy = ny - 1 - row;
            for (ix, px) in line.chunks_exact_mut(4).enumerate() {
                let at = |x: usize, y: usize| hf.z_surface[y.min(ny - 1) * nx + x.min(nx - 1)];
                if rounded_rect_distance(ix as f32 * dx, iy as f32 * dy, bx, by, hf.corner_mm)
                    > 0.5 * dx
                {
                    continue;
                }
                let z = at(ix, iy);
                // A steep wall faces sideways however tall it is.
                let slope = |a: f32, b: f32, d: f32| ((b - a) / (2.0 * d)).clamp(-4.0, 4.0);
                let n = Vec3::new(
                    -slope(at(ix.saturating_sub(1), iy), at(ix + 1, iy), dx),
                    -slope(at(ix, iy.saturating_sub(1)), at(ix, iy + 1), dy),
                    1.0,
                )
                .normalize();
                let lit = 0.35 + 0.65 * n.dot(light).max(0.0) / light.z;
                let deep = 0.45 + 0.55 * (z / bz.max(1.0)).clamp(0.0, 1.0);
                let base = if hf.owner_id[iy * nx + ix] == 0 {
                    Vec3::new(222.0, 214.0, 200.0)
                } else {
                    Vec3::new(186.0, 198.0, 214.0)
                };
                let c = base * (lit * deep).min(1.1);
                px.copy_from_slice(&[
                    c.x.min(255.0) as u8,
                    c.y.min(255.0) as u8,
                    c.z.min(255.0) as u8,
                    255,
                ]);
            }
        });
    for spot in output.pockets.iter().flat_map(|p| &p.retention_features) {
        let cx = spot.center_mm[0] / dx;
        let cy = (ny - 1) as f32 - spot.center_mm[1] / dy;
        let r = (0.9 / dx).max(1.5);
        for y in (cy - r).floor() as i64..=(cy + r).ceil() as i64 {
            for x in (cx - r).floor() as i64..=(cx + r).ceil() as i64 {
                let inside = (x as f32 - cx).hypot(y as f32 - cy) <= r;
                if inside && x >= 0 && y >= 0 && (x as usize) < nx && (y as usize) < ny {
                    img.put_pixel(x as u32, y as u32, Rgba([36, 170, 96, 255]));
                }
            }
        }
    }
    img
}

/// Saves a plan of the case as a picture: the case from above at 6 pixels a
/// millimetre, each pocket numbered in the order the minis were given.
pub fn export_layout_sheet_png(output: &CaseOutput, path: &Path) -> Result<()> {
    const PX_PER_MM: f32 = 6.0;
    const PAD: u32 = 40;
    let [bx, by, _] = output.heightfield.block_dims_mm;
    let (w, h) = (
        (bx * PX_PER_MM).round().max(1.0) as u32,
        (by * PX_PER_MM).round().max(1.0) as u32,
    );
    let view = image::imageops::resize(
        &top_view(output),
        w,
        h,
        image::imageops::FilterType::Triangle,
    );
    let mut img = RgbImage::from_pixel(w + PAD * 2, h + PAD * 2, Rgb([250, 250, 248]));
    for (x, y, px) in view.enumerate_pixels() {
        let Rgba([r, g, b, a]) = *px;
        let mix =
            |c: u8, back: u8| ((c as u32 * a as u32 + back as u32 * (255 - a as u32)) / 255) as u8;
        img.put_pixel(
            x + PAD,
            y + PAD,
            Rgb([mix(r, 250), mix(g, 250), mix(b, 248)]),
        );
    }
    for (i, pocket) in output.pockets.iter().enumerate() {
        let [x0, y0] = pocket.footprint_min_xy_mm;
        let [x1, y1] = pocket.footprint_max_xy_mm;
        let cx = PAD as f32 + (x0 + x1) * 0.5 * PX_PER_MM;
        let cy = PAD as f32 + (by - (y0 + y1) * 0.5) * PX_PER_MM;
        draw_number(&mut img, cx, cy, i + 1, 4);
    }
    img.save(path)
        .with_context(|| format!("saving layout sheet {}", path.display()))
}

/// Draws a number centred at a point, each dot of its digits `scale` pixels
/// square, on a pale tag so it reads on dark pockets and light walls alike.
fn draw_number(img: &mut RgbImage, cx: f32, cy: f32, number: usize, scale: u32) {
    const DIGITS: [[u8; 5]; 10] = [
        [0b111, 0b101, 0b101, 0b101, 0b111],
        [0b010, 0b110, 0b010, 0b010, 0b111],
        [0b111, 0b001, 0b111, 0b100, 0b111],
        [0b111, 0b001, 0b111, 0b001, 0b111],
        [0b101, 0b101, 0b111, 0b001, 0b001],
        [0b111, 0b100, 0b111, 0b001, 0b111],
        [0b111, 0b100, 0b111, 0b101, 0b111],
        [0b111, 0b001, 0b001, 0b010, 0b010],
        [0b111, 0b101, 0b111, 0b101, 0b111],
        [0b111, 0b101, 0b111, 0b001, 0b111],
    ];
    let text = number.to_string();
    let (w, h) = ((text.len() as u32 * 4 - 1) * scale, 5 * scale);
    let (left, top) = ((cx - w as f32 * 0.5) as i64, (cy - h as f32 * 0.5) as i64);
    let mut dot = |x: i64, y: i64, color: Rgb<u8>| {
        if x >= 0 && y >= 0 && (x as u32) < img.width() && (y as u32) < img.height() {
            img.put_pixel(x as u32, y as u32, color);
        }
    };
    let pad = scale as i64 * 2;
    for y in top - pad..top + h as i64 + pad {
        for x in left - pad..left + w as i64 + pad {
            dot(x, y, Rgb([255, 253, 245]));
        }
    }
    for (k, digit) in text.bytes().enumerate() {
        for (row, bits) in DIGITS[(digit - b'0') as usize].iter().enumerate() {
            for col in 0..3u32 {
                if bits >> (2 - col) & 1 == 0 {
                    continue;
                }
                for dy in 0..scale {
                    for dx in 0..scale {
                        let x = left + ((k as u32 * 4 + col) * scale + dx) as i64;
                        let y = top + (row as u32 * scale + dy) as i64;
                        dot(x, y, Rgb([40, 36, 32]));
                    }
                }
            }
        }
    }
}

/// Makes the blocks of a saved project, and writes them, and a plan of each
/// if asked, into a folder.
pub fn run_headless(
    project_path: &Path,
    output_dir: Option<&Path>,
    export_png_sheet: bool,
    cancel: Option<&CancelToken>,
) -> Result<Vec<CaseOutput>> {
    let project = CaseProject::load(project_path)?;
    let base_dir = project_path.parent().unwrap_or_else(|| Path::new("."));
    let mut meshes = BTreeMap::new();

    for layer in &project.layers {
        for mini in &layer.miniatures {
            if meshes.contains_key(&mini.id) {
                continue;
            }
            let Some(src) = &mini.source_path else {
                bail!(
                    "Miniature `{}` has no source_path in project file",
                    mini.name
                );
            };
            let full = if src.is_absolute() {
                src.clone()
            } else {
                base_dir.join(src)
            };
            let loaded = import_miniature(&full)?;
            meshes.insert(mini.id, loaded.mesh);
        }
    }

    let outputs = generate_project(&project, &meshes, None, cancel)?;

    if let Some(dir) = output_dir {
        std::fs::create_dir_all(dir)?;
        for (i, out) in outputs.iter().enumerate() {
            if out.report.can_export() {
                let stem = format!("{}_layer_{}", sanitize_filename(&project.name), i + 1);
                let mesh_path = dir.join(format!("{stem}.3mf"));
                export_case_mesh(out, &out.layer_name, &mesh_path)?;
                if export_png_sheet {
                    let png_path = dir.join(format!("{stem}_layout.png"));
                    export_layout_sheet_png(out, &png_path)?;
                }
            }
        }
    }

    Ok(outputs)
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn clamp_finite(v: f32, lo: f32, hi: f32, fallback: f32) -> f32 {
    if v.is_finite() {
        v.clamp(lo, hi)
    } else {
        fallback
    }
}

fn transformed_bounds(mesh: &Mesh, xf: Mat4) -> Option<(Vec3, Vec3)> {
    let mut iter = mesh.vertices.iter();
    let first = xf.transform_point3(Vec3::from_array(*iter.next()?));
    let mut min = first;
    let mut max = first;
    for &v in iter {
        let p = xf.transform_point3(Vec3::from_array(v));
        min = min.min(p);
        max = max.max(p);
    }
    Some((min, max))
}

/// Tells one pocket's inputs from another's: the mini's shape and placing
/// and every setting its pocket depends on. A pocket whose inputs have not
/// changed is used again rather than made afresh.
fn mini_void_fingerprint(
    entry: &MiniatureEntry,
    global: &GlobalParams,
    resolved: &ResolvedMiniParams,
    mesh: &Mesh,
) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    let mut mix = |word: u32| h = (h ^ u64::from(word)).wrapping_mul(0x0000_0100_0000_01b3);
    mix(entry.id as u32);
    mix((entry.id >> 32) as u32);
    for v in &mesh.vertices {
        for c in v {
            mix(c.to_bits());
        }
    }
    for &i in &mesh.indices {
        mix(i);
    }
    for v in entry
        .transform
        .position_mm
        .iter()
        .chain(&entry.transform.rotation_deg)
    {
        mix(v.to_bits());
    }
    mix(entry.transform.scale.to_bits());
    mix(global.front_face as u32);
    for v in [
        global.mesh_resolution_mm,
        resolved.clearance_mm,
        resolved.conformity_pct,
        resolved.smoothing_radius_mm,
        resolved.draft_angle_deg,
    ] {
        mix(v.to_bits());
    }
    mix(resolved.base_fit as u32);
    h
}

/// For each cell of `mask`, the straight-line distance in millimetres to the
/// nearest cell outside it: exact, along the columns first and then along
/// the rows.
fn euclidean_distance_inside(mask: &[bool], nx: usize, ny: usize, step: f32) -> Vec<f32> {
    let inf = 1e12_f32;
    let mut f = vec![0.0_f32; nx * ny];
    for i in 0..(nx * ny) {
        f[i] = if mask[i] { inf } else { 0.0 };
    }
    // Pass 1: columns.
    let mut col_in = vec![0.0_f32; ny];
    let mut col_out = vec![0.0_f32; ny];
    for ix in 0..nx {
        for iy in 0..ny {
            col_in[iy] = f[iy * nx + ix];
        }
        dt_1d(&col_in, &mut col_out);
        for iy in 0..ny {
            f[iy * nx + ix] = col_out[iy];
        }
    }
    // Pass 2: rows.
    let mut row_out = vec![0.0_f32; nx];
    for iy in 0..ny {
        let base = iy * nx;
        dt_1d(&f[base..base + nx], &mut row_out);
        for ix in 0..nx {
            f[base + ix] = row_out[ix].sqrt() * step;
        }
    }
    f
}

/// The squared distances along one line, from the lowest of the parabolas
/// standing on its cells (Felzenszwalb and Huttenlocher's method), in time
/// that grows with the line's length alone.
fn dt_1d(f: &[f32], out: &mut [f32]) {
    let n = f.len();
    if n == 0 {
        return;
    }
    let mut v = vec![0usize; n];
    let mut z = vec![0.0_f32; n + 1];
    let mut k = 0usize;
    v[0] = 0;
    z[0] = f32::NEG_INFINITY;
    z[1] = f32::INFINITY;
    for q in 1..n {
        let mut s = ((f[q] + (q * q) as f32) - (f[v[k]] + (v[k] * v[k]) as f32))
            / (2 * q as isize - 2 * v[k] as isize) as f32;
        while s <= z[k] {
            k -= 1;
            s = ((f[q] + (q * q) as f32) - (f[v[k]] + (v[k] * v[k]) as f32))
                / (2 * q as isize - 2 * v[k] as isize) as f32;
        }
        k += 1;
        v[k] = q;
        z[k] = s;
        z[k + 1] = f32::INFINITY;
    }
    k = 0;
    for (q, slot) in out.iter_mut().enumerate().take(n) {
        while z[k + 1] < q as f32 {
            k += 1;
        }
        let d = q as f32 - v[k] as f32;
        *slot = d * d + f[v[k]];
    }
}

/// Scratch space for the lowest or highest value over a window sliding
/// along one row, by van Herk's method: running values from the start and
/// from the end of each window-long block meet inside any window, so each
/// cell costs three comparisons whatever the window's width.
#[derive(Default)]
struct Window {
    padded: Vec<f32>,
    from_start: Vec<f32>,
    from_end: Vec<f32>,
}

impl Window {
    /// Picks over the `2 * reach + 1` cells centred on each cell of `row`,
    /// counting cells past its ends as `outside`.
    fn run(
        &mut self,
        row: &[f32],
        reach: usize,
        outside: f32,
        pick: fn(f32, f32) -> f32,
        out: &mut [f32],
    ) {
        if reach == 0 {
            out.copy_from_slice(row);
            return;
        }
        let k = 2 * reach + 1;
        self.padded.clear();
        self.padded.extend(std::iter::repeat_n(outside, reach));
        self.padded.extend_from_slice(row);
        self.padded.extend(std::iter::repeat_n(outside, reach));
        let m = self.padded.len();
        self.from_start.resize(m, 0.0);
        self.from_end.resize(m, 0.0);
        for i in 0..m {
            let v = self.padded[i];
            self.from_start[i] = if i % k == 0 {
                v
            } else {
                pick(self.from_start[i - 1], v)
            };
        }
        for i in (0..m).rev() {
            let v = self.padded[i];
            self.from_end[i] = if i + 1 == m || (i + 1) % k == 0 {
                v
            } else {
                pick(self.from_end[i + 1], v)
            };
        }
        for (i, o) in out.iter_mut().enumerate() {
            *o = pick(self.from_end[i], self.from_start[i + k - 1]);
        }
    }
}

/// The lowest value (or, with `high`, the highest) within `rad` cells of each
/// cell of a grid, over a round patch. Cells past the edge of the grid count
/// as `outside`. The patch is taken a row at a time with a sliding window,
/// so the cost grows with the patch's height rather than its area.
fn round_filter(
    src: &[f32],
    nx: usize,
    ny: usize,
    rad: usize,
    outside: f32,
    high: bool,
) -> Vec<f32> {
    if rad == 0 {
        return src.to_vec();
    }
    let pick: fn(f32, f32) -> f32 = if high { f32::max } else { f32::min };
    let r = rad as isize;
    // How far the patch reaches either side on each of its rows.
    let reach: Vec<usize> = (-r..=r)
        .map(|d| ((r * r - d * d) as f32).sqrt().floor() as usize)
        .collect();
    let mut out = src.to_vec();
    out.par_chunks_mut(nx).enumerate().for_each(|(y, row_out)| {
        let mut window = Window::default();
        let mut run = vec![0.0_f32; nx];
        for (d, &w) in (-r..=r).zip(&reach) {
            let sy = y as isize + d;
            if sy < 0 || sy >= ny as isize {
                for v in row_out.iter_mut() {
                    *v = pick(*v, outside);
                }
                continue;
            }
            let sy = sy as usize;
            window.run(&src[sy * nx..(sy + 1) * nx], w, outside, pick, &mut run);
            for (v, &s) in row_out.iter_mut().zip(&run) {
                *v = pick(*v, s);
            }
        }
    });
    out
}

/// Takes away every part of a height map narrower than a round patch of
/// `rad` cells radius, at every height (in image terms, an opening). Think
/// of the patch as a flat disc pushed up from below until it touches the
/// surface: each cell comes down to the highest such disc over it. Nothing
/// is ever raised. Past the edge of the grid the surface counts as
/// `outside`, and the grid is padded so a narrow ridge near the edge is
/// judged together with what lies beyond it.
fn open_heights(h: &[f32], nx: usize, ny: usize, rad: usize, outside: f32) -> Vec<f32> {
    if rad == 0 {
        return h.to_vec();
    }
    let (px, py) = (nx + 2 * rad, ny + 2 * rad);
    let mut padded = vec![outside; px * py];
    for y in 0..ny {
        let at = (y + rad) * px + rad;
        padded[at..at + nx].copy_from_slice(&h[y * nx..(y + 1) * nx]);
    }
    let low = round_filter(&padded, px, py, rad, outside, false);
    let opened = round_filter(&low, px, py, rad, outside, true);
    (0..nx * ny)
        .map(|i| h[i].min(opened[(i / nx + rad) * px + i % nx + rad]))
        .collect()
}

/// Signed distance from a point to the rounded rectangle `[0, w] x [0, h]`
/// with corner radius `r`: negative inside.
fn rounded_rect_distance(x: f32, y: f32, w: f32, h: f32, r: f32) -> f32 {
    let q = Vec2::new(
        (x - w * 0.5).abs() - (w * 0.5 - r),
        (y - h * 0.5).abs() - (h * 0.5 - r),
    );
    q.max(Vec2::ZERO).length() + q.x.max(q.y).min(0.0) - r
}

fn max_neighbour_thickness(
    thickness: &[f32],
    nx: usize,
    ny: usize,
    ix: usize,
    iy: usize,
    rad: isize,
) -> f32 {
    let mut best = 0.0_f32;
    let y0 = (iy as isize - rad).max(0) as usize;
    let y1 = (iy as isize + rad).min(ny as isize - 1) as usize;
    let x0 = (ix as isize - rad).max(0) as usize;
    let x1 = (ix as isize + rad).min(nx as isize - 1) as usize;
    for y in y0..=y1 {
        for x in x0..=x1 {
            best = best.max(thickness[y * nx + x]);
        }
    }
    best
}

fn fragile_near_point(
    fragile_mask: &[bool],
    nx: usize,
    ny: usize,
    dx: f32,
    dy: f32,
    pt: [f32; 2],
    radius_mm: f32,
) -> bool {
    let ix0 = (((pt[0] - radius_mm) / dx).floor() as isize).max(0) as usize;
    let ix1 = (((pt[0] + radius_mm) / dx).ceil() as isize).min(nx as isize - 1) as usize;
    let iy0 = (((pt[1] - radius_mm) / dy).floor() as isize).max(0) as usize;
    let iy1 = (((pt[1] + radius_mm) / dy).ceil() as isize).min(ny as isize - 1) as usize;
    for iy in iy0..=iy1 {
        let y = iy as f32 * dy;
        for ix in ix0..=ix1 {
            if fragile_mask[iy * nx + ix] {
                let x = ix as f32 * dx;
                if (x - pt[0]).hypot(y - pt[1]) <= radius_mm {
                    return true;
                }
            }
        }
    }
    false
}

/// Reports every two pockets closer together than the wall wanted between
/// them, going by the block's own map of whose pocket is where.
#[allow(clippy::too_many_arguments)]
fn check_grid_void_walls(
    owner_id: &[u64],
    nx: usize,
    ny: usize,
    dx: f32,
    dy: f32,
    min_wall_mm: f32,
    minis: &[MiniatureEntry],
    report: &mut ValidationReport,
) {
    if minis.len() < 2 {
        return;
    }
    let rad_x = (min_wall_mm / dx).ceil() as isize;
    let rad_y = (min_wall_mm / dy).ceil() as isize;
    let mut violations: BTreeMap<(u64, u64), (f32, [f32; 2])> = BTreeMap::new();

    for iy in 0..ny {
        for ix in 0..nx {
            let a = owner_id[iy * nx + ix];
            if a == 0 {
                continue;
            }
            let y0 = (iy as isize - rad_y).max(0) as usize;
            let y1 = (iy as isize + rad_y).min(ny as isize - 1) as usize;
            let x0 = (ix as isize - rad_x).max(0) as usize;
            let x1 = (ix as isize + rad_x).min(nx as isize - 1) as usize;
            for ny_i in y0..=y1 {
                for nx_i in x0..=x1 {
                    let b = owner_id[ny_i * nx + nx_i];
                    if b != 0 && b != a {
                        let dist =
                            ((nx_i as f32 - ix as f32) * dx).hypot((ny_i as f32 - iy as f32) * dy);
                        if dist < min_wall_mm {
                            let key = if a < b { (a, b) } else { (b, a) };
                            let entry = violations
                                .entry(key)
                                .or_insert((dist, [ix as f32 * dx, iy as f32 * dy]));
                            if dist < entry.0 {
                                *entry = (dist, [ix as f32 * dx, iy as f32 * dy]);
                            }
                        }
                    }
                }
            }
        }
    }

    let names: BTreeMap<u64, &str> = minis.iter().map(|m| (m.id, m.name.as_str())).collect();
    for ((a, b), (gap, loc)) in violations {
        let na = names.get(&a).copied().unwrap_or("unknown");
        let nb = names.get(&b).copied().unwrap_or("unknown");
        report.push(
            CheckKind::VoidsTooClose,
            CheckLevel::Error,
            format!(
                "The pockets of {na} and {nb} leave only {gap:.1} mm of TPU between them, less than the {min_wall_mm:.1} mm set · move them apart on the plate"
            ),
            Some([loc[0], loc[1], 0.0]),
        );
    }
}

/// Whether the block stands at least `min_z` tall everywhere within `radius`
/// of a point.
fn region_is_solid(
    z_surface: &[f32],
    nx: usize,
    ny: usize,
    [dx, dy]: [f32; 2],
    [cx, cy]: [f32; 2],
    radius: f32,
    min_z: f32,
) -> bool {
    let ix0 = (((cx - radius) / dx).floor() as isize).max(0) as usize;
    let ix1 = (((cx + radius) / dx).ceil() as isize).min(nx as isize - 1) as usize;
    let iy0 = (((cy - radius) / dy).floor() as isize).max(0) as usize;
    let iy1 = (((cy + radius) / dy).ceil() as isize).min(ny as isize - 1) as usize;
    for iy in iy0..=iy1 {
        let y = iy as f32 * dy;
        for ix in ix0..=ix1 {
            let x = ix as f32 * dx;
            if (x - cx).hypot(y - cy) <= radius && z_surface[iy * nx + ix] < min_z {
                return false;
            }
        }
    }
    true
}

/// An upright block from the origin to `(sx, sy, sz)`, its upright corners
/// rounded to `radius`.
fn rounded_box_mesh(sx: f32, sy: f32, sz: f32, radius: f32, segs_per_corner: usize) -> Mesh {
    let r = radius.clamp(0.0, sx.min(sy) * 0.49);
    let mut ring: Vec<[f32; 2]> = Vec::new();
    let corners = [
        (sx - r, sy - r, 0.0_f32),
        (r, sy - r, std::f32::consts::FRAC_PI_2),
        (r, r, std::f32::consts::PI),
        (sx - r, r, 3.0 * std::f32::consts::FRAC_PI_2),
    ];
    for &(cx, cy, start_a) in &corners {
        for s in 0..=segs_per_corner {
            let a = start_a + std::f32::consts::FRAC_PI_2 * (s as f32 / segs_per_corner as f32);
            ring.push([cx + r * a.cos(), cy + r * a.sin()]);
        }
    }
    let n = ring.len();
    let mut vertices = Vec::with_capacity(n * 2 + 2);
    for &[x, y] in &ring {
        vertices.push([x, y, 0.0]);
    }
    for &[x, y] in &ring {
        vertices.push([x, y, sz]);
    }
    let bot_center = (n * 2) as u32;
    let top_center = (n * 2 + 1) as u32;
    vertices.push([sx * 0.5, sy * 0.5, 0.0]);
    vertices.push([sx * 0.5, sy * 0.5, sz]);

    let mut indices = Vec::with_capacity(n * 12);
    for i in 0..n {
        let j = (i + 1) % n;
        let b0 = i as u32;
        let b1 = j as u32;
        let t0 = (n + i) as u32;
        let t1 = (n + j) as u32;
        // Side quad (CCW ring -> outward normal).
        indices.extend_from_slice(&[b0, b1, t1, b0, t1, t0]);
        // Bottom cap (-Z) and top cap (+Z).
        indices.extend_from_slice(&[bot_center, b1, b0]);
        indices.extend_from_slice(&[top_center, t0, t1]);
    }
    Mesh { vertices, indices }
}

fn sanitize_filename(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "case".into()
    } else {
        cleaned
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// A plain infantry mini on a 25 mm round base.
    fn infantry_25mm() -> Mesh {
        let mut m = shapes::cylinder(12.5, 3.0); // 25 mm round base
        let mut torso = shapes::cylinder(5.5, 22.0);
        torso.translate([0.0, 0.0, 3.0]);
        m.append(&torso);
        let mut head = shapes::sphere(3.5);
        head.translate([0.0, 0.0, 27.0]);
        m.append(&head);
        m
    }

    /// The same mini holding out a thin sword, 1 mm thick.
    fn sword_mini() -> Mesh {
        let mut m = infantry_25mm();
        let sword = mesh::box_mesh([5.0, -0.5, 16.0], [28.0, 0.5, 17.2]);
        m.append(&sword);
        m
    }

    /// The same mini with thin spread wings, 1.2 mm thick.
    fn winged_mini() -> Mesh {
        let mut m = infantry_25mm();
        let left_wing = mesh::box_mesh([-24.0, -0.6, 12.0], [-5.0, 0.6, 28.0]);
        let right_wing = mesh::box_mesh([5.0, -0.6, 12.0], [24.0, 0.6, 28.0]);
        m.append(&left_wing);
        m.append(&right_wing);
        m
    }

    fn single_mini_layer(name: &str, params: GlobalParams) -> CaseLayer {
        CaseLayer {
            name: "Layer 1".into(),
            params,
            miniatures: vec![MiniatureEntry {
                id: 1,
                name: name.into(),
                source_path: None,
                transform: Transform3D::default(),
                overrides: MiniOverrides::default(),
                paint_zones: Vec::new(),
                custom_notches: Vec::new(),
                detected_base: None,
            }],
        }
    }

    #[test]
    fn t1_infantry_25mm_defaults_watertight() {
        let mini = infantry_25mm();
        let base = detect_base(&mini).expect("should detect 25 mm round base");
        assert_eq!(base.shape, BaseShape::Round);
        assert!((base.size_x_mm - 25.0).abs() <= 0.5);

        let params = GlobalParams {
            mesh_resolution_mm: 0.5,
            ..GlobalParams::default()
        };
        let layer = single_mini_layer("Infantry", params);
        let meshes = BTreeMap::from([(1, mini)]);
        let out = generate_layer(&layer, &meshes, None, None, None, None).unwrap();
        assert!(out.report.can_export(), "errors: {:?}", out.report.issues);
        assert!(out.mesh.health().closed());
        assert!(!out.pockets[0].retention_features.is_empty());
    }

    #[test]
    fn t2_outstretched_sword_no_retention_on_blade() {
        let mini = sword_mini();
        let params = GlobalParams {
            mesh_resolution_mm: 0.5,
            ..GlobalParams::default()
        };
        let layer = single_mini_layer("Swordsman", params);
        let meshes = BTreeMap::from([(1, mini)]);
        let out = generate_layer(&layer, &meshes, None, None, None, None).unwrap();
        assert!(out.report.can_export());
        // No retention feature should sit on the outstretched sword blade (X > 14 mm from center).
        let center_x = out.block_dims_mm[0] * 0.5;
        for f in &out.pockets[0].retention_features {
            assert!(
                f.center_mm[0] < center_x + 14.0,
                "retention placed on thin blade at {:?}",
                f.center_mm
            );
        }
    }

    #[test]
    fn t3_winged_mini_no_retention_on_wings() {
        let mini = winged_mini();
        let params = GlobalParams {
            mesh_resolution_mm: 0.5,
            ..GlobalParams::default()
        };
        let layer = single_mini_layer("Dragon", params);
        let meshes = BTreeMap::from([(1, mini)]);
        let out = generate_layer(&layer, &meshes, None, None, None, None).unwrap();
        assert!(out.report.can_export());
        assert!(out.mesh.health().closed());
    }

    #[test]
    fn t4_conformity_volume_decreases_monotonically() {
        let mini = sword_mini();
        let meshes = BTreeMap::from([(1, mini)]);
        let mut vols = Vec::new();
        for conf in [0.0_f32, 50.0, 100.0] {
            let params = GlobalParams {
                conformity_pct: conf,
                retention_level: RetentionLevel::Off,
                finger_notches: 0,
                mesh_resolution_mm: 0.75,
                ..GlobalParams::default()
            };
            let layer = single_mini_layer("ConformityTest", params);
            let out = generate_layer(&layer, &meshes, None, None, None, None).unwrap();
            vols.push(out.pockets[0].void_volume_mm3);
        }
        assert!(
            vols[0] >= vols[1] && vols[1] >= vols[2],
            "expected monotonic decrease, got {vols:?}"
        );
    }

    #[test]
    fn laid_minis_stay_face_up_however_they_are_packed() {
        // Long and short minis, so packing turns some of them a quarter.
        let tall = {
            let mut m = infantry_25mm();
            for v in &mut m.vertices {
                v[2] *= 1.6;
            }
            m
        };
        let wide = winged_mini();
        let mut layer = single_mini_layer(
            "Tall",
            GlobalParams {
                mesh_resolution_mm: 0.5,
                ..GlobalParams::default()
            },
        );
        let mut meshes = BTreeMap::new();
        for (i, mesh) in [tall.clone(), wide.clone(), tall, wide]
            .into_iter()
            .enumerate()
        {
            let id = i as u64 + 1;
            let mut entry = layer.miniatures[0].clone();
            entry.id = id;
            entry.transform.rotation_deg = lay_flat_face_up(&mesh);
            assert_eq!(entry.transform.rotation_deg, [-90.0, 0.0, 0.0]);
            layer.miniatures.push(entry);
            meshes.insert(id, mesh);
        }
        layer.miniatures.remove(0);
        auto_arrange(&mut layer, &meshes, ArrangeOptions::default()).unwrap();
        for mini in &layer.miniatures {
            let front = mini.transform.matrix().transform_vector3(Vec3::NEG_Y);
            assert!(front.z > 0.999, "{} faces {front:?}", mini.id);
        }
        let out = generate_layer(&layer, &meshes, None, None, None, None).unwrap();
        assert!(out.report.can_export(), "{:?}", out.report.issues);
    }

    #[test]
    fn t5_twelve_minis_auto_arrange_respects_wall() {
        let mut layer = CaseLayer {
            name: "Squad".into(),
            params: GlobalParams {
                mesh_resolution_mm: 0.75,
                ..GlobalParams::default()
            },
            miniatures: Vec::new(),
        };
        let mut meshes = BTreeMap::new();
        for i in 1..=12u64 {
            meshes.insert(i, infantry_25mm());
            layer.miniatures.push(MiniatureEntry {
                id: i,
                name: format!("Trooper {i}"),
                source_path: None,
                transform: Transform3D::default(),
                overrides: MiniOverrides::default(),
                paint_zones: Vec::new(),
                custom_notches: Vec::new(),
                detected_base: None,
            });
        }
        auto_arrange(&mut layer, &meshes, ArrangeOptions::default()).unwrap();
        let collisions = check_footprint_collisions(&layer, &meshes);
        assert!(collisions.is_empty(), "collisions: {collisions:?}");
    }

    #[test]
    fn t6_fixed_block_too_small_blocks_export() {
        let mini = infantry_25mm();
        let params = GlobalParams {
            block_size_mode: BlockSizeMode::Fixed {
                length_mm: 20.0,
                width_mm: 20.0,
                height_mm: 20.0,
            },
            mesh_resolution_mm: 0.75,
            ..GlobalParams::default()
        };
        let layer = single_mini_layer("TooBig", params);
        let meshes = BTreeMap::from([(1, mini)]);
        let out = generate_layer(&layer, &meshes, None, None, None, None).unwrap();
        assert!(!out.report.can_export());
        assert!(
            out.report
                .errors()
                .any(|e| e.kind == CheckKind::FixedBlockTooSmall && e.message.contains("along X"))
        );
    }

    #[test]
    fn t7_open_non_manifold_input_succeeds_with_warning() {
        let mut broken = infantry_25mm();
        // Leave out some triangles, so the mesh has a hole.
        broken
            .indices
            .truncate(broken.indices.len().saturating_sub(30));
        let params = GlobalParams {
            mesh_resolution_mm: 0.75,
            ..GlobalParams::default()
        };
        let layer = single_mini_layer("OpenMesh", params);
        let meshes = BTreeMap::from([(1, broken)]);
        let out = generate_layer(&layer, &meshes, None, None, None, None).unwrap();
        assert!(
            out.report
                .warnings()
                .any(|w| w.kind == CheckKind::InputMeshDamaged)
        );
        assert!(out.mesh.health().closed());
    }

    #[test]
    fn t8_retention_off_has_zero_retention_features() {
        let mini = infantry_25mm();
        let params = GlobalParams {
            retention_level: RetentionLevel::Off,
            mesh_resolution_mm: 0.75,
            ..GlobalParams::default()
        };
        let layer = single_mini_layer("NoRetention", params);
        let meshes = BTreeMap::from([(1, mini)]);
        let out = generate_layer(&layer, &meshes, None, None, None, None).unwrap();
        assert!(out.pockets[0].retention_features.is_empty());
        assert!(out.report.can_export());
    }

    #[test]
    fn t9_never_touch_zone_blocks_retention() {
        let mini = infantry_25mm();
        let mut layer = single_mini_layer(
            "Protected",
            GlobalParams {
                mesh_resolution_mm: 0.75,
                ..GlobalParams::default()
            },
        );
        // Cover entire miniature in a NeverTouch zone.
        layer.miniatures[0].paint_zones.push(PaintZone {
            kind: PaintZoneKind::NeverTouch,
            center_mm: [0.0, 0.0, 15.0],
            radius_mm: 50.0,
        });
        let meshes = BTreeMap::from([(1, mini)]);
        let out = generate_layer(&layer, &meshes, None, None, None, None).unwrap();
        assert!(out.pockets[0].retention_features.is_empty());
        assert!(
            out.report
                .warnings()
                .any(|w| w.kind == CheckKind::NoRobustRetentionRegion)
        );
    }

    #[test]
    fn t10_determinism_save_reload_identical_mesh() {
        let mini = infantry_25mm();
        let layer = single_mini_layer(
            "Determinism",
            GlobalParams {
                mesh_resolution_mm: 0.75,
                ..GlobalParams::default()
            },
        );
        let project = CaseProject {
            layers: vec![layer],
            ..CaseProject::default()
        };
        let json = serde_json::to_string(&project).unwrap();
        let reloaded: CaseProject = serde_json::from_str(&json).unwrap();
        let meshes = BTreeMap::from([(1, mini)]);
        let a = generate_project(&project, &meshes, None, None).unwrap();
        let b = generate_project(&reloaded, &meshes, None, None).unwrap();
        assert_eq!(a[0].mesh.vertices, b[0].mesh.vertices);
        assert_eq!(a[0].mesh.indices, b[0].mesh.indices);
    }

    #[test]
    fn t12_extreme_min_and_max_parameters_never_panic() {
        let mini = infantry_25mm();
        let meshes = BTreeMap::from([(1, mini)]);
        let extremes = [
            GlobalParams {
                side_margin_mm: 1.5,
                front_face_margin_mm: 0.0,
                floor_thickness_mm: 1.2,
                wall_between_voids_mm: 1.2,
                clearance_mm: 0.0,
                conformity_pct: 0.0,
                smoothing_radius_mm: 0.0,
                min_feature_size_mm: 0.8,
                draft_angle_deg: 0.0,
                retention_level: RetentionLevel::Off,
                retention_interference_mm: 0.0,
                fragile_part_threshold_mm: 1.0,
                finger_notches: 0,
                notch_width_mm: 8.0,
                notch_depth_pct: 20.0,
                front_edge_chamfer_mm: 0.0,
                block_corner_radius_mm: 0.0,
                mesh_resolution_mm: 1.0,
                ..GlobalParams::default()
            },
            GlobalParams {
                side_margin_mm: 30.0,
                front_face_margin_mm: 20.0,
                floor_thickness_mm: 20.0,
                wall_between_voids_mm: 20.0,
                clearance_mm: 3.0,
                conformity_pct: 100.0,
                smoothing_radius_mm: 5.0,
                min_feature_size_mm: 3.0,
                draft_angle_deg: 5.0,
                retention_level: RetentionLevel::Firm,
                retention_interference_mm: 2.0,
                fragile_part_threshold_mm: 10.0,
                finger_notches: 4,
                notch_width_mm: 40.0,
                notch_depth_pct: 100.0,
                front_edge_chamfer_mm: 3.0,
                block_corner_radius_mm: 20.0,
                mesh_resolution_mm: 1.0,
                ..GlobalParams::default()
            },
        ];
        for params in extremes {
            let layer = single_mini_layer("Extreme", params);
            let out = generate_layer(&layer, &meshes, None, None, None, None).unwrap();
            assert!(out.mesh.health().closed());
        }
    }

    /// The mini where it sits in the finished case, in the block's
    /// coordinates.
    fn seated(out: &CaseOutput, front_margin: f32, mesh: &Mesh) -> Mesh {
        let [ox, oy] = out.heightfield.origin_xy_mm;
        let (_, hi) = mesh.bounds().unwrap();
        let mut m = mesh.clone();
        m.translate([-ox, -oy, out.block_dims_mm[2] - front_margin - hi[2]]);
        m
    }

    /// How deep the case's TPU goes into the seated mini, at the worst.
    fn squeeze(out: &CaseOutput, front_margin: f32, mesh: &Mesh) -> f32 {
        clearance_heatmap(&out.mesh, &seated(out, front_margin, mesh), 3.0)
            .iter()
            .filter(|g| g.retention_overlap)
            .fold(0.0_f32, |worst, g| worst.max(-g.gap_mm))
    }

    /// A mini lying on its back, so the pocket is its front view.
    fn lying(mut m: Mesh) -> Mesh {
        for v in &mut m.vertices {
            *v = [v[0], -v[2], v[1]];
        }
        m
    }

    #[test]
    fn a_case_saves_as_3mf_and_stl_the_size_it_says() {
        let layer = single_mini_layer(
            "Saved",
            GlobalParams {
                mesh_resolution_mm: 0.6,
                ..GlobalParams::default()
            },
        );
        let meshes = BTreeMap::from([(1, infantry_25mm())]);
        let out = generate_layer(&layer, &meshes, None, None, None, None).unwrap();
        let dir = std::env::temp_dir().join(format!("amber-case-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for ext in ["3mf", "stl"] {
            let path = dir.join(format!("case.{ext}"));
            export_case_mesh(&out, "Case", &path).unwrap();
            let (lo, hi) = mesh::load_mesh(&path).unwrap().bounds().unwrap();
            for k in 0..3 {
                assert!(
                    (hi[k] - lo[k] - out.block_dims_mm[k]).abs() < 0.1,
                    "{ext} axis {k}"
                );
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_seated_mini_is_never_squeezed_whatever_the_settings() {
        for (name, mini) in [
            ("infantry", infantry_25mm()),
            ("sword", sword_mini()),
            ("wings", winged_mini()),
            ("lying sword", lying(sword_mini())),
        ] {
            for conformity in [0.0_f32, 60.0, 100.0] {
                for fit in [BaseFit::Snug, BaseFit::Loose] {
                    let params = GlobalParams {
                        conformity_pct: conformity,
                        base_fit: fit,
                        mesh_resolution_mm: 0.4,
                        ..GlobalParams::default()
                    };
                    let layer = single_mini_layer(name, params.clone());
                    let meshes = BTreeMap::from([(1, mini.clone())]);
                    let out = generate_layer(&layer, &meshes, None, None, None, None).unwrap();
                    let worst = squeeze(&out, params.front_face_margin_mm, &mini);
                    assert!(
                        worst < 0.02,
                        "{name} at {conformity}% conformity, {fit:?}: squeezed {worst:.3} mm"
                    );
                }
            }
        }
    }

    #[test]
    fn a_pocket_without_bumps_lets_the_mini_straight_out() {
        for mini in [sword_mini(), lying(winged_mini())] {
            let params = GlobalParams {
                retention_level: RetentionLevel::Off,
                mesh_resolution_mm: 0.4,
                ..GlobalParams::default()
            };
            let layer = single_mini_layer("Free", params.clone());
            let meshes = BTreeMap::from([(1, mini.clone())]);
            let out = generate_layer(&layer, &meshes, None, None, None, None).unwrap();
            let path = insertion_check(
                &out.mesh,
                &seated(&out, params.front_face_margin_mm, &mini),
                40,
                0.6,
            );
            let worst = path
                .iter()
                .fold(0.0_f32, |w, s| w.max(s.max_penetration_mm));
            assert!(worst < 0.02, "caught {worst:.3} mm on the way out");
        }
    }

    #[test]
    fn bumps_hold_the_mini_by_the_interference_and_no_more() {
        let mini = infantry_25mm();
        let params = GlobalParams {
            retention_interference_mm: 0.6,
            ..GlobalParams::default()
        };
        let layer = single_mini_layer("Held", params.clone());
        let meshes = BTreeMap::from([(1, mini.clone())]);
        let out = generate_layer(&layer, &meshes, None, None, None, None).unwrap();
        let bumps = &out.pockets[0].retention_features;
        assert!(bumps.len() >= 2, "{} bumps", bumps.len());
        // Opposite sides: no two of them point the same way.
        for (i, a) in bumps.iter().enumerate() {
            for b in &bumps[i + 1..] {
                let apart =
                    (a.center_mm[0] - b.center_mm[0]).hypot(a.center_mm[1] - b.center_mm[1]);
                assert!(apart > BUMP_SPACING_MM, "{apart:.1} mm apart");
            }
        }
        let path = insertion_check(
            &out.mesh,
            &seated(&out, params.front_face_margin_mm, &mini),
            160,
            0.6,
        );
        let worst = path
            .iter()
            .fold(0.0_f32, |w, s| w.max(s.max_penetration_mm));
        assert!(
            (0.05..0.6 + 0.3).contains(&worst),
            "deepest contact on the way out {worst:.3} mm"
        );
        assert!(
            path[0].max_penetration_mm < 0.02,
            "at rest {:.3} mm",
            path[0].max_penetration_mm
        );
    }

    #[test]
    fn a_bump_ramps_gently_in_and_more_steeply_out() {
        let reach = 1.1;
        let bump = retention_bump(Vec2::new(10.0, 5.0), Vec2::X, 4.0, reach);
        assert!(bump.health().closed());
        assert!(bump.signed_volume_mm3() > 0.0);
        let near = |x: f32| -> Vec<f32> {
            let mut z: Vec<f32> = bump
                .vertices
                .iter()
                .filter(|v| (v[0] - x).abs() < 1e-3)
                .map(|v| v[2])
                .collect();
            z.sort_by(f32::total_cmp);
            z.dedup();
            z
        };
        let tip = near(10.0 + reach);
        let wall = near(10.0);
        let out_deg = (reach / (tip[0] - wall[0])).atan().to_degrees();
        let in_deg = (reach / (wall[1] - tip[1])).atan().to_degrees();
        assert!(
            (out_deg - BUMP_OUT_DEG).abs() < 0.5,
            "underside {out_deg:.1}°"
        );
        assert!((in_deg - BUMP_IN_DEG).abs() < 0.5, "top face {in_deg:.1}°");
    }

    #[test]
    fn no_tpu_is_left_thinner_than_the_smallest_feature() {
        let mut layer = single_mini_layer(
            "Pair",
            GlobalParams {
                mesh_resolution_mm: 0.3,
                conformity_pct: 100.0,
                ..GlobalParams::default()
            },
        );
        let mut second = layer.miniatures[0].clone();
        second.id = 2;
        second.transform.position_mm = [27.5, 0.0, 0.0];
        layer.miniatures.push(second);
        let meshes = BTreeMap::from([(1, lying(sword_mini())), (2, lying(winged_mini()))]);
        let out = generate_layer(&layer, &meshes, None, None, None, None).unwrap();
        let hf = &out.heightfield;
        let dx = hf.block_dims_mm[0] / (hf.nx - 1) as f32;
        let rad = (0.5 * layer.params.min_feature_size_mm / dx).round() as usize;
        assert!(rad > 0);
        let opened = open_heights(&hf.z_surface, hf.nx, hf.ny, rad, hf.block_dims_mm[2]);
        let thin = hf
            .z_surface
            .iter()
            .zip(&opened)
            .filter(|(z, o)| **z - **o > 0.2)
            .count();
        assert_eq!(thin, 0, "{thin} cells of thin TPU");
    }

    #[test]
    fn chamfers_round_the_block_and_keep_it_closed() {
        let mini = infantry_25mm();
        let plain = GlobalParams {
            mesh_resolution_mm: 0.4,
            ..GlobalParams::default()
        };
        let chamfered = GlobalParams {
            block_top_chamfer_mm: 1.5,
            block_edge_chamfer_mm: 1.0,
            ..plain.clone()
        };
        let meshes = BTreeMap::from([(1, mini)]);
        let make = |params: &GlobalParams| {
            generate_layer(
                &single_mini_layer("Edges", params.clone()),
                &meshes,
                None,
                None,
                None,
                None,
            )
            .unwrap()
        };
        let (a, b) = (make(&plain), make(&chamfered));
        for out in [&a, &b] {
            assert!(out.mesh.health().closed() && out.mesh.signed_volume_mm3() > 0.0);
            let (lo, hi) = out.mesh.bounds().unwrap();
            for k in 0..3 {
                assert!(
                    (hi[k] - lo[k] - out.block_dims_mm[k]).abs() < 0.05,
                    "{:?} vs {:?}",
                    (lo, hi),
                    out.block_dims_mm
                );
            }
        }
        // The chamfers take a strip off all round, top and bottom.
        let taken = a.mesh.volume_mm3() - b.mesh.volume_mm3();
        let round = 2.0 * (a.block_dims_mm[0] + a.block_dims_mm[1]);
        let expected = round * (1.5 * 1.5 + 1.0 * 1.0) * 0.5;
        assert!(
            (taken - expected).abs() < 0.2 * expected,
            "took {taken:.0} mm³, expected about {expected:.0}"
        );
    }

    #[test]
    fn opening_takes_away_thin_walls_and_keeps_wide_ones() {
        // A plateau with a wall one cell wide and one five cells wide.
        let (nx, ny) = (30, 12);
        let mut h = vec![1.0_f32; nx * ny];
        for y in 0..ny {
            h[y * nx + 8] = 10.0;
            for x in 15..20 {
                h[y * nx + x] = 10.0;
            }
        }
        let opened = open_heights(&h, nx, ny, 2, 10.0);
        // Past the edge counts as solid, so a wall meeting the edge is kept
        // for a couple of rows there: the block's sides are the side
        // margin's business.
        for y in 2..ny - 2 {
            assert_eq!(opened[y * nx + 8], 1.0, "thin wall at row {y}");
        }
        for y in 0..ny {
            for x in 15..20 {
                assert_eq!(opened[y * nx + x], 10.0, "wide wall at {x},{y}");
            }
        }
        assert!(opened.iter().zip(&h).all(|(o, z)| o <= z));
    }

    #[test]
    fn the_sliding_window_matches_a_plain_search() {
        let (nx, ny) = (23, 17);
        let src: Vec<f32> = (0..nx * ny)
            .map(|i| ((i as f32 * 12.9898).sin() * 43758.547).fract() * 10.0)
            .collect();
        for rad in 1..6 {
            for high in [false, true] {
                let fast = round_filter(&src, nx, ny, rad, 99.0, high);
                for y in 0..ny {
                    for x in 0..nx {
                        let mut best = src[y * nx + x];
                        for oy in -(rad as isize)..=rad as isize {
                            for ox in -(rad as isize)..=rad as isize {
                                if ox * ox + oy * oy > (rad * rad) as isize {
                                    continue;
                                }
                                let (sx, sy) = (x as isize + ox, y as isize + oy);
                                let v =
                                    if sx < 0 || sy < 0 || sx >= nx as isize || sy >= ny as isize {
                                        99.0
                                    } else {
                                        src[sy as usize * nx + sx as usize]
                                    };
                                best = if high { best.max(v) } else { best.min(v) };
                            }
                        }
                        assert_eq!(fast[y * nx + x], best, "rad {rad} high {high} at {x},{y}");
                    }
                }
            }
        }
    }
}
