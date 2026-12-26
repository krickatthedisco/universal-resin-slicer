//! Orbit camera and the OpenGL plate view.
//!
//! Every OpenGL call in this file is `unsafe`, because Rust cannot see what
//! the graphics driver does with it. Two rules make them sound, and every
//! function here that takes a `glow::Context` relies on both:
//!
//! 1. The context is current on this thread. Amber hands it over only in
//!    egui's paint callback, and when the app starts and closes.
//! 2. A draw never asks for more vertices than its buffer holds. Each count
//!    is worked out from the data uploaded, and each vertex attribute fits
//!    inside its vertex.

use crate::mesh::Mesh;
use crate::paint;
use crate::scene::{Document, Selection};
use crate::supports;
use glam::{Mat3, Mat4, Vec3};
use glow::HasContext;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

#[derive(Clone)]
pub struct Camera {
    pub yaw: f32,
    pub pitch: f32,
    pub distance: f32,
    pub target: Vec3,
    pub ortho: bool,
}

impl Camera {
    pub fn looking_at_plate(size: Vec3) -> Self {
        Self {
            yaw: 32.0,
            pitch: 28.0,
            distance: size.x.max(size.y) * 0.95,
            target: Vec3::new(size.x * 0.5, size.y * 0.5, size.z * 0.08),
            ortho: false,
        }
    }

    pub fn eye(&self) -> Vec3 {
        let pitch = self.pitch.clamp(-80.0, 89.0).to_radians();
        let yaw = self.yaw.to_radians();
        let cp = pitch.cos();
        let offset = Vec3::new(
            self.distance * cp * yaw.sin(),
            -self.distance * cp * yaw.cos(),
            self.distance * pitch.sin(),
        );
        self.target + offset
    }

    pub fn view_proj(&self, aspect: f32) -> Mat4 {
        let view = glam::camera::rh::view::look_at_mat4(self.eye(), self.target, Vec3::Z);
        let aspect = aspect.max(0.2);
        let proj = if self.ortho {
            let half_h = self.distance * 20.0_f32.to_radians().tan();
            let half_w = half_h * aspect;
            let depth = self.distance * 6.0 + 2000.0;
            glam::camera::rh::proj::opengl::orthographic(
                -half_w, half_w, -half_h, half_h, -depth, depth,
            )
        } else {
            let near = (self.distance * 0.008).clamp(0.15, 40.0);
            let far = near + self.distance * 6.0 + 2000.0;
            glam::camera::rh::proj::opengl::perspective(40.0_f32.to_radians(), aspect, near, far)
        };
        proj * view
    }

    pub fn ray(&self, rel_x: f32, rel_y: f32, aspect: f32) -> (Vec3, Vec3) {
        let ndc_x = rel_x * 2.0 - 1.0;
        let ndc_y = 1.0 - rel_y * 2.0;
        let inv = self.view_proj(aspect).inverse();
        let near = inv.project_point3(Vec3::new(ndc_x, ndc_y, -1.0));
        let far = inv.project_point3(Vec3::new(ndc_x, ndc_y, 1.0));
        (near, (far - near).normalize())
    }

    /// Screen up, on the plate.
    pub fn up(&self) -> Vec3 {
        let forward = (self.target - self.eye()).normalize_or_zero();
        let right = forward.cross(Vec3::Z).normalize_or_zero();
        let up = right.cross(forward).normalize_or_zero();
        if up.length_squared() < 0.5 {
            Vec3::Y
        } else {
            up
        }
    }

    /// True when the eye has swung under the plate. The bed is drawn clear
    /// then, so an underside can be clicked for a manual support.
    pub fn under_bed(&self) -> bool {
        self.eye().z < 0.0
    }

    pub fn pan(&mut self, dx_px: f32, dy_px: f32) {
        let eye = self.eye();
        let forward = (self.target - eye).normalize();
        let right = forward.cross(Vec3::Z).normalize_or_zero();
        let up = right.cross(forward).normalize_or_zero();
        let scale = self.distance * 0.0016;
        self.target += right * (-dx_px) * scale + up * dy_px * scale;
    }
}

/// One frame of the plate. Models stay in local space; a move only changes
/// `model`. The support forest and the bed stay in `world` until the structure
/// of the plate changes.
#[derive(Clone)]
pub struct PlateFrame {
    pub world_gen: u64,
    pub world: Arc<Vec<f32>>,
    pub bed: Arc<Vec<f32>>,
    pub lines: Vec<f32>,
    /// Marks that matter wherever they are, such as islands and suction
    /// cups: drawn wide, and faintly through any model in front. Lines, as
    /// two ends of position and colour each, uploaded with `lines`.
    pub pins: Vec<f32>,
    pub line_gen: u64,
    pub objects: Vec<ObjectFrame>,
    /// One per supported model: its forest, raft, and failed tips.
    pub supports: Vec<SupportFrame>,
}

#[derive(Clone)]
pub struct ObjectFrame {
    pub id: u64,
    pub mesh_rev: u64,
    pub model: Mat4,
    pub color: [f32; 3],
    pub local: Arc<Vec<f32>>,
    /// World Z of the mesh bounds. A cut outside this range draws no cap.
    pub z_min: f32,
    pub z_max: f32,
    pub negative: bool,
    pub assembly: u64,
    /// The angle the model's support style supports from, for Show
    /// overhangs.
    pub overhang_deg: f32,
    /// Paint drawn over the model, in its frame, with its own key.
    pub overlay: Option<(u64, Arc<Vec<f32>>)>,
}

/// Problems the mesh check found on one model, drawn over it in its own
/// frame: coloured faces, and lines along edges and round corners. They
/// show faintly through the model too, so the far side is not missed.
#[derive(Clone)]
pub struct MarkFrame {
    /// Changes whenever the marks do; the upload is kept until then.
    pub key: u64,
    pub model: Mat4,
    /// Faces, as three corners of position, normal and colour each.
    pub tris: Arc<Vec<f32>>,
    /// Lines, as two ends of position and colour each.
    pub lines: Arc<Vec<f32>>,
    /// How wide the lines are drawn, in screen pixels.
    pub line_px: f32,
}

/// One marked face, for [`MarkFrame::tris`].
pub fn push_mark_face(buf: &mut Vec<f32>, corners: [Vec3; 3], color: [f32; 3]) {
    let n = (corners[1] - corners[0])
        .cross(corners[2] - corners[0])
        .normalize_or_zero()
        .to_array();
    for p in corners {
        push_vert(buf, p.to_array(), n, color);
    }
}

/// Floats per corner of a wide line: both ends, which end and side, colour.
const WIDE_FLOATS: i32 = 11;

/// Turns lines (two ends of position and colour) into the corners of
/// strips for [`WIDE_LINE_VERT`], six to a line.
fn wide_lines(lines: &[f32]) -> Vec<f32> {
    let mut out = Vec::with_capacity(lines.len() / 12 * 6 * WIDE_FLOATS as usize);
    for line in lines.chunks_exact(12) {
        let (from, to, color) = (&line[0..3], &line[6..9], &line[3..6]);
        for (end, side) in [
            (0.0, -1.0),
            (0.0, 1.0),
            (1.0, 1.0),
            (0.0, -1.0),
            (1.0, 1.0),
            (1.0, -1.0),
        ] {
            out.extend_from_slice(from);
            out.extend_from_slice(to);
            out.extend_from_slice(&[end, side]);
            out.extend_from_slice(color);
        }
    }
    out
}

/// One marked line, for [`MarkFrame::lines`].
pub fn push_mark_line(buf: &mut Vec<f32>, a: Vec3, b: Vec3, color: [f32; 3]) {
    push_line(buf, a.to_array(), b.to_array(), color);
}

/// A model's supports in plate coordinates from when they were routed.
/// `model` moves them along while the model is dragged.
#[derive(Clone)]
pub struct SupportFrame {
    pub id: u64,
    pub key: u64,
    pub model: Mat4,
    pub tris: Arc<Vec<f32>>,
}

/// What the plate draws. Hiding a piece does not change the slice.
#[derive(Clone, Copy, Debug)]
pub struct PlateView {
    pub contacts: bool,
    pub necks: bool,
    pub trunks: bool,
    pub feet: bool,
    pub branches: bool,
    pub braces: bool,
    pub rafts: bool,
    pub section: bool,
    /// Upper cut. Geometry above this is hidden.
    pub section_z: f32,
    /// Lower cut. Geometry below this is hidden.
    pub section_lo: f32,
    /// Paint drawn over the models: support paint, texture paint, or none.
    pub paint_shown: u8,
    /// Show painted texture pressed into the surface, as it prints.
    pub relief: bool,
}

impl Default for PlateView {
    fn default() -> Self {
        Self {
            contacts: true,
            necks: true,
            trunks: true,
            feet: true,
            branches: true,
            braces: true,
            rafts: true,
            section: false,
            section_z: 10.0,
            section_lo: 0.0,
            paint_shown: 0,
            relief: true,
        }
    }
}

impl PlateView {
    pub fn tips_only(&mut self) {
        self.contacts = true;
        self.necks = false;
        self.trunks = false;
        self.feet = false;
        self.branches = false;
        self.braces = false;
        self.rafts = false;
    }

    pub fn show_all_pieces(&mut self) {
        self.contacts = true;
        self.necks = true;
        self.trunks = true;
        self.feet = true;
        self.branches = true;
        self.braces = true;
        self.rafts = true;
    }

    fn piece_bits(&self) -> u64 {
        let mut bits = 0u64;
        if self.contacts {
            bits |= 1;
        }
        if self.necks {
            bits |= 2;
        }
        if self.trunks {
            bits |= 4;
        }
        if self.feet {
            bits |= 8;
        }
        if self.branches {
            bits |= 16;
        }
        if self.braces {
            bits |= 32;
        }
        if self.rafts {
            bits |= 64;
        }
        bits
    }
}

pub struct ViewCache {
    world_gen: u64,
    world: Arc<Vec<f32>>,
    bed: Arc<Vec<f32>>,
    grid_lines: Vec<f32>,
    locals: HashMap<(u64, u64), Arc<Vec<f32>>>,
    /// Coloured support triangles per model, keyed by route and visible pieces.
    support_tris: HashMap<u64, (u64, Arc<Vec<f32>>)>,
    /// Paint over each model, keyed by what it was drawn from.
    overlays: HashMap<u64, (u64, Arc<Vec<f32>>)>,
}

impl Default for ViewCache {
    fn default() -> Self {
        Self::new()
    }
}

