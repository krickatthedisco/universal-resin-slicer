//! Cutting round a limb, in the window: the nodes the cut goes through,
//! put, moved and taken away on the model itself.

use super::*;
use crate::csg::limb::{self, Frees, Peg, Ring, RingError, Tracer};
use crate::csg::{ConnectorKind, ConnectorShape, Connectors, CsgError};
use crate::cutting::{Part, Split};
use glam::{Quat, Vec2};

/// Nodes a wrapped limb starts with.
const NODES: usize = 8;
/// How near the pointer must be to a node to take it, in points: a finger
/// hides more than an arrow.
fn grab() -> f32 {
    if touch::on() { 22.0 } else { 12.0 }
}

/// A cut being drawn.
#[derive(Clone, Default)]
struct Loop {
    nodes: Vec<Vec3>,
    /// The cut through them, once there are enough.
    ring: Option<Ring>,
    frees: Option<Frees>,
    peg: OwnPeg,
    /// The peg that makes, as it will be cut.
    shown: Option<Peg>,
}

/// What was changed on a cut's peg by hand. The rest suits the limb.
#[derive(Clone, Copy, PartialEq)]
struct OwnPeg {
    at: Option<Vec3>,
    wide: Option<f32>,
    long: Option<f32>,
    /// From square to the cut, in the axes of its plane.
    turn: Quat,
}

impl Default for OwnPeg {
    fn default() -> Self {
        OwnPeg {
            at: None,
            wide: None,
            long: None,
            turn: Quat::IDENTITY,
        }
    }
}

/// The handles on a peg.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Handle {
    /// Slides it over the cut.
    Move,
    /// Makes all of it bigger or smaller.
    Size,
    /// Makes it longer or shorter.
    Long,
    /// Turns it round one of its own axes.
    Spin(usize),
}

/// The peg's axes and the handles round it, on the screen.
struct Gizmo {
    peg: Peg,
    middle: Vec3,
    axes: [Vec3; 3],
    /// The circles' radius, in mm.
    radius: f32,
    handles: Vec<(Handle, egui::Pos2)>,
}

impl Gizmo {
    /// Where a circle is `deg` round from its first axis.
    fn on_circle(&self, k: usize, angle: f32) -> Vec3 {
        let (a, b) = (self.axes[(k + 1) % 3], self.axes[(k + 2) % 3]);
        self.middle + (a * angle.cos() + b * angle.sin()) * self.radius
    }
}

/// A peg handle being dragged, and the peg as the drag began.
#[derive(Clone, Copy)]
struct PegDrag {
    handle: Handle,
    start: egui::Pos2,
    peg: Peg,
    turn: Quat,
    /// Where on its circle it was taken hold of.
    held: f32,
    radius: f32,
}

/// The circles' colours: red, green and blue for X, Y and Z.
const AXES: [egui::Color32; 3] = [
    egui::Color32::from_rgb(240, 85, 80),
    egui::Color32::from_rgb(110, 210, 90),
    egui::Color32::from_rgb(90, 150, 255),
];

pub(super) struct Limbs {
    loops: Vec<Loop>,
    /// The cut and the node last worked on.
    now: usize,
    node: Option<usize>,
    dragging: bool,
    peg_drag: Option<PegDrag>,
    /// When the peg's numbers last changed.
    peg_edited: f64,
    /// Every node is put by hand, instead of a click wrapping the limb.
    by_hand: bool,
    /// The nodes before each change, to undo.
    past: Vec<Vec<(Vec<Vec3>, OwnPeg)>>,
    /// The model and place the nodes belong to.
    key: u64,
    tracer: Option<(u64, Arc<Tracer>)>,
    pub connectors: Connectors,
}

impl Default for Limbs {
    fn default() -> Self {
        Limbs {
            loops: Vec::new(),
            now: 0,
            node: None,
            dragging: false,
            peg_drag: None,
            peg_edited: 0.0,
            by_hand: false,
            past: Vec::new(),
            key: 0,
            tracer: None,
            connectors: Connectors {
                kind: ConnectorKind::Plug,
                // A single round peg would let the limb turn.
                shape: ConnectorShape::DShape,
                count: 1,
                ..Connectors::default()
            },
        }
    }
}

impl Limbs {
    fn remember(&mut self) {
        self.past.push(
            self.loops
                .iter()
                .map(|l| (l.nodes.clone(), l.peg))
                .collect(),
        );
        if self.past.len() > 200 {
            self.past.remove(0);
        }
    }

    /// Works out the pegs again, for the cuts as they are.
    fn seat_pegs(&mut self, tracer: &Tracer) {
        for l in &mut self.loops {
            l.shown = (self.connectors.kind != ConnectorKind::None)
                .then_some(l.ring.as_ref())
                .flatten()
                .and_then(|ring| {
                    let own = &l.peg;
                    let seat = ring.seat(own.at)?;
                    let size = [own.wide, own.long];
                    tracer.peg(ring, &self.connectors, &seat, size, own.turn)
                });
        }
    }

