//! Cutting round a limb, in the window: the nodes the cut goes through,
//! put, moved and taken away on the model itself.

use super::*;
use crate::csg::limb::{self, Frees, Peg, Ring, RingError, Tracer};
use crate::csg::{ConnectorKind, ConnectorShape, Connectors};
use crate::cutting::{Part, Split};
use glam::{Quat, Vec2};

/// Nodes a wrapped limb starts with.
const NODES: usize = 10;
/// How near the pointer must be to a node to take it, in points: a finger
/// hides more than an arrow.
fn grab() -> f32 {
    if touch::on() { 22.0 } else { 12.0 }
}

/// How a cut's line is put down.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum How {
    /// A click goes round the limb by itself.
    #[default]
    Wrap,
    /// Node by node, then a look at the cut.
    Place,
    /// Drawn on the model, then a look at the cut.
    Draw,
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
    /// It had a cut, to be worked out again once the model is ready.
    again: bool,
}

/// The nodes of every cut, their pegs, and whether each had a cut: what
/// undo keeps.
type Nodes = Vec<(Vec<Vec3>, OwnPeg, bool)>;

/// What to do once the model is ready to trace on.
enum Waiting {
    Click(u64, Vec3),
    Find(u64),
}

/// A model for tracing, or what it takes to place one.
enum Placing {
    Done(crate::mesh::Mesh),
    Wanted(Box<crate::scene::Object>),
}

/// A model being made ready to trace on, away from the window: a detailed
/// one takes seconds.
struct Making {
    key: u64,
    cancel: crate::csg::CancelToken,
    done: Arc<Mutex<Option<Option<Arc<Tracer>>>>>,
}

impl Making {
    fn start(key: u64, mesh: Placing) -> Making {
        let cancel = crate::csg::CancelToken::new();
        let done = Arc::new(Mutex::new(None));
        let (token, slot) = (cancel.clone(), Arc::clone(&done));
        std::thread::spawn(move || {
            let made = crate::in_work_pool(move || {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let mesh = match mesh {
                        Placing::Done(mesh) => mesh,
                        Placing::Wanted(obj) => Document::world_mesh(&obj),
                    };
                    Tracer::new(&mesh, Some(&token)).map(Arc::new)
                }))
                .ok()
                .flatten()
            });
            if let Ok(mut slot) = slot.lock() {
                *slot = Some(made);
            }
        });
        Making { key, cancel, done }
    }
}

impl Drop for Making {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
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
    how: How,
    /// The line being drawn, as it goes.
    stroke: Option<Vec<Vec3>>,
    /// Where the pointer was on the screen as it drew last.
    stroke_at: egui::Pos2,
    /// The peg's handles are out.
    shaping_peg: bool,
    /// The nodes before each change, to undo, and those undone, to redo.
    past: Vec<Nodes>,
    future: Vec<Nodes>,
    /// The model and place the nodes belong to.
    key: u64,
    placed: Option<((u64, u64), glam::Mat4)>,
    tracer: Option<(u64, Arc<Tracer>)>,
    making: Option<Making>,
    waiting: Vec<Waiting>,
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
            how: How::Wrap,
            stroke: None,
            stroke_at: egui::Pos2::ZERO,
            shaping_peg: false,
            past: Vec::new(),
            future: Vec::new(),
            key: 0,
            placed: None,
            tracer: None,
            making: None,
            waiting: Vec::new(),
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
    /// The model is being made ready to cut.
    pub(super) fn preparing(&self) -> bool {
        self.making.is_some()
    }

    fn remember(&mut self) {
        self.past.push(self.nodes());
        self.future.clear();
        if self.past.len() > 200 {
            self.past.remove(0);
        }
    }

    fn nodes(&self) -> Nodes {
        self.loops
            .iter()
            .map(|l| (l.nodes.clone(), l.peg, l.ring.is_some() || l.again))
            .collect()
    }

    /// Puts back nodes that undo or redo kept. Their cuts are worked out
    /// again next.
    fn put_back(&mut self, nodes: Nodes) {
        self.loops = nodes
            .into_iter()
            .map(|(nodes, peg, again)| Loop {
                nodes,
                peg,
                again,
                ..Loop::default()
            })
            .collect();
        self.node = None;
        self.now = self.loops.len().saturating_sub(1);
    }