impl ViewCache {
    pub fn new() -> Self {
        Self {
            world_gen: u64::MAX,
            world: Arc::new(Vec::new()),
            bed: Arc::new(Vec::new()),
            grid_lines: Vec::new(),
            locals: HashMap::new(),
            support_tris: HashMap::new(),
            overlays: HashMap::new(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn frame(
        &mut self,
        doc: &Document,
        plate: Vec3,
        selection: Selection,
        picked: &HashSet<u64>,
        selected_supports: &HashSet<u64>,
        view: &PlateView,
        hidden: &HashSet<u64>,
        live: bool,
    ) -> PlateFrame {
        // Holes in models and chosen tips move with their model.
        let moving = doc.drains.iter().any(|d| d.object_id.is_some())
            || matches!(selection, Selection::Support(_))
            || !selected_supports.is_empty();
        let stamp = if moving {
            doc.structure ^ doc.changed.rotate_left(32)
        } else {
            doc.structure
        };
        // A hidden model's holes hide with it.
        let stamp = hidden.iter().fold(stamp, |h, id| {
            h ^ id.wrapping_add(1).wrapping_mul(0x9E37_79B9_7F4A_7C15)
        });
        let stamp = selected_supports.iter().fold(stamp, |h, id| {
            h ^ id
                .wrapping_add(0x517C_C1B7)
                .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        });
        let world_gen = world_stamp(stamp, plate, selection, view);
        if world_gen != self.world_gen {
            let mut tris = Vec::new();
            let mut lines = Vec::new();
            let mut bed = Vec::new();
            push_bed(&mut bed, plate);
            push_plate_lines(&mut lines, plate);
            for support in &doc.supports {
                let is_sel = selected_supports.contains(&support.id)
                    || selection == Selection::Support(support.id);
                if !is_sel || hidden.contains(&support.object_id) {
                    continue;
                }
                let style = doc
                    .object(support.object_id)
                    .map(|obj| obj.support.style)
                    .unwrap_or(doc.style);
                let (pos, normal) = doc.support_world(support);
                let mut big = style;
                big.contact_mm *= 1.6;
                big.tip_upper_mm *= 1.35;
                big.tip_lower_mm *= 1.35;
                push_mesh_flat(
                    &mut tris,
                    &supports::tip_preview(pos, normal, support.tip, &big),
                    [0.98, 0.80, 0.30],
                );
                if let Some(base) = doc.support_base_world(support) {
                    let handle_r = (style.trunk_mm * 0.9).clamp(0.7, 1.6);
                    let ball = crate::shapes::uv_sphere(base.to_array(), handle_r, 8, 16);
                    push_mesh_flat(&mut tris, &ball, [0.25, 0.88, 0.95]);
                }
            }
            for drain in &doc.drains {
                if drain.object_id.is_some_and(|id| hidden.contains(&id)) {
                    continue;
                }
                let (origin, axis) = doc.drain_world(drain);
                let mesh = supports::hole_mesh(
                    origin,
                    axis,
                    drain.radius_mm,
                    drain.inner_radius(),
                    drain.extend_mm,
                    drain.depth_mm,
                );
                let color = if selection == Selection::Drain(drain.id) {
                    [0.95, 0.45, 0.30]
                } else {
                    [0.75, 0.28, 0.22]
                };
                push_mesh_flat(&mut tris, &mesh, color);
            }
            self.world = Arc::new(tris);
            self.bed = Arc::new(bed);
            self.grid_lines = lines;
            self.world_gen = world_gen;
        }

        let mut lines = self.grid_lines.clone();
        let mut objects = Vec::with_capacity(doc.objects.len());
        let mut live_locals = HashSet::new();
        let aside = doc.aside_groups();
        for obj in &doc.objects {
            if hidden.contains(&obj.id) {
                continue;
            }
            let owner = doc.owner(obj.id);
            let selected = selection == Selection::Object(obj.id)
                || picked.contains(&obj.id)
                || picked.contains(&owner);
            // Set aside beside the plate: kept, but not printed.
            let waiting = aside.contains(&obj.assembly_id());
            let outside = doc.placed_bounds(obj).is_some_and(|(min, max)| {
                min.x < -0.2
                    || min.y < -0.2
                    || max.x > plate.x + 0.2
                    || max.y > plate.y + 0.2
                    || max.z > plate.z + 0.2
            });
            let negative = obj.kind == crate::scene::VolumeKind::Negative;
            let color = if negative {
                if selected {
                    [0.95, 0.42, 0.36]
                } else {
                    [0.82, 0.24, 0.22]
                }
            } else if waiting {
                if selected {
                    [0.70, 0.72, 0.76]
                } else {
                    [0.50, 0.52, 0.56]
                }
            } else if outside {
                [0.72, 0.32, 0.28]
            } else if selected {
                [0.93, 0.78, 0.52]
            } else {
                [0.76, 0.64, 0.46]
            };
            let painting = doc.painting() == Some(obj.id);
            // Texture as it prints. Mid-stroke the last one made stays up
            // instead of being pressed in again for every dab.
            let relief = if view.relief && obj.paint.is_some() {
                if painting {
                    doc.textured_last(obj.id)
                } else {
                    doc.textured_view(obj)
                }
            } else {
                None
            };
            let mut shell = shell_stamp(obj);
            if let Some((stamp, _)) = &relief {
                shell = shell.wrapping_mul(0x100_0000_01B3).wrapping_add(*stamp | 1);
                // Keep the plain surface too, so the switch back is instant.
                live_locals.insert((obj.id, shell_stamp(obj)));
            }
            let local_key = (obj.id, shell);
            live_locals.insert(local_key);
            let local = if let Some(buf) = self.locals.get(&local_key) {
                buf.clone()
            } else {
                let surface = relief.as_ref().map_or(&*obj.mesh, |(_, t)| &t.mesh);
                let buf = Arc::new(local_tris(&view_mesh(obj, surface)));
                self.locals.insert(local_key, buf.clone());
                buf
            };
            let overlay = self.overlay(obj, view.paint_shown, relief.as_ref(), painting);
            let (z_min, z_max) = Document::display_bounds(obj)
                .map(|(min, max)| (min.z, max.z))
                .unwrap_or((1.0, 0.0));
            objects.push(ObjectFrame {
                id: obj.id,
                mesh_rev: shell,
                model: Document::matrix(obj),
                color,
                local,
                z_min,
                z_max,
                negative,
                assembly: obj.assembly_id(),
                overhang_deg: obj.support.style.overhang_deg,
                overlay,
            });
            if selected && let Some((min, max)) = doc.placed_bounds(obj) {
                push_box_lines(&mut lines, min, max, [0.89, 0.63, 0.18]);
            }
        }
        self.locals.retain(|key, _| live_locals.contains(key));
        let present: HashSet<u64> = doc.objects.iter().map(|o| o.id).collect();
        self.overlays.retain(|id, _| present.contains(id));
        let mut support_frames = Vec::new();
        let mut supported = HashSet::new();
        for obj in &doc.objects {
            if hidden.contains(&obj.id) {
                continue;
            }
            let Some((routed, delta)) = doc.routed_view(obj, live) else {
                continue;
            };
            let key = routed
                .key
                .wrapping_mul(0x9E37_79B9_7F4A_7C15)
                .wrapping_add(view.piece_bits());
            supported.insert(obj.id);
            let tris = match self.support_tris.get(&obj.id) {
                Some((k, tris)) if *k == key => Arc::clone(tris),
                _ => {
                    let tris = Arc::new(support_tris(doc, obj, &routed, view));
                    self.support_tris.insert(obj.id, (key, Arc::clone(&tris)));
                    tris
                }
            };
            support_frames.push(SupportFrame {
                id: obj.id,
                key,
                model: delta,
                tris,
            });
        }
        self.support_tris.retain(|id, _| supported.contains(id));
        if view.section {
            let mut lo = view.section_lo;
            let mut hi = view.section_z;
            if lo > hi {
                std::mem::swap(&mut lo, &mut hi);
            }
            if let Some((min_z, max_z)) = model_span(doc, hidden) {
                if hi > min_z + 0.03 && hi < max_z - 0.03 {
                    self.plane_lines(&mut lines, plate, hi, [0.95, 0.55, 0.18]);
                }
                if lo > min_z + 0.03 && lo < max_z - 0.03 {
                    self.plane_lines(&mut lines, plate, lo, [0.45, 0.62, 0.82]);
                }
            }
        }
        let mut line_gen = doc.changed;
        for &id in picked {
            line_gen ^= id.wrapping_add(17).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        }
        for &id in hidden {
            line_gen ^= id.wrapping_add(31).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        }
        PlateFrame {
            world_gen,
            world: self.world.clone(),
            bed: self.bed.clone(),
            lines,
            pins: Vec::new(),
            line_gen,
            objects,
            supports: support_frames,
        }
    }

    /// The paint on one model as coloured triangles in its frame. Texture
    /// paint tints the pressed-in faces when the relief is shown.
    fn overlay(
        &mut self,
        obj: &crate::scene::Object,
        shown: u8,
        relief: Option<&(u64, Arc<crate::texture::Textured>)>,
        painting: bool,
    ) -> Option<(u64, Arc<Vec<f32>>)> {
        let paint = obj.paint.as_deref().filter(|p| p.fits(&obj.mesh))?;
        if shown == 0 {
            return None;
        }
        // Mid-stroke the relief is the old one: paint shows on the plain surface.
        let tint_relief = relief.filter(|_| !painting && shown & paint::TEXTURE != 0);
        let mut key = obj.paint_rev ^ obj.mesh_rev.rotate_left(21) ^ u64::from(shown) << 56;
        if let Some((stamp, _)) = tint_relief {
            key = key.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(*stamp);
        }
        key |= 1;
        if let Some((k, buf)) = self.overlays.get(&obj.id)
            && *k == key
        {
            return Some((key, Arc::clone(buf)));
        }
        let mut tris = Vec::new();
        let flat_mask = if tint_relief.is_some() {
            shown & paint::SUPPORTS
        } else {
            shown
        };
        if flat_mask != 0 {
            paint.pieces(&obj.mesh, flat_mask, |tri, _, state| {
                let Some(color) = paint_color(state & flat_mask) else {
                    return;
                };
                let n = safe_normal((tri[1] - tri[0]).cross(tri[2] - tri[0]).to_array());
                for p in tri {
                    push_vert(&mut tris, p.to_array(), n, color);
                }
            });
        }
        if let Some((_, textured)) = tint_relief {
            let mesh = &textured.mesh;
            for (face, t) in mesh.indices.chunks_exact(3).enumerate() {
                if !textured.painted.get(face).copied().unwrap_or(false) {
                    continue;
                }
                let [a, b, c] = [0, 1, 2].map(|k| mesh.vertices[t[k] as usize]);
                let n = safe_normal(crate::mesh::face_normal(a, b, c));
                let color = TEXTURE_TINT;
                for p in [a, b, c] {
                    push_vert(&mut tris, p, n, color);
                }
            }
        }
        if tris.is_empty() {
            self.overlays.remove(&obj.id);
            return None;
        }
        let buf = Arc::new(tris);
        self.overlays.insert(obj.id, (key, Arc::clone(&buf)));
        Some((key, buf))
    }

    fn plane_lines(&self, lines: &mut Vec<f32>, plate: Vec3, z: f32, color: [f32; 3]) {
        let z = z.clamp(-1.0, plate.z.max(0.0) + 1.0);
        let corners = [
            [0.0, 0.0, z],
            [plate.x, 0.0, z],
            [plate.x, plate.y, z],
            [0.0, plate.y, z],
        ];
        for i in 0..4 {
            push_line(lines, corners[i], corners[(i + 1) % 4], color);
        }
    }
}

/// One model's raft, support pieces and failed tips, coloured, in plate
/// coordinates from when the forest was routed.
fn support_tris(
    doc: &Document,
    obj: &crate::scene::Object,
    routed: &crate::scene::Routed,
    view: &PlateView,
) -> Vec<f32> {
    let mut tris = Vec::new();
    if view.rafts
        && let Some(raft) = &routed.raft
    {
        push_mesh_flat(&mut tris, raft, [0.45, 0.38, 0.28]);
    }
    let parts = &routed.parts;
    if view.contacts {
        push_mesh_flat(&mut tris, &parts.contacts, [0.93, 0.62, 0.28]);
    }
    if view.necks {
        push_mesh_flat(&mut tris, &parts.necks, [0.36, 0.70, 0.58]);
    }
    if view.trunks {
        push_mesh_flat(&mut tris, &parts.trunks, [0.22, 0.55, 0.52]);
    }
    if view.feet {
        push_mesh_flat(&mut tris, &parts.feet, [0.55, 0.42, 0.30]);
    }
    if view.branches {
        push_mesh_flat(&mut tris, &parts.branches, [0.30, 0.58, 0.46]);
    }
    if view.braces {
        push_mesh_flat(&mut tris, &parts.braces, [0.38, 0.50, 0.68]);
    }
    // Tips that found no way down are drawn red so they stand out.
    let failed: HashSet<u64> = routed.forest.failed.iter().copied().collect();
    let style = obj.support.style;
    for support in doc
        .supports
        .iter()
        .filter(|s| s.object_id == obj.id && failed.contains(&s.id))
    {
        let (pos, normal) = if support.local {
            crate::scene::to_world(routed.matrix, support.point(), support.normal())
        } else {
            (support.point(), support.normal())
        };
        push_mesh_flat(
            &mut tris,
            &supports::tip_preview(pos, normal, support.tip, &style),
            [0.92, 0.22, 0.20],
        );
    }
    tris
}

fn model_span(doc: &Document, hidden: &HashSet<u64>) -> Option<(f32, f32)> {
    let mut lo = f32::MAX;
    let mut hi = f32::MIN;
    let mut any = false;
    for obj in &doc.objects {
        // Cut-outs only take material away: the span is the printed parts.
        if hidden.contains(&obj.id) || obj.kind == crate::scene::VolumeKind::Negative {
            continue;
        }
        if let Some((min, max)) = Document::display_bounds(obj) {
            lo = lo.min(min.z);
            hi = hi.max(max.z);
            any = true;
        }
    }
    any.then_some((lo, hi))
}

impl PlateFrame {
    pub fn add_line(&mut self, a: Vec3, b: Vec3, color: [f32; 3]) {
        push_line(&mut self.lines, a.to_array(), b.to_array(), color);
    }

    /// A line of a mark that shows through models: see [`Self::pins`].
    pub fn add_pin(&mut self, a: Vec3, b: Vec3, color: [f32; 3]) {
        push_line(&mut self.pins, a.to_array(), b.to_array(), color);
    }
}

fn quant(v: f32) -> i32 {
    (v * 100.0).round() as i32
}

fn world_stamp(structure: u64, plate: Vec3, selection: Selection, view: &PlateView) -> u64 {
    let sel = match selection {
        Selection::Support(id) => id.wrapping_add(1),
        Selection::Drain(id) => id.wrapping_add(0x1000_0001),
        _ => 0,
    };
    let mut h = structure;
    for n in [
        quant(plate.x) as u64,
        quant(plate.y) as u64,
        quant(plate.z) as u64,
        sel,
        view.piece_bits(),
    ] {
        h = h.wrapping_mul(0x9E3779B1).wrapping_add(n);
    }
    h
}

/// Supports must go here.
const ENFORCE_COLOR: [f32; 3] = [0.22, 0.52, 0.96];
/// No support may touch here.
const BLOCK_COLOR: [f32; 3] = [0.94, 0.30, 0.24];
/// Texture is pressed in here.
const TEXTURE_TINT: [f32; 3] = [0.30, 0.80, 0.64];

fn paint_color(state: u8) -> Option<[f32; 3]> {
    if state & paint::BLOCK != 0 {
        Some(BLOCK_COLOR)
    } else if state & paint::ENFORCE != 0 {
        Some(ENFORCE_COLOR)
    } else if state & paint::TEXTURE != 0 {
        Some(TEXTURE_TINT)
    } else {
        None
    }
}

/// `surface` (the model's own, or textured), plus the empty inside when the
/// model is hollow.
fn view_mesh(obj: &crate::scene::Object, surface: &Mesh) -> Mesh {
    if !obj.hollow || obj.wall_mm < 0.05 {
        return surface.clone();
    }
    let mat = Document::matrix(obj);
    if mat.determinant().abs() < 1e-8 {
        return surface.clone();
    }
    let world = Document::world_mesh(obj);
    let Some((min, max)) = world.bounds() else {
        return surface.clone();
    };
    let z_lo = min[2] + obj.bottom_cap_mm;
    let z_hi = max[2] - obj.top_cap_mm;
    let Some(cavity) = crate::mesh::cavity_shell(&world, obj.wall_mm, z_lo, z_hi) else {
        return surface.clone();
    };
    let inv = mat.inverse();
    let local = cavity.transformed(|p| inv.transform_point3(Vec3::from_array(p)).to_array());
    let mut mesh = surface.clone();
    mesh.append(&local);
    mesh
}

fn shell_stamp(obj: &crate::scene::Object) -> u64 {
    if !obj.hollow {
        return obj.mesh_rev;
    }
    let mut stamp = obj.mesh_rev.wrapping_add(0xA11);
    for n in [
        quant(obj.wall_mm) as u64,
        quant(obj.bottom_cap_mm) as u64,
        quant(obj.top_cap_mm) as u64,
        quant(obj.rotation_deg.x) as u64,
        quant(obj.rotation_deg.y) as u64,
        quant(obj.rotation_deg.z) as u64,
        (obj.scale.x * 1000.0).round() as u64,
        (obj.scale.y * 1000.0).round() as u64,
        (obj.scale.z * 1000.0).round() as u64,
    ] {
        stamp = stamp.wrapping_mul(131).wrapping_add(n);
    }
    stamp
}

/// Faces steeper than this stay sharp. A calibration plate's walls, lettering,
/// and infinity mark are right angles; a curve on Benchy is shallower and
/// still shades smooth. One normal per welded vertex was blending the top
/// face into the walls, so those features drew as soft blobs.
const CREASE_COS: f32 = 0.8192; // 35 degrees

/// Above this face count, meshes are high-poly organic sculpts where
/// area-weighted smooth vertex normals avoid per-vertex crease fans and
/// millions of small allocations.
const SMOOTH_FAST_FACES: usize = 200_000;

fn local_tris(mesh: &Mesh) -> Vec<f32> {
    use rayon::prelude::*;

    let faces = mesh.indices.len() / 3;
    if faces == 0 {
        return Vec::new();
    }

    if faces > SMOOTH_FAST_FACES {
        let face_cross: Vec<Vec3> = mesh
            .indices
            .par_chunks_exact(3)
            .map(|tri| {
                let a = Vec3::from_array(mesh.vertices[tri[0] as usize]);
                let b = Vec3::from_array(mesh.vertices[tri[1] as usize]);
                let c = Vec3::from_array(mesh.vertices[tri[2] as usize]);
                (b - a).cross(c - a)
            })
            .collect();
        let mut vert_n = vec![Vec3::ZERO; mesh.vertices.len()];
        // Sculpts shade best with one normal a point, but a square edge must
        // not be blended away: points on one get a normal for each side.
        for (tri, &cross) in mesh.indices.chunks_exact(3).zip(&face_cross) {
            vert_n[tri[0] as usize] += cross;
            vert_n[tri[1] as usize] += cross;
            vert_n[tri[2] as usize] += cross;
        }
        vert_n.par_iter_mut().for_each(|n| {
            let len = n.length();
            *n = if len < 1e-8 { Vec3::Z } else { *n / len };
        });
        // Two faces more than 60 degrees apart put at least one of them 30
        // from their average.
        let mut edge_faces: std::collections::HashMap<u32, Vec<u32>> = mesh
            .indices
            .par_iter()
            .enumerate()
            .filter(|&(k, &v)| {
                let cross = face_cross[k / 3];
                cross.dot(vert_n[v as usize]) < 0.866 * cross.length()
            })
            .map(|(_, &v)| (v, Vec::new()))
            .collect();
        if !edge_faces.is_empty() {
            for (k, v) in mesh.indices.iter().enumerate() {
                if let Some(list) = edge_faces.get_mut(v) {
                    list.push((k / 3) as u32);
                }
            }
        }
        let mut tris = vec![0.0f32; faces * 27];
        tris.par_chunks_exact_mut(27)
            .zip(mesh.indices.par_chunks_exact(3))
            .enumerate()
            .for_each(|(face, (out, tri))| {
                for (corner, &index) in tri.iter().enumerate() {
                    let p = mesh.vertices[index as usize];
                    let mut n = vert_n[index as usize];
                    if let Some(list) = edge_faces.get(&index) {
                        let mine = face_cross[face];
                        let sum: Vec3 = list
                            .iter()
                            .map(|&f| face_cross[f as usize])
                            .filter(|c| mine.dot(*c) >= 0.5 * mine.length() * c.length())
                            .sum();
                        n = sum.try_normalize().unwrap_or(n);
                    }
                    let n = n.to_array();
                    let o = corner * 9;
                    out[o] = p[0];
                    out[o + 1] = p[1];
                    out[o + 2] = p[2];
                    out[o + 3] = n[0];
                    out[o + 4] = n[1];
                    out[o + 5] = n[2];
                    out[o + 6] = 1.0;
                    out[o + 7] = 1.0;
                    out[o + 8] = 1.0;
                }
            });
        return tris;
    }

    let face_nw: Vec<(Vec3, f32)> = mesh
        .indices
        .par_chunks_exact(3)
        .map(|tri| {
            let a = Vec3::from_array(mesh.vertices[tri[0] as usize]);
            let b = Vec3::from_array(mesh.vertices[tri[1] as usize]);
            let c = Vec3::from_array(mesh.vertices[tri[2] as usize]);
            let cross = (b - a).cross(c - a);
            let len = cross.length();
            if len < 1e-8 {
                (Vec3::Z, 0.0)
            } else {
                (cross / len, len)
            }
        })
        .collect();

    // Flat CSR vertex-to-face adjacency avoids one heap allocation per vertex.
    let n_verts = mesh.vertices.len();
    let mut offsets = vec![0u32; n_verts + 1];
    for tri in mesh.indices.chunks_exact(3) {
        offsets[tri[0] as usize + 1] += 1;
        offsets[tri[1] as usize + 1] += 1;
        offsets[tri[2] as usize + 1] += 1;
    }
    for i in 0..n_verts {
        offsets[i + 1] += offsets[i];
    }
    let mut cursor = offsets[..n_verts].to_vec();
    let mut adj = vec![0u32; offsets[n_verts] as usize];
    for (face, tri) in mesh.indices.chunks_exact(3).enumerate() {
        let id = face as u32;
        for &index in tri {
            let slot = &mut cursor[index as usize];
            adj[*slot as usize] = id;
            *slot += 1;
        }
    }

    let mut tris = vec![0.0f32; faces * 27];
    tris.par_chunks_exact_mut(27)
        .enumerate()
        .for_each(|(face, out)| {
            let tri = &mesh.indices[face * 3..face * 3 + 3];
            let mine = face_nw[face].0;
            for (corner, &index) in tri.iter().enumerate() {
                let start = offsets[index as usize] as usize;
                let end = offsets[index as usize + 1] as usize;
                let mut acc = Vec3::ZERO;
                let mut prev = u32::MAX;
                for &other in &adj[start..end] {
                    if other == prev {
                        continue;
                    }
                    prev = other;
                    let (n, w) = face_nw[other as usize];
                    if mine.dot(n) >= CREASE_COS {
                        acc += n * w;
                    }
                }
                let len = acc.length();
                let normal = if len < 1e-8 { mine } else { acc / len };
                let p = mesh.vertices[index as usize];
                let n = normal.to_array();
                let o = corner * 9;
                out[o] = p[0];
                out[o + 1] = p[1];
                out[o + 2] = p[2];
                out[o + 3] = n[0];
                out[o + 4] = n[1];
                out[o + 5] = n[2];
                out[o + 6] = 1.0;
                out[o + 7] = 1.0;
                out[o + 8] = 1.0;
            }
        });
    tris
}

fn push_mesh_flat(tris: &mut Vec<f32>, mesh: &Mesh, color: [f32; 3]) {
    for tri in mesh.indices.chunks_exact(3) {
        let a = mesh.vertices[tri[0] as usize];
        let b = mesh.vertices[tri[1] as usize];
        let c = mesh.vertices[tri[2] as usize];
        let n = safe_normal(crate::mesh::face_normal(a, b, c));
        push_vert(tris, a, n, color);
        push_vert(tris, b, n, color);
        push_vert(tris, c, n, color);
    }
}

fn safe_normal(n: [f32; 3]) -> [f32; 3] {
    let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
    if len < 1e-8 {
        [0.0, 0.0, 1.0]
    } else {
        [n[0] / len, n[1] / len, n[2] / len]
    }
}

fn cap_quad_verts() -> Vec<f32> {
    let s = 20_000.0;
    let n = [0.0, 0.0, 1.0];
    let c = [1.0, 1.0, 1.0];
    let corners = [[-s, -s, 0.0], [s, -s, 0.0], [s, s, 0.0], [-s, s, 0.0]];
    let mut tris = Vec::new();
    for id in [0, 1, 2, 0, 2, 3] {
        push_vert(&mut tris, corners[id], n, c);
    }
    tris
}

fn push_vert(buf: &mut Vec<f32>, p: [f32; 3], n: [f32; 3], c: [f32; 3]) {
    buf.extend_from_slice(&[p[0], p[1], p[2], n[0], n[1], n[2], c[0], c[1], c[2]]);
}

fn push_bed(tris: &mut Vec<f32>, plate: Vec3) {
    let z = -0.04;
    let color = [0.16, 0.18, 0.21];
    let n = [0.0, 0.0, 1.0];
    let corners = [
        [0.0, 0.0, z],
        [plate.x, 0.0, z],
        [plate.x, plate.y, z],
        [0.0, plate.y, z],
    ];
    for id in [0, 1, 2, 0, 2, 3] {
        push_vert(tris, corners[id], n, color);
    }
}

fn push_plate_lines(lines: &mut Vec<f32>, plate: Vec3) {
    let grid = [0.28, 0.30, 0.33];
    let major = [0.42, 0.36, 0.24];
    let mut x = 0.0;
    while x <= plate.x + 0.01 {
        let color = if (x / 50.0).round() * 50.0 == x {
            major
        } else {
            grid
        };
        push_line(lines, [x, 0.0, 0.02], [x, plate.y, 0.02], color);
        x += 10.0;
    }
    let mut y = 0.0;
    while y <= plate.y + 0.01 {
        let color = if (y / 50.0).round() * 50.0 == y {
            major
        } else {
            grid
        };
        push_line(lines, [0.0, y, 0.02], [plate.x, y, 0.02], color);
        y += 10.0;
    }
    let edge = [0.86, 0.62, 0.22];
    push_box_lines(lines, Vec3::ZERO, Vec3::new(plate.x, plate.y, 0.0), edge);
}

fn push_box_lines(lines: &mut Vec<f32>, min: Vec3, max: Vec3, color: [f32; 3]) {
    let p = [
        [min.x, min.y, min.z],
        [max.x, min.y, min.z],
        [max.x, max.y, min.z],
        [min.x, max.y, min.z],
        [min.x, min.y, max.z],
        [max.x, min.y, max.z],
        [max.x, max.y, max.z],
        [min.x, max.y, max.z],
    ];
    let edges = [
        (0, 1),
        (1, 2),
        (2, 3),
        (3, 0),
        (4, 5),
        (5, 6),
        (6, 7),
        (7, 4),
        (0, 4),
        (1, 5),
        (2, 6),
        (3, 7),
    ];
    for (a, b) in edges {
        push_line(lines, p[a], p[b], color);
    }
}

fn push_line(lines: &mut Vec<f32>, a: [f32; 3], b: [f32; 3], color: [f32; 3]) {
    lines.extend_from_slice(&[a[0], a[1], a[2], color[0], color[1], color[2]]);
    lines.extend_from_slice(&[b[0], b[1], b[2], color[0], color[1], color[2]]);
}

pub fn colored_tris(mesh: &Mesh, color: [f32; 3]) -> Vec<f32> {
    let mut tris = Vec::new();
    push_mesh_flat(&mut tris, mesh, color);
    tris
}

// Solid shading follows the usual slicer path (PrusaSlicer / OrcaSlicer):
// transform the real triangle and interpolate the corner normal. A hard edge
// keeps a face normal, so a flat top does not blend into the wall under it.
// Two-sided so a hollow still reads when you look into it.
const VERT: &str = r#"
layout(location = 0) in vec3 a_pos;
layout(location = 1) in vec3 a_nrm;
layout(location = 2) in vec3 a_col;
uniform mat4 u_mvp;
uniform mat4 u_model;
uniform mat4 u_normal;
uniform vec3 u_color;
uniform float u_use_color;
uniform float u_depth_bias;
out vec3 v_nrm;
out vec3 v_col;
out vec3 v_pos;
void main() {
    v_nrm = mat3(u_normal) * a_nrm;
    v_col = mix(a_col, u_color, u_use_color);
    v_pos = (u_model * vec4(a_pos, 1.0)).xyz;
    gl_Position = u_mvp * vec4(a_pos, 1.0);
    // Pulls paint a fixed sliver toward the eye, so it wins over the face
    // it lies on without poking through faces in front at grazing angles.
    gl_Position.z -= u_depth_bias * gl_Position.w;
}
"#;

const FRAG: &str = r#"
in vec3 v_nrm;
in vec3 v_col;
in vec3 v_pos;
out vec4 out_color;
uniform vec3 u_light;
uniform vec3 u_fill;
uniform vec3 u_eye;
uniform float u_alpha;
uniform float u_show_overhang;
uniform float u_overhang_deg;
uniform float u_clip_on;
uniform float u_clip_z;
uniform float u_clip_lo;
void main() {
    if (u_clip_on > 0.5 && (v_pos.z > u_clip_z || v_pos.z < u_clip_lo)) {
        discard;
    }
    float len2 = dot(v_nrm, v_nrm);
    vec3 n = len2 > 1e-8 ? normalize(v_nrm) : vec3(0.0, 0.0, 1.0);
    if (!gl_FrontFacing) { n = -n; }
    vec3 light = normalize(u_light);
    float ndl = clamp(dot(n, light), 0.0, 1.0);
    float fill = clamp(dot(n, normalize(u_fill)), 0.0, 1.0);
    float shade = 0.50 + 0.44 * ndl + 0.10 * fill;
    vec3 view = normalize(u_eye - v_pos);
    vec3 half_dir = normalize(light + view);
    float spec = pow(clamp(dot(n, half_dir), 0.0, 1.0), 48.0);
    vec3 albedo = v_col;
    if (u_show_overhang > 0.5 && n.z < -0.02) {
        float slope = 90.0 - degrees(acos(clamp(-n.z, 0.0, 1.0)));
        if (slope + 0.05 >= u_overhang_deg) {
            albedo = mix(albedo, vec3(0.86, 0.24, 0.16), 0.82);
        }
    }
    out_color = vec4(albedo * shade + vec3(spec * 0.16), u_alpha);
}
"#;

const LINE_VERT: &str = r#"
layout(location = 0) in vec3 a_pos;
layout(location = 1) in vec3 a_col;
uniform mat4 u_mvp;
uniform float u_depth_bias;
out vec3 v_col;
void main() {
    v_col = a_col;
    gl_Position = u_mvp * vec4(a_pos, 1.0);
    gl_Position.z -= u_depth_bias * gl_Position.w;
}
"#;

/// Lines drawn as strips a set number of pixels wide: GL lines are one
/// pixel on most drivers. Each segment is two triangles; every corner
/// knows both ends, which end it sits at, and which side.
const WIDE_LINE_VERT: &str = r#"
layout(location = 0) in vec3 a_from;
layout(location = 1) in vec3 a_to;
layout(location = 2) in vec2 a_end;
layout(location = 3) in vec3 a_col;
uniform mat4 u_mvp;
uniform float u_depth_bias;
uniform vec2 u_px;
uniform float u_width;
out vec3 v_col;
void main() {
    v_col = a_col;
    vec4 from = u_mvp * vec4(a_from, 1.0);
    vec4 to = u_mvp * vec4(a_to, 1.0);
    from.w = max(from.w, 1e-5);
    to.w = max(to.w, 1e-5);
    vec2 dir = to.xy / to.w * u_px - from.xy / from.w * u_px;
    float len = length(dir);
    dir = len > 1e-6 ? dir / len : vec2(1.0, 0.0);
    vec2 across = vec2(-dir.y, dir.x);
    bool at_to = a_end.x > 0.5;
    vec4 p = at_to ? to : from;
    // Half the width to each side, and past each end so corners close.
    vec2 shift = (across * a_end.y + dir * (at_to ? 1.0 : -1.0)) * u_width / u_px;
    p.xy += shift * p.w;
    p.z -= u_depth_bias * p.w;
    gl_Position = p;
}
"#;

const LINE_FRAG: &str = r#"
in vec3 v_col;
out vec4 out_color;
void main() {
    out_color = vec4(v_col, 1.0);
}
"#;

struct Batch {
    vao: glow::VertexArray,
    vbo: glow::Buffer,
    count: i32,
}

struct MeshGpu {
    batches: Vec<Batch>,
}

struct ObjectGpu {
    id: u64,
    mesh_rev: u64,
    batches: Vec<Batch>,
    /// Paint drawn over the model, and the key it was uploaded for.
    overlay: Vec<Batch>,
    overlay_key: u64,
    model: Mat4,
    color: [f32; 3],
    z_min: f32,
    z_max: f32,
    negative: bool,
    assembly: u64,
    overhang_deg: f32,
}

struct SupportGpu {
    id: u64,
    key: u64,
    batches: Vec<Batch>,
    model: Mat4,
}

struct SolidLocs {
    mvp: Option<glow::UniformLocation>,
    model: Option<glow::UniformLocation>,
    normal: Option<glow::UniformLocation>,
    color: Option<glow::UniformLocation>,
    use_color: Option<glow::UniformLocation>,
    light: Option<glow::UniformLocation>,
    fill: Option<glow::UniformLocation>,
    eye: Option<glow::UniformLocation>,
    alpha: Option<glow::UniformLocation>,
    show_overhang: Option<glow::UniformLocation>,
    overhang_deg: Option<glow::UniformLocation>,
    clip_on: Option<glow::UniformLocation>,
    clip_z: Option<glow::UniformLocation>,
    clip_lo: Option<glow::UniformLocation>,
    depth_bias: Option<glow::UniformLocation>,
}

pub struct Renderer {
    program: glow::Program,
    line_program: glow::Program,
    locs: SolidLocs,
    line_mvp: Option<glow::UniformLocation>,
    line_bias: Option<glow::UniformLocation>,
    wide_program: glow::Program,
    wide_mvp: Option<glow::UniformLocation>,
    wide_bias: Option<glow::UniformLocation>,
    wide_px: Option<glow::UniformLocation>,
    wide_width: Option<glow::UniformLocation>,
    world: MeshGpu,
    bed: MeshGpu,
    world_gen: u64,
    objects: Vec<ObjectGpu>,
    supports: Vec<SupportGpu>,
    line_vao: glow::VertexArray,
    line_vbo: glow::Buffer,
    line_verts: i32,
    line_gen: u64,
    /// The frame's pins, as wide strips, uploaded with the lines.
    pin_vao: glow::VertexArray,
    pin_vbo: glow::Buffer,
    pin_verts: i32,
    /// How wide pins are drawn, in screen pixels.
    pub pin_px: f32,
    ghost: MeshGpu,
    /// The mesh check's marks: faces, their lines, and the key uploaded.
    marks: MeshGpu,
    mark_vao: glow::VertexArray,
    mark_vbo: glow::Buffer,
    mark_verts: i32,
    marks_key: u64,
    /// One huge quad on Z = 0. A cut draws it where the stencil says the
    /// model was sliced, so the face is a single polygon instead of strips.
    cap_quad: MeshGpu,
}

impl Renderer {
    pub fn new(gl: &glow::Context) -> Result<Self, String> {
        // SAFETY: called with egui's context as the app starts (rule 1). It
        // only compiles shaders and creates objects.
        unsafe {
            let program = link(gl, VERT, FRAG)?;
            let line_program = link(gl, LINE_VERT, LINE_FRAG)?;
            let wide_program = link(gl, WIDE_LINE_VERT, LINE_FRAG)?;
            let locs = SolidLocs {
                mvp: gl.get_uniform_location(program, "u_mvp"),
                model: gl.get_uniform_location(program, "u_model"),
                normal: gl.get_uniform_location(program, "u_normal"),
                color: gl.get_uniform_location(program, "u_color"),
                use_color: gl.get_uniform_location(program, "u_use_color"),
                light: gl.get_uniform_location(program, "u_light"),
                fill: gl.get_uniform_location(program, "u_fill"),
                eye: gl.get_uniform_location(program, "u_eye"),
                alpha: gl.get_uniform_location(program, "u_alpha"),
                show_overhang: gl.get_uniform_location(program, "u_show_overhang"),
                overhang_deg: gl.get_uniform_location(program, "u_overhang_deg"),
                clip_on: gl.get_uniform_location(program, "u_clip_on"),
                clip_z: gl.get_uniform_location(program, "u_clip_z"),
                clip_lo: gl.get_uniform_location(program, "u_clip_lo"),
                depth_bias: gl.get_uniform_location(program, "u_depth_bias"),
            };
            let line_mvp = gl.get_uniform_location(line_program, "u_mvp");
            let line_bias = gl.get_uniform_location(line_program, "u_depth_bias");
            let wide_mvp = gl.get_uniform_location(wide_program, "u_mvp");
            let wide_bias = gl.get_uniform_location(wide_program, "u_depth_bias");
            let wide_px = gl.get_uniform_location(wide_program, "u_px");
            let wide_width = gl.get_uniform_location(wide_program, "u_width");
            let mark_vao = gl.create_vertex_array().map_err(|e| e.to_string())?;
            let mark_vbo = gl.create_buffer().map_err(|e| e.to_string())?;
            let line_vao = gl.create_vertex_array().map_err(|e| e.to_string())?;
            let line_vbo = gl.create_buffer().map_err(|e| e.to_string())?;
            let pin_vao = gl.create_vertex_array().map_err(|e| e.to_string())?;
            let pin_vbo = gl.create_buffer().map_err(|e| e.to_string())?;
            let mut cap_quad = MeshGpu {
                batches: Vec::new(),
            };
            upload_mesh(gl, &mut cap_quad.batches, &cap_quad_verts());
            Ok(Self {
                program,
                line_program,
                locs,
                line_mvp,
                line_bias,
                wide_program,
                wide_mvp,
                wide_bias,
                wide_px,
                wide_width,
                world: MeshGpu {
                    batches: Vec::new(),
                },
                bed: MeshGpu {
                    batches: Vec::new(),
                },
                world_gen: u64::MAX,
                objects: Vec::new(),
                supports: Vec::new(),
                line_vao,
                line_vbo,
                line_verts: 0,
                line_gen: u64::MAX,
                pin_vao,
                pin_vbo,
                pin_verts: 0,
                pin_px: 2.5,
                ghost: MeshGpu {
                    batches: Vec::new(),
                },
                marks: MeshGpu {
                    batches: Vec::new(),
                },
                mark_vao,
                mark_vbo,
                mark_verts: 0,
                marks_key: 0,
                cap_quad,
            })
        }
    }

    pub fn sync(&mut self, gl: &glow::Context, frame: &PlateFrame) {
        if frame.world_gen != self.world_gen {
            upload_mesh(gl, &mut self.world.batches, &frame.world);
            upload_mesh(gl, &mut self.bed.batches, &frame.bed);
            self.world_gen = frame.world_gen;
        }
        if frame.line_gen != self.line_gen {
            upload_attrib(
                gl,
                self.line_vao,
                self.line_vbo,
                &frame.lines,
                6,
                &[(0, 3, 0), (1, 3, 3)],
            );
            self.line_verts = (frame.lines.len() / 6) as i32;
            let strips = wide_lines(&frame.pins);
            upload_attrib(
                gl,
                self.pin_vao,
                self.pin_vbo,
                &strips,
                WIDE_FLOATS,
                &[(0, 3, 0), (1, 3, 3), (2, 2, 6), (3, 3, 8)],
            );
            self.pin_verts = (strips.len() / WIDE_FLOATS as usize) as i32;
            self.line_gen = frame.line_gen;
        }
        self.sync_objects(gl, frame);
        self.sync_supports(gl, frame);
    }

    fn sync_objects(&mut self, gl: &glow::Context, frame: &PlateFrame) {
        let mut next = Vec::with_capacity(frame.objects.len());
        for obj in &frame.objects {
            if obj.local.is_empty() {
                continue;
            }
            if let Some(i) = self.objects.iter().position(|gpu| gpu.id == obj.id) {
                let mut gpu = self.objects.swap_remove(i);
                if gpu.mesh_rev != obj.mesh_rev {
                    upload_mesh(gl, &mut gpu.batches, &obj.local);
                    gpu.mesh_rev = obj.mesh_rev;
                }
                sync_overlay(gl, &mut gpu, obj.overlay.as_ref());
                gpu.model = obj.model;
                gpu.color = obj.color;
                gpu.z_min = obj.z_min;
                gpu.z_max = obj.z_max;
                gpu.negative = obj.negative;
                gpu.assembly = obj.assembly;
                gpu.overhang_deg = obj.overhang_deg;
                next.push(gpu);
            } else {
                let mut batches = Vec::new();
                upload_mesh(gl, &mut batches, &obj.local);
                let mut gpu = ObjectGpu {
                    id: obj.id,
                    mesh_rev: obj.mesh_rev,
                    batches,
                    overlay: Vec::new(),
                    overlay_key: 0,
                    model: obj.model,
                    color: obj.color,
                    z_min: obj.z_min,
                    z_max: obj.z_max,
                    negative: obj.negative,
                    assembly: obj.assembly,
                    overhang_deg: obj.overhang_deg,
                };
                sync_overlay(gl, &mut gpu, obj.overlay.as_ref());
                next.push(gpu);
            }
        }
        for gpu in &self.objects {
            drop_batches(gl, &gpu.batches);
            drop_batches(gl, &gpu.overlay);
        }
        self.objects = next;
    }

    fn sync_supports(&mut self, gl: &glow::Context, frame: &PlateFrame) {
        let mut next = Vec::with_capacity(frame.supports.len());
        for piece in &frame.supports {
            if piece.tris.is_empty() {
                continue;
            }
            if let Some(i) = self.supports.iter().position(|gpu| gpu.id == piece.id) {
                let mut gpu = self.supports.swap_remove(i);
                if gpu.key != piece.key {
                    upload_mesh(gl, &mut gpu.batches, &piece.tris);
                    gpu.key = piece.key;
                }
                gpu.model = piece.model;
                next.push(gpu);
            } else {
                let mut batches = Vec::new();
                upload_mesh(gl, &mut batches, &piece.tris);
                next.push(SupportGpu {
                    id: piece.id,
                    key: piece.key,
                    batches,
                    model: piece.model,
                });
            }
        }
        for gpu in &self.supports {
            drop_batches(gl, &gpu.batches);
        }
        self.supports = next;
    }

    #[allow(clippy::too_many_arguments)]
    pub fn paint(
        &mut self,
        gl: &glow::Context,
        camera: &Camera,
        aspect: f32,
        show_overhangs: bool,
        clip: Option<(f32, f32)>,
        ghost: &[f32],
        marks: Option<&MarkFrame>,
    ) {
        self.sync_marks(gl, marks);
        // SAFETY: runs in egui's paint callback (rule 1), and each draw count
        // here was set from its upload (rule 2).
        unsafe {
            let vp = camera.view_proj(aspect);
            let eye = camera.eye();
            gl.disable(glow::CULL_FACE);
            gl.disable(glow::BLEND);
            gl.enable(glow::DEPTH_TEST);
            gl.depth_func(glow::LEQUAL);
            gl.depth_mask(true);
            gl.clear_depth_f32(1.0);
            gl.clear_stencil(0);
            gl.front_face(glow::CCW);
            gl.disable(glow::POLYGON_OFFSET_FILL);
            gl.clear_color(0.11, 0.12, 0.14, 1.0);
            gl.clear(glow::COLOR_BUFFER_BIT | glow::DEPTH_BUFFER_BIT | glow::STENCIL_BUFFER_BIT);
            gl.use_program(Some(self.program));
            gl.uniform_3_f32(self.locs.light.as_ref(), 0.35, -0.25, 0.90);
            gl.uniform_3_f32(self.locs.fill.as_ref(), -0.4, 0.6, 0.2);
            gl.uniform_3_f32(self.locs.eye.as_ref(), eye.x, eye.y, eye.z);
            gl.uniform_1_f32(self.locs.show_overhang.as_ref(), 0.0);
            gl.uniform_1_f32(self.locs.depth_bias.as_ref(), 0.0);
            gl.uniform_1_f32(self.locs.overhang_deg.as_ref(), 45.0);
            let (clip_lo, clip_hi) = clip.unwrap_or((0.0, 0.0));
            gl.uniform_1_f32(self.locs.clip_on.as_ref(), 0.0);
            gl.uniform_1_f32(self.locs.clip_lo.as_ref(), clip_lo);
            gl.uniform_1_f32(self.locs.clip_z.as_ref(), clip_hi);
            let under = camera.under_bed();
            if !under {
                self.draw_solid(
                    gl,
                    &self.bed.batches,
                    Mat4::IDENTITY,
                    [1.0, 1.0, 1.0],
                    0.0,
                    1.0,
                    vp,
                );
            }
            self.draw_solid(
                gl,
                &self.world.batches,
                Mat4::IDENTITY,
                [1.0, 1.0, 1.0],
                0.0,
                1.0,
                vp,
            );
            if clip.is_some() {
                gl.uniform_1_f32(self.locs.clip_on.as_ref(), 1.0);
            }
            for piece in &self.supports {
                self.draw_solid(
                    gl,
                    &piece.batches,
                    piece.model,
                    [1.0, 1.0, 1.0],
                    0.0,
                    1.0,
                    vp,
                );
            }
            if show_overhangs {
                gl.uniform_1_f32(self.locs.show_overhang.as_ref(), 1.0);
            }
            for obj in &self.objects {
                if obj.negative {
                    continue;
                }
                // Each model shows the overhangs its own supports would.
                gl.uniform_1_f32(self.locs.overhang_deg.as_ref(), obj.overhang_deg);
                self.draw_solid(gl, &obj.batches, obj.model, obj.color, 1.0, 1.0, vp);
            }
            gl.uniform_1_f32(self.locs.show_overhang.as_ref(), 0.0);
            // Paint sits on the surface it was laid on: pulled a hair toward
            // the eye so it wins the depth test, and blended so the shading
            // of a pressed-in texture still reads through. The near plane
            // follows the camera distance, so this bias is about a
            // thousandth of the view distance wherever the camera is.
            if self.objects.iter().any(|obj| !obj.overlay.is_empty()) {
                gl.uniform_1_f32(self.locs.depth_bias.as_ref(), 1.6e-5);
                gl.enable(glow::BLEND);
                gl.blend_func(glow::SRC_ALPHA, glow::ONE_MINUS_SRC_ALPHA);
                for obj in &self.objects {
                    if !obj.overlay.is_empty() {
                        self.draw_solid(gl, &obj.overlay, obj.model, obj.color, 0.0, 0.82, vp);
                    }
                }
                gl.disable(glow::BLEND);
                gl.uniform_1_f32(self.locs.depth_bias.as_ref(), 0.0);
            }
            if let Some(marks) = marks
                && !self.marks.batches.is_empty()
            {
                // On the surface, then faintly through whatever is in front.
                gl.uniform_1_f32(self.locs.depth_bias.as_ref(), 2.4e-5);
                gl.enable(glow::BLEND);
                gl.blend_func(glow::SRC_ALPHA, glow::ONE_MINUS_SRC_ALPHA);
                gl.depth_mask(false);
                self.draw_solid(
                    gl,
                    &self.marks.batches,
                    marks.model,
                    [1.0; 3],
                    0.0,
                    0.85,
                    vp,
                );
                gl.depth_func(glow::GREATER);
                self.draw_solid(gl, &self.marks.batches, marks.model, [1.0; 3], 0.0, 0.3, vp);
                gl.depth_func(glow::LEQUAL);
                gl.depth_mask(true);
                gl.disable(glow::BLEND);
                gl.uniform_1_f32(self.locs.depth_bias.as_ref(), 0.0);
            }
            let mut any_negative = false;
            for obj in &self.objects {
                if obj.negative {
                    any_negative = true;
                    break;
                }
            }
            if any_negative {
                gl.enable(glow::BLEND);
                gl.blend_func(glow::SRC_ALPHA, glow::ONE_MINUS_SRC_ALPHA);
                gl.depth_mask(false);
                for obj in &self.objects {
                    if obj.negative {
                        self.draw_solid(gl, &obj.batches, obj.model, obj.color, 1.0, 0.42, vp);
                    }
                }
                gl.depth_func(glow::GREATER);
                for obj in &self.objects {
                    if obj.negative {
                        self.draw_solid(gl, &obj.batches, obj.model, obj.color, 1.0, 0.18, vp);
                    }
                }
                gl.depth_func(glow::LEQUAL);
                gl.depth_mask(true);
                gl.disable(glow::BLEND);
            }
            gl.uniform_1_f32(self.locs.clip_on.as_ref(), 0.0);
            if let Some((lo, hi)) = clip {
                self.draw_section_caps(gl, lo, hi, eye.z, vp);
            }
            if !ghost.is_empty() {
                upload_mesh(gl, &mut self.ghost.batches, ghost);
                gl.enable(glow::BLEND);
                gl.blend_func(glow::SRC_ALPHA, glow::ONE_MINUS_SRC_ALPHA);
                gl.depth_mask(false);
                gl.depth_func(glow::LEQUAL);
                self.draw_solid(
                    gl,
                    &self.ghost.batches,
                    Mat4::IDENTITY,
                    [1.0, 1.0, 1.0],
                    0.0,
                    0.55,
                    vp,
                );
                gl.depth_func(glow::GREATER);
                self.draw_solid(
                    gl,
                    &self.ghost.batches,
                    Mat4::IDENTITY,
                    [1.0, 1.0, 1.0],
                    0.0,
                    0.28,
                    vp,
                );
                gl.depth_func(glow::LEQUAL);
                gl.depth_mask(true);
                gl.disable(glow::BLEND);
            }
            if under {
                gl.enable(glow::BLEND);
                gl.blend_func(glow::SRC_ALPHA, glow::ONE_MINUS_SRC_ALPHA);
                gl.depth_mask(false);
                self.draw_solid(
                    gl,
                    &self.bed.batches,
                    Mat4::IDENTITY,
                    [1.0, 1.0, 1.0],
                    0.0,
                    0.16,
                    vp,
                );
                gl.depth_mask(true);
                gl.disable(glow::BLEND);
            }
            gl.use_program(Some(self.line_program));
            gl.uniform_matrix_4_f32_slice(self.line_mvp.as_ref(), false, vp.as_ref());
            gl.uniform_1_f32(self.line_bias.as_ref(), 0.0);
            gl.bind_vertex_array(Some(self.line_vao));
            gl.draw_arrays(glow::LINES, 0, self.line_verts);
            if self.pin_verts > 0 {
                let mut view = [0i32; 4];
                gl.get_parameter_i32_slice(glow::VIEWPORT, &mut view);
                gl.use_program(Some(self.wide_program));
                gl.uniform_matrix_4_f32_slice(self.wide_mvp.as_ref(), false, vp.as_ref());
                gl.uniform_1_f32(self.wide_bias.as_ref(), 4e-5);
                gl.uniform_2_f32(
                    self.wide_px.as_ref(),
                    view[2].max(1) as f32,
                    view[3].max(1) as f32,
                );
                gl.uniform_1_f32(self.wide_width.as_ref(), self.pin_px.max(1.0));
                gl.bind_vertex_array(Some(self.pin_vao));
                gl.draw_arrays(glow::TRIANGLES, 0, self.pin_verts);
                // Behind a model a pin still shows, at a half.
                gl.enable(glow::BLEND);
                gl.blend_color(0.0, 0.0, 0.0, 0.5);
                gl.blend_func(glow::CONSTANT_ALPHA, glow::ONE_MINUS_CONSTANT_ALPHA);
                gl.depth_mask(false);
                gl.depth_func(glow::GREATER);
                gl.draw_arrays(glow::TRIANGLES, 0, self.pin_verts);
                gl.depth_func(glow::LEQUAL);
                gl.depth_mask(true);
                gl.disable(glow::BLEND);
            }
            if let Some(marks) = marks
                && self.mark_verts > 0
            {
                let mut view = [0i32; 4];
                gl.get_parameter_i32_slice(glow::VIEWPORT, &mut view);
                let mvp = vp * marks.model;
                gl.use_program(Some(self.wide_program));
                gl.uniform_matrix_4_f32_slice(self.wide_mvp.as_ref(), false, mvp.as_ref());
                gl.uniform_1_f32(self.wide_bias.as_ref(), 4e-5);
                gl.uniform_2_f32(
                    self.wide_px.as_ref(),
                    view[2].max(1) as f32,
                    view[3].max(1) as f32,
                );
                gl.uniform_1_f32(self.wide_width.as_ref(), marks.line_px.max(1.0));
                gl.bind_vertex_array(Some(self.mark_vao));
                gl.draw_arrays(glow::TRIANGLES, 0, self.mark_verts);
                // Lines behind the model show through at a third.
                gl.enable(glow::BLEND);
                gl.blend_color(0.0, 0.0, 0.0, 0.35);
                gl.blend_func(glow::CONSTANT_ALPHA, glow::ONE_MINUS_CONSTANT_ALPHA);
                gl.depth_mask(false);
                gl.depth_func(glow::GREATER);
                gl.draw_arrays(glow::TRIANGLES, 0, self.mark_verts);
                gl.depth_func(glow::LEQUAL);
                gl.depth_mask(true);
                gl.disable(glow::BLEND);
            }
            gl.bind_vertex_array(None);
            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::STENCIL_TEST);
            gl.disable(glow::CULL_FACE);
            gl.color_mask(true, true, true, true);
        }
    }

    /// Fill each visible section cut using winding-invariant even-odd parity stenciling.
    ///
    /// Every triangle fragment on the kept side of the cut plane inverts the stencil
    /// (with culling and depth test off). Uncut closed shells cross an even number of
    /// times (stencil = 0) regardless of CW/CCW winding, while sliced cross-sections
    /// cross an odd number of times (stencil != 0). Each cap only draws when the camera
    /// is on the cut-facing side of that plane.
    fn draw_section_caps(
        &self,
        gl: &glow::Context,
        clip_lo: f32,
        clip_hi: f32,
        eye_z: f32,
        vp: Mat4,
    ) {
        // SAFETY: called from `paint` (rule 1). It draws only through
        // `draw_solid` (rule 2).
        unsafe {
            let planes = [
                (-1.0e6, clip_hi, clip_hi, eye_z >= clip_hi),
                (clip_lo, 1.0e6, clip_lo, eye_z <= clip_lo),
            ];
            gl.enable(glow::STENCIL_TEST);
            gl.stencil_mask(0xff);
            let mut groups: Vec<(u64, Vec<usize>)> = Vec::new();
            for (i, obj) in self.objects.iter().enumerate() {
                if let Some(group) = groups.iter_mut().find(|group| group.0 == obj.assembly) {
                    group.1.push(i);
                } else {
                    groups.push((obj.assembly, vec![i]));
                }
            }
            for (_, members) in groups {
                let mut positives = Vec::new();
                let mut negatives = Vec::new();
                for index in members {
                    if self.objects[index].negative {
                        negatives.push(index);
                    } else {
                        positives.push(index);
                    }
                }
                if positives.is_empty() {
                    continue;
                }
                let mut z_min = f32::MAX;
                let mut z_max = f32::MIN;
                for index in &positives {
                    z_min = z_min.min(self.objects[*index].z_min);
                    z_max = z_max.max(self.objects[*index].z_max);
                }
                let color = self.objects[positives[0]].color;
                for (lo, hi, z, facing_camera) in planes {
                    if !facing_camera || z <= z_min + 0.03 || z >= z_max - 0.03 {
                        continue;
                    }
                    gl.clear_stencil(0);
                    gl.clear(glow::STENCIL_BUFFER_BIT);
                    gl.color_mask(false, false, false, false);
                    gl.depth_mask(false);
                    gl.disable(glow::DEPTH_TEST);
                    gl.disable(glow::CULL_FACE);
                    gl.stencil_func(glow::ALWAYS, 0, 0xff);
                    gl.stencil_op(glow::INVERT, glow::INVERT, glow::INVERT);
                    gl.uniform_1_f32(self.locs.clip_on.as_ref(), 1.0);
                    gl.uniform_1_f32(self.locs.clip_lo.as_ref(), lo);
                    gl.uniform_1_f32(self.locs.clip_z.as_ref(), hi);
                    gl.uniform_1_f32(self.locs.show_overhang.as_ref(), 0.0);

                    for index in &positives {
                        let obj = &self.objects[*index];
                        self.draw_solid(gl, &obj.batches, obj.model, obj.color, 1.0, 1.0, vp);
                    }
                    for index in &negatives {
                        let obj = &self.objects[*index];
                        self.draw_solid(gl, &obj.batches, obj.model, obj.color, 1.0, 1.0, vp);
                    }

                    gl.color_mask(true, true, true, true);
                    gl.depth_mask(true);
                    gl.enable(glow::DEPTH_TEST);
                    gl.depth_func(glow::LEQUAL);
                    gl.disable(glow::CULL_FACE);
                    gl.uniform_1_f32(self.locs.clip_on.as_ref(), 0.0);
                    gl.stencil_func(glow::NOTEQUAL, 0, 0xff);
                    gl.stencil_op(glow::KEEP, glow::KEEP, glow::KEEP);
                    let model = Mat4::from_translation(Vec3::new(0.0, 0.0, z));
                    self.draw_solid(gl, &self.cap_quad.batches, model, color, 1.0, 1.0, vp);
                }
            }
            if !self.supports.is_empty() {
                let support_cap_color = [0.22, 0.55, 0.52];
                for (lo, hi, z, facing_camera) in planes {
                    if !facing_camera || z <= 0.03 || z >= 1.0e5 {
                        continue;
                    }
                    gl.clear_stencil(0);
                    gl.clear(glow::STENCIL_BUFFER_BIT);
                    gl.color_mask(false, false, false, false);
                    gl.depth_mask(false);
                    gl.disable(glow::DEPTH_TEST);
                    gl.disable(glow::CULL_FACE);
                    gl.stencil_func(glow::ALWAYS, 0, 0xff);
                    gl.stencil_op(glow::INVERT, glow::INVERT, glow::INVERT);
                    gl.uniform_1_f32(self.locs.clip_on.as_ref(), 1.0);
                    gl.uniform_1_f32(self.locs.clip_lo.as_ref(), lo);
                    gl.uniform_1_f32(self.locs.clip_z.as_ref(), hi);
                    gl.uniform_1_f32(self.locs.show_overhang.as_ref(), 0.0);

                    for piece in &self.supports {
                        self.draw_solid(
                            gl,
                            &piece.batches,
                            piece.model,
                            [1.0, 1.0, 1.0],
                            0.0,
                            1.0,
                            vp,
                        );
                    }

                    gl.color_mask(true, true, true, true);
                    gl.depth_mask(true);
                    gl.enable(glow::DEPTH_TEST);
                    gl.depth_func(glow::LEQUAL);
                    gl.disable(glow::CULL_FACE);
                    gl.uniform_1_f32(self.locs.clip_on.as_ref(), 0.0);
                    gl.stencil_func(glow::NOTEQUAL, 0, 0xff);
                    gl.stencil_op(glow::KEEP, glow::KEEP, glow::KEEP);
                    let model = Mat4::from_translation(Vec3::new(0.0, 0.0, z));
                    self.draw_solid(
                        gl,
                        &self.cap_quad.batches,
                        model,
                        support_cap_color,
                        1.0,
                        1.0,
                        vp,
                    );
                }
            }
            gl.disable(glow::STENCIL_TEST);
            gl.disable(glow::CULL_FACE);
            gl.color_mask(true, true, true, true);
            gl.depth_mask(true);
            gl.enable(glow::DEPTH_TEST);
            gl.stencil_op(glow::KEEP, glow::KEEP, glow::KEEP);
            gl.stencil_func(glow::ALWAYS, 0, 0xff);
            gl.uniform_1_f32(self.locs.clip_on.as_ref(), 0.0);
        }
    }

    /// Uploads the marks when they change, and lets them go when gone.
    fn sync_marks(&mut self, gl: &glow::Context, marks: Option<&MarkFrame>) {
        match marks {
            Some(marks) if marks.key != self.marks_key => {
                upload_mesh(gl, &mut self.marks.batches, &marks.tris);
                let strips = wide_lines(&marks.lines);
                upload_attrib(
                    gl,
                    self.mark_vao,
                    self.mark_vbo,
                    &strips,
                    WIDE_FLOATS,
                    &[(0, 3, 0), (1, 3, 3), (2, 2, 6), (3, 3, 8)],
                );
                self.mark_verts = (strips.len() / WIDE_FLOATS as usize) as i32;
                self.marks_key = marks.key;
            }
            Some(_) => {}
            None if self.marks_key != 0 => {
                drop_batches(gl, &self.marks.batches);
                self.marks.batches.clear();
                self.mark_verts = 0;
                self.marks_key = 0;
            }
            None => {}
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_solid(
        &self,
        gl: &glow::Context,
        batches: &[Batch],
        model: Mat4,
        color: [f32; 3],
        use_color: f32,
        alpha: f32,
        vp: Mat4,
    ) {
        // SAFETY: called from `paint` (rule 1). Each batch's count is the
        // number of vertices `upload_mesh` sent it (rule 2).
        unsafe {
            let mvp = vp * model;
            let normal = normal_matrix(model);
            gl.uniform_matrix_4_f32_slice(self.locs.mvp.as_ref(), false, mvp.as_ref());
            gl.uniform_matrix_4_f32_slice(self.locs.model.as_ref(), false, model.as_ref());
            gl.uniform_matrix_4_f32_slice(self.locs.normal.as_ref(), false, normal.as_ref());
            gl.uniform_3_f32(self.locs.color.as_ref(), color[0], color[1], color[2]);
            gl.uniform_1_f32(self.locs.use_color.as_ref(), use_color);
            gl.uniform_1_f32(self.locs.alpha.as_ref(), alpha);
            for batch in batches {
                gl.bind_vertex_array(Some(batch.vao));
                gl.draw_arrays(glow::TRIANGLES, 0, batch.count);
            }
        }
    }

    pub fn destroy(&self, gl: &glow::Context) {
        // SAFETY: called with egui's context as the app closes (rule 1),
        // after the last frame is drawn.
        unsafe {
            gl.delete_program(self.program);
            gl.delete_program(self.line_program);
            gl.delete_program(self.wide_program);
            gl.delete_vertex_array(self.mark_vao);
            gl.delete_buffer(self.mark_vbo);
            gl.delete_vertex_array(self.pin_vao);
            gl.delete_buffer(self.pin_vbo);
            drop_batches(gl, &self.marks.batches);
            drop_batches(gl, &self.world.batches);
            drop_batches(gl, &self.bed.batches);
            for obj in &self.objects {
                drop_batches(gl, &obj.batches);
            }
            for piece in &self.supports {
                drop_batches(gl, &piece.batches);
            }
            drop_batches(gl, &self.ghost.batches);
            drop_batches(gl, &self.cap_quad.batches);
            gl.delete_vertex_array(self.line_vao);
            gl.delete_buffer(self.line_vbo);
        }
    }
}

fn normal_matrix(model: Mat4) -> Mat4 {
    let m = Mat3::from_mat4(model);
    if m.determinant().abs() < 1e-8 {
        return Mat4::IDENTITY;
    }
    Mat4::from_mat3(m.inverse().transpose())
}

const CHUNK_VERTS: usize = 600_000;

/// Sends a model's paint to the GPU when it changed, or drops it.
fn sync_overlay(gl: &glow::Context, gpu: &mut ObjectGpu, overlay: Option<&(u64, Arc<Vec<f32>>)>) {
    match overlay {
        Some((key, tris)) if *key != gpu.overlay_key => {
            upload_mesh(gl, &mut gpu.overlay, tris);
            gpu.overlay_key = *key;
        }
        Some(_) => {}
        None if gpu.overlay_key != 0 => {
            drop_batches(gl, &gpu.overlay);
            gpu.overlay.clear();
            gpu.overlay_key = 0;
        }
        None => {}
    }
}

fn upload_mesh(gl: &glow::Context, batches: &mut Vec<Batch>, data: &[f32]) {
    let vert_count = data.len() / 9;
    let chunks = if vert_count == 0 {
        0
    } else {
        vert_count.div_ceil(CHUNK_VERTS)
    };
    // SAFETY: rule 1 holds for every caller. Each batch's count is set from
    // the vertices it is sent (rule 2).
    unsafe {
        while batches.len() > chunks {
            if let Some(batch) = batches.pop() {
                gl.delete_vertex_array(batch.vao);
                gl.delete_buffer(batch.vbo);
            }
        }
        while batches.len() < chunks {
            let Ok(vao) = gl.create_vertex_array() else {
                break;
            };
            let Ok(vbo) = gl.create_buffer() else {
                gl.delete_vertex_array(vao);
                break;
            };
            batches.push(Batch { vao, vbo, count: 0 });
        }
        for (i, batch) in batches.iter_mut().enumerate() {
            let start = i * CHUNK_VERTS;
            let end = ((i + 1) * CHUNK_VERTS).min(vert_count);
            upload_attrib_usage(
                gl,
                batch.vao,
                batch.vbo,
                &data[start * 9..end * 9],
                9,
                &[(0, 3, 0), (1, 3, 3), (2, 3, 6)],
                glow::STATIC_DRAW,
            );
            batch.count = (end - start) as i32;
        }
    }
}

fn drop_batches(gl: &glow::Context, batches: &[Batch]) {
    // SAFETY: rule 1 holds for every caller.
    unsafe {
        for batch in batches {
            gl.delete_vertex_array(batch.vao);
            gl.delete_buffer(batch.vbo);
        }
    }
}

/// Sends vertices that change often: lines, pins and marks.
fn upload_attrib(
    gl: &glow::Context,
    vao: glow::VertexArray,
    vbo: glow::Buffer,
    data: &[f32],
    stride_floats: i32,
    attrs: &[(u32, i32, i32)],
) {
    upload_attrib_usage(gl, vao, vbo, data, stride_floats, attrs, glow::DYNAMIC_DRAW);
}

/// Sends `data` to `vbo` and describes its vertices to `vao`. Each vertex is
/// `stride_floats` long, and `attrs` gives (location, floats, offset in
/// floats) for each of its attributes. The caller sets its draw count from
/// `data`.
fn upload_attrib_usage(
    gl: &glow::Context,
    vao: glow::VertexArray,
    vbo: glow::Buffer,
    data: &[f32],
    stride_floats: i32,
    attrs: &[(u32, i32, i32)],
    usage: u32,
) {
    debug_assert!(
        attrs
            .iter()
            .all(|&(_, floats, offset)| offset + floats <= stride_floats),
        "a vertex attribute runs past the end of its vertex"
    );
    // SAFETY: rule 1 holds for every caller, and `vao` and `vbo` belong to
    // this context. Each caller sets its draw count from `data` (rule 2).
    unsafe {
        gl.bind_vertex_array(Some(vao));
        gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
        gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, bytemuck::cast_slice(data), usage);
        let stride = stride_floats * 4;
        for &(index, size, offset_floats) in attrs {
            gl.enable_vertex_attrib_array(index);
            gl.vertex_attrib_pointer_f32(
                index,
                size,
                glow::FLOAT,
                false,
                stride,
                offset_floats * 4,
            );
        }
    }
}

fn link(gl: &glow::Context, vert: &str, frag: &str) -> Result<glow::Program, String> {
    link_stages(
        gl,
        &[(glow::VERTEX_SHADER, vert), (glow::FRAGMENT_SHADER, frag)],
    )
}

fn link_stages(gl: &glow::Context, stages: &[(u32, &str)]) -> Result<glow::Program, String> {
    // SAFETY: called from `Renderer::new` (rule 1). It only compiles and
    // links shaders.
    unsafe {
        let program = gl.create_program().map_err(|e| e.to_string())?;
        let header = if cfg!(target_os = "android") {
            "#version 300 es\nprecision highp float;\nprecision highp int;\n"
        } else {
            "#version 330\n"
        };
        for &(kind, src) in stages {
            let shader = gl.create_shader(kind).map_err(|e| e.to_string())?;
            gl.shader_source(shader, &format!("{header}{src}"));
            gl.compile_shader(shader);
            if !gl.get_shader_compile_status(shader) {
                let log = gl.get_shader_info_log(shader);
                gl.delete_shader(shader);
                gl.delete_program(program);
                return Err(format!("shader: {log}"));
            }
            gl.attach_shader(program, shader);
            // Kept by the program for as long as it needs it.
            gl.delete_shader(shader);
        }
        gl.link_program(program);
        if !gl.get_program_link_status(program) {
            let log = gl.get_program_info_log(program);
            gl.delete_program(program);
            return Err(log);
        }
        Ok(program)
    }
}

pub type SharedRenderer = Arc<std::sync::Mutex<Renderer>>;

#[cfg(test)]
mod tests {
    use super::{Camera, local_tris};
    use glam::Vec3;

    #[test]
    fn a_big_mesh_keeps_its_square_edges() {
        // Two sides of a block that share an edge along Y, split finely
        // enough to be shaded as a sculpt.
        let n = 230u32;
        let mut mesh = crate::mesh::Mesh::empty();
        let at = |i: u32, j: u32| i * (n + 1) + j;
        for i in 0..=2 * n {
            for j in 0..=n {
                let (x, z) = if i <= n { (i, 0) } else { (n, i - n) };
                mesh.vertices.push([x as f32, j as f32, -(z as f32)]);
            }
        }
        for i in 0..2 * n {
            for j in 0..n {
                let (a, b, c, d) = (at(i, j), at(i + 1, j), at(i + 1, j + 1), at(i, j + 1));
                mesh.indices.extend([a, b, c, a, c, d]);
            }
        }
        assert!(mesh.indices.len() / 3 > super::SMOOTH_FAST_FACES);
        for corner in super::local_tris(&mesh).chunks_exact(9) {
            let square = corner[3].abs().max(corner[5].abs());
            assert!(square > 0.999, "{corner:?}");
        }
    }

    #[test]
    fn multi_select_draws_bounding_box_for_every_selected_model() {
        use super::{Document, PlateView, Selection, ViewCache};
        use std::collections::HashSet;
        let mut doc = Document::new();
        let plate = Vec3::new(200.0, 120.0, 200.0);
        let a = doc.add_mesh(
            "A".into(),
            crate::mesh::box_mesh([0.0; 3], [10.0, 10.0, 10.0]),
        );
        let b = doc.add_mesh(
            "B".into(),
            crate::mesh::box_mesh([0.0; 3], [12.0, 12.0, 12.0]),
        );
        let c = doc.add_mesh(
            "C".into(),
            crate::mesh::box_mesh([0.0; 3], [14.0, 14.0, 14.0]),
        );
        doc.object_mut(a).unwrap().position = Vec3::new(40.0, 60.0, 0.0);
        doc.object_mut(b).unwrap().position = Vec3::new(100.0, 60.0, 0.0);
        doc.object_mut(c).unwrap().position = Vec3::new(160.0, 60.0, 0.0);
        let mut cache = ViewCache::new();
        let view = PlateView::default();
        let hidden = HashSet::new();

        let single = cache.frame(
            &doc,
            plate,
            Selection::Object(a),
            &HashSet::new(),
            &HashSet::new(),
            &view,
            &hidden,
            false,
        );
        let mut picked = HashSet::new();
        picked.insert(a);
        picked.insert(b);
        picked.insert(c);
        let all = cache.frame(
            &doc,
            plate,
            Selection::Object(a),
            &picked,
            &HashSet::new(),
            &view,
            &hidden,
            false,
        );

        // Each bounding box pushes 12 edges * 2 vertices * 6 floats = 144 floats.
        assert_eq!(all.lines.len(), single.lines.len() + 2 * 144);
        assert_ne!(all.line_gen, single.line_gen);
        for obj in &all.objects {
            assert_eq!(
                obj.color,
                [0.93, 0.78, 0.52],
                "all selected models should highlight"
            );
        }
    }

    #[test]
    fn orbit_can_drop_below_the_bed() {
        let mut cam = Camera::looking_at_plate(Vec3::new(200.0, 120.0, 200.0));
        assert!(!cam.under_bed());
        cam.pitch = -35.0;
        assert!(cam.under_bed(), "eye {}", cam.eye().z);
    }

    #[test]
    fn a_cube_edge_stays_sharp_and_a_shallow_bend_stays_smooth() {
        let mesh = crate::mesh::box_mesh([0.0, 0.0, 0.0], [10.0, 10.0, 10.0]);
        let tris = local_tris(&mesh);
        let mut sharp = 0;
        for vert in tris.chunks_exact(9) {
            if vert[0] > 9.0 && vert[1] > 9.0 && vert[2] > 9.0 {
                let n = [vert[3], vert[4], vert[5]];
                let dominant = n[0].abs().max(n[1].abs()).max(n[2].abs());
                assert!(dominant > 0.9, "cube corner was averaged into {n:?}");
                sharp += 1;
            }
        }
        assert!(sharp >= 3, "the top corner was missing, got {sharp}");

        let bend = crate::mesh::Mesh {
            vertices: vec![
                [0.0, 0.0, 0.0],
                [2.0, 0.0, 0.0],
                [1.0, 1.0, 0.0],
                [1.0, 1.0, 0.15],
            ],
            indices: vec![0, 1, 2, 0, 1, 3],
        };
        let tris = local_tris(&bend);
        let mut blended = false;
        for vert in tris.chunks_exact(9) {
            if vert[0].abs() < 0.01 && vert[1].abs() < 0.01 {
                assert!(vert[5] > 0.9, "shallow face fell over {:?}", &vert[3..6]);
                if vert[4].abs() > 0.02 {
                    blended = true;
                }
            }
        }
        assert!(blended, "a shallow bend was left faceted");
    }
}
