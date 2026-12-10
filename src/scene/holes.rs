//! Holes through a model's wall: drains that let a hollow's resin out and
//! the air in, vents into suction cups, and the plugs that close them
//! again once the print is clean.

use super::*;

/// What draining a model at its lowest points did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Drained {
    /// Spaces inside that no hole reached before.
    pub spaces: usize,
    /// Spaces inside that a hole already reached.
    pub drained: usize,
    /// Holes drilled.
    pub holes: usize,
    /// Plugs kept beside the model.
    pub plugs: usize,
}

/// A hole about to be drilled, in plate coordinates.
struct Bore {
    /// The model it goes in.
    object: u64,
    /// The mouth, on the surface.
    mouth: Vec3,
    /// The way it runs into the model.
    axis: Vec3,
    /// How far it runs in.
    depth: f32,
    /// How much of that is model: the length of its plug.
    wall: f32,
}

/// How a hole from a surface runs on into the model.
enum Run {
    /// Into a hollow, after this much wall.
    Hollow(f32),
    /// Through solid model, out again after this far.
    Solid(f32),
}

/// A support tip closer than this to the rim of a hole's mouth is cut by
/// it.
pub(super) const TIP_CLEARANCE_MM: f32 = 0.6;
/// A floor this close to the plate opens onto it.
const ON_PLATE_MM: f32 = 0.05;
/// A hole whose mouth is this close to a model's surface is in it.
const MOUTH_ON_MM: f32 = 1.0;

/// Spots to try around a hole's place when a tip is in the way: the place
/// itself, then rings half a millimetre apart out to 3 mm.
fn aside() -> impl Iterator<Item = (f32, Vec3)> {
    std::iter::once((0.0, Vec3::ZERO)).chain((1..=6).flat_map(|ring| {
        (0..8).map(move |step| {
            let a = step as f32 * std::f32::consts::FRAC_PI_4;
            (0.5 * ring as f32, Vec3::new(a.cos(), a.sin(), 0.0))
        })
    }))
}

impl Document {
    /// A drain through the bottom center, aimed up into the part; a hollow
    /// model is drained at its lowest points instead, like
    /// [`Self::drain_lowest`]. Returns true when the removed resin was kept
    /// as its own model.
    pub fn punch_bottom_drain(&mut self, id: u64) -> bool {
        if let Some(drained) = self.drain_lowest(id) {
            return drained.plugs > 0;
        }
        let Some(obj) = self.object(id) else {
            return false;
        };
        let Some((min, max)) = Self::world_bounds(obj) else {
            return false;
        };
        let origin = Vec3::new((min.x + max.x) * 0.5, (min.y + max.y) * 0.5, min.z);
        self.commit_hole(origin, Vec3::Z, id)
    }

    /// Drills a drain into each separate space the hollow in model `id`
    /// leaves that no hole reaches yet, at the space's lowest point: up
    /// through the floor when the model stands clear of the plate, stepping
    /// around support tips, else in from the nearest side just above the
    /// floor. With `hole_keep` each plug is kept beside the model. One undo
    /// step covers it all. `None` when the model is not hollow.
    pub fn drain_lowest(&mut self, id: u64) -> Option<Drained> {
        let group = self.object(id)?.assembly_id();
        let solids = self.group_solids(group);
        let (body, negatives) = solids.split_first()?;
        let wall = body.hollow?.wall_mm;
        let found = crate::slice::cavity_floors(
            body,
            negatives,
            &self.drain_inputs(),
            crate::printer::Machine::photon_m3_max(),
        );
        let floors = found.floors;
        let members: Vec<u64> = self
            .objects
            .iter()
            .filter(|obj| obj.assembly_id() == group && obj.kind != VolumeKind::Negative)
            .map(|obj| obj.id)
            .collect();
        let tips = self.tip_points();
        let bores: Vec<Bore> = floors
            .iter()
            .filter_map(|&floor| self.bore_to(Vec3::from_array(floor), wall, &members, &tips))
            .collect();
        let (holes, plugs) = self.drill(bores);
        Some(Drained {
            spaces: floors.len(),
            drained: found.drained,
            holes,
            plugs,
        })
    }