    /// Takes the nodes along as the model moves, turns or changes size.
    fn carry(&mut self, by: glam::Mat4) {
        let now = self.now;
        let node = self.node;
        let kept = self.nodes();
        self.put_back(kept);
        (self.now, self.node) = (now, node);
        let shift = |nodes: &mut Vec<Vec3>, peg: &mut OwnPeg| {
            for p in nodes.iter_mut().chain(&mut peg.at) {
                *p = by.transform_point3(*p);
            }
        };
        for l in &mut self.loops {
            shift(&mut l.nodes, &mut l.peg);
        }
        for (nodes, peg, _) in self.past.iter_mut().chain(&mut self.future).flatten() {
            shift(nodes, peg);
        }
    }

    /// Works out the pegs again, for the cuts as they are.
    fn seat_pegs(&mut self, tracer: &Tracer) {
        for i in 0..self.loops.len() {
            self.seat_peg(tracer, i);
        }
    }

    fn seat_peg(&mut self, tracer: &Tracer, which: usize) {
        if let Some(l) = self.loops.get_mut(which) {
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
        if l.nodes.len() < 3 {
            l.ring = None;
            l.frees = None;
            return Ok(());
        }
        let mut ring = tracer.through(&l.nodes)?;
        // The limb stays on the side it was.
        if let Some(was) = &l.ring
            && was.frame.normal.dot(ring.frame.normal) < 0.0
        {
            ring.turn_over();
        }
        l.ring = Some(ring);
        self.seat_peg(tracer, which);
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

    /// Whether the current cut is still nodes alone, waiting for a look.
    fn pending(&self) -> bool {
        self.loops
            .get(self.now)
            .is_some_and(|l| l.ring.is_none() && !l.nodes.is_empty())
    }

    /// Adds a drawn line to the nodes waiting, at the end it is nearer to.
    fn add_stroke(&mut self, stroke: Vec<Vec3>, close: f32) {
        let stroke = simpler(&stroke, close);
        if !self.pending() {
            self.loops.push(Loop::default());
            self.now = self.loops.len() - 1;
        }
        let nodes = &mut self.loops[self.now].nodes;
        let (Some(&from), Some(&to)) = (stroke.first(), stroke.last()) else {
            return;
        };
        if let (Some(&first), Some(&last)) = (nodes.first(), nodes.last()) {
            // Which ends meet.
            let ends = [
                last.distance(from),
                last.distance(to),
                first.distance(from),
                first.distance(to),
            ];
            let best = (0..4).min_by(|&a, &b| ends[a].total_cmp(&ends[b]));
            let turned = || stroke.iter().rev().copied().collect::<Vec<_>>();
            match best {
                Some(0) => nodes.extend(stroke),
                Some(1) => nodes.extend(turned()),
                Some(2) => {
                    let mut all = turned();
                    all.append(nodes);
                    *nodes = all;
                }
                _ => {
                    let mut all = stroke;
                    all.append(nodes);
                    *nodes = all;
                }
            }
        } else {
            *nodes = stroke;
        }
        // Ends that meet are one node.
        while nodes.len() > 3 && nodes[0].distance(nodes[nodes.len() - 1]) < close * 4.0 {
            nodes.pop();
        }
    }

    fn drop_empty(&mut self) {
        self.loops.retain(|l| !l.nodes.is_empty());
        self.now = self.now.min(self.loops.len().saturating_sub(1));
    }
}

/// A drawn line with only the places that shape it, `close` to it all along.
fn simpler(line: &[Vec3], close: f32) -> Vec<Vec3> {
    fn keep(line: &[Vec3], close: f32, out: &mut Vec<Vec3>) {
        let (Some(&a), Some(&b)) = (line.first(), line.last()) else {
            return;
        };
        let ab = b - a;
        let off = |p: Vec3| {
            let t = ((p - a).dot(ab) / ab.length_squared().max(1e-12)).clamp(0.0, 1.0);
            (a + ab * t).distance(p)
        };
        let far = (1..line.len().saturating_sub(1))
            .map(|i| (i, off(line[i])))
            .max_by(|x, y| x.1.total_cmp(&y.1));
        if let Some((i, d)) = far
            && d > close
        {
            keep(&line[..=i], close, out);
            keep(&line[i..], close, out);
        } else {
            out.push(b);
        }
    }
    let mut out: Vec<Vec3> = line.first().copied().into_iter().collect();
    keep(line, close, &mut out);
    out.dedup_by(|b, a| a.distance(*b) < close);
    out
}

/// Where a new node belongs among those round a cut: where it adds least
/// to the way round.
fn place_for(nodes: &[Vec3], p: Vec3) -> usize {
    let n = nodes.len();
    (0..n)
        .min_by(|&i, &j| {
            let more = |i: usize| {
                let (a, b) = (nodes[i], nodes[(i + 1) % n]);
                a.distance(p) + p.distance(b) - a.distance(b)
            };
            more(i).total_cmp(&more(j))
        })
        .map_or(0, |i| i + 1)
}

fn why(err: RingError) -> &'static str {
    match err {
        RingError::Open => "No way round there · if the model has holes, Design → Mesh mends them",
        RingError::Apart => "The cut cannot reach that spot from the others",
        RingError::Few => "Put at least three nodes round the limb",
        RingError::Tangled => "The line crosses itself · move or delete a node",
    }
}

impl AmberApp {
    /// Whether the plate takes nodes of a cut round a limb.
    pub(super) fn ringing(&self) -> bool {
        self.view == View::Design
            && self.tool == Tool::Cut
            && self.cad.method == super::modeling::CutMethod::Limb
    }