    /// Works out a cut again from its nodes. False when none goes through
    /// them all.
    fn trace(&mut self, tracer: &Tracer, which: usize) -> Result<(), RingError> {
        let Some(l) = self.loops.get_mut(which) else {
            return Ok(());
        };
        if l.nodes.is_empty() || (self.by_hand && l.nodes.len() < 3) {
            l.ring = None;
            l.frees = None;
            return Ok(());
        }
        let mut ring = tracer.ring(&l.nodes, false)?;
        // The limb stays on the side it was.
        if let Some(was) = &l.ring
            && was.frame.normal.dot(ring.frame.normal) < 0.0
        {
            ring.turn_over();
        }
        l.ring = Some(ring);
        self.seat_pegs(tracer);
        Ok(())
    }

    /// Finds which cuts free a piece.
    fn check(&mut self, tracer: &Tracer) {
        let (at, mut rings): (Vec<usize>, Vec<Ring>) = self
            .loops
            .iter()
            .enumerate()
            .filter_map(|(i, l)| Some((i, l.ring.clone()?)))
            .unzip();
        let frees = tracer.free(&mut rings);
        for ((i, ring), f) in at.into_iter().zip(rings).zip(frees) {
            self.loops[i].ring = Some(ring);
            self.loops[i].frees = Some(f);
        }
        self.seat_pegs(tracer);
    }

    fn drop_empty(&mut self) {
        self.loops.retain(|l| !l.nodes.is_empty());
        self.now = self.now.min(self.loops.len().saturating_sub(1));
    }
}

fn why(err: RingError) -> &'static str {
    match err {
        RingError::Open => "No way round there · if the model has holes, Design → Mesh mends them",
        RingError::Apart => "The cut cannot reach that spot from the others",
    }
}

impl AmberApp {
    /// Whether the plate takes nodes of a cut round a limb.
    pub(super) fn ringing(&self) -> bool {
        self.view == View::Design
            && self.tool == Tool::Cut
            && self.cad.method == super::modeling::CutMethod::Limb
    }

    /// The model ready to trace on. Nodes put on another model, or before
    /// it moved, are dropped.
    fn limb_tracer(&mut self, id: u64) -> Option<Arc<Tracer>> {
        let obj = self.doc.object(id)?;
        let mut h = crate::supports::Fnv::new();
        h.u64(id);
        h.u64(obj.mesh_rev);
        h.vec3(obj.position);
        h.vec3(obj.rotation_deg);
        h.vec3(obj.scale);
        let key = h.finish();
        let limbs = &mut self.cad.limbs;
        if limbs.key != key {
            limbs.key = key;
            limbs.loops.clear();
            limbs.past.clear();
            limbs.node = None;
            limbs.dragging = false;
            limbs.peg_drag = None;
        }
        if let Some((k, tracer)) = &limbs.tracer
            && *k == key
        {
            return Some(Arc::clone(tracer));
        }
        let (world, _) = self.doc.shape(obj);
        let tracer = Arc::new(Tracer::new(&world));
        self.cad.limbs.tracer = Some((key, Arc::clone(&tracer)));
        Some(tracer)
    }

    fn reseat_pegs(&mut self, id: u64) {
        if let Some(tracer) = self.limb_tracer(id) {
            self.cad.limbs.seat_pegs(&tracer);
        }
        self.limbs_changed();
    }

    fn limbs_changed(&mut self) {
        self.view_rev = self.view_rev.wrapping_add(1);
    }

    /// Whether nothing of the model hides this place from the camera.
    fn node_in_sight(&self, rect: egui::Rect, p: Vec3) -> bool {
        let Some(at) = self.to_screen(rect, p) else {
            return false;
        };
        let rel = (at - rect.min) / rect.size();
        let aspect = (rect.width() / rect.height().max(1.0)).clamp(0.2, 5.0);
        let (origin, dir) = self.camera.ray(rel.x, rel.y, aspect);
        self.visible_hit(origin, dir).is_none_or(|(_, hit, _)| {
            let slack = 0.2 + (p - origin).length() * 0.004;
            (hit - origin).length() > (p - origin).length() - slack
        })
    }