    /// Drills a vent into each suction cup, near its floor, so resin flows
    /// in on every lift: up through the floor from the underside, stepping
    /// around support tips, or in from the nearest side when the floor
    /// rests on the plate or the plate is the floor. Each cup is given by
    /// a point in the middle of its floor and the top of its first layers,
    /// as slicing finds them; the floor may be the model's own or the
    /// bottom of a hollow. With `hole_keep` each plug is kept. Returns how
    /// many were vented; one undo step covers them all.
    pub fn vent_floors(&mut self, cups: &[(Vec3, f32)]) -> usize {
        let members: Vec<u64> = self
            .objects
            .iter()
            .filter(|obj| obj.kind != VolumeKind::Negative)
            .map(|obj| obj.id)
            .collect();
        let tips = self.tip_points();
        let bores: Vec<Bore> = cups
            .iter()
            .filter_map(|&(floor, top)| {
                // Just above the floor, inside the cup.
                let lift = (0.5 * (top - floor.z)).clamp(0.01, 0.2);
                self.vent_bore(floor, lift, &members, &tips)
            })
            .collect();
        self.drill(bores).0
    }

    /// Punch at a clicked point. `outward` is the surface normal facing the camera.
    /// Returns true when the removed resin was kept as its own model.
    pub fn add_hole(&mut self, origin: Vec3, outward: Vec3, view_dir: Vec3, source: u64) -> bool {
        let axis = self.hole_axis(outward, view_dir);
        self.commit_hole(origin, axis, source)
    }

    /// A hole at `origin` on model `source`. Into a hollow it runs through
    /// the wall whatever depth is set, so it always drains.
    pub(super) fn commit_hole(&mut self, origin: Vec3, axis: Vec3, source: u64) -> bool {
        let (outer, inner, extend, depth) = self.hole_dims();
        let axis = if axis.length_squared() < 0.25 {
            Vec3::NEG_Z
        } else {
            axis.normalize()
        };
        let (depth, wall) = match self.run_from(origin, axis, source) {
            Run::Hollow(wall) => (depth.max(wall + 1.0), wall),
            Run::Solid(through) => (depth, through.min(depth)),
        };
        if !self.hole_keep {
            self.push_undo(Undo::Drains(self.drains.clone()));
        }
        let drain_id = self.alloc();
        let hole = self.on_model(
            DrainHole {
                id: drain_id,
                object_id: None,
                origin,
                axis,
                radius_mm: outer,
                depth_mm: depth,
                inner_radius_mm: inner,
                extend_mm: extend,
            },
            source,
        );
        self.drains.push(hole);
        if self.hole_keep {
            let plug_id = self.spawn_plug(&hole, wall, source, 0);
            self.push_undo(Undo::Added {
                id: plug_id,
                drains: vec![drain_id],
            });
            self.selection = Selection::Object(plug_id);
            self.touch();
            true
        } else {
            self.selection = Selection::Drain(drain_id);
            self.touch();
            false
        }
    }

    /// Puts each hole that is in no model, as plates saved before 0.3
    /// keep them, into the model whose surface its mouth is on, so it
    /// moves and lifts with it from now on. A hole on no model's surface
    /// stays where it is on the plate.
    pub(super) fn adopt_plate_drains(&mut self) {
        for i in 0..self.drains.len() {
            let drain = self.drains[i];
            if drain.object_id.is_some() {
                continue;
            }
            let mut best: Option<(f32, u64)> = None;
            for obj in &self.objects {
                if obj.kind == VolumeKind::Negative {
                    continue;
                }
                if let Some((gap, ..)) = self.shape(obj).1.closest_point(drain.origin, MOUTH_ON_MM)
                    && best.is_none_or(|(near, _)| gap < near)
                {
                    best = Some((gap, obj.id));
                }
            }
            if let Some((_, id)) = best {
                self.drains[i] = self.on_model(drain, id);
            }
        }
    }