    /// The model ready to trace on. `None` while that is still being worked
    /// out, which starts here.
    fn limb_tracer(&mut self, id: u64) -> Option<Arc<Tracer>> {
        let key = self.limb_key(id)?;
        if let Some((k, tracer)) = &self.cad.limbs.tracer
            && *k == key
        {
            return Some(Arc::clone(tracer));
        }
        if self.cad.limbs.making.as_ref().is_none_or(|m| m.key != key) {
            // As it is cut: with any texture on it.
            let obj = self.doc.object(id)?;
            let mesh = if obj.painted(crate::paint::TEXTURE).is_some() {
                Placing::Done(self.doc.printed_mesh(obj))
            } else {
                Placing::Wanted(Box::new(obj.clone()))
            };
            self.cad.limbs.making = Some(Making::start(key, mesh));
        }
        self.status = "Getting the model ready to cut…".into();
        None
    }

    /// Takes the model once it is ready to trace on, and does what waited
    /// for that.
    pub(super) fn poll_limbs(&mut self, ctx: &egui::Context) {
        let Some(making) = &self.cad.limbs.making else {
            return;
        };
        let Some(made) = making.done.lock().ok().and_then(|mut slot| slot.take()) else {
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
            return;
        };
        let key = making.key;
        self.cad.limbs.making = None;
        let waiting = std::mem::take(&mut self.cad.limbs.waiting);
        let Some(tracer) = made else {
            self.status = "The model could not be made ready to cut".into();
            return;
        };
        let limbs = &mut self.cad.limbs;
        if key != limbs.key {
            // For the model as it was.
            return;
        }
        limbs.tracer = Some((key, Arc::clone(&tracer)));
        self.status = "Ready to cut".into();
        if limbs.loops.iter().any(|l| l.again) {
            self.trace_again(&tracer);
        }
        for wait in waiting {
            match wait {
                Waiting::Click(id, point) => self.put_node(id, point),
                Waiting::Find(id) => self.find_limbs(id),
            }
        }
        self.limbs_changed();
    }

    /// Works out the cuts that nodes put back, or moved with the model,
    /// had before.
    fn trace_again(&mut self, tracer: &Tracer) {
        let limbs = &mut self.cad.limbs;
        let mut lost = 0;
        for i in 0..limbs.loops.len() {
            if std::mem::take(&mut limbs.loops[i].again) && limbs.trace(tracer, i).is_err() {
                lost += 1;
            }
        }
        limbs.check(tracer);
        if lost > 0 {
            self.status = format!(
                "{} could not be followed again · preview or delete the nodes",
                plural(lost, "cut", "cuts")
            );
        }
    }

