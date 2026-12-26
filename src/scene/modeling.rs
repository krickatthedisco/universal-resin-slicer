//! Changes to the shape of the models: booleans, cuts, combining an
//! assembly, drilling and mesh clean-up.
//!
//! The geometry is worked out by [`crate::csg`], off the main thread when
//! the app runs it. These methods take what to work on out of the plate
//! and put the answer back, each as one undo step. Tips that still sit on
//! the new surface stay; tips on a part that was cut or drilled away go.

use super::*;
use crate::csg::{CutPieces, Frame};

/// Which pieces of a cut to keep.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CutKeep {
    #[default]
    Both,
    /// The piece on the side the plane faces.
    Ahead,
    Behind,
}

/// Everything one model is made of, to bake into one mesh: its parts, its
/// raised lettering, and the cut-outs and sunken lettering to take away.
pub struct AssemblyShapes {
    pub root: u64,
    pub members: Vec<u64>,
    pub parts: Vec<Mesh>,
    pub cuts: Vec<Mesh>,
}

/// How far a tip may end up from the new surface and still hold.
const TIP_REACH_MM: f32 = 0.3;

impl Document {
    /// A model's printed shape on the plate, for the solid kernel.
    pub fn solid_input(&self, id: u64) -> Result<Mesh, &'static str> {
        let obj = self.object(id).ok_or("No model selected")?;
        if obj.label_host().is_some() {
            return Err("Pick the model, not its lettering");
        }
        let mesh = self.printed_mesh(obj);
        if mesh.triangle_count() == 0 {
            return Err("Model has no triangles");
        }
        Ok(mesh)
    }

    /// The parts and cut-outs of the model `id` belongs to, lettering
    /// included, in plate coordinates.
    pub fn assembly_shapes(&self, id: u64) -> Result<AssemblyShapes, &'static str> {
        let obj = self.object(self.owner(id)).ok_or("No model selected")?;
        let group = obj.assembly_id();
        let members: Vec<&Object> = self
            .objects
            .iter()
            .filter(|o| o.assembly_id() == group)
            .collect();
        if members.len() < 2 {
            return Err("Already one piece · add a shape, text or cut-out first");
        }
        let root = members
            .iter()
            .find(|o| o.id == group && o.kind == VolumeKind::Part)
            .or_else(|| {
                members
                    .iter()
                    .find(|o| o.kind == VolumeKind::Part && o.label.is_none())
            })
            .or_else(|| members.iter().find(|o| o.kind == VolumeKind::Part))
            .map(|o| o.id)
            .ok_or("Nothing solid to keep · every piece is a cut-out")?;
        let mut parts = Vec::new();
        let mut cuts = Vec::new();
        for member in &members {
            let mesh = self.printed_mesh(member);
            if mesh.triangle_count() == 0 {
                continue;
            }
            match member.kind {
                VolumeKind::Part => parts.push(mesh),
                VolumeKind::Negative => cuts.push(mesh),
            }
        }
        Ok(AssemblyShapes {
            root,
            members: members.iter().map(|o| o.id).collect(),
            parts,
            cuts,
        })
    }

    /// Tips on these models, in plate coordinates, taken before the models
    /// change.
    pub(super) fn tips_on_plate(&self, ids: &[u64]) -> Vec<(u64, Vec3, Vec3)> {
        self.supports
            .iter()
            .filter(|s| ids.contains(&s.object_id))
            .map(|s| {
                let (p, n) = self.support_world(s);
                (s.id, p, n)
            })
            .collect()
    }

    /// Puts tips back after models were rewritten: each goes to the model
    /// whose new surface is right under it, in that model's frame. Returns
    /// how many had nothing left to stand on.
    pub(super) fn settle_tips(&mut self, tips: Vec<(u64, Vec3, Vec3)>, onto: &[u64]) -> usize {
        let surfaces: Vec<(u64, crate::bvh::Bvh, Mat4)> = onto
            .iter()
            .filter_map(|&id| {
                let obj = self.object(id)?;
                let world = self.printed_mesh(obj);
                Some((
                    id,
                    Bvh::build(&world.vertices, &world.indices),
                    Self::matrix(obj),
                ))
            })
            .collect();
        let mut gone = 0;
        for (sid, p, n) in tips {
            let best = surfaces
                .iter()
                .filter_map(|(id, bvh, m)| {
                    bvh.closest_point(p, TIP_REACH_MM)
                        .map(|hit| (hit.0, *id, *m))
                })
                .min_by(|a, b| a.0.total_cmp(&b.0));
            match best {
                Some((_, id, m)) => {
                    let (lp, ln) = to_local(m, p, n);
                    if let Some(s) = self.supports.iter_mut().find(|s| s.id == sid) {
                        s.object_id = id;
                        s.x = lp.x;
                        s.y = lp.y;
                        s.z_top = lp.z;
                        s.normal = ln.to_array();
                        s.local = true;
                    }
                }
                None => {
                    self.supports.retain(|s| s.id != sid);
                    gone += 1;
                }
            }
        }
        gone
    }

    /// The lowest point of these models on the plate.
    pub(super) fn floor_of(&self, ids: &[u64]) -> Option<f32> {
        ids.iter()
            .filter_map(|&id| self.object(id).and_then(Self::world_bounds))
            .map(|(lo, _)| lo.z)
            .reduce(f32::min)
    }

    /// Raises or lowers model `id` so its lowest point is at `floor`: a
    /// model whose shape changed still stands where it stood, on the plate
    /// or on its supports. With `lower_only` it is never lifted.
    pub(super) fn stand_at(&mut self, id: u64, floor: Option<f32>, lower_only: bool) {
        let Some(floor) = floor else {
            return;
        };
        let Some((lo, _)) = self.object(id).and_then(Self::world_bounds) else {
            return;
        };
        let shift = floor - lo.z;
        if (lower_only && shift > 0.0) || shift.abs() < 1e-6 {
            return;
        }
        if let Some(obj) = self.object_mut(id) {
            obj.position.z += shift;
        }
    }

    /// Puts a mesh worked out on the plate in place of a model's own. Its
    /// place, turn and scale are in the mesh now, so they reset; paint goes,
    /// since the faces are new. Lettering on it stays where it was on the
    /// plate. Takes no undo step: the callers take one first.
    fn put_world_mesh(&mut self, id: u64, mesh: Mesh) {
        let Some(old) = self.object(id).map(Self::matrix) else {
            return;
        };
        if let Some(obj) = self.object_mut(id) {
            set_world_mesh(obj, mesh);
        }
        self.rebase_labels(id, old, |_| id);
    }

    /// Finishes a boolean worked out from the [`Self::solid_input`] of
    /// `keep` and `tools`: `keep` takes the result and the tools go.
    /// Returns how many tips had nothing left to stand on.
    pub fn finish_boolean(&mut self, keep: u64, tools: &[u64], result: Mesh) -> usize {
        if self.object(keep).is_none() {
            return 0;
        }
        // What is left of the model comes down to where it stood; a model
        // joined on below it keeps the result reaching down to it.
        let floor = self.floor_of(&[keep]);
        self.push_undo(self.plate_snapshot());
        let mut touched = vec![keep];
        touched.extend_from_slice(tools);
        let tips = self.tips_on_plate(&touched);
        let holes = self.drains_on_plate(&touched);
        // Lettering on a tool comes along to the result, where it was.
        let carried: Vec<(u64, Mat4)> = tools
            .iter()
            .filter_map(|&t| self.object(t).map(|o| (t, Self::matrix(o))))
            .flat_map(|(t, m)| self.labels_on(t).into_iter().map(move |label| (label, m)))
            .collect();
        self.objects
            .retain(|obj| !tools.contains(&obj.id) || obj.id == keep);
        self.put_world_mesh(keep, result);
        if let Some(obj) = self.object_mut(keep) {
            obj.kind = VolumeKind::Part;
        }
        for (label, matrix) in carried {
            self.rebase_one_label(label, matrix, keep);
        }
        let gone = self.settle_tips(tips, &[keep]);
        self.settle_drains(&holes, &[keep]);
        self.stand_at(keep, floor, true);
        self.selection = Selection::Object(keep);
        self.touch();
        gone
    }

    /// Finishes baking an assembly: the root takes the one mesh and every
    /// other member, lettering included, goes.
    pub fn finish_combine(&mut self, shapes: &AssemblyShapes, result: Mesh) -> usize {
        let root = shapes.root;
        if self.object(root).is_none() {
            return 0;
        }
        let solid: Vec<u64> = shapes
            .members
            .iter()
            .copied()
            .filter(|&m| {
                self.object(m)
                    .is_some_and(|o| o.kind == VolumeKind::Part && o.label.is_none())
            })
            .collect();
        let floor = self.floor_of(&solid);
        self.push_undo(self.plate_snapshot());
        let tips = self.tips_on_plate(&shapes.members);
        let holes = self.drains_on_plate(&shapes.members);
        let others: Vec<u64> = shapes
            .members
            .iter()
            .copied()
            .filter(|&m| m != root)
            .collect();
        self.objects.retain(|o| !others.contains(&o.id));
        // Text pressed into the mesh is no longer text of its own.
        let text = self.labels_on(root);
        self.objects.retain(|o| !text.contains(&o.id));
        self.put_world_mesh(root, result);
        if let Some(obj) = self.object_mut(root) {
            obj.kind = VolumeKind::Part;
            obj.assembly = 0;
        }
        let gone = self.settle_tips(tips, &[root]);
        self.settle_drains(&holes, &[root]);
        self.stand_at(root, floor, false);
        self.selection = Selection::Object(root);
        self.touch();
        gone
    }

    /// Finishes a hole drilled into a model, or any other change worked out
    /// on its printed shape.
    pub fn finish_reshape(&mut self, id: u64, result: Mesh) -> usize {
        if self.object(id).is_none() {
            return 0;
        }
        let floor = self.floor_of(&[id]);
        self.push_undo(self.plate_snapshot());
        let tips = self.tips_on_plate(&[id]);
        let holes = self.drains_on_plate(&[id]);
        self.put_world_mesh(id, result);
        let gone = self.settle_tips(tips, &[id]);
        self.settle_drains(&holes, &[id]);
        self.stand_at(id, floor, false);
        self.selection = Selection::Object(id);
        self.touch();
        gone
    }

    /// Finishes a change to a model's own mesh, such as simplifying it: its
    /// place, turn and scale stay as they are.
    pub fn finish_local_edit(&mut self, id: u64, mesh: Mesh) -> usize {
        if self.object(id).is_none() {
            return 0;
        }
        let floor = self.floor_of(&[id]);
        self.push_undo(self.plate_snapshot());
        let tips = self.tips_on_plate(&[id]);
        if let Some(obj) = self.object_mut(id) {
            obj.mesh = Arc::new(mesh);
            obj.mesh_rev = next_mesh_rev();
            obj.drop_paint();
            cache_bounds(obj);
        }
        let gone = self.settle_tips(tips, &[id]);
        self.stand_at(id, floor, false);
        self.selection = Selection::Object(id);
        self.touch();
        gone
    }

    /// Finishes a cut. `id` keeps the piece behind the plane and a new
    /// model takes the piece ahead of it; with `keep` set to one side the
    /// other piece is dropped. Loose pins go beside the model. Laid flat,
    /// each piece without pegs turns onto its cut face and they are set
    /// side by side. Returns the ids of the pieces, behind first.
    /// `plate` is the build area, to keep pieces set beside each other on it.
    pub fn finish_cut(
        &mut self,
        id: u64,
        frame: &Frame,
        pieces: CutPieces,
        keep: CutKeep,
        lay_flat: bool,
        plate: Option<Vec3>,
    ) -> Vec<u64> {
        let Some(obj) = self.object(id).cloned() else {
            return Vec::new();
        };
        self.push_undo(self.plate_snapshot());
        let tips = self.tips_on_plate(&[id]);
        let holes = self.drains_on_plate(&[id]);
        let old_matrix = Self::matrix(&obj);
        // Where the model stood: a piece left standing stands there too,
        // and pieces laid flat line up around the middle of where it was.
        let floor = Self::world_bounds(&obj).map(|(lo, _)| lo.z);
        let middle = Self::world_bounds(&obj).map_or(obj.position, |(lo, hi)| (lo + hi) * 0.5);
        let [pegged_ahead, pegged_behind] = pieces.pegged;
        let upright = frame.normal.z.abs() >= 0.5;
        let (ahead_name, behind_name) = match (upright, frame.normal.z >= 0.0) {
            (true, true) => ("upper", "lower"),
            (true, false) => ("lower", "upper"),
            (false, _) => ("piece 2", "piece 1"),
        };
        let base = obj
            .name
            .trim_end_matches(" upper")
            .trim_end_matches(" lower")
            .to_string();
        let mut out = Vec::new();
        let mut ahead_id = None;
        let mut behind_id = None;
        let mut flat: Vec<(u64, Vec3)> = Vec::new();
        if keep != CutKeep::Ahead {
            behind_id = Some(id);
        }
        if keep != CutKeep::Behind {
            ahead_id = Some(if keep == CutKeep::Ahead {
                id
            } else {
                self.alloc()
            });
        }
        // The original keeps its id, its settings and its lettering.
        if let Some(b) = behind_id {
            self.put_world_mesh(b, pieces.behind.clone());
            if let Some(o) = self.object_mut(b) {
                o.assembly = 0;
                o.name = format!("{base} {behind_name}");
            }
            out.push(b);
            if lay_flat && !pegged_behind {
                // Its cut face looks along the normal: turn that face down.
                flat.push((b, frame.normal));
            }
        }
        if let Some(a) = ahead_id {
            if a == id {
                self.put_world_mesh(a, pieces.ahead.clone());
                if let Some(o) = self.object_mut(a) {
                    o.assembly = 0;
                    o.name = format!("{base} {ahead_name}");
                }
            } else {
                let mut piece = obj.clone();
                piece.id = a;
                piece.assembly = 0;
                piece.label = None;
                piece.paint = None;
                piece.name = format!("{base} {ahead_name}");
                set_world_mesh(&mut piece, pieces.ahead.clone());
                self.objects.push(piece);
            }
            out.push(a);
            if lay_flat && !pegged_ahead {
                flat.push((a, -frame.normal));
            }
        }
        // Lettering goes with the piece it sits on, or with the original.
        let behind_or_id = behind_id.unwrap_or(id);
        let ahead_or_id = ahead_id.unwrap_or(id);
        self.rebase_labels(id, old_matrix, |p| {
            if frame.to_plane(p).z > 0.0 {
                ahead_or_id
            } else {
                behind_or_id
            }
        });
        let gone_text: Vec<u64> = self
            .objects
            .iter()
            .filter(|o| o.label_host().is_some_and(|h| self.object(h).is_none()))
            .map(|o| o.id)
            .collect();
        self.objects.retain(|o| !gone_text.contains(&o.id));
        self.settle_tips(tips, &out);
        self.settle_drains(&holes, &out);
        // A piece turned onto its cut face loses its tips: it needs its own.
        for (piece, face) in &flat {
            self.turn_face_down(*piece, *face);
        }
        if !flat.is_empty() {
            self.line_up(&out, middle);
        } else if let Some(floor) = floor {
            for &piece in &out {
                let low = self
                    .object(piece)
                    .and_then(Self::world_bounds)
                    .map(|(lo, _)| lo.z);
                if let (Some(low), Some(obj)) = (low, self.object_mut(piece)) {
                    obj.position.z += floor - low;
                }
            }
        }
        if let (&[behind, ahead], true) = (&out[..], flat.is_empty()) {
            // Left where they were, the pieces would print as one again:
            // the new piece moves out along the cut, or along X for a
            // level cut, and stands at the original's height.
            let along = Vec3::new(frame.normal.x, frame.normal.y, 0.0);
            let dir = if along.length() > 0.7 {
                along.normalize()
            } else {
                Vec3::X
            };
            self.set_apart(ahead, behind, dir, plate);
        }
        // Pins print beside the model, standing up.
        let mut group = out.clone();
        if !pieces.pins.is_empty() {
            let right = out
                .iter()
                .filter_map(|&p| self.object(p).and_then(Self::world_bounds))
                .fold((f32::MIN, f32::MAX), |acc, (lo, hi)| {
                    (acc.0.max(hi.x), acc.1.min(lo.y))
                });
            for (i, pin) in pieces.pins.into_iter().enumerate() {
                let pin_id = self.alloc();
                let mut piece = obj.clone();
                piece.id = pin_id;
                piece.mesh = Arc::new(pin);
                piece.assembly = 0;
                piece.label = None;
                piece.paint = None;
                piece.hollow = false;
                piece.kind = VolumeKind::Part;
                piece.rotation_deg = Vec3::ZERO;
                piece.scale = Vec3::ONE;
                piece.mesh_rev = next_mesh_rev();
                piece.name = format!("{base} pin {}", i + 1);
                cache_bounds(&mut piece);
                let width = piece.bounds_max[0] - piece.bounds_min[0];
                piece.position = Vec3::new(
                    right.0 + 4.0 + width * 0.5 + i as f32 * (width + 3.0),
                    right.1 + width * 0.5,
                    0.0,
                );
                self.objects.push(piece);
                group.push(pin_id);
            }
        }
        self.keep_on_plate(&group, plate);
        self.selection = Selection::Object(*out.last().unwrap_or(&id));
        self.touch();
        out
    }

    /// Puts the pieces of a model cut apart where it was: the first keeps
    /// the model's id and settings, the others are new models like it,
    /// each standing on the plate. The model's supports, holes and
    /// lettering go, since the pieces need their own. Loose pins stand
    /// beside them. Returns the pieces' ids, in order, and the pins'.
    pub fn finish_split(
        &mut self,
        id: u64,
        parts: Vec<(String, Mesh)>,
        pins: Vec<Mesh>,
    ) -> (Vec<u64>, Vec<u64>) {
        let Some(obj) = self.object(id).cloned() else {
            return (Vec::new(), Vec::new());
        };
        if parts.is_empty() {
            return (Vec::new(), Vec::new());
        }
        self.push_undo(self.plate_snapshot());
        self.objects.retain(|o| o.label_host() != Some(id));
        self.supports.retain(|s| s.object_id != id);
        self.drains.retain(|d| d.object_id != Some(id));
        let mut ids = Vec::with_capacity(parts.len());
        for (k, (name, mesh)) in parts.into_iter().enumerate() {
            let piece_id = if k == 0 {
                self.put_world_mesh(id, mesh);
                if let Some(o) = self.object_mut(id) {
                    o.name = name;
                }
                id
            } else {
                let mut piece = obj.clone();
                piece.id = self.alloc();
                piece.assembly = 0;
                piece.label = None;
                piece.paint = None;
                piece.name = name;
                set_world_mesh(&mut piece, mesh);
                let piece_id = piece.id;
                self.objects.push(piece);
                piece_id
            };
            // Standing on the plate.
            let low = self
                .object(piece_id)
                .and_then(Self::world_bounds)
                .map(|(lo, _)| lo.z);
            if let (Some(low), Some(o)) = (low, self.object_mut(piece_id)) {
                o.position.z -= low;
            }
            ids.push(piece_id);
        }
        let base = obj.name.clone();
        let mut pin_ids = Vec::with_capacity(pins.len());
        for (i, pin) in pins.into_iter().enumerate() {
            let mut piece = obj.clone();
            piece.id = self.alloc();
            piece.mesh = Arc::new(pin);
            piece.assembly = 0;
            piece.label = None;
            piece.paint = None;
            piece.hollow = false;
            piece.kind = VolumeKind::Part;
            piece.rotation_deg = Vec3::ZERO;
            piece.scale = Vec3::ONE;
            piece.position = Vec3::ZERO;
            piece.mesh_rev = next_mesh_rev();
            piece.name = format!("{base} pin {}", i + 1);
            cache_bounds(&mut piece);
            pin_ids.push(piece.id);
            self.objects.push(piece);
        }
        self.selection = Selection::Object(id);
        self.touch();
        (ids, pin_ids)
    }

    /// Turns a model so the face looking along `face` looks straight
    /// down, then sets it on the plate.
    fn turn_face_down(&mut self, id: u64, face: Vec3) {
        let Some(obj) = self.object(id) else {
            return;
        };
        // Turned about its own middle, so it stays where it was.
        let turn = Quat::from_rotation_arc(face.normalize_or(Vec3::Z), -Vec3::Z);
        let world = Self::world_mesh(obj);
        let middle = box_centre(&world);
        let swing = Mat4::from_translation(middle)
            * Mat4::from_quat(turn)
            * Mat4::from_translation(-middle);
        let mesh = world.transformed(|p| swing.transform_point3(Vec3::from_array(p)).to_array());
        // Lettering on it turns with it.
        let old = swing * Self::matrix(obj);
        if let Some(obj) = self.object_mut(id) {
            set_world_mesh(obj, mesh);
        }
        self.rebase_labels(id, old, |_| id);
        self.rebase_drains(id, old);
        self.supports.retain(|s| s.object_id != id);
        self.drop_object(id);
    }

    /// Moves model `id` beside `anchor`, 5 mm clear of it, with their lowest
    /// points level. Tries `dir` first, then the other sides, for one that
    /// stays on the plate.
    pub(super) fn set_apart(&mut self, id: u64, anchor: u64, dir: Vec3, plate: Option<Vec3>) {
        let bounds = |doc: &Self, id: u64| doc.object(id).and_then(Self::world_bounds);
        let (Some((alo, ahi)), Some((lo, hi))) = (bounds(self, anchor), bounds(self, id)) else {
            return;
        };
        // How far a box reaches along a direction, from its nearest corner
        // to its furthest.
        let reach = |lo: Vec3, hi: Vec3, d: Vec3| {
            let ends = [lo.x * d.x, hi.x * d.x];
            let sides = [lo.y * d.y, hi.y * d.y];
            let (a, b) = (
                ends[0].min(ends[1]) + sides[0].min(sides[1]),
                ends[0].max(ends[1]) + sides[0].max(sides[1]),
            );
            (a, b)
        };
        let side = Vec3::new(-dir.y, dir.x, 0.0);
        let mut best = None;
        for d in [dir, -dir, side, -side] {
            let (_, anchor_far) = reach(alo, ahi, d);
            let (near, _) = reach(lo, hi, d);
            // Line the middles up across the move, then step clear.
            let across = Vec3::new(-d.y, d.x, 0.0);
            let mid = |lo: Vec3, hi: Vec3| ((lo + hi) * 0.5).dot(across);
            let mut shift = d * (anchor_far + 5.0 - near) + across * (mid(alo, ahi) - mid(lo, hi));
            shift.z = alo.z - lo.z;
            let fits = plate.is_none_or(|p| {
                let (a, b) = (lo + shift, hi + shift);
                a.x >= 0.0 && a.y >= 0.0 && b.x <= p.x && b.y <= p.y
            });
            if best.is_none() {
                best = Some(shift);
            }
            if fits {
                best = Some(shift);
                break;
            }
        }
        if let (Some(shift), Some(obj)) = (best, self.object_mut(id)) {
            obj.position += shift;
        }
    }

    /// Sets models side by side along X, 5 mm apart, as one row centred
    /// on `middle`.
    fn line_up(&mut self, ids: &[u64], middle: Vec3) {
        let boxes: Vec<(u64, Vec3, Vec3)> = ids
            .iter()
            .filter_map(|&id| {
                self.object(id)
                    .and_then(Self::world_bounds)
                    .map(|(lo, hi)| (id, lo, hi))
            })
            .collect();
        let gaps = 5.0 * boxes.len().saturating_sub(1) as f32;
        let row: f32 = boxes.iter().map(|(_, lo, hi)| hi.x - lo.x).sum::<f32>() + gaps;
        let mut x = middle.x - row * 0.5;
        for (id, lo, hi) in boxes {
            let shift = Vec3::new(x - lo.x, middle.y - (lo.y + hi.y) * 0.5, 0.0);
            if let Some(obj) = self.object_mut(id) {
                obj.position += shift;
            }
            x += hi.x - lo.x + 5.0;
        }
    }

    /// Moves these models together, as they are set out, so they sit on a
    /// plate of size `plate`; a group wider than the plate is centred on it.
    pub(super) fn keep_on_plate(&mut self, ids: &[u64], plate: Option<Vec3>) {
        let Some(plate) = plate else {
            return;
        };
        let Some((lo, hi)) = ids
            .iter()
            .filter_map(|&id| self.object(id).and_then(Self::world_bounds))
            .reduce(|(a, b), (c, d)| (a.min(c), b.max(d)))
        else {
            return;
        };
        let fit = |lo: f32, hi: f32, size: f32| {
            if hi - lo > size {
                (size - hi - lo) * 0.5
            } else if lo < 0.0 {
                -lo
            } else if hi > size {
                size - hi
            } else {
                0.0
            }
        };
        let shift = Vec3::new(fit(lo.x, hi.x, plate.x), fit(lo.y, hi.y, plate.y), 0.0);
        if shift.length_squared() < 1e-10 {
            return;
        }
        for &id in ids {
            if let Some(obj) = self.object_mut(id) {
                obj.position += shift;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::csg::{self, ConnectorKind, Connectors};
    use crate::mesh::box_mesh;

    fn rod(r: f32, at: Vec3, z0: f32, z1: f32) -> Mesh {
        let mut shape = crate::solids::Shape::of(crate::solids::ShapeKind::Cylinder);
        shape.size = Vec3::new(r * 2.0, r * 2.0, z1 - z0);
        shape
            .mesh()
            .transformed(|p| [p[0] + at.x, p[1] + at.y, p[2] + z0])
    }

    /// A block raised 5 mm, with a tip under one corner.
    fn block_with_tip() -> (Document, u64, u64) {
        let mut doc = Document::new();
        let id = doc.add_mesh(
            "Block".into(),
            box_mesh([10.0, 10.0, 5.0], [40.0, 30.0, 15.0]),
        );
        let AddTip::Added(tip) = doc.add_support_at(Vec3::new(12.0, 12.0, 5.0), id) else {
            panic!("no tip");
        };
        (doc, id, tip)
    }

    #[test]
    fn a_drilled_model_keeps_the_tips_that_still_land() {
        let (mut doc, id, tip) = block_with_tip();
        let world = doc.solid_input(id).unwrap();
        // A hole well away from the tip: the tip stays where it was.
        let hole = rod(3.0, Vec3::new(30.0, 20.0, 0.0), 0.0, 20.0);
        let drilled = csg::boolean(&world, &hole, BooleanOp::Difference, None).unwrap();
        assert_eq!(doc.finish_reshape(id, drilled), 0);
        let s = doc.supports.iter().find(|s| s.id == tip).unwrap();
        let (p, _) = doc.support_world(s);
        assert!((p - Vec3::new(12.0, 12.0, 5.0)).length() < 1e-3, "{p}");
        assert!((doc.object(id).unwrap().mesh.volume_mm3() - (6000.0 - 10.0 * 28.0)).abs() < 3.0);
        // A hole right through the tip: it has nothing to hold.
        let world = doc.solid_input(id).unwrap();
        let hole = rod(2.0, Vec3::new(12.0, 12.0, 0.0), 0.0, 20.0);
        let drilled = csg::boolean(&world, &hole, BooleanOp::Difference, None).unwrap();
        assert_eq!(doc.finish_reshape(id, drilled), 1);
        assert!(doc.supports.iter().all(|s| s.id != tip));
        // Undo brings back the first hole and the tip.
        assert!(doc.undo());
        assert!(doc.supports.iter().any(|s| s.id == tip));
    }

    #[test]
    fn a_changed_model_still_stands_where_it_stood() {
        let mut doc = Document::new();
        let id = doc.add_mesh("Block".into(), box_mesh([0.0; 3], [10.0, 10.0, 10.0]));
        // A new mesh that starts higher, as when simplifying drops the
        // lowest point, comes back down to the plate.
        doc.finish_local_edit(id, box_mesh([0.0, 0.0, 0.4], [10.0, 10.0, 10.0]));
        let (lo, hi) = Document::world_bounds(doc.object(id).unwrap()).unwrap();
        assert!(lo.z.abs() < 1e-5 && (hi.z - 9.6).abs() < 1e-5, "{lo} {hi}");
        // One that pokes below the plate, as smoothing can, comes up.
        doc.finish_local_edit(id, box_mesh([0.0, 0.0, -0.3], [10.0, 10.0, 10.0]));
        let (lo, _) = Document::world_bounds(doc.object(id).unwrap()).unwrap();
        assert!(lo.z.abs() < 1e-5, "{lo}");
        // Cutting the bottom away: what is left comes down to the plate.
        let world = doc.solid_input(id).unwrap();
        let slab = box_mesh([-1.0, -1.0, -1.0], [11.0, 11.0, 2.0]);
        let rest = csg::boolean(&world, &slab, BooleanOp::Difference, None).unwrap();
        doc.finish_boolean(id, &[], rest);
        let (lo, hi) = Document::world_bounds(doc.object(id).unwrap()).unwrap();
        assert!(lo.z.abs() < 1e-4 && (hi.z - 8.3).abs() < 1e-3, "{lo} {hi}");
        // A model lifted onto supports stays lifted.
        let lifted = doc.add_mesh(
            "Lifted".into(),
            box_mesh([20.0, 0.0, 5.0], [30.0, 10.0, 15.0]),
        );
        doc.finish_local_edit(lifted, box_mesh([20.0, 0.0, 6.0], [30.0, 10.0, 15.0]));
        let (lo, _) = Document::world_bounds(doc.object(lifted).unwrap()).unwrap();
        assert!((lo.z - 5.0).abs() < 1e-5, "{lo}");
    }

    #[test]
    fn a_boolean_takes_the_tool_away_and_moves_its_tips() {
        let (mut doc, id, _) = block_with_tip();
        let other = doc.add_mesh(
            "Other".into(),
            box_mesh([35.0, 10.0, 5.0], [60.0, 30.0, 15.0]),
        );
        doc.boolean_objects(id, other, BooleanOp::Union).unwrap();
        assert_eq!(doc.objects.len(), 1);
        let obj = doc.object(id).unwrap();
        assert!(
            (obj.mesh.volume_mm3() - 50.0 * 20.0 * 10.0).abs() < 0.01,
            "{}",
            obj.mesh.volume_mm3()
        );
        assert_eq!(doc.supports.len(), 1);
        assert!(doc.undo());
        assert_eq!(doc.objects.len(), 2);
    }

    #[test]
    fn combine_bakes_the_parts_and_cut_outs_into_one_model() {
        let mut doc = Document::new();
        let id = doc.add_mesh("Base".into(), box_mesh([0.0; 3], [20.0, 20.0, 10.0]));
        doc.add_solid(
            "Cylinder".into(),
            rod(3.0, Vec3::ZERO, 0.0, 10.0),
            Vec3::new(10.0, 10.0, 2.0),
            Some((id, VolumeKind::Negative)),
        );
        doc.add_solid(
            "Box".into(),
            box_mesh([-2.0, -2.0, 0.0], [2.0, 2.0, 4.0]),
            Vec3::new(4.0, 4.0, 10.0),
            Some((id, VolumeKind::Part)),
        );
        assert_eq!(doc.objects.len(), 3);
        let shapes = doc.assembly_shapes(id).unwrap();
        assert_eq!((shapes.parts.len(), shapes.cuts.len()), (2, 1));
        let baked = csg::combine(&shapes.parts, &shapes.cuts, None).unwrap();
        doc.finish_combine(&shapes, baked);
        assert_eq!(doc.objects.len(), 1);
        let obj = doc.object(shapes.root).unwrap();
        assert_eq!(obj.kind, VolumeKind::Part);
        let hole = csg::Solid::volume_of(&rod(3.0, Vec3::ZERO, 0.0, 8.0));
        let expect = 4000.0 + 64.0 - hole;
        assert!(
            (obj.mesh.volume_mm3() - expect).abs() < 0.5,
            "{} vs {expect}",
            obj.mesh.volume_mm3()
        );
        assert!(doc.assembly_shapes(id).is_err());
        assert!(doc.undo());
        assert_eq!(doc.objects.len(), 3);
    }

    #[test]
    fn a_cut_with_pins_makes_two_pieces_and_the_pins() {
        let (mut doc, id, tip) = block_with_tip();
        let world = doc.solid_input(id).unwrap();
        let frame = Frame::new(Vec3::new(25.0, 20.0, 10.0), Vec3::new(1.0, 0.0, 0.0));
        let connectors = Connectors {
            kind: ConnectorKind::Dowel,
            count: 1,
            size_mm: 3.0,
            depth_mm: 8.0,
            ..Connectors::default()
        };
        let pieces = csg::cut(&world, &frame, &connectors, None).unwrap();
        let out = doc.finish_cut(
            id,
            &frame,
            pieces,
            CutKeep::Both,
            false,
            Some(Vec3::new(200.0, 200.0, 200.0)),
        );
        assert_eq!(out.len(), 2);
        assert_eq!(out[0], id);
        assert_eq!(doc.objects.len(), 3, "two pieces and a pin");
        // The piece ahead of the plane moves out along it, clear of the
        // other, so the two do not print as one.
        let behind = Document::world_bounds(doc.object(out[0]).unwrap()).unwrap();
        let ahead = Document::world_bounds(doc.object(out[1]).unwrap()).unwrap();
        assert!(ahead.0.x >= behind.1.x + 4.9, "{behind:?} {ahead:?}");
        assert!((ahead.0.z - behind.0.z).abs() < 1e-3);
        let pin = doc.objects.iter().find(|o| o.name.contains("pin")).unwrap();
        let (lo, _) = Document::world_bounds(pin).unwrap();
        assert!(lo.z.abs() < 1e-3);
        // The tip under the left end is on the piece behind the plane.
        let s = doc.supports.iter().find(|s| s.id == tip).unwrap();
        assert_eq!(s.object_id, id);
        assert!(doc.undo());
        assert_eq!(doc.objects.len(), 1);
    }

    #[test]
    fn pieces_laid_flat_rest_on_their_cut_faces_side_by_side() {
        let mut doc = Document::new();
        let id = doc.add_mesh("Post".into(), box_mesh([0.0; 3], [10.0, 10.0, 40.0]));
        let world = doc.solid_input(id).unwrap();
        let frame = Frame::new(Vec3::new(5.0, 5.0, 20.0), Vec3::Z);
        let pieces = csg::cut(&world, &frame, &Connectors::default(), None).unwrap();
        let out = doc.finish_cut(id, &frame, pieces, CutKeep::Both, true, None);
        assert_eq!(out.len(), 2);
        let boxes: Vec<(Vec3, Vec3)> = out
            .iter()
            .map(|&p| Document::world_bounds(doc.object(p).unwrap()).unwrap())
            .collect();
        for (lo, hi) in &boxes {
            assert!(lo.z.abs() < 1e-3);
            assert!((hi.z - lo.z - 20.0).abs() < 1e-3);
        }
        assert!(boxes[1].0.x >= boxes[0].1.x + 4.9, "{boxes:?}");
        // Keeping one side drops the other.
        assert!(doc.undo());
        let world = doc.solid_input(id).unwrap();
        let pieces = csg::cut(&world, &frame, &Connectors::default(), None).unwrap();
        let out = doc.finish_cut(id, &frame, pieces, CutKeep::Ahead, false, None);
        assert_eq!(out, vec![id]);
        assert_eq!(doc.objects.len(), 1);
        // The upper piece left on its own stands where the post stood.
        let (lo, hi) = Document::world_bounds(doc.object(id).unwrap()).unwrap();
        assert!(lo.z.abs() < 1e-3 && (hi.z - 20.0).abs() < 1e-3, "{lo} {hi}");
    }

    #[test]
    fn a_flat_cut_with_pins_stays_on_the_plate_where_the_model_was() {
        // A tower in the middle of a small plate, far from its corner.
        let plate = Vec3::new(128.0, 80.0, 160.0);
        let mut doc = Document::new();
        let id = doc.add_mesh(
            "Tower".into(),
            box_mesh([49.0, 30.0, 0.0], [79.0, 50.0, 40.0]),
        );
        let world = doc.solid_input(id).unwrap();
        let frame = Frame::new(Vec3::new(64.0, 40.0, 20.0), Vec3::Z);
        let connectors = Connectors {
            kind: ConnectorKind::Dowel,
            count: 2,
            ..Connectors::default()
        };
        let pieces = csg::cut(&world, &frame, &connectors, None).unwrap();
        let out = doc.finish_cut(id, &frame, pieces, CutKeep::Both, true, Some(plate));
        assert_eq!(out.len(), 2);
        assert_eq!(doc.objects.len(), 4, "two pieces and two pins");
        let mut middle = Vec3::ZERO;
        for obj in &doc.objects {
            let (lo, hi) = Document::world_bounds(obj).unwrap();
            assert!(
                lo.x >= -1e-3 && lo.y >= -1e-3 && hi.x <= plate.x + 1e-3 && hi.y <= plate.y + 1e-3,
                "{}: {lo} {hi}",
                obj.name
            );
            assert!(lo.z.abs() < 1e-3, "{}: {lo}", obj.name);
            if out.contains(&obj.id) {
                middle += (lo + hi) * 0.5;
                // Each piece turns about its own middle.
                assert!(
                    (obj.position - (lo + hi) * 0.5).truncate().length() < 1e-3,
                    "{}",
                    obj.name
                );
            }
        }
        // The pieces line up around where the tower stood.
        let middle = middle * 0.5;
        assert!(
            (middle.x - 64.0).abs() < 1e-3 && (middle.y - 40.0).abs() < 1e-3,
            "{middle}"
        );
    }

    #[test]
    fn a_model_turns_about_its_middle_once_its_pivot_is_centred() {
        let (mut doc, id, tip) = block_with_tip();
        let before = Document::world_bounds(doc.object(id).unwrap()).unwrap();
        let tip_before = doc
            .support_world(doc.supports.iter().find(|s| s.id == tip).unwrap())
            .0;
        doc.centre_pivot(id);
        // Nothing moves on the plate.
        let after = Document::world_bounds(doc.object(id).unwrap()).unwrap();
        assert!((after.0 - before.0).length() < 1e-4 && (after.1 - before.1).length() < 1e-4);
        let tip_after = doc
            .support_world(doc.supports.iter().find(|s| s.id == tip).unwrap())
            .0;
        assert!(
            (tip_after - tip_before).length() < 1e-4,
            "{tip_before} {tip_after}"
        );
        // A quarter turn keeps the middle where it was.
        doc.object_mut(id).unwrap().rotation_deg.z = 90.0;
        let (lo, hi) = Document::world_bounds(doc.object(id).unwrap()).unwrap();
        assert!(
            ((lo + hi) * 0.5 - (before.0 + before.1) * 0.5).length() < 1e-3,
            "{lo} {hi}"
        );
    }

    #[test]
    fn turning_or_resizing_keeps_the_floor_where_it_was() {
        let mut doc = Document::new();
        let id = doc.add_mesh(
            "Block".into(),
            box_mesh([10.0, 10.0, 0.0], [40.0, 30.0, 10.0]),
        );
        doc.centre_pivot(id);
        let floor = |doc: &Document| Document::floor_z(doc.object(id).unwrap()).unwrap();
        let middle = |doc: &Document| {
            let (lo, hi) = Document::world_bounds(doc.object(id).unwrap()).unwrap();
            (lo + hi) * 0.5
        };
        assert!(floor(&doc).abs() < 1e-4);
        // Shrunk about its middle it would hang in the air: it stays down.
        doc.keep_floor(id, |obj| obj.scale = Vec3::splat(0.4));
        assert!(floor(&doc).abs() < 1e-4, "{}", floor(&doc));
        let m = middle(&doc);
        assert!(
            (m.x - 25.0).abs() < 1e-3 && (m.y - 20.0).abs() < 1e-3,
            "{m}"
        );
        // Stood on end it would sink through the plate: it stays on top.
        doc.keep_floor(id, |obj| {
            obj.scale = Vec3::ONE;
            obj.rotation_deg.x = 90.0;
        });
        assert!(floor(&doc).abs() < 1e-4, "{}", floor(&doc));
        let (lo, hi) = Document::world_bounds(doc.object(id).unwrap()).unwrap();
        assert!((hi.z - lo.z - 20.0).abs() < 1e-3, "{lo} {hi}");
        // Raised for supports, it keeps its height.
        doc.object_mut(id).unwrap().position.z += 5.0;
        doc.keep_floor(id, |obj| obj.rotation_deg.x = 30.0);
        assert!((floor(&doc) - 5.0).abs() < 1e-4, "{}", floor(&doc));
        // The quick floor matches the full turned mesh.
        let (lo, _) = Document::world_bounds(doc.object(id).unwrap()).unwrap();
        assert!((lo.z - floor(&doc)).abs() < 1e-4);
    }
}