    /// Drills `bores` as one undo step, keeping each plug when `hole_keep`
    /// is on. Returns how many holes and plugs were made.
    fn drill(&mut self, bores: Vec<Bore>) -> (usize, usize) {
        if bores.is_empty() {
            return (0, 0);
        }
        self.push_undo(self.plate_snapshot());
        let (outer, inner, extend, _) = self.hole_dims();
        let mut plugs = 0;
        for bore in &bores {
            let id = self.alloc();
            let hole = self.on_model(
                DrainHole {
                    id,
                    object_id: None,
                    origin: bore.mouth,
                    axis: bore.axis,
                    radius_mm: outer,
                    depth_mm: bore.depth,
                    inner_radius_mm: inner,
                    extend_mm: extend,
                },
                bore.object,
            );
            self.drains.push(hole);
            if self.hole_keep {
                self.spawn_plug(&hole, bore.wall, bore.object, plugs);
                plugs += 1;
            }
        }
        self.touch();
        (bores.len(), plugs)
    }

    /// Puts the plug for `hole` on the plate beside model `source`, the
    /// `slot`th in a row there, and returns its id. The plug is the `wall`
    /// long piece the hole took out of the model, narrower all round by
    /// the fit gap so it slides back in, and stands on its inner end with
    /// the face that shows on top, clear of the plate's marks.
    fn spawn_plug(&mut self, hole: &DrainHole, wall: f32, source: u64, slot: usize) -> u64 {
        // The hole narrows from its mouth, `extend` out past the surface,
        // to its inner end.
        let span = (hole.extend_mm + hole.depth_mm).max(0.05);
        let radius_at = |t: f32| {
            let f = ((t + hole.extend_mm) / span).clamp(0.0, 1.0);
            hole.radius_mm + (hole.inner_radius() - hole.radius_mm) * f
        };
        let fit = self.plug_fit_mm.clamp(0.0, 1.0);
        let wall = wall.clamp(0.2, hole.depth_mm.max(0.2));
        let face = (radius_at(0.0) - fit).max(0.1);
        let end = (radius_at(wall) - fit).max(0.1);
        let name = format!(
            "{} plug",
            self.object(source).map_or("Hole", |obj| obj.name.as_str())
        );
        let plug = self.spawn_object(name, supports::plug_mesh(face, end, wall));
        // In a row off the model's +X side, or another side with room on
        // the plate.
        if let Some((min, max)) = self.object(source).and_then(Self::world_bounds) {
            let half = face.max(end);
            let reach = 4.0 + half + slot as f32 * (2.0 * half + 3.0);
            let mid = 0.5 * (min + max);
            let sides = [
                Vec3::new(max.x + reach, mid.y, 0.0),
                Vec3::new(min.x - reach, mid.y, 0.0),
                Vec3::new(mid.x, max.y + reach, 0.0),
                Vec3::new(mid.x, min.y - reach, 0.0),
            ];
            let fits = |p: &Vec3| {
                self.plate_mm.is_none_or(|plate| {
                    p.x >= half && p.y >= half && p.x + half <= plate.x && p.y + half <= plate.y
                })
            };
            let at = sides.iter().copied().find(fits).unwrap_or(sides[0]);
            if let Some(obj) = self.object_mut(plug) {
                obj.position.x = at.x;
                obj.position.y = at.y;
            }
        }
        self.drop_object(plug);
        plug
    }

    /// The hole into the space whose lowest point is `floor`, in one of
    /// `members`: straight up from the underside where that is off the
    /// plate and clear of tips, else in from the nearest side.
    fn bore_to(&self, floor: Vec3, wall: f32, members: &[u64], tips: &[Vec3]) -> Option<Bore> {
        let (outer, _, extend, _) = self.hole_dims();
        let start = floor + Vec3::Z * 0.1;
        for (r, dir) in aside() {
            // A step aside stays in the space: no surface in between.
            if r > 0.0 && self.first_hit(members, start, dir, r).is_some() {
                continue;
            }
            let Some((object, under)) = self.underside(start + dir * r, members) else {
                continue;
            };
            if under.z < ON_PLATE_MM {
                break;
            }
            if blocked(tips, under, outer, extend) {
                continue;
            }
            let thick = (floor.z - under.z).max(0.2);
            // A floor rises away from its lowest point: deeper by the step.
            return Some(Bore {
                object,
                mouth: under,
                axis: Vec3::Z,
                depth: thick + 1.0 + r,
                wall: thick,
            });
        }
        self.side_bore(floor + Vec3::Z * outer.max(0.5), Some(wall), members)
    }