    /// Which model it is, and where. Nodes put on another are dropped;
    /// those on a model that moved since go with it.
    fn limb_key(&mut self, id: u64) -> Option<u64> {
        let obj = self.doc.object(id)?;
        let mut h = crate::supports::Fnv::new();
        h.u64(id);
        h.u64(obj.mesh_rev);
        h.u64(obj.paint_rev);
        h.vec3(obj.position);
        h.vec3(obj.rotation_deg);
        h.vec3(obj.scale);
        let key = h.finish();
        let (model, place) = ((id, obj.mesh_rev), Document::matrix(obj));
        let limbs = &mut self.cad.limbs;
        if limbs.key != key {
            match limbs.placed {
                Some((was, from)) if was == model => limbs.carry(place * from.inverse()),
                _ => {
                    limbs.loops.clear();
                    limbs.past.clear();
                    limbs.future.clear();
                    limbs.node = None;
                }
            }
            limbs.key = key;
            limbs.placed = Some((model, place));
            limbs.tracer = None;
            limbs.making = None;
            limbs.waiting.clear();
            limbs.dragging = false;
            limbs.peg_drag = None;
            limbs.stroke = None;
        }
        Some(key)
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
    fn node_under(
        &self,
        rect: egui::Rect,
        pointer: egui::Pos2,
        reach: f32,
    ) -> Option<(usize, usize)> {
        let mut near: Vec<(f32, usize, usize)> = Vec::new();
        for (i, l) in self.cad.limbs.loops.iter().enumerate() {
            for (k, p) in l.nodes.iter().enumerate() {
                if let Some(at) = self.to_screen(rect, *p) {
                    let d = at.distance(pointer);
                    if d <= reach && self.node_in_sight(rect, *p) {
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
            let node = start.and_then(|p| self.node_under(response.rect, p, grab()));
            match node {
                _ if self.cad.limbs.peg_drag.is_some() => {}
                Some((i, k)) => {
                    self.cad.limbs.remember();
                    self.cad.limbs.now = i;
                    self.cad.limbs.node = Some(k);
                    self.cad.limbs.dragging = true;
                }
                None if self.cad.limbs.how == How::Draw && self.start_stroke(response) => {}
                None => self.support_orbit = true,
            }
        }
        if self.cad.limbs.stroke.is_some() {
            self.draw_stroke(response);
            return true;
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
            if let Some(l) = limbs.loops.get_mut(i)
                && let Some(node) = l.nodes.get_mut(k)
            {
                let was = std::mem::replace(node, point);
                // It stops where the cut can no longer follow. Nodes put
                // down for a cut not looked at yet just move.
                if l.ring.is_some() && limbs.trace(&tracer, i).is_err() {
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

    /// Starts a line where the pointer went down on the model. False when it
    /// did not.
    fn start_stroke(&mut self, response: &egui::Response) -> bool {
        let Some(p) = response.ctx.input(|i| i.pointer.press_origin()) else {
            return false;
        };
        let (origin, dir) = self.ray_at(response, p);
        let Some((hit, point, _)) = self.visible_hit(origin, dir) else {
            return false;
        };
        let id = self.doc.owner(hit);
        if self.design_target() != Some(id) {
            self.doc.selection = Selection::Object(id);
            self.picked.clear();
            self.picked.insert(id);
        }
        // Drops lines of another model.
        if self.limb_tracer(id).is_none() {
            return false;
        }
        self.cad.limbs.stroke = Some(vec![point]);
        self.cad.limbs.stroke_at = p;
        true
    }

    /// Draws on to where the pointer is, and at the end keeps the line.
    fn draw_stroke(&mut self, response: &egui::Response) {
        let Some(id) = self.design_target() else {
            self.cad.limbs.stroke = None;
            return;
        };
        if let Some(now) = response.interact_pointer_pos() {
            // Every few points on the way, however fast it went.
            let from = self.cad.limbs.stroke_at;
            let steps = ((now - from).length() / 4.0).ceil().clamp(0.0, 64.0) as usize;
            for k in 1..=steps {
                let at = from + (now - from) * (k as f32 / steps as f32);
                let (origin, dir) = self.ray_at(response, at);
                if let Some((hit, point, _)) = self.visible_hit(origin, dir)
                    && self.doc.owner(hit) == id
                    && let Some(stroke) = &mut self.cad.limbs.stroke
                {
                    stroke.push(point);
                }
            }
            self.cad.limbs.stroke_at = now;
        }
        if response.drag_stopped()
            && let Some(stroke) = self.cad.limbs.stroke.take()
        {
            let size = self
                .doc
                .object(id)
                .and_then(Document::display_bounds)
                .map_or(50.0, |(lo, hi)| (hi - lo).length());
            let limbs = &mut self.cad.limbs;
            limbs.remember();
            limbs.add_stroke(stroke, size * 0.004);
            limbs.node = None;
            self.status = "Turn the model and draw on, or preview the cut".into();
            self.limbs_changed();
        }
    }

    /// Shows the cut through the nodes waiting.
    pub(super) fn preview_nodes(&mut self) -> bool {
        if !self.cad.limbs.pending() {
            return false;
        }
        let Some(tracer) = self.design_target().and_then(|id| self.limb_tracer(id)) else {
            return false;
        };
        let limbs = &mut self.cad.limbs;
        let i = limbs.now;
        limbs.remember();
        let given = limbs.loops[i].nodes.clone();
        limbs.loops[i].nodes = tracer.in_order(&given);
        let mut done = limbs.trace(&tracer, i);
        if done.is_err() {
            limbs.loops[i].nodes = given;
            done = limbs.trace(&tracer, i);
        }
        match done {
            Ok(()) if limbs.loops[i].ring.is_some() => {
                limbs.check(&tracer);
                self.status = "Drag the nodes to adjust the cut".into();
            }
            other => {
                limbs.past.pop();
                self.status = why(other.err().unwrap_or(RingError::Few)).into();
            }
        }
        self.limbs_changed();
        true
    }

    /// Puts a cut at every joint of a figure.
    fn find_limbs(&mut self, id: u64) {
        let Some(tracer) = self.limb_tracer(id) else {
            self.cad.limbs.waiting.push(Waiting::Find(id));
            return;
        };
        self.start_shape_job("Looking for limbs", move |cancel| {
            let found = tracer.limbs(Some(cancel));
            if cancel.is_cancelled() {
                return Err("Stopped".into());
            }
            Ok(Box::new(move |app: &mut AmberApp| {
                // The plate is as it was, so the nodes fit the model.
                let limbs = &mut app.cad.limbs;
                limbs.remember();
                limbs.loops = found
                    .into_iter()
                    .map(|ring| Loop {
                        nodes: ring.nodes(NODES, ring.line[0]),
                        ring: Some(ring),
                        ..Loop::default()
                    })
                    .collect();
                limbs.now = 0;
                limbs.node = None;
                limbs.check(&tracer);
                app.status = match app.cad.limbs.loops.len() {
                    0 => "No limbs found · click one to wrap it".into(),
                    n => format!("Found {} · adjust them, or cut", plural(n, "limb", "limbs")),
                };
                app.limbs_changed();
            }) as super::modeling::Finish)
        });
    }

    /// The place on the model under the pointer, or the nearest one when it
    /// is just off it.
    fn surface_under(&self, rect: egui::Rect, p: egui::Pos2) -> Option<(u64, Vec3)> {
        let look = |at: egui::Pos2| {
            let rel = (at - rect.min) / rect.size();
            let aspect = (rect.width() / rect.height().max(1.0)).clamp(0.2, 5.0);
            let (origin, dir) = self.camera.ray(rel.x, rel.y, aspect);
            let (id, point, _) = self.visible_hit(origin, dir)?;
            Some((self.doc.owner(id), point))
        };
        look(p).or_else(|| {
            [4.0f32, 8.0, 13.0, 18.0].into_iter().find_map(|r| {
                (0..12).find_map(|k| {
                    let a = k as f32 * std::f32::consts::TAU / 12.0;
                    look(p + egui::vec2(a.cos(), a.sin()) * r)
                })
            })
        })
    }

    /// The cut a click at `point` puts a node on. None when it starts one.
    fn cut_for(&self, point: Vec3) -> Option<usize> {
        let limbs = &self.cad.limbs;
        let gap = |l: &Loop| {
            l.ring.as_ref().map(|r| {
                let near = r.line.iter().map(|p| p.distance(point));
                near.fold(f32::MAX, f32::min) / r.across()
            })
        };
        // Putting nodes by hand, they go on the cut in hand wherever they
        // are.
        if limbs.how != How::Wrap && limbs.loops.get(limbs.now).is_some_and(|l| l.ring.is_some()) {
            return Some(limbs.now);
        }
        limbs
            .loops
            .iter()
            .enumerate()
            .filter_map(|(i, l)| Some((gap(l)?, i)))
            .filter(|(g, _)| *g < 0.9)
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, i)| i)
    }

    /// A click on the model: wraps the limb there, or adds a node.
    pub(super) fn limb_click(&mut self, response: &egui::Response) {
        let Some(pointer) = response.interact_pointer_pos() else {
            return;
        };
        let rect = response.rect;
        // The peg's middle brings out its handles.
        if let Some((_, at)) = self
            .gizmo(rect)
            .and_then(|g| g.handles.first().copied())
            .filter(|(_, at)| at.distance(pointer) <= grab() * 0.75)
            && self
                .node_under(rect, pointer, at.distance(pointer))
                .is_none()
        {
            self.cad.limbs.shaping_peg = !self.cad.limbs.shaping_peg;
            self.limbs_changed();
            return;
        }
        // Right on a node: that one. Beside it, a new one.
        let reach = if touch::on() { 14.0 } else { 6.0 };
        if let Some((i, k)) = self.node_under(rect, pointer, reach) {
            self.cad.limbs.now = i;
            self.cad.limbs.node = Some(k);
            self.cad.limbs.shaping_peg = false;
            self.limbs_changed();
            return;
        }
        let Some((id, point)) = self.surface_under(rect, pointer) else {
            return;
        };
        if self.design_target() != Some(id) {
            self.doc.selection = Selection::Object(id);
            self.picked.clear();
            self.picked.insert(id);
        }
        self.put_node(id, point);
    }

    /// Puts a node on the model where it was clicked, or wraps the limb
    /// there.
    fn put_node(&mut self, id: u64, point: Vec3) {
        let Some(tracer) = self.limb_tracer(id) else {
            self.cad.limbs.waiting.push(Waiting::Click(id, point));
            return;
        };
        self.cad.limbs.shaping_peg = false;
        let on = self.cut_for(point);
        let limbs = &mut self.cad.limbs;
        if limbs.pending() && limbs.how != How::Wrap {
            limbs.remember();
            let l = &mut limbs.loops[limbs.now];
            l.nodes.push(point);
            limbs.node = Some(l.nodes.len() - 1);
        } else if let Some(i) = on {
            limbs.remember();
            limbs.now = i;
            let at = place_for(&limbs.loops[i].nodes, point);
            limbs.loops[i].nodes.insert(at, point);
            match limbs.trace(&tracer, i) {
                Ok(()) => {
                    limbs.node = Some(at);
                    limbs.check(&tracer);
                    self.status = "Node added".into();
                }
                Err(err) => {
                    limbs.loops[i].nodes.remove(at);
                    limbs.past.pop();
                    self.status = why(err).into();
                }
            }
        } else if limbs.how == How::Wrap {
            match tracer.wrap(point) {
                Ok(ring) => {
                    limbs.remember();
                    limbs.loops.retain(|l| l.ring.is_some());
                    limbs.loops.push(Loop {
                        nodes: ring.nodes(NODES, point),
                        ring: Some(ring),
                        ..Loop::default()
                    });
                    limbs.now = limbs.loops.len() - 1;
                    limbs.node = None;
                    limbs.check(&tracer);
                    self.status = "Wrapped · drag the nodes to adjust".into();
                }
                Err(err) => self.status = why(err).into(),
            }
        } else {
            limbs.remember();
            limbs.loops.push(Loop {
                nodes: vec![point],
                ..Loop::default()
            });
            limbs.now = limbs.loops.len() - 1;
            limbs.node = Some(0);
        }
        self.limbs_changed();
    }

    /// Takes away the node under the pointer. False when there is none.
    pub(super) fn limb_right_click(&mut self, response: &egui::Response) -> bool {
        let Some((i, k)) = response
            .interact_pointer_pos()
            .and_then(|p| self.node_under(response.rect, p, grab()))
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
        let shown = limbs.loops[i].ring.is_some();
        if shown && let Err(err) = limbs.trace(&tracer, i) {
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
        self.step_nodes(false)
    }

    /// Makes the last change taken back again. False when there is none.
    pub(super) fn redo_nodes(&mut self) -> bool {
        self.step_nodes(true)
    }

    fn step_nodes(&mut self, forward: bool) -> bool {
        let Some(id) = self.design_target() else {
            return false;
        };
        let tracer = self.limb_tracer(id);
        let limbs = &mut self.cad.limbs;
        let now = limbs.nodes();
        let (from, to) = if forward {
            (&mut limbs.future, &mut limbs.past)
        } else {
            (&mut limbs.past, &mut limbs.future)
        };
        let Some(nodes) = from.pop() else {
            return false;
        };
        to.push(now);
        limbs.put_back(nodes);
        self.status = if forward { "Redone" } else { "Undone" }.into();
        if let Some(tracer) = tracer {
            self.trace_again(&tracer);
        }
        self.limbs_changed();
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
            _ => match tracer.flat(&l.nodes) {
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
            .take(if self.cad.limbs.shaping_peg { 9 } else { 0 })
            .map(|&(h, at)| (h, at.distance(p)))
            .filter(|(_, d)| *d <= grab())
            .min_by(|a, b| a.1.total_cmp(&b.1));
        // A node nearer the pointer is the one meant.
        if let Some((i, k)) = self.node_under(rect, p, grab()) {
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
            None if !self.cad.limbs.shaping_peg => return None,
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
        if !self.cad.limbs.shaping_peg {
            // Just a dot to click.
            painter.circle(
                g.handles[0].1,
                5.0,
                egui::Color32::from_rgb(90, 200, 255),
                ink,
            );
            return;
        }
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
        ui.weak(if self.cad.limbs.shaping_peg {
            "Circles turn it · orange makes it bigger or smaller · the white square longer · the middle moves it"
        } else {
            "Click the blue dot on the model for its handles"
        });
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
        // Ready by the time it is wanted, and nodes kept with the model.
        if self.limb_tracer(id).is_none() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Getting the model ready…");
            });
        }
        let before = self.cad.limbs.connectors;
        if ui
            .add(egui::Button::new(format!(
                "{}  Find the limbs",
                icon::PERSON_ARMS_SPREAD
            )))
            .on_hover_text("Puts a cut at each joint of a figure: shoulders, hips and neck")
            .clicked()
        {
            self.find_limbs(id);
        }
        ui.horizontal_wrapped(|ui| {
            let how = &mut self.cad.limbs.how;
            ui.selectable_value(how, How::Wrap, "Wrap")
                .on_hover_text("One click goes round the limb, along the crease if there is one");
            ui.selectable_value(how, How::Place, "Place nodes")
                .on_hover_text("Click round the limb, then preview the cut");
            ui.selectable_value(how, How::Draw, "Draw")
                .on_hover_text("Draw the line on the model, then preview the cut");
        });
        let limbs = &self.cad.limbs;
        let pending = limbs.pending();
        let hint = match (limbs.how, limbs.loops.get(limbs.now)) {
            (How::Place, _) if pending => {
                "Click on round the limb · drag beside the model to turn it"
            }
            (How::Draw, _) if pending => {
                "Turn the model with the right button and draw on · gaps are closed for you"
            }
            (How::Wrap, None) => "Click a limb where it should come off",
            (How::Place, None) => "Click round the limb where it should come off",
            (How::Draw, None) => "Draw round the limb where it should come off",
            _ => {
                "Drag a node to move it · click the model to add one · right-click a node to delete it"
            }
        };
        ui.weak(touch::words(hint));
        if pending {
            let enough = limbs.loops[limbs.now].nodes.len() >= 3;
            let button = egui::Button::new(format!("{}  Preview the cut", icon::EYE))
                .fill(egui::Color32::from_rgb(176, 92, 32));
            if ui
                .add_enabled(enough, button)
                .on_hover_text("Or press Enter")
                .on_disabled_hover_text("Put at least three nodes round the limb")
                .clicked()
            {
                self.preview_nodes();
            }
        }
        let limbs = &self.cad.limbs;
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
            let trouble = match l.frees {
                Some(Frees::Joined) => "Still joined somewhere else · cut there too",
                Some(Frees::Crossing) => "Two cuts cross · move them apart",
                _ => "",
            };
            if !trouble.is_empty() {
                ui.colored_label(egui::Color32::from_rgb(240, 170, 70), trouble);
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
                if self.cad.limbs.how != How::Wrap
                    && ui
                        .button("Start another cut")
                        .on_hover_text("The next nodes go round another limb")
                        .clicked()
                {
                    self.cad.limbs.now = self.cad.limbs.loops.len();
                    self.cad.limbs.node = None;
                    self.limbs_changed();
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
        let joined = limbs
            .loops
            .iter()
            .any(|l| matches!(l.frees, Some(Frees::Joined | Frees::Crossing)));
        let many = limbs.loops.iter().filter(|l| has(l)).count() > 1;
        let label = format!(
            "{}  {}",
            icon::KNIFE,
            if many { "Cut them off" } else { "Cut it off" }
        );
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
        let Some(tracer) = self.limb_tracer(id) else {
            return;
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
            let done = limb::cut_limbs(&tracer, &world, &rings, &pegs, Some(cancel))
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
            let sheet = if l.frees.is_some_and(|f| f != Frees::Apart) {
                [0.95, 0.35, 0.2]
            } else {
                [0.25, 0.8, 0.4]
            };
            ghost.extend(viewport::colored_tris(&ring.face(), sheet));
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
        // What is drawn so far, before there is a cut to show.
        let ink = egui::Stroke::new(3.0, egui::Color32::from_rgb(255, 219, 82));
        let trail = |line: &[Vec3]| {
            for pair in line.windows(2) {
                if let (Some(a), Some(b)) =
                    (self.to_screen(rect, pair[0]), self.to_screen(rect, pair[1]))
                {
                    let seen = self.node_in_sight(rect, (pair[0] + pair[1]) * 0.5);
                    let tint = if seen {
                        ink.color
                    } else {
                        ink.color.gamma_multiply(0.25)
                    };
                    painter.line_segment([a, b], egui::Stroke::new(ink.width, tint));
                }
            }
        };
        if limbs.how == How::Draw {
            for l in limbs.loops.iter().filter(|l| l.ring.is_none()) {
                trail(&l.nodes);
            }
        }
        if let Some(stroke) = &limbs.stroke {
            trail(stroke);
        }
        let under = response
            .hover_pos()
            .and_then(|p| self.node_under(rect, p, grab()));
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
        // Where a click would put a node.
        let idle = !limbs.dragging && limbs.peg_drag.is_none() && limbs.stroke.is_none();
        if idle
            && let Some(pointer) = response.hover_pos()
            && self.node_under(rect, pointer, 6.0).is_none()
            && self.peg_handle_under(response, pointer).is_none()
            && let Some((id, point)) = self.surface_under(rect, pointer)
            && self.design_target() == Some(id)
            && let Some(at) = self.to_screen(rect, point)
        {
            let ghost = egui::Color32::from_rgba_unmultiplied(255, 255, 255, 130);
            if let Some(i) = self.cut_for(point)
                && let Some(l) = limbs.loops.get(i)
                && !l.nodes.is_empty()
            {
                // The two nodes it would go between.
                let to = place_for(&l.nodes, point);
                for p in [l.nodes[to - 1], l.nodes[to % l.nodes.len()]] {
                    if let Some(q) = self.to_screen(rect, p) {
                        painter.line_segment([at, q], egui::Stroke::new(1.5, ghost));
                    }
                }
            }
            painter.circle(at, 5.0, ghost, egui::Stroke::new(1.0, egui::Color32::BLACK));
        }
        if limbs.dragging || limbs.peg_drag.is_some() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        } else if under.is_some() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
        }
    }
}