    /// The node under the pointer: which cut, and which of its nodes.
    fn node_under(&self, rect: egui::Rect, pointer: egui::Pos2) -> Option<(usize, usize)> {
        let mut near: Vec<(f32, usize, usize)> = Vec::new();
        for (i, l) in self.cad.limbs.loops.iter().enumerate() {
            for (k, p) in l.nodes.iter().enumerate() {
                if let Some(at) = self.to_screen(rect, *p) {
                    let d = at.distance(pointer);
                    if d <= grab() && self.node_in_sight(rect, *p) {
                        near.push((d, i, k));
                    }
                }
            }
        }
        near.into_iter()
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, i, k)| (i, k))
    }

    /// A drag that starts on a node moves it. Any other turns the view, to
    /// reach the far side. True while a node is dragged.
    pub(super) fn limb_drag(&mut self, response: &egui::Response) -> bool {
        if response.drag_started_by(egui::PointerButton::Primary) && !self.shaping() {
            let start = response.ctx.input(|i| i.pointer.press_origin());
            if let Some(p) = start
                && let Some(drag) = self.peg_handle_under(response, p)
            {
                self.cad.limbs.remember();
                self.cad.limbs.peg_drag = Some(drag);
            }
            let node = start.and_then(|p| self.node_under(response.rect, p));
            match node {
                _ if self.cad.limbs.peg_drag.is_some() => {}
                Some((i, k)) => {
                    self.cad.limbs.remember();
                    self.cad.limbs.now = i;
                    self.cad.limbs.node = Some(k);
                    self.cad.limbs.dragging = true;
                }
                None => self.support_orbit = true,
            }
        }
        if let Some(drag) = self.cad.limbs.peg_drag {
            self.drag_peg(response, drag);
            return true;
        }
        if !self.cad.limbs.dragging {
            return false;
        }
        let Some(id) = self.design_target() else {
            self.cad.limbs.dragging = false;
            return false;
        };
        let Some(tracer) = self.limb_tracer(id) else {
            return false;
        };
        if response.dragged_by(egui::PointerButton::Primary)
            && response.drag_delta() != egui::Vec2::ZERO
            && let Some((origin, dir)) = self.pointer_ray(response)
            && let Some((hit, point, _)) = self.visible_hit(origin, dir)
            && self.doc.owner(hit) == id
        {
            let limbs = &mut self.cad.limbs;
            let (i, k) = (limbs.now, limbs.node.unwrap_or(0));
            if let Some(node) = limbs.loops.get_mut(i).and_then(|l| l.nodes.get_mut(k)) {
                let was = std::mem::replace(node, point);
                // It stops where the cut can no longer follow.
                if limbs.trace(&tracer, i).is_err() {
                    limbs.loops[i].nodes[k] = was;
                }
            }
            self.limbs_changed();
        }
        if response.drag_stopped() {
            self.cad.limbs.dragging = false;
            self.cad.limbs.check(&tracer);
            self.limbs_changed();
        }
        true
    }

    /// A click on the model: wraps the limb there, or adds a node.
    pub(super) fn limb_click(&mut self, response: &egui::Response, origin: Vec3, dir: Vec3) {
        if let Some((i, k)) = response
            .interact_pointer_pos()
            .and_then(|p| self.node_under(response.rect, p))
        {
            self.cad.limbs.now = i;
            self.cad.limbs.node = Some(k);
            self.limbs_changed();
            return;
        }
        let Some((id, point, _)) = self.visible_hit(origin, dir) else {
            return;
        };
        let id = self.doc.owner(id);
        if self.design_target() != Some(id) {
            self.doc.selection = Selection::Object(id);
            self.picked.clear();
            self.picked.insert(id);
        }
        let Some(tracer) = self.limb_tracer(id) else {
            return;
        };
        let limbs = &mut self.cad.limbs;
        limbs.remember();
        // A click well away from the cut starts one on another limb.
        let near = |l: &Loop| {
            l.ring.as_ref().is_some_and(|r| {
                let gap = r.line.iter().map(|p| p.distance(point));
                gap.fold(f32::MAX, f32::min) < r.across() * 0.6
            })
        };
        if !limbs.by_hand && !limbs.loops.get(limbs.now).is_some_and(near) {
            if let Some(i) = limbs.loops.iter().position(near) {
                limbs.now = i;
            } else {
                match tracer.ring(&[point], false) {
                    Ok(ring) => {
                        limbs.loops.push(Loop {
                            nodes: ring.nodes(NODES, point),
                            ring: Some(ring),
                            ..Loop::default()
                        });
                        limbs.now = limbs.loops.len() - 1;
                        limbs.node = Some(0);
                        limbs.check(&tracer);
                        self.status = "Wrapped at its narrowest · drag the nodes to adjust".into();
                    }
                    Err(err) => {
                        limbs.past.pop();
                        self.status = why(err).into();
                    }
                }
                self.limbs_changed();
                return;
            }
        }
        if limbs.loops.is_empty() {
            limbs.loops.push(Loop::default());
            limbs.now = 0;
        }
        let i = limbs.now;
        limbs.loops[i].nodes.push(point);
        match limbs.trace(&tracer, i) {
            Ok(()) => {
                limbs.node = Some(limbs.loops[i].nodes.len() - 1);
                limbs.check(&tracer);
                self.status = "Node added".into();
            }
            Err(err) => {
                limbs.loops[i].nodes.pop();
                limbs.past.pop();
                self.status = why(err).into();
            }
        }
        self.limbs_changed();
    }

    /// Takes away the node under the pointer. False when there is none.
    pub(super) fn limb_right_click(&mut self, response: &egui::Response) -> bool {
        let Some((i, k)) = response
            .interact_pointer_pos()
            .and_then(|p| self.node_under(response.rect, p))
        else {
            return false;
        };
        self.cad.limbs.now = i;
        self.cad.limbs.node = Some(k);
        self.delete_node();
        true
    }

    /// Takes away the node last worked on. False when there is none.
    pub(super) fn delete_node(&mut self) -> bool {
        let (i, Some(k)) = (self.cad.limbs.now, self.cad.limbs.node) else {
            return false;
        };
        let Some(tracer) = self.design_target().and_then(|id| self.limb_tracer(id)) else {
            return false;
        };
        let limbs = &mut self.cad.limbs;
        if limbs.loops.get(i).is_none_or(|l| k >= l.nodes.len()) {
            return false;
        }
        limbs.remember();
        let gone = limbs.loops[i].nodes.remove(k);
        if let Err(err) = limbs.trace(&tracer, i) {
            limbs.loops[i].nodes.insert(k, gone);
            limbs.past.pop();
            self.status = why(err).into();
        } else {
            let left = limbs.loops[i].nodes.len();
            limbs.node = (left > 0).then(|| k.min(left - 1));
            limbs.drop_empty();
            limbs.check(&tracer);
            self.status = "Node taken away".into();
        }
        self.limbs_changed();
        true
    }

    /// Takes back the last change to the nodes. False when there is none.
    pub(super) fn undo_nodes(&mut self) -> bool {
        let Some(tracer) = self.design_target().and_then(|id| self.limb_tracer(id)) else {
            return false;
        };
        let limbs = &mut self.cad.limbs;
        let Some(nodes) = limbs.past.pop() else {
            return false;
        };
        limbs.loops = nodes
            .into_iter()
            .map(|(nodes, peg)| Loop {
                nodes,
                peg,
                ..Loop::default()
            })
            .collect();
        for i in 0..limbs.loops.len() {
            // They had a cut before, so they have one now.
            let _ = limbs.trace(&tracer, i);
        }
        limbs.node = None;
        limbs.now = limbs.loops.len().saturating_sub(1);
        limbs.check(&tracer);
        self.limbs_changed();
        self.status = "Undone".into();
        true
    }

    /// Puts the nodes of the current cut evenly round it, on a plane if
    /// `flat`.
    fn even_nodes(&mut self, id: u64, flat: bool) {
        let Some(tracer) = self.limb_tracer(id) else {
            return;
        };
        let limbs = &mut self.cad.limbs;
        let Some(l) = limbs.loops.get(limbs.now) else {
            return;
        };
        let Some(&first) = l.nodes.first() else {
            return;
        };
        let ring = match (flat, &l.ring) {
            (false, Some(ring)) => ring.clone(),
            _ => match tracer.ring(&l.nodes, true) {
                Ok(ring) => ring,
                Err(err) => {
                    self.status = why(err).into();
                    return;
                }
            },
        };
        let count = l.nodes.len().max(NODES);
        limbs.remember();
        let i = limbs.now;
        limbs.loops[i].nodes = ring.nodes(count, first);
        if limbs.trace(&tracer, i).is_err() {
            limbs.loops[i].ring = Some(ring);
        }
        limbs.node = None;
        limbs.check(&tracer);
        self.limbs_changed();
    }

    /// The handles of the current cut's peg: circles round its middle,
    /// and grips for its size, length and place.
    fn gizmo(&self, rect: egui::Rect) -> Option<Gizmo> {
        let limbs = &self.cad.limbs;
        let peg = limbs.loops.get(limbs.now)?.shown?;
        let middle = peg.middle();
        let at = self.to_screen(rect, middle)?;
        let f = peg.frame;
        let axes = [f.u, f.v, f.normal];
        // The same size on the screen at any zoom, and clear of the peg.
        let c = peg.connectors;
        let eye = (self.camera.ray(0.5, 0.5, 1.0).0 - middle).length();
        let mm = self.pick_radius_mm(rect, eye).max(1e-4);
        let probe = self.to_screen(rect, middle + self.camera.up() * mm)?;
        let px = at.distance(probe).max(0.5) / mm;
        let bulk = Vec2::new(
            c.size_mm * 0.71,
            peg.reach().max((peg.tip() - middle).length()),
        );
        let radius = (76.0 / px).max(bulk.length() * 1.15);
        let mut gizmo = Gizmo {
            peg,
            middle,
            axes,
            radius,
            handles: vec![(Handle::Move, at)],
        };
        // Out from the middle, far enough to take hold of.
        let grip = |p: Vec3, least: f32| {
            let d = self.to_screen(rect, p)? - at;
            let long = d.length();
            (long > 0.5).then(|| at + d * (long.max(least) / long))
        };
        let side = (f.u + f.v).normalize() * c.size_mm * 0.5;
        gizmo
            .handles
            .extend(grip(middle + side, 32.0).map(|p| (Handle::Size, p)));
        if c.kind != ConnectorKind::Magnet && c.shape != ConnectorShape::Sphere {
            gizmo
                .handles
                .extend(grip(peg.tip(), 32.0).map(|p| (Handle::Long, p)));
        }
        for k in 0..3 {
            // On the near half of its circle.
            let near = (0..4)
                .map(|q| (q as f32 + 0.5) * std::f32::consts::FRAC_PI_2)
                .map(|a| gizmo.on_circle(k, a))
                .min_by(|a, b| {
                    let eye = self.camera.eye();
                    a.distance_squared(eye).total_cmp(&b.distance_squared(eye))
                })?;
            if let Some(p) = self.to_screen(rect, near) {
                gizmo.handles.push((Handle::Spin(k), p));
            }
        }
        Some(gizmo)
    }

    /// A circle's line on the screen, and which of it is the near half.
    fn circle_line(&self, rect: egui::Rect, g: &Gizmo, k: usize) -> Vec<(egui::Pos2, bool, f32)> {
        const STEPS: usize = 72;
        let eye = self.camera.eye();
        let depth = (g.middle - eye).length();
        (0..=STEPS)
            .filter_map(|i| {
                let a = i as f32 * std::f32::consts::TAU / STEPS as f32;
                let p = g.on_circle(k, a);
                Some((self.to_screen(rect, p)?, (p - eye).length() <= depth, a))
            })
            .collect()
    }

    fn peg_handle_under(&self, response: &egui::Response, p: egui::Pos2) -> Option<PegDrag> {
        let rect = response.rect;
        let g = self.gizmo(rect)?;
        let grip = g
            .handles
            .iter()
            .map(|&(h, at)| (h, at.distance(p)))
            .filter(|(_, d)| *d <= grab())
            .min_by(|a, b| a.1.total_cmp(&b.1));
        // A node nearer the pointer is the one meant.
        if let Some((i, k)) = self.node_under(rect, p) {
            let node = self.to_screen(rect, self.cad.limbs.loops[i].nodes[k])?;
            if grip.is_none_or(|(_, d)| node.distance(p) < d) {
                return None;
            }
        }
        // The line of a circle is as good as its handle.
        let nearest_on = |k: usize| {
            self.circle_line(rect, &g, k)
                .into_iter()
                .filter(|(_, near, _)| *near)
                .map(|(at, _, a)| (at.distance(p), a))
                .min_by(|a, b| a.0.total_cmp(&b.0))
        };
        let (handle, held) = match grip {
            Some((Handle::Spin(k), _)) => (Handle::Spin(k), nearest_on(k)?.1),
            Some((h, _)) => (h, 0.0),
            None => {
                let (k, (d, a)) = (0..3)
                    .filter_map(|k| Some((k, nearest_on(k)?)))
                    .min_by(|a, b| a.1.0.total_cmp(&b.1.0))?;
                if d > 6.0 {
                    return None;
                }
                (Handle::Spin(k), a)
            }
        };
        let limbs = &self.cad.limbs;
        Some(PegDrag {
            handle,
            start: p,
            peg: g.peg,
            turn: limbs.loops.get(limbs.now)?.peg.turn,
            held,
            radius: g.radius,
        })
    }

    /// Where the pointer is on the plane through `on` square to `normal`.
    fn on_plane(
        &self,
        response: &egui::Response,
        p: egui::Pos2,
        on: Vec3,
        normal: Vec3,
    ) -> Option<Vec3> {
        let (origin, dir) = self.ray_at(response, p);
        let across = dir.dot(normal);
        // Seen edge on, the plane gives no answer.
        (across.abs() > 0.15 * dir.length())
            .then(|| origin + dir * ((on - origin).dot(normal) / across))
    }

    fn drag_peg(&mut self, response: &egui::Response, drag: PegDrag) {
        if response.drag_stopped() {
            self.cad.limbs.peg_drag = None;
        }
        if !response.dragged_by(egui::PointerButton::Primary) {
            return;
        }
        let Some(pointer) = response.interact_pointer_pos() else {
            return;
        };
        let rect = response.rect;
        let was = drag.peg;
        let middle = was.middle();
        let Some(at) = self.to_screen(rect, middle) else {
            return;
        };
        let f = was.frame;
        let limbs = &self.cad.limbs;
        let Some(ring) = limbs.loops.get(limbs.now).and_then(|l| l.ring.clone()) else {
            return;
        };
        let mut own = limbs.loops[limbs.now].peg;
        match drag.handle {
            Handle::Move => {
                let n = ring.frame.normal;
                let place = |p| self.on_plane(response, p, middle, n);
                let (Some(a), Some(b)) = (place(drag.start), place(pointer)) else {
                    return;
                };
                own.at = ring.seat(Some(f.origin + b - a)).map(|s| s.at);
            }
            Handle::Size => {
                let from = drag.start.distance(at).max(4.0);
                let grown = (pointer.distance(at) / from).clamp(0.05, 20.0);
                own.wide = Some((was.connectors.size_mm * grown).clamp(1.0, 50.0));
                own.long = Some((was.connectors.depth_mm * grown).clamp(1.0, 60.0));
            }
            Handle::Long => {
                // Along the peg as it lies on the screen.
                let Some(tip) = self.to_screen(rect, was.tip()) else {
                    return;
                };
                let way = drag.start - at;
                let long = tip.distance(at).max(6.0);
                let moved = (pointer - drag.start).dot(way.normalized());
                let grown = (1.0 + moved / long).clamp(0.05, 20.0);
                own.long = Some((was.connectors.depth_mm * grown).clamp(1.0, 60.0));
                own.wide.get_or_insert(was.connectors.size_mm);
            }
            Handle::Spin(k) => {
                let axes = [f.u, f.v, f.normal];
                let axis = axes[k];
                let place = |p| self.on_plane(response, p, middle, axis);
                let mut angle = match (place(drag.start), place(pointer)) {
                    (Some(a), Some(b)) => {
                        let (a, b) = (a - middle, b - middle);
                        a.cross(b).dot(axis).atan2(a.dot(b))
                    }
                    _ => {
                        // Edge on, it rolls under the pointer.
                        let (x, y) = (axes[(k + 1) % 3], axes[(k + 2) % 3]);
                        let on = |t: f32| middle + (x * t.cos() + y * t.sin()) * drag.radius;
                        let (Some(a), Some(b)) = (
                            self.to_screen(rect, on(drag.held - 0.05)),
                            self.to_screen(rect, on(drag.held + 0.05)),
                        ) else {
                            return;
                        };
                        let way = (b - a) / 0.1;
                        (pointer - drag.start).dot(way) / way.length_sq().max(1.0)
                    }
                };
                if response.ctx.input(|i| i.modifiers.command) {
                    let step = 15f32.to_radians();
                    angle = (angle / step).round() * step;
                }
                let turn = (drag.turn * Quat::from_axis_angle(Vec3::AXES[k], angle)).normalize();
                // It turns about its middle, so it comes out of the cut
                // somewhere else.
                let Some(stance) = Peg::stance(&ring, f.origin, turn) else {
                    return;
                };
                let Some(foot) = ring.crossing(middle, stance.normal) else {
                    return;
                };
                let Some(seat) = ring.seat(Some(foot)) else {
                    return;
                };
                if seat.at.distance(foot) > 0.05 {
                    return;
                }
                own.turn = turn;
                own.at = Some(foot);
                own.wide.get_or_insert(was.connectors.size_mm);
                own.long.get_or_insert(was.connectors.depth_mm);
            }
        }
        let limbs = &mut self.cad.limbs;
        let now = limbs.now;
        limbs.loops[now].peg = own;
        if let Some(id) = self.design_target() {
            self.reseat_pegs(id);
        }
        // Where nothing fits it stays as it was.
        let l = &mut self.cad.limbs.loops[now];
        if l.shown.is_none() {
            l.shown = Some(was);
            l.peg = OwnPeg {
                at: Some(f.origin),
                wide: Some(was.connectors.size_mm),
                long: Some(was.connectors.depth_mm),
                turn: drag.turn,
            };
        }
    }

    /// The handles of the current cut's peg.
    fn paint_handles(&self, ui: &egui::Ui, response: &egui::Response) {
        let rect = response.rect;
        if self.cad.limbs.dragging {
            return;
        }
        let Some(g) = self.gizmo(rect) else {
            return;
        };
        let painter = ui.painter_at(rect);
        let ink = egui::Stroke::new(1.5, egui::Color32::BLACK);
        let held = self.cad.limbs.peg_drag.map(|d| d.handle);
        let over = response
            .hover_pos()
            .and_then(|p| self.peg_handle_under(response, p))
            .map(|d| d.handle);
        let hot = |h: Handle| held == Some(h) || (held.is_none() && over == Some(h));
        for k in 0..3 {
            let line = self.circle_line(rect, &g, k);
            let wide = if hot(Handle::Spin(k)) { 3.5 } else { 2.0 };
            for pair in line.windows(2) {
                // The far half shows faintly.
                let tint = if pair[0].1 {
                    AXES[k]
                } else {
                    AXES[k].gamma_multiply(0.3)
                };
                painter.line_segment([pair[0].0, pair[1].0], egui::Stroke::new(wide, tint));
            }
        }
        let orange = egui::Color32::from_rgb(255, 170, 60);
        let pale = egui::Color32::from_rgb(235, 240, 245);
        let middle = g.handles[0].1;
        for &(h, at) in &g.handles {
            let size = if hot(h) { 8.0 } else { 6.0 };
            match h {
                Handle::Move => {
                    painter.circle(at, size, pale, ink);
                }
                Handle::Spin(k) => {
                    painter.circle(at, size, AXES[k], ink);
                }
                Handle::Size | Handle::Long => {
                    let tint = if h == Handle::Size { orange } else { pale };
                    painter.line_segment([middle, at], egui::Stroke::new(1.5, tint));
                    painter.rect(
                        egui::Rect::from_center_size(at, egui::Vec2::splat(size * 1.8)),
                        2.0,
                        tint,
                        ink,
                        egui::StrokeKind::Middle,
                    );
                }
            }
        }
        if let Some(h) = held {
            let c = g.peg.connectors;
            let text = match h {
                Handle::Move => return,
                Handle::Size => format!("{:.1} × {:.1} mm", c.size_mm, c.depth_mm),
                Handle::Long => format!("{:.1} mm long", c.depth_mm),
                Handle::Spin(k) => {
                    let l = &self.cad.limbs.loops[self.cad.limbs.now];
                    let (x, y, z) = l.peg.turn.to_euler(glam::EulerRot::XYZ);
                    let deg = [x, y, z][k].to_degrees();
                    format!("{} {deg:.0}°", ["X", "Y", "Z"][k])
                }
            };
            painter.text(
                middle + egui::vec2(0.0, -88.0),
                egui::Align2::CENTER_BOTTOM,
                text,
                egui::FontId::proportional(15.0),
                egui::Color32::WHITE,
            );
        }
        if over.is_some() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
        }
    }

    /// The size and turn of the current cut's peg, as numbers.
    fn peg_ui(&mut self, ui: &mut egui::Ui, id: u64) {
        let limbs = &self.cad.limbs;
        let Some(l) = limbs.loops.get(limbs.now) else {
            return;
        };
        let Some(peg) = l.shown else {
            if l.ring.is_some() && limbs.connectors.kind != ConnectorKind::None {
                ui.colored_label(
                    egui::Color32::from_rgb(240, 170, 70),
                    "Too thin here for a connector · it is cut without one",
                );
            }
            return;
        };
        let was = l.peg;
        let mut own = was;
        ui.weak("Drag it on the model: circles turn it, orange makes it bigger or smaller, the white square longer, the middle moves it");
        let (mut wide, mut long) = (peg.connectors.size_mm, peg.connectors.depth_mm);
        let mut row = |value: &mut f32, range, text: &str, unit: &str| {
            ui.add(
                decimal_slider(value, range)
                    .update_while_editing(false)
                    .text(text)
                    .suffix(unit)
                    .max_decimals(1),
            )
            .changed()
        };
        if row(&mut wide, 1.0..=30.0, "across", " mm") {
            own.wide = Some(wide);
            own.long.get_or_insert(long);
        }
        let ball = peg.connectors.shape == ConnectorShape::Sphere;
        if peg.connectors.kind != ConnectorKind::Magnet
            && !ball
            && row(&mut long, 1.0..=40.0, "long", " mm")
        {
            own.long = Some(long);
        }
        let (x, y, z) = own.turn.to_euler(glam::EulerRot::XYZ);
        // Rounded, so nothing reads as minus nothing.
        let mut deg = [x, y, z].map(|a| (a.to_degrees() * 10.0).round() / 10.0 + 0.0);
        ui.horizontal(|ui| {
            ui.label("Turned");
            let mut changed = false;
            for (value, axis) in deg.iter_mut().zip(["° X", "° Y", "° Z"]) {
                changed |= ui
                    .add(
                        decimal_drag(value)
                            .update_while_editing(false)
                            .range(-180.0..=180.0)
                            .speed(0.5)
                            .max_decimals(0)
                            .suffix(axis),
                    )
                    .changed();
            }
            if changed {
                let [x, y, z] = deg.map(f32::to_radians);
                let turn = Quat::from_euler(glam::EulerRot::XYZ, x, y, z);
                // Past what goes in, it stays.
                if l.ring
                    .as_ref()
                    .is_some_and(|r| Peg::stance(r, peg.frame.origin, turn).is_some())
                {
                    own.turn = turn;
                }
            }
        });
        if was != OwnPeg::default()
            && ui
                .button("Fit it to the limb")
                .on_hover_text("Back to the middle, as big as suits the limb")
                .clicked()
        {
            own = OwnPeg::default();
        }
        if own != was {
            // One step to undo for each change, not for each frame of it.
            let now = ui.input(|i| i.time);
            let limbs = &mut self.cad.limbs;
            if now - limbs.peg_edited > 0.7 {
                limbs.remember();
            }
            limbs.peg_edited = now;
            self.cad.limbs.loops[self.cad.limbs.now].peg = own;
            self.reseat_pegs(id);
        }
    }

    pub(super) fn limb_ui(&mut self, ui: &mut egui::Ui, id: u64) {
        use egui_phosphor::regular as icon;
        // Drops nodes that no longer fit the model.
        if !self.cad.limbs.loops.is_empty() {
            self.limb_tracer(id);
        }
        let before = self.cad.limbs.connectors;
        ui.horizontal_wrapped(|ui| {
            ui.radio_value(&mut self.cad.limbs.by_hand, false, "Wrap it for me")
                .on_hover_text("One click goes round the limb at its narrowest");
            ui.radio_value(&mut self.cad.limbs.by_hand, true, "I place the nodes")
                .on_hover_text("Click round the limb, in any order");
        });
        let limbs = &self.cad.limbs;
        let hint = match (limbs.by_hand, limbs.loops.get(limbs.now)) {
            (false, None) => "Click a limb where it should come off",
            (true, None) => "Click round the limb · three nodes make a cut",
            (true, Some(l)) if l.nodes.len() < 3 => "Keep clicking round the limb · drag to turn",
            _ => {
                "Drag a node to move it · click near the line to add one · right-click a node to delete it"
            }
        };
        ui.weak(touch::words(hint));
        let mut remove = None;
        let mut pick = None;
        for (i, l) in limbs.loops.iter().enumerate() {
            ui.horizontal(|ui| {
                let size = l
                    .ring
                    .as_ref()
                    .map_or(String::new(), |r| format!(" · {:.1} mm across", r.across()));
                let label = format!(
                    "Cut {} · {}{size}",
                    i + 1,
                    plural(l.nodes.len(), "node", "nodes")
                );
                if ui.selectable_label(i == limbs.now, label).clicked() {
                    pick = Some(i);
                }
                if ui
                    .little_button(format!("{}  Remove cut {}", icon::TRASH, i + 1))
                    .clicked()
                {
                    remove = Some(i);
                }
            });
            if l.frees == Some(Frees::Joined) {
                ui.colored_label(
                    egui::Color32::from_rgb(240, 170, 70),
                    "Still joined somewhere else · cut there too",
                );
            }
        }
        if let Some(i) = pick {
            self.cad.limbs.now = i;
            self.cad.limbs.node = None;
            self.limbs_changed();
        }
        if let Some(i) = remove {
            self.cad.limbs.remember();
            self.cad.limbs.loops.remove(i);
            self.cad.limbs.node = None;
            self.cad.limbs.drop_empty();
            if let Some(tracer) = self.limb_tracer(id) {
                self.cad.limbs.check(&tracer);
            }
            self.limbs_changed();
        }
        let has = |l: &Loop| l.ring.is_some();
        let limbs = &self.cad.limbs;
        let drawn = limbs.loops.get(limbs.now).is_some_and(has);
        if drawn {
            ui.horizontal_wrapped(|ui| {
                if ui
                    .button("Make flat")
                    .on_hover_text("The nearest flat cut to these nodes")
                    .clicked()
                {
                    self.even_nodes(id, true);
                }
                if ui
                    .button("Space nodes evenly")
                    .on_hover_text("Same cut, nodes evenly round it")
                    .clicked()
                {
                    self.even_nodes(id, false);
                }
                if self.cad.limbs.by_hand
                    && ui
                        .button("Start another cut")
                        .on_hover_text("The next nodes go round another limb")
                        .clicked()
                {
                    self.cad.limbs.remember();
                    self.cad.limbs.loops.push(Loop::default());
                    self.cad.limbs.now = self.cad.limbs.loops.len() - 1;
                    self.cad.limbs.node = None;
                }
            });
        }
        ui.separator();
        // The same panel as the other cuts, with settings of its own.
        std::mem::swap(&mut self.cad.connectors, &mut self.cad.limbs.connectors);
        self.connector_ui(ui);
        std::mem::swap(&mut self.cad.connectors, &mut self.cad.limbs.connectors);
        if self.cad.limbs.connectors != before {
            self.reseat_pegs(id);
        }
        self.peg_ui(ui, id);
        ui.separator();
        let limbs = &self.cad.limbs;
        let ready = limbs.loops.iter().any(has);
        let joined = limbs.loops.iter().any(|l| l.frees == Some(Frees::Joined));
        let label = format!("{}  Cut it off", icon::KNIFE);
        let button = egui::Button::new(label).fill(egui::Color32::from_rgb(176, 92, 32));
        let cut = ui
            .add_enabled(ready && !joined, button)
            .on_disabled_hover_text(if joined {
                "Still joined somewhere else · cut there too"
            } else {
                "Click a limb first"
            });
        if cut.clicked() {
            self.run_limb_cut(id);
        }
    }

    fn run_limb_cut(&mut self, id: u64) {
        let world = match self.doc.solid_input(id) {
            Ok(mesh) => mesh,
            Err(err) => {
                self.status = err.into();
                return;
            }
        };
        let limbs = &self.cad.limbs;
        let rings: Vec<Ring> = limbs.loops.iter().filter_map(|l| l.ring.clone()).collect();
        let pegs: Vec<Option<Peg>> = limbs
            .loops
            .iter()
            .filter(|l| l.ring.is_some())
            .map(|l| l.shown)
            .collect();
        let print_pins = self.cad.print_pins;
        self.start_shape_job("Cutting round the limb", move |cancel| {
            let done = match limb::cut_limbs(&world, &rings, &pegs, Some(cancel)) {
                // Parts pushed into each other come apart once they are one.
                Err(CsgError::Joined | CsgError::Empty | CsgError::Kernel(_)) => {
                    let settings = crate::repair::Settings::default();
                    let whole = crate::repair::join_overlaps(&world, &settings, Some(cancel))?;
                    limb::cut_limbs(&whole, &rings, &pegs, Some(cancel))
                }
                other => other,
            }
            .map_err(|err| err.to_string())?;
            let mut split = Split {
                parts: (1..)
                    .zip(done.parts)
                    .map(|(number, mesh)| Part {
                        mesh,
                        number,
                        face: None,
                    })
                    .collect(),
                pins: done.pins,
                sequence: Vec::new(),
                made: done.made,
                wanted: done.wanted,
            };
            let across = pegs
                .iter()
                .flatten()
                .next()
                .map_or(0.0, |p| p.connectors.size_mm);
            let rod = super::modeling::rod_to_cut(&mut split.pins, print_pins, across);
            Ok(
                Box::new(move |app: &mut AmberApp| app.land_split(id, split, false, rod))
                    as super::modeling::Finish,
            )
        });
    }

    /// The cuts, drawn on the model.
    pub(super) fn paint_limbs(&mut self, frame: &mut PlateFrame) {
        let limbs = &self.cad.limbs;
        let mut ghost = Vec::new();
        for (i, l) in limbs.loops.iter().enumerate() {
            let Some(ring) = &l.ring else {
                continue;
            };
            let line = if i == limbs.now {
                [1.0, 0.86, 0.32]
            } else {
                [0.85, 0.6, 0.3]
            };
            for (k, a) in ring.line.iter().enumerate() {
                frame.add_pin(*a, ring.line[(k + 1) % ring.line.len()], line);
            }
            let sheet = if l.frees == Some(Frees::Joined) {
                [0.95, 0.35, 0.2]
            } else {
                [0.25, 0.8, 0.4]
            };
            ghost.extend(viewport::colored_tris(&ring.sheet(), sheet));
            if let Some(peg) = l.shown {
                ghost.extend(viewport::colored_tris(&peg.preview(), [0.35, 0.78, 1.0]));
            }
        }
        self.cad.ghost = ghost;
    }

    /// The nodes, over the view: faint where the model hides them.
    pub(super) fn paint_nodes(&self, ui: &egui::Ui, response: &egui::Response) {
        let rect = response.rect;
        let painter = ui.painter_at(rect);
        let limbs = &self.cad.limbs;
        let under = response.hover_pos().and_then(|p| self.node_under(rect, p));
        for (i, l) in limbs.loops.iter().enumerate() {
            for (k, p) in l.nodes.iter().enumerate() {
                let Some(at) = self.to_screen(rect, *p) else {
                    continue;
                };
                if !self.node_in_sight(rect, *p) {
                    painter.circle_filled(at, 3.0, egui::Color32::from_white_alpha(70));
                    continue;
                }
                let now = i == limbs.now && limbs.node == Some(k);
                let size = if under == Some((i, k)) { 7.5 } else { 5.5 };
                let fill = if now {
                    egui::Color32::from_rgb(70, 150, 255)
                } else {
                    egui::Color32::WHITE
                };
                painter.circle(at, size, fill, egui::Stroke::new(1.5, egui::Color32::BLACK));
            }
        }
        self.paint_handles(ui, response);
        if limbs.dragging || limbs.peg_drag.is_some() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        } else if under.is_some() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
        }
    }
}