    /// The vent into a cup whose floor's middle is `floor`, from `lift`
    /// above it: up through the floor where it stands clear of the plate
    /// and of tips, else in from the nearest side.
    fn vent_bore(&self, floor: Vec3, lift: f32, members: &[u64], tips: &[Vec3]) -> Option<Bore> {
        let (outer, _, extend, _) = self.hole_dims();
        let start = floor + Vec3::Z * lift;
        let found = self.floor_under(start, floor.z, members);
        // With nothing under it, the plate is the cup's floor.
        if found.is_none() && floor.z >= ON_PLATE_MM {
            return None;
        }
        let mut side = found.is_none_or(|(_, _, under)| under.z < ON_PLATE_MM);
        if let Some(first) = found.filter(|_| !side) {
            for (r, dir) in aside() {
                if r > 0.0 && self.first_hit(members, start, dir, r).is_some() {
                    continue;
                }
                let Some((object, upper, under)) =
                    self.floor_under(start + dir * r, floor.z, members)
                else {
                    continue;
                };
                if (upper.z - first.1.z).abs() >= 0.3 || under.z < ON_PLATE_MM {
                    continue;
                }
                if blocked(tips, under, outer, extend) {
                    continue;
                }
                return Some(Bore {
                    object,
                    mouth: under,
                    axis: Vec3::Z,
                    // Through the floor and a millimetre into the cup.
                    depth: upper.z - under.z + 1.0,
                    wall: (upper.z - under.z).max(0.2),
                });
            }
            side = true;
        }
        // A hollow's floor is the model's inside: how deep its wall is
        // comes from the model that holds it.
        let wall = found
            .and_then(|(id, ..)| self.object(id))
            .and_then(|obj| self.hollow_span(obj.assembly_id()))
            .map(|(wall, ..)| wall);
        side.then(|| self.side_bore(floor + Vec3::Z * outer.max(lift), wall, members))
            .flatten()
    }

    /// The floor straight under `start`: the model it is in, its upper
    /// face and its underside, on the model whose floor is highest there.
    /// Inside a hollow the floor's upper face is the hollow's bottom,
    /// at `floor_z`, and the model's own surface is its underside.
    fn floor_under(&self, start: Vec3, floor_z: f32, members: &[u64]) -> Option<(u64, Vec3, Vec3)> {
        let down = Vec3::NEG_Z;
        let mut best: Option<(u64, Vec3, Vec3)> = None;
        for &id in members {
            let Some(obj) = self.object(id) else {
                continue;
            };
            let (_, bvh) = self.shape(obj);
            let Some(upper) = bvh.raycast(start, down, 1000.0) else {
                continue;
            };
            let (top, under) = if upper.normal.z > 0.0 {
                let Some(under) = bvh.raycast(upper.point + down * 1e-3, down, 1000.0) else {
                    continue;
                };
                if under.normal.z >= 0.0 {
                    continue;
                }
                (upper.point, under.point)
            } else {
                // Inside the model: the floor is the bottom of a hollow.
                (Vec3::new(start.x, start.y, floor_z), upper.point)
            };
            if best.is_none_or(|(_, near, _)| top.z > near.z) {
                best = Some((id, top, under));
            }
        }
        best
    }

    /// The model surface under `at`, which is inside a model: the model
    /// and the point where a hole straight up from below would start.
    fn underside(&self, at: Vec3, members: &[u64]) -> Option<(u64, Vec3)> {
        let (t, id, normal) = self.first_hit(members, at, Vec3::NEG_Z, 1000.0)?;
        (normal.z < 0.0).then_some((id, at - Vec3::Z * t))
    }

