//! The plate: models, supports, drain holes, and the edits the prepare view applies.

use crate::bvh::Bvh;

mod holes;
mod modeling;
#[cfg(test)]
mod support_report;
use crate::label::{self, Label};
use crate::mesh::{BooleanOp, Mesh, face_normal, load_meshes};
use crate::paint::{self, Paint};
pub use crate::slice::InfillPattern;
use crate::slice::{Drain, Hollow, Solid};
use crate::supports::{self, RaftKind, Support, SupportKind, SupportStyle, TipSize};
use crate::texture::{self, Texture};
use anyhow::Result;
use glam::{EulerRot, Mat3, Mat4, Quat, Vec3};
pub use holes::Drained;
pub use modeling::{AssemblyShapes, CutKeep};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

static MESH_REV: AtomicU64 = AtomicU64::new(1);

/// A revision number no other mesh has had, so caches keyed on it can
/// never mistake one mesh for another, even across undo.
pub fn next_mesh_rev() -> u64 {
    MESH_REV.fetch_add(1, Ordering::Relaxed)
}

/// Faces whose normal points up more than this are tops: a tip from below
/// cannot reach them.
pub const UP_FACING: f32 = 0.35;

/// A face with another surface this close beneath it is inside the model
/// (two bodies of one file touching) or in a slot no tip fits into.
const BURIED_GAP_MM: f32 = 0.1;

/// What happened when a tip was placed by hand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddTip {
    Added(u64),
    /// The surface there faces up.
    FacesUp,
    /// No model surface near the point.
    Missed,
}

#[derive(Clone)]
struct Shape {
    key: u64,
    mesh: Arc<Mesh>,
    bvh: Arc<Bvh>,
    topo: Option<Arc<supports::detect::Topology>>,
}

/// A model's support forest, routed and meshed.
pub struct Routed {
    pub key: u64,
    /// The tips and settings, without the model's place on the plate.
    pub tips_key: u64,
    /// Model to plate when this forest was routed. A live drag moves the
    /// old forest by `now * matrix⁻¹` instead of routing it every frame.
    pub matrix: Mat4,
    pub forest: supports::Forest,
    pub parts: supports::SupportParts,
    pub raft: Option<Mesh>,
}

/// Slicing one model alone to find its islands, with everything it needs.
struct IslandsWork {
    key: u64,
    solids: Vec<Solid>,
    machine: crate::printer::Machine,
    settings: crate::printer::PrintSettings,
    /// Set to give up: the islands are no longer wanted.
    stop: Arc<std::sync::atomic::AtomicBool>,
}

impl IslandsWork {
    fn run(self) -> Option<(u64, Arc<Vec<crate::slice::Island>>)> {
        let found = crate::slice::islands_only(crate::slice::Request {
            solids: &self.solids,
            drains: &[],
            machine: self.machine,
            settings: &self.settings,
            cancel: Some(self.stop),
            progress: None,
        })
        .ok()?;
        Some((self.key, Arc::new(found)))
    }
}

/// Cached automatic layer for one model: never recomputed when only manual
/// supports change.
struct AutoRouted {
    key: u64,
    forest: supports::Forest,
    pillars: Vec<supports::PillarInfo>,
    parts: supports::SupportParts,
    fin_mesh: Mesh,
    fin_bed: Vec<(f32, f32)>,
}

/// Cached routed piece for one manual support.
struct ManualPiece {
    forest: supports::Forest,
    parts: supports::SupportParts,
}

/// Full output of a route pass, carrying the reusable auto and manual pieces.
struct RouteOutput {
    routed: Arc<Routed>,
    auto: Arc<AutoRouted>,
    manual: Vec<(u64, u64, Arc<ManualPiece>)>,
    manual_groups: Vec<(u64, u64, Arc<ManualPiece>)>,
}

/// Everything routing one model's forest needs.
struct RouteWork {
    key: u64,
    tips_key: u64,
    auto_key: u64,
    matrix: Mat4,
    auto_tips: Vec<supports::TipIn>,
    manual_tips: Vec<(u64, supports::ManualTipIn)>,
    manual_groups: Vec<(u64, u64, Vec<supports::TipIn>)>,
    /// Fins drawn by hand: each point's place along its fin, and the point.
    fins: Vec<(u64, u64, Vec<(u32, supports::TipIn)>)>,
    cached_auto: Option<Arc<AutoRouted>>,
    cached_manual: HashMap<u64, (u64, Arc<ManualPiece>)>,
    cached_groups: HashMap<u64, (u64, Arc<ManualPiece>)>,
    bvh: Arc<Bvh>,
    profile: ModelSupport,
    /// The model's edges, when it has edge fins.
    topo: Option<Arc<supports::detect::Topology>>,
}

impl RouteWork {
    fn run(self) -> RouteOutput {
        let profile = self.profile;
        let style = profile.style.sanitized();
        let params = route_params(&profile);

        let auto = if let Some(cached) = self.cached_auto {
            cached
        } else {
            let (forest, pillars) =
                supports::route::route_with_pillars(&self.auto_tips, &self.bvh, &params);
            let parts = forest.parts(&style);
            let (fin_mesh, fin_bed) = if let Some(topo) = &self.topo {
                let (m, bed) = supports::detect::build_edge_fins(
                    topo,
                    &self.bvh,
                    &style,
                    &profile.edge_fin,
                    profile.platform_only,
                    0.0,
                );
                (m, bed.into_iter().map(|p| (p.x, p.y)).collect())
            } else {
                (Mesh::empty(), Vec::new())
            };
            Arc::new(AutoRouted {
                key: self.auto_key,
                forest,
                pillars,
                parts,
                fin_mesh,
                fin_bed,
            })
        };

        let mut forest = auto.forest.clone();
        let mut parts = auto.parts.clone();
        let mut groups_out = Vec::with_capacity(self.manual_groups.len());
        for (gid, gkey, gtips) in &self.manual_groups {
            let piece = if let Some((ckey, cached)) = self.cached_groups.get(gid)
                && *ckey == *gkey
            {
                Arc::clone(cached)
            } else {
                let gf =
                    supports::route::route_manual_group(gtips, &auto.pillars, &self.bvh, &params);
                let gp = gf.parts(&style);
                Arc::new(ManualPiece {
                    forest: gf,
                    parts: gp,
                })
            };
            forest.append(&piece.forest);
            parts.append(&piece.parts);
            groups_out.push((*gid, *gkey, piece));
        }
        for (gid, gkey, points) in &self.fins {
            let piece = if let Some((ckey, cached)) = self.cached_groups.get(gid)
                && *ckey == *gkey
            {
                Arc::clone(cached)
            } else {
                let line: Vec<supports::fin::Point> = points
                    .iter()
                    .map(|&(place, tip)| supports::fin::Point {
                        place,
                        pos: tip.pos,
                        normal: tip.normal,
                    })
                    .collect();
                let made = supports::fin::build(
                    &line,
                    &self.bvh,
                    &profile.edge_fin,
                    profile.platform_only,
                    0.0,
                );
                // A point with no neighbour left holds as an ordinary tip.
                let alone: Vec<supports::TipIn> = made.alone.iter().map(|&i| points[i].1).collect();
                let mut ff =
                    supports::route::route_manual_group(&alone, &auto.pillars, &self.bvh, &params);
                let mut fp = ff.parts(&style);
                fp.trunks.append(&made.mesh);
                ff.bed_points.extend(made.bed.iter().map(|p| (p.x, p.y)));
                ff.failed
                    .extend(made.failed.iter().map(|&i| points[i].1.id));
                Arc::new(ManualPiece {
                    forest: ff,
                    parts: fp,
                })
            };
            forest.append(&piece.forest);
            parts.append(&piece.parts);
            groups_out.push((*gid, *gkey, piece));
        }
        let mut manual_out = Vec::with_capacity(self.manual_tips.len());
        for (mkey, input) in &self.manual_tips {
            let piece = if let Some((ckey, cached)) = self.cached_manual.get(&input.tip.id)
                && *ckey == *mkey
            {
                Arc::clone(cached)
            } else {
                let mf =
                    supports::route::route_manual_one(input, &auto.pillars, &self.bvh, &params);
                let mp = mf.parts(&style);
                Arc::new(ManualPiece {
                    forest: mf,
                    parts: mp,
                })
            };
            forest.append(&piece.forest);
            parts.append(&piece.parts);
            manual_out.push((input.tip.id, *mkey, piece));
        }

        if !auto.fin_mesh.indices.is_empty() {
            parts.trunks.append(&auto.fin_mesh);
            forest.bed_points.extend_from_slice(&auto.fin_bed);
        }

        let raft = if profile.raft && !forest.bed_points.is_empty() {
            let foot = if style.foot_diam_mm > 0.05 {
                style.foot_diam_mm
            } else {
                style.trunk_mm * 2.1
            };
            supports::raft(
                profile.raft_kind,
                &forest.bed_points,
                foot,
                profile.raft_mm,
                profile.raft_margin,
                profile.raft_angle,
            )
        } else {
            None
        };
        let routed = Arc::new(Routed {
            key: self.key,
            tips_key: self.tips_key,
            matrix: self.matrix,
            forest,
            parts,
            raft,
        });
        RouteOutput {
            routed,
            auto,
            manual: manual_out,
            manual_groups: groups_out,
        }
    }
}

/// What a pass of automatic supports may do to a model first, as
/// Auto-Prepare does.
#[derive(Clone, Copy, Debug, Default)]
pub struct Prepare {
    /// Mend a mesh with holes or tangled edges.
    pub repair: bool,
    /// Turn it the way that needs the fewest supports.
    pub orient: bool,
    /// Stand its supports on a raft.
    pub raft: bool,
}

/// Automatic supports for some models, worked out away from the window:
/// a copy of the models and all a pass needs. A huge sculpt takes a while,
/// and the window keeps answering meanwhile. Made by
/// [`Document::support_job`].
pub struct SupportJob {
    doc: Document,
    ids: Vec<u64>,
    keep_auto: bool,
    prepare: Prepare,
    changed: u64,
}

/// What a [`SupportJob`] made, for [`Document::take_supports`].
pub struct SupportsMade {
    doc: Document,
    /// Tips placed, models mended and models turned.
    pub added: usize,
    pub mended: usize,
    pub turned: usize,
    changed: u64,
}

impl SupportJob {
    /// The pass itself: any steps of Auto-Prepare, then supports, then the
    /// routes, so the plate need not route them again.
    pub fn run(mut self) -> SupportsMade {
        let (mut added, mut mended, mut turned) = (0, 0, 0);
        for &id in &self.ids {
            let Some(rev) = self.doc.object(id).map(|o| o.mesh_rev) else {
                continue;
            };
            self.doc.selection = Selection::Object(id);
            if self.prepare.repair {
                let needs = self.doc.object(id).is_some_and(|o| {
                    let h = o.mesh.health();
                    h.open_edges > 0 || h.nonmanifold_edges > 0
                });
                if needs {
                    self.doc.repair(id);
                }
            }
            if self.prepare.orient && self.doc.auto_orient(id).is_some_and(|found| found.turned) {
                turned += 1;
            }
            if self.prepare.raft
                && let Some(obj) = self.doc.object_mut(id)
            {
                obj.support.raft = true;
            }
            added += self.doc.grow_supports(self.keep_auto);
            if self.doc.object(id).is_some_and(|o| o.mesh_rev != rev) {
                mended += 1;
            }
        }
        let _ = self.doc.routed_forests();
        SupportsMade {
            doc: self.doc,
            added,
            mended,
            turned,
            changed: self.changed,
        }
    }
}

/// Counts for the support panel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SupportStats {
    pub tips: usize,
    pub manual: usize,
    /// Fins drawn by hand. Their points are not counted as tips.
    pub fins: usize,
    /// Tips with no way down to the plate. They print nothing.
    pub failed: usize,
    /// Tips whose trunk stands on the model.
    pub on_model: usize,
    /// Trunks the tips share, and the most tips on one of them.
    pub trunks: usize,
    pub fullest: usize,
}

impl SupportStats {
    /// "30 tips · 1 drawn fin", leaving out what there is none of.
    pub fn words(&self) -> String {
        let mut words = Vec::new();
        if self.tips > 0 || self.fins == 0 {
            words.push(crate::cli::plural(self.tips, "tip", "tips"));
        }
        if self.fins > 0 {
            words.push(crate::cli::plural(self.fins, "drawn fin", "drawn fins"));
        }
        words.join(" · ")
    }
}

/// Where a texture made away from the window lands: empty until done.
type TextureJob = Arc<std::sync::Mutex<Option<Option<Arc<texture::Textured>>>>>;

/// Where a forest routed away from the window lands: empty until done.
type RouteJob = Arc<std::sync::Mutex<Option<RouteOutput>>>;

/// Forests with at most this many tips are routed on the window's own
/// thread: they take less than a frame. Bigger ones go to another thread.
const QUICK_TIPS: usize = 32;

#[derive(Default)]
struct Caches {
    shapes: HashMap<u64, Shape>,
    routes: HashMap<u64, Arc<Routed>>,
    auto_routes: HashMap<u64, Arc<AutoRouted>>,
    manual_routes: HashMap<u64, (u64, Arc<ManualPiece>)>,
    manual_group_routes: HashMap<(u64, u64), (u64, Arc<ManualPiece>)>,
    /// Forests being routed away from the window for the view, one a
    /// model: the key each is for, and where it lands when done.
    routing: HashMap<u64, (u64, RouteJob)>,
    /// Counts forests arriving from those, so the view draws them.
    routes_in: u64,
    /// Where each model wants tips, keyed by [`Document::spots_key`]:
    /// finding them on a big model takes seconds.
    spots: HashMap<u64, (u64, Arc<Vec<supports::detect::Spot>>)>,
    /// Whether each object's mesh is closed, keyed by `mesh_rev`.
    closed: HashMap<u64, (u64, bool)>,
    /// Each model with its painted texture pressed in, keyed by
    /// [`texture_stamp`].
    textured: HashMap<u64, (u64, Option<Arc<texture::Textured>>)>,
    /// Plate-space picking BVHs for textured models, keyed by [`pick_key`].
    pick_bvhs: HashMap<u64, (u64, Arc<Bvh>)>,
    /// Textures being pressed in away from the window for the view, one a
    /// model: the stamp each is for, and where it lands when done.
    texturing: HashMap<u64, (u64, TextureJob)>,
    /// Counts textures arriving from those, so the view draws them.
    textures_in: u64,
    /// Face neighbours for smart fill, keyed by `mesh_rev`.
    links: HashMap<u64, (u64, Arc<paint::Links>)>,
    /// Each model's exact box on the plate, keyed by [`placed_key`].
    placed: HashMap<u64, (PlacedKey, Vec3, Vec3)>,
    /// Each model's unscaled volume in mm³, keyed by `mesh_rev`.
    volumes: HashMap<u64, (u64, f32)>,
    /// Meshes, by `mesh_rev`, found sound or made by Repair: mending them
    /// for supports again would change nothing.
    mended: HashSet<u64>,
    /// The islands a slice of each model alone finds, keyed by the model
    /// as it stands and the printer and layers.
    islands: HashMap<u64, (u64, Arc<Vec<crate::slice::Island>>)>,
}

/// The mesh and the placement a model's box on the plate depends on.
type PlacedKey = (u64, [u32; 9]);

fn placed_key(obj: &Object) -> PlacedKey {
    let (p, r, s) = (obj.position, obj.rotation_deg, obj.scale);
    (
        obj.mesh_rev,
        [p.x, p.y, p.z, r.x, r.y, r.z, s.x, s.y, s.z].map(f32::to_bits),
    )
}

/// Everything the textured mesh depends on.
pub fn texture_stamp(obj: &Object) -> u64 {
    let mut h = supports::Fnv::new();
    h.u64(obj.mesh_rev);
    h.u64(obj.paint_rev);
    h.u64(obj.texture.key());
    h.vec3(obj.scale);
    h.finish()
}

fn pick_key(obj: &Object) -> u64 {
    let mut h = supports::Fnv::new();
    h.u64(shape_key(obj));
    h.u64(texture_stamp(obj));
    h.finish()
}

fn shape_key(obj: &Object) -> u64 {
    let mut h = supports::Fnv::new();
    h.u64(obj.id);
    h.u64(obj.mesh_rev);
    h.vec3(obj.position);
    h.vec3(obj.rotation_deg);
    h.vec3(obj.scale);
    h.finish()
}

/// Model coordinates to plate coordinates, for a point and a normal.
pub fn to_world(mat: Mat4, p: Vec3, n: Vec3) -> (Vec3, Vec3) {
    let normal_mat = Mat3::from_mat4(mat).inverse().transpose();
    (
        mat.transform_point3(p),
        (normal_mat * n).normalize_or(-Vec3::Z),
    )
}

/// Plate coordinates to model coordinates, for a point and a normal.
/// How a model's tips are routed: its support style, and the plate or the
/// raft top its pillars stand on.
fn route_params(profile: &ModelSupport) -> supports::RouteParams {
    let bed_z = if profile.raft {
        profile.raft_mm.clamp(0.2, 5.0) - 0.1
    } else {
        0.0
    };
    supports::RouteParams {
        style: profile.style.sanitized(),
        bed_z,
        platform_only: profile.platform_only,
        braces: profile.braces_on,
        brace_dist: profile.brace_dist,
        brace_angle: profile.brace_angle,
    }
}

pub fn to_local(mat: Mat4, p: Vec3, n: Vec3) -> (Vec3, Vec3) {
    let inv = mat.inverse();
    (
        inv.transform_point3(p),
        (Mat3::from_mat4(mat).transpose() * n).normalize_or(-Vec3::Z),
    )
}

/// Points spread over a triangle about `step` apart: the middles of the
/// pieces it splits into.
fn sample_triangle(tri: [Vec3; 3], step: f32, depth: u8, out: &mut impl FnMut(Vec3)) {
    let [a, b, c] = tri;
    let longest = (a - b)
        .length_squared()
        .max((b - c).length_squared())
        .max((c - a).length_squared());
    if longest <= step * step || depth >= 14 {
        out((a + b + c) / 3.0);
        return;
    }
    let (ab, bc, ca) = ((a + b) * 0.5, (b + c) * 0.5, (c + a) * 0.5);
    for child in [[a, ab, ca], [ab, b, bc], [ca, bc, c], [ab, bc, ca]] {
        sample_triangle(child, step, depth + 1, out);
    }
}

/// Support and raft settings that belong to one model. Changing them does
/// not reshape the supports on any other model.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelSupport {
    pub preset: usize,
    pub style: SupportStyle,
    pub platform_only: bool,
    pub lift_mm: f32,
    pub raft: bool,
    /// Older projects had only skates.
    #[serde(default)]
    pub raft_kind: RaftKind,
    pub raft_mm: f32,
    pub raft_margin: f32,
    pub raft_angle: f32,
    pub braces_on: bool,
    pub brace_dist: f32,
    pub brace_angle: f32,
    /// Continuous thin-fin edge support along sharp downward edges.
    #[serde(default)]
    pub edge_fin: supports::EdgeFin,
}

impl Default for ModelSupport {
    fn default() -> Self {
        Document::new().profile()
    }
}

/// A part adds resin. A negative volume cuts it back out of the other parts
/// in the same assembly, at the printer's own pixel size.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum VolumeKind {
    #[default]
    Part,
    Negative,
}

#[derive(Clone, Debug)]
pub struct Object {
    pub id: u64,
    pub name: String,
    /// Shared with copies and undo steps until one of them changes it.
    pub mesh: Arc<Mesh>,
    pub position: Vec3,
    pub rotation_deg: Vec3,
    pub scale: Vec3,
    /// Other parts that share this id print as one model. Zero means this
    /// object is its own assembly.
    pub assembly: u64,
    pub kind: VolumeKind,
    pub hollow: bool,
    pub wall_mm: f32,
    pub bottom_cap_mm: f32,
    pub top_cap_mm: f32,
    /// Rods left inside the hollow, their grid step and width.
    pub infill: InfillPattern,
    pub infill_spacing_mm: f32,
    pub infill_thickness_mm: f32,
    pub support: ModelSupport,
    /// Bumped when the mesh data itself changes, so the plate view can keep
    /// the vertex buffer and only resend it then.
    pub mesh_rev: u64,
    /// Local-space bounding box, cached so a move does not scan the sculpt.
    pub bounds_min: [f32; 3],
    pub bounds_max: [f32; 3],
    /// Lettering: this object is text, built from these settings. On a
    /// host it takes the host's place and its mesh is in the host's frame.
    pub label: Option<Box<Label>>,
    /// Support and texture paint on the surface, laid on `mesh`. Shared
    /// with undo copies until it changes.
    pub paint: Option<Arc<Paint>>,
    /// Bumped whenever the paint changes, for the view and the texture.
    pub paint_rev: u64,
    /// How the painted texture looks.
    pub texture: Texture,
    /// Its own normal exposure in seconds, for an exposure test or a model
    /// that wants more or less light than the rest of the plate. `None`
    /// cures it for the plate's time.
    pub exposure_s: Option<f32>,
}

impl Object {
    /// The assembly this part belongs to. A zero assembly is its own id.
    pub fn assembly_id(&self) -> u64 {
        if self.assembly == 0 {
            self.id
        } else {
            self.assembly
        }
    }

    /// The model this text sits on, if it is text on a model.
    pub fn label_host(&self) -> Option<u64> {
        self.label.as_ref().map(|l| l.host).filter(|&h| h != 0)
    }

    /// Paint that belongs to this mesh and carries any of the bits `mask`.
    pub fn painted(&self, mask: u8) -> Option<&Paint> {
        self.paint
            .as_deref()
            .filter(|p| p.fits(&self.mesh) && p.has(mask))
    }

    /// The mesh changed under the paint: it no longer lines up.
    pub fn drop_paint(&mut self) {
        if self.paint.take().is_some() {
            self.paint_rev = next_mesh_rev();
        }
    }
}

/// One model of the plate, ready to bake into a mesh.
pub struct PlateModel {
    pub name: String,
    pub parts: Vec<Mesh>,
    pub cuts: Vec<Mesh>,
    pub hollow: bool,
}

pub struct PlatePieces {
    pub models: Vec<PlateModel>,
    pub supports: Mesh,
}

/// Each model's parts joined and its engraving cut, then the supports.
pub fn bake_plate(pieces: PlatePieces) -> (Vec<(String, Mesh)>, Vec<String>) {
    let mut parts = Vec::new();
    let mut notes = Vec::new();
    for model in pieces.models {
        let mut mesh = Mesh::empty();
        for part in &model.parts {
            mesh.append(part);
        }
        if mesh.triangle_count() == 0 {
            continue;
        }
        if !model.cuts.is_empty() {
            match crate::csg::combine(&model.parts, &model.cuts, None) {
                Ok(baked) => mesh = baked,
                Err(_) => notes.push(format!(
                    "{}: engraving could not be cut into the mesh · left out",
                    model.name
                )),
            }
        }
        if model.hollow {
            notes.push(format!(
                "{}: exported solid · hollowing happens at slicing",
                model.name
            ));
        }
        parts.push((model.name, mesh));
    }
    if pieces.supports.triangle_count() > 0 {
        parts.push(("Supports".to_string(), pieces.supports));
    }
    (parts, notes)
}

/// Grid step of the rods left in a hollow, and their width: a step a
/// little over a centimetre holds up a cap without much resin.
pub const DEFAULT_INFILL_SPACING_MM: f32 = 8.0;
pub const DEFAULT_INFILL_THICKNESS_MM: f32 = 1.2;

fn default_hole_extend() -> f32 {
    0.8
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct DrainHole {
    pub id: u64,
    /// The model the hole is in. Its mouth and axis are then in that
    /// model's own coordinates, so the hole moves, turns and lifts with
    /// it; without one they are plate coordinates (plates saved before
    /// 0.3).
    #[serde(default)]
    pub object_id: Option<u64>,
    pub origin: Vec3,
    pub axis: Vec3,
    /// Radius at the mouth (D1 / 2).
    pub radius_mm: f32,
    /// How far the hole runs into the model (L2).
    pub depth_mm: f32,
    /// Radius at the inner end (D2 / 2). Zero matches the mouth.
    #[serde(default)]
    pub inner_radius_mm: f32,
    /// How far the mouth stands out past the surface (L1).
    #[serde(default = "default_hole_extend")]
    pub extend_mm: f32,
}

impl DrainHole {
    pub fn inner_radius(self) -> f32 {
        if self.inner_radius_mm > 0.05 {
            self.inner_radius_mm
        } else {
            self.radius_mm
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Selection {
    None,
    Object(u64),
    Support(u64),
    Drain(u64),
}

enum Undo {
    Xform {
        id: u64,
        position: Vec3,
        rotation_deg: Vec3,
        scale: Vec3,
    },
    Supports {
        list: Vec<Support>,
        /// Positions from before a support pass lifted these models.
        lifted: Vec<(u64, Vec3)>,
        /// Edge-fin settings from before a support pass or clear changed them.
        fins: Vec<(u64, supports::EdgeFin)>,
    },
    Drains(Vec<DrainHole>),
    Deleted {
        object: Box<Object>,
        supports: Vec<Support>,
        drains: Vec<DrainHole>,
    },
    Added {
        id: u64,
        drains: Vec<u64>,
    },
    /// One model as it was, such as text before an edit.
    Object(Box<Object>),
    /// A model's paint and texture before a stroke or a texture change.
    Paint {
        id: u64,
        paint: Option<Arc<Paint>>,
        texture: Texture,
    },
    /// Where several models stood, turned and scaled, as one step: a
    /// layout moves them all at once.
    Placed(Vec<(u64, [Vec3; 3])>),
    /// The own exposure of each part of a model before it changed.
    Times(Vec<(u64, Option<f32>)>),
    /// A split, an assemble, a boolean, or a RERF layout. The whole plate
    /// goes back, because those edits add and remove several models at once.
    Plate {
        objects: Vec<Object>,
        supports: Vec<Support>,
        drains: Vec<DrainHole>,
        selection: Selection,
    },
    /// One half of a move between plates. The other plate's half carries
    /// the same link, so undoing one can undo both.
    Linked(u64, Box<Undo>),
}

/// How many edits can be taken back.
const UNDO_STEPS: usize = 100;

/// Several edits on their way to being one undo step.
pub struct Step {
    before: Undo,
    /// The step this one is part of, and whether that has an edit yet.
    outer: Option<bool>,
}

/// Where a new document's change counts start: far from every other
/// document's, so a view or cache keyed on them never takes one plate of a
/// project for another.
fn fresh_count() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1 << 32, Ordering::Relaxed)
}

/// Models lifted from a plate: every part and text of each, their tips,
/// and their holes, to put on another plate or paste.
#[derive(Clone, Default)]
pub struct Carried {
    objects: Vec<Object>,
    supports: Vec<Support>,
    drains: Vec<DrainHole>,
}

impl Carried {
    /// How many models: a model with parts or text counts once.
    pub fn models(&self) -> usize {
        let groups: HashSet<u64> = self.objects.iter().map(Object::assembly_id).collect();
        groups.len()
    }

    pub fn is_empty(&self) -> bool {
        self.objects.is_empty()
    }
}

/// The gap a layout leaves between models.
pub const LAYOUT_GAP_MM: f32 = 3.0;
/// How far a layout keeps models in from the plate's edges.
const EDGE_MM: f32 = 2.0;
/// How far right of the plate the strip of models set aside begins.
const ASIDE_FROM_MM: f32 = 12.0;

/// Picks spots in the strip right of a `plate_x` by `plate_y` plate where
/// models wait set aside: as deep as the plate and as wide as needed, so
/// there is always room, nearest the middle of the plate's right edge.
fn aside_spot(
    plate_x: f32,
    plate_y: f32,
) -> impl Fn(glam::Vec2, &[(glam::Vec2, glam::Vec2)]) -> Option<glam::Vec2> {
    let start = plate_x + ASIDE_FROM_MM;
    move |size, taken| {
        let reach =
            taken.iter().map(|t| t.1.x).fold(start, f32::max) - start + size.x + LAYOUT_GAP_MM;
        let strip = (
            glam::Vec2::new(start, 0.0),
            glam::Vec2::new(start + reach, plate_y.max(size.y)),
        );
        free_spot(
            size,
            strip,
            taken,
            LAYOUT_GAP_MM,
            glam::Vec2::new(start, plate_y * 0.5),
        )
    }
}

/// `area` shrunk by `by` on every side.
fn inset(area: (glam::Vec2, glam::Vec2), by: f32) -> (glam::Vec2, glam::Vec2) {
    (
        area.0 + glam::Vec2::splat(by),
        area.1 - glam::Vec2::splat(by),
    )
}

/// Where the low corner of a footprint `size` goes inside `area`, clear by
/// `gap` of each footprint in `taken`: of the spots on a 1 mm grid, the
/// one whose middle is nearest `aim`. `None` when it fits nowhere.
fn free_spot(
    size: glam::Vec2,
    area: (glam::Vec2, glam::Vec2),
    taken: &[(glam::Vec2, glam::Vec2)],
    gap: f32,
    aim: glam::Vec2,
) -> Option<glam::Vec2> {
    let room = area.1 - area.0 - size;
    if room.x < 0.0 || room.y < 0.0 {
        return None;
    }
    // A finer grid where little is taken, a coarser one on a full plate.
    let step = if taken.len() > 40 { 2.0 } else { 1.0 };
    let (nx, ny) = (
        (room.x / step).floor() as usize,
        (room.y / step).floor() as usize,
    );
    let mut best: Option<(f32, glam::Vec2)> = None;
    for i in 0..=nx + 1 {
        // The far edge is tried too, so a footprint can sit flush with it.
        let x = area.0.x + (i as f32 * step).min(room.x);
        for j in 0..=ny + 1 {
            let y = area.0.y + (j as f32 * step).min(room.y);
            let at = glam::Vec2::new(x, y);
            // Looked at only where it would be nearer than the best so far.
            let d = (at + size * 0.5).distance_squared(aim);
            if best.is_some_and(|(b, _)| d >= b) {
                continue;
            }
            let far = at + size;
            let clear = taken.iter().all(|&(lo, hi)| {
                far.x + gap <= lo.x
                    || at.x >= hi.x + gap
                    || far.y + gap <= lo.y
                    || at.y >= hi.y + gap
            });
            if clear {
                best = Some((d, at));
            }
        }
    }
    best.map(|(_, at)| at)
}

pub struct Document {
    pub objects: Vec<Object>,
    pub supports: Vec<Support>,
    pub drains: Vec<DrainHole>,
    pub selection: Selection,
    pub raft: bool,
    pub raft_kind: RaftKind,
    pub raft_mm: f32,
    pub raft_margin: f32,
    pub braces_on: bool,
    pub brace_dist: f32,
    /// Lean of a cross-brace above the bed. 45° is the usual resin brace.
    pub brace_angle: f32,
    pub preset: usize,
    pub style: SupportStyle,
    pub platform_only: bool,
    /// How far above the bed a part sits after supports are added.
    pub support_lift_mm: f32,
    /// Outer diameter D1 of a new hole, at the mouth.
    pub drain_diameter_mm: f32,
    /// Inner diameter D2, at the deep end.
    pub drain_inner_mm: f32,
    /// Extended length L1, standing out past the surface.
    pub drain_extend_mm: f32,
    /// Groove depth L2, into the model.
    pub drain_depth_mm: f32,
    /// Aim the hole along the view instead of the surface normal.
    pub hole_along_view: bool,
    /// Keep the removed resin as its own model, to print and glue back.
    pub hole_keep: bool,
    /// How much narrower all round a kept plug is than its hole, so it
    /// slides back in.
    pub plug_fit_mm: f32,
    /// The build plate's size, when known: new pieces such as plugs go
    /// where they fit on it.
    pub plate_mm: Option<Vec3>,
    /// Skate-raft wall, measured from vertical. 0 is a straight edge.
    pub raft_angle: f32,
    /// The print's layer height. Where islands start depends on it, so the
    /// app keeps it in step with the print settings.
    pub layer_mm: f32,
    /// The printer and print settings, when known. Automatic supports then
    /// slice each model on its own to find any island the tips missed.
    pub print: Option<(crate::printer::Machine, crate::printer::PrintSettings)>,
    next_id: u64,
    undo: Vec<Undo>,
    redo: Vec<Undo>,
    pub changed: u64,
    /// Bumped for supports, meshes, and raft settings. A plain move does not.
    pub structure: u64,
    /// Size of the next tip placed by hand.
    pub tip_size: TipSize,
    /// Kind of the next support placed by hand.
    pub support_kind: SupportKind,
    /// The paint stroke under way, which undoes as one step.
    stroke: Option<PaintStroke>,
    /// Edits are being gathered into one undo step, and whether there has
    /// been one.
    step: Option<bool>,
    /// Edits too old to take back any more.
    forgotten: usize,
    cache: RefCell<Caches>,
}

/// A paint stroke in progress: the model, and its paint from before the
/// stroke until the first dab lands and the undo step is written.
struct PaintStroke {
    id: u64,
    before: Option<Undo>,
}

impl Document {
    pub fn new() -> Self {
        Self {
            objects: Vec::new(),
            supports: Vec::new(),
            drains: Vec::new(),
            selection: Selection::None,
            raft: false,
            raft_kind: RaftKind::Skate,
            raft_mm: 1.0,
            raft_margin: 2.0,
            braces_on: true,
            brace_dist: 8.0,
            brace_angle: 45.0,
            preset: 1,
            style: supports::PRESETS[1].style,
            platform_only: false,
            support_lift_mm: 5.0,
            drain_diameter_mm: 1.5,
            drain_inner_mm: 1.5,
            drain_extend_mm: 1.5,
            drain_depth_mm: 1.5,
            hole_along_view: false,
            hole_keep: false,
            plug_fit_mm: 0.1,
            plate_mm: None,
            raft_angle: 30.0,
            layer_mm: supports::detect::LAYER_MM,
            print: None,
            next_id: 1,
            undo: Vec::new(),
            redo: Vec::new(),
            changed: fresh_count(),
            structure: fresh_count(),
            tip_size: TipSize::Normal,
            support_kind: SupportKind::Auto,
            stroke: None,
            step: None,
            forgotten: 0,
            cache: RefCell::new(Caches::default()),
        }
    }

    pub fn touch(&mut self) {
        self.sync_labels();
        self.changed = self.changed.wrapping_add(1);
        self.structure = self.structure.wrapping_add(1);
        let live: HashSet<u64> = self.objects.iter().map(|o| o.id).collect();
        let mut cache = self.cache.borrow_mut();
        cache.shapes.retain(|id, _| live.contains(id));
        let live_supports: HashSet<u64> = self.supports.iter().map(|s| s.id).collect();
        let live_groups: HashSet<(u64, u64)> = self
            .supports
            .iter()
            .filter(|s| s.group != 0)
            .map(|s| (s.object_id, s.group))
            .collect();
        cache.routes.retain(|id, _| live.contains(id));
        cache.auto_routes.retain(|id, _| live.contains(id));
        cache
            .manual_routes
            .retain(|id, _| live_supports.contains(id));
        cache
            .manual_group_routes
            .retain(|k, _| live_groups.contains(k));
        cache.routing.retain(|id, _| live.contains(id));
        cache.spots.retain(|id, _| live.contains(id));
        cache.closed.retain(|id, _| live.contains(id));
        cache.textured.retain(|id, _| live.contains(id));
        cache.pick_bvhs.retain(|id, _| live.contains(id));
        cache.links.retain(|id, _| live.contains(id));
    }

    /// A move, rotate, or scale. The sculpt's vertex buffer can stay put.
    pub fn touch_xform(&mut self) {
        self.sync_labels();
        self.changed = self.changed.wrapping_add(1);
    }

    fn alloc(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    pub fn set_preset(&mut self, index: usize) {
        self.preset = index.min(supports::PRESETS.len() - 1);
        self.style = supports::PRESETS[self.preset].style;
        let preset = self.preset;
        let style = self.style;
        if let Some(id) = self.edit_target()
            && let Some(obj) = self.object_mut(id)
        {
            obj.support.preset = preset;
            obj.support.style = style;
        }
        self.touch();
    }

    fn profile(&self) -> ModelSupport {
        ModelSupport {
            preset: self.preset,
            style: self.style,
            platform_only: self.platform_only,
            lift_mm: self.support_lift_mm,
            raft: self.raft,
            raft_kind: self.raft_kind,
            raft_mm: self.raft_mm,
            raft_margin: self.raft_margin,
            raft_angle: self.raft_angle,
            braces_on: self.braces_on,
            brace_dist: self.brace_dist,
            brace_angle: self.brace_angle,
            edge_fin: supports::EdgeFin::default(),
        }
    }

    /// Remember this model's support setup as the starting point for the next one.
    pub fn sync_defaults_from(&mut self, id: u64) {
        let Some(support) = self.object(id).map(|obj| obj.support) else {
            return;
        };
        self.preset = support.preset;
        self.style = support.style;
        self.platform_only = support.platform_only;
        self.support_lift_mm = support.lift_mm;
        self.raft = support.raft;
        self.raft_kind = support.raft_kind;
        self.raft_mm = support.raft_mm;
        self.raft_margin = support.raft_margin;
        self.raft_angle = support.raft_angle;
        self.braces_on = support.braces_on;
        self.brace_dist = support.brace_dist;
        self.brace_angle = support.brace_angle;
    }

    /// The model an edit should land on: the selected model, or the model
    /// that owns the selected support.
    pub fn edit_target(&self) -> Option<u64> {
        let id = match self.selection {
            Selection::Object(id) => id,
            Selection::Support(sid) => self
                .supports
                .iter()
                .find(|s| s.id == sid)
                .map(|s| s.object_id)?,
            Selection::Drain(_) | Selection::None => return None,
        };
        self.object(id).map(|obj| obj.id)
    }

    pub fn add_mesh(&mut self, name: String, mesh: Mesh) -> u64 {
        let id = self.spawn_object(name, mesh);
        self.push_undo(Undo::Added {
            id,
            drains: Vec::new(),
        });
        self.selection = Selection::Object(id);
        self.touch();
        id
    }

    /// Puts `models` on the plate as one step that one undo takes back.
    /// With `clear`, the models, supports and holes on the plate go first.
    /// Returns the new models' ids, in order.
    pub fn add_models(&mut self, models: Vec<NewModel>, clear: bool) -> Vec<u64> {
        self.push_undo(self.plate_snapshot());
        if clear {
            self.objects.clear();
            self.supports.clear();
            self.drains.clear();
        }
        let mut ids = Vec::with_capacity(models.len());
        for model in models {
            let id = self.spawn_object(model.name, model.mesh);
            if let Some(obj) = self.object_mut(id) {
                obj.position = model.at;
                obj.rotation_deg = Vec3::new(0.0, 0.0, model.turn_deg);
                obj.exposure_s = model.exposure_s;
            }
            ids.push(id);
        }
        self.selection = ids
            .first()
            .map_or(Selection::None, |&id| Selection::Object(id));
        self.touch();
        ids
    }

    /// Adds a solid at `at` on the plate. Joined to a host, it becomes
    /// another part of the host's object: one that adds resin, or a
    /// negative that cuts the other parts.
    pub fn add_solid(
        &mut self,
        name: String,
        mesh: Mesh,
        at: Vec3,
        join: Option<(u64, VolumeKind)>,
    ) -> u64 {
        let id = self.spawn_object(name, mesh);
        let assembly = join
            .and_then(|(host, _)| self.object(host))
            .map(|host| host.assembly_id());
        if let Some(obj) = self.object_mut(id) {
            obj.position = at;
            if let (Some(assembly), Some((_, kind))) = (assembly, join) {
                obj.assembly = assembly;
                obj.kind = kind;
            }
        }
        self.push_undo(Undo::Added {
            id,
            drains: Vec::new(),
        });
        self.selection = Selection::Object(id);
        self.touch();
        id
    }

    /// Place a model without an undo step or a selection change.
    /// Moves model `id`'s own origin to the middle of its box without
    /// moving the model, so turning and scaling work about its middle.
    /// Its tips and lettering stay where they are on it.
    pub fn centre_pivot(&mut self, id: u64) {
        let Some(obj) = self.object(id) else {
            return;
        };
        let centre = box_centre(&obj.mesh);
        if centre.length() < 1e-4 {
            return;
        }
        let old = Self::matrix(obj);
        if let Some(obj) = self.object_mut(id) {
            let moved = obj
                .mesh
                .transformed(|p| (Vec3::from_array(p) - centre).to_array());
            obj.mesh = Arc::new(moved);
            obj.position += old.transform_vector3(centre);
            obj.mesh_rev = next_mesh_rev();
            cache_bounds(obj);
        }
        for s in self
            .supports
            .iter_mut()
            .filter(|s| s.object_id == id && s.local)
        {
            s.x -= centre.x;
            s.y -= centre.y;
            s.z_top -= centre.z;
        }
        self.rebase_labels(id, old, |_| id);
    }

    fn spawn_object(&mut self, name: String, mesh: Mesh) -> u64 {
        let id = self.alloc();
        let support = self.profile();
        self.objects.push(Object {
            id,
            name,
            mesh: Arc::new(mesh),
            position: Vec3::ZERO,
            rotation_deg: Vec3::ZERO,
            scale: Vec3::ONE,
            assembly: 0,
            kind: VolumeKind::Part,
            hollow: false,
            wall_mm: 2.0,
            bottom_cap_mm: 1.5,
            top_cap_mm: 1.5,
            infill: InfillPattern::None,
            infill_spacing_mm: DEFAULT_INFILL_SPACING_MM,
            infill_thickness_mm: DEFAULT_INFILL_THICKNESS_MM,
            support,
            mesh_rev: next_mesh_rev(),
            bounds_min: [0.0; 3],
            bounds_max: [0.0; 3],
            label: None,
            paint: None,
            paint_rev: next_mesh_rev(),
            texture: Texture::default(),
            exposure_s: None,
        });
        if let Some(obj) = self.objects.last_mut() {
            cache_bounds(obj);
        }
        id
    }

    /// Outer radius, inner radius, extended length, and groove depth.
    pub fn hole_dims(&self) -> (f32, f32, f32, f32) {
        let outer = (self.drain_diameter_mm * 0.5).clamp(0.2, 8.0);
        let inner = (self.drain_inner_mm * 0.5).clamp(0.2, 8.0);
        let extend = self.drain_extend_mm.clamp(0.0, 40.0);
        let depth = self.drain_depth_mm.clamp(0.2, 80.0);
        (outer, inner, extend, depth)
    }

    /// `outward` faces the camera. The axis points into the model.
    pub fn hole_axis(&self, outward: Vec3, view_dir: Vec3) -> Vec3 {
        if self.hole_along_view {
            let dir = view_dir.normalize_or_zero();
            if dir.length_squared() < 0.25 {
                Vec3::NEG_Z
            } else {
                dir
            }
        } else if outward.length_squared() < 1e-8 {
            Vec3::NEG_Z
        } else {
            -outward.normalize()
        }
    }

    /// Adds a file's models: one for each object a 3MF file builds, placed
    /// as the file places them, or the one model any other file holds.
    /// Each is set down on the plate, except that models that touch are
    /// set down as one stack, so a part the file stands on its supports
    /// keeps standing on them. One undo takes them all back.
    pub fn import(&mut self, path: &Path) -> Result<Vec<u64>> {
        Ok(self.add_imported(load_meshes(path)?))
    }

    /// Adds the models of a file as [`crate::mesh::load_meshes`] read them,
    /// as [`Self::import`] does.
    pub fn add_imported(&mut self, mut parts: Vec<(String, Mesh)>) -> Vec<u64> {
        if parts.is_empty() {
            return Vec::new();
        }
        if parts.len() == 1 {
            let (name, mesh) = parts.remove(0);
            let id = self.add_mesh(name, mesh);
            // Files often keep their origin far from the model: turning and
            // scaling work about its middle instead.
            self.centre_pivot(id);
            self.drop_object(id);
            return vec![id];
        }
        let models = parts
            .into_iter()
            .map(|(name, mesh)| {
                let centre = box_centre(&mesh);
                NewModel {
                    name,
                    mesh: mesh.transformed(|p| (Vec3::from_array(p) - centre).to_array()),
                    at: centre,
                    turn_deg: 0.0,
                    exposure_s: None,
                }
            })
            .collect();
        let ids = self.add_models(models, false);
        self.drop_stacks(&ids);
        ids
    }

    /// Moves models `ids` together, as they stand to one another, until the
    /// middle of the box around them all is the middle of the plate. Whether
    /// that box fits on the plate.
    pub fn center_group_on_plate(&mut self, ids: &[u64], plate_x: f32, plate_y: f32) -> bool {
        let Some((min, max)) = ids
            .iter()
            .filter_map(|&id| self.object(id).and_then(Self::world_bounds))
            .reduce(|(a, b), (c, d)| (a.min(c), b.max(d)))
        else {
            return true;
        };
        let dx = plate_x * 0.5 - (min.x + max.x) * 0.5;
        let dy = plate_y * 0.5 - (min.y + max.y) * 0.5;
        for &id in ids {
            if let Some(obj) = self.object_mut(id) {
                obj.position.x += dx;
                obj.position.y += dy;
            }
        }
        self.touch_xform();
        max.x - min.x <= plate_x && max.y - min.y <= plate_y
    }

    /// Replace the plate with a saved one. Undo history starts over.
    pub fn load_plate(
        &mut self,
        mut objects: Vec<Object>,
        supports: Vec<Support>,
        drains: Vec<DrainHole>,
    ) {
        let mut next = 1u64;
        for obj in &mut objects {
            cache_bounds(obj);
            obj.mesh_rev = next_mesh_rev();
            next = next.max(obj.id.saturating_add(1));
        }
        for support in &supports {
            next = next.max(support.id.saturating_add(1));
        }
        for drain in &drains {
            next = next.max(drain.id.saturating_add(1));
        }
        // Plates saved before 1.0 kept tips in plate coordinates.
        let mut converted = Vec::with_capacity(supports.len());
        for mut support in supports {
            if !support.local {
                let Some(obj) = objects.iter().find(|o| o.id == support.object_id) else {
                    continue;
                };
                let (p, n) = to_local(Self::matrix(obj), support.point(), support.normal());
                support.x = p.x;
                support.y = p.y;
                support.z_top = p.z;
                support.normal = n.to_array();
                support.local = true;
            }
            converted.push(support);
        }
        self.objects = objects;
        self.supports = converted;
        self.drains = drains;
        self.adopt_plate_drains();
        self.selection = if self.objects.len() == 1 {
            Selection::Object(self.objects[0].id)
        } else {
            Selection::None
        };
        self.undo.clear();
        self.redo.clear();
        self.next_id = next;
        self.touch();
    }

    pub fn object(&self, id: u64) -> Option<&Object> {
        self.objects.iter().find(|o| o.id == id)
    }

    pub fn object_mut(&mut self, id: u64) -> Option<&mut Object> {
        self.objects.iter_mut().find(|o| o.id == id)
    }

    pub fn selected_object(&self) -> Option<&Object> {
        match self.selection {
            Selection::Object(id) => self.object(id),
            _ => None,
        }
    }

    pub fn selected_object_mut(&mut self) -> Option<&mut Object> {
        let Selection::Object(id) = self.selection else {
            return None;
        };
        self.object_mut(id)
    }

    pub fn matrix(obj: &Object) -> Mat4 {
        Mat4::from_translation(obj.position)
            * Mat4::from_euler(
                EulerRot::XYZ,
                obj.rotation_deg.x.to_radians(),
                obj.rotation_deg.y.to_radians(),
                obj.rotation_deg.z.to_radians(),
            )
            * Mat4::from_scale(obj.scale)
    }

    pub fn world_mesh(obj: &Object) -> Mesh {
        Self::placed(obj, &obj.mesh)
    }

    /// `mesh`, given in the model's own frame, where the model sits on the plate.
    pub fn placed(obj: &Object, mesh: &Mesh) -> Mesh {
        let mat = Self::matrix(obj);
        let mut mesh = mesh.transformed(|p| mat.transform_point3(Vec3::from_array(p)).to_array());
        // A mirror turns the shell inside out; wind it back so faces still
        // point away from the resin.
        if mat.determinant() < 0.0 {
            mesh.flip_winding();
        }
        mesh
    }

    /// The model with its painted texture pressed in, in its own frame, or
    /// `None` when nothing on it is painted with texture.
    pub fn textured(&self, obj: &Object) -> Option<Arc<texture::Textured>> {
        obj.paint.as_ref()?;
        let stamp = texture_stamp(obj);
        if let Some((made_for, made)) = self.cache.borrow().textured.get(&obj.id)
            && *made_for == stamp
        {
            return made.clone();
        }
        let made = obj
            .painted(paint::TEXTURE)
            .and_then(|paint| texture::apply(&obj.mesh, paint, &obj.texture, obj.scale))
            .map(Arc::new);
        self.cache
            .borrow_mut()
            .textured
            .insert(obj.id, (stamp, made.clone()));
        made
    }

    /// The model with its texture pressed in, for the view: made away from
    /// the window, since a fine texture can take seconds. Until it is done
    /// the last one made shows, or the plain surface; a change made while
    /// one is under way waits for it, so a dragged slider does not start a
    /// pile of them.
    pub fn textured_view(&self, obj: &Object) -> Option<(u64, Arc<texture::Textured>)> {
        obj.paint.as_ref()?;
        let stamp = texture_stamp(obj);
        let mut cache = self.cache.borrow_mut();
        if let Some((made_for, made)) = cache.textured.get(&obj.id)
            && *made_for == stamp
        {
            return made.clone().map(|m| (stamp, m));
        }
        if let std::collections::hash_map::Entry::Vacant(slot) = cache.texturing.entry(obj.id) {
            let job: TextureJob = Arc::new(std::sync::Mutex::new(None));
            let done = Arc::clone(&job);
            let (mesh, paint) = (obj.mesh.clone(), obj.painted(paint::TEXTURE).cloned());
            let (texture, scale) = (obj.texture, obj.scale);
            std::thread::spawn(move || {
                let made = crate::in_work_pool(|| {
                    paint
                        .and_then(|paint| texture::apply(&mesh, &paint, &texture, scale))
                        .map(Arc::new)
                });
                if let Ok(mut slot) = done.lock() {
                    *slot = Some(made);
                }
            });
            slot.insert((stamp, job));
        }
        cache
            .textured
            .get(&obj.id)
            .and_then(|(made_for, made)| Some((*made_for, Arc::clone(made.as_ref()?))))
    }

    /// Takes in the textures made away from the window. Returns a count
    /// that rises each time one arrives, for the view to draw it.
    pub fn collect_textures(&self) -> u64 {
        let mut cache = self.cache.borrow_mut();
        let done: Vec<(u64, u64, Option<Arc<texture::Textured>>)> = cache
            .texturing
            .iter()
            .filter_map(|(&id, (stamp, job))| {
                let made = job.lock().ok()?.take()?;
                Some((id, *stamp, made))
            })
            .collect();
        for (id, stamp, made) in done {
            cache.texturing.remove(&id);
            cache.textured.insert(id, (stamp, made));
            cache.textures_in = cache.textures_in.wrapping_add(1);
        }
        cache.textures_in
    }

    /// Some texture is still being made away from the window.
    pub fn texturing(&self) -> bool {
        !self.cache.borrow().texturing.is_empty()
    }

    /// The last texture made for a model, even if its paint has changed
    /// since, with the stamp it was made for. The view shows it during a
    /// stroke instead of pressing the texture in again on every dab.
    pub fn textured_last(&self, id: u64) -> Option<(u64, Arc<texture::Textured>)> {
        let cache = self.cache.borrow();
        let (stamp, made) = cache.textured.get(&id)?;
        Some((*stamp, Arc::clone(made.as_ref()?)))
    }

    /// The model as it prints, on the plate: textured where it is painted.
    pub fn printed_mesh(&self, obj: &Object) -> Mesh {
        match self.textured(obj) {
            Some(textured) => Self::placed(obj, &textured.mesh),
            None => Self::world_mesh(obj),
        }
    }

    /// The model's mesh winds one way with at most a few cracks, so the
    /// slicer can use the exact non-zero fill for it.
    pub fn mesh_closed(&self, obj: &Object) -> bool {
        let mut cache = self.cache.borrow_mut();
        if let Some(&(rev, closed)) = cache.closed.get(&obj.id)
            && rev == obj.mesh_rev
        {
            return closed;
        }
        let edges = obj.mesh.indices.len() / 2;
        let closed = obj.mesh.health().fills_by_winding(edges);
        cache.closed.insert(obj.id, (obj.mesh_rev, closed));
        closed
    }

    /// The box around the model's points where it sits on the plate.
    pub fn world_bounds(obj: &Object) -> Option<(Vec3, Vec3)> {
        use rayon::prelude::*;
        if obj.mesh.vertices.is_empty() {
            return None;
        }
        let mat = Self::matrix(obj);
        let empty = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
        let grow = |(lo, hi): (Vec3, Vec3), p: &[f32; 3]| {
            let w = mat.transform_point3(Vec3::from_array(*p));
            (lo.min(w), hi.max(w))
        };
        let both = |a: (Vec3, Vec3), b: (Vec3, Vec3)| (a.0.min(b.0), a.1.max(b.1));
        Some(if obj.mesh.vertices.len() > 50_000 {
            obj.mesh
                .vertices
                .par_iter()
                .fold(|| empty, grow)
                .reduce(|| empty, both)
        } else {
            obj.mesh.vertices.iter().fold(empty, grow)
        })
    }

    /// [`Self::world_bounds`], kept until the model moves or changes. Once
    /// a model is turned off its axes this is much tighter than
    /// [`Self::display_bounds`], whose turned corners reach past the model:
    /// a tilted model on the bed would seem to sink below it.
    pub fn placed_bounds(&self, obj: &Object) -> Option<(Vec3, Vec3)> {
        let key = placed_key(obj);
        if let Some(&(made, lo, hi)) = self.cache.borrow().placed.get(&obj.id)
            && made == key
        {
            return Some((lo, hi));
        }
        let (lo, hi) = Self::world_bounds(obj)?;
        self.cache.borrow_mut().placed.insert(obj.id, (key, lo, hi));
        Some((lo, hi))
    }

    /// The resin model `obj` takes printed solid, in millilitres: the
    /// volume its surface closes, as scaled. Worked out again only when its
    /// mesh changes.
    pub fn solid_ml(&self, obj: &Object) -> f32 {
        let known = self
            .cache
            .borrow()
            .volumes
            .get(&obj.id)
            .filter(|(rev, _)| *rev == obj.mesh_rev)
            .map(|&(_, mm3)| mm3);
        let mm3 = known.unwrap_or_else(|| {
            let mm3 = obj.mesh.volume_mm3();
            self.cache
                .borrow_mut()
                .volumes
                .insert(obj.id, (obj.mesh_rev, mm3));
            mm3
        });
        mm3 * (obj.scale.x * obj.scale.y * obj.scale.z).abs() / 1000.0
    }

    /// Height of the model's lowest point on the plate. Reads the corners
    /// through the transform without building the turned mesh, so it is
    /// cheap enough to run on every frame of a drag.
    pub fn floor_z(obj: &Object) -> Option<f32> {
        use rayon::prelude::*;
        let row = Self::matrix(obj).row(2);
        let height = |p: &[f32; 3]| row.x * p[0] + row.y * p[1] + row.z * p[2] + row.w;
        let floor = if obj.mesh.vertices.len() > 50_000 {
            obj.mesh
                .vertices
                .par_iter()
                .map(height)
                .reduce(|| f32::INFINITY, f32::min)
        } else {
            obj.mesh
                .vertices
                .iter()
                .map(height)
                .fold(f32::INFINITY, f32::min)
        };
        floor.is_finite().then_some(floor)
    }

    /// Makes `change` to model `id`, then sets its lowest point back where
    /// it was: turning or resizing a model on the plate keeps it on the
    /// plate, and one raised for supports keeps its height. Its middle
    /// stays put across the plate.
    pub fn keep_floor(&mut self, id: u64, change: impl FnOnce(&mut Object)) {
        let Some(obj) = self.object_mut(id) else {
            return;
        };
        let before = Self::floor_z(obj);
        change(obj);
        if let (Some(before), Some(after)) = (before, Self::floor_z(obj)) {
            obj.position.z += before - after;
        }
    }

    /// Sets the scale of models from the one each has, as sizes: a mirrored
    /// model stays mirrored. They stay where they stand.
    pub fn rescale(&mut self, ids: &[u64], to: impl Fn(Vec3) -> Vec3) {
        for &id in ids {
            self.keep_floor(id, |obj| {
                let size = to(obj.scale.abs()).clamp(Vec3::splat(0.001), Vec3::splat(10_000.0));
                obj.scale = size.copysign(obj.scale);
            });
        }
        self.touch_xform();
    }

    /// Eight corners of the cached local bounds, after the transform.
    pub fn display_bounds(obj: &Object) -> Option<(Vec3, Vec3)> {
        if obj.mesh.vertices.is_empty() {
            return None;
        }
        let min = obj.bounds_min;
        let max = obj.bounds_max;
        let mat = Self::matrix(obj);
        let mut lo = Vec3::splat(f32::MAX);
        let mut hi = Vec3::splat(f32::MIN);
        for ix in 0..2 {
            for iy in 0..2 {
                for iz in 0..2 {
                    let p = Vec3::new(
                        if ix == 0 { min[0] } else { max[0] },
                        if iy == 0 { min[1] } else { max[1] },
                        if iz == 0 { min[2] } else { max[2] },
                    );
                    let w = mat.transform_point3(p);
                    lo = lo.min(w);
                    hi = hi.max(w);
                }
            }
        }
        Some((lo, hi))
    }

    pub fn push_xform_undo(&mut self, id: u64) {
        if let Some(obj) = self.object(id) {
            self.remember_xform(id, obj.position, obj.rotation_deg, obj.scale);
        }
    }

    /// Snapshots the plate as one undo step before a multi-model edit.
    pub fn remember_plate(&mut self) {
        self.push_undo(self.plate_snapshot());
    }

    pub fn remember_xform(&mut self, id: u64, position: Vec3, rotation_deg: Vec3, scale: Vec3) {
        self.push_undo(Undo::Xform {
            id,
            position,
            rotation_deg,
            scale,
        });
    }

    fn push_undo(&mut self, edit: Undo) {
        self.redo.clear();
        if let Some(edited) = &mut self.step {
            // The step under way puts the whole plate back.
            *edited = true;
            return;
        }
        self.keep_undo(edit);
    }

    fn keep_undo(&mut self, edit: Undo) {
        self.undo.push(edit);
        if self.undo.len() > UNDO_STEPS {
            self.undo.remove(0);
            self.forgotten += 1;
        }
    }

    /// Makes one undo step of every edit until [`Document::end_step`].
    pub fn begin_step(&mut self) -> Step {
        Step {
            before: self.plate_snapshot(),
            outer: self.step.replace(false),
        }
    }

    /// Ends what [`Document::begin_step`] began. Without an edit in between
    /// there is nothing to undo.
    pub fn end_step(&mut self, step: Step) {
        let edited = self.step.take() == Some(true);
        self.step = step.outer;
        if edited {
            self.push_undo(step.before);
        }
    }

    /// An undo step for changes just made to a model's settings: `before`
    /// is the model as it was.
    pub fn remember_model(&mut self, before: Object) {
        let mut plate = self.plate_snapshot();
        if let Undo::Plate { objects, .. } = &mut plate
            && let Some(obj) = objects.iter_mut().find(|o| o.id == before.id)
        {
            *obj = before;
        }
        self.push_undo(plate);
    }

    /// Put the last edit back. Returns false when there is nothing to undo.
    pub fn undo(&mut self) -> bool {
        let Some(edit) = self.undo.pop() else {
            return false;
        };
        if let Some(inverse) = self.capture_inverse(&edit) {
            self.redo.push(inverse);
            if self.redo.len() > UNDO_STEPS {
                self.redo.remove(0);
            }
        }
        self.apply_history(edit);
        self.touch();
        true
    }

    /// Reapply the last undone edit. Returns false when there is nothing to redo.
    pub fn redo(&mut self) -> bool {
        let Some(edit) = self.redo.pop() else {
            return false;
        };
        if let Some(inverse) = self.capture_inverse(&edit) {
            self.keep_undo(inverse);
        }
        self.apply_history(edit);
        self.touch();
        true
    }

    fn capture_inverse(&self, edit: &Undo) -> Option<Undo> {
        match edit {
            Undo::Placed(list) => Some(Undo::Placed(
                list.iter()
                    .filter_map(|(id, _)| {
                        self.object(*id)
                            .map(|o| (*id, [o.position, o.rotation_deg, o.scale]))
                    })
                    .collect(),
            )),
            Undo::Times(list) => Some(Undo::Times(
                list.iter()
                    .filter_map(|(id, _)| self.object(*id).map(|o| (*id, o.exposure_s)))
                    .collect(),
            )),
            Undo::Xform { id, .. } => {
                let obj = self.object(*id)?;
                Some(Undo::Xform {
                    id: *id,
                    position: obj.position,
                    rotation_deg: obj.rotation_deg,
                    scale: obj.scale,
                })
            }
            Undo::Supports { lifted, fins, .. } => {
                let mut now = Vec::new();
                for (id, _) in lifted {
                    if let Some(obj) = self.object(*id) {
                        now.push((*id, obj.position));
                    }
                }
                let mut now_fins = Vec::new();
                for (id, _) in fins {
                    if let Some(obj) = self.object(*id) {
                        now_fins.push((*id, obj.support.edge_fin));
                    }
                }
                Some(Undo::Supports {
                    list: self.supports.clone(),
                    lifted: now,
                    fins: now_fins,
                })
            }
            Undo::Drains(_) => Some(Undo::Drains(self.drains.clone())),
            Undo::Added { id, drains } => {
                let object = Box::new(self.object(*id)?.clone());
                let supports = self
                    .supports
                    .iter()
                    .copied()
                    .filter(|support| support.object_id == *id)
                    .collect();
                let holes = self
                    .drains
                    .iter()
                    .copied()
                    .filter(|drain| drains.contains(&drain.id) || drain.object_id == Some(*id))
                    .collect();
                Some(Undo::Deleted {
                    object,
                    supports,
                    drains: holes,
                })
            }
            Undo::Deleted { object, drains, .. } => Some(Undo::Added {
                id: object.id,
                drains: drains.iter().map(|drain| drain.id).collect(),
            }),
            Undo::Object(before) => match self.object(before.id) {
                Some(now) => Some(Undo::Object(Box::new(now.clone()))),
                None => Some(Undo::Added {
                    id: before.id,
                    drains: Vec::new(),
                }),
            },
            Undo::Plate { .. } => Some(self.plate_snapshot()),
            Undo::Linked(link, inner) => self
                .capture_inverse(inner)
                .map(|inverse| Undo::Linked(*link, Box::new(inverse))),
            Undo::Paint { id, .. } => {
                let obj = self.object(*id)?;
                Some(Undo::Paint {
                    id: *id,
                    paint: obj.paint.clone(),
                    texture: obj.texture,
                })
            }
        }
    }

    fn apply_history(&mut self, edit: Undo) {
        match edit {
            Undo::Linked(_, inner) => self.apply_history(*inner),
            Undo::Placed(list) => {
                for (id, [position, rotation_deg, scale]) in list {
                    if let Some(obj) = self.object_mut(id) {
                        obj.position = position;
                        obj.rotation_deg = rotation_deg;
                        obj.scale = scale;
                    }
                }
            }
            Undo::Times(list) => {
                for (id, time) in list {
                    if let Some(obj) = self.object_mut(id) {
                        obj.exposure_s = time;
                    }
                }
            }
            Undo::Xform {
                id,
                position,
                rotation_deg,
                scale,
            } => {
                if let Some(obj) = self.object_mut(id) {
                    obj.position = position;
                    obj.rotation_deg = rotation_deg;
                    obj.scale = scale;
                }
            }
            Undo::Supports { list, lifted, fins } => {
                self.supports = list;
                for (id, position) in lifted {
                    if let Some(obj) = self.object_mut(id) {
                        obj.position = position;
                    }
                }
                for (id, fin) in fins {
                    if let Some(obj) = self.object_mut(id) {
                        obj.support.edge_fin = fin;
                    }
                }
            }
            Undo::Drains(list) => self.drains = list,
            Undo::Deleted {
                object,
                supports,
                drains,
            } => {
                self.selection = Selection::Object(object.id);
                self.supports.extend(supports);
                self.drains.extend(drains);
                self.objects.push(*object);
            }
            Undo::Added { id, drains } => {
                self.objects.retain(|o| o.id != id);
                self.supports.retain(|support| support.object_id != id);
                self.drains
                    .retain(|drain| !drains.contains(&drain.id) && drain.object_id != Some(id));
                if self.selection == Selection::Object(id) {
                    self.selection = Selection::None;
                }
            }
            Undo::Object(before) => {
                let id = before.id;
                if let Some(pos) = self.objects.iter().position(|o| o.id == id) {
                    self.objects[pos] = *before;
                } else {
                    self.objects.push(*before);
                }
                self.selection = Selection::Object(id);
            }
            Undo::Plate {
                objects,
                supports,
                drains,
                selection,
            } => {
                self.objects = objects;
                self.supports = supports;
                self.drains = drains;
                self.selection = selection;
                self.lift_next_id();
            }
            Undo::Paint { id, paint, texture } => {
                if let Some(obj) = self.object_mut(id) {
                    obj.paint = paint;
                    obj.texture = texture;
                    obj.paint_rev = next_mesh_rev();
                }
            }
        }
    }

    fn plate_snapshot(&self) -> Undo {
        Undo::Plate {
            objects: self.objects.clone(),
            supports: self.supports.clone(),
            drains: self.drains.clone(),
            selection: self.selection,
        }
    }

    fn lift_next_id(&mut self) {
        let mut next = self.next_id;
        for obj in &self.objects {
            next = next.max(obj.id.saturating_add(1));
        }
        for support in &self.supports {
            next = next.max(support.id.saturating_add(1));
        }
        for drain in &self.drains {
            next = next.max(drain.id.saturating_add(1));
        }
        self.next_id = next;
    }

    pub fn drop_object(&mut self, id: u64) {
        let Some((min, _)) = self.object(id).and_then(Self::world_bounds) else {
            return;
        };
        if let Some(obj) = self.object_mut(id) {
            obj.position.z -= min.z;
        }
        self.touch_xform();
    }

    /// Sets models `ids` down on the plate a stack at a time. Models whose
    /// boxes touch or overlap form a stack that keeps its heights: its
    /// lowest model comes to rest on the plate and the rest stay where they
    /// stand on it, so a part a file stands on its own supports stays on
    /// them. A model that touches no other is set down on its own.
    pub fn drop_stacks(&mut self, ids: &[u64]) {
        const TOUCH_MM: f32 = 0.05;
        let boxes: Vec<(u64, Vec3, Vec3)> = ids
            .iter()
            .filter_map(|&id| {
                let (min, max) = self.object(id).and_then(Self::world_bounds)?;
                Some((id, min, max))
            })
            .collect();
        // Which stack each model is in, joined while any two boxes touch.
        let mut stack: Vec<usize> = (0..boxes.len()).collect();
        fn root(stack: &mut [usize], mut i: usize) -> usize {
            while stack[i] != i {
                stack[i] = stack[stack[i]];
                i = stack[i];
            }
            i
        }
        for i in 0..boxes.len() {
            for j in i + 1..boxes.len() {
                let (_, a0, a1) = boxes[i];
                let (_, b0, b1) = boxes[j];
                let touch = (0..3).all(|k| a0[k] <= b1[k] + TOUCH_MM && b0[k] <= a1[k] + TOUCH_MM);
                if touch {
                    let (ri, rj) = (root(&mut stack, i), root(&mut stack, j));
                    stack[ri] = rj;
                }
            }
        }
        let mut lowest = vec![f32::MAX; boxes.len()];
        for (i, (_, min, _)) in boxes.iter().enumerate() {
            let r = root(&mut stack, i);
            lowest[r] = lowest[r].min(min.z);
        }
        for (i, &(id, _, _)) in boxes.iter().enumerate() {
            let drop = lowest[root(&mut stack, i)];
            if let Some(obj) = self.object_mut(id) {
                obj.position.z -= drop;
            }
        }
        self.touch_xform();
    }

    pub fn center_on_plate(&mut self, id: u64, plate_x: f32, plate_y: f32) {
        let Some((min, max)) = self.object(id).and_then(Self::world_bounds) else {
            return;
        };
        let dx = plate_x * 0.5 - (min.x + max.x) * 0.5;
        let dy = plate_y * 0.5 - (min.y + max.y) * 0.5;
        if let Some(obj) = self.object_mut(id) {
            obj.position.x += dx;
            obj.position.y += dy;
        }
        self.touch_xform();
    }

    /// Holes on the plate, in no model, near model `id`.
    fn drain_ids_touching(&self, id: u64) -> Vec<u64> {
        let Some((min, max)) = self.object(id).and_then(Self::display_bounds) else {
            return Vec::new();
        };
        self.drains
            .iter()
            .filter(|drain| {
                drain.object_id.is_none()
                    && drain.origin.x >= min.x - 2.0
                    && drain.origin.x <= max.x + 2.0
                    && drain.origin.y >= min.y - 2.0
                    && drain.origin.y <= max.y + 2.0
                    && drain.origin.z >= min.z - 4.0
                    && drain.origin.z <= max.z + 2.0
            })
            .map(|drain| drain.id)
            .collect()
    }

    /// Copy this model's tips and nearby holes onto another model, shifted by `delta`.
    /// Returns the new hole ids so one undo can remove them with the copy.
    fn copy_attachments(&mut self, from: u64, to: u64, delta: Vec3) -> Vec<u64> {
        let tips: Vec<Support> = self
            .supports
            .iter()
            .copied()
            .filter(|support| support.object_id == from)
            .collect();
        for mut tip in tips {
            tip.id = self.alloc();
            tip.object_id = to;
            if !tip.local {
                tip.x += delta.x;
                tip.y += delta.y;
                tip.z_top += delta.z;
            }
            self.supports.push(tip);
        }
        let holes: Vec<DrainHole> = {
            let ids = self.drain_ids_touching(from);
            self.drains
                .iter()
                .copied()
                .filter(|drain| ids.contains(&drain.id))
                .collect()
        };
        let mut new_ids = Vec::new();
        for mut hole in holes {
            hole.id = self.alloc();
            hole.origin += delta;
            new_ids.push(hole.id);
            self.drains.push(hole);
        }
        // Holes in the model are in its own frame: the copy takes them as
        // they are.
        let own: Vec<DrainHole> = self
            .drains
            .iter()
            .copied()
            .filter(|drain| drain.object_id == Some(from))
            .collect();
        for mut hole in own {
            hole.id = self.alloc();
            hole.object_id = Some(to);
            new_ids.push(hole.id);
            self.drains.push(hole);
        }
        new_ids
    }

    fn shift_attachments(&mut self, id: u64, delta: Vec3, holes: &[u64]) {
        // Tips in model coordinates ride along with the model.
        for support in &mut self.supports {
            if support.object_id == id && !support.local {
                support.x += delta.x;
                support.y += delta.y;
                support.z_top += delta.z;
            }
        }
        for drain in &mut self.drains {
            if holes.contains(&drain.id) {
                drain.origin += delta;
            }
        }
    }

    pub fn duplicate(&mut self, id: u64) -> Option<u64> {
        self.duplicate_from(id, true)
    }

    /// A copy of the mesh only. Used when the next step mirrors it, so the
    /// tips are not left on the unmirrored side.
    pub fn duplicate_mesh_only(&mut self, id: u64) -> Option<u64> {
        self.duplicate_from(id, false)
    }

    fn duplicate_from(&mut self, id: u64, attachments: bool) -> Option<u64> {
        let obj = self.object(id)?.clone();
        let with_text = attachments && !self.labels_on(id).is_empty();
        let snapshot = with_text.then(|| self.plate_snapshot());
        let new_id = self.alloc();
        let mut copy = obj;
        copy.id = new_id;
        copy.assembly = 0;
        copy.name = format!("{} copy", copy.name);
        let delta = Vec3::new(12.0, 0.0, 0.0);
        copy.position += delta;
        self.objects.push(copy);
        let drains = if attachments {
            self.copy_attachments(id, new_id, delta)
        } else {
            Vec::new()
        };
        match snapshot {
            Some(snapshot) => {
                self.copy_labels(id, new_id);
                self.push_undo(snapshot);
            }
            None => self.push_undo(Undo::Added { id: new_id, drains }),
        }
        self.selection = Selection::Object(new_id);
        self.touch();
        Some(new_id)
    }

    /// Place `extra` copies of one model, stepping by the part size plus `gap`.
    pub fn duplicate_copies(
        &mut self,
        id: u64,
        extra: u32,
        gap: f32,
        plate_x: f32,
        plate_y: f32,
    ) -> Result<usize, &'static str> {
        let extra = extra.clamp(1, 40) as usize;
        let gap = gap.clamp(0.0, 40.0);
        let Some((min, max)) = self.object(id).and_then(Self::world_bounds) else {
            return Err("Model has no triangles");
        };
        let Some(origin) = self.object(id).cloned() else {
            return Err("Model no longer exists");
        };
        let with_text = !self.labels_on(id).is_empty();
        let step = self.begin_step();
        let w = (max.x - min.x).max(0.1);
        let d = (max.y - min.y).max(0.1);
        let step_x = w + gap;
        let step_y = d + gap;
        let mut added = 0usize;
        let mut col = 1i32;
        let mut row = 0i32;
        for n in 0..extra {
            let mut x = min.x + col as f32 * step_x;
            let mut y = min.y + row as f32 * step_y;
            if x + w > plate_x + 0.5 {
                col = 0;
                row += 1;
                x = min.x;
                y = min.y + row as f32 * step_y;
            }
            if x + w > plate_x + 0.5 || y + d > plate_y + 0.5 {
                break;
            }
            let new_id = self.alloc();
            let mut copy = origin.clone();
            copy.id = new_id;
            copy.assembly = 0;
            copy.name = format!("{} {}", origin.name, n + 2);
            let delta = Vec3::new(x - min.x, y - min.y, 0.0);
            copy.position += delta;
            self.objects.push(copy);
            let drains = self.copy_attachments(id, new_id, delta);
            self.push_undo(Undo::Added { id: new_id, drains });
            if with_text {
                self.copy_labels(id, new_id);
            }
            added += 1;
            col += 1;
        }
        self.end_step(step);
        if added == 0 {
            return Err("Copies do not fit on the plate · use a smaller gap or fewer copies");
        }
        self.selection = Selection::Object(id);
        self.touch();
        Ok(added)
    }

    /// Split the selected model on a horizontal plane and keep both pieces.
    /// The upper piece comes down beside the lower one, on the plate when
    /// `plate` is given, so they print apart. Tips stay on the piece under
    /// them.
    pub fn cut_at_z(&mut self, id: u64, z: f32, plate: Option<Vec3>) -> Result<u64, &'static str> {
        let Some(obj) = self.object(id).cloned() else {
            return Err("No model selected");
        };
        // A painted texture is pressed in for good: the pieces keep it.
        let world = self.printed_mesh(&obj);
        let Some((min, max)) = world.bounds() else {
            return Err("Model has no triangles");
        };
        if z <= min[2] + 0.05 || z >= max[2] - 0.05 {
            return Err("Cut is outside the model · pick a height between its bottom and top");
        }
        let (below, above) = world.split_at_z(z);
        if below.triangle_count() == 0 || above.triangle_count() == 0 {
            return Err("Cut did not make two pieces");
        }
        self.push_undo(self.plate_snapshot());
        let tips = self.tips_on_plate(&[id]);
        let holes = self.drains_on_plate(&[id]);
        let old_matrix = Self::matrix(&obj);
        let base = obj
            .name
            .trim_end_matches(" upper")
            .trim_end_matches(" lower")
            .to_string();
        let added = self.alloc();
        if let Some(lower) = self.object_mut(id) {
            set_world_mesh(lower, below);
            lower.name = format!("{base} lower");
        }
        let mut upper = obj.clone();
        upper.id = added;
        upper.assembly = 0;
        upper.label = None;
        upper.name = format!("{base} upper");
        set_world_mesh(&mut upper, above);
        self.objects.push(upper);
        self.rebase_labels(id, old_matrix, |p| if p.z > z { added } else { id });
        self.settle_tips(tips, &[id, added]);
        self.settle_drains(&holes, &[id, added]);
        // Left where it was, the upper piece would print fused to the lower.
        self.stand_at(added, Some(min[2]), false);
        self.set_apart(added, id, Vec3::X, plate);
        self.selection = Selection::Object(added);
        self.touch();
        Ok(added)
    }

    /// A hollow model with no drain near it. Resin and air need that hole.
    pub fn hollow_without_drain(&self) -> Option<&str> {
        // A model set aside does not print, so its holes can wait.
        let aside = self.aside_groups();
        let id = *self.undrained_hollows().iter().find(|&&id| {
            self.object(id)
                .is_some_and(|o| !aside.contains(&o.assembly_id()))
        })?;
        self.object(id).map(|obj| obj.name.as_str())
    }

    /// Hollow models with no drain in them or near them, one for each
    /// assembly.
    pub fn undrained_hollows(&self) -> Vec<u64> {
        let mut found: Vec<(u64, u64)> = Vec::new();
        for obj in &self.objects {
            if !obj.hollow {
                continue;
            }
            let group = obj.assembly_id();
            if found.iter().any(|(g, _)| *g == group) {
                continue;
            }
            let Some((min, max)) = Self::display_bounds(obj) else {
                continue;
            };
            let covered = self.drains.iter().any(|drain| {
                if let Some(on) = drain.object_id {
                    return self.object(on).is_some_and(|o| o.assembly_id() == group);
                }
                drain.origin.x >= min.x - 2.0
                    && drain.origin.x <= max.x + 2.0
                    && drain.origin.y >= min.y - 2.0
                    && drain.origin.y <= max.y + 2.0
                    && drain.origin.z >= min.z - 4.0
                    && drain.origin.z <= max.z + 2.0
            });
            if !covered {
                found.push((group, obj.id));
            }
        }
        found.into_iter().map(|(_, id)| id).collect()
    }

    /// Names of the first two models whose boxes occupy the same space.
    pub fn overlap_warning(&self) -> Option<String> {
        let aside = self.aside_groups();
        let mut boxes = Vec::new();
        for obj in self
            .objects
            .iter()
            .filter(|o| !aside.contains(&o.assembly_id()))
        {
            if let Some((min, max)) = Self::display_bounds(obj) {
                boxes.push((obj.name.as_str(), obj.assembly_id(), min, max));
            }
        }
        for i in 0..boxes.len() {
            for j in (i + 1)..boxes.len() {
                let (an, ag, a0, a1) = boxes[i];
                let (bn, bg, b0, b1) = boxes[j];
                if ag == bg {
                    continue;
                }
                let hit = a0.x < b1.x - 0.2
                    && a1.x > b0.x + 0.2
                    && a0.y < b1.y - 0.2
                    && a1.y > b0.y + 0.2
                    && a0.z < b1.z - 0.2
                    && a1.z > b0.z + 0.2;
                if hit {
                    return Some(format!("{an} overlaps {bn}"));
                }
            }
        }
        None
    }

    pub fn delete_selection(&mut self) {
        match self.selection {
            Selection::Object(id) => {
                let labels = self.labels_on(id);
                if !labels.is_empty() && self.object(id).is_some() {
                    // Text goes with the model it sits on, and comes back with it.
                    self.push_undo(self.plate_snapshot());
                    self.objects
                        .retain(|o| o.id != id && !labels.contains(&o.id));
                    self.supports
                        .retain(|s| s.object_id != id && !labels.contains(&s.object_id));
                    self.drains
                        .retain(|d| !d.object_id.is_some_and(|o| o == id || labels.contains(&o)));
                    self.selection = Selection::None;
                    self.touch();
                    return;
                }
                if let Some(i) = self.objects.iter().position(|o| o.id == id) {
                    let object = self.objects.remove(i);
                    let supports: Vec<Support> = self
                        .supports
                        .iter()
                        .copied()
                        .filter(|s| s.object_id == id)
                        .collect();
                    self.supports.retain(|s| s.object_id != id);
                    // Its holes go with it, and come back with it.
                    let drains: Vec<DrainHole> = self
                        .drains
                        .iter()
                        .copied()
                        .filter(|d| d.object_id == Some(id))
                        .collect();
                    self.drains.retain(|d| d.object_id != Some(id));
                    self.push_undo(Undo::Deleted {
                        object: Box::new(object),
                        supports,
                        drains,
                    });
                    self.selection = Selection::None;
                    self.touch();
                }
            }
            Selection::Support(id) => {
                self.delete_support(id);
            }
            Selection::Drain(id) => {
                self.push_undo(Undo::Drains(self.drains.clone()));
                self.drains.retain(|d| d.id != id);
                self.selection = Selection::None;
                self.touch();
            }
            Selection::None => {}
        }
    }

    pub fn flip_normals(&mut self, id: u64) {
        let Some(before) = self.object(id).cloned() else {
            return;
        };
        if let Some(obj) = self.object_mut(id) {
            Arc::make_mut(&mut obj.mesh).flip_winding();
            obj.mesh_rev = next_mesh_rev();
            obj.drop_paint();
        }
        self.push_undo(Undo::Object(Box::new(before)));
        self.touch();
    }

    pub fn mirror(&mut self, id: u64, axis: usize) {
        let with_text = !self.labels_on(id).is_empty();
        if with_text {
            self.push_undo(self.plate_snapshot());
        } else {
            self.push_xform_undo(id);
        }
        if let Some(obj) = self.object_mut(id) {
            match axis {
                0 => obj.scale.x = -obj.scale.x,
                1 => obj.scale.y = -obj.scale.y,
                _ => obj.scale.z = -obj.scale.z,
            }
        }
        self.touch_xform();
        if with_text {
            // The model mirrors; its lettering is rebuilt to read forwards.
            self.rebuild_labels_on(id);
            self.touch();
        }
    }

    /// Turns a model so the face with this outward normal (in plate
    /// coordinates) rests on the plate.
    pub fn lay_on_face(&mut self, id: u64, normal: Vec3) {
        if self.object(id).is_none() {
            return;
        }
        self.push_xform_undo(id);
        self.rotate_world_normal_down(id, normal);
        self.drop_object(id);
    }

    pub fn place_on_largest_face(&mut self, id: u64) {
        self.push_xform_undo(id);
        let Some(obj) = self.object(id) else {
            return;
        };
        let world = Self::world_mesh(obj);
        let Some((normal, _)) = largest_face(&world) else {
            return;
        };
        self.rotate_world_normal_down(id, normal);
        self.drop_object(id);
    }

    pub fn repair(&mut self, id: u64) -> Option<crate::mesh::Health> {
        let before = self.object(id)?.clone();
        let obj = self.object_mut(id)?;
        let health = Arc::make_mut(&mut obj.mesh).repair();
        obj.mesh_rev = next_mesh_rev();
        let rev = obj.mesh_rev;
        obj.drop_paint();
        cache_bounds(obj);
        self.cache.borrow_mut().mended.insert(rev);
        self.push_undo(Undo::Object(Box::new(before)));
        self.touch();
        Some(health)
    }

    /// Mends model `id` as Repair does, once, when its surface has holes or
    /// faces turned against their neighbours. The slicer fills such a model
    /// wrongly: pieces vanish from some layers and leave islands that no
    /// support can hold. A painted model is left as it is, as mending would
    /// wipe its paint. True when it was mended.
    pub fn mend_for_supports(&mut self, id: u64) -> bool {
        let Some(obj) = self.object(id) else {
            return false;
        };
        let rev = obj.mesh_rev;
        if obj.paint.is_some() || self.cache.borrow().mended.contains(&rev) {
            return false;
        }
        let health = obj.mesh.health();
        if health.open_edges == 0 && health.flipped == 0 {
            self.cache.borrow_mut().mended.insert(rev);
            return false;
        }
        self.repair(id).is_some()
    }

    /// Gives model `id` a new mesh in its own frame: one a tool made again
    /// with other settings. Where the model is, how it is turned and its
    /// size stay as they were, and its lowest point stays at the same
    /// height. One undo step. False when the model is gone.
    pub fn replace_mesh(&mut self, id: u64, mesh: Mesh) -> bool {
        let Some(before) = self.object(id).cloned() else {
            return false;
        };
        self.keep_floor(id, |obj| {
            obj.mesh = Arc::new(mesh);
            obj.mesh_rev = next_mesh_rev();
            obj.drop_paint();
            cache_bounds(obj);
        });
        self.push_undo(Undo::Object(Box::new(before)));
        self.touch();
        true
    }

    pub fn auto_orient_all(&mut self) {
        let ids: Vec<u64> = self.objects.iter().map(|o| o.id).collect();
        for id in ids {
            self.auto_orient(id);
        }
    }

    /// Tile copies of one model across the plate. Returns how many new copies were added.
    pub fn fill_bed(
        &mut self,
        id: u64,
        plate_x: f32,
        plate_y: f32,
    ) -> std::result::Result<usize, &'static str> {
        let Some((min, max)) = self.object(id).and_then(Self::world_bounds) else {
            return Err("Model has no triangles");
        };
        let gap = 3.0f32;
        let w = (max.x - min.x).max(0.1);
        let d = (max.y - min.y).max(0.1);
        if w + gap > plate_x || d + gap > plate_y {
            return Err("Model larger than the plate · cannot fill the bed");
        }
        let cols = ((plate_x - gap) / (w + gap)).floor().max(1.0) as i32;
        let rows = ((plate_y - gap) / (d + gap)).floor().max(1.0) as i32;
        let total = (cols * rows) as usize;
        if total <= 1 {
            return Err("Only one copy fits · scale it down, or use Layout for several models");
        }
        let Some(origin) = self.object(id).cloned() else {
            return Err("Model no longer exists");
        };
        let with_text = !self.labels_on(id).is_empty();
        let step = self.begin_step();
        self.push_xform_undo(id);
        let hole_ids = self.drain_ids_touching(id);
        let dx0 = gap - min.x;
        let dy0 = gap - min.y;
        if let Some(obj) = self.object_mut(id) {
            obj.position.x += dx0;
            obj.position.y += dy0;
        }
        self.shift_attachments(id, Vec3::new(dx0, dy0, 0.0), &hole_ids);
        let mut added = 0usize;
        for row in 0..rows {
            for col in 0..cols {
                if row == 0 && col == 0 {
                    continue;
                }
                let new_id = self.alloc();
                let mut copy = origin.clone();
                copy.id = new_id;
                copy.name = format!("{} {}", origin.name, added + 2);
                copy.position.x += dx0 + col as f32 * (w + gap);
                copy.position.y += dy0 + row as f32 * (d + gap);
                self.objects.push(copy);
                let delta = Vec3::new(col as f32 * (w + gap), row as f32 * (d + gap), 0.0);
                self.copy_attachments(id, new_id, delta);
                if with_text {
                    self.copy_labels(id, new_id);
                }
                added += 1;
            }
        }
        self.end_step(step);
        self.selection = Selection::Object(id);
        self.touch();
        Ok(added)
    }

    /// Turns a model the way up that needs the fewest supports at its
    /// support style, and drops it to the bed. Says what changed; `None`
    /// for a model that is gone or has no faces.
    pub fn auto_orient(&mut self, id: u64) -> Option<crate::orient::Orientation> {
        let obj = self.object(id)?;
        let style = obj.support.style;
        let found =
            crate::orient::best_down(&Self::world_mesh(obj), style.overhang_deg, style.spacing_mm)?;
        self.push_xform_undo(id);
        if found.turned {
            self.rotate_world_normal_down(id, found.down);
        }
        self.drop_object(id);
        Some(found)
    }

    fn rotate_world_normal_down(&mut self, id: u64, normal: Vec3) {
        let Some(obj) = self.object(id) else {
            return;
        };
        let before = Self::world_bounds(obj);
        let current = Quat::from_euler(
            EulerRot::XYZ,
            obj.rotation_deg.x.to_radians(),
            obj.rotation_deg.y.to_radians(),
            obj.rotation_deg.z.to_radians(),
        );
        let q = Quat::from_rotation_arc(normal.normalize(), Vec3::NEG_Z) * current;
        let (x, y, z) = q.to_euler(EulerRot::XYZ);
        if let Some(obj) = self.object_mut(id) {
            obj.rotation_deg = Vec3::new(x.to_degrees(), y.to_degrees(), z.to_degrees());
        }
        // Turned about its own origin, a model swings aside, even off the
        // plate. The middle of its footprint stays where it was.
        let after = self.object(id).and_then(Self::world_bounds);
        if let (Some((min0, max0)), Some((min1, max1))) = (before, after)
            && let Some(obj) = self.object_mut(id)
        {
            let shift = (min0 + max0 - min1 - max1) * 0.5;
            obj.position.x += shift.x;
            obj.position.y += shift.y;
        }
        self.touch_xform();
    }

    pub fn auto_layout(&mut self, plate_x: f32, plate_y: f32) {
        // One undo step puts every model back.
        let prior = self
            .objects
            .iter()
            .map(|obj| (obj.id, [obj.position, obj.rotation_deg, obj.scale]))
            .collect();
        self.push_undo(Undo::Placed(prior));
        // An assembly (a model with its parts and text) moves as one. Models
        // set aside beside the plate stay there.
        let aside = self.aside_groups();
        let mut boxes: Vec<(u64, Vec3, Vec3)> = Vec::new();
        for obj in &self.objects {
            if aside.contains(&obj.assembly_id()) {
                continue;
            }
            if let Some((min, max)) = Self::world_bounds(obj) {
                let group = obj.assembly_id();
                match boxes.iter_mut().find(|b| b.0 == group) {
                    Some(b) => {
                        b.1 = b.1.min(min);
                        b.2 = b.2.max(max);
                    }
                    None => boxes.push((group, min, max)),
                }
            }
        }
        boxes.sort_by(|a, b| {
            let wa = a.2.x - a.1.x;
            let wb = b.2.x - b.1.x;
            wb.total_cmp(&wa)
        });
        let gap = 3.0;
        let mut cursor_x = gap;
        let mut cursor_y = gap;
        let mut row_h = 0.0f32;
        let mut moves: Vec<(u64, f32, f32)> = Vec::new();
        let mut used = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
        for (id, min, max) in boxes {
            let w = max.x - min.x;
            let h = max.y - min.y;
            if cursor_x + w + gap > plate_x && cursor_x > gap {
                cursor_x = gap;
                cursor_y += row_h + gap;
                row_h = 0.0;
            }
            moves.push((id, cursor_x - min.x, cursor_y - min.y));
            used.0 = used.0.min(Vec3::new(cursor_x, cursor_y, 0.0));
            used.1 = used.1.max(Vec3::new(cursor_x + w, cursor_y + h, 0.0));
            cursor_x += w + gap;
            row_h = row_h.max(h);
        }
        // The rows go in the middle of the plate, as far as they fit.
        let centre = |lo: f32, hi: f32, size: f32| {
            ((size - (hi - lo)) * 0.5 - lo)
                .max(gap - lo)
                .min(0.0f32.max(size - hi))
        };
        let (sx, sy) = if moves.is_empty() {
            (0.0, 0.0)
        } else {
            (
                centre(used.0.x, used.1.x, plate_x),
                centre(used.0.y, used.1.y, plate_y),
            )
        };
        for (id, dx, dy) in moves {
            for obj in &mut self.objects {
                if obj.assembly_id() == id {
                    obj.position.x += dx + sx;
                    obj.position.y += dy + sy;
                }
            }
        }
        self.touch_xform();
    }

    /// The assemblies set aside beside the plate: every part of each, and
    /// the text on it, lies wholly past the plate's edges. They stay with
    /// the plate, but nothing of them prints. None while the plate's size
    /// is not known.
    pub fn aside_groups(&self) -> HashSet<u64> {
        let Some(plate) = self.plate_mm else {
            return HashSet::new();
        };
        self.group_boxes()
            .into_iter()
            .filter(|&(_, min, max)| {
                max.x <= 0.0 || max.y <= 0.0 || min.x >= plate.x || min.y >= plate.y
            })
            .map(|(group, _, _)| group)
            .collect()
    }

    /// Whether model `id` is set aside beside the plate.
    pub fn is_aside(&self, id: u64) -> bool {
        self.object(id)
            .is_some_and(|obj| self.aside_groups().contains(&obj.assembly_id()))
    }

    /// Each assembly with the box around all its parts on the plate.
    fn group_boxes(&self) -> Vec<(u64, Vec3, Vec3)> {
        let mut boxes: Vec<(u64, Vec3, Vec3)> = Vec::new();
        for obj in &self.objects {
            let Some((min, max)) = self.placed_bounds(obj) else {
                continue;
            };
            let group = obj.assembly_id();
            match boxes.iter_mut().find(|b| b.0 == group) {
                Some(b) => {
                    b.1 = b.1.min(min);
                    b.2 = b.2.max(max);
                }
                None => boxes.push((group, min, max)),
            }
        }
        boxes
    }

    /// Puts the models `ids` belong to where there is room on the plate,
    /// clear of every other model, as near the middle as they fit, the
    /// largest first. The other models stay where they are. A model with
    /// no room left is set aside beside the plate instead. One undo puts
    /// them all back. Returns how many models went on the plate and how
    /// many were set aside.
    pub fn arrange(&mut self, ids: &[u64], plate_x: f32, plate_y: f32) -> (usize, usize) {
        self.arrange_with_gap(ids, plate_x, plate_y, LAYOUT_GAP_MM)
    }

    /// Like [`Document::arrange`], using a custom minimum gap between models.
    pub fn arrange_with_gap(
        &mut self,
        ids: &[u64],
        plate_x: f32,
        plate_y: f32,
        gap_mm: f32,
    ) -> (usize, usize) {
        let groups = self.groups_of(ids);
        let step = self.begin_step();
        let gap = gap_mm.max(0.5);
        let plate = (glam::Vec2::ZERO, glam::Vec2::new(plate_x, plate_y));
        let aim = plate.1 * 0.5;
        let left = self.place_groups(&groups, |size, taken| {
            free_spot(size, inset(plate, EDGE_MM), taken, gap, aim)
        });
        if !left.is_empty() {
            let still = self.place_groups(&left, aside_spot(plate_x, plate_y));
            debug_assert!(still.is_empty(), "the strip beside the plate has room");
        }
        self.end_step(step);
        (groups.len() - left.len(), left.len())
    }

    /// Sets the models `ids` belong to aside beside the plate, in a strip
    /// along its right edge, nearest the plate first. They stay with the
    /// plate but do not print. One undo puts them back. Returns how many
    /// models were set aside.
    pub fn set_aside(&mut self, ids: &[u64], plate_x: f32, plate_y: f32) -> usize {
        let groups = self.groups_of(ids);
        let left = self.place_groups(&groups, aside_spot(plate_x, plate_y));
        groups.len() - left.len()
    }

    /// A new empty plate with this one's support, raft and hole settings.
    pub fn empty_like(&self) -> Document {
        let mut doc = Document::new();
        doc.copy_settings(self);
        doc
    }

    /// Takes on `from`'s support, raft and hole settings and plate size,
    /// which the plates of a project share.
    pub fn copy_settings(&mut self, from: &Document) {
        self.raft = from.raft;
        self.raft_kind = from.raft_kind;
        self.raft_mm = from.raft_mm;
        self.raft_margin = from.raft_margin;
        self.raft_angle = from.raft_angle;
        self.braces_on = from.braces_on;
        self.brace_dist = from.brace_dist;
        self.brace_angle = from.brace_angle;
        self.preset = from.preset;
        self.style = from.style;
        self.platform_only = from.platform_only;
        self.support_lift_mm = from.support_lift_mm;
        self.drain_diameter_mm = from.drain_diameter_mm;
        self.drain_inner_mm = from.drain_inner_mm;
        self.drain_extend_mm = from.drain_extend_mm;
        self.drain_depth_mm = from.drain_depth_mm;
        self.hole_along_view = from.hole_along_view;
        self.hole_keep = from.hole_keep;
        self.plug_fit_mm = from.plug_fit_mm;
        self.plate_mm = from.plate_mm;
        self.layer_mm = from.layer_mm;
        self.print = from.print.clone();
        self.tip_size = from.tip_size;
        self.support_kind = from.support_kind;
        self.touch();
    }

    /// The models `ids` belong to as they stand: every part and text of
    /// each, their tips, the holes in them and the holes placed beside
    /// them on the plate.
    pub fn carry(&self, ids: &[u64]) -> Carried {
        let groups = self.groups_of(ids);
        let objects: Vec<Object> = self
            .objects
            .iter()
            .filter(|o| groups.contains(&o.assembly_id()))
            .cloned()
            .collect();
        let members: HashSet<u64> = objects.iter().map(|o| o.id).collect();
        let near: HashSet<u64> = members
            .iter()
            .flat_map(|&id| self.drain_ids_touching(id))
            .collect();
        Carried {
            supports: self
                .supports
                .iter()
                .filter(|s| members.contains(&s.object_id))
                .copied()
                .collect(),
            drains: self
                .drains
                .iter()
                .filter(|d| {
                    d.object_id
                        .map_or(near.contains(&d.id), |o| members.contains(&o))
                })
                .copied()
                .collect(),
            objects,
        }
    }

    /// Takes the models `ids` belong to off the plate with their tips and
    /// holes, as one undo step that `link` names when the models go to
    /// another plate. Returns what was taken.
    pub fn lift(&mut self, ids: &[u64], link: Option<u64>) -> Carried {
        let carried = self.carry(ids);
        if carried.is_empty() {
            return carried;
        }
        self.push_linked(self.plate_snapshot(), link);
        let objects: HashSet<u64> = carried.objects.iter().map(|o| o.id).collect();
        let drains: HashSet<u64> = carried.drains.iter().map(|d| d.id).collect();
        self.objects.retain(|o| !objects.contains(&o.id));
        self.supports.retain(|s| !objects.contains(&s.object_id));
        self.drains.retain(|d| !drains.contains(&d.id));
        self.selection = Selection::None;
        self.touch();
        carried
    }

    /// Puts carried models on this plate under new ids, as one undo step
    /// that `link` names when they came from another plate. Each stays
    /// where it stood when that spot is free on this plate, and otherwise
    /// moves to the free space nearest the middle, or aside when there is
    /// none. Returns the new ids of the objects, and selects the first
    /// model.
    pub fn put(
        &mut self,
        carried: &Carried,
        plate_x: f32,
        plate_y: f32,
        link: Option<u64>,
    ) -> Vec<u64> {
        if carried.is_empty() {
            return Vec::new();
        }
        self.push_linked(self.plate_snapshot(), link);
        let depth = self.undo_depth();
        let ids: HashMap<u64, u64> = carried
            .objects
            .iter()
            .map(|o| (o.id, self.alloc()))
            .collect();
        // An assembly number names one of its parts, or a part since gone.
        let mut assemblies: HashMap<u64, u64> = HashMap::new();
        let mut added = Vec::new();
        for obj in &carried.objects {
            let mut copy = obj.clone();
            copy.id = ids[&obj.id];
            if copy.assembly != 0 {
                copy.assembly = match ids.get(&obj.assembly) {
                    Some(&id) => id,
                    None => *assemblies
                        .entry(obj.assembly)
                        .or_insert_with(|| self.alloc()),
                };
            }
            if let Some(label) = copy.label.as_mut()
                && label.host != 0
            {
                label.host = ids.get(&label.host).copied().unwrap_or(0);
            }
            added.push(copy.id);
            self.objects.push(copy);
        }
        for tip in &carried.supports {
            let Some(&object_id) = ids.get(&tip.object_id) else {
                continue;
            };
            let mut copy = *tip;
            copy.id = self.alloc();
            copy.object_id = object_id;
            self.supports.push(copy);
        }
        for hole in &carried.drains {
            let mut copy = *hole;
            copy.id = self.alloc();
            copy.object_id = hole.object_id.and_then(|o| ids.get(&o).copied());
            self.drains.push(copy);
        }
        self.touch();
        // Those that land on another model or past an edge find room.
        let crowded: Vec<u64> = self
            .groups_of(&added)
            .into_iter()
            .filter(|&group| self.crowded(group, plate_x, plate_y))
            .filter_map(|group| {
                self.objects
                    .iter()
                    .find(|o| o.assembly_id() == group)
                    .map(|o| o.id)
            })
            .collect();
        if !crowded.is_empty() {
            self.arrange(&crowded, plate_x, plate_y);
            // Still one undo step: the snapshot takes all of it back.
            self.undo_as_one(depth);
        }
        self.selection = added
            .iter()
            .find(|&&id| self.object(id).is_some_and(|o| o.label_host().is_none()))
            .map_or(Selection::None, |&id| Selection::Object(id));
        added
    }

    /// Whether assembly `group` overlaps another model, comes within the
    /// layout gap of one, or reaches past the plate's edges.
    fn crowded(&self, group: u64, plate_x: f32, plate_y: f32) -> bool {
        let boxes = self.group_boxes();
        let Some(&(_, min, max)) = boxes.iter().find(|b| b.0 == group) else {
            return false;
        };
        let gap = LAYOUT_GAP_MM - 0.01;
        min.x < 0.0
            || min.y < 0.0
            || max.x > plate_x
            || max.y > plate_y
            || boxes.iter().any(|&(other, lo, hi)| {
                other != group
                    && min.x < hi.x + gap
                    && max.x + gap > lo.x
                    && min.y < hi.y + gap
                    && max.y + gap > lo.y
            })
    }

    fn push_linked(&mut self, edit: Undo, link: Option<u64>) {
        match link {
            Some(link) => self.push_undo(Undo::Linked(link, Box::new(edit))),
            None => self.push_undo(edit),
        }
    }

    /// The link of the move between plates the next undo would take back.
    pub fn undo_link(&self) -> Option<u64> {
        match self.undo.last() {
            Some(Undo::Linked(link, _)) => Some(*link),
            _ => None,
        }
    }

    /// A mark in the history for [`Document::undo_as_one`]: how many edits
    /// there have been that were not taken back.
    pub fn undo_depth(&self) -> usize {
        self.forgotten + self.undo.len()
    }

    /// Makes one undo of the edits past the first `depth`, whose own undo
    /// puts back the whole plate.
    pub fn undo_as_one(&mut self, depth: usize) {
        self.undo.truncate(depth.saturating_sub(self.forgotten));
    }

    /// The link of the move between plates the next redo would make again.
    pub fn redo_link(&self) -> Option<u64> {
        match self.redo.last() {
            Some(Undo::Linked(link, _)) => Some(*link),
            _ => None,
        }
    }

    /// The assemblies models `ids` belong to, each once, in order.
    fn groups_of(&self, ids: &[u64]) -> Vec<u64> {
        let mut groups = Vec::new();
        for &id in ids {
            if let Some(group) = self.object(id).map(Object::assembly_id)
                && !groups.contains(&group)
            {
                groups.push(group);
            }
        }
        groups
    }

    /// Moves the assemblies `groups`, the largest first, each to the spot
    /// `spot` picks for its footprint among the footprints already taken.
    /// With a raft each footprint takes the raft's margin too. One undo
    /// step covers the moves. Returns the assemblies that found no spot.
    fn place_groups(
        &mut self,
        groups: &[u64],
        spot: impl Fn(glam::Vec2, &[(glam::Vec2, glam::Vec2)]) -> Option<glam::Vec2>,
    ) -> Vec<u64> {
        let margin = if self.raft {
            self.raft_margin.max(0.0)
        } else {
            0.0
        };
        let flat = |min: Vec3, max: Vec3| {
            (
                min.truncate() - glam::Vec2::splat(margin),
                max.truncate() + glam::Vec2::splat(margin),
            )
        };
        let boxes = self.group_boxes();
        let mut taken: Vec<(glam::Vec2, glam::Vec2)> = boxes
            .iter()
            .filter(|b| !groups.contains(&b.0))
            .map(|&(_, min, max)| flat(min, max))
            .collect();
        let mut moving: Vec<(u64, Vec3, Vec3)> = boxes
            .into_iter()
            .filter(|b| groups.contains(&b.0))
            .collect();
        let area = |b: &(u64, Vec3, Vec3)| (b.2.x - b.1.x) * (b.2.y - b.1.y);
        moving.sort_by(|a, b| area(b).total_cmp(&area(a)));
        let mut moves = Vec::new();
        let mut left = Vec::new();
        for (group, min, max) in moving {
            let (lo, hi) = flat(min, max);
            match spot(hi - lo, &taken) {
                Some(at) => {
                    moves.push((group, at - lo));
                    taken.push((at, at + (hi - lo)));
                }
                None => left.push(group),
            }
        }
        if moves.is_empty() {
            return left;
        }
        let holes: Vec<(u64, Vec<u64>)> = moves
            .iter()
            .map(|&(group, _)| {
                let mut ids = Vec::new();
                for obj in self.objects.iter().filter(|o| o.assembly_id() == group) {
                    ids.extend(self.drain_ids_touching(obj.id));
                }
                (group, ids)
            })
            .collect();
        if holes.iter().any(|(_, ids)| !ids.is_empty()) {
            // Holes placed on the plate move too, so the whole plate goes
            // back on undo.
            self.push_undo(self.plate_snapshot());
        } else {
            let prior = self
                .objects
                .iter()
                .map(|obj| (obj.id, [obj.position, obj.rotation_deg, obj.scale]))
                .collect();
            self.push_undo(Undo::Placed(prior));
        }
        for (group, delta) in moves {
            let delta = delta.extend(0.0);
            for obj in &mut self.objects {
                if obj.assembly_id() == group {
                    obj.position += delta;
                }
            }
            let ids = holes
                .iter()
                .find(|(g, _)| *g == group)
                .map(|(_, ids)| ids.as_slice())
                .unwrap_or(&[]);
            for drain in &mut self.drains {
                if ids.contains(&drain.id) {
                    drain.origin += delta;
                }
            }
        }
        self.touch_xform();
        left
    }

    /// Whether a printed part reaches past the plate or above the build
    /// height. A cut-out only takes material away, so it may poke out.
    pub fn outside_plate(&self, plate: Vec3) -> bool {
        // A model set aside wholly past the edges waits there on purpose.
        let aside = self.aside_groups();
        self.objects.iter().any(|obj| {
            obj.kind != VolumeKind::Negative
                && !aside.contains(&obj.assembly_id())
                && self.placed_bounds(obj).is_some_and(|(min, max)| {
                    min.x < -0.05
                        || min.y < -0.05
                        || max.x > plate.x + 0.05
                        || max.y > plate.y + 0.05
                        || max.z > plate.z + 0.05
                        || min.z < -0.05
                })
        })
    }

    /// Grow supports on the selected model only. Hand-placed tips stay and
    /// the automatic ones fill around them. Returns false when nothing is
    /// selected or the model needs no support.
    pub fn add_auto_supports(&mut self) -> bool {
        self.grow_supports(false) > 0
    }

    /// Add tips only where the selected model is still unsupported, keeping
    /// every tip that is already there. Returns how many were added.
    pub fn fill_support_gaps(&mut self) -> usize {
        self.grow_supports(true)
    }

    /// Add continuous, closely spaced tips along every sharp downward-facing
    /// edge of the selected model (for sharp-edged parts, bases and blades).
    /// Returns how many tips were added.
    pub fn add_edge_supports(
        &mut self,
        spacing_mm: f32,
        min_angle_deg: f32,
        tip_size: TipSize,
    ) -> usize {
        let Some(id) = self.edit_target() else {
            return 0;
        };
        let id = self.owner(id);
        let Some(profile) = self.object(id).map(|obj| obj.support) else {
            return 0;
        };
        if self.object(id).map(|o| o.kind) == Some(VolumeKind::Negative) {
            return 0;
        }
        let list = self.supports.clone();
        let previous = self.raise_bottom(id, profile.lift_mm.max(0.0));
        let Some(obj) = self.object(id) else {
            return 0;
        };
        let kept: Vec<Vec3> = self
            .supports
            .iter()
            .filter(|s| s.object_id == id)
            .map(|s| self.support_world(s).0)
            .collect();
        let topo = self.topology(obj);
        let (_, bvh) = self.shape(obj);
        let spots = supports::detect::sharp_edge_candidates(
            &topo,
            &profile.style,
            0.0,
            spacing_mm,
            min_angle_deg,
        );
        let spots = Self::painted_spots(obj, &bvh, &profile.style, spots);
        let mouths: Vec<(Vec3, f32)> = self
            .drains
            .iter()
            .map(|drain| {
                let reach = drain.radius_mm.max(drain.inner_radius()) + holes::TIP_CLEARANCE_MM;
                (self.drain_world(drain).0, reach)
            })
            .collect();
        let spots: Vec<_> = spots
            .into_iter()
            .filter(|spot| mouths.iter().all(|(m, r)| spot.pos.distance(*m) >= *r))
            .collect();
        let picked = supports::detect::select_filtered(&spots, &kept, |s| {
            !supports::detect::is_buried(s, &bvh, BURIED_GAP_MM)
        });
        let mat = Self::matrix(obj);
        let mut fresh = Vec::with_capacity(picked.len());
        for spot in &picked {
            let (p, n) = to_local(mat, spot.pos, spot.normal);
            let sid = self.alloc();
            fresh.push(Support::new_local(sid, id, p, n, tip_size, false));
        }
        if fresh.is_empty() {
            if let Some(position) = previous
                && let Some(obj) = self.object_mut(id)
            {
                obj.position = position;
            }
            return 0;
        }
        let mut lifted = Vec::new();
        if let Some(position) = previous {
            lifted.push((id, position));
        }
        let added = fresh.len();
        self.supports.extend(fresh);
        self.push_undo(Undo::Supports {
            list,
            lifted,
            fins: Vec::new(),
        });
        self.touch();
        added
    }

    /// Starts a paint stroke on a model, so the whole stroke undoes in one step.
    pub fn begin_paint(&mut self, id: u64) {
        let Some(obj) = self.object(id) else {
            return;
        };
        let before = Undo::Paint {
            id,
            paint: obj.paint.clone(),
            texture: obj.texture,
        };
        self.stroke = Some(PaintStroke {
            id,
            before: Some(before),
        });
    }

    /// Ends the paint stroke. One that changed nothing leaves no undo step.
    pub fn end_paint(&mut self) {
        if self.stroke.take().is_some() {
            self.changed = self.changed.wrapping_add(1);
        }
    }

    /// The model being painted, while a stroke is under way.
    pub fn painting(&self) -> Option<u64> {
        self.stroke.as_ref().map(|s| s.id)
    }

    /// Runs one change to a model's paint or texture. A change inside a
    /// stroke shares the stroke's undo step; any other gets its own.
    fn edit_paint(&mut self, id: u64, change: impl FnOnce(&mut Object) -> bool) -> bool {
        let in_stroke = self.stroke.as_ref().is_some_and(|s| s.id == id);
        // Outside a stroke the copy for undo is taken first. Inside one the
        // stroke already holds it, so the paint is not copied on every dab.
        let before = if in_stroke {
            None
        } else {
            let Some(obj) = self.object(id) else {
                return false;
            };
            Some(Undo::Paint {
                id,
                paint: obj.paint.clone(),
                texture: obj.texture,
            })
        };
        let Some(obj) = self.object_mut(id) else {
            return false;
        };
        let changed = change(obj);
        if obj.paint.as_ref().is_some_and(|p| p.is_empty()) {
            obj.paint = None;
        }
        if !changed {
            return false;
        }
        obj.paint_rev = next_mesh_rev();
        let step = match &mut self.stroke {
            Some(stroke) if stroke.id == id => stroke.before.take(),
            _ => before,
        };
        if let Some(step) = step {
            self.push_undo(step);
        }
        self.changed = self.changed.wrapping_add(1);
        true
    }

    /// Paints a round dab `radius` millimetres across, centred at `center`
    /// on the plate, setting the paint bits `mask` to `value`.
    pub fn paint_dab(&mut self, id: u64, center: Vec3, radius: f32, mask: u8, value: u8) -> bool {
        let Some(obj) = self.object(id) else {
            return false;
        };
        let place = Self::matrix(obj);
        let (_, bvh) = self.shape(obj);
        let mut near = Vec::new();
        bvh.triangles_near(center, radius, &mut near);
        let Some((_, _, seed, _)) = bvh.closest_point(center, radius) else {
            return false;
        };
        // Only the surface joined to the spot under the brush, so a dab on
        // a thin wall does not come through on its far side.
        let near = paint::joined(&obj.mesh, &near, seed);
        self.edit_paint(id, |obj| {
            let mesh = &obj.mesh;
            let paint = Arc::make_mut(obj.paint.get_or_insert_with(|| Arc::new(Paint::new(mesh))));
            paint.brush_faces(mesh, &near, place, center, radius, mask, value)
        })
    }

    /// Paints the smooth patch around `face`: every face joined to it whose
    /// normal turns less than `angle_deg` from its own.
    pub fn paint_fill(&mut self, id: u64, face: u32, angle_deg: f32, mask: u8, value: u8) -> bool {
        let Some(obj) = self.object(id) else {
            return false;
        };
        let links = self.links(obj);
        let faces = paint::similar_faces(&obj.mesh, &links, face, angle_deg);
        self.paint_faces(id, &faces, mask, value)
    }

    /// The faces a smart fill from `face` would paint.
    pub fn fill_patch(&self, id: u64, face: u32, angle_deg: f32) -> Vec<u32> {
        let Some(obj) = self.object(id) else {
            return Vec::new();
        };
        paint::similar_faces(&obj.mesh, &self.links(obj), face, angle_deg)
    }

    fn links(&self, obj: &Object) -> Arc<paint::Links> {
        if let Some((rev, links)) = self.cache.borrow().links.get(&obj.id)
            && *rev == obj.mesh_rev
        {
            return Arc::clone(links);
        }
        let links = Arc::new(paint::Links::build(&obj.mesh));
        self.cache
            .borrow_mut()
            .links
            .insert(obj.id, (obj.mesh_rev, Arc::clone(&links)));
        links
    }

    /// Paints the whole model.
    pub fn paint_all(&mut self, id: u64, mask: u8, value: u8) -> bool {
        let Some(obj) = self.object(id) else {
            return false;
        };
        let faces: Vec<u32> = (0..obj.mesh.triangle_count() as u32).collect();
        self.paint_faces(id, &faces, mask, value)
    }

    /// Paints whole faces of a model.
    pub fn paint_faces(&mut self, id: u64, faces: &[u32], mask: u8, value: u8) -> bool {
        self.edit_paint(id, |obj| {
            let mesh = &obj.mesh;
            let paint = Arc::make_mut(obj.paint.get_or_insert_with(|| Arc::new(Paint::new(mesh))));
            paint.fill(mesh, faces, mask, value)
        })
    }

    /// Takes the paint bits `mask` off a whole model.
    pub fn clear_paint(&mut self, id: u64, mask: u8) -> bool {
        self.edit_paint(id, |obj| match obj.paint.as_mut() {
            Some(paint) => Arc::make_mut(paint).clear(mask),
            None => false,
        })
    }

    /// Changes how a model's painted texture looks. A slider drag calls
    /// [`Document::remember_paint`] once first, so the drag undoes in one step.
    pub fn set_texture(&mut self, id: u64, texture: Texture) -> bool {
        let Some(obj) = self.object_mut(id) else {
            return false;
        };
        if obj.texture == texture {
            return false;
        }
        obj.texture = texture;
        self.changed = self.changed.wrapping_add(1);
        true
    }

    /// An undo step for a model's paint and texture as they are now.
    pub fn remember_paint(&mut self, id: u64) {
        if let Some(obj) = self.object(id) {
            let step = Undo::Paint {
                id,
                paint: obj.paint.clone(),
                texture: obj.texture,
            };
            self.push_undo(step);
        }
    }

    /// The paint on the model at plate point `p`, which lies on its surface.
    fn paint_at(obj: &Object, paint: &Paint, bvh: &crate::bvh::Bvh, inverse: Mat4, p: Vec3) -> u8 {
        let Some((_, q, face, _)) = bvh.closest_point(p, 0.5) else {
            return 0;
        };
        let Some(t) = obj
            .mesh
            .indices
            .get(face as usize * 3..face as usize * 3 + 3)
        else {
            return 0;
        };
        let tri = [0, 1, 2].map(|k| Vec3::from_array(obj.mesh.vertices[t[k] as usize]));
        paint.state_at(face, tri, inverse.transform_point3(q))
    }

    /// Tip candidates after the model's support paint: none on blocked
    /// areas, and extra ones over the areas painted to need support.
    fn painted_spots(
        obj: &Object,
        bvh: &crate::bvh::Bvh,
        style: &SupportStyle,
        spots: Vec<supports::detect::Spot>,
    ) -> Vec<supports::detect::Spot> {
        use supports::detect::{Reason, Spot, face_spacing};
        let Some(paint) = obj.painted(paint::SUPPORTS) else {
            return spots;
        };
        let place = Self::matrix(obj);
        let inverse = place.inverse();
        let mut out: Vec<Spot> = if paint.has(paint::BLOCK) {
            spots
                .into_iter()
                .filter(|s| Self::paint_at(obj, paint, bvh, inverse, s.pos) & paint::BLOCK == 0)
                .collect()
        } else {
            spots
        };
        let mirrored = place.determinant() < 0.0;
        let style = style.sanitized();
        paint.pieces(&obj.mesh, paint::ENFORCE, |tri, _, _| {
            let w = tri.map(|p| place.transform_point3(p));
            let mut n = (w[1] - w[0]).cross(w[2] - w[0]);
            if mirrored {
                n = -n;
            }
            let Some(n) = n.try_normalize() else {
                return;
            };
            // A tip comes from below: a face turned up cannot take one.
            if n.z > 0.1 {
                return;
            }
            let spacing = face_spacing(n, &style);
            sample_triangle(w, spacing * 0.5, 0, &mut |pos| {
                out.push(Spot {
                    pos,
                    normal: n,
                    reason: Reason::Painted,
                    radius: spacing,
                });
            });
        });
        out
    }

    fn grow_supports(&mut self, keep_auto: bool) -> usize {
        let Some(id) = self.edit_target() else {
            return 0;
        };
        let id = self.owner(id);
        let Some(profile) = self.object(id).map(|obj| obj.support) else {
            return 0;
        };
        if self.object(id).map(|o| o.kind) == Some(VolumeKind::Negative) {
            return 0;
        }
        self.mend_for_supports(id);
        let list = self.supports.clone();
        let previous = self.raise_bottom(id, profile.lift_mm.max(0.0));
        // Slicing the model alone for its islands takes a while on a big
        // one. It needs only the model as it now stands, so it runs beside
        // the search for the rest of the tips.
        let (known, checking) = match self.islands_or_work(id) {
            Some(Ok(found)) => (Some(found), None),
            Some(Err(work)) => {
                let stop = Arc::clone(&work.stop);
                let thread = std::thread::spawn(move || crate::in_work_pool(move || work.run()));
                (None, Some((stop, thread)))
            }
            None => (None, None),
        };
        let give_up = |checking: Option<(Arc<std::sync::atomic::AtomicBool>, _)>| {
            if let Some((stop, _)) = checking {
                stop.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        };
        let Some(obj) = self.object(id) else {
            give_up(checking);
            return 0;
        };
        let kept: Vec<Vec3> = self
            .supports
            .iter()
            .filter(|s| s.object_id == id && (keep_auto || s.manual))
            .map(|s| self.support_world(s).0)
            .collect();
        let (_, bvh) = self.shape(obj);
        let spots = self.wanted_spots(obj).as_ref().clone();
        let spots = Self::painted_spots(obj, &bvh, &profile.style, spots);
        // A tip on a hole's mouth would be cut away with the hole.
        let mouths: Vec<(Vec3, f32)> = self
            .drains
            .iter()
            .map(|drain| {
                let reach = drain.radius_mm.max(drain.inner_radius()) + holes::TIP_CLEARANCE_MM;
                (self.drain_world(drain).0, reach)
            })
            .collect();
        let spots: Vec<_> = spots
            .into_iter()
            .filter(|spot| mouths.iter().all(|(m, r)| spot.pos.distance(*m) >= *r))
            .collect();
        let picked = supports::detect::select_filtered(&spots, &kept, |s| {
            !supports::detect::is_buried(s, &bvh, BURIED_GAP_MM)
        });
        let mat = Self::matrix(obj);
        let mut fresh = Vec::with_capacity(picked.len());
        // Tips that hold an island stay where they are: anywhere else the
        // island would start in mid-air after all.
        let mut islands = HashSet::new();
        for spot in &picked {
            let (p, n) = to_local(mat, spot.pos, spot.normal);
            let sid = self.alloc();
            let mut tip = Support::new_local(sid, id, p, n, TipSize::Normal, false);
            if spot.reason == supports::detect::Reason::Island {
                islands.insert(sid);
                tip.island = true;
            }
            fresh.push(tip);
        }
        let had_auto = self.supports.iter().any(|s| s.object_id == id && !s.manual);
        if fresh.is_empty() && (keep_auto || !had_auto) {
            give_up(checking);
            if let Some(position) = previous
                && let Some(obj) = self.object_mut(id)
            {
                obj.position = position;
            }
            return 0;
        }
        let mut lifted = Vec::new();
        if let Some(position) = previous {
            lifted.push((id, position));
        }
        if !keep_auto {
            self.supports.retain(|s| s.object_id != id || s.manual);
        }
        let added = fresh.len();
        let fresh_ids: HashSet<u64> = fresh.iter().map(|s| s.id).collect();
        self.supports.extend(fresh);
        let movable: HashSet<u64> = fresh_ids.difference(&islands).copied().collect();
        self.move_stuck_tips(id, &spots, &movable);
        if !profile.platform_only {
            // A tip with no way down is dropped, unless it holds an island:
            // that one stays, drawn red, so the island is not hidden.
            let still_failed: HashSet<u64> = self
                .failed_tips_of(id)
                .into_iter()
                .filter(|sid| movable.contains(sid))
                .collect();
            if !still_failed.is_empty() {
                self.supports.retain(|s| !still_failed.contains(&s.id));
            }
        }
        let found = match checking {
            Some((_, thread)) => match thread.join().ok().flatten() {
                Some(made) => self.keep_islands(id, made),
                None => self.model_islands(id),
            },
            None => known,
        };
        let held = found.map_or(0, |found| self.hold_slice_islands(id, &found));
        self.push_undo(Undo::Supports {
            list,
            lifted,
            fins: Vec::new(),
        });
        self.touch();
        (added + held).max(1)
    }

    /// The islands a slice of model `id` alone finds on the printer in
    /// [`Document::print`], kept until the model, its place, the printer or
    /// the layers change. None when the printer is not known.
    pub fn model_islands(&self, id: u64) -> Option<Arc<Vec<crate::slice::Island>>> {
        match self.islands_or_work(id)? {
            Ok(found) => Some(found),
            Err(work) => self.keep_islands(id, work.run()?),
        }
    }

    /// Keeps islands found by [`IslandsWork`] for model `id`.
    fn keep_islands(
        &self,
        id: u64,
        (key, found): (u64, Arc<Vec<crate::slice::Island>>),
    ) -> Option<Arc<Vec<crate::slice::Island>>> {
        self.cache
            .borrow_mut()
            .islands
            .insert(id, (key, Arc::clone(&found)));
        Some(found)
    }

    /// The islands of model `id` if they are known for how it stands, or
    /// else the work of finding them, which can run on any thread.
    fn islands_or_work(
        &self,
        id: u64,
    ) -> Option<Result<Arc<Vec<crate::slice::Island>>, IslandsWork>> {
        let (machine, settings) = self.print.as_ref()?;
        let group = self.object(id)?.assembly_id();
        let solids = self.group_solids(group);
        if solids.is_empty() {
            return Some(Ok(Arc::new(Vec::new())));
        }
        let mut h = supports::Fnv::new();
        for solid in &solids {
            h.u64(solid.vertices.len() as u64);
            h.u64(solid.indices.len() as u64);
            h.u64(solid.negative as u64 | (solid.watertight as u64) << 1);
            if let Some(hollow) = &solid.hollow {
                for v in [
                    hollow.wall_mm,
                    hollow.bottom_cap_mm,
                    hollow.top_cap_mm,
                    hollow.infill_spacing_mm,
                    hollow.infill_thickness_mm,
                ] {
                    h.f32(v);
                }
            }
            let step = (solid.vertices.len() / 4096).max(1);
            for v in solid.vertices.iter().step_by(step) {
                h.vec3(Vec3::from_array(*v));
            }
        }
        h.u64(machine.res_x as u64);
        h.u64(machine.res_y as u64);
        h.f32(machine.pixel_um);
        h.f32(machine.pixel_um_y);
        h.u64(
            machine.mirror_x as u64
                | (machine.mirror_y as u64) << 1
                | (machine.rotate_180 as u64) << 2,
        );
        let s = settings.sanitized();
        for v in [
            s.layer_mm,
            s.min_layer_mm,
            s.max_layer_mm,
            s.layer_detail,
            s.xy_offset_mm,
            s.elephant_foot_mm,
            s.elephant_foot_inner_mm,
            s.elephant_foot_dim_pct,
            s.elephant_foot_min_wall_mm,
            s.aa_gamma,
            s.exposure_s,
            s.bottom_exposure_s,
            s.shrink_xy_pct,
            s.shrink_z_pct,
        ] {
            h.f32(v);
        }
        h.u64(
            s.variable_layers as u64
                | (s.fill_voids as u64) << 1
                | (s.aa_exclude_bottom as u64) << 2
                | (s.blur_smooth as u64) << 3
                | (s.elephant_foot_exclude_supports as u64) << 4
                | (s.aa_exclude_supports as u64) << 5,
        );
        h.u64(s.anti_alias as u64);
        h.u64(s.bottom_layers as u64);
        h.u64(s.transition_layers as u64);
        h.u64(s.image_blur as u64);
        h.u64(
            s.aa_gray_floor as u64
                | (s.aa_heal_cutoff as u64) << 8
                | (s.image_gray_pct as u64) << 16
                | (s.elephant_foot_mode as u64) << 24
                | (s.elephant_foot_taper as u64) << 32
                | (s.elephant_foot_layers as u64) << 40,
        );
        let key = h.finish();
        if let Some((k, found)) = self.cache.borrow().islands.get(&id)
            && *k == key
        {
            return Some(Ok(Arc::clone(found)));
        }
        Some(Err(IslandsWork {
            key,
            solids,
            machine: *machine,
            settings: s,
            stop: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }))
    }

    /// Tips under the islands a slice of model `id` alone still finds where
    /// none of its tips holds them: the few the low-point sweep cannot see,
    /// where a thin fin, a fine point or a flaw in the mesh shows on one
    /// layer and not the one below. Returns how many tips it added.
    fn hold_slice_islands(&mut self, id: u64, found: &[crate::slice::Island]) -> usize {
        let Some((machine, settings)) = self.print.clone() else {
            return 0;
        };
        let Some(obj) = self.object(id) else {
            return 0;
        };
        let style = obj.support.style.sanitized();
        let reach = (style.contact_mm * 0.5).max(0.05);
        let (_, bvh) = self.shape(obj);
        let mat = Self::matrix(obj);
        let px_area = machine.pixel_mm() * machine.pixel_mm_y();
        let layer = settings.finest_layer_mm();
        let tips: Vec<Vec3> = self
            .supports
            .iter()
            .filter(|s| s.object_id == id)
            .map(|s| self.support_world(s).0)
            .collect();
        let mut fresh: Vec<(Vec3, Vec3)> = Vec::new();
        for isl in found.iter() {
            let at = Vec3::new(isl.x_mm, isl.y_mm, isl.z_mm);
            let size = (isl.area_px as f32 * px_area / std::f32::consts::PI).sqrt();
            // A tip holds the island when its contact sits under the
            // island's first layer, within the island and the contact's
            // own width of its middle.
            let held = tips.iter().chain(fresh.iter().map(|(p, _)| p)).any(|p| {
                glam::Vec2::new(p.x - at.x, p.y - at.y).length() <= size + reach + 0.05
                    && p.z <= at.z + 0.05
                    && p.z >= at.z - layer * 1.5 - style.contact_depth
            });
            if held {
                continue;
            }
            // The model's surface under the island's middle, half a layer
            // down, where its lowest pixels come from.
            let Some((_, q, _, n)) = bvh.closest_point(at - Vec3::Z * (layer * 0.5), 1.0) else {
                continue;
            };
            // A tip comes from below: on a face that looks up, the island is
            // the thin edge just beside it, so the tip points straight down.
            let n = if n.z < -0.2 { n } else { -Vec3::Z };
            fresh.push((q, n));
        }
        // An island tip with no way down that the slice sees no island at
        // stood on a face inside the model, such as a part's hidden side:
        // it holds nothing, and would only be drawn red.
        let near_island = |p: Vec3| {
            found.iter().any(|isl| {
                let size = (isl.area_px as f32 * px_area / std::f32::consts::PI).sqrt();
                glam::Vec2::new(p.x - isl.x_mm, p.y - isl.y_mm).length() <= size + reach + 0.5
                    && p.z <= isl.z_mm + 0.1
                    && p.z >= isl.z_mm - layer * 3.0 - 0.5
            })
        };
        let stray: HashSet<u64> = self
            .failed_tips_of(id)
            .into_iter()
            .filter(|sid| {
                self.supports
                    .iter()
                    .find(|s| s.id == *sid)
                    .is_some_and(|s| s.island && !s.manual && !near_island(self.support_world(s).0))
            })
            .collect();
        self.supports.retain(|s| !stray.contains(&s.id));
        let added = fresh.len();
        for (p, n) in fresh {
            let (lp, ln) = to_local(mat, p, n);
            let sid = self.alloc();
            let mut tip = Support::new_local(sid, id, lp, ln, TipSize::Normal, false);
            tip.island = true;
            self.supports.push(tip);
        }
        added
    }

    /// Automatic supports for models `ids`, to work out away from the
    /// window: a copy of the models and all a pass needs. Run it on any
    /// thread, then give what it made to [`Document::take_supports`].
    pub fn support_job(&self, ids: &[u64], keep_auto: bool, prepare: Prepare) -> SupportJob {
        let mut doc = self.empty_like();
        let mut owners: Vec<u64> = Vec::new();
        for &id in ids {
            let owner = self.owner(id);
            if !owners.contains(&owner) {
                owners.push(owner);
            }
        }
        let groups: HashSet<u64> = owners
            .iter()
            .filter_map(|&id| self.object(id).map(|o| o.assembly_id()))
            .collect();
        doc.objects = self
            .objects
            .iter()
            .filter(|o| groups.contains(&o.assembly_id()))
            .cloned()
            .collect();
        let copied: HashSet<u64> = doc.objects.iter().map(|o| o.id).collect();
        doc.supports = self
            .supports
            .iter()
            .filter(|s| copied.contains(&s.object_id))
            .copied()
            .collect();
        doc.drains = self.drains.clone();
        doc.next_id = self.next_id;
        {
            let from = self.cache.borrow();
            let mut to = doc.cache.borrow_mut();
            for id in &copied {
                if let Some(shape) = from.shapes.get(id) {
                    to.shapes.insert(*id, shape.clone());
                }
                if let Some(entry) = from.closed.get(id) {
                    to.closed.insert(*id, *entry);
                }
                if let Some(entry) = from.textured.get(id) {
                    to.textured.insert(*id, entry.clone());
                }
                if let Some(entry) = from.islands.get(id) {
                    to.islands.insert(*id, entry.clone());
                }
                if let Some(entry) = from.spots.get(id) {
                    to.spots.insert(*id, entry.clone());
                }
            }
            to.mended = from.mended.clone();
        }
        SupportJob {
            doc,
            ids: owners,
            keep_auto,
            prepare,
            changed: self.changed,
        }
    }

    /// Takes what a [`SupportJob`] made onto the plate, as the same steps
    /// to undo as a pass in the window: the models it mended or turned,
    /// then the supports. False, and nothing changes, when the plate
    /// changed while the job ran.
    pub fn take_supports(&mut self, made: SupportsMade) -> bool {
        if made.changed != self.changed {
            return false;
        }
        let SupportsMade { doc: job, .. } = made;
        let copied: HashSet<u64> = job.objects.iter().map(|o| o.id).collect();
        let before = self.supports.clone();
        let mut lifted = Vec::new();
        let job_cache = job.cache.into_inner();
        for done in job.objects {
            let Some(index) = self.objects.iter().position(|o| o.id == done.id) else {
                continue;
            };
            let was = &self.objects[index];
            let reshaped = was.mesh_rev != done.mesh_rev
                || was.rotation_deg != done.rotation_deg
                || was.scale != done.scale
                || was.support.raft != done.support.raft;
            if reshaped {
                self.push_undo(Undo::Object(Box::new(was.clone())));
            } else if was.position != done.position {
                lifted.push((was.id, was.position));
            }
            self.objects[index] = done;
        }
        self.push_undo(Undo::Supports {
            list: before,
            lifted,
            fins: Vec::new(),
        });
        self.supports.retain(|s| !copied.contains(&s.object_id));
        self.supports.extend(job.supports);
        self.next_id = self.next_id.max(job.next_id);
        {
            // What the job worked out holds for the plate too: its shapes,
            // routes and island checks are for these models as they now are.
            let mut cache = self.cache.borrow_mut();
            for id in &copied {
                for (to, from) in [(&mut cache.shapes, &job_cache.shapes)] {
                    if let Some(entry) = from.get(id) {
                        to.insert(*id, entry.clone());
                    }
                }
                if let Some(entry) = job_cache.routes.get(id) {
                    cache.routes.insert(*id, Arc::clone(entry));
                }
                if let Some(entry) = job_cache.closed.get(id) {
                    cache.closed.insert(*id, *entry);
                }
                if let Some(entry) = job_cache.islands.get(id) {
                    cache.islands.insert(*id, entry.clone());
                }
                if let Some(entry) = job_cache.spots.get(id) {
                    cache.spots.insert(*id, entry.clone());
                }
                if let Some(entry) = job_cache.textured.get(id) {
                    cache.textured.insert(*id, entry.clone());
                }
            }
            cache.mended.extend(job_cache.mended);
        }
        self.touch();
        true
    }

    /// New tips that found no way down move to the nearest spot on offer
    /// that has one, and that keeps clear of the other tips, so a fresh set
    /// of supports needs no clean-up by hand. A tip with nowhere better to
    /// go stays, drawn red.
    fn move_stuck_tips(&mut self, id: u64, spots: &[supports::detect::Spot], fresh: &HashSet<u64>) {
        let Some(obj) = self.object(id) else {
            return;
        };
        let (_, bvh) = self.shape(obj);
        let params = route_params(&obj.support);
        let mat = Self::matrix(obj);
        // Route only (skip full support meshing & raft build until tips settle).
        let tips: Vec<supports::TipIn> = self
            .supports
            .iter()
            .filter(|s| s.object_id == id)
            .map(|s| {
                let (pos, normal) = self.support_world(s);
                supports::TipIn {
                    id: s.id,
                    pos,
                    normal,
                    size: s.tip,
                    island: s.island,
                }
            })
            .collect();
        let initial = supports::route::route(&tips, &bvh, &params);
        let stuck_set: HashSet<u64> = initial
            .failed
            .iter()
            .copied()
            .filter(|sid| fresh.contains(sid))
            .collect();
        if stuck_set.is_empty() {
            return;
        }
        // Up to two spacings away: a tip that moves that far still holds
        // more than one that prints nothing.
        let reach = (params.style.spacing_mm * 2.0).clamp(1.0, 6.0);
        let cell = reach.max(1.0);
        let key = |p: Vec3| -> (i32, i32, i32) {
            (
                (p.x / cell).floor() as i32,
                (p.y / cell).floor() as i32,
                (p.z / cell).floor() as i32,
            )
        };
        let mut spot_grid: HashMap<(i32, i32, i32), Vec<usize>> = HashMap::new();
        for (idx, spot) in spots.iter().enumerate() {
            spot_grid.entry(key(spot.pos)).or_default().push(idx);
        }
        let mut other_grid: HashMap<(i32, i32, i32), Vec<Vec3>> = HashMap::new();
        for s in self
            .supports
            .iter()
            .filter(|s| s.object_id == id && !stuck_set.contains(&s.id))
        {
            let p = self.support_world(s).0;
            other_grid.entry(key(p)).or_default().push(p);
        }
        let tip_map: HashMap<u64, Support> = self
            .supports
            .iter()
            .filter(|s| stuck_set.contains(&s.id))
            .map(|&s| (s.id, s))
            .collect();
        use rayon::prelude::*;
        let mut probe_params = params;
        probe_params.braces = false;
        let stuck_tips: Vec<(u64, Support, Vec3)> = initial
            .failed
            .iter()
            .copied()
            .filter(|sid| fresh.contains(sid))
            .take(64)
            .filter_map(|sid| {
                let tip = *tip_map.get(&sid)?;
                let at = self.support_world(&tip).0;
                Some((sid, tip, at))
            })
            .collect();
        let candidates_per_tip: Vec<(u64, Option<supports::detect::Spot>)> = stuck_tips
            .par_iter()
            .map(|&(sid, tip, at)| {
                let (cx, cy, cz) = key(at);
                let mut near: Vec<(f32, &supports::detect::Spot)> = Vec::new();
                for dx in -1..=1 {
                    for dy in -1..=1 {
                        for dz in -1..=1 {
                            if let Some(bucket) = spot_grid.get(&(cx + dx, cy + dy, cz + dz)) {
                                for &idx in bucket {
                                    let spot = &spots[idx];
                                    let d = spot.pos.distance(at);
                                    if d > 1e-3 && d <= reach {
                                        near.push((d, spot));
                                    }
                                }
                            }
                        }
                    }
                }
                near.sort_by(|a, b| a.0.total_cmp(&b.0));
                let found = near.into_iter().take(6).map(|(_, s)| *s).find(|spot| {
                    let (sx, sy, sz) = key(spot.pos);
                    let min_r2 = (spot.radius * 0.5).powi(2);
                    for dx in -1..=1 {
                        for dy in -1..=1 {
                            for dz in -1..=1 {
                                if let Some(bucket) = other_grid.get(&(sx + dx, sy + dy, sz + dz))
                                    && bucket
                                        .iter()
                                        .any(|o| (*o - spot.pos).length_squared() < min_r2)
                                {
                                    return false;
                                }
                            }
                        }
                    }
                    !supports::detect::is_buried(spot, &bvh, BURIED_GAP_MM)
                        && supports::route::route(
                            &[supports::TipIn {
                                id: sid,
                                pos: spot.pos,
                                normal: spot.normal,
                                size: tip.tip,
                                island: false,
                            }],
                            &bvh,
                            &probe_params,
                        )
                        .failed
                        .is_empty()
                });
                (sid, found)
            })
            .collect();
        let mut moves = Vec::new();
        for (sid, found) in candidates_per_tip {
            if let Some(spot) = found {
                let (sx, sy, sz) = key(spot.pos);
                let min_r2 = (spot.radius * 0.5).powi(2);
                let mut clear = true;
                'check: for dx in -1..=1 {
                    for dy in -1..=1 {
                        for dz in -1..=1 {
                            if let Some(bucket) = other_grid.get(&(sx + dx, sy + dy, sz + dz))
                                && bucket
                                    .iter()
                                    .any(|o| (*o - spot.pos).length_squared() < min_r2)
                            {
                                clear = false;
                                break 'check;
                            }
                        }
                    }
                }
                if clear {
                    other_grid.entry(key(spot.pos)).or_default().push(spot.pos);
                    moves.push((sid, to_local(mat, spot.pos, spot.normal)));
                }
            }
        }
        for (sid, (p, n)) in moves {
            if let Some(slot) = self.supports.iter_mut().find(|s| s.id == sid) {
                *slot = Support::new_local(sid, id, p, n, slot.tip, false);
            }
        }
    }

    /// Remember the support list once, so a drag can move many times and still undo in one step.
    pub fn remember_supports(&mut self) {
        self.push_undo(Undo::Supports {
            list: self.supports.clone(),
            lifted: Vec::new(),
            fins: Vec::new(),
        });
    }

    /// A tip's contact point and outward normal on the plate.
    pub fn support_world(&self, support: &Support) -> (Vec3, Vec3) {
        if !support.local {
            return (support.point(), support.normal());
        }
        match self.object(support.object_id) {
            Some(obj) => to_world(Self::matrix(obj), support.point(), support.normal()),
            None => (support.point(), support.normal()),
        }
    }

    /// The support tip closest to the ray, within `radius` millimetres and
    /// no farther along the ray than `max_t`.
    pub fn support_near_ray(
        &self,
        origin: Vec3,
        dir: Vec3,
        radius: f32,
        max_t: f32,
    ) -> Option<u64> {
        let mut best: Option<(f32, u64)> = None;
        let limit = radius.max(0.0) * radius.max(0.0);
        for support in &self.supports {
            let (tip, _) = self.support_world(support);
            let along = (tip - origin).dot(dir);
            if along < 0.0 || along > max_t {
                continue;
            }
            let closest = origin + dir * along;
            let dist2 = (tip - closest).length_squared();
            if dist2 <= limit && best.map(|(old, _)| dist2 < old).unwrap_or(true) {
                best = Some((dist2, support.id));
            }
        }
        best.map(|(_, id)| id)
    }

    /// The fin drawn by hand whose wall this ray meets, no further than
    /// `max_t` along it: the point of the fin nearest to where.
    pub fn fin_near_ray(&self, origin: Vec3, dir: Vec3, max_t: f32) -> Option<u64> {
        let mut best: Option<(f32, u64)> = None;
        for obj in &self.objects {
            for fin in self.fins_of(obj.id) {
                let points: Vec<(u64, Vec3)> = fin
                    .iter()
                    .filter_map(|id| self.supports.iter().find(|s| s.id == *id))
                    .map(|s| (s.id, self.support_world(s).0))
                    .collect();
                for pair in points.windows(2) {
                    let [(ida, a), (idb, b)] = [pair[0], pair[1]];
                    // Seen from above, where the ray crosses the wall.
                    let (along, way) = ((b - a).truncate(), dir.truncate());
                    let square = way.perp_dot(along);
                    if square.abs() < 1e-6 {
                        continue;
                    }
                    let to = (a - origin).truncate();
                    let (t, s) = (to.perp_dot(along) / square, to.perp_dot(way) / square);
                    let z = origin.z + dir.z * t;
                    let on_wall = (0.0..=1.0).contains(&s) && z >= 0.0 && z <= a.lerp(b, s).z;
                    if on_wall && t > 0.0 && t <= max_t && best.is_none_or(|(old, _)| t < old) {
                        best = Some((t, if s < 0.5 { ida } else { idb }));
                    }
                }
            }
        }
        best.map(|(_, id)| id)
    }

    /// Where a tip would land on its model if moved to this plate column:
    /// the underside surface nearest its current height.
    fn seat_in_column(&self, id: u64, x: f32, y: f32) -> Option<(Vec3, Vec3)> {
        let current = self.supports.iter().find(|s| s.id == id)?;
        let obj = self.object(current.object_id)?;
        let (now, _) = self.support_world(current);
        let (_, bvh) = self.shape(obj);
        let (_, hi) = bvh.bounds()?;
        let mut hits = Vec::new();
        bvh.ray_all(
            Vec3::new(x, y, hi.z + 1.0),
            -Vec3::Z,
            hi.z + 1.0 - (bvh.bounds()?.0.z - 1.0),
            &mut hits,
        );
        hits.into_iter()
            .filter(|h| h.normal.z < UP_FACING)
            .min_by(|a, b| {
                (a.point.z - now.z)
                    .abs()
                    .total_cmp(&(b.point.z - now.z).abs())
            })
            .map(|h| (h.point, h.normal))
    }

    /// True when this plate column has an underside of the tip's own model.
    pub fn tip_can_land(&self, id: u64, x: f32, y: f32) -> bool {
        self.seat_in_column(id, x, y).is_some()
    }

    /// Move one tip to a new plate column and seat it on the underside there.
    /// The caller records undo. A miss leaves the tip where it was.
    pub fn reseat_support(&mut self, id: u64, x: f32, y: f32) -> bool {
        let Some((p, n)) = self.seat_in_column(id, x, y) else {
            return false;
        };
        self.place_existing(id, p, n)
    }

    fn place_existing(&mut self, id: u64, p: Vec3, n: Vec3) -> bool {
        let Some(current) = self.supports.iter().find(|s| s.id == id).copied() else {
            return false;
        };
        let Some(obj) = self.object(current.object_id) else {
            return false;
        };
        let (lp, ln) = to_local(Self::matrix(obj), p, n);
        if let Some(slot) = self.supports.iter_mut().find(|s| s.id == id) {
            let mut next = Support::new_local(id, current.object_id, lp, ln, current.tip, true)
                .with_kind(current.kind)
                .with_group(current.group)
                .with_fin(current.fin);
            next.base = current.base;
            *slot = next;
        }
        self.selection = Selection::Support(id);
        self.touch();
        true
    }

    /// The model surface under a clicked point: the closest point on the
    /// model and the outward normal there.
    fn surface_at(&self, object_id: u64, point: Vec3) -> Option<(Vec3, Vec3)> {
        let obj = self.object(object_id)?;
        let (_, bvh) = self.shape(obj);
        let (_, q, _, n) = bvh.closest_point(point, 2.0)?;
        Some((q, n))
    }

    /// Move one tip onto an exact ray hit point and its camera-facing normal.
    /// The caller records undo. Returns false when the surface faces up.
    pub fn relocate_support_hit(&mut self, id: u64, point: Vec3, normal: Vec3) -> bool {
        let n = normal.normalize_or_zero();
        if n.length_squared() < 1e-6 || n.z >= UP_FACING {
            return false;
        }
        self.place_existing(id, point, n)
    }

    /// Move one tip onto a new point on its own model. The caller records undo.
    /// Returns false when the point faces up, where a tip cannot reach from below.
    pub fn relocate_support(&mut self, id: u64, point: Vec3) -> bool {
        let Some(object_id) = self
            .supports
            .iter()
            .find(|s| s.id == id)
            .map(|s| s.object_id)
        else {
            return false;
        };
        let Some((p, n)) = self.surface_at(object_id, point) else {
            return false;
        };
        self.relocate_support_hit(id, p, n)
    }

    /// Remove tips on one model that sit within `radius` of `point`.
    /// Returns how many were removed. The caller records undo.
    pub fn erase_supports_near(&mut self, object_id: u64, point: Vec3, radius: f32) -> usize {
        let limit = radius.max(0.0) * radius.max(0.0);
        let doomed: HashSet<u64> = self
            .supports
            .iter()
            .filter(|s| s.object_id == object_id)
            .filter(|s| (self.support_world(s).0 - point).length_squared() <= limit)
            .map(|s| s.id)
            .collect();
        if doomed.is_empty() {
            return 0;
        }
        self.supports.retain(|s| !doomed.contains(&s.id));
        if let Selection::Support(id) = self.selection
            && doomed.contains(&id)
        {
            self.selection = Selection::Object(object_id);
        }
        self.touch();
        doomed.len()
    }

    /// Place a tip by hand at an exact ray hit point and its camera-facing normal.
    pub fn add_support_at_hit(&mut self, object_id: u64, point: Vec3, normal: Vec3) -> AddTip {
        let n = normal.normalize_or_zero();
        if n.length_squared() < 1e-6 {
            return AddTip::Missed;
        }
        if n.z >= UP_FACING {
            return AddTip::FacesUp;
        }
        let Some(obj) = self.object(object_id) else {
            return AddTip::Missed;
        };
        let (lp, ln) = to_local(Self::matrix(obj), point, n);
        self.push_undo(Undo::Supports {
            list: self.supports.clone(),
            lifted: Vec::new(),
            fins: Vec::new(),
        });
        let id = self.alloc();
        self.supports.push(
            Support::new_local(id, object_id, lp, ln, self.tip_size, true)
                .with_kind(self.support_kind),
        );
        self.selection = Selection::Support(id);
        self.touch();
        AddTip::Added(id)
    }

    /// Place a tip by hand where the pointer hit the model.
    pub fn add_support_at(&mut self, point: Vec3, object_id: u64) -> AddTip {
        let Some((p, n)) = self.surface_at(object_id, point) else {
            return AddTip::Missed;
        };
        self.add_support_at_hit(object_id, p, n)
    }

    /// Tips at many spots at once, as one step to undo. Spots on surfaces
    /// that face up, or off any model, are skipped. Returns how many were
    /// placed and how many skipped.
    pub fn add_supports_at(&mut self, spots: &[(Vec3, u64)]) -> (usize, usize) {
        let mut placed = Vec::new();
        for &(point, object_id) in spots {
            let Some((p, n)) = self.surface_at(object_id, point) else {
                continue;
            };
            if n.z >= UP_FACING {
                continue;
            }
            let Some(obj) = self.object(object_id) else {
                continue;
            };
            let (lp, ln) = to_local(Self::matrix(obj), p, n);
            placed.push((object_id, lp, ln));
        }
        let skipped = spots.len() - placed.len();
        if placed.is_empty() {
            return (0, skipped);
        }
        self.push_undo(Undo::Supports {
            list: self.supports.clone(),
            lifted: Vec::new(),
            fins: Vec::new(),
        });
        let count = placed.len();
        let mut counts_by_obj: HashMap<u64, usize> = HashMap::new();
        for &(object_id, _, _) in &placed {
            *counts_by_obj.entry(object_id).or_insert(0) += 1;
        }
        let mut group_by_obj: HashMap<u64, u64> = HashMap::new();
        for (&object_id, &n) in &counts_by_obj {
            if n > 1 {
                group_by_obj.insert(object_id, self.alloc());
            }
        }
        for (object_id, lp, ln) in placed {
            let id = self.alloc();
            let group = group_by_obj.get(&object_id).copied().unwrap_or(0);
            self.supports.push(
                Support::new_local(id, object_id, lp, ln, self.tip_size, true)
                    .with_kind(self.support_kind)
                    .with_group(group),
            );
        }
        self.touch();
        (count, skipped)
    }

    /// The underside a fin would hold at a point picked on a model. A lower
    /// edge at most `reach` away takes it.
    pub fn fin_spot(
        &self,
        object_id: u64,
        point: Vec3,
        normal: Vec3,
        reach: f32,
    ) -> Option<supports::fin::Spot> {
        let (_, bvh) = self.shape(self.object(object_id)?);
        supports::fin::spot(&bvh, point, normal, reach)
    }

    /// The lower edge of a model between two places on it, from the places
    /// near it a look along the straight line found.
    pub fn fin_along(
        &self,
        object_id: u64,
        from: supports::fin::Spot,
        to: supports::fin::Spot,
        near: &[supports::fin::Spot],
    ) -> Vec<supports::fin::Spot> {
        let Some(obj) = self.object(object_id) else {
            return Vec::new();
        };
        let (_, bvh) = self.shape(obj);
        supports::fin::along_edge(&bvh, from, to, near)
    }

    /// Stand a thin wall under the undersides found along a drawn line, as
    /// one step to undo. No other support changes. `None` in `found` is a
    /// place where the line left the model; `after` is the last point of a
    /// fin this one carries on from. Returns how many walls the line made
    /// and the id of its last point.
    pub fn add_fin(
        &mut self,
        object_id: u64,
        found: &[Option<supports::fin::Spot>],
        after: Option<u64>,
    ) -> Option<(usize, u64)> {
        let obj = self.object(object_id)?;
        if obj.kind == VolumeKind::Negative {
            return None;
        }
        let mat = Self::matrix(obj);
        let (_, bvh) = self.shape(obj);
        let rows = supports::fin::rows(&bvh, found);
        if rows.is_empty() {
            return None;
        }
        // Carry on only from the very end of a fin, where the line starts.
        let end = after
            .and_then(|id| self.supports.iter().find(|s| s.id == id && s.fin > 0))
            .copied()
            .filter(|end| {
                end.object_id == object_id
                    && self.support_world(end).0.distance(rows[0][0].0) < 0.5
                    && !self.supports.iter().any(|s| {
                        s.object_id == object_id && s.group == end.group && s.fin > end.fin
                    })
            });
        self.remember_supports();
        let mut last = 0;
        for (n, row) in rows.iter().enumerate() {
            let (group, mut place, skip) = match end {
                Some(end) if n == 0 => (end.group, end.fin, 1),
                _ => (self.alloc(), 0, 0),
            };
            for &(p, normal) in &row[skip..] {
                place += 1;
                last = self.alloc();
                let (lp, ln) = to_local(mat, p, normal);
                self.supports.push(
                    Support::new_local(last, object_id, lp, ln, self.tip_size, true)
                        .with_group(group)
                        .with_fin(place),
                );
            }
        }
        self.touch();
        Some((rows.len(), last))
    }

    /// The fins drawn by hand on one model: see [`supports::fins`].
    pub fn fins_of(&self, object_id: u64) -> Vec<Vec<u64>> {
        supports::fins(self.supports.iter().filter(|s| s.object_id == object_id))
    }

    /// These supports, with every fin that has a point among them whole.
    pub fn whole_fins(&self, ids: &[u64]) -> Vec<u64> {
        let picked: HashSet<u64> = ids.iter().copied().collect();
        let owners: HashSet<u64> = self
            .supports
            .iter()
            .filter(|s| s.fin > 0 && picked.contains(&s.id))
            .map(|s| s.object_id)
            .collect();
        let mut all = picked.clone();
        for fin in owners.into_iter().flat_map(|id| self.fins_of(id)) {
            if fin.iter().any(|id| picked.contains(id)) {
                all.extend(fin);
            }
        }
        let mut all: Vec<u64> = all.into_iter().collect();
        all.sort_unstable();
        all
    }

    /// How many supports stand on the plate, a fin drawn by hand as one.
    pub fn support_count(&self) -> usize {
        supports::count(&self.supports)
    }

    /// Plant supports under islands that belong to the selected model.
    /// Returns how many were added.
    pub fn add_island_supports(&mut self, islands: &[(f32, f32, f32)]) -> usize {
        let Some(object_id) = self.edit_target() else {
            return 0;
        };
        let Some((min, max)) = self.object(object_id).and_then(Self::world_bounds) else {
            return 0;
        };
        let mine: Vec<Vec3> = islands
            .iter()
            .map(|&(x, y, z)| Vec3::new(x, y, z))
            .filter(|p| {
                p.x >= min.x - 2.0 && p.x <= max.x + 2.0 && p.y >= min.y - 2.0 && p.y <= max.y + 2.0
            })
            .collect();
        let placed: Vec<(Vec3, Vec3)> = mine
            .iter()
            .filter_map(|&p| self.surface_at(object_id, p))
            .filter(|(_, n)| n.z < UP_FACING)
            .collect();
        if placed.is_empty() {
            return 0;
        }
        let Some(mat) = self.object(object_id).map(Self::matrix) else {
            return 0;
        };
        self.push_undo(Undo::Supports {
            list: self.supports.clone(),
            lifted: Vec::new(),
            fins: Vec::new(),
        });
        for (p, n) in &placed {
            let (lp, ln) = to_local(mat, *p, *n);
            let id = self.alloc();
            self.supports.push(
                Support::new_local(id, object_id, lp, ln, self.tip_size, true)
                    .with_kind(self.support_kind),
            );
        }
        self.touch();
        placed.len()
    }

    /// Change the size of one tip. The caller records undo.
    pub fn set_tip_size(&mut self, id: u64, size: TipSize) -> bool {
        let Some(slot) = self.supports.iter_mut().find(|s| s.id == id) else {
            return false;
        };
        if slot.tip == size {
            return false;
        }
        slot.tip = size;
        self.touch();
        true
    }

    /// Change the tip size on all listed supports as one undo step.
    pub fn set_supports_tip_size(&mut self, ids: &[u64], size: TipSize) -> bool {
        let wanted: HashSet<u64> = ids.iter().copied().collect();
        let differs = self
            .supports
            .iter()
            .any(|s| wanted.contains(&s.id) && s.tip != size);
        if !differs {
            return false;
        }
        self.remember_supports();
        for s in &mut self.supports {
            if wanted.contains(&s.id) {
                s.tip = size;
            }
        }
        self.touch();
        true
    }

    /// Change the routing kind on all listed supports as one undo step.
    pub fn set_supports_kind(&mut self, ids: &[u64], kind: SupportKind) -> bool {
        let wanted: HashSet<u64> = ids.iter().copied().collect();
        let differs = self
            .supports
            .iter()
            .any(|s| wanted.contains(&s.id) && s.kind != kind);
        if !differs {
            return false;
        }
        self.remember_supports();
        for s in &mut self.supports {
            if wanted.contains(&s.id) {
                s.kind = kind;
                s.manual = true;
                s.fin = 0;
            }
        }
        self.touch();
        true
    }

    /// Move one support's base to `point` in plate coordinates, keeping its tip
    /// fixed. The caller records undo.
    pub fn relocate_support_base(&mut self, id: u64, point: Vec3) -> bool {
        // A fin stands straight under its line: it has no base to move.
        let Some(index) = self.supports.iter().position(|s| s.id == id && s.fin == 0) else {
            return false;
        };
        let object_id = self.supports[index].object_id;
        let local = self.supports[index].local;
        let stored = if local {
            let Some(obj) = self.object(object_id) else {
                return false;
            };
            Self::matrix(obj).inverse().transform_point3(point)
        } else {
            point
        };
        let slot = &mut self.supports[index];
        slot.base = Some(stored.to_array());
        slot.manual = true;
        self.touch();
        true
    }

    /// World-space base position for one support: its pinned base if set, else
    /// where its routed support lands on the plate or model.
    pub fn support_base_world(&self, support: &Support) -> Option<Vec3> {
        let obj = self.object(support.object_id)?;
        if let Some(b) = support.base {
            let pt = Vec3::from_array(b);
            return Some(if support.local {
                Self::matrix(obj).transform_point3(pt)
            } else {
                pt
            });
        }
        if let Some(entry) = self.cache.borrow().routes.get(&support.object_id)
            && let Some(&base) = entry.forest.bases.get(&support.id)
        {
            return Some(base);
        }
        let (tip, _) = self.support_world(support);
        let bed_z = if obj.support.raft {
            obj.support.raft_mm
        } else {
            0.0
        };
        Some(Vec3::new(tip.x, tip.y, bed_z))
    }

    /// Closest selected support base within `radius` of the ray and no further
    /// than `max_t` along it.
    pub fn support_base_near_ray(
        &self,
        ids: &HashSet<u64>,
        origin: Vec3,
        dir: Vec3,
        radius: f32,
        max_t: f32,
    ) -> Option<u64> {
        let limit = radius.max(0.0);
        let mut best: Option<(f32, u64)> = None;
        for s in &self.supports {
            if s.fin > 0 || !ids.contains(&s.id) {
                continue;
            }
            let Some(base) = self.support_base_world(s) else {
                continue;
            };
            let along = (base - origin).dot(dir);
            if along < 0.0 || along > max_t {
                continue;
            }
            let dist = (base - (origin + dir * along)).length();
            if dist <= limit && best.map(|(old, _)| dist < old).unwrap_or(true) {
                best = Some((dist, s.id));
            }
        }
        best.map(|(_, id)| id)
    }

    /// Remove all listed supports as one undo step. Returns how many were removed.
    pub fn delete_supports(&mut self, ids: &[u64]) -> usize {
        let doomed: HashSet<u64> = ids.iter().copied().collect();
        let owner = self
            .supports
            .iter()
            .find(|s| doomed.contains(&s.id))
            .map(|s| s.object_id);
        let count = self
            .supports
            .iter()
            .filter(|s| doomed.contains(&s.id))
            .count();
        if count == 0 {
            return 0;
        }
        self.push_undo(Undo::Supports {
            list: self.supports.clone(),
            lifted: Vec::new(),
            fins: Vec::new(),
        });
        self.supports.retain(|s| !doomed.contains(&s.id));
        if let Selection::Support(sid) = self.selection
            && doomed.contains(&sid)
            && let Some(oid) = owner
        {
            self.selection = Selection::Object(oid);
        }
        self.touch();
        count
    }

    /// Enable or update continuous thin-fin edge supports on `id`, lifting the
    /// model above the bed if needed when turning fins on.
    pub fn set_edge_fin(&mut self, id: u64, fin: supports::EdgeFin) -> bool {
        let id = self.owner(id);
        let Some(mut profile) = self.object(id).map(|o| o.support) else {
            return false;
        };
        if self.object(id).map(|o| o.kind) == Some(VolumeKind::Negative) {
            return false;
        }
        let fin = fin.sanitized();
        let turning_on = fin.enabled && !profile.edge_fin.enabled;
        if turning_on && profile.lift_mm > 0.0 {
            let _ = self.raise_bottom(id, profile.lift_mm);
        }
        profile.edge_fin = fin;
        if let Some(obj) = self.object_mut(id) {
            obj.support = profile;
        }
        self.touch();
        true
    }

    /// Remove all tips and continuous edge fins that belong to the selected model.
    pub fn clear_supports(&mut self) -> bool {
        let Some(id) = self.edit_target() else {
            return false;
        };
        self.clear_supports_for(&[id])
    }

    /// Remove all tips and continuous edge fins on every model in `ids` (resolving
    /// child parts to their owning assembly).
    pub fn clear_supports_for(&mut self, ids: &[u64]) -> bool {
        let mut owners: HashSet<u64> = HashSet::new();
        for &id in ids {
            let owner = self.owner(id);
            if self.object(owner).is_some() {
                owners.insert(owner);
            }
        }
        if owners.is_empty() {
            return false;
        }
        let has_tips = self
            .supports
            .iter()
            .any(|s| owners.contains(&self.owner(s.object_id)));
        let fin_prev: Vec<(u64, supports::EdgeFin)> = self
            .objects
            .iter()
            .filter(|o| {
                (owners.contains(&o.id) || owners.contains(&self.owner(o.id)))
                    && o.support.edge_fin.enabled
            })
            .map(|o| (o.id, o.support.edge_fin))
            .collect();
        if !has_tips && fin_prev.is_empty() {
            return false;
        }
        self.push_undo(Undo::Supports {
            list: self.supports.clone(),
            lifted: Vec::new(),
            fins: fin_prev.clone(),
        });
        let tip_owners: HashMap<u64, u64> = self
            .supports
            .iter()
            .map(|s| (s.object_id, self.owner(s.object_id)))
            .collect();
        self.supports
            .retain(|s| !owners.contains(&tip_owners[&s.object_id]));
        for (oid, _) in &fin_prev {
            if let Some(obj) = self.object_mut(*oid) {
                obj.support.edge_fin.enabled = false;
            }
        }
        if let Selection::Support(sid) = self.selection
            && !self.supports.iter().any(|s| s.id == sid)
        {
            self.selection = owners
                .iter()
                .copied()
                .min()
                .map_or(Selection::None, Selection::Object);
        }
        self.touch();
        true
    }

    /// Remove the automatic supports on the selected model and keep the hand-placed ones.
    pub fn clear_auto_supports(&mut self) -> bool {
        let Some(id) = self.edit_target() else {
            return false;
        };
        self.clear_auto_supports_for(&[id])
    }

    /// Remove automatic supports on every model in `ids`, keeping manual tips.
    pub fn clear_auto_supports_for(&mut self, ids: &[u64]) -> bool {
        let mut owners: HashSet<u64> = HashSet::new();
        for &id in ids {
            let owner = self.owner(id);
            if self.object(owner).is_some() {
                owners.insert(owner);
            }
        }
        if owners.is_empty() {
            return false;
        }
        let tip_owners: HashMap<u64, u64> = self
            .supports
            .iter()
            .map(|s| (s.object_id, self.owner(s.object_id)))
            .collect();
        if !self
            .supports
            .iter()
            .any(|s| !s.manual && owners.contains(&tip_owners[&s.object_id]))
        {
            return false;
        }
        self.push_undo(Undo::Supports {
            list: self.supports.clone(),
            lifted: Vec::new(),
            fins: Vec::new(),
        });
        self.supports
            .retain(|s| s.manual || !owners.contains(&tip_owners[&s.object_id]));
        if let Selection::Support(sid) = self.selection
            && !self.supports.iter().any(|s| s.id == sid)
        {
            self.selection = owners
                .iter()
                .copied()
                .min()
                .map_or(Selection::None, Selection::Object);
        }
        self.touch();
        true
    }

    /// Remove every support tip and disable every continuous edge fin on the entire plate.
    pub fn clear_all_plate_supports(&mut self) -> bool {
        let fin_prev: Vec<(u64, supports::EdgeFin)> = self
            .objects
            .iter()
            .filter(|o| o.support.edge_fin.enabled)
            .map(|o| (o.id, o.support.edge_fin))
            .collect();
        if self.supports.is_empty() && fin_prev.is_empty() {
            return false;
        }
        let fallback_obj = match self.selection {
            Selection::Support(sid) => self
                .supports
                .iter()
                .find(|s| s.id == sid)
                .map(|s| self.owner(s.object_id)),
            _ => None,
        };
        self.push_undo(Undo::Supports {
            list: self.supports.clone(),
            lifted: Vec::new(),
            fins: fin_prev.clone(),
        });
        self.supports.clear();
        for (oid, _) in &fin_prev {
            if let Some(obj) = self.object_mut(*oid) {
                obj.support.edge_fin.enabled = false;
            }
        }
        if matches!(self.selection, Selection::Support(_)) {
            self.selection = fallback_obj.map_or(Selection::None, Selection::Object);
        }
        self.touch();
        true
    }

    /// The model's plate-space mesh and its BVH, cached until the model changes.
    pub fn shape(&self, obj: &Object) -> (Arc<Mesh>, Arc<Bvh>) {
        let key = shape_key(obj);
        let mut cache = self.cache.borrow_mut();
        if let Some(entry) = cache.shapes.get(&obj.id)
            && entry.key == key
        {
            return (Arc::clone(&entry.mesh), Arc::clone(&entry.bvh));
        }
        let mesh = Self::world_mesh(obj);
        let bvh = Bvh::build(&mesh.vertices, &mesh.indices);
        let entry = Shape {
            key,
            mesh: Arc::new(mesh),
            bvh: Arc::new(bvh),
            topo: None,
        };
        let out = (Arc::clone(&entry.mesh), Arc::clone(&entry.bvh));
        cache.shapes.insert(obj.id, entry);
        out
    }

    /// Plate-space BVH for surface picking: uses the textured surface when a
    /// texture is active, and falls back to the untextured [`Document::shape`].
    pub fn pick_bvh(&self, obj: &Object) -> Arc<Bvh> {
        let Some(textured) = self.textured(obj) else {
            return self.shape(obj).1;
        };
        let key = pick_key(obj);
        if let Some((made_for, bvh)) = self.cache.borrow().pick_bvhs.get(&obj.id)
            && *made_for == key
        {
            return Arc::clone(bvh);
        }
        let mesh = Self::placed(obj, &textured.mesh);
        let bvh = Arc::new(Bvh::build(&mesh.vertices, &mesh.indices));
        self.cache
            .borrow_mut()
            .pick_bvhs
            .insert(obj.id, (key, Arc::clone(&bvh)));
        bvh
    }

    /// What the places a model wants tips depend on: its shape where it
    /// stands, the settings that find them, and the layer height.
    fn spots_key(&self, obj: &Object) -> u64 {
        let style = obj.support.style.sanitized();
        let mut h = supports::Fnv::new();
        h.u64(shape_key(obj));
        for v in [
            style.overhang_deg,
            style.spacing_mm,
            style.contact_mm,
            self.layer_mm,
        ] {
            h.f32(v);
        }
        h.finish()
    }

    /// Every place a model wants a tip, before any are placed or thinned.
    /// Kept until something it depends on changes, so a setting that only
    /// shapes the trunks does not find them all again.
    fn wanted_spots(&self, obj: &Object) -> Arc<Vec<supports::detect::Spot>> {
        let key = self.spots_key(obj);
        if let Some((made_for, spots)) = self.cache.borrow().spots.get(&obj.id)
            && *made_for == key
        {
            return Arc::clone(spots);
        }
        let topo = self.topology(obj);
        let spots = Arc::new(supports::detect::candidates(
            &topo,
            &obj.support.style,
            0.0,
            self.layer_mm,
        ));
        self.cache
            .borrow_mut()
            .spots
            .insert(obj.id, (key, Arc::clone(&spots)));
        spots
    }

    fn topology(&self, obj: &Object) -> Arc<supports::detect::Topology> {
        let _ = self.shape(obj);
        let mut cache = self.cache.borrow_mut();
        let entry = cache
            .shapes
            .get_mut(&obj.id)
            .expect("shape was just cached");
        if let Some(topo) = &entry.topo {
            return Arc::clone(topo);
        }
        let topo = Arc::new(supports::detect::Topology::build(&entry.mesh));
        entry.topo = Some(Arc::clone(&topo));
        topo
    }

    /// Hash of a model's tips and support settings, without its place on the plate.
    fn tips_key(&self, obj: &Object, mine: &[&Support]) -> u64 {
        let profile = obj.support;
        let mut h = supports::Fnv::new();
        h.u64(obj.id);
        h.u64(obj.mesh_rev);
        h.u64(profile.style.fingerprint());
        h.u64(profile.platform_only as u64);
        h.u64(profile.raft as u64);
        h.u64(profile.raft_kind as u64);
        h.f32(profile.raft_mm);
        h.f32(profile.raft_margin);
        h.f32(profile.raft_angle);
        h.u64(profile.braces_on as u64);
        h.f32(profile.brace_dist);
        h.f32(profile.brace_angle);
        h.u64(profile.edge_fin.fingerprint());
        if mine.iter().any(|s| s.fin > 0) {
            h.u64(Self::fin_shape_key(&profile));
        }
        for s in mine {
            h.u64(s.fin as u64);
            h.u64(s.id);
            h.f32(s.x);
            h.f32(s.y);
            h.f32(s.z_top);
            h.vec3(s.normal());
            h.u64(s.tip as u64);
            h.u64(s.manual as u64);
            h.u64(s.local as u64);
            h.u64(s.island as u64);
            h.u64(s.kind as u64);
            h.u64(s.group);
            if let Some(b) = s.base {
                h.u64(1);
                h.f32(b[0]);
                h.f32(b[1]);
                h.f32(b[2]);
            } else {
                h.u64(0);
            }
        }
        h.finish()
    }

    /// Hash of the shape fins drawn by hand take, whether or not the model
    /// finds edge fins by itself.
    fn fin_shape_key(profile: &ModelSupport) -> u64 {
        supports::EdgeFin {
            enabled: true,
            ..profile.edge_fin
        }
        .fingerprint()
    }

    fn auto_route_key(&self, obj: &Object) -> u64 {
        let auto: Vec<&Support> = self
            .supports
            .iter()
            .filter(|s| s.object_id == obj.id && !s.manual)
            .collect();
        let mut h = supports::Fnv::new();
        h.u64(shape_key(obj));
        h.u64(self.tips_key(obj, &auto));
        h.finish()
    }

    fn manual_tip_key(&self, auto_key: u64, s: &Support) -> u64 {
        let mut h = supports::Fnv::new();
        h.u64(auto_key);
        h.u64(s.id);
        h.f32(s.x);
        h.f32(s.y);
        h.f32(s.z_top);
        h.vec3(s.normal());
        h.u64(s.tip as u64);
        h.u64(s.local as u64);
        h.u64(s.island as u64);
        h.u64(s.kind as u64);
        h.u64(s.group);
        if let Some(b) = s.base {
            h.u64(1);
            h.f32(b[0]);
            h.f32(b[1]);
            h.f32(b[2]);
        } else {
            h.u64(0);
        }
        h.finish()
    }

    fn manual_group_key(&self, auto_key: u64, group: u64, tips: &[&Support]) -> u64 {
        let mut h = supports::Fnv::new();
        h.u64(auto_key);
        h.u64(group);
        h.u64(tips.len() as u64);
        for s in tips {
            h.u64(s.id);
            h.f32(s.x);
            h.f32(s.y);
            h.f32(s.z_top);
            h.vec3(s.normal());
            h.u64(s.tip as u64);
            h.u64(s.local as u64);
            h.u64(s.island as u64);
            h.u64(s.kind as u64);
            h.u64(s.group);
            h.u64(s.fin as u64);
        }
        h.finish()
    }

    fn route_keys(&self, obj: &Object) -> (u64, u64) {
        let mine: Vec<&Support> = self
            .supports
            .iter()
            .filter(|s| s.object_id == obj.id)
            .collect();
        let tips_key = self.tips_key(obj, &mine);
        let mut h = supports::Fnv::new();
        h.u64(shape_key(obj));
        h.u64(tips_key);
        (h.finish(), tips_key)
    }

    /// The forest to draw for one model. While `live` (a drag in progress),
    /// a forest routed for the same tips is reused and moved with the model,
    /// so the view keeps up. A big forest that needs routing again is
    /// routed away from the window; until it arrives the last one shows,
    /// carried along with the model. Returns the forest and the matrix that
    /// moves it, or None while a model's first big forest is under way.
    pub fn routed_view(&self, obj: &Object, live: bool) -> Option<(Arc<Routed>, Mat4)> {
        if !self.supports.iter().any(|s| s.object_id == obj.id) && !obj.support.edge_fin.enabled {
            return None;
        }
        let (key, tips_key) = self.route_keys(obj);
        let carried = |entry: &Routed| {
            let all_local = self
                .supports
                .iter()
                .filter(|s| s.object_id == obj.id)
                .all(|s| s.local);
            let delta = Self::matrix(obj) * entry.matrix.inverse();
            (all_local && delta.is_finite()).then_some(delta)
        };
        let last = self.cache.borrow().routes.get(&obj.id).cloned();
        if let Some(entry) = last {
            if entry.key == key {
                return Some((entry, Mat4::IDENTITY));
            }
            if live
                && entry.tips_key == tips_key
                && let Some(delta) = carried(&entry)
            {
                return Some((entry, delta));
            }
        }
        let entry = self.routed_or_last(obj, key, tips_key)?;
        if entry.key == key {
            return Some((entry, Mat4::IDENTITY));
        }
        let delta = carried(&entry).unwrap_or(Mat4::IDENTITY);
        Some((entry, delta))
    }

    /// The forest routed for a model as it stands or, while a big one is
    /// being routed away from the window, the last one routed. A small
    /// forest is routed here at once. A change made while one is under way
    /// waits for it, so a dragged slider does not start a pile of them.
    fn routed_or_last(&self, obj: &Object, key: u64, tips_key: u64) -> Option<Arc<Routed>> {
        let last = {
            let cache = self.cache.borrow();
            match cache.routes.get(&obj.id) {
                Some(entry) if entry.key == key => return Some(Arc::clone(entry)),
                found => found.cloned(),
            }
        };
        if self.cache.borrow().routing.contains_key(&obj.id) {
            return last;
        }
        let work = self.route_work(obj, key, tips_key);
        let uncached_tips = if work.cached_auto.is_none() {
            work.auto_tips.len()
        } else {
            0
        } + work
            .manual_tips
            .iter()
            .filter(|(mkey, input)| {
                !work
                    .cached_manual
                    .get(&input.tip.id)
                    .is_some_and(|(ckey, _)| *ckey == *mkey)
            })
            .count()
            + work
                .manual_groups
                .iter()
                .filter(|(gid, gkey, _)| {
                    !work
                        .cached_groups
                        .get(gid)
                        .is_some_and(|(ckey, _)| *ckey == *gkey)
                })
                .map(|(_, _, tips)| tips.len())
                .sum::<usize>();
        let quick = uncached_tips <= QUICK_TIPS;
        if quick {
            let out = work.run();
            let entry = Arc::clone(&out.routed);
            self.store_route_output(obj.id, out);
            return Some(entry);
        }
        let job: RouteJob = Arc::new(std::sync::Mutex::new(None));
        let done = Arc::clone(&job);
        std::thread::spawn(move || {
            let made = crate::in_work_pool(move || work.run());
            if let Ok(mut slot) = done.lock() {
                *slot = Some(made);
            }
        });
        self.cache.borrow_mut().routing.insert(obj.id, (key, job));
        last
    }

    /// Whether this model's forest is routed for its tips and settings as
    /// they stand. When it is not, it starts being routed.
    pub fn routes_ready(&self, id: u64) -> bool {
        let Some(obj) = self.object(id) else {
            return true;
        };
        if !self.supports.iter().any(|s| s.object_id == id) && !obj.support.edge_fin.enabled {
            return true;
        }
        let (key, tips_key) = self.route_keys(obj);
        self.routed_or_last(obj, key, tips_key)
            .is_some_and(|entry| entry.key == key)
    }

    /// Whether any edge of a model took one of the fins it finds by itself.
    /// `None` while that is being worked out, or when they are off.
    pub fn has_edge_fins(&self, id: u64) -> Option<bool> {
        let obj = self.object(id).filter(|o| o.support.edge_fin.enabled)?;
        let key = self.auto_route_key(obj);
        let cache = self.cache.borrow();
        let auto = cache.auto_routes.get(&id).filter(|a| a.key == key)?;
        Some(!auto.fin_mesh.indices.is_empty())
    }

    /// Takes in the forests routed away from the window. Returns a count
    /// that rises each time one arrives, for the view to draw it.
    fn store_route_output(&self, id: u64, out: RouteOutput) {
        let mut cache = self.cache.borrow_mut();
        cache.routes.insert(id, out.routed);
        cache.auto_routes.insert(id, out.auto);
        for (sid, mkey, piece) in out.manual {
            cache.manual_routes.insert(sid, (mkey, piece));
        }
        for (gid, gkey, piece) in out.manual_groups {
            cache.manual_group_routes.insert((id, gid), (gkey, piece));
        }
    }

    pub fn collect_routes(&self) -> u64 {
        let done: Vec<(u64, RouteOutput)> = {
            let cache = self.cache.borrow();
            cache
                .routing
                .iter()
                .filter_map(|(&id, (_, job))| Some((id, job.lock().ok()?.take()?)))
                .collect()
        };
        let mut cache = self.cache.borrow_mut();
        for (id, out) in done {
            cache.routing.remove(&id);
            cache.routes.insert(id, out.routed);
            cache.auto_routes.insert(id, out.auto);
            for (sid, mkey, piece) in out.manual {
                cache.manual_routes.insert(sid, (mkey, piece));
            }
            for (gid, gkey, piece) in out.manual_groups {
                cache.manual_group_routes.insert((id, gid), (gkey, piece));
            }
            cache.routes_in = cache.routes_in.wrapping_add(1);
        }
        cache.routes_in
    }

    /// Some forest is still being routed away from the window.
    pub fn routing(&self) -> bool {
        !self.cache.borrow().routing.is_empty()
    }

    /// What routing a model's forest needs, gathered here so the work
    /// itself can run on any thread.
    fn route_work(&self, obj: &Object, key: u64, tips_key: u64) -> RouteWork {
        let (_, bvh) = self.shape(obj);
        let auto_key = self.auto_route_key(obj);
        let mat = Self::matrix(obj);
        let mut auto_tips = Vec::new();
        let mut manual_tips = Vec::new();
        let mut group_counts: HashMap<u64, usize> = HashMap::new();
        for s in self.supports.iter().filter(|s| s.object_id == obj.id) {
            if s.manual
                && s.fin == 0
                && s.group != 0
                && s.kind == SupportKind::Auto
                && s.base.is_none()
            {
                *group_counts.entry(s.group).or_insert(0) += 1;
            }
        }
        let mut grouped_supports: HashMap<u64, (Vec<&Support>, Vec<supports::TipIn>)> =
            HashMap::new();
        let mut finned: std::collections::BTreeMap<u64, (Vec<&Support>, Vec<_>)> =
            Default::default();
        for s in self.supports.iter().filter(|s| s.object_id == obj.id) {
            let (pos, normal) = self.support_world(s);
            let tip = supports::TipIn {
                id: s.id,
                pos,
                normal,
                size: s.tip,
                island: s.island,
            };
            if s.manual && s.fin > 0 {
                let entry = finned.entry(s.group).or_default();
                entry.0.push(s);
                entry.1.push((s.fin, tip));
            } else if s.manual {
                if s.group != 0
                    && s.kind == SupportKind::Auto
                    && s.base.is_none()
                    && group_counts.get(&s.group).copied().unwrap_or(0) >= 2
                {
                    let entry = grouped_supports.entry(s.group).or_default();
                    entry.0.push(s);
                    entry.1.push(tip);
                } else {
                    let base = s.base.map(|b| {
                        let pt = Vec3::from_array(b);
                        if s.local {
                            mat.transform_point3(pt)
                        } else {
                            pt
                        }
                    });
                    let mkey = self.manual_tip_key(auto_key, s);
                    manual_tips.push((
                        mkey,
                        supports::ManualTipIn {
                            tip,
                            kind: s.kind,
                            base,
                        },
                    ));
                }
            } else {
                auto_tips.push(tip);
            }
        }
        let mut group_ids: Vec<u64> = grouped_supports.keys().copied().collect();
        group_ids.sort_unstable();
        let mut manual_groups = Vec::with_capacity(group_ids.len());
        for gid in group_ids {
            if let Some((sups, tips)) = grouped_supports.remove(&gid) {
                let gkey = self.manual_group_key(auto_key, gid, &sups);
                manual_groups.push((gid, gkey, tips));
            }
        }
        let shape = Self::fin_shape_key(&obj.support);
        let fins: Vec<_> = finned
            .into_iter()
            .map(|(gid, (sups, points))| {
                let mut h = supports::Fnv::new();
                h.u64(self.manual_group_key(auto_key, gid, &sups));
                h.u64(shape);
                (gid, h.finish(), points)
            })
            .collect();
        let (cached_auto, cached_manual, cached_groups) = {
            let cache = self.cache.borrow();
            let auto = cache
                .auto_routes
                .get(&obj.id)
                .filter(|a| a.key == auto_key)
                .cloned();
            let mut manual = HashMap::new();
            let mut groups = HashMap::new();
            if auto.is_some() {
                for (mkey, input) in &manual_tips {
                    if let Some((ckey, piece)) = cache.manual_routes.get(&input.tip.id)
                        && *ckey == *mkey
                    {
                        manual.insert(input.tip.id, (*ckey, Arc::clone(piece)));
                    }
                }
                let drawn = manual_groups
                    .iter()
                    .map(|g| (g.0, g.1))
                    .chain(fins.iter().map(|f| (f.0, f.1)));
                for (gid, gkey) in drawn {
                    if let Some((ckey, piece)) = cache.manual_group_routes.get(&(obj.id, gid))
                        && *ckey == gkey
                    {
                        groups.insert(gid, (*ckey, Arc::clone(piece)));
                    }
                }
            }
            (auto, manual, groups)
        };
        let profile = obj.support;
        let topo = (cached_auto.is_none() && profile.edge_fin.enabled).then(|| self.topology(obj));
        RouteWork {
            key,
            tips_key,
            auto_key,
            matrix: mat,
            auto_tips,
            manual_tips,
            manual_groups,
            fins,
            cached_auto,
            cached_manual,
            cached_groups,
            bvh,
            profile,
            topo,
        }
    }

    fn routed(&self, obj: &Object) -> Arc<Routed> {
        let (key, tips_key) = self.route_keys(obj);
        if let Some(entry) = self.cache.borrow().routes.get(&obj.id)
            && entry.key == key
        {
            return Arc::clone(entry);
        }
        let out = self.route_work(obj, key, tips_key).run();
        let entry = Arc::clone(&out.routed);
        self.store_route_output(obj.id, out);
        entry
    }

    /// Tips whose support could not reach the plate (or the model, where allowed).
    pub fn failed_supports(&self) -> HashSet<u64> {
        let mut out = HashSet::new();
        for obj in &self.objects {
            if self.supports.iter().any(|s| s.object_id == obj.id) {
                out.extend(self.routed(obj).forest.failed.iter().copied());
            }
        }
        out
    }

    /// Tips whose trunk rests on the model instead of the plate.
    pub fn model_resting_supports(&self) -> HashSet<u64> {
        let mut out = HashSet::new();
        for obj in &self.objects {
            if self.supports.iter().any(|s| s.object_id == obj.id) {
                out.extend(self.routed(obj).forest.on_model.iter().copied());
            }
        }
        out
    }

    /// Tip counts for one model.
    pub fn support_stats(&self, id: u64) -> SupportStats {
        let Some(obj) = self.object(id) else {
            return SupportStats::default();
        };
        let mut stats = SupportStats::default();
        for s in self.supports.iter().filter(|s| s.object_id == id) {
            stats.tips += (s.fin == 0) as usize;
            stats.manual += (s.fin == 0 && s.manual) as usize;
        }
        stats.fins = self.fins_of(id).len();
        if stats.tips > 0 || stats.fins > 0 {
            let routed = self.routed(obj);
            stats.failed = routed.forest.failed.len();
            stats.on_model = routed.forest.on_model.len();
            let mut loads: HashMap<[i32; 3], usize> = HashMap::new();
            for base in routed.forest.bases.values() {
                let spot = base.to_array().map(|v| (v * 100.0).round() as i32);
                *loads.entry(spot).or_default() += 1;
            }
            stats.trunks = loads.len();
            stats.fullest = loads.values().copied().max().unwrap_or(0);
        }
        stats
    }

    /// The failed tips of one model, in the order they were placed.
    pub fn failed_tips_of(&self, id: u64) -> Vec<u64> {
        let Some(obj) = self.object(id) else {
            return Vec::new();
        };
        if !self.supports.iter().any(|s| s.object_id == id) {
            return Vec::new();
        }
        let failed: HashSet<u64> = self.routed(obj).forest.failed.iter().copied().collect();
        self.supports
            .iter()
            .filter(|s| s.object_id == id && failed.contains(&s.id))
            .map(|s| s.id)
            .collect()
    }

    /// Remove one tip, with undo. The model that owned it stays selected.
    pub fn delete_support(&mut self, id: u64) -> bool {
        let Some(owner) = self
            .supports
            .iter()
            .find(|s| s.id == id)
            .map(|s| s.object_id)
        else {
            return false;
        };
        self.push_undo(Undo::Supports {
            list: self.supports.clone(),
            lifted: Vec::new(),
            fins: Vec::new(),
        });
        self.supports.retain(|s| s.id != id);
        if matches!(self.selection, Selection::Support(sid) if sid == id)
            || self.selection == Selection::None
        {
            self.selection = Selection::Object(owner);
        }
        self.touch();
        true
    }

    /// Remove the tips of one model that have no way down. Returns how many went.
    pub fn remove_failed_supports(&mut self, id: u64) -> usize {
        let doomed: HashSet<u64> = self.failed_tips_of(id).into_iter().collect();
        if doomed.is_empty() {
            return 0;
        }
        self.push_undo(Undo::Supports {
            list: self.supports.clone(),
            lifted: Vec::new(),
            fins: Vec::new(),
        });
        self.supports.retain(|s| !doomed.contains(&s.id));
        if let Selection::Support(sid) = self.selection
            && doomed.contains(&sid)
        {
            self.selection = Selection::Object(id);
        }
        self.touch();
        doomed.len()
    }

    /// Places on one model that still want a tip, in plate coordinates.
    pub fn unsupported_spots(&self, id: u64) -> Vec<supports::detect::Spot> {
        let Some(obj) = self.object(id) else {
            return Vec::new();
        };
        if obj.kind == VolumeKind::Negative {
            return Vec::new();
        }
        let failed: HashSet<u64> = self.failed_tips_of(id).into_iter().collect();
        let have: Vec<Vec3> = self
            .supports
            .iter()
            .filter(|s| s.object_id == id && !failed.contains(&s.id))
            .map(|s| self.support_world(s).0)
            .collect();
        let (_, bvh) = self.shape(obj);
        let spots = self.wanted_spots(obj).as_ref().clone();
        let spots = Self::painted_spots(obj, &bvh, &obj.support.style, spots);
        let mouths: Vec<(Vec3, f32)> = self
            .drains
            .iter()
            .map(|drain| {
                let reach = drain.radius_mm.max(drain.inner_radius()) + holes::TIP_CLEARANCE_MM;
                (self.drain_world(drain).0, reach)
            })
            .collect();
        let spots: Vec<_> = spots
            .into_iter()
            .filter(|spot| mouths.iter().all(|(m, r)| spot.pos.distance(*m) >= *r))
            .collect();
        supports::detect::select_filtered(&spots, &have, |s| {
            !supports::detect::is_buried(s, &bvh, BURIED_GAP_MM)
        })
    }

    /// Plate-space tips for every model, with their routed forests.
    pub fn routed_forests(&self) -> Vec<(u64, Arc<Routed>)> {
        self.objects
            .iter()
            .filter(|obj| {
                self.supports.iter().any(|s| s.object_id == obj.id) || obj.support.edge_fin.enabled
            })
            .map(|obj| (obj.id, self.routed(obj)))
            .collect()
    }

    /// Raise the part until its lowest point is `lift` above the bed.
    /// A second support pass does not stack another lift on top.
    fn raise_bottom(&mut self, id: u64, lift: f32) -> Option<Vec3> {
        if lift <= 0.05 {
            return None;
        }
        let (min, _) = Self::world_bounds(self.object(id)?)?;
        let gap = lift - min.z;
        if gap <= 0.05 {
            return None;
        }
        let obj = self.object_mut(id)?;
        let previous = obj.position;
        obj.position.z += gap;
        Some(previous)
    }

    pub fn solids(&self) -> Vec<Solid> {
        let mut solids = self.model_solids(|_| true);
        solids.extend(self.support_solids());
        solids
    }

    /// The plate's solids by the time they cure for: each own exposure
    /// apart, and first everything with the plate's, supports and rafts
    /// included.
    pub fn solid_groups(&self) -> Vec<crate::slice::stack::Group> {
        let mut times: Vec<Option<f32>> = vec![None];
        let aside = self.aside_groups();
        for obj in &self.objects {
            if aside.contains(&obj.assembly_id()) {
                continue;
            }
            let time = self.own_time(obj.id);
            if time.is_some() && !times.contains(&time) {
                times.push(time);
            }
        }
        times
            .into_iter()
            .map(|time| {
                let mut solids = self.model_solids(|own| own == time);
                if time.is_none() {
                    solids.extend(self.support_solids());
                }
                crate::slice::stack::Group {
                    solids,
                    exposure_s: time,
                }
            })
            .collect()
    }

    /// The own exposures on the plate that differ from the plate's
    /// `plate_s`, short to long.
    pub fn own_exposures(&self, plate_s: f32) -> Vec<f32> {
        let aside = self.aside_groups();
        let mut times: Vec<f32> = self
            .objects
            .iter()
            .filter(|o| o.kind == VolumeKind::Part && !aside.contains(&o.assembly_id()))
            .filter_map(|o| self.own_time(o.id))
            .filter(|t| (t - plate_s).abs() > 0.005)
            .collect();
        times.sort_by(f32::total_cmp);
        times.dedup_by(|a, b| (*a - *b).abs() <= 0.005);
        times
    }

    /// The own exposure of the model `id` is part of, which its other parts
    /// and the text on it share. `None` cures it for the plate's time.
    pub fn own_time(&self, id: u64) -> Option<f32> {
        let group = self.object(id)?.assembly_id();
        self.objects
            .iter()
            .filter(|o| o.assembly_id() == group)
            .find_map(|o| o.exposure_s)
    }

    /// Gives the model `id` is part of its own exposure `time`, or the
    /// plate's with `None`: every part of it and the text on it.
    pub fn set_own_time(&mut self, id: u64, time: Option<f32>) {
        let Some(group) = self.object(id).map(Object::assembly_id) else {
            return;
        };
        for obj in &mut self.objects {
            if obj.assembly_id() == group {
                obj.exposure_s = time;
            }
        }
        self.changed = self.changed.wrapping_add(1);
    }

    /// Remembers the exposure of every part of the model `id` is part of,
    /// so an undo puts it back.
    pub fn remember_time(&mut self, id: u64) {
        let Some(group) = self.object(id).map(Object::assembly_id) else {
            return;
        };
        let list = self
            .objects
            .iter()
            .filter(|o| o.assembly_id() == group)
            .map(|o| (o.id, o.exposure_s))
            .collect();
        self.push_undo(Undo::Times(list));
    }

    /// Each model's solid and its cuts, for the models whose own exposure
    /// `want` takes.
    fn model_solids(&self, want: impl Fn(Option<f32>) -> bool) -> Vec<Solid> {
        let mut solids = Vec::new();
        // Models set aside beside the plate do not print.
        let mut seen = self.aside_groups();
        for obj in &self.objects {
            let group = obj.assembly_id();
            if !seen.insert(group) {
                continue;
            }
            let exposure = self
                .objects
                .iter()
                .filter(|member| member.assembly_id() == group)
                .find_map(|m| m.exposure_s);
            if want(exposure) {
                solids.extend(self.group_solids(group));
            }
        }
        solids
    }

    /// The solids slicing makes of one assembly: its parts as one body,
    /// hollowed when one of them is, then its negative volumes.
    fn group_solids(&self, group: u64) -> Vec<Solid> {
        let members: Vec<&Object> = self
            .objects
            .iter()
            .filter(|member| member.assembly_id() == group)
            .collect();
        let mut positive = Mesh::empty();
        let mut hollow_from = None;
        let mut closed = true;
        for member in &members {
            if member.kind == VolumeKind::Negative {
                continue;
            }
            closed &= self.mesh_closed(member);
            if hollow_from.is_none() && member.hollow {
                hollow_from = Some(member);
            }
            positive.append(&self.printed_mesh(member));
        }
        if positive.triangle_count() == 0 {
            return Vec::new();
        }
        let (min, max) = positive.bounds().unwrap_or(([0.0; 3], [0.0; 3]));
        let hollow = hollow_from.map(|member| Hollow {
            wall_mm: member.wall_mm,
            bottom_cap_mm: member.bottom_cap_mm,
            top_cap_mm: member.top_cap_mm,
            infill_spacing_mm: member.infill_spacing_mm,
            infill_thickness_mm: member.infill_thickness_mm,
            pattern: member.infill,
            z_min: min[2],
            z_max: max[2],
        });
        let mut solids = vec![Solid {
            vertices: positive.vertices,
            indices: positive.indices,
            hollow,
            negative: false,
            watertight: closed,
            support: false,
        }];
        for member in &members {
            if member.kind != VolumeKind::Negative {
                continue;
            }
            let world = self.printed_mesh(member);
            solids.push(Solid {
                vertices: world.vertices,
                indices: world.indices,
                hollow: None,
                negative: true,
                watertight: self.mesh_closed(member),
                support: false,
            });
        }
        solids
    }

    /// Every support and raft, baked.
    fn support_solids(&self) -> Vec<Solid> {
        let mut solids = Vec::new();
        let (rafts, forest) = self.printed_supports();
        for raft in rafts {
            solids.push(Solid {
                vertices: raft.vertices,
                indices: raft.indices,
                hollow: None,
                negative: false,
                watertight: true,
                support: true,
            });
        }
        if forest.triangle_count() > 0 {
            solids.push(Solid {
                vertices: forest.vertices,
                indices: forest.indices,
                hollow: None,
                negative: false,
                watertight: true,
                support: true,
            });
        }
        solids
    }

    /// The plate as meshes to share: each model with its parts joined and
    /// its engraving cut, then every support and raft as one more. The
    /// notes say what a mesh cannot carry.
    pub fn plate_parts(&self) -> (Vec<(String, Mesh)>, Vec<String>) {
        bake_plate(self.plate_pieces())
    }

    /// What [`Document::plate_parts`] bakes, gathered quickly: each model's
    /// parts and cuts where they sit, and the supports.
    pub fn plate_pieces(&self) -> PlatePieces {
        let mut models = Vec::new();
        // Models set aside beside the plate are not part of the print.
        let mut seen = self.aside_groups();
        for obj in &self.objects {
            let group = obj.assembly_id();
            if !seen.insert(group) {
                continue;
            }
            let members: Vec<&Object> = self
                .objects
                .iter()
                .filter(|m| m.assembly_id() == group)
                .collect();
            let (cuts, solid): (Vec<&Object>, Vec<&Object>) =
                members.iter().partition(|m| m.kind == VolumeKind::Negative);
            if solid.is_empty() {
                continue;
            }
            models.push(PlateModel {
                name: solid[0].name.clone(),
                parts: solid.iter().map(|m| self.printed_mesh(m)).collect(),
                cuts: cuts.iter().map(|m| self.printed_mesh(m)).collect(),
                hollow: solid.iter().any(|m| m.hollow),
            });
        }
        let (rafts, forest) = self.printed_supports();
        let mut supports = forest;
        for raft in &rafts {
            supports.append(raft);
        }
        PlatePieces { models, supports }
    }

    /// Separate shells become their own models. `as_parts` keeps them in one assembly.
    pub fn split_shells(&mut self, id: u64, as_parts: bool) -> Result<usize, &'static str> {
        let obj = self.object(id).cloned().ok_or("No model selected")?;
        let shells = crate::mesh::connected_shells(&self.printed_mesh(&obj));
        if shells.len() < 2 {
            return Err("Model is one shell · Split needs pieces that share no edge");
        }
        let count = shells.len();
        self.push_undo(self.plate_snapshot());
        let tips = self.tips_on_plate(&[id]);
        let holes = self.drains_on_plate(&[id]);
        let old_matrix = Self::matrix(&obj);
        let mut pieces = vec![id];
        let assembly = if as_parts { obj.assembly_id() } else { 0 };
        for (i, shell) in shells.into_iter().enumerate() {
            if i == 0 {
                if let Some(piece) = self.object_mut(id) {
                    set_world_mesh(piece, shell);
                    piece.assembly = assembly;
                    if as_parts {
                        piece.name = format!("{} part", obj.name);
                    }
                }
            } else {
                let new_id = self.alloc();
                let mut piece = obj.clone();
                piece.id = new_id;
                piece.label = None;
                set_world_mesh(&mut piece, shell);
                piece.assembly = assembly;
                piece.name = if as_parts {
                    format!("{} part {}", obj.name, i + 1)
                } else {
                    format!("{} {}", obj.name, i + 1)
                };
                pieces.push(new_id);
                self.objects.push(piece);
            }
        }
        let boxes: Vec<(u64, Vec3, Vec3)> = pieces
            .iter()
            .filter_map(|&p| {
                let (min, max) = Self::world_bounds(self.object(p)?)?;
                Some((p, min, max))
            })
            .collect();
        self.rebase_labels(id, old_matrix, |p| {
            boxes
                .iter()
                .min_by(|a, b| {
                    let da = (p.clamp(a.1, a.2) - p).length_squared();
                    let db = (p.clamp(b.1, b.2) - p).length_squared();
                    da.total_cmp(&db)
                })
                .map_or(id, |b| b.0)
        });
        self.settle_tips(tips, &pieces);
        self.settle_drains(&holes, &pieces);
        self.selection = Selection::Object(id);
        self.touch();
        Ok(count)
    }

    /// Selected models, and any parts already joined to them, become one assembly.
    pub fn assemble(&mut self, ids: &[u64]) -> Result<(), &'static str> {
        let ids: Vec<u64> = ids
            .iter()
            .copied()
            .filter(|id| self.object(*id).is_some())
            .collect();
        if ids.len() < 2 {
            return Err("Shift-click two or more models to assemble");
        }
        let mut groups = HashSet::new();
        for id in &ids {
            if let Some(obj) = self.object(*id) {
                groups.insert(obj.assembly_id());
            }
        }
        let root = ids[0];
        self.push_undo(self.plate_snapshot());
        for obj in &mut self.objects {
            if groups.contains(&obj.assembly_id()) || ids.contains(&obj.id) {
                obj.assembly = root;
            }
        }
        self.selection = Selection::Object(root);
        self.touch();
        Ok(())
    }

    pub fn set_volume_kind(&mut self, id: u64, kind: VolumeKind) {
        if self.object(id).is_none() {
            return;
        }
        self.push_undo(self.plate_snapshot());
        if let Some(obj) = self.object_mut(id) {
            obj.kind = kind;
        }
        self.touch_xform();
    }

    /// Bake `tool` into `keep` and remove the tool model. Exact for closed
    /// meshes; a mesh with holes falls back to a fine voxel grid.
    pub fn boolean_objects(
        &mut self,
        keep: u64,
        tool: u64,
        op: BooleanOp,
    ) -> Result<(), &'static str> {
        if keep == tool {
            return Err("Pick two different models · Shift-click the second");
        }
        let mesh_a = self.solid_input(keep)?;
        let mesh_b = self
            .solid_input(tool)
            .map_err(|_| "Shift-click the other model")?;
        let (result, _) =
            crate::csg::boolean_or_voxel(&mesh_a, &mesh_b, op, None).map_err(|err| match err {
                crate::csg::CsgError::Empty => {
                    "Empty result · the models must overlap to subtract or intersect"
                }
                _ => "Boolean failed · repair both models first",
            })?;
        self.finish_boolean(keep, &[tool], result);
        Ok(())
    }

    /// Copy the model into the eight boxes of a 4 by 2 RERF grid.
    /// Each copy is centered in its box. Nothing extra is added to the mesh.
    pub fn spread_on_rerf(
        &mut self,
        id: u64,
        plate_x: f32,
        plate_y: f32,
        plate_z: f32,
    ) -> Result<RerfSpread, &'static str> {
        self.spread_on_rerf_with_times(id, plate_x, plate_y, plate_z, &[])
    }

    /// Copy the model into up to eight boxes of a 4 by 2 RERF grid, giving
    /// each copy its own exposure from `times` when non-empty. Printers
    /// without firmware RERF support (such as the UniFormation GK3 Ultra)
    /// cure these copies in stacked same-Z steps.
    pub fn spread_on_rerf_with_times(
        &mut self,
        id: u64,
        plate_x: f32,
        plate_y: f32,
        plate_z: f32,
        times: &[f32],
    ) -> Result<RerfSpread, &'static str> {
        let obj = self.object(id).cloned().ok_or("No model selected")?;
        let source = self.printed_mesh(&obj);
        let (min, max) = source.bounds().ok_or("Model has no triangles")?;
        let slots = rerf_slots(plate_x, plate_y);
        if slots.len() < 2 {
            return Err("Plate too small for a RERF grid");
        }
        let count = if times.is_empty() {
            slots.len()
        } else {
            slots.len().min(times.len())
        };
        if count == 0 {
            return Err("No exposure times given for the RERF grid");
        }
        let width = (max[0] - min[0]).max(0.2);
        let depth = (max[1] - min[1]).max(0.2);
        let height = (max[2] - min[2]).max(0.2);
        let slot = &slots[0];
        let fit = (slot.width / width)
            .min(slot.depth / depth)
            .min((plate_z - 0.4).max(0.2) / height)
            .clamp(0.02, 1.0);
        self.push_undo(self.plate_snapshot());
        self.supports.retain(|support| support.object_id != id);
        self.drains.retain(|drain| drain.object_id != Some(id));
        let text = self.labels_on(id);
        self.objects.retain(|o| !text.contains(&o.id));
        let base = obj.name.clone();
        for (i, slot) in slots.iter().take(count).enumerate() {
            let mut placed = source.clone();
            let center = [(min[0] + max[0]) * 0.5, (min[1] + max[1]) * 0.5, min[2]];
            for v in &mut placed.vertices {
                v[0] = slot.center_x + (v[0] - center[0]) * fit;
                v[1] = slot.center_y + (v[1] - center[1]) * fit;
                v[2] = (v[2] - center[2]) * fit;
            }
            let step_time = times.get(i).copied();
            let name = match step_time {
                Some(t) => format!(
                    "{base} {} ({})",
                    slot.index,
                    crate::exposure_test::label(t, &times[..count])
                ),
                None => format!("{base} {}", slot.index),
            };
            if i == 0 {
                if let Some(piece) = self.object_mut(id) {
                    set_world_mesh(piece, placed);
                    piece.assembly = 0;
                    piece.name = name;
                    if step_time.is_some() {
                        piece.exposure_s = step_time;
                    }
                }
            } else {
                let new_id = self.alloc();
                let mut piece = obj.clone();
                piece.id = new_id;
                piece.label = None;
                set_world_mesh(&mut piece, placed);
                piece.assembly = 0;
                piece.name = name;
                if step_time.is_some() {
                    piece.exposure_s = step_time;
                }
                self.objects.push(piece);
            }
        }
        self.selection = Selection::Object(id);
        self.touch();
        Ok(RerfSpread {
            count: count as u32,
            scale: fit,
        })
    }

    /// Rafts and the support forest, each model with its own settings.
    pub fn baked_supports(&self) -> (Vec<Mesh>, Mesh) {
        Self::bake(self.display_supports())
    }

    /// [`Self::baked_supports`] of the models that print: those set aside
    /// beside the plate are left out.
    pub fn printed_supports(&self) -> (Vec<Mesh>, Mesh) {
        let aside = self.aside_groups();
        Self::bake(self.supports_where(|id| {
            self.object(id)
                .is_none_or(|obj| !aside.contains(&obj.assembly_id()))
        }))
    }

    fn bake((rafts, parts): (Vec<Mesh>, supports::SupportParts)) -> (Vec<Mesh>, Mesh) {
        let mut forest = Mesh {
            vertices: Vec::new(),
            indices: Vec::new(),
        };
        parts.append_into(&mut forest);
        (rafts, forest)
    }

    /// Rafts plus each support piece, so the view can hide a piece.
    /// The slice uses [`Self::baked_supports`], which joins these pieces back.
    pub fn display_supports(&self) -> (Vec<Mesh>, supports::SupportParts) {
        self.supports_where(|_| true)
    }

    /// The rafts and support pieces of the models `keep` takes.
    fn supports_where(&self, keep: impl Fn(u64) -> bool) -> (Vec<Mesh>, supports::SupportParts) {
        let mut rafts = Vec::new();
        let mut parts = supports::SupportParts::empty();
        for (_, routed) in self
            .routed_forests()
            .into_iter()
            .filter(|(id, _)| keep(*id))
        {
            if let Some(raft) = &routed.raft {
                rafts.push(raft.clone());
            }
            parts.append(&routed.parts);
        }
        (rafts, parts)
    }

    pub fn drain_inputs(&self) -> Vec<Drain> {
        let aside = self.aside_groups();
        self.drains
            .iter()
            .filter(|d| {
                d.object_id
                    .and_then(|id| self.object(id))
                    .is_none_or(|obj| !aside.contains(&obj.assembly_id()))
            })
            .map(|d| {
                let (origin, axis) = self.drain_world(d);
                Drain {
                    origin: origin.to_array(),
                    axis: axis.to_array(),
                    radius_mm: d.radius_mm,
                    inner_radius_mm: d.inner_radius(),
                    extend_mm: d.extend_mm,
                    depth_mm: d.depth_mm,
                }
            })
            .collect()
    }

    /// A hole's mouth and the way it runs into the model, in plate
    /// coordinates.
    pub fn drain_world(&self, drain: &DrainHole) -> (Vec3, Vec3) {
        match drain.object_id.and_then(|id| self.object(id)) {
            Some(obj) => {
                let m = Self::matrix(obj);
                (
                    m.transform_point3(drain.origin),
                    m.transform_vector3(drain.axis).normalize_or(Vec3::Z),
                )
            }
            None => (drain.origin, drain.axis),
        }
    }

    /// `drain`, given in plate coordinates, kept on model `id` from now on.
    fn on_model(&self, mut drain: DrainHole, id: u64) -> DrainHole {
        if let Some(obj) = self.object(id) {
            let inv = Self::matrix(obj).inverse();
            drain.origin = inv.transform_point3(drain.origin);
            drain.axis = inv.transform_vector3(drain.axis).normalize_or(Vec3::Z);
            drain.object_id = Some(id);
        }
        drain
    }

    /// Takes the holes in models `ids` off them, into plate coordinates,
    /// before those models are rewritten. Returns the holes taken off.
    pub(super) fn drains_on_plate(&mut self, ids: &[u64]) -> Vec<u64> {
        let mut taken = Vec::new();
        for i in 0..self.drains.len() {
            let drain = self.drains[i];
            if drain.object_id.is_some_and(|id| ids.contains(&id)) {
                let (origin, axis) = self.drain_world(&drain);
                let hole = &mut self.drains[i];
                hole.origin = origin;
                hole.axis = axis;
                hole.object_id = None;
                taken.push(hole.id);
            }
        }
        taken
    }

    /// Puts holes taken off by [`Self::drains_on_plate`] back: each goes in
    /// the model of `onto` nearest its mouth, in that model's frame.
    pub(super) fn settle_drains(&mut self, holes: &[u64], onto: &[u64]) {
        for i in 0..self.drains.len() {
            let drain = self.drains[i];
            if !holes.contains(&drain.id) {
                continue;
            }
            let near = onto
                .iter()
                .filter_map(|&id| {
                    let obj = self.object(id)?;
                    let (min, max) = Self::world_bounds(obj)?;
                    let gap = (drain.origin.clamp(min, max) - drain.origin).length();
                    (gap <= 2.0).then_some((gap, id))
                })
                .min_by(|a, b| a.0.total_cmp(&b.0));
            if let Some((_, id)) = near {
                self.drains[i] = self.on_model(drain, id);
            }
        }
        // A hole whose piece went goes too.
        self.drains
            .retain(|drain| !holes.contains(&drain.id) || drain.object_id.is_some());
    }

    /// Holes in model `id` after its mesh was rewritten with a new frame:
    /// `old` maps the frame they were in to where it now is on the plate.
    pub(super) fn rebase_drains(&mut self, id: u64, old: Mat4) {
        let Some(new) = self.object(id).map(|obj| Self::matrix(obj).inverse()) else {
            return;
        };
        let to = new * old;
        for drain in &mut self.drains {
            if drain.object_id == Some(id) {
                drain.origin = to.transform_point3(drain.origin);
                drain.axis = to.transform_vector3(drain.axis).normalize_or(Vec3::Z);
            }
        }
    }

    /// Closest triangle hit. Returns the object id, the point, and the geometric normal.
    pub fn raycast(&self, origin: Vec3, dir: Vec3) -> Option<(u64, Vec3, Vec3)> {
        self.raycast_visible(origin, dir, &HashSet::new(), None)
    }

    /// Closest hit on a model that is still shown. `clip` is `(bottom, top)`:
    /// hits outside that slab are dropped, so a click lands on the surface
    /// the cut left visible.
    pub fn raycast_visible(
        &self,
        origin: Vec3,
        dir: Vec3,
        hidden: &HashSet<u64>,
        clip: Option<(f32, f32)>,
    ) -> Option<(u64, Vec3, Vec3)> {
        self.raycast_with(origin, dir, hidden, clip, |obj| self.pick_bvh(obj))
            .map(|(id, p, n, _)| (id, p, n))
    }

    /// [`Document::raycast_visible`] on the untextured mesh, with the face
    /// index that was hit (used by painting, whose flags live on untextured faces).
    pub fn raycast_face(
        &self,
        origin: Vec3,
        dir: Vec3,
        hidden: &HashSet<u64>,
        clip: Option<(f32, f32)>,
    ) -> Option<(u64, Vec3, Vec3, u32)> {
        self.raycast_with(origin, dir, hidden, clip, |obj| self.shape(obj).1)
    }

    fn raycast_with(
        &self,
        origin: Vec3,
        dir: Vec3,
        hidden: &HashSet<u64>,
        clip: Option<(f32, f32)>,
        bvh_of: impl Fn(&Object) -> Arc<Bvh>,
    ) -> Option<(u64, Vec3, Vec3, u32)> {
        let mut best: Option<(f32, u64, Vec3, Vec3, u32)> = None;
        let mut hits = Vec::new();
        for obj in &self.objects {
            if hidden.contains(&obj.id) {
                continue;
            }
            let bvh = bvh_of(obj);
            let limit = best.map(|(t, ..)| t).unwrap_or(f32::MAX);
            let found = match clip {
                None => bvh.raycast(origin, dir, limit),
                Some((lo, hi)) => {
                    bvh.ray_all(origin, dir, limit, &mut hits);
                    hits.iter()
                        .find(|h| h.point.z <= hi + 0.02 && h.point.z >= lo - 0.02)
                        .copied()
                }
            };
            if let Some(hit) = found
                && best.map(|(bt, ..)| hit.t < bt).unwrap_or(true)
            {
                // Report the normal facing the camera, like a picked face would.
                let n = if hit.normal.dot(dir) > 0.0 {
                    -hit.normal
                } else {
                    hit.normal
                };
                best = Some((hit.t, obj.id, hit.point, n, hit.tri));
            }
        }
        best.map(|(_, id, p, n, face)| (id, p, n, face))
    }
}

/// Text on models.
impl Document {
    /// Text sitting on `host`.
    pub fn labels_on(&self, host: u64) -> Vec<u64> {
        self.objects
            .iter()
            .filter(|o| o.label_host() == Some(host))
            .map(|o| o.id)
            .collect()
    }

    /// The model a click on `id` means: the model under it for text on a
    /// model, otherwise the object itself.
    pub fn owner(&self, id: u64) -> u64 {
        self.object(id)
            .and_then(Object::label_host)
            .filter(|&host| self.object(host).is_some())
            .unwrap_or(id)
    }

    /// Keeps all text on its model: same place on the plate, same assembly.
    /// Text whose model is gone stays where it is, so an undo can bring the
    /// model back underneath it.
    pub fn sync_labels(&mut self) {
        if !self.objects.iter().any(|o| o.label_host().is_some()) {
            return;
        }
        let hosts: HashMap<u64, (Vec3, Vec3, Vec3, u64)> = self
            .objects
            .iter()
            .filter(|o| o.label_host().is_none())
            .map(|o| (o.id, (o.position, o.rotation_deg, o.scale, o.assembly_id())))
            .collect();
        for obj in &mut self.objects {
            let Some(host) = obj.label_host() else {
                continue;
            };
            if let Some(&(position, rotation, scale, assembly)) = hosts.get(&host) {
                obj.position = position;
                obj.rotation_deg = rotation;
                obj.scale = scale;
                obj.assembly = assembly;
            }
        }
    }

    fn build_label(&self, label: &Label, engrave: bool) -> Result<label::Built, String> {
        if label.host == 0 {
            return label::build(label, engrave, None);
        }
        let host = self
            .object(label.host)
            .ok_or_else(|| format!("The model under this {} no longer exists", label.noun()))?;
        let (_, surface) = self.shape(host);
        label::build(label, engrave, Some((Self::matrix(host), &surface)))
    }

    /// Puts text where a click landed on `host`. `view_up` is the camera's
    /// up, so the letters read upright from where the user is looking.
    /// Returns the text's id and what the user should hear about it.
    pub fn add_label(
        &mut self,
        host: u64,
        point: Vec3,
        normal: Vec3,
        view_up: Vec3,
        template: &Label,
        engrave: bool,
    ) -> Result<(u64, label::Notes), String> {
        let host_obj = self.object(host).ok_or("Click a model to place text")?;
        if host_obj.label.is_some() {
            return Err("Text cannot go on text · click the model".into());
        }
        let matrix = Self::matrix(host_obj);
        let (position, rotation_deg, scale) =
            (host_obj.position, host_obj.rotation_deg, host_obj.scale);
        let (assembly, support) = (host_obj.assembly_id(), host_obj.support);
        let mut label = template.clone();
        label.host = host;
        label.place(matrix, point, normal, view_up);
        let built = self.build_label(&label, engrave)?;
        let id = self.alloc();
        let mut obj = Object {
            id,
            name: label.title(),
            mesh: Arc::new(built.mesh),
            position,
            rotation_deg,
            scale,
            assembly,
            kind: if engrave {
                VolumeKind::Negative
            } else {
                VolumeKind::Part
            },
            hollow: false,
            wall_mm: 2.0,
            bottom_cap_mm: 1.5,
            top_cap_mm: 1.5,
            infill: InfillPattern::None,
            infill_spacing_mm: DEFAULT_INFILL_SPACING_MM,
            infill_thickness_mm: DEFAULT_INFILL_THICKNESS_MM,
            support,
            mesh_rev: next_mesh_rev(),
            bounds_min: [0.0; 3],
            bounds_max: [0.0; 3],
            label: Some(Box::new(label)),
            paint: None,
            paint_rev: next_mesh_rev(),
            texture: Texture::default(),
            exposure_s: None,
        };
        cache_bounds(&mut obj);
        self.objects.push(obj);
        self.push_undo(Undo::Added {
            id,
            drains: Vec::new(),
        });
        self.selection = Selection::Object(id);
        self.touch();
        Ok((id, built.notes))
    }

    /// A text model of its own, lying letters-up with its base at zero.
    pub fn add_text_model(&mut self, template: &Label, engrave: bool) -> Result<u64, String> {
        let label = Label {
            host: 0,
            anchor: [0.0; 3],
            normal: [0.0, 0.0, 1.0],
            up: [0.0, 1.0, 0.0],
            ..template.clone()
        };
        let built = self.build_label(&label, engrave)?;
        let id = self.spawn_object(label.title(), built.mesh);
        if let Some(obj) = self.object_mut(id) {
            obj.kind = if engrave {
                VolumeKind::Negative
            } else {
                VolumeKind::Part
            };
            obj.label = Some(Box::new(label));
        }
        self.push_undo(Undo::Added {
            id,
            drains: Vec::new(),
        });
        self.selection = Selection::Object(id);
        self.touch();
        Ok(id)
    }

    /// Rebuilds text with new settings. With `undo`, the text as it was is
    /// remembered first; a slider drag remembers once, when it starts.
    /// Returns what the user should hear about the new text.
    pub fn edit_label(
        &mut self,
        id: u64,
        label: Label,
        engrave: bool,
        undo: bool,
    ) -> Result<label::Notes, String> {
        let before = self.object(id).ok_or("Text no longer exists")?.clone();
        let built = self.build_label(&label, engrave)?;
        if undo {
            self.push_undo(Undo::Object(Box::new(before)));
        }
        let Some(obj) = self.object_mut(id) else {
            return Err("Text no longer exists".into());
        };
        obj.mesh = Arc::new(built.mesh);
        obj.mesh_rev = next_mesh_rev();
        obj.drop_paint();
        obj.kind = if engrave {
            VolumeKind::Negative
        } else {
            VolumeKind::Part
        };
        obj.name = label.title();
        obj.label = Some(Box::new(label));
        cache_bounds(obj);
        self.touch();
        Ok(built.notes)
    }

    /// Slides text to another spot on its model, keeping its turn.
    pub fn slide_label(
        &mut self,
        id: u64,
        point: Vec3,
        normal: Vec3,
        undo: bool,
    ) -> Result<label::Notes, String> {
        let obj = self.object(id).ok_or("Text no longer exists")?;
        let mut label = obj.label.as_deref().cloned().ok_or("Not text")?;
        let engrave = obj.kind == VolumeKind::Negative;
        let host = self
            .object(label.host)
            .ok_or("Only text on a model can slide")?;
        label.slide(Self::matrix(host), point, normal);
        self.edit_label(id, label, engrave, undo)
    }

    /// Rebuilds the text on `host` where it is, after the host changed.
    fn rebuild_labels_on(&mut self, host: u64) {
        for id in self.labels_on(host) {
            if let Some(obj) = self.object(id)
                && let Some(label) = obj.label.as_deref().cloned()
            {
                let engrave = obj.kind == VolumeKind::Negative;
                let _ = self.edit_label(id, label, engrave, false);
            }
        }
    }

    /// Copies of the text on `from`, put on `to`. A copy's mesh is in the
    /// same frame, so the text lands in the same spot on the copy.
    fn copy_labels(&mut self, from: u64, to: u64) {
        let assembly = self.object(to).map_or(to, Object::assembly_id);
        for id in self.labels_on(from) {
            let Some(mut copy) = self.object(id).cloned() else {
                continue;
            };
            copy.id = self.alloc();
            copy.assembly = assembly;
            if let Some(label) = copy.label.as_mut() {
                label.host = to;
            }
            self.objects.push(copy);
        }
    }

    /// After a model's mesh was rewritten in a new frame, keeps its text in
    /// the same place on the plate, on whichever piece `to_of` picks for
    /// the text's plate anchor.
    fn rebase_labels(&mut self, from: u64, old: Mat4, to_of: impl Fn(Vec3) -> u64) {
        for id in self.labels_on(from) {
            let Some(anchor) = self
                .object(id)
                .and_then(|o| o.label.as_deref())
                .map(|l| old.transform_point3(Vec3::from_array(l.anchor)))
            else {
                continue;
            };
            let to = to_of(anchor);
            self.rebase_one_label(id, old, to);
        }
    }

    fn rebase_one_label(&mut self, id: u64, old: Mat4, to: u64) {
        let Some(new) = self.object(to).map(Self::matrix) else {
            return;
        };
        let map = new.inverse() * old;
        let linear = Mat3::from_mat4(map);
        let normals = linear.inverse().transpose();
        let Some(obj) = self.object_mut(id) else {
            return;
        };
        let mut mesh = obj
            .mesh
            .transformed(|p| map.transform_point3(Vec3::from_array(p)).to_array());
        if map.determinant() < 0.0 {
            mesh.flip_winding();
        }
        obj.mesh = Arc::new(mesh);
        obj.mesh_rev = next_mesh_rev();
        obj.drop_paint();
        cache_bounds(obj);
        if let Some(label) = obj.label.as_mut() {
            label.host = to;
            label.anchor = map
                .transform_point3(Vec3::from_array(label.anchor))
                .to_array();
            label.normal = (normals * Vec3::from_array(label.normal))
                .try_normalize()
                .unwrap_or(Vec3::Z)
                .to_array();
            label.up = (linear * Vec3::from_array(label.up))
                .try_normalize()
                .unwrap_or(Vec3::Y)
                .to_array();
        }
    }
}

impl Default for Document {
    fn default() -> Self {
        Self::new()
    }
}

/// A model to put on the plate with [`Document::add_models`].
#[derive(Debug)]
pub struct NewModel {
    pub name: String,
    /// In the model's own frame; it turns about that frame's origin.
    pub mesh: Mesh,
    /// Where the model's origin goes.
    pub at: Vec3,
    /// How far it turns about Z, in degrees.
    pub turn_deg: f32,
    pub exposure_s: Option<f32>,
}

#[derive(Clone, Copy, Debug)]
pub struct RerfSpread {
    pub count: u32,
    pub scale: f32,
}

/// One box of the RERF grid: its zone number, its middle and its size.
pub(crate) struct RerfSlot {
    pub(crate) index: u8,
    pub(crate) center_x: f32,
    pub(crate) center_y: f32,
    pub(crate) width: f32,
    pub(crate) depth: f32,
}

/// Four columns and two rows. Zone 1 is the front-left box (low X, low Y),
/// then left to right, front row then back row. A model is fit inside its
/// box with a small margin so it does not cross into the next exposure.
pub(crate) fn rerf_slots(plate_x: f32, plate_y: f32) -> Vec<RerfSlot> {
    const COLS: u32 = 4;
    const ROWS: u32 = 2;
    if plate_x < 48.0 || plate_y < 24.0 {
        return Vec::new();
    }
    let cell_w = plate_x / COLS as f32;
    let cell_h = plate_y / ROWS as f32;
    if cell_w < 12.0 || cell_h < 12.0 {
        return Vec::new();
    }
    let margin = 2.0_f32.min(cell_w * 0.08).min(cell_h * 0.08);
    let mut slots = Vec::with_capacity((COLS * ROWS) as usize);
    let mut index = 1u8;
    for row in 0..ROWS {
        for col in 0..COLS {
            slots.push(RerfSlot {
                index,
                center_x: (col as f32 + 0.5) * cell_w,
                center_y: (row as f32 + 0.5) * cell_h,
                width: (cell_w - margin * 2.0).max(1.0),
                depth: (cell_h - margin * 2.0).max(1.0),
            });
            index += 1;
        }
    }
    slots
}

fn cache_bounds(obj: &mut Object) {
    if let Some((min, max)) = obj.mesh.bounds() {
        obj.bounds_min = min;
        obj.bounds_max = max;
    }
}

/// The middle of a mesh's box.
fn box_centre(mesh: &Mesh) -> Vec3 {
    mesh.bounds().map_or(Vec3::ZERO, |(lo, hi)| {
        (Vec3::from_array(lo) + Vec3::from_array(hi)) * 0.5
    })
}

/// Gives `obj` a mesh given in plate coordinates, with no turn or scale.
/// The model's own origin goes to the middle of its box, so turning or
/// scaling it later works about its middle, not about the plate's corner.
fn set_world_mesh(obj: &mut Object, mesh: Mesh) {
    let centre = box_centre(&mesh);
    obj.mesh = Arc::new(mesh.transformed(|p| (Vec3::from_array(p) - centre).to_array()));
    obj.position = centre;
    obj.rotation_deg = Vec3::ZERO;
    obj.scale = Vec3::ONE;
    obj.mesh_rev = next_mesh_rev();
    obj.drop_paint();
    cache_bounds(obj);
}

fn largest_face(mesh: &Mesh) -> Option<(Vec3, f32)> {
    face_areas(mesh)
        .into_iter()
        .max_by(|a, b| a.1.total_cmp(&b.1))
}

fn face_areas(mesh: &Mesh) -> Vec<(Vec3, f32)> {
    let mut out = Vec::new();
    for tri in mesh.indices.chunks_exact(3) {
        let a = mesh.vertices[tri[0] as usize];
        let b = mesh.vertices[tri[1] as usize];
        let c = mesh.vertices[tri[2] as usize];
        let n = face_normal(a, b, c);
        let ux = b[0] - a[0];
        let uy = b[1] - a[1];
        let uz = b[2] - a[2];
        let vx = c[0] - a[0];
        let vy = c[1] - a[1];
        let vz = c[2] - a[2];
        let cross = [uy * vz - uz * vy, uz * vx - ux * vz, ux * vy - uy * vx];
        let area = 0.5 * (cross[0] * cross[0] + cross[1] * cross[1] + cross[2] * cross[2]).sqrt();
        if area > 0.05 {
            out.push((Vec3::from_array(n), area));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::box_mesh;
    use crate::supports::SupportMode;

    #[test]
    fn copies_and_undo_steps_share_a_mesh_until_it_changes() {
        let mut doc = Document::new();
        let id = doc.add_mesh("Box".into(), box_mesh([0.0; 3], [8.0; 3]));
        let mesh = Arc::clone(&doc.object(id).unwrap().mesh);
        let before = doc.object(id).unwrap().position;
        let undos = doc.undo.len();
        let added = doc.fill_bed(id, 200.0, 120.0).unwrap();
        assert!(added > UNDO_STEPS);
        assert!(doc.objects.iter().all(|o| Arc::ptr_eq(&o.mesh, &mesh)));
        // One undo takes all of them back, however many there are.
        assert_eq!(doc.undo.len(), undos + 1);
        assert!(doc.undo());
        assert_eq!(doc.objects.len(), 1);
        assert_eq!(doc.object(id).unwrap().position, before);
        assert!(doc.redo());
        assert_eq!(doc.objects.len(), added + 1);
        // Turning one inside out leaves the others as they were.
        let other = doc.objects[1].id;
        doc.flip_normals(other);
        assert!(!Arc::ptr_eq(&doc.object(other).unwrap().mesh, &mesh));
        assert!(Arc::ptr_eq(&doc.object(id).unwrap().mesh, &mesh));
        // A move keeps no copy of the mesh, however often.
        let shares = Arc::strong_count(&mesh);
        for _ in 0..50 {
            doc.push_xform_undo(id);
        }
        assert_eq!(Arc::strong_count(&mesh), shares);
    }

    #[test]
    fn copies_that_fit_count_as_a_change_and_one_undo() {
        let mut doc = Document::new();
        let id = doc.add_mesh("Box".into(), box_mesh([0.0; 3], [20.0, 20.0, 8.0]));
        let (undos, changed) = (doc.undo.len(), doc.changed);
        // Forty asked for, and room for fewer.
        let added = doc.duplicate_copies(id, 40, 2.0, 70.0, 70.0).unwrap();
        assert!(added > 1 && added < 40);
        assert_ne!(doc.changed, changed);
        assert_eq!(doc.undo.len(), undos + 1);
        assert!(doc.undo());
        assert_eq!(doc.objects.len(), 1);
        // None fits: nothing to undo, and the redo is still there.
        let changed = doc.changed;
        assert!(doc.duplicate_copies(id, 5, 2.0, 21.0, 21.0).is_err());
        assert_eq!((doc.undo.len(), doc.changed), (undos, changed));
        assert!(doc.redo());
    }

    #[test]
    fn undoing_a_layout_puts_plate_holes_back_under_their_models() {
        let mut doc = Document::new();
        doc.plate_mm = Some(Vec3::new(60.0, 40.0, 100.0));
        let fits = doc.add_mesh("fits".into(), box_mesh([0.0; 3], [45.0, 30.0, 10.0]));
        let aside = doc.add_mesh("aside".into(), box_mesh([0.0; 3], [30.0, 20.0, 10.0]));
        doc.object_mut(fits).unwrap().position.x += 100.0;
        doc.object_mut(aside).unwrap().position.x += 200.0;
        let (lo, hi) = Document::display_bounds(doc.object(aside).unwrap()).unwrap();
        // A hole on the plate, as in plates from before 0.3.
        doc.drains.push(DrainHole {
            id: 900,
            object_id: None,
            origin: (lo + hi) * 0.5,
            axis: Vec3::Z,
            radius_mm: 1.0,
            depth_mm: 3.0,
            inner_radius_mm: 0.0,
            extend_mm: 0.5,
        });
        let before = doc.drains[0].origin;
        let undos = doc.undo.len();
        assert_eq!(doc.arrange(&[fits, aside], 60.0, 40.0), (1, 1));
        assert_ne!(doc.drains[0].origin, before);
        assert_eq!(doc.undo.len(), undos + 1);
        assert!(doc.undo());
        assert_eq!(doc.drains[0].origin, before);
    }

    #[test]
    fn a_models_settings_can_be_put_back_with_its_holes() {
        let mut doc = Document::new();
        let id = doc.add_mesh("Box".into(), box_mesh([0.0; 3], [20.0; 3]));
        let before = doc.object(id).unwrap().clone();
        let obj = doc.object_mut(id).unwrap();
        obj.hollow = true;
        obj.wall_mm = 3.0;
        doc.remember_model(before);
        assert!(doc.undo());
        assert!(!doc.object(id).unwrap().hollow);
        assert!(doc.redo());
        let obj = doc.object(id).unwrap();
        assert!(obj.hollow && obj.wall_mm == 3.0);
    }

    #[test]
    fn rescaling_keeps_models_mirrored_and_standing_where_they_were() {
        let mut doc = Document::new();
        let id = doc.add_mesh(
            "Box".into(),
            crate::mesh::box_mesh([0.0; 3], [10.0, 20.0, 30.0]),
        );
        doc.mirror(id, 0);
        let floor = Document::world_bounds(doc.object(id).unwrap()).unwrap().0.z;
        doc.push_xform_undo(id);
        doc.rescale(&[id], |_| Vec3::splat(1.5));
        let obj = doc.object(id).unwrap();
        assert_eq!(obj.scale, Vec3::new(-1.5, 1.5, 1.5));
        let (lo, hi) = Document::world_bounds(obj).unwrap();
        assert!((hi - lo - Vec3::new(15.0, 30.0, 45.0)).abs().max_element() < 1e-3);
        assert!((lo.z - floor).abs() < 1e-3);
        doc.rescale(&[id], |s| s * Vec3::new(2.0, 1.0, 1.0));
        assert_eq!(doc.object(id).unwrap().scale, Vec3::new(-3.0, 1.5, 1.5));
        assert!(doc.undo());
        assert_eq!(doc.object(id).unwrap().scale, Vec3::new(-1.0, 1.0, 1.0));
    }

    #[test]
    fn a_models_resin_follows_its_scale_and_mesh() {
        let mut doc = Document::new();
        let id = doc.add_mesh("cube".into(), box_mesh([0.0; 3], [10.0; 3]));
        let ml = |doc: &Document| doc.solid_ml(doc.object(id).unwrap());
        assert!((ml(&doc) - 1.0).abs() < 1e-4);
        doc.object_mut(id).unwrap().scale = Vec3::new(2.0, 2.0, -2.0);
        assert!((ml(&doc) - 8.0).abs() < 1e-3);
        doc.object_mut(id).unwrap().scale = Vec3::ONE;
        assert!(doc.replace_mesh(id, box_mesh([0.0; 3], [10.0, 10.0, 20.0])));
        assert!((ml(&doc) - 2.0).abs() < 1e-3);
    }

    #[test]
    fn each_object_of_a_3mf_file_comes_in_as_a_model() {
        let dir = std::env::temp_dir().join(format!("amber-import-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("kit.3mf");
        let lid = box_mesh([0.0, 0.0, 5.0], [20.0, 20.0, 8.0]);
        let tray = box_mesh([30.0, 0.0, 0.0], [60.0, 20.0, 10.0]);
        crate::mesh::save_parts(&[("Lid".into(), lid), ("Tray".into(), tray)], &path).unwrap();
        let mut doc = Document::new();
        let ids = doc.import(&path).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        let names: Vec<&str> = ids
            .iter()
            .map(|&id| doc.object(id).unwrap().name.as_str())
            .collect();
        assert_eq!(names, ["Lid", "Tray"]);
        let boxes = |doc: &Document| -> Vec<(Vec3, Vec3)> {
            ids.iter()
                .map(|&id| Document::world_bounds(doc.object(id).unwrap()).unwrap())
                .collect()
        };
        // Each on the plate, 10 mm apart as in the file.
        let [lid, tray] = boxes(&doc)[..] else {
            panic!("two models")
        };
        assert!(lid.0.z.abs() < 1e-4 && tray.0.z.abs() < 1e-4);
        assert!((tray.0.x - lid.1.x - 10.0).abs() < 1e-3);
        // Moved together into the middle of the plate.
        assert!(doc.center_group_on_plate(&ids, 120.0, 80.0));
        let [lid, tray] = boxes(&doc)[..] else {
            panic!("two models")
        };
        assert!((lid.0.x + tray.1.x - 120.0).abs() < 1e-3);
        assert!((tray.0.x - lid.1.x - 10.0).abs() < 1e-3);
        assert!(!doc.center_group_on_plate(&ids, 50.0, 80.0));
        // One undo takes the file back off the plate.
        assert!(doc.undo());
        assert!(doc.objects.is_empty());
    }

    #[test]
    fn a_part_on_its_supports_in_a_3mf_file_stays_on_them() {
        let dir = std::env::temp_dir().join(format!("amber-stack-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("supported.3mf");
        // As Amber writes a supported plate: the model lifted 5 mm, the
        // supports from the plate up into it, and a loose part beside them
        // that the file left in the air.
        let model = box_mesh([0.0, 0.0, 5.0], [20.0, 20.0, 25.0]);
        let supports = box_mesh([2.0, 2.0, 0.0], [18.0, 18.0, 5.4]);
        let loose = box_mesh([40.0, 0.0, 7.0], [50.0, 10.0, 12.0]);
        crate::mesh::save_parts(
            &[
                ("Model".into(), model),
                ("Supports".into(), supports),
                ("Loose".into(), loose),
            ],
            &path,
        )
        .unwrap();
        let mut doc = Document::new();
        let ids = doc.import(&path).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        let low = |i: usize| {
            Document::world_bounds(doc.object(ids[i]).unwrap())
                .unwrap()
                .0
                .z
        };
        assert!(
            (low(0) - 5.0).abs() < 1e-3,
            "the model stays on its supports"
        );
        assert!(low(1).abs() < 1e-3, "the supports stand on the plate");
        assert!(low(2).abs() < 1e-3, "a part on its own is set down");
    }

    /// Supports for `mesh` with a preset, then a real slice. Returns the
    /// number of tips, the tips that could not be routed, and the islands
    /// the slicer still finds.
    fn supported_slice(mesh: Mesh, preset: usize, layer: f32) -> (usize, usize, usize) {
        supported_slice_in(mesh, preset, SupportMode::Tree, layer)
    }

    fn supported_slice_in(
        mesh: Mesh,
        preset: usize,
        mode: SupportMode,
        layer: f32,
    ) -> (usize, usize, usize) {
        let settings = crate::printer::PrintSettings {
            layer_mm: layer,
            ..Default::default()
        };
        let mut doc = Document::new();
        doc.layer_mm = layer;
        doc.print = Some((crate::printer::Machine::photon_m3_max(), settings.clone()));
        let id = doc.add_mesh("part".into(), mesh);
        doc.center_on_plate(id, 120.0, 80.0);
        doc.drop_object(id);
        doc.set_preset(preset);
        doc.object_mut(id).unwrap().support.style.mode = mode;
        assert!(doc.add_auto_supports(), "no supports were added");
        let failed = doc
            .routed_forests()
            .iter()
            .map(|(_, r)| r.forest.failed.len())
            .sum();
        let solids = doc.solids();
        let sliced = crate::slice::slice(crate::slice::Request {
            solids: &solids,
            drains: &[],
            machine: crate::printer::Machine::photon_m3_max(),
            settings: &settings,
            cancel: None,
            progress: None,
        })
        .unwrap();
        let islands = sliced.layers.iter().map(|l| l.islands.len()).sum();
        (doc.supports.len(), failed, islands)
    }

    /// Quarter turn about X, which keeps the winding.
    fn lay_down(mut mesh: Mesh) -> Mesh {
        for v in &mut mesh.vertices {
            *v = [v[0], -v[2], v[1]];
        }
        mesh
    }

    #[test]
    fn supported_shapes_slice_without_islands() {
        let cases = [
            ("ball", crate::shapes::sphere(6.0)),
            ("ring", crate::shapes::torus(9.0, 2.5)),
            ("log", lay_down(crate::shapes::cylinder(4.0, 16.0))),
            ("bridge", crate::mesh::overhang_bridge(60.0, 40.0)),
        ];
        for (name, mesh) in cases {
            for preset in 0..supports::PRESETS.len() {
                for mode in [SupportMode::Tree, SupportMode::Pillars] {
                    let (tips, failed, islands) =
                        supported_slice_in(mesh.clone(), preset, mode, 0.1);
                    let what = format!("{name}/{preset}/{}", mode.label());
                    assert!(tips > 0, "{what}: no tips");
                    assert_eq!(failed, 0, "{what}: {failed} of {tips} tips failed");
                    assert_eq!(islands, 0, "{what}: {islands} islands left");
                }
            }
        }
    }

    /// The bundled Benchy at full resolution. Slow in a debug build, so run
    /// it with `cargo test --release -- --ignored`.
    #[test]
    #[ignore]
    fn a_supported_benchy_has_no_islands() {
        for preset in 0..supports::PRESETS.len() {
            let (tips, failed, islands) = supported_slice(crate::shapes::benchy(), preset, 0.05);
            assert!(
                failed * 50 <= tips,
                "preset {preset}: {failed} of {tips} failed"
            );
            assert_eq!(islands, 0, "preset {preset}");
        }
    }

    #[test]
    fn cut_keeps_two_pieces_and_undo_restores_one() {
        let mut doc = Document::new();
        let id = doc.add_mesh("box".into(), box_mesh([0.0, 0.0, 0.0], [10.0, 10.0, 20.0]));
        let upper = doc.cut_at_z(id, 8.0, None).unwrap();
        assert_eq!(doc.objects.len(), 2);
        assert_eq!(doc.selection, Selection::Object(upper));
        doc.undo();
        assert_eq!(doc.objects.len(), 1);
        let obj = doc.object(id).unwrap();
        let (_, max) = Document::world_bounds(obj).unwrap();
        assert!((max.z - 20.0).abs() < 0.1, "restored height {}", max.z);
    }

    #[test]
    fn a_hollow_without_a_drain_is_named() {
        let mut doc = Document::new();
        let id = doc.add_mesh("cup".into(), box_mesh([0.0, 0.0, 0.0], [10.0, 10.0, 10.0]));
        doc.object_mut(id).unwrap().hollow = true;
        assert_eq!(doc.hollow_without_drain(), Some("cup"));
        doc.punch_bottom_drain(id);
        assert_eq!(doc.hollow_without_drain(), None);
    }

    #[test]
    fn overlapping_boxes_are_named() {
        let mut doc = Document::new();
        doc.add_mesh("left".into(), box_mesh([0.0, 0.0, 0.0], [10.0, 10.0, 10.0]));
        doc.add_mesh(
            "right".into(),
            box_mesh([5.0, 0.0, 0.0], [15.0, 10.0, 10.0]),
        );
        let warning = doc.overlap_warning().unwrap();
        assert!(
            warning.contains("left") && warning.contains("right"),
            "{warning}"
        );
    }

    #[test]
    fn fill_bed_tiles_a_small_cube() {
        let mut doc = Document::new();
        let id = doc.add_mesh("cube".into(), box_mesh([0.0, 0.0, 0.0], [20.0, 20.0, 20.0]));
        let added = doc.fill_bed(id, 100.0, 50.0).unwrap();
        assert_eq!(added, 7);
        assert_eq!(doc.objects.len(), 8);
    }

    #[test]
    fn supports_mend_a_model_with_a_hole_first_once() {
        // A box with its top missing.
        let mut open = box_mesh([0.0; 3], [10.0, 10.0, 10.0]);
        open.indices = open
            .indices
            .chunks_exact(3)
            .filter(|t| !t.iter().all(|&v| open.vertices[v as usize][2] == 10.0))
            .flat_map(|t| [t[0], t[1], t[2]])
            .collect();
        let mut doc = Document::new();
        let id = doc.add_mesh("open".into(), open.clone());
        doc.selection = Selection::Object(id);
        assert!(!doc.object(id).unwrap().mesh.health().closed());
        assert!(doc.add_auto_supports());
        let rev = doc.object(id).unwrap().mesh_rev;
        assert!(
            doc.object(id).unwrap().mesh.health().closed(),
            "mended first"
        );
        // Mended once: supports again leave the mesh alone.
        assert!(doc.add_auto_supports());
        assert_eq!(doc.object(id).unwrap().mesh_rev, rev);
        // A painted model keeps its paint and its holes.
        let mut doc = Document::new();
        let id = doc.add_mesh("open".into(), open);
        doc.selection = Selection::Object(id);
        let paint = crate::paint::Paint::new(&doc.object(id).unwrap().mesh);
        doc.object_mut(id).unwrap().paint = Some(Arc::new(paint));
        assert!(!doc.mend_for_supports(id));
        assert!(!doc.object(id).unwrap().mesh.health().closed());
    }

    #[test]
    fn supporting_a_part_lifts_it_once() {
        let mut doc = Document::new();
        let id = doc.add_mesh("box".into(), box_mesh([0.0, 0.0, 0.0], [10.0, 10.0, 4.0]));
        doc.support_lift_mm = 5.0;
        if let Some(obj) = doc.object_mut(id) {
            obj.support.lift_mm = 5.0;
        }
        assert!(doc.add_auto_supports());
        let (min, _) = Document::world_bounds(doc.object(id).unwrap()).unwrap();
        assert!(min.z >= 4.9 && min.z <= 5.2, "bottom at {}", min.z);
        assert!(doc.add_auto_supports());
        let (again, _) = Document::world_bounds(doc.object(id).unwrap()).unwrap();
        assert!(again.z <= 5.2, "second pass stacked to {}", again.z);
        doc.undo();
        doc.undo();
        let (back, _) = Document::world_bounds(doc.object(id).unwrap()).unwrap();
        assert!(back.z < 0.2, "undo should drop it back, {}", back.z);
    }

    #[test]
    fn edits_stay_on_the_selected_model() {
        let mut doc = Document::new();
        let a = doc.add_mesh("a".into(), box_mesh([0.0, 0.0, 0.0], [10.0, 10.0, 4.0]));
        let b = doc.add_mesh("b".into(), box_mesh([40.0, 0.0, 0.0], [50.0, 10.0, 4.0]));
        doc.selection = Selection::Object(a);
        if let Some(obj) = doc.object_mut(a) {
            obj.support.lift_mm = 5.0;
            obj.support.style.trunk_mm = 2.4;
            obj.scale = Vec3::splat(1.5);
        }
        assert!(doc.add_auto_supports());
        assert!(doc.supports.iter().all(|s| s.object_id == a));
        let (min_b, _) = Document::world_bounds(doc.object(b).unwrap()).unwrap();
        assert!(min_b.z < 0.2, "the other model was lifted to {}", min_b.z);
        assert!(
            (doc.object(b).unwrap().support.style.trunk_mm - 2.4).abs() > 0.5,
            "trunk size leaked onto the other model"
        );
        assert_eq!(doc.object(b).unwrap().scale, Vec3::ONE);
        doc.selection = Selection::Object(b);
        if let Some(obj) = doc.object_mut(b) {
            obj.support.lift_mm = 0.0;
        }
        let _ = doc.add_auto_supports();
        let b_count = doc.supports.iter().filter(|s| s.object_id == b).count();
        doc.selection = Selection::Object(a);
        assert!(doc.clear_supports());
        assert!(doc.supports.iter().all(|s| s.object_id == b));
        assert_eq!(doc.supports.len(), b_count);
    }

    #[test]
    fn a_tip_can_move_and_a_nearby_tip_can_be_erased() {
        let mut doc = Document::new();
        let id = doc.add_mesh("box".into(), box_mesh([0.0, 0.0, 0.0], [20.0, 20.0, 10.0]));
        doc.object_mut(id).unwrap().position.z = 5.0;
        assert_eq!(
            doc.add_support_at(Vec3::new(4.0, 4.0, 15.0), id),
            AddTip::FacesUp
        );
        assert!(matches!(
            doc.add_support_at(Vec3::new(4.0, 4.0, 5.0), id),
            AddTip::Added(_)
        ));
        assert!(matches!(
            doc.add_support_at(Vec3::new(16.0, 4.0, 5.0), id),
            AddTip::Added(_)
        ));
        let first = doc.supports[0].id;
        let origin = Vec3::new(4.0, 4.0, -30.0);
        let dir = Vec3::new(0.0, 0.0, 1.0);
        assert_eq!(
            doc.support_near_ray(origin, dir, 2.0, f32::MAX),
            Some(first)
        );
        assert!(doc.relocate_support(first, Vec3::new(6.0, 5.0, 5.0)));
        let moved = doc.supports.iter().find(|s| s.id == first).unwrap();
        let (world, normal) = doc.support_world(moved);
        assert!(
            (world - Vec3::new(6.0, 5.0, 5.0)).length() < 0.05,
            "{world}"
        );
        assert!(normal.z < -0.99);
        assert_eq!(moved.object_id, id);
        // The tip rides along when the model moves.
        doc.object_mut(id).unwrap().position.x += 7.0;
        let (world, _) = doc.support_world(doc.supports.iter().find(|s| s.id == first).unwrap());
        assert!((world.x - 13.0).abs() < 0.05);
        doc.object_mut(id).unwrap().position.x -= 7.0;
        doc.remember_supports();
        let removed = doc.erase_supports_near(id, Vec3::new(6.0, 5.0, 5.0), 2.0);
        assert_eq!(removed, 1);
        assert_eq!(doc.supports.len(), 1);
        assert!(doc.supports.iter().all(|s| s.object_id == id));
        doc.undo();
        assert_eq!(doc.supports.len(), 2);
    }

    #[test]
    fn exact_hit_places_and_relocates_at_the_clicked_underside() {
        // A thin 0.6 mm slab: near an edge, closest_point can jump to a
        // side or upper face, while add_support_at_hit keeps the exact hit.
        let mut doc = Document::new();
        let id = doc.add_mesh("thin".into(), box_mesh([0.0, 0.0, 0.0], [20.0, 20.0, 0.6]));
        doc.object_mut(id).unwrap().position.z = 8.0;
        let origin = Vec3::new(0.05, 10.0, -20.0);
        let dir = Vec3::Z;
        let hidden = HashSet::new();
        let (hit_id, point, normal) = doc
            .raycast_visible(origin, dir, &hidden, None)
            .expect("ray hits the underside");
        assert_eq!(hit_id, id);
        let AddTip::Added(sid) = doc.add_support_at_hit(hit_id, point, normal) else {
            panic!("underside hit places a tip");
        };
        let tip = doc.supports.iter().find(|s| s.id == sid).unwrap();
        let (world, saved_n) = doc.support_world(tip);
        assert!(world.distance(point) < 1e-4, "{world} != {point}");
        assert!(saved_n.z < -0.99, "{saved_n}");
        // Relocating by ray hit keeps the new point exact too.
        let origin2 = Vec3::new(19.95, 10.0, -20.0);
        let (_, point2, normal2) = doc
            .raycast_visible(origin2, dir, &hidden, None)
            .expect("second ray hits the underside");
        assert!(doc.relocate_support_hit(sid, point2, normal2));
        let moved = doc.supports.iter().find(|s| s.id == sid).unwrap();
        let (world2, saved_n2) = doc.support_world(moved);
        assert!(world2.distance(point2) < 1e-4, "{world2} != {point2}");
        assert!(saved_n2.z < -0.99, "{saved_n2}");
        // Upward-facing hits are still refused.
        assert_eq!(
            doc.add_support_at_hit(id, Vec3::new(10.0, 10.0, 8.6), Vec3::Z),
            AddTip::FacesUp
        );
        assert!(!doc.relocate_support_hit(sid, Vec3::new(10.0, 10.0, 8.6), Vec3::Z));
    }

    #[test]
    fn support_near_ray_ignores_tips_occluded_behind_the_model() {
        // Two stacked undersides along the same ray: a tip on the far one
        // must not hijack a click aimed at the near one.
        let mut doc = Document::new();
        let mut mesh = box_mesh([0.0, 0.0, 0.0], [20.0, 20.0, 2.0]);
        mesh.append(&box_mesh([0.0, 0.0, 12.0], [20.0, 20.0, 14.0]));
        let id = doc.add_mesh("stack".into(), mesh);
        doc.object_mut(id).unwrap().position.z = 5.0;
        let far_tip = Vec3::new(10.0, 10.0, 17.0);
        let AddTip::Added(far_id) = doc.add_support_at_hit(id, far_tip, -Vec3::Z) else {
            panic!("far underside takes a tip");
        };
        let origin = Vec3::new(10.0, 10.0, -20.0);
        let dir = Vec3::Z;
        let hidden = HashSet::new();
        let (_, near_hit, _) = doc
            .raycast_visible(origin, dir, &hidden, None)
            .expect("ray hits the near underside first");
        let max_t = (near_hit - origin).dot(dir) + 0.5;
        assert_eq!(doc.support_near_ray(origin, dir, 2.0, max_t), None);
        assert_eq!(
            doc.support_near_ray(origin, dir, 2.0, f32::MAX),
            Some(far_id)
        );
    }

    #[test]
    fn manual_edits_leave_every_automatic_segment_identical() {
        let mut doc = Document::new();
        let id = doc.add_mesh("box".into(), box_mesh([0.0, 0.0, 0.0], [20.0, 20.0, 10.0]));
        doc.object_mut(id).unwrap().position.z = 8.0;
        doc.selection = Selection::Object(id);
        assert!(doc.add_auto_supports());

        let seg_bits = |s: &supports::route::Seg| {
            (
                s.a.x.to_bits(),
                s.a.y.to_bits(),
                s.a.z.to_bits(),
                s.ra.to_bits(),
                s.b.x.to_bits(),
                s.b.y.to_bits(),
                s.b.z.to_bits(),
                s.rb.to_bits(),
                s.part,
            )
        };
        let obj = doc.object(id).unwrap();
        let baseline: Vec<_> = doc.routed(obj).forest.segs.iter().map(seg_bits).collect();
        assert!(!baseline.is_empty());

        let assert_auto_unchanged = |doc: &Document, step: &str| {
            let obj = doc.object(id).unwrap();
            let now: Vec<_> = doc.routed(obj).forest.segs.iter().map(seg_bits).collect();
            assert!(
                now.len() >= baseline.len(),
                "{step}: fewer segments than baseline"
            );
            assert_eq!(
                &now[..baseline.len()],
                &baseline[..],
                "{step}: automatic segments changed"
            );
        };

        // 1. Add a manual Straight support.
        doc.support_kind = SupportKind::Straight;
        let AddTip::Added(mid) = doc.add_support_at_hit(id, Vec3::new(10.0, 10.0, 8.0), -Vec3::Z)
        else {
            panic!("manual tip should place on the underside");
        };
        assert_auto_unchanged(&doc, "after add");

        // 2. Move its tip.
        doc.remember_supports();
        assert!(doc.relocate_support_hit(mid, Vec3::new(12.0, 10.0, 8.0), -Vec3::Z));
        assert_auto_unchanged(&doc, "after tip move");

        // 3. Move its base.
        doc.remember_supports();
        assert!(doc.relocate_support_base(mid, Vec3::new(14.0, 12.0, 0.0)));
        assert_auto_unchanged(&doc, "after base move");

        // 4. Change its tip size and kind.
        assert!(doc.set_supports_tip_size(&[mid], TipSize::Strong));
        assert_auto_unchanged(&doc, "after size change");
        assert!(doc.set_supports_kind(&[mid], SupportKind::Tree));
        assert_auto_unchanged(&doc, "after kind change");

        // 5. Delete it.
        assert_eq!(doc.delete_supports(&[mid]), 1);
        let obj = doc.object(id).unwrap();
        let after_del: Vec<_> = doc.routed(obj).forest.segs.iter().map(seg_bits).collect();
        assert_eq!(after_del, baseline);
    }

    #[test]
    fn a_fin_drawn_by_hand_changes_no_other_support() {
        let mut doc = Document::new();
        let id = doc.add_mesh("bar".into(), box_mesh([0.0; 3], [30.0, 6.0, 4.0]));
        doc.object_mut(id).unwrap().position.z = 9.0;
        doc.selection = Selection::Object(id);
        assert!(doc.add_auto_supports());
        let z = doc.placed_bounds(doc.object(id).unwrap()).unwrap().0.z;
        let auto = doc.supports.clone();
        let auto_key = doc.auto_route_key(doc.object(id).unwrap());
        let before = Arc::clone(&doc.routed(doc.object(id).unwrap()));
        let same = |doc: &Document, step: &str| {
            assert_eq!(&doc.supports[..auto.len()], &auto[..], "{step}");
            let obj = doc.object(id).unwrap();
            assert_eq!(doc.auto_route_key(obj), auto_key, "{step}");
            assert!(!obj.support.edge_fin.enabled, "{step}");
            let now = doc.routed(obj);
            let old = &before.parts.trunks;
            assert_eq!(now.parts.contacts.vertices, before.parts.contacts.vertices);
            assert_eq!(
                &now.parts.trunks.vertices[..old.vertices.len()],
                old.vertices
            );
            now.parts.trunks.vertices.len() - old.vertices.len()
        };
        let line = |from: f32, to: f32| -> Vec<Option<supports::fin::Spot>> {
            (0..=100)
                .map(|k| {
                    let x = from + (to - from) * k as f32 / 100.0;
                    Some(supports::fin::Spot {
                        pos: Vec3::new(x, 1.5, z),
                        normal: -Vec3::Z,
                        edge: false,
                    })
                })
                .collect()
        };
        let (walls, end) = doc.add_fin(id, &line(2.0, 12.0), None).unwrap();
        assert_eq!(walls, 1);
        assert!(same(&doc, "drawn") > 0);
        // Clicking on along the edge makes the same fin longer.
        let one = doc.fins_of(id)[0].len();
        let (_, end) = doc.add_fin(id, &line(12.0, 28.0), Some(end)).unwrap();
        assert_eq!(doc.fins_of(id).len(), 1);
        assert!(doc.fins_of(id)[0].len() > one);
        assert_eq!(doc.support_stats(id).fins, 1);
        assert_eq!(doc.support_stats(id).tips, auto.len());
        assert_eq!(doc.support_count(), auto.len() + 1);
        same(&doc, "carried on");
        // Another shape reshapes the fin and nothing else.
        let mut fin = doc.object(id).unwrap().support.edge_fin;
        fin.body_mm = 1.2;
        assert!(doc.set_edge_fin(id, fin));
        same(&doc, "another shape");
        assert_eq!(doc.support_stats(id).failed, 0);
        // Generating again keeps what was drawn.
        let drawn: Vec<Support> = doc.supports[auto.len()..].to_vec();
        assert!(doc.add_auto_supports());
        assert!(drawn.iter().all(|s| doc.supports.contains(s)));
        doc.undo();
        same(&doc, "generated again and undone");
        // Pointing at the wall finds the fin, unless something is in front.
        let wall = (Vec3::new(20.0, -30.0, 4.0), Vec3::Y);
        let hit = doc.fin_near_ray(wall.0, wall.1, f32::MAX).unwrap();
        let hit = doc.supports.iter().find(|s| s.id == hit).unwrap();
        assert!(hit.fin > 0 && (hit.x - 20.0).abs() < 1.5, "{hit:?}");
        assert_eq!(doc.fin_near_ray(wall.0, wall.1, 20.0), None);
        assert_eq!(doc.fin_near_ray(wall.0 + Vec3::Z * 9.0, wall.1, 99.0), None);
        // One point stands for the whole fin when it is deleted; the eraser
        // takes away part of it.
        assert_eq!(doc.whole_fins(&[end]).len(), drawn.len());
        assert!(doc.erase_supports_near(id, Vec3::new(15.0, 1.5, z), 1.0) > 0);
        assert_eq!(doc.fins_of(id).len(), 2);
        doc.delete_supports(&doc.whole_fins(&[end]));
        assert_eq!(doc.fins_of(id).len(), 1);
        same(&doc, "half deleted");
    }

    #[test]
    fn it_is_known_whether_any_edge_took_a_fin() {
        let mut doc = Document::new();
        let id = doc.add_mesh("die".into(), box_mesh([0.0; 3], [16.0; 3]));
        doc.object_mut(id).unwrap().position.z = 6.0;
        assert_eq!(doc.has_edge_fins(id), None);
        let mut fin = supports::EdgeFin {
            enabled: true,
            ..Default::default()
        };
        // The edges of a cube turn 90°.
        for (angle, found) in [(30.0, true), (100.0, false)] {
            fin.min_angle_deg = angle;
            assert!(doc.set_edge_fin(id, fin));
            let _ = doc.routed_forests();
            assert_eq!(doc.has_edge_fins(id), Some(found), "{angle}");
        }
        fin.enabled = false;
        doc.set_edge_fin(id, fin);
        assert_eq!(doc.has_edge_fins(id), None);
    }

    #[test]
    fn a_fin_alone_holds_a_blade_without_islands() {
        // A blade, edge down: nothing but the fin under it.
        let mut doc = Document::new();
        let id = doc.add_mesh("blade".into(), box_mesh([0.0; 3], [30.0, 0.8, 12.0]));
        doc.object_mut(id).unwrap().position = Vec3::new(20.0, 20.0, 7.0);
        let (min, max) = doc.placed_bounds(doc.object(id).unwrap()).unwrap();
        let y = (min.y + max.y) * 0.5;
        let found: Vec<_> = (0..=60)
            .map(|k| {
                let x = min.x + (max.x - min.x) * k as f32 / 60.0;
                doc.fin_spot(id, Vec3::new(x, y, min.z), -Vec3::Z, 0.0)
            })
            .collect();
        doc.add_fin(id, &found, None).unwrap();
        let sliced = crate::slice::slice(crate::slice::Request {
            solids: &doc.solids(),
            drains: &[],
            machine: crate::printer::Machine::photon_m3_max(),
            settings: &crate::printer::PrintSettings::default(),
            cancel: None,
            progress: None,
        })
        .unwrap();
        let islands: usize = sliced.layers.iter().map(|l| l.islands.len()).sum();
        assert_eq!(islands, 0);
    }

    #[test]
    fn moving_a_base_keeps_the_tip_in_place_with_one_undo_step() {
        let mut doc = Document::new();
        let id = doc.add_mesh("box".into(), box_mesh([0.0, 0.0, 0.0], [20.0, 20.0, 10.0]));
        doc.object_mut(id).unwrap().position.z = 10.0;
        doc.support_kind = SupportKind::Straight;
        let AddTip::Added(sid) = doc.add_support_at_hit(id, Vec3::new(10.0, 10.0, 10.0), -Vec3::Z)
        else {
            panic!("manual tip should place on the underside");
        };
        let tip_before = doc.support_world(&doc.supports[0]).0;
        let undo_before = doc.undo.len();

        // Selection changes must not add undo steps.
        doc.selection = Selection::Object(id);
        doc.selection = Selection::Support(sid);
        assert_eq!(doc.undo.len(), undo_before);

        // Move the base on the plate as one undo step.
        let new_base = Vec3::new(13.0, 11.0, 0.0);
        doc.remember_supports();
        assert!(doc.relocate_support_base(sid, new_base));
        assert_eq!(doc.undo.len(), undo_before + 1);

        let tip_after = doc.support_world(&doc.supports[0]).0;
        assert!((tip_after - tip_before).length() < 1e-4);
        let obj = doc.object(id).unwrap();
        let routed = doc.routed(obj);
        assert!(routed.forest.failed.is_empty());
        let foot = routed.forest.feet.first().expect("moved base has a foot");
        assert!((foot.base - new_base).length() < 1e-3);

        // One undo restores the original base and foot.
        assert!(doc.undo());
        assert_eq!(doc.supports[0].base, None);
        let tip_undone = doc.support_world(&doc.supports[0]).0;
        assert!((tip_undone - tip_before).length() < 1e-4);
        let obj = doc.object(id).unwrap();
        let routed_undone = doc.routed(obj);
        let foot_undone = routed_undone.forest.feet.first().expect("foot restored");
        assert!((foot_undone.base.x - 10.0).abs() < 0.25);
        assert!((foot_undone.base.y - 10.0).abs() < 0.25);
    }

    #[test]
    fn line_of_manual_tips_shares_trunks_with_no_lone_tall_pillars_or_auto_changes() {
        let mut doc = Document::new();
        let id = doc.add_mesh("slab".into(), box_mesh([0.0, 0.0, 0.0], [40.0, 20.0, 10.0]));
        doc.object_mut(id).unwrap().position.z = 26.0;
        doc.selection = Selection::Object(id);
        assert!(doc.add_auto_supports());

        let seg_bits = |s: &supports::route::Seg| {
            (
                s.a.x.to_bits(),
                s.a.y.to_bits(),
                s.a.z.to_bits(),
                s.ra.to_bits(),
                s.b.x.to_bits(),
                s.b.y.to_bits(),
                s.b.z.to_bits(),
                s.rb.to_bits(),
                s.part,
            )
        };
        let obj = doc.object(id).unwrap();
        let base_routed = doc.routed(obj);
        let baseline: Vec<_> = base_routed.forest.segs.iter().map(seg_bits).collect();
        let baseline_feet = base_routed.forest.feet.len();
        assert!(!baseline.is_empty());

        // Place a Line of 20 Auto-kind manual tips across the underside.
        doc.support_kind = SupportKind::Auto;
        let spots: Vec<(Vec3, u64)> = (0..20)
            .map(|i| (Vec3::new(3.0 + i as f32 * 1.75, 10.0, 26.0), id))
            .collect();
        let (placed, skipped) = doc.add_supports_at(&spots);
        assert_eq!(placed, 20);
        assert_eq!(skipped, 0);

        let manual: Vec<&Support> = doc.supports.iter().filter(|s| s.manual).collect();
        assert_eq!(manual.len(), 20);
        let group = manual[0].group;
        assert_ne!(group, 0, "line tips should share a non-zero group id");
        assert!(manual.iter().all(|s| s.group == group));

        let obj = doc.object(id).unwrap();
        let lone_mm = obj.support.style.sanitized().lone_pillar_mm;
        let routed = doc.routed(obj);
        assert!(routed.forest.failed.is_empty());

        // Automatic segments stay bit-for-bit identical.
        let now: Vec<_> = routed.forest.segs.iter().map(seg_bits).collect();
        assert!(now.len() >= baseline.len());
        assert_eq!(&now[..baseline.len()], &baseline[..]);

        // The 20 tips merge into shared trunks: far fewer plate columns than tips.
        let added_feet = routed.forest.feet.len() - baseline_feet;
        assert!(
            added_feet > 0 && added_feet < 10,
            "expected 20 grouped tips to share trunks (< 10 plate columns), got {added_feet}"
        );

        // No lone tall pillars in the manual group: every tall trunk added by
        // the group has at least one brace segment meeting its column.
        let group_segs = &routed.forest.segs[baseline.len()..];
        let braces: Vec<&supports::route::Seg> = group_segs
            .iter()
            .filter(|s| s.part == supports::Part::Brace)
            .collect();
        for seg in group_segs
            .iter()
            .filter(|s| s.part == supports::Part::Trunk)
        {
            let dh = (seg.a.x - seg.b.x).hypot(seg.a.y - seg.b.y);
            let h = (seg.a.z - seg.b.z).abs();
            if dh < 0.05 && h > lone_mm {
                let col = glam::Vec2::new(seg.a.x, seg.a.y);
                let braced = braces.iter().any(|b| {
                    glam::Vec2::new(b.a.x, b.a.y).distance(col) < 0.2
                        || glam::Vec2::new(b.b.x, b.b.y).distance(col) < 0.2
                });
                assert!(
                    braced,
                    "tall manual trunk at ({:.1}, {:.1}) h={:.1} has no brace",
                    col.x, col.y, h
                );
            }
        }

        // Editing one tip in the group (move, resize, delete) still leaves every
        // automatic segment identical.
        let edit_id = manual[0].id;
        doc.remember_supports();
        assert!(doc.relocate_support_hit(edit_id, Vec3::new(3.5, 11.0, 26.0), -Vec3::Z));
        assert_eq!(
            doc.supports.iter().find(|s| s.id == edit_id).unwrap().group,
            group,
            "moving a tip keeps it in its group"
        );
        assert!(doc.set_supports_tip_size(&[edit_id], TipSize::Strong));
        assert_eq!(doc.delete_supports(&[edit_id]), 1);
        let obj = doc.object(id).unwrap();
        let after_edit: Vec<_> = doc.routed(obj).forest.segs.iter().map(seg_bits).collect();
        assert_eq!(&after_edit[..baseline.len()], &baseline[..]);
    }

    #[test]
    fn reseating_a_tip_follows_the_surface_and_stays_on_the_model() {
        let mut doc = Document::new();
        // A block whose underside slopes from 10 mm at x=0 up to 20 mm at x=10.
        let mut wedge = box_mesh([0.0, 0.0, 0.0], [10.0, 10.0, 30.0]);
        for v in &mut wedge.vertices {
            if v[2] < 1.0 {
                v[2] = 10.0 + v[0];
            }
        }
        let id = doc.add_mesh("wedge".into(), wedge);
        assert!(matches!(
            doc.add_support_at(Vec3::new(2.0, 5.0, 12.0), id),
            AddTip::Added(_)
        ));
        let sid = doc.supports[0].id;
        doc.remember_supports();
        assert!(doc.reseat_support(sid, 8.0, 5.0));
        let moved = *doc.supports.iter().find(|s| s.id == sid).unwrap();
        let (p, n) = doc.support_world(&moved);
        assert!((p.x - 8.0).abs() < 0.05, "x {}", p.x);
        assert!((p.y - 5.0).abs() < 0.05, "y {}", p.y);
        assert!(
            (p.z - 18.0).abs() < 0.05,
            "tip should sit on the slope, z {}",
            p.z
        );
        assert!(n.z < -0.5 && n.x > 0.5, "normal {n}");
        assert!(!doc.reseat_support(sid, 30.0, 5.0));
        let stayed = doc.supports.iter().find(|s| s.id == sid).unwrap();
        assert!((doc.support_world(stayed).0.x - 8.0).abs() < 0.05);
        assert!(doc.undo());
        let back = doc.supports.iter().find(|s| s.id == sid).unwrap();
        assert!((doc.support_world(back).0.x - 2.0).abs() < 0.05);
    }

    #[test]
    fn a_section_ignores_the_model_above_the_cut() {
        let mut doc = Document::new();
        doc.add_mesh("box".into(), box_mesh([0.0, 0.0, 0.0], [10.0, 10.0, 10.0]));
        let origin = Vec3::new(5.0, 5.0, 30.0);
        let dir = Vec3::new(0.0, 0.0, -1.0);
        let (_, top, _) = doc.raycast(origin, dir).unwrap();
        assert!(top.z > 9.0, "top hit {}", top.z);
        let (_, cut, _) = doc
            .raycast_visible(origin, dir, &HashSet::new(), Some((0.0, 4.0)))
            .unwrap();
        assert!(cut.z <= 4.05, "section hit {}", cut.z);
        let from_below = Vec3::new(5.0, 5.0, -10.0);
        let (_, lower, _) = doc
            .raycast_visible(from_below, Vec3::Z, &HashSet::new(), Some((4.0, 20.0)))
            .unwrap();
        assert!(
            lower.z >= 3.95,
            "the cut from the bottom should hide the underside, hit {}",
            lower.z
        );
    }

    #[test]
    fn a_hidden_model_is_not_clickable() {
        let mut doc = Document::new();
        let id = doc.add_mesh("box".into(), box_mesh([0.0, 0.0, 0.0], [10.0, 10.0, 10.0]));
        let origin = Vec3::new(5.0, 5.0, 30.0);
        let dir = Vec3::new(0.0, 0.0, -1.0);
        let mut hidden = HashSet::new();
        hidden.insert(id);
        assert!(doc.raycast_visible(origin, dir, &hidden, None).is_none());
        assert!(doc.raycast(origin, dir).is_some());
    }

    #[test]
    fn a_copy_keeps_the_supports_and_the_hole() {
        let mut doc = Document::new();
        let id = doc.add_mesh("box".into(), box_mesh([0.0, 0.0, 0.0], [10.0, 10.0, 10.0]));
        doc.object_mut(id).unwrap().position.z = 4.0;
        assert!(matches!(
            doc.add_support_at(Vec3::new(4.0, 4.0, 4.0), id),
            AddTip::Added(_)
        ));
        doc.punch_bottom_drain(id);
        let tip_x = doc.support_world(&doc.supports[0]).0.x;
        let copy = doc.duplicate(id).unwrap();
        let copied: Vec<_> = doc
            .supports
            .iter()
            .filter(|support| support.object_id == copy)
            .collect();
        assert_eq!(copied.len(), 1);
        let copied_x = doc.support_world(copied[0]).0.x;
        assert!((copied_x - (tip_x + 12.0)).abs() < 0.05, "x {copied_x}");
        assert_eq!(doc.supports.iter().filter(|s| s.object_id == id).count(), 1);
        assert_eq!(doc.drains.len(), 2);
        assert!(doc.undo());
        assert_eq!(doc.objects.len(), 1);
        assert_eq!(doc.supports.len(), 1);
        assert_eq!(doc.drains.len(), 1);
        assert!(doc.redo());
        assert_eq!(doc.supports.len(), 2);
        assert_eq!(doc.drains.len(), 2);
    }

    #[test]
    fn redo_puts_a_move_and_a_delete_back() {
        let mut doc = Document::new();
        let id = doc.add_mesh("box".into(), box_mesh([0.0, 0.0, 0.0], [10.0, 10.0, 10.0]));
        doc.push_xform_undo(id);
        doc.object_mut(id).unwrap().position.x = 8.0;
        assert!(doc.undo());
        assert!(doc.object(id).unwrap().position.x.abs() < 0.01);
        assert!(doc.redo());
        assert!((doc.object(id).unwrap().position.x - 8.0).abs() < 0.01);
        doc.selection = Selection::Object(id);
        doc.delete_selection();
        assert!(doc.objects.is_empty());
        assert!(doc.undo());
        assert_eq!(doc.objects.len(), 1);
        assert!(doc.redo());
        assert!(doc.objects.is_empty());
        assert!(doc.undo());
        let id = doc.objects[0].id;
        doc.push_xform_undo(id);
        doc.object_mut(id).unwrap().position.y = 3.0;
        assert!(!doc.redo());
    }

    #[test]
    fn redo_restores_a_cut() {
        let mut doc = Document::new();
        let id = doc.add_mesh("box".into(), box_mesh([0.0, 0.0, 0.0], [10.0, 10.0, 20.0]));
        doc.cut_at_z(id, 8.0, None).unwrap();
        assert_eq!(doc.objects.len(), 2);
        assert!(doc.undo());
        assert_eq!(doc.objects.len(), 1);
        assert!(doc.redo());
        assert_eq!(doc.objects.len(), 2);
        // Both pieces stand on the plate, side by side, 5 mm apart.
        let boxes: Vec<(Vec3, Vec3)> = doc
            .objects
            .iter()
            .filter_map(Document::world_bounds)
            .collect();
        let heights: Vec<f32> = boxes.iter().map(|(lo, hi)| hi.z - lo.z).collect();
        assert!(boxes.iter().all(|(lo, _)| lo.z.abs() < 1e-4), "{boxes:?}");
        assert!(
            heights.iter().any(|z| (*z - 8.0).abs() < 0.2),
            "{heights:?}"
        );
        assert!(
            heights.iter().any(|z| (*z - 12.0).abs() < 0.2),
            "{heights:?}"
        );
        let ((a_lo, a_hi), (b_lo, b_hi)) = (boxes[0], boxes[1]);
        let gap = (b_lo.x - a_hi.x).max(a_lo.x - b_hi.x);
        assert!((gap - 5.0).abs() < 1e-3, "{gap}");
    }

    #[test]
    fn keep_hole_makes_a_plug_and_undo_removes_both() {
        let mut doc = Document::new();
        let id = doc.add_mesh("box".into(), box_mesh([0.0, 0.0, 0.0], [20.0, 20.0, 20.0]));
        doc.hole_keep = true;
        assert!(doc.punch_bottom_drain(id));
        assert_eq!(doc.objects.len(), 2);
        assert_eq!(doc.drains.len(), 1);
        let plug = doc
            .objects
            .iter()
            .find(|obj| obj.name == "box plug")
            .unwrap();
        let (pmin, pmax) = Document::world_bounds(plug).unwrap();
        let (smin, smax) = Document::world_bounds(doc.object(id).unwrap()).unwrap();
        let overlaps = pmin.x < smax.x
            && pmax.x > smin.x
            && pmin.y < smax.y
            && pmax.y > smin.y
            && pmin.z < smax.z
            && pmax.z > smin.z;
        assert!(
            !overlaps,
            "the plug has to sit beside the part so it can be printed"
        );
        assert!(doc.undo());
        assert_eq!(doc.objects.len(), 1);
        assert_eq!(doc.drains.len(), 0);
        assert!(doc.object(id).is_some());
        assert!(doc.redo());
        assert_eq!(doc.objects.len(), 2);
        assert_eq!(doc.drains.len(), 1);
    }

    #[test]
    fn split_parts_share_an_assembly_and_objects_do_not() {
        let mut doc = Document::new();
        let mut mesh = box_mesh([0.0, 0.0, 0.0], [8.0, 8.0, 8.0]);
        mesh.append(&box_mesh([12.0, 0.0, 0.0], [18.0, 6.0, 4.0]));
        let id = doc.add_mesh("pair".into(), mesh);
        assert_eq!(doc.split_shells(id, true).unwrap(), 2);
        assert_eq!(doc.objects.len(), 2);
        assert_eq!(doc.objects[0].assembly_id(), doc.objects[1].assembly_id());
        assert!(doc.undo());
        assert_eq!(doc.objects.len(), 1);
        assert!(doc.redo());
        assert_eq!(doc.objects.len(), 2);
        let mut doc = Document::new();
        let mut mesh = box_mesh([0.0, 0.0, 0.0], [8.0, 8.0, 8.0]);
        mesh.append(&box_mesh([12.0, 0.0, 0.0], [18.0, 6.0, 4.0]));
        let id = doc.add_mesh("pair".into(), mesh);
        doc.split_shells(id, false).unwrap();
        assert_ne!(doc.objects[0].assembly_id(), doc.objects[1].assembly_id());
    }

    #[test]
    fn a_negative_cuts_only_its_own_assembly() {
        use crate::printer::{Machine, PrintSettings};
        use crate::slice::{Request, slice};
        let mut doc = Document::new();
        let block = doc.add_mesh(
            "block".into(),
            box_mesh([10.0, 20.0, 0.0], [30.0, 40.0, 10.0]),
        );
        let cutter = doc.add_mesh(
            "cut".into(),
            box_mesh([16.0, 26.0, 0.0], [24.0, 34.0, 10.0]),
        );
        doc.assemble(&[block, cutter]).unwrap();
        doc.set_volume_kind(cutter, VolumeKind::Negative);
        let solids = doc.solids();
        assert!(solids.iter().any(|solid| solid.negative));
        let settings = PrintSettings {
            layer_mm: 0.5,
            anti_alias: 1,
            ..Default::default()
        };
        let mut machine = Machine::photon_m3_max();
        machine.rotate_180 = false;
        machine.mirror_x = false;
        machine.mirror_y = false;
        let sliced = slice(Request {
            solids: &solids,
            drains: &[],
            machine,
            settings: &settings,
            cancel: None,
            progress: None,
        })
        .unwrap();
        let full = (20.0_f32 / machine.pixel_mm()) * (20.0 / machine.pixel_mm_y());
        let hole = (8.0_f32 / machine.pixel_mm()) * (8.0 / machine.pixel_mm_y());
        let got = sliced.layers[4].nonzero as f32;
        let expect = full - hole;
        assert!(
            (got - expect).abs() / expect < 0.08,
            "nonzero {got} expected about {expect}"
        );
    }

    fn block_with_text(engrave: bool) -> (Document, u64, u64) {
        let mut doc = Document::new();
        let block = doc.add_mesh(
            "block".into(),
            box_mesh([10.0, 10.0, 0.0], [50.0, 30.0, 10.0]),
        );
        let template = Label {
            text: "AMBER".into(),
            depth_mm: 1.0,
            ..Label::default()
        };
        // On top of the block, reading along +X.
        let (text, notes) = doc
            .add_label(
                block,
                Vec3::new(30.0, 20.0, 10.0),
                Vec3::Z,
                Vec3::Y,
                &template,
                engrave,
            )
            .unwrap();
        assert_eq!(notes, label::Notes::default());
        (doc, block, text)
    }

    #[test]
    fn text_sits_on_its_model_and_follows_it_around() {
        let (mut doc, block, text) = block_with_text(false);
        let obj = doc.object(text).unwrap();
        assert_eq!(obj.assembly_id(), doc.object(block).unwrap().assembly_id());
        assert!(obj.mesh.health().closed());
        let (min, max) = Document::world_bounds(obj).unwrap();
        assert!(
            min.z < 10.0 && max.z > 10.5,
            "text from {} to {}",
            min.z,
            max.z
        );
        assert!((max.x - min.x) > 15.0 && (max.x - min.x) < 40.0);
        // Move and turn the block: the text goes along.
        doc.push_xform_undo(block);
        if let Some(b) = doc.object_mut(block) {
            b.position = Vec3::new(5.0, -3.0, 2.0);
            b.rotation_deg = Vec3::new(0.0, 0.0, 90.0);
        }
        doc.touch_xform();
        let moved = Document::world_bounds(doc.object(text).unwrap()).unwrap();
        let host = Document::world_bounds(doc.object(block).unwrap()).unwrap();
        assert!(moved.1.z > host.1.z + 0.5);
        // Lettering now runs along Y, inside the block's footprint.
        assert!(moved.1.y - moved.0.y > moved.1.x - moved.0.x);
        assert!(moved.0.x >= host.0.x - 0.1 && moved.1.x <= host.1.x + 0.1);
        // A click on the text means the block.
        assert_eq!(doc.owner(text), block);
        assert_eq!(doc.owner(block), block);
    }

    #[test]
    fn raised_and_sunken_text_slice_into_the_model() {
        use crate::printer::{Machine, PrintSettings};
        use crate::slice::{Request, slice};
        let settings = PrintSettings {
            layer_mm: 0.1,
            anti_alias: 1,
            ..PrintSettings::default()
        };
        let mut machine = Machine::photon_m3_max();
        machine.rotate_180 = false;
        machine.mirror_x = false;
        machine.mirror_y = false;
        let mut counts = Vec::new();
        for engrave in [false, true] {
            let (doc, _, _) = block_with_text(engrave);
            let solids = doc.solids();
            assert_eq!(
                solids.iter().filter(|s| s.negative).count(),
                usize::from(engrave)
            );
            let sliced = slice(Request {
                solids: &solids,
                drains: &[],
                machine,
                settings: &settings,
                cancel: None,
                progress: None,
            })
            .unwrap();
            // Pixels in the slab that holds height `z`.
            let at = |z: f32| {
                sliced
                    .layers
                    .iter()
                    .find(|l| l.z_top_mm >= z)
                    .map_or(0, |l| l.nonzero)
            };
            let full = at(5.0);
            let below_top = at(9.7);
            let above_top = at(10.4);
            counts.push((full, below_top, above_top));
        }
        let (full, under, over) = counts[0];
        assert_eq!(full, under, "raised text leaves the block whole");
        assert!(
            over > 0 && over < full / 4,
            "raised letters print above: {over}"
        );
        let (full, under, over) = counts[1];
        assert!(
            under < full && under > full / 2,
            "sunken letters cut the top: {under} of {full}"
        );
        assert_eq!(over, 0, "nothing prints above the block");
    }

    #[test]
    fn deleting_a_model_takes_its_text_and_undo_brings_both() {
        let (mut doc, block, text) = block_with_text(false);
        doc.selection = Selection::Object(block);
        doc.delete_selection();
        assert!(doc.objects.is_empty());
        assert!(doc.undo());
        assert!(doc.object(block).is_some() && doc.object(text).is_some());
        assert_eq!(doc.object(text).unwrap().label_host(), Some(block));
        // Deleting just the text leaves the block.
        doc.selection = Selection::Object(text);
        doc.delete_selection();
        assert_eq!(doc.objects.len(), 1);
    }

    #[test]
    fn copies_carry_their_text_and_undo_in_one_step() {
        let (mut doc, block, _) = block_with_text(true);
        let copy = doc.duplicate(block).unwrap();
        assert_eq!(doc.labels_on(copy).len(), 1);
        let label = doc.labels_on(copy)[0];
        let obj = doc.object(label).unwrap();
        assert_eq!(obj.kind, VolumeKind::Negative);
        assert_eq!(obj.assembly_id(), doc.object(copy).unwrap().assembly_id());
        assert_eq!(obj.position, doc.object(copy).unwrap().position);
        assert!(doc.undo());
        assert_eq!(doc.objects.len(), 2);
    }

    #[test]
    fn editing_text_rebuilds_it_and_undo_restores_the_old_words() {
        let (mut doc, _, text) = block_with_text(false);
        let before = doc.object(text).unwrap().mesh.triangle_count();
        let mut label = doc.object(text).unwrap().label.as_deref().cloned().unwrap();
        label.text = "AMBER AMBER".into();
        label.style.height_mm = 4.0;
        let notes = doc.edit_label(text, label, false, true).unwrap();
        // Two words at 4 mm run 45 mm wide, past the ends of the 40 mm block.
        assert!(notes.missing.is_empty() && notes.hanging, "{notes:?}");
        let obj = doc.object(text).unwrap();
        assert_ne!(obj.mesh.triangle_count(), before);
        assert_eq!(obj.label.as_ref().unwrap().text, "AMBER AMBER");
        assert!(obj.name.contains("AMBER AMBER"));
        assert!(doc.undo());
        assert_eq!(
            doc.object(text).unwrap().label.as_ref().unwrap().text,
            "AMBER"
        );
        // Empty text is refused and the old text stays.
        let mut empty = doc.object(text).unwrap().label.as_deref().cloned().unwrap();
        empty.text = " ".into();
        assert!(doc.edit_label(text, empty, false, true).is_err());
        assert_eq!(
            doc.object(text).unwrap().label.as_ref().unwrap().text,
            "AMBER"
        );
    }

    #[test]
    fn text_slides_over_its_model_and_switches_to_sunken() {
        let (mut doc, _, text) = block_with_text(false);
        doc.slide_label(text, Vec3::new(20.0, 20.0, 10.0), Vec3::Z, true)
            .unwrap();
        let (min, max) = Document::world_bounds(doc.object(text).unwrap()).unwrap();
        assert!(((min.x + max.x) * 0.5 - 20.0).abs() < 1.5);
        let label = doc.object(text).unwrap().label.as_deref().cloned().unwrap();
        doc.edit_label(text, label, true, true).unwrap();
        let obj = doc.object(text).unwrap();
        assert_eq!(obj.kind, VolumeKind::Negative);
        let (min, max) = Document::world_bounds(obj).unwrap();
        assert!(min.z < 9.5 && max.z > 10.0);
    }

    #[test]
    fn cutting_and_splitting_keep_text_in_place() {
        let (mut doc, block, text) = block_with_text(false);
        let before = Document::world_bounds(doc.object(text).unwrap()).unwrap();
        let top = Document::world_bounds(doc.object(block).unwrap()).unwrap();
        let upper = doc.cut_at_z(block, 4.0, None).unwrap();
        // The text was on top, so it now sits on the upper piece and moved
        // with it when it came down beside the lower piece.
        assert_eq!(doc.object(text).unwrap().label_host(), Some(upper));
        let moved = Document::world_bounds(doc.object(upper).unwrap())
            .unwrap()
            .1
            - top.1;
        let after = Document::world_bounds(doc.object(text).unwrap()).unwrap();
        assert!((moved.z + 4.0).abs() < 1e-3, "{moved}");
        assert!(
            (after.0 - before.0 - moved).length() < 1e-3
                && (after.1 - before.1 - moved).length() < 1e-3
        );
        assert!(doc.undo());
        assert_eq!(doc.object(text).unwrap().label_host(), Some(block));
        assert_eq!(doc.objects.len(), 2);
    }

    #[test]
    fn a_mirrored_model_keeps_readable_text() {
        let (mut doc, block, text) = block_with_text(false);
        doc.mirror(block, 0);
        let obj = doc.object(text).unwrap();
        let world = Document::world_mesh(obj);
        assert!(world.health().closed() && world.signed_volume_mm3() > 0.0);
        assert!(doc.undo());
        assert_eq!(doc.object(block).unwrap().scale.x, 1.0);
    }

    #[test]
    fn a_sunken_drawing_cuts_its_shape_into_the_model() {
        use crate::printer::{Machine, PrintSettings};
        use crate::slice::{Request, slice};
        let mut doc = Document::new();
        let block = doc.add_mesh(
            "block".into(),
            box_mesh([10.0, 10.0, 0.0], [50.0, 30.0, 10.0]),
        );
        // A 10 mm square with a 4 mm square hole.
        let template = Label {
            art: Some(crate::art::Art {
                name: "frame.svg".into(),
                svg: r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">
                    <path fill-rule="evenodd" d="M0 0H10V10H0Z M3 3V7H7V3Z"/></svg>"#
                    .into(),
                width_mm: 10.0,
                mirror: false,
            }),
            depth_mm: 1.0,
            ..Label::default()
        };
        let (art, _) = doc
            .add_label(
                block,
                Vec3::new(30.0, 20.0, 10.0),
                Vec3::Z,
                Vec3::Y,
                &template,
                true,
            )
            .unwrap();
        assert_eq!(doc.object(art).unwrap().kind, VolumeKind::Negative);
        let settings = PrintSettings {
            layer_mm: 0.1,
            anti_alias: 1,
            ..PrintSettings::default()
        };
        let mut machine = Machine::photon_m3_max();
        machine.rotate_180 = false;
        machine.mirror_x = false;
        machine.mirror_y = false;
        let solids = doc.solids();
        let out = slice(Request {
            solids: &solids,
            drains: &[],
            machine,
            settings: &settings,
            cancel: None,
            progress: None,
        })
        .unwrap();
        let at = |z: f32| {
            out.layers
                .iter()
                .find(|l| l.z_top_mm >= z)
                .map_or(0, |l| l.nonzero)
        };
        let below = at(8.5);
        let cut = at(9.6);
        // In the top millimetre the frame (100 - 16 = 84 mm²) is cut away.
        let pixel_mm2 = machine.pixel_mm() * machine.pixel_mm_y();
        let lost = (below - cut) as f32 * pixel_mm2;
        assert!((lost - 84.0).abs() < 6.0, "{lost} mm² cut");
    }

    #[test]
    fn a_text_model_lies_on_the_plate() {
        let mut doc = Document::new();
        let id = doc
            .add_text_model(
                &Label {
                    text: "TAG".into(),
                    depth_mm: 2.0,
                    ..Label::default()
                },
                false,
            )
            .unwrap();
        let obj = doc.object(id).unwrap();
        assert!(obj.label.is_some() && obj.label_host().is_none());
        let (min, max) = Document::world_bounds(obj).unwrap();
        assert!(min.z.abs() < 1e-4 && (max.z - 2.0).abs() < 1e-4);
    }

    #[test]
    fn layout_moves_a_model_with_its_text() {
        let (mut doc, block, text) = block_with_text(false);
        doc.auto_layout(200.0, 200.0);
        let host = doc.object(block).unwrap().position;
        assert_eq!(doc.object(text).unwrap().position, host);
    }

    #[test]
    fn repair_and_flip_are_one_undo_step_each() {
        let mut doc = Document::new();
        let mut mesh = box_mesh([0.0; 3], [10.0, 10.0, 10.0]);
        mesh.indices.truncate(mesh.indices.len() - 3);
        let id = doc.add_mesh("Open".into(), mesh);
        let tris = doc.object(id).unwrap().mesh.triangle_count();
        let health = doc.repair(id).unwrap();
        assert!(health.closed() && health.closed_holes == 1, "{health:?}");
        assert!(doc.object(id).unwrap().mesh.triangle_count() > tris);
        doc.flip_normals(id);
        assert!(doc.object(id).unwrap().mesh.signed_volume_mm3() < 0.0);
        assert!(doc.undo());
        assert!(doc.object(id).unwrap().mesh.signed_volume_mm3() > 0.0);
        assert!(doc.undo());
        assert_eq!(doc.object(id).unwrap().mesh.triangle_count(), tris);
    }

    #[test]
    fn layout_centres_the_models_and_undoes_in_one_step() {
        let mut doc = Document::new();
        let a = doc.add_mesh("a".into(), box_mesh([0.0; 3], [20.0, 10.0, 5.0]));
        let b = doc.add_mesh("b".into(), box_mesh([0.0; 3], [30.0, 10.0, 5.0]));
        let before: Vec<Vec3> = doc.objects.iter().map(|o| o.position).collect();
        doc.auto_layout(200.0, 100.0);
        let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
        for id in [a, b] {
            let (min, max) = Document::world_bounds(doc.object(id).unwrap()).unwrap();
            lo = lo.min(min);
            hi = hi.max(max);
        }
        // 30 + 3 + 20 wide and 10 deep, in the middle of 200 x 100.
        assert!((lo.x - (200.0 - 53.0) * 0.5).abs() < 1e-3, "{lo} {hi}");
        assert!((lo.y - 45.0).abs() < 1e-3, "{lo} {hi}");
        assert!(doc.undo());
        let after: Vec<Vec3> = doc.objects.iter().map(|o| o.position).collect();
        assert_eq!(before, after);
        assert!(doc.redo());
        let (min, _) = Document::world_bounds(doc.object(b).unwrap()).unwrap();
        assert!((min.x - 73.5).abs() < 1e-3, "{min}");
    }

    /// The boxes of models `ids` on the plate, as (min, max) footprints.
    fn footprints(doc: &Document, ids: &[u64]) -> Vec<(Vec3, Vec3)> {
        ids.iter()
            .map(|&id| Document::world_bounds(doc.object(id).unwrap()).unwrap())
            .collect()
    }

    fn apart(a: (Vec3, Vec3), b: (Vec3, Vec3), gap: f32) -> bool {
        a.1.x + gap <= b.0.x + 1e-3
            || b.1.x + gap <= a.0.x + 1e-3
            || a.1.y + gap <= b.0.y + 1e-3
            || b.1.y + gap <= a.0.y + 1e-3
    }

    #[test]
    fn a_model_wholly_past_the_plate_waits_there_and_does_not_print() {
        let mut doc = Document::new();
        doc.plate_mm = Some(Vec3::new(100.0, 60.0, 100.0));
        let on = doc.add_mesh("on".into(), box_mesh([10.0, 10.0, 0.0], [30.0, 30.0, 10.0]));
        let off = doc.add_mesh(
            "off".into(),
            box_mesh([120.0, 10.0, 0.0], [140.0, 30.0, 30.0]),
        );
        let edge = doc.add_mesh(
            "edge".into(),
            box_mesh([90.0, 40.0, 0.0], [110.0, 50.0, 10.0]),
        );
        doc.object_mut(off).unwrap().exposure_s = Some(4.0);
        assert!(!doc.is_aside(on) && doc.is_aside(off) && !doc.is_aside(edge));
        // Half over the edge is a mistake to fix; wholly past it is set aside.
        assert!(doc.outside_plate(Vec3::new(100.0, 60.0, 100.0)));
        doc.selection = Selection::Object(edge);
        doc.delete_selection();
        assert!(!doc.outside_plate(Vec3::new(100.0, 60.0, 100.0)));
        // Only the model on the plate slices: 10 mm tall, one exposure.
        let groups = doc.solid_groups();
        assert_eq!(groups.len(), 1);
        let top = groups[0]
            .solids
            .iter()
            .flat_map(|s| s.vertices.iter().map(|v| v[2]))
            .fold(0.0f32, f32::max);
        assert!((top - 10.0).abs() < 1e-3, "{top}");
        assert!(doc.own_exposures(2.0).is_empty());
        assert_eq!(doc.plate_pieces().models.len(), 1);
        // Without a plate size nothing is set aside.
        doc.plate_mm = None;
        assert!(!doc.is_aside(off));
    }

    #[test]
    fn arrange_puts_models_in_the_room_left_and_undoes_in_one_step() {
        let mut doc = Document::new();
        doc.plate_mm = Some(Vec3::new(100.0, 60.0, 100.0));
        // A model that stays in the middle, and two piled on its spot.
        let fixed = doc.add_mesh(
            "fixed".into(),
            box_mesh([35.0, 15.0, 0.0], [65.0, 45.0, 10.0]),
        );
        let a = doc.add_mesh("a".into(), box_mesh([40.0, 20.0, 0.0], [60.0, 40.0, 10.0]));
        let b = doc.add_mesh("b".into(), box_mesh([45.0, 25.0, 0.0], [55.0, 35.0, 10.0]));
        let before: Vec<Vec3> = doc.objects.iter().map(|o| o.position).collect();
        assert_eq!(doc.arrange(&[a, b], 100.0, 60.0), (2, 0));
        let boxes = footprints(&doc, &[fixed, a, b]);
        assert_eq!(
            boxes[0],
            (Vec3::new(35.0, 15.0, 0.0), Vec3::new(65.0, 45.0, 10.0))
        );
        for i in 0..3 {
            let (min, max) = boxes[i];
            assert!(min.x >= 2.0 - 1e-3 && min.y >= 2.0 - 1e-3, "{min}");
            assert!(max.x <= 98.0 + 1e-3 && max.y <= 58.0 + 1e-3, "{max}");
            for j in i + 1..3 {
                assert!(
                    apart(boxes[i], boxes[j], LAYOUT_GAP_MM),
                    "{i} {j} {boxes:?}"
                );
            }
        }
        assert!(doc.undo());
        let after: Vec<Vec3> = doc.objects.iter().map(|o| o.position).collect();
        assert_eq!(before, after);
    }

    #[test]
    fn arrange_sets_aside_what_has_no_room_and_set_aside_comes_back() {
        let mut doc = Document::new();
        doc.plate_mm = Some(Vec3::new(60.0, 40.0, 100.0));
        let big = doc.add_mesh("big".into(), box_mesh([2.0, 2.0, 0.0], [50.0, 38.0, 10.0]));
        let a = doc.add_mesh("a".into(), box_mesh([0.0; 3], [20.0, 20.0, 10.0]));
        let b = doc.add_mesh("b".into(), box_mesh([0.0; 3], [12.0, 30.0, 10.0]));
        let before: Vec<Vec3> = doc.objects.iter().map(|o| o.position).collect();
        // Beside the big one there is room for neither.
        assert_eq!(doc.arrange(&[a, b], 60.0, 40.0), (0, 2));
        assert!(doc.is_aside(a) && doc.is_aside(b) && !doc.is_aside(big));
        let boxes = footprints(&doc, &[a, b]);
        assert!(apart(boxes[0], boxes[1], LAYOUT_GAP_MM), "{boxes:?}");
        for (min, _) in &boxes {
            assert!(min.x >= 60.0 + ASIDE_FROM_MM - 1e-3, "{min}");
        }
        assert!(doc.undo());
        let after: Vec<Vec3> = doc.objects.iter().map(|o| o.position).collect();
        assert_eq!(before, after);
        // The big one set aside makes room for both.
        assert_eq!(doc.set_aside(&[big], 60.0, 40.0), 1);
        assert!(doc.is_aside(big));
        assert_eq!(doc.arrange(&[a, b], 60.0, 40.0), (2, 0));
        assert!(!doc.is_aside(a) && !doc.is_aside(b));
        // Layout all leaves the model set aside where it waits.
        let waiting = doc.object(big).unwrap().position;
        doc.auto_layout(60.0, 40.0);
        assert_eq!(doc.object(big).unwrap().position, waiting);
    }

    #[test]
    fn models_moved_to_another_plate_keep_their_tips_and_undo_on_both() {
        let mut a = Document::new();
        a.plate_mm = Some(Vec3::new(100.0, 60.0, 100.0));
        a.raft = !a.raft;
        let m = a.add_mesh("m".into(), box_mesh([10.0, 10.0, 5.0], [30.0, 30.0, 15.0]));
        let part = a.add_mesh(
            "part".into(),
            box_mesh([32.0, 10.0, 0.0], [40.0, 20.0, 5.0]),
        );
        a.object_mut(m).unwrap().assembly = m;
        a.object_mut(part).unwrap().assembly = m;
        let stay = a.add_mesh(
            "stay".into(),
            box_mesh([60.0, 30.0, 0.0], [70.0, 40.0, 5.0]),
        );
        a.supports.push(Support {
            id: 900,
            object_id: m,
            x: 0.0,
            y: 0.0,
            z_top: -5.0,
            z_base: 0.0,
            normal: [0.0, 0.0, -1.0],
            tip: TipSize::Normal,
            manual: true,
            local: true,
            island: false,
            kind: SupportKind::Auto,
            base: None,
            group: 0,
            fin: 0,
        });
        let mut b = a.empty_like();
        assert_eq!((b.raft, b.plate_mm), (a.raft, a.plate_mm));
        assert_ne!(a.changed, b.changed, "plates never share change counts");
        // Picking the part carries the whole model.
        let carried = a.lift(&[part], Some(7));
        assert_eq!(carried.models(), 1);
        assert_eq!(
            a.objects.iter().map(|o| o.id).collect::<Vec<_>>(),
            vec![stay]
        );
        assert!(a.supports.is_empty());
        let ids = b.put(&carried, 100.0, 60.0, Some(7));
        assert_eq!(ids.len(), 2);
        let (m2, part2) = (b.object(ids[0]).unwrap(), b.object(ids[1]).unwrap());
        assert_eq!(m2.assembly_id(), part2.assembly_id());
        assert!(ids.contains(&m2.assembly_id()));
        // Its spot is free on the new plate, so it stays there.
        assert_eq!(
            Document::world_bounds(m2).unwrap().0,
            Vec3::new(10.0, 10.0, 5.0)
        );
        assert_eq!(b.supports.len(), 1);
        assert_eq!(b.supports[0].object_id, m2.id);
        assert_eq!(b.selection, Selection::Object(ids[0]));
        // Each plate undoes its half, and the shared link says they go together.
        assert_eq!((a.undo_link(), b.undo_link()), (Some(7), Some(7)));
        assert!(b.undo() && a.undo());
        assert!(b.objects.is_empty() && a.objects.len() == 3 && a.supports.len() == 1);
        assert_eq!((a.redo_link(), b.redo_link()), (Some(7), Some(7)));
        assert!(a.redo() && b.redo());
        assert_eq!((a.objects.len(), b.objects.len()), (1, 2));
    }

    #[test]
    fn models_put_where_another_stands_find_room_in_one_step() {
        let mut a = Document::new();
        a.plate_mm = Some(Vec3::new(100.0, 60.0, 100.0));
        let m = a.add_mesh("m".into(), box_mesh([40.0, 20.0, 0.0], [60.0, 40.0, 10.0]));
        let copied = a.carry(&[m]);
        let undo_before = a.undo.len();
        let ids = a.put(&copied, 100.0, 60.0, None);
        assert_eq!(a.undo.len(), undo_before + 1);
        let boxes = footprints(&a, &[m, ids[0]]);
        assert!(apart(boxes[0], boxes[1], LAYOUT_GAP_MM), "{boxes:?}");
        assert!(a.undo());
        assert_eq!(a.objects.len(), 1);
    }

    #[test]
    fn a_models_own_exposure_covers_its_parts_and_undoes() {
        let mut doc = Document::new();
        let a = doc.add_mesh("a".into(), box_mesh([0.0, 0.0, 0.0], [8.0, 8.0, 4.0]));
        let b = doc.add_mesh("b".into(), box_mesh([20.0, 0.0, 0.0], [28.0, 8.0, 4.0]));
        let part = doc.add_mesh("a2".into(), box_mesh([0.0, 10.0, 0.0], [8.0, 18.0, 4.0]));
        doc.object_mut(part).unwrap().assembly = a;
        doc.object_mut(a).unwrap().assembly = a;
        assert_eq!(doc.own_time(a), None);
        doc.remember_time(part);
        doc.set_own_time(part, Some(3.5));
        // The time is the whole model's: both its parts, not the other.
        assert_eq!(doc.own_time(a), Some(3.5));
        assert_eq!(doc.own_time(part), Some(3.5));
        assert_eq!(doc.own_time(b), None);
        assert_eq!(doc.own_exposures(2.0), vec![3.5]);
        assert!(doc.own_exposures(3.5).is_empty());
        let groups = doc.solid_groups();
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].exposure_s, None);
        assert_eq!(groups[0].solids.len(), 1);
        assert_eq!(groups[1].exposure_s, Some(3.5));
        assert_eq!(groups[1].solids.len(), 1);
        assert!(doc.undo());
        assert_eq!(doc.own_time(a), None);
        assert!(doc.redo());
        assert_eq!(doc.own_time(part), Some(3.5));
    }

    #[test]
    fn models_added_together_undo_together() {
        let mut doc = Document::new();
        let old = doc.add_mesh("old".into(), box_mesh([0.0, 0.0, 0.0], [8.0, 8.0, 4.0]));
        let card = |x: f32| NewModel {
            name: format!("card {x}"),
            mesh: box_mesh([-5.0, -5.0, 0.0], [5.0, 5.0, 1.0]),
            at: Vec3::new(x, 30.0, 0.0),
            turn_deg: 90.0,
            exposure_s: Some(x / 10.0),
        };
        let ids = doc.add_models(vec![card(20.0), card(40.0)], true);
        assert_eq!(ids.len(), 2);
        assert!(doc.object(old).is_none());
        let placed = doc.object(ids[1]).unwrap();
        assert_eq!(placed.position, Vec3::new(40.0, 30.0, 0.0));
        assert_eq!(placed.rotation_deg.z, 90.0);
        assert_eq!(placed.exposure_s, Some(4.0));
        assert!(doc.undo());
        assert!(doc.object(old).is_some());
        assert!(ids.iter().all(|&id| doc.object(id).is_none()));
    }

    #[test]
    fn rerf_centers_one_copy_in_each_box() {
        let mut doc = Document::new();
        let id = doc.add_mesh("pin".into(), box_mesh([0.0, 0.0, 0.0], [8.0, 8.0, 4.0]));
        let spread = doc.spread_on_rerf(id, 160.0, 80.0, 100.0).unwrap();
        assert_eq!(spread.count, 8);
        assert_eq!(doc.objects.len(), 8);
        assert!((spread.scale - 1.0).abs() < 1e-3);
        let mut seen = [[false; 4]; 2];
        for obj in &doc.objects {
            assert_eq!(obj.mesh.triangle_count(), 12, "a digit was added");
            let (min, max) = Document::world_bounds(obj).unwrap();
            let cx = (min.x + max.x) * 0.5;
            let cy = (min.y + max.y) * 0.5;
            let col = (cx / 40.0 - 0.5).round();
            let row = (cy / 40.0 - 0.5).round();
            assert!((0.0..4.0).contains(&col), "col {col}");
            assert!((0.0..2.0).contains(&row), "row {row}");
            assert!((cx - (col + 0.5) * 40.0).abs() < 0.05, "cx {cx}");
            assert!((cy - (row + 0.5) * 40.0).abs() < 0.05, "cy {cy}");
            assert!((max.x - min.x - 8.0).abs() < 0.05);
            assert!((max.y - min.y - 8.0).abs() < 0.05);
            assert!((max.z - min.z - 4.0).abs() < 0.05);
            assert!(min.z.abs() < 0.05);
            seen[row as usize][col as usize] = true;
        }
        assert!(seen.iter().flatten().all(|filled| *filled));
        let zone1 = doc.objects.iter().find(|obj| obj.name == "pin 1").unwrap();
        let (min, max) = Document::world_bounds(zone1).unwrap();
        assert!(((min.x + max.x) * 0.5 - 20.0).abs() < 0.05);
        assert!(((min.y + max.y) * 0.5 - 20.0).abs() < 0.05);
        assert!(doc.undo());
        assert_eq!(doc.objects.len(), 1);

        let mut wide = Document::new();
        let big = wide.add_mesh("slab".into(), box_mesh([0.0, 0.0, 0.0], [100.0, 20.0, 4.0]));
        let scaled = wide.spread_on_rerf(big, 160.0, 80.0, 100.0).unwrap();
        assert!(scaled.scale < 0.5, "scale {}", scaled.scale);
        for obj in &wide.objects {
            let (min, max) = Document::world_bounds(obj).unwrap();
            assert!(max.x - min.x < 40.0, "crossed a column");
            assert!(max.y - min.y < 40.0, "crossed a row");
        }
    }

    #[test]
    fn rerf_with_times_assigns_each_zone_its_own_exposure() {
        let mut doc = Document::new();
        let id = doc.add_mesh("cones".into(), box_mesh([0.0, 0.0, 0.0], [20.0, 15.0, 8.0]));
        let times = crate::exposure_test::times(1.8, 3.2, 8);
        let spread = doc
            .spread_on_rerf_with_times(id, 302.4, 161.98, 300.0, &times)
            .unwrap();
        assert_eq!(spread.count, 8);
        assert_eq!(doc.objects.len(), 8);
        let got: Vec<f32> = doc.objects.iter().filter_map(|o| o.exposure_s).collect();
        assert_eq!(got, times);
        assert!(doc.objects[0].name.starts_with("cones 1 ("));
    }

    fn supported_ball() -> (Document, u64) {
        let mut doc = Document::new();
        let id = doc.add_mesh("ball".into(), crate::shapes::sphere(6.0));
        doc.center_on_plate(id, 120.0, 80.0);
        doc.drop_object(id);
        assert!(doc.add_auto_supports());
        (doc, id)
    }

    #[test]
    fn a_dragged_model_carries_its_old_forest_until_the_drag_ends() {
        let (mut doc, id) = supported_ball();
        let obj = doc.object(id).unwrap().clone();
        let (before, delta) = doc.routed_view(&obj, false).unwrap();
        assert_eq!(delta, Mat4::IDENTITY);
        doc.object_mut(id).unwrap().position.x += 7.0;
        doc.touch_xform();
        let moved = doc.object(id).unwrap().clone();
        let (live, delta) = doc.routed_view(&moved, true).unwrap();
        assert!(Arc::ptr_eq(&before, &live), "a live drag routed again");
        let shift = delta.transform_point3(Vec3::ZERO);
        assert!(
            (shift - Vec3::new(7.0, 0.0, 0.0)).length() < 1e-3,
            "{shift:?}"
        );
        let (settled, delta) = doc.routed_view(&moved, false).unwrap();
        assert!(
            !Arc::ptr_eq(&before, &settled),
            "the drag ended without routing"
        );
        assert_eq!(delta, Mat4::IDENTITY);
        // The new forest really sits under the moved ball.
        let x = |r: &Routed| {
            r.forest.contacts.iter().map(|c| c.surface.x).sum::<f32>()
                / r.forest.contacts.len().max(1) as f32
        };
        assert!((x(&settled) - x(&before) - 7.0).abs() < 0.05);
        // A changed tip is never drawn from the old forest, even mid-drag.
        let sid = doc.supports.iter().find(|s| s.object_id == id).unwrap().id;
        doc.set_tip_size(sid, TipSize::Strong);
        doc.object_mut(id).unwrap().position.x += 3.0;
        let again = doc.object(id).unwrap().clone();
        let (fresh, delta) = doc.routed_view(&again, true).unwrap();
        assert!(!Arc::ptr_eq(&settled, &fresh));
        assert_eq!(delta, Mat4::IDENTITY);
    }

    /// Polls the forests routed away from the window until `done` says so.
    fn wait_for_routes(doc: &Document, mut done: impl FnMut() -> bool) {
        let give_up = std::time::Instant::now() + std::time::Duration::from_secs(60);
        loop {
            doc.collect_routes();
            if done() {
                return;
            }
            assert!(
                std::time::Instant::now() < give_up,
                "the routing never arrived"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[test]
    fn a_big_forest_is_routed_away_from_the_window_and_the_last_one_shows_meanwhile() {
        let mut doc = Document::new();
        let id = doc.add_mesh("slab".into(), crate::shapes::slab(40.0, 40.0, 3.0));
        doc.center_on_plate(id, 120.0, 80.0);
        doc.drop_object(id);
        assert!(doc.add_auto_supports());
        let tips = doc.supports.iter().filter(|s| s.object_id == id).count();
        assert!(tips > QUICK_TIPS, "only {tips} tips");
        let obj = doc.object(id).unwrap().clone();
        wait_for_routes(&doc, || doc.routes_ready(id));
        let (first, delta) = doc.routed_view(&obj, false).unwrap();
        assert_eq!(delta, Mat4::IDENTITY);
        // A setting that only shapes the trunks: the old forest shows
        // until the new one arrives.
        doc.object_mut(id).unwrap().support.style.pillar_group = 5;
        doc.touch();
        let obj = doc.object(id).unwrap().clone();
        let (shown, _) = doc.routed_view(&obj, false).unwrap();
        assert!(
            Arc::ptr_eq(&shown, &first),
            "the window waited for the routing"
        );
        assert!(!doc.routes_ready(id));
        wait_for_routes(&doc, || doc.routes_ready(id));
        let (fresh, delta) = doc.routed_view(&obj, false).unwrap();
        assert!(!Arc::ptr_eq(&fresh, &first));
        assert_eq!(delta, Mat4::IDENTITY);
        assert_eq!(fresh.key, doc.routed(&obj).key);
    }

    #[test]
    fn tip_spots_are_found_again_only_when_what_finds_them_changes() {
        let (mut doc, id) = supported_ball();
        let obj = doc.object(id).unwrap().clone();
        let first = doc.wanted_spots(&obj);
        doc.object_mut(id).unwrap().support.style.pillar_group = 5;
        doc.object_mut(id).unwrap().support.style.trunk_mm += 0.4;
        let obj = doc.object(id).unwrap().clone();
        assert!(
            Arc::ptr_eq(&first, &doc.wanted_spots(&obj)),
            "a trunk setting found them again"
        );
        doc.object_mut(id).unwrap().support.style.spacing_mm += 1.0;
        let obj = doc.object(id).unwrap().clone();
        assert!(!Arc::ptr_eq(&first, &doc.wanted_spots(&obj)));
        doc.object_mut(id).unwrap().position.x += 5.0;
        let moved = doc.object(id).unwrap().clone();
        let spots = doc.wanted_spots(&moved);
        assert!(!Arc::ptr_eq(&spots, &doc.wanted_spots(&obj)));
    }

    #[test]
    fn deleting_one_tip_keeps_its_model_selected_and_undoes() {
        let (mut doc, id) = supported_ball();
        let count = doc.supports.len();
        let sid = doc.supports[0].id;
        doc.selection = Selection::Support(sid);
        doc.delete_selection();
        assert_eq!(doc.supports.len(), count - 1);
        assert_eq!(doc.selection, Selection::Object(id));
        assert_eq!(doc.edit_target(), Some(id));
        assert!(doc.undo());
        assert_eq!(doc.supports.len(), count);
        assert!(doc.delete_support(sid));
        assert!(!doc.delete_support(sid), "a tip was deleted twice");
    }

    #[test]
    fn auto_orient_stands_a_cube_on_a_corner_where_it_was() {
        let mut doc = Document::new();
        let id = doc.add_mesh("cube".into(), box_mesh([0.0, 0.0, 0.0], [20.0, 20.0, 20.0]));
        doc.center_on_plate(id, 120.0, 80.0);
        doc.drop_object(id);
        let found = doc.auto_orient(id).unwrap();
        assert!(found.turned);
        let (min, max) = Document::world_bounds(doc.object(id).unwrap()).unwrap();
        assert!(min.z.abs() < 1e-3, "{min}");
        assert!(max.z > 30.0, "standing on a corner: {max}");
        // Still in the middle of the plate.
        assert!(((min.x + max.x) * 0.5 - 60.0).abs() < 0.01, "{min} {max}");
        assert!(((min.y + max.y) * 0.5 - 40.0).abs() < 0.01, "{min} {max}");
        assert!(doc.undo());
        let (_, max) = Document::world_bounds(doc.object(id).unwrap()).unwrap();
        assert!((max.z - 20.0).abs() < 1e-3);
    }

    #[test]
    fn a_vent_goes_up_through_a_cups_floor() {
        let mut doc = Document::new();
        // The drain cup: 24 mm across, a 1.6 mm floor, standing 3 mm up.
        let id = doc.add_mesh("cup".into(), crate::shapes::drain_cup());
        doc.center_on_plate(id, 120.0, 80.0);
        doc.drop_object(id);
        doc.object_mut(id).unwrap().position.z += 3.0;
        let (min, _) = Document::world_bounds(doc.object(id).unwrap()).unwrap();
        assert!((min.z - 3.0).abs() < 1e-3);
        let floor = Vec3::new(60.0, 40.0, 4.6);
        assert_eq!(doc.vent_floors(&[(floor, 18.0)]), 1);
        let vent = doc.drains[0];
        assert_eq!(vent.object_id, Some(id));
        let (mouth, axis) = doc.drain_world(&vent);
        assert!(
            (mouth - Vec3::new(60.0, 40.0, 3.0)).length() < 0.05,
            "{mouth:?}"
        );
        assert!((axis - Vec3::Z).length() < 1e-5, "{axis:?}");
        assert!((vent.depth_mm - 2.6).abs() < 0.1, "{}", vent.depth_mm);
        assert!(doc.undo());
        assert!(doc.drains.is_empty());
        // A tip under the middle of the floor: the vent steps aside.
        assert!(matches!(
            doc.add_support_at(Vec3::new(60.0, 40.0, 3.0), id),
            AddTip::Added(_)
        ));
        assert_eq!(doc.vent_floors(&[(floor, 18.0)]), 1);
        let aside = doc.drain_world(&doc.drains[0]).0;
        let off = aside.truncate().distance(glam::Vec2::new(60.0, 40.0));
        assert!((1.35..=3.1).contains(&off), "{aside:?}");
        assert!((aside.z - 3.0).abs() < 0.05, "{aside:?}");
        // A floor on the bed: a hole up through it would open onto the
        // plate, so the vent comes in level through the 2.5 mm side wall,
        // its lower edge at the floor.
        let mut doc = Document::new();
        let cup = doc.add_mesh("cup".into(), crate::shapes::drain_cup());
        doc.center_on_plate(cup, 120.0, 80.0);
        doc.drop_object(cup);
        assert_eq!(doc.vent_floors(&[(Vec3::new(60.0, 40.0, 1.6), 18.0)]), 1);
        let vent = doc.drains[0];
        let (mouth, axis) = doc.drain_world(&vent);
        assert!(axis.z.abs() < 1e-4, "{axis:?}");
        let out = mouth.truncate().distance(glam::Vec2::new(60.0, 40.0));
        assert!((11.7..=12.05).contains(&out), "{mouth:?}");
        assert!((mouth.z - vent.radius_mm - 1.6).abs() < 0.05, "{mouth:?}");
        assert!((vent.depth_mm - 3.5).abs() < 0.1, "{}", vent.depth_mm);
        // A tube on the bed: the bed is its floor, and the vent a notch
        // in its wall at the bed.
        let mut doc = Document::new();
        let tube = doc.add_mesh("tube".into(), crate::shapes::tube(10.0, 7.0, 20.0, 32));
        doc.center_on_plate(tube, 120.0, 80.0);
        doc.drop_object(tube);
        assert_eq!(doc.vent_floors(&[(Vec3::new(60.0, 40.0, 0.0), 20.0)]), 1);
        let vent = doc.drains[0];
        let (mouth, axis) = doc.drain_world(&vent);
        assert!(axis.z.abs() < 1e-4, "{axis:?}");
        assert!((mouth.z - vent.radius_mm).abs() < 0.05, "{mouth:?}");
        // Nothing under a cup that is off the plate: no floor to drill.
        assert_eq!(doc.vent_floors(&[(Vec3::new(5.0, 5.0, 30.0), 40.0)]), 0);
    }

    #[test]
    fn a_new_tip_with_no_way_down_moves_to_a_spot_that_has_one() {
        // A shelf over a block, too close above it for a tree to leave,
        // routed to the plate only: a tip over the block is stuck, one past
        // its edge stands straight down.
        let mut doc = Document::new();
        let mut mesh = box_mesh([0.0, 0.0, 10.0], [30.0, 20.0, 12.0]);
        mesh.append(&box_mesh([0.0, 0.0, 0.0], [14.0, 20.0, 8.5]));
        let id = doc.add_mesh("shelf".into(), mesh);
        doc.center_on_plate(id, 120.0, 80.0);
        doc.object_mut(id).unwrap().support.platform_only = true;
        let (min, max) = Document::world_bounds(doc.object(id).unwrap()).unwrap();
        let y = (min.y + max.y) * 0.5;
        let under = |x: f32| Vec3::new(min.x + x, y, min.z + 10.0);
        let AddTip::Added(sid) = doc.add_support_at(under(10.5), id) else {
            panic!("the shelf's underside takes a tip");
        };
        assert_eq!(doc.support_stats(id).failed, 1, "stuck over the block");
        let spot = |x: f32| supports::detect::Spot {
            pos: under(x),
            normal: -Vec3::Z,
            reason: supports::detect::Reason::Surface,
            radius: 1.0,
        };
        let fresh = HashSet::from([sid]);
        // Only stuck spots on offer: the tip stays, still red.
        doc.move_stuck_tips(id, &[spot(9.0), spot(12.0)], &fresh);
        let tip = *doc.supports.iter().find(|s| s.id == sid).unwrap();
        assert!(doc.support_world(&tip).0.distance(under(10.5)) < 1e-3);
        assert_eq!(doc.support_stats(id).failed, 1);
        // The nearest spot with a way down wins, and the tip is an auto
        // tip there.
        doc.move_stuck_tips(id, &[spot(12.0), spot(16.0), spot(16.5)], &fresh);
        let tip = *doc.supports.iter().find(|s| s.id == sid).unwrap();
        assert!(doc.support_world(&tip).0.distance(under(16.0)) < 1e-3);
        assert!(!tip.manual);
        assert_eq!(doc.support_stats(id).failed, 0);
    }

    #[test]
    fn stats_count_tips_and_failed_tips_can_be_cleared() {
        let (mut doc, id) = supported_ball();
        let stats = doc.support_stats(id);
        assert_eq!(stats.tips, doc.supports.len());
        assert_eq!(stats.manual, 0);
        assert_eq!(stats.failed, 0);
        assert_eq!(doc.remove_failed_supports(id), 0);
        // A tip on the ceiling of a sealed cavity can only land on the
        // cavity floor, which is the model. To the bed only, it fails.
        let mut doc = Document::new();
        let mut mesh = box_mesh([0.0, 0.0, 0.0], [20.0, 20.0, 20.0]);
        let mut cavity = box_mesh([3.0, 3.0, 3.0], [17.0, 17.0, 17.0]);
        cavity.flip_winding();
        mesh.append(&cavity);
        let cid = doc.add_mesh("box".into(), mesh);
        doc.center_on_plate(cid, 120.0, 80.0);
        doc.object_mut(cid).unwrap().support.platform_only = true;
        let (min, max) = Document::world_bounds(doc.object(cid).unwrap()).unwrap();
        let centre = (min + max) * 0.5;
        let ceiling = Vec3::new(centre.x, centre.y, min.z + 16.9);
        let placed = doc.add_support_at(ceiling, cid);
        assert!(matches!(placed, AddTip::Added(_)), "{placed:?}");
        let floor = doc.add_support_at(Vec3::new(centre.x, centre.y, min.z + 3.1), cid);
        assert_eq!(floor, AddTip::FacesUp, "the cavity floor faces up");
        let stats = doc.support_stats(cid);
        assert_eq!((stats.tips, stats.manual, stats.failed), (1, 1, 1));
        assert_eq!(doc.remove_failed_supports(cid), 1);
        assert!(doc.supports.is_empty());
        assert!(doc.undo());
        doc.object_mut(cid).unwrap().support.platform_only = false;
        doc.touch();
        let stats = doc.support_stats(cid);
        assert_eq!((stats.failed, stats.on_model), (0, 1));
    }

    /// A slab held up off the plate: its whole underside needs tips.
    fn lifted_slab() -> (Document, u64) {
        let mut doc = Document::new();
        let id = doc.add_mesh("slab".into(), box_mesh([0.0; 3], [30.0, 30.0, 6.0]));
        doc.center_on_plate(id, 120.0, 80.0);
        doc.drop_object(id);
        (doc, id)
    }

    fn tips_of(doc: &Document, id: u64) -> Vec<(Vec3, Vec3)> {
        doc.supports
            .iter()
            .filter(|s| s.object_id == id)
            .map(|s| doc.support_world(s))
            .collect()
    }

    #[test]
    fn blocked_paint_keeps_automatic_tips_off() {
        let (mut doc, id) = lifted_slab();
        assert!(doc.add_auto_supports());
        let all = tips_of(&doc, id);
        let (min, max) = Document::world_bounds(doc.object(id).unwrap()).unwrap();
        let mid_x = (min.x + max.x) * 0.5;
        assert!(all.iter().any(|(p, _)| p.x < mid_x - 3.0));
        // Block the left half of the underside with a few big dabs.
        doc.begin_paint(id);
        for y in [min.y + 5.0, min.y + 15.0, min.y + 25.0] {
            for x in [min.x, min.x + 7.0] {
                doc.paint_dab(
                    id,
                    Vec3::new(x, y, min.z),
                    9.0,
                    paint::SUPPORTS,
                    paint::BLOCK,
                );
            }
        }
        doc.end_paint();
        assert!(doc.object(id).unwrap().painted(paint::BLOCK).is_some());
        assert!(doc.add_auto_supports());
        let kept = tips_of(&doc, id);
        assert!(!kept.is_empty());
        // The dabs cover everything up to 14 mm in from the left edge.
        for (p, _) in &kept {
            assert!(p.x > min.x + 13.5, "a tip at {p} sits in the blocked area");
        }
        // The stroke undoes in one step and the tips come back.
        assert!(doc.undo()); // the second support pass
        assert!(doc.undo()); // the stroke
        assert!(doc.object(id).unwrap().paint.is_none());
        assert!(doc.add_auto_supports());
        assert!(tips_of(&doc, id).iter().any(|(p, _)| p.x < mid_x - 3.0));
    }

    #[test]
    fn enforced_paint_adds_tips_on_a_wall() {
        let (mut doc, id) = lifted_slab();
        assert!(doc.add_auto_supports());
        let (min, max) = Document::world_bounds(doc.object(id).unwrap()).unwrap();
        // A plain slab gets no tips on its upright sides.
        let on_wall = |doc: &Document| {
            tips_of(doc, id)
                .iter()
                .filter(|(p, n)| (p.x - min.x).abs() < 0.05 && n.x < -0.9)
                .count()
        };
        assert_eq!(on_wall(&doc), 0);
        let face = {
            let obj = doc.object(id).unwrap();
            let (_, bvh) = doc.shape(obj);
            let hit = bvh
                .raycast(
                    Vec3::new(min.x - 5.0, (min.y + max.y) * 0.5, (min.z + max.z) * 0.5),
                    Vec3::X,
                    20.0,
                )
                .unwrap();
            hit.tri
        };
        assert!(doc.paint_fill(id, face, 20.0, paint::SUPPORTS, paint::ENFORCE));
        assert!(doc.add_auto_supports());
        assert!(
            on_wall(&doc) >= 2,
            "{} tips on the painted wall",
            on_wall(&doc)
        );
        // Clearing the paint is one more undo step.
        assert!(doc.clear_paint(id, paint::SUPPORTS));
        assert!(doc.object(id).unwrap().paint.is_none());
        assert!(doc.undo());
        assert!(doc.object(id).unwrap().painted(paint::ENFORCE).is_some());
    }

    #[test]
    fn a_stroke_that_changes_nothing_leaves_no_undo_step() {
        let (mut doc, id) = lifted_slab();
        let before = doc.undo.len();
        doc.begin_paint(id);
        // Erasing bare surface, and a dab in the air.
        doc.paint_dab(id, Vec3::new(120.0, 80.0, 3.0), 2.0, paint::SUPPORTS, 0);
        doc.paint_dab(
            id,
            Vec3::new(0.0, 0.0, 90.0),
            2.0,
            paint::SUPPORTS,
            paint::BLOCK,
        );
        doc.end_paint();
        assert_eq!(doc.undo.len(), before);
        assert!(doc.object(id).unwrap().paint.is_none());
    }

    #[test]
    fn a_stretched_model_takes_a_round_dab() {
        let mut doc = Document::new();
        let id = doc.add_mesh("slab".into(), box_mesh([0.0; 3], [10.0, 10.0, 2.0]));
        doc.object_mut(id).unwrap().scale = Vec3::new(4.0, 1.0, 1.0);
        doc.touch_xform();
        let (min, max) = Document::world_bounds(doc.object(id).unwrap()).unwrap();
        let centre = Vec3::new((min.x + max.x) * 0.5, (min.y + max.y) * 0.5, max.z);
        assert!(doc.paint_dab(id, centre, 4.0, paint::TEXTURE, paint::TEXTURE));
        let obj = doc.object(id).unwrap();
        let place = Document::matrix(obj);
        let mut area = 0.0;
        let mut far = 0.0f32;
        obj.paint
            .as_ref()
            .unwrap()
            .pieces(&obj.mesh, paint::TEXTURE, |tri, _, _| {
                let w = tri.map(|p| place.transform_point3(p));
                area += (w[1] - w[0]).cross(w[2] - w[0]).length() * 0.5;
                for p in w {
                    far = far.max((p - centre).length());
                }
            });
        let disc = std::f32::consts::PI * 16.0;
        assert!((area - disc).abs() < disc * 0.12, "{area} vs {disc}");
        assert!(far < 4.0 * 1.25, "paint reaches {far} mm out");
    }

    #[test]
    fn clear_supports_for_multiple_models_and_entire_plate_undoes_cleanly() {
        let mut doc = Document::new();
        let a = doc.add_mesh(
            "A".into(),
            crate::mesh::box_mesh([0.0; 3], [12.0, 12.0, 12.0]),
        );
        let b = doc.add_mesh(
            "B".into(),
            crate::mesh::box_mesh([0.0; 3], [12.0, 12.0, 12.0]),
        );
        doc.object_mut(a).unwrap().rotation_deg = Vec3::new(35.0, 20.0, 0.0);
        doc.object_mut(b).unwrap().rotation_deg = Vec3::new(35.0, 20.0, 0.0);
        doc.selection = Selection::Object(a);
        assert!(doc.add_auto_supports());
        doc.selection = Selection::Object(b);
        assert!(doc.add_auto_supports());
        let mut fin = supports::EdgeFin::default();
        fin.enabled = true;
        assert!(doc.set_edge_fin(b, fin));

        let total_before = doc.supports.len();
        assert!(total_before >= 2);
        assert!(doc.object(b).unwrap().support.edge_fin.enabled);

        assert!(doc.clear_supports_for(&[a, b]));
        assert!(doc.supports.is_empty());
        assert!(!doc.object(b).unwrap().support.edge_fin.enabled);

        assert!(doc.undo());
        assert_eq!(doc.supports.len(), total_before);
        assert!(doc.object(b).unwrap().support.edge_fin.enabled);

        // Even with nothing selected, clear_all_plate_supports clears everything.
        doc.selection = Selection::None;
        assert!(doc.clear_all_plate_supports());
        assert!(doc.supports.is_empty());
        assert!(!doc.object(b).unwrap().support.edge_fin.enabled);
        assert!(doc.undo());
        assert_eq!(doc.supports.len(), total_before);
        assert!(doc.object(b).unwrap().support.edge_fin.enabled);
    }

    #[test]
    fn a_painted_texture_prints_and_survives_a_cut() {
        use crate::printer::{Machine, PrintSettings};
        use crate::slice::{Request, slice};
        let mut doc = Document::new();
        let id = doc.add_mesh("block".into(), box_mesh([0.0; 3], [20.0, 20.0, 10.0]));
        doc.center_on_plate(id, 120.0, 80.0);
        doc.drop_object(id);
        let (min, max) = Document::world_bounds(doc.object(id).unwrap()).unwrap();
        // Ribs on the +X side, standing 0.8 mm out.
        let face = {
            let obj = doc.object(id).unwrap();
            let (_, bvh) = doc.shape(obj);
            bvh.raycast(
                Vec3::new(max.x + 5.0, (min.y + max.y) * 0.5, 5.0),
                -Vec3::X,
                20.0,
            )
            .unwrap()
            .tri
        };
        assert!(doc.paint_fill(id, face, 10.0, paint::TEXTURE, paint::TEXTURE));
        let texture = Texture {
            pattern: texture::Pattern::Ribs,
            depth_mm: 0.8,
            size_mm: 2.0,
            ..Texture::default()
        };
        doc.remember_paint(id);
        assert!(doc.set_texture(id, texture));
        let obj = doc.object(id).unwrap();
        let printed = doc.printed_mesh(obj);
        assert!(printed.health().closed());
        let (pmin, pmax) = printed.bounds().unwrap();
        assert!(
            pmax[0] > max.x + 0.7 && pmax[0] < max.x + 0.85,
            "{}",
            pmax[0]
        );
        assert!((pmin[0] - min.x).abs() < 1e-3);
        // The ribs are in the slice: the layer is wider than the plain block.
        let settings = PrintSettings {
            layer_mm: 0.1,
            anti_alias: 1,
            ..PrintSettings::default()
        };
        let mut machine = Machine::photon_m3_max();
        machine.rotate_180 = false;
        machine.mirror_x = false;
        machine.mirror_y = false;
        let lit = |doc: &Document| {
            let solids = doc.solids();
            let out = slice(Request {
                solids: &solids,
                drains: &[],
                machine,
                settings: &settings,
                cancel: None,
                progress: None,
            })
            .unwrap();
            out.layers[out.layers.len() / 2].nonzero
        };
        let textured = lit(&doc);
        doc.clear_paint(id, paint::TEXTURE);
        let plain = lit(&doc);
        assert!(textured > plain, "{textured} lit pixels vs {plain} plain");
        assert!(doc.undo());
        // A cut keeps the ribs as shape.
        let upper = doc.cut_at_z(id, (min.z + max.z) * 0.5, None).unwrap();
        let top = doc.object(upper).unwrap();
        assert!(top.paint.is_none());
        let (_, tmax) = Document::world_bounds(top).unwrap();
        assert!(tmax.x > max.x + 0.7, "{}", tmax.x);
    }

    #[test]
    fn picking_hits_textured_surface_while_shape_stays_untextured() {
        let mut doc = Document::new();
        let id = doc.add_mesh("block".into(), box_mesh([0.0; 3], [12.0, 12.0, 12.0]));
        let (min, max) = Document::world_bounds(doc.object(id).unwrap()).unwrap();
        let mid_y = (min.y + max.y) * 0.5;
        let mid_z = (min.z + max.z) * 0.5;
        let face = {
            let obj = doc.object(id).unwrap();
            let (_, bvh) = doc.shape(obj);
            bvh.raycast(Vec3::new(max.x + 10.0, mid_y, mid_z), Vec3::NEG_X, 50.0)
                .unwrap()
                .tri
        };
        assert!(doc.paint_fill(id, face, 10.0, paint::TEXTURE, paint::TEXTURE));
        let texture = Texture {
            pattern: texture::Pattern::Ribs,
            depth_mm: 0.8,
            size_mm: 2.0,
            ..Texture::default()
        };
        assert!(doc.set_texture(id, texture));

        // Sweep across one rib period on the +X face: picking must hit the
        // displaced rib peaks while Document::shape stays on the untextured box.
        let hidden = HashSet::new();
        let mut max_pick_x = f32::NEG_INFINITY;
        for step in 0..=20 {
            let z = mid_z - 1.0 + step as f32 * 0.1;
            let origin = Vec3::new(max.x + 10.0, mid_y, z);
            let (hit_id, point, _) = doc
                .raycast_visible(origin, Vec3::NEG_X, &hidden, None)
                .unwrap();
            assert_eq!(hit_id, id);
            max_pick_x = max_pick_x.max(point.x);
            let (_, plain_bvh) = doc.shape(doc.object(id).unwrap());
            let plain_hit = plain_bvh.raycast(origin, Vec3::NEG_X, 50.0).unwrap();
            assert!(
                (plain_hit.point.x - max.x).abs() < 1e-3,
                "shape() must stay untextured: {}",
                plain_hit.point.x
            );
        }
        assert!(
            max_pick_x > max.x + 0.5,
            "picking should hit raised texture ribs (got {max_pick_x} vs plain {})",
            max.x
        );
    }
}

#[cfg(test)]
mod job_tests {
    use super::*;
    use crate::mesh::box_mesh;

    #[test]
    fn supports_worked_out_on_another_thread_land_like_a_pass_here() {
        let lifted = |doc: &mut Document| {
            let id = doc.add_mesh("box".into(), box_mesh([0.0; 3], [10.0, 10.0, 10.0]));
            doc.selection = Selection::Object(id);
            id
        };
        let mut here = Document::new();
        let a = lifted(&mut here);
        assert!(here.add_auto_supports());
        let mut away = Document::new();
        let b = lifted(&mut away);
        let job = away.support_job(&[b], false, Prepare::default());
        let made = std::thread::spawn(move || job.run()).join().unwrap();
        assert!(made.added > 0);
        assert!(away.take_supports(made));
        let tips =
            |doc: &Document, id: u64| doc.supports.iter().filter(|s| s.object_id == id).count();
        assert_eq!(tips(&here, a), tips(&away, b));
        assert_eq!(
            here.object(a).unwrap().position,
            away.object(b).unwrap().position
        );
        // One undo takes the supports and the lift away again.
        away.undo();
        assert_eq!(tips(&away, b), 0);
        assert_eq!(away.object(b).unwrap().position.z, 0.0);
        // A plate that changed meanwhile keeps what it has.
        let job = away.support_job(&[b], false, Prepare::default());
        away.touch();
        assert!(!away.take_supports(job.run()));
        assert_eq!(tips(&away, b), 0);
    }
}