    /// The shortest level hole from `p` out through the side of the
    /// model, with `p` inside a hollow of `wall` thick walls, or inside a
    /// cup when `wall` is `None`.
    fn side_bore(&self, p: Vec3, wall: Option<f32>, members: &[u64]) -> Option<Bore> {
        let mut best: Option<(f32, f32, u64, Vec3)> = None;
        for step in 0..16 {
            let a = step as f32 * std::f32::consts::TAU / 16.0;
            let dir = Vec3::new(a.cos(), a.sin(), 0.0);
            let Some((t, id, normal)) = self.first_hit(members, p, dir, 1000.0) else {
                continue;
            };
            // From inside a cup the ray goes into its wall first.
            let (out, thick, id) = if normal.dot(dir) > 0.0 {
                (t, None, id)
            } else {
                let Some((t2, id2, normal2)) =
                    self.first_hit(members, p + dir * (t + 1e-3), dir, 1000.0)
                else {
                    continue;
                };
                if normal2.dot(dir) <= 0.0 {
                    continue;
                }
                (t + 1e-3 + t2, Some(t2), id2)
            };
            let thick = thick.unwrap_or(out);
            if best.is_none_or(|(d, ..)| out < d) {
                best = Some((out, thick, id, dir));
            }
        }
        let (out, thick, object, dir) = best?;
        let mouth = p + dir * out;
        let axis = -dir;
        let (depth, wall) = match wall {
            // Through the wall and a millimetre into the hollow; all the
            // way to `p` when the hollow does not show along the way.
            Some(wall) => match self.run_from(mouth, axis, object) {
                Run::Hollow(t) if t < out => (t + 1.0, t),
                _ => (out + 1.0, wall.min(out)),
            },
            None => (thick + 1.0, thick),
        };
        Some(Bore {
            object,
            mouth,
            axis,
            depth,
            wall: wall.max(0.2),
        })
    }

    /// How a hole from `origin` on model `id`, running along `axis`, goes
    /// on: into the model's hollow after its wall, or through solid model
    /// and out.
    fn run_from(&self, origin: Vec3, axis: Vec3, id: u64) -> Run {
        let Some(obj) = self.object(id) else {
            return Run::Solid(0.0);
        };
        let (_, bvh) = self.shape(obj);
        let out = bvh
            .raycast(origin + axis * 0.02, axis, 1000.0)
            .filter(|hit| hit.normal.dot(axis) > 0.0)
            .map_or(1000.0, |hit| hit.t + 0.02);
        let Some((wall, bottom, top)) = self.hollow_span(obj.assembly_id()) else {
            return Run::Solid(out);
        };
        // The hollow starts a wall deep, past the caps: the first point
        // that far from every surface.
        let wall = wall.max(0.1);
        let mut t = 0.05;
        while t < out {
            let p = origin + axis * t;
            if p.z > bottom
                && p.z < top
                && bvh
                    .closest_point(p, wall)
                    .is_none_or(|(d, ..)| d >= wall - 0.02)
            {
                return Run::Hollow(t);
            }
            t += 0.05;
        }
        Run::Solid(out)
    }

    /// The hollow of assembly `group` as slicing carves it: its wall, and
    /// the heights between which it is carved, inside the caps. `None`
    /// when the group prints solid.
    fn hollow_span(&self, group: u64) -> Option<(f32, f32, f32)> {
        let mut from: Option<&Object> = None;
        let (mut low, mut high) = (f32::INFINITY, f32::NEG_INFINITY);
        for obj in &self.objects {
            if obj.assembly_id() != group || obj.kind == VolumeKind::Negative {
                continue;
            }
            if from.is_none() && obj.hollow {
                from = Some(obj);
            }
            if let Some((min, max)) = Self::world_bounds(obj) {
                low = low.min(min.z);
                high = high.max(max.z);
            }
        }
        let from = from?;
        let bottom = if from.bottom_cap_mm > 0.0 {
            low + from.bottom_cap_mm
        } else {
            f32::NEG_INFINITY
        };
        let top = if from.top_cap_mm > 0.0 {
            high - from.top_cap_mm
        } else {
            f32::INFINITY
        };
        Some((from.wall_mm, bottom, top))
    }

    /// Runs each hole in model `id`'s assembly on into the hollow where
    /// a thicker wall or cap left it short, so it still drains. Returns
    /// how many were deepened.
    pub fn deepen_drains(&mut self, id: u64) -> usize {
        let Some(group) = self.object(id).map(Object::assembly_id) else {
            return 0;
        };
        let mut deeper = Vec::new();
        for drain in &self.drains {
            let Some(on) = drain.object_id else {
                continue;
            };
            if self.object(on).is_none_or(|obj| obj.assembly_id() != group) {
                continue;
            }
            let (mouth, axis) = self.drain_world(drain);
            if let Run::Hollow(wall) = self.run_from(mouth, axis, on)
                && drain.depth_mm < wall + 0.5
            {
                deeper.push((drain.id, wall + 1.0));
            }
        }
        for (hole, depth) in &deeper {
            if let Some(drain) = self.drains.iter_mut().find(|d| d.id == *hole) {
                drain.depth_mm = *depth;
            }
        }
        if !deeper.is_empty() {
            self.touch();
        }
        deeper.len()
    }

    /// The nearest surface of `members` a ray meets within `reach`: how
    /// far, on which model, and its outward normal.
    fn first_hit(
        &self,
        members: &[u64],
        origin: Vec3,
        dir: Vec3,
        reach: f32,
    ) -> Option<(f32, u64, Vec3)> {
        let mut best: Option<(f32, u64, Vec3)> = None;
        for &id in members {
            let Some(obj) = self.object(id) else {
                continue;
            };
            if let Some(hit) = self.shape(obj).1.raycast(origin, dir, reach)
                && best.is_none_or(|(t, ..)| hit.t < t)
            {
                best = Some((hit.t, id, hit.normal));
            }
        }
        best
    }

    /// Every support tip, in plate coordinates.
    fn tip_points(&self) -> Vec<Vec3> {
        self.supports
            .iter()
            .map(|support| self.support_world(support).0)
            .collect()
    }
}

/// Whether a hole straight up from `under` would cut one of `tips`.
fn blocked(tips: &[Vec3], under: Vec3, outer: f32, extend: f32) -> bool {
    let clear = outer + TIP_CLEARANCE_MM;
    tips.iter().any(|tip| {
        (tip.z - under.z).abs() < extend + 1.0 && tip.truncate().distance(under.truncate()) < clear
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::box_mesh;
    use crate::printer::{Machine, PrintSettings};

    /// A 20 mm box, hollow with the default 2 mm wall and 1.5 mm caps,
    /// its bottom `lift` above the plate.
    fn hollow_box(doc: &mut Document, lift: f32) -> u64 {
        let id = doc.add_mesh(
            "box".into(),
            box_mesh([30.0, 20.0, 0.0], [50.0, 40.0, 20.0]),
        );
        let obj = doc.object_mut(id).unwrap();
        obj.hollow = true;
        obj.position.z = lift;
        id
    }

    /// Suction cups and sealed hollows in a slice of the plate.
    fn sealed(doc: &Document) -> usize {
        let mut machine = Machine::photon_m3_max();
        (machine.rotate_180, machine.mirror_x, machine.mirror_y) = (false, false, false);
        (machine.res_x, machine.res_y) = (400, 300);
        (machine.pixel_um, machine.pixel_um_y) = (200.0, 200.0);
        (machine.size_x, machine.size_y, machine.size_z) = (80.0, 60.0, 100.0);
        let settings = PrintSettings {
            layer_mm: 0.1,
            ..PrintSettings::default()
        };
        crate::slice::stack::slice_groups(
            doc.solid_groups(),
            &doc.drain_inputs(),
            machine,
            &settings,
            None,
            None,
        )
        .unwrap()
        .cups
        .len()
    }

    #[test]
    fn a_lifted_hollow_drains_up_through_its_floor() {
        let mut doc = Document::new();
        let id = hollow_box(&mut doc, 5.0);
        assert_eq!(sealed(&doc), 1);
        let done = doc.drain_lowest(id).unwrap();
        assert_eq!(
            done,
            Drained {
                spaces: 1,
                drained: 0,
                holes: 1,
                plugs: 0
            }
        );
        let hole = doc.drains[0];
        assert_eq!(hole.object_id, Some(id));
        let (mouth, axis) = doc.drain_world(&hole);
        // Up from the middle of the underside, through the 2 mm floor.
        assert!(
            (mouth - Vec3::new(40.0, 30.0, 5.0)).length() < 1.0,
            "{mouth:?}"
        );
        assert!((axis - Vec3::Z).length() < 1e-4, "{axis:?}");
        assert!((2.8..4.5).contains(&hole.depth_mm), "{}", hole.depth_mm);
        assert_eq!(sealed(&doc), 0);
        // Once is enough.
        let again = doc.drain_lowest(id).unwrap();
        assert_eq!((again.spaces, again.drained, again.holes), (0, 1, 0));
        assert!(doc.undrained_hollows().is_empty());
        // A solid model has nothing to drain.
        doc.object_mut(id).unwrap().hollow = false;
        assert_eq!(doc.drain_lowest(id), None);
    }

    #[test]
    fn a_hollow_on_the_plate_drains_from_its_side() {
        let mut doc = Document::new();
        let id = hollow_box(&mut doc, 0.0);
        assert_eq!(doc.drain_lowest(id).unwrap().holes, 1);
        let hole = doc.drains[0];
        let (mouth, axis) = doc.drain_world(&hole);
        assert!(axis.z.abs() < 1e-4, "level: {axis:?}");
        let on_side = [
            mouth.x - 30.0,
            mouth.x - 50.0,
            mouth.y - 20.0,
            mouth.y - 40.0,
        ]
        .iter()
        .any(|d| d.abs() < 0.05);
        assert!(on_side, "{mouth:?}");
        // Its lower edge level with the hollow's floor, a wall up.
        let bottom = mouth.z - hole.radius_mm;
        assert!((bottom - 2.0).abs() < 0.4, "{mouth:?}");
        assert!((2.8..4.0).contains(&hole.depth_mm), "{}", hole.depth_mm);
        assert_eq!(sealed(&doc), 0);
    }

    #[test]
    fn holes_move_turn_and_lift_with_their_model() {
        let mut doc = Document::new();
        let id = hollow_box(&mut doc, 0.0);
        doc.drain_lowest(id).unwrap();
        let hole = doc.drains[0];
        let (before, _) = doc.drain_world(&hole);
        doc.object_mut(id).unwrap().position += Vec3::new(10.0, -5.0, 3.0);
        let (moved, _) = doc.drain_world(&hole);
        assert!((moved - before - Vec3::new(10.0, -5.0, 3.0)).length() < 1e-4);
        // A quarter turn carries it round, still on the surface.
        doc.object_mut(id).unwrap().rotation_deg.z = 90.0;
        let (turned, axis) = doc.drain_world(&hole);
        let (_, bvh) = doc.shape(doc.object(id).unwrap());
        let (gap, ..) = bvh.closest_point(turned, 1.0).unwrap();
        assert!(gap < 0.01, "{turned:?} is {gap} mm off the surface");
        assert!(axis.z.abs() < 1e-4);
        // Supports lift the model, and the hole with it.
        let mut doc = Document::new();
        let id = hollow_box(&mut doc, 0.0);
        doc.drain_lowest(id).unwrap();
        let (before, _) = doc.drain_world(&doc.drains[0]);
        doc.selection = Selection::Object(id);
        assert!(doc.add_auto_supports());
        let (min, _) = Document::world_bounds(doc.object(id).unwrap()).unwrap();
        assert!(min.z > 1.0, "lifted {}", min.z);
        let (after, _) = doc.drain_world(&doc.drains[0]);
        assert!((after - before - Vec3::Z * min.z).length() < 1e-3);
        // Tips keep off its mouth.
        let reach = doc.drains[0].radius_mm + TIP_CLEARANCE_MM;
        for support in &doc.supports {
            let tip = doc.support_world(support).0;
            assert!(tip.distance(after) >= reach - 1e-3, "tip at {tip:?}");
        }
    }

    #[test]
    fn a_kept_plug_fits_back_in_its_hole() {
        let mut doc = Document::new();
        let id = hollow_box(&mut doc, 5.0);
        doc.hole_keep = true;
        doc.plug_fit_mm = 0.15;
        doc.drain_diameter_mm = 3.0;
        doc.drain_inner_mm = 3.0;
        assert_eq!(doc.drain_lowest(id).unwrap().plugs, 1);
        assert_eq!(doc.objects.len(), 2);
        let plug = doc
            .objects
            .iter()
            .find(|obj| obj.name == "box plug")
            .unwrap();
        let (lo, hi) = Document::world_bounds(plug).unwrap();
        // As long as the floor is thick, standing on the plate.
        assert!(lo.z.abs() < 1e-3);
        assert!((hi.z - lo.z - 2.0).abs() < 0.3, "{lo:?} {hi:?}");
        // 0.15 mm narrower all round than the 3 mm hole.
        assert!((hi.x - lo.x - 2.7).abs() < 0.05, "{lo:?} {hi:?}");
        let (mlo, mhi) = Document::world_bounds(doc.object(id).unwrap()).unwrap();
        assert!(lo.x > mhi.x || hi.x < mlo.x || lo.y > mhi.y || hi.y < mlo.y);
        // Off the plate's edge it goes to another side.
        let mut doc = Document::new();
        let id = hollow_box(&mut doc, 5.0);
        doc.hole_keep = true;
        doc.plate_mm = Some(Vec3::new(52.0, 60.0, 100.0));
        doc.drain_lowest(id).unwrap();
        let plug = doc
            .objects
            .iter()
            .find(|obj| obj.name == "box plug")
            .unwrap();
        let (lo, hi) = Document::world_bounds(plug).unwrap();
        assert!(hi.x < 30.0 && lo.x > 0.0, "{lo:?} {hi:?}");
        // One undo takes the hole and the plug back.
        assert!(doc.undo());
        assert_eq!(doc.objects.len(), 1);
        assert!(doc.drains.is_empty());
        assert!(doc.redo());
        assert_eq!(doc.objects.len(), 2);
        assert_eq!(doc.drains.len(), 1);
    }

    #[test]
    fn a_thicker_cap_deepens_the_hole() {
        let mut doc = Document::new();
        let id = hollow_box(&mut doc, 5.0);
        doc.drain_lowest(id).unwrap();
        let before = doc.drains[0].depth_mm;
        assert_eq!(doc.deepen_drains(id), 0);
        doc.object_mut(id).unwrap().bottom_cap_mm = 5.0;
        assert_eq!(doc.deepen_drains(id), 1);
        let after = doc.drains[0].depth_mm;
        assert!((after - 6.0).abs() < 0.2, "{before} → {after}");
        assert_eq!(doc.deepen_drains(id), 0);
        assert_eq!(sealed(&doc), 0);
    }

    #[test]
    fn a_models_holes_go_and_come_back_with_it() {
        let mut doc = Document::new();
        let id = hollow_box(&mut doc, 5.0);
        doc.drain_lowest(id).unwrap();
        doc.selection = Selection::Object(id);
        doc.delete_selection();
        assert!(doc.objects.is_empty() && doc.drains.is_empty());
        assert!(doc.undo());
        assert_eq!(doc.drains.len(), 1);
        assert_eq!(doc.drains[0].object_id, Some(id));
        assert!(doc.redo());
        assert!(doc.drains.is_empty());
        assert!(doc.undo());
        // A copy has its own hole, where the model's is on it.
        let copy = doc.duplicate(id).unwrap();
        assert_eq!(doc.drains.len(), 2);
        let theirs: Vec<Vec3> = doc
            .drains
            .iter()
            .map(|drain| {
                let on = drain.object_id.unwrap();
                let (min, _) = Document::world_bounds(doc.object(on).unwrap()).unwrap();
                doc.drain_world(drain).0 - min
            })
            .collect();
        assert!((theirs[0] - theirs[1]).length() < 1e-3, "{theirs:?}");
        assert!(doc.drains.iter().any(|d| d.object_id == Some(copy)));
        // Cut through, the hole stays in the lower piece, where it was.
        let (mouth, _) = doc.drain_world(&doc.drains[0]);
        doc.cut_at_z(id, 15.0, None).unwrap();
        let hole = doc.drains.iter().find(|d| d.object_id == Some(id)).unwrap();
        assert!((doc.drain_world(hole).0 - mouth).length() < 1e-3);
    }
}
