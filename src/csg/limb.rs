//! Cutting a limb off: a cut that goes round one part of a model and
//! leaves everything else it would pass through alone.
//!
//! The cut passes through the spots put on the surface. A plane is found
//! for them that takes the shortest way round, and bent gently to meet
//! every spot. What is taken away is a sheet too thin to print, just wider
//! than the limb, so both faces of the cut are smooth and match.

use super::connect::{CutPieces, Seam, join};
use super::{
    CancelToken, ConnectorKind, ConnectorShape, Connectors, CsgError, Frame, Solid,
    connector_spots, distance_to_edge, inside,
};
use crate::bvh::Bvh;
use crate::mesh::{Mesh, connected_shells};
use glam::{Mat3, Quat, Vec2, Vec3};
use manifold_rust::cross_section::CrossSection;
use manifold_rust::linalg::{Vec2 as KVec2, Vec3 as KVec3};
use manifold_rust::manifold::Manifold;
use rayon::prelude::*;
use std::collections::HashMap;
use std::f32::consts::PI;

/// How thick the sheet taken away is: less than any printer shows.
const KERF_MM: f32 = 0.02;
/// The least wall left round a peg's socket.
const LEAST_WALL_MM: f32 = 0.6;
const NONE: u32 = u32::MAX;

/// Why a cut cannot go round.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RingError {
    /// The way round meets a hole in the surface, or never comes back.
    Open,
    /// It comes back without passing every spot.
    Apart,
}

/// How far the cut lies from its plane: through the spots, and back to the
/// plane away from them.
#[derive(Clone, Debug, Default)]
struct Bend {
    pull: Vec<(Vec2, f32)>,
    reach: f32,
}

impl Bend {
    fn kernel(&self, d: f32) -> f32 {
        let r = d / self.reach;
        if r >= 1.0 {
            0.0
        } else {
            (1.0 - r).powi(4) * (4.0 * r + 1.0)
        }
    }

    /// Through each of `spots`, a place on the plane and a height there.
    fn through(spots: &[(Vec2, f32)], across: f32) -> Bend {
        let mut bend = Bend {
            pull: Vec::new(),
            reach: across * 1.3,
        };
        for &(p, h) in spots {
            // Two spots all but on top of each other would fold the cut.
            if bend.pull.iter().all(|(q, _)| q.distance(p) > across * 0.03) {
                bend.pull.push((p, h));
            }
        }
        let n = bend.pull.len();
        if bend.pull.iter().all(|(_, h)| h.abs() < 1e-4) {
            return Bend::default();
        }
        let mut m: Vec<Vec<f64>> = (0..n)
            .map(|i| {
                let mut row: Vec<f64> = (0..n)
                    .map(|j| f64::from(bend.kernel(bend.pull[i].0.distance(bend.pull[j].0))))
                    .collect();
                row[i] += 1e-6;
                row.push(f64::from(bend.pull[i].1));
                row
            })
            .collect();
        for k in 0..n {
            let best = (k..n)
                .max_by(|&a, &b| m[a][k].abs().total_cmp(&m[b][k].abs()))
                .unwrap_or(k);
            m.swap(k, best);
            let lead = m[k].clone();
            for (i, row) in m.iter_mut().enumerate() {
                if i != k {
                    let f = row[k] / lead[k];
                    for (cell, l) in row.iter_mut().zip(&lead) {
                        *cell -= f * l;
                    }
                }
            }
        }
        for (k, pull) in bend.pull.iter_mut().enumerate() {
            pull.1 = (m[k][n] / m[k][k]) as f32;
        }
        bend
    }

    fn at(&self, p: Vec2) -> f32 {
        self.pull
            .iter()
            .map(|(q, w)| w * self.kernel(q.distance(p)))
            .sum()
    }
}

/// A cut round a limb.
#[derive(Clone, Debug)]
pub struct Ring {
    /// The plane the cut lies along. Its normal points to the limb once
    /// [`Tracer::free`] has found which side that is.
    pub frame: Frame,
    bend: Bend,
    /// The way round, on the surface.
    pub line: Vec<Vec3>,
    faces: Vec<u32>,
    /// The outline of the cut on its plane, hollows included.
    outline: Vec<[Vec2; 2]>,
}

impl Ring {
    fn height(&self, p: Vec3) -> f32 {
        let q = self.frame.to_plane(p);
        q.z - self.bend.at(q.truncate())
    }

    /// How long the way round is.
    pub fn length(&self) -> f32 {
        closed_length(&self.line)
    }

    /// The limb's width there, were it round.
    pub fn across(&self) -> f32 {
        self.length() / PI
    }

    /// `count` places evenly round the cut, the first by `near`.
    pub fn nodes(&self, count: usize, near: Vec3) -> Vec<Vec3> {
        let n = self.line.len();
        let first = (0..n)
            .min_by(|&a, &b| {
                let d = |i: usize| self.line[i].distance_squared(near);
                d(a).total_cmp(&d(b))
            })
            .unwrap_or(0);
        let step = self.length() / count.max(1) as f32;
        let mut out = Vec::with_capacity(count);
        let mut gone = 0.0;
        for i in 0..n {
            let (a, b) = (self.line[(first + i) % n], self.line[(first + i + 1) % n]);
            let long = a.distance(b);
            while out.len() < count && out.len() as f32 * step <= gone + long {
                let t = (out.len() as f32 * step - gone) / long.max(1e-9);
                out.push(a.lerp(b, t.clamp(0.0, 1.0)));
            }
            gone += long;
        }
        out
    }

    /// The same cut seen from its other side.
    pub fn turn_over(&mut self) {
        let was = self.frame;
        self.frame = Frame::new(was.origin, -was.normal);
        let now = self.frame;
        let over = |p: Vec2| now.to_plane(was.to_world(p.extend(0.0))).truncate();
        for (p, h) in &mut self.bend.pull {
            *p = over(*p);
            *h = -*h;
        }
        for ends in &mut self.outline {
            *ends = ends.map(over);
        }
    }

    fn flat_line(&self) -> Vec<Vec2> {
        self.line
            .iter()
            .map(|p| self.frame.to_plane(*p).truncate())
            .collect()
    }

    fn lift(&self, p: Vec2) -> Vec3 {
        self.frame.to_world(p.extend(self.bend.at(p)))
    }

    /// The cut itself, a little wider than the limb: to show.
    pub fn sheet(&self) -> Mesh {
        let line = self.flat_line();
        let n = line.len().min(160);
        if n < 3 {
            return Mesh::default();
        }
        let rim: Vec<Vec2> = (0..n).map(|k| line[k * line.len() / n]).collect();
        let middle = rim.iter().sum::<Vec2>() / n as f32;
        const STEPS: usize = 10;
        let mut out = Mesh::default();
        out.vertices.push(self.lift(middle).to_array());
        for step in 1..=STEPS {
            for p in &rim {
                let p = middle + (*p - middle) * 1.18 * step as f32 / STEPS as f32;
                out.vertices.push(self.lift(p).to_array());
            }
        }
        let at = |step: usize, k: usize| (1 + (step - 1) * n + k % n) as u32;
        for k in 0..n {
            out.indices.extend([0, at(1, k), at(1, k + 1)]);
            for s in 1..STEPS {
                let (a, b) = (at(s, k), at(s, k + 1));
                let (c, d) = (at(s + 1, k + 1), at(s + 1, k));
                out.indices.extend([a, d, c, a, c, b]);
            }
        }
        out
    }

    /// The thickest place of the cut, and how far it is from the edge.
    fn thickest(&self) -> Option<(Vec2, f32)> {
        let spot = *connector_spots(&self.outline, 0.0, 1.0, 1).first()?;
        Some((spot, distance_to_edge(spot, &self.outline)))
    }

    /// Where a peg goes: the place on the cut under `at` when a peg can
    /// stand there, or where the limb is thickest.
    pub fn seat(&self, at: Option<Vec3>) -> Option<Seat> {
        let place = at.map(|p| self.frame.to_plane(p).truncate());
        let (spot, room) = match place {
            Some(p) if inside(p, &self.outline) => (p, distance_to_edge(p, &self.outline)),
            _ => self.thickest()?,
        };
        Some(Seat {
            room,
            at: self.lift(spot),
        })
    }

    /// `usual` made to stand at `seat`: as big as sits well there, or as
    /// near to `wide` and `long` as leaves a wall round it. None where the
    /// limb is too thin for any.
    fn fitted(
        &self,
        usual: &Connectors,
        seat: &Seat,
        wide: Option<f32>,
        long: Option<f32>,
    ) -> Option<Connectors> {
        let mut c = *usual;
        c.count = 1;
        if c.shape == ConnectorShape::Sphere {
            c.chamfer_mm = 0.0;
            c.design = super::ConnectorDesign::Straight;
        }
        let room = seat.room;
        if c.kind == ConnectorKind::Magnet {
            // The largest disc sold that leaves a wall round it.
            let most = 2.0 * (room - c.wall_mm - c.clearance_mm - c.chamfer_mm);
            let most = wide.map_or(most, |w| w.min(most));
            (c.size_mm, c.depth_mm) = [(10.0, 3.0), (8.0, 3.0), (6.0, 2.0), (5.0, 2.0)]
                .into_iter()
                .chain([(4.0, 2.0), (3.0, 2.0), (2.0, 1.0)])
                .find(|(across, _)| *across <= most + 0.01)
                .unwrap_or((2.0, 1.0));
            return (c.margin_mm() <= room + 0.02).then_some(c);
        }
        c.chamfer_mm = c.chamfer_mm.min(room * 0.1);
        let lip = match c.design {
            super::ConnectorDesign::Snap => c.clearance_mm + c.lip_mm,
            _ => 0.0,
        };
        let size = |wall: f32| {
            let half = (room - wall - 0.02) / c.shape.outer_radius(1.0);
            ((half - c.clearance_mm - c.chamfer_mm - lip) * 2.0).max(1.0)
        };
        let (snug, most) = (
            size((room * 0.3).clamp(LEAST_WALL_MM, 4.0)),
            size(LEAST_WALL_MM),
        );
        c.wall_mm = LEAST_WALL_MM;
        c.size_mm = wide.map_or(snug.min(20.0), |w| w.clamp(1.0, most));
        let usual_long = match c.kind {
            ConnectorKind::Dowel => c.size_mm * 2.2,
            _ => c.size_mm * 1.3,
        };
        c.depth_mm = long.map_or(usual_long, |l| l.clamp(1.0, 60.0));
        (c.margin_mm() <= room + 0.02).then_some(c)
    }

    /// Where a line crosses the cut, near `from` on it.
    pub fn crossing(&self, from: Vec3, along: Vec3) -> Option<Vec3> {
        let slope = along.dot(self.frame.normal);
        let mut p = from;
        for _ in 0..12 {
            p -= along * (self.height(p) / slope);
        }
        (p.is_finite() && self.height(p).abs() < 0.01).then_some(p)
    }

    /// The sheet to take away.
    fn kerf(&self) -> Result<Solid, CsgError> {
        super::init();
        let mut line = self.flat_line();
        let area: f32 = (0..line.len())
            .map(|i| line[i].perp_dot(line[(i + 1) % line.len()]))
            .sum();
        if area < 0.0 {
            line.reverse();
        }
        let margin = (self.across() * 0.01).clamp(0.2, 0.6);
        let polygon = line
            .iter()
            .map(|p| KVec2::new(f64::from(p.x), f64::from(p.y)))
            .collect();
        let rim = CrossSection::from_polygons_fill(vec![polygon])
            .offset(f64::from(margin))
            .simplify(0.004)
            .to_polygons();
        let (mut lo, mut hi) = (Vec2::splat(f32::MAX), Vec2::splat(f32::MIN));
        for p in rim.iter().flatten() {
            let p = Vec2::new(p.x as f32, p.y as f32);
            lo = lo.min(p);
            hi = hi.max(p);
        }
        if lo.x > hi.x {
            return Err(CsgError::Empty);
        }
        lo -= Vec2::splat(0.5);
        hi += Vec2::splat(0.5);
        let n = if self.bend.pull.is_empty() { 1 } else { 96 };
        let half = KERF_MM * 0.5;
        let mut plate = Mesh::default();
        let (mut low, mut high) = (f32::MAX, f32::MIN);
        for side in [half, -half] {
            for j in 0..=n {
                for i in 0..=n {
                    let p = lo + (hi - lo) * Vec2::new(i as f32, j as f32) / n as f32;
                    let z = self.bend.at(p) + side;
                    (low, high) = (low.min(z), high.max(z));
                    plate.vertices.push([p.x, p.y, z]);
                }
            }
        }
        let w = n + 1;
        let under = w * w;
        let mut quad = |a: usize, b: usize, c: usize, d: usize| {
            plate.indices.extend([a, b, c, a, c, d].map(|i| i as u32));
        };
        for j in 0..n {
            for i in 0..n {
                let a = j * w + i;
                quad(a, a + 1, a + w + 1, a + w);
                quad(a + under, a + w + under, a + w + 1 + under, a + 1 + under);
            }
            let top = n * w;
            quad(j + 1, j, j + under, j + 1 + under);
            quad(top + j, top + j + 1, top + j + 1 + under, top + j + under);
            quad(j * w, (j + 1) * w, (j + 1) * w + under, j * w + under);
            quad(
                (j + 1) * w + n,
                j * w + n,
                j * w + n + under,
                (j + 1) * w + n + under,
            );
        }
        let plate = Solid::from_mesh(&plate)?;
        let tall = f64::from(high - low + 2.0);
        let prism = Solid(
            Manifold::extrude(&rim, tall, 0, 0.0, KVec2::new(1.0, 1.0)).translate(KVec3::new(
                0.0,
                0.0,
                f64::from(low - 1.0),
            )),
        );
        Ok(plate.intersect(&prism, None)?.transformed(&self.frame))
    }
}

fn closed_length(line: &[Vec3]) -> f32 {
    (0..line.len())
        .map(|i| line[i].distance(line[(i + 1) % line.len()]))
        .sum()
}

/// A place on a cut for a peg to stand.
#[derive(Clone, Copy, Debug)]
pub struct Seat {
    /// How far it is from the edge of the cut.
    pub room: f32,
    pub at: Vec3,
}

/// How far a peg may lean from square to its cut.
const MOST_LEAN: f32 = 60.0;

/// What joins the two sides of a cut again.
#[derive(Clone, Copy, Debug)]
pub struct Peg {
    pub connectors: Connectors,
    /// Where it stands on the cut, and which way: out along the normal.
    pub frame: Frame,
}

impl Peg {
    /// The frame of a peg on `ring` at `at`, turned by `turn` from square
    /// to the cut. None when it leans too far to go in.
    pub fn stance(ring: &Ring, at: Vec3, turn: Quat) -> Option<Frame> {
        let f = ring.frame;
        let world = |v: Vec3| f.u * v.x + f.v * v.y + f.normal * v.z;
        let axis = turn * Vec3::Z;
        (axis.z >= MOST_LEAN.to_radians().cos()).then(|| Frame {
            origin: at,
            u: world(turn * Vec3::X),
            v: world(turn * Vec3::Y),
            normal: world(axis),
        })
    }

    /// The way it points: into the limb, or out of it.
    fn way(&self) -> f32 {
        let c = &self.connectors;
        if c.flip && c.kind == ConnectorKind::Plug {
            -1.0
        } else {
            1.0
        }
    }

    /// How far it stands out of the cut.
    pub fn reach(&self) -> f32 {
        let c = &self.connectors;
        match c.kind {
            _ if c.shape == ConnectorShape::Sphere => c.size_mm * 0.5,
            ConnectorKind::Dowel => c.depth_mm * 0.5,
            _ => c.depth_mm,
        }
    }

    /// Its tip.
    pub fn tip(&self) -> Vec3 {
        self.frame.origin + self.frame.normal * (self.reach() * self.way())
    }

    /// How far its middle is from the cut along its length.
    fn lead(&self) -> f32 {
        match (self.connectors.kind, self.connectors.shape) {
            // Pins and magnets lie half on each side.
            (ConnectorKind::Dowel | ConnectorKind::Magnet, _) => 0.0,
            // Half a ball's middle is three eighths of the way out.
            (_, ConnectorShape::Sphere) => self.reach() * 0.375 * self.way(),
            _ => self.reach() * 0.5 * self.way(),
        }
    }

    /// Its centre of gravity.
    pub fn middle(&self) -> Vec3 {
        self.frame.origin + self.frame.normal * self.lead()
    }

    /// The peg as it would stand across the cut: to show.
    pub fn preview(&self) -> Mesh {
        self.connectors.preview(&[], &self.frame, &[Vec2::ZERO])
    }
}

/// What each ring does to the model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Frees {
    /// The two sides come apart.
    Apart,
    /// They are still joined somewhere else.
    Joined,
}

/// A model made ready to have cuts drawn round its limbs.
pub struct Tracer {
    corners: Vec<Vec3>,
    faces: Vec<[u32; 3]>,
    /// The face over each edge, from corner k to the next.
    over: Vec<[u32; 3]>,
    bvh: Bvh,
    size: f32,
}

impl Tracer {
    pub fn new(mesh: &Mesh) -> Tracer {
        let mut mesh = mesh.clone();
        mesh.weld(1e-4);
        let size = mesh.bounds().map_or(1.0, |(lo, hi)| {
            Vec3::from_array(hi).distance(Vec3::from_array(lo))
        });
        // Long faces are split, so a bent cut crosses them on its curve.
        split_long(&mut mesh, size / 120.0);
        let faces: Vec<[u32; 3]> = mesh
            .indices
            .chunks_exact(3)
            .map(|t| [t[0], t[1], t[2]])
            .collect();
        let mut edges: Vec<(u32, u32, u32, u8)> = faces
            .par_iter()
            .enumerate()
            .flat_map_iter(|(f, t)| {
                (0..3).map(move |k| {
                    let (a, b) = (t[k], t[(k + 1) % 3]);
                    (a.min(b), a.max(b), f as u32, k as u8)
                })
            })
            .collect();
        edges.par_sort_unstable();
        let mut over = vec![[NONE; 3]; faces.len()];
        for run in edges.chunk_by(|a, b| (a.0, a.1) == (b.0, b.1)) {
            // Where four faces meet on an edge they go in pairs.
            for pair in run.chunks_exact(2) {
                over[pair[0].2 as usize][pair[0].3 as usize] = pair[1].2;
                over[pair[1].2 as usize][pair[1].3 as usize] = pair[0].2;
            }
        }
        let bvh = Bvh::build(&mesh.vertices, &mesh.indices);
        Tracer {
            corners: mesh.vertices.iter().map(|v| Vec3::from_array(*v)).collect(),
            faces,
            over,
            bvh,
            size,
        }
    }

    /// The way round the surface where `f` is nothing, from a face near
    /// `from`, unless it is longer than `most`.
    fn walk(
        &self,
        f: &impl Fn(Vec3) -> f32,
        from: u32,
        most: f32,
    ) -> Option<(Vec<Vec3>, Vec<u32>)> {
        let ends = |t: u32| self.faces[t as usize].map(|c| f(self.corners[c as usize]));
        let crossed = |h: [f32; 3], k: usize| (h[k] > 0.0) != (h[(k + 1) % 3] > 0.0);
        // The face itself, or the nearest one the cut does cross.
        let mut start = None;
        let mut queue = std::collections::VecDeque::from([from]);
        let mut seen = std::collections::HashSet::from([from]);
        while let Some(t) = queue.pop_front() {
            let h = ends(t);
            if (0..3).any(|k| crossed(h, k)) {
                start = Some(t);
                break;
            }
            if seen.len() > 400 {
                break;
            }
            for n in self.over[t as usize] {
                if n != NONE && seen.insert(n) {
                    queue.push_back(n);
                }
            }
        }
        let start = start?;
        let (mut line, mut faces) = (Vec::new(), Vec::new());
        let mut length = 0.0;
        let (mut t, mut came) = (start, NONE);
        loop {
            let h = ends(t);
            let k = (0..3).find(|&k| crossed(h, k) && self.over[t as usize][k] != came)?;
            let [a, b] = [k, (k + 1) % 3].map(|k| self.corners[self.faces[t as usize][k] as usize]);
            let p = a.lerp(b, h[k] / (h[k] - h[(k + 1) % 3]));
            if let Some(last) = line.last() {
                length += p.distance(*last);
            }
            line.push(p);
            faces.push(t);
            let next = self.over[t as usize][k];
            if next == NONE || length > most || line.len() > self.faces.len() {
                return None;
            }
            (came, t) = (t, next);
            if t == start {
                return (line.len() >= 3).then_some((line, faces));
            }
        }
    }

    /// The face at `p` and the way the surface looks round there.
    fn at(&self, p: Vec3) -> Option<(u32, Vec3)> {
        let (_, _, face, normal) = self.bvh.closest_point(p, self.size)?;
        let mut near = Vec::new();
        self.bvh.triangles_near(p, self.size * 0.012, &mut near);
        let sum: Vec3 = near
            .iter()
            .map(|&t| {
                let [a, b, c] = self.faces[t as usize].map(|c| self.corners[c as usize]);
                (b - a).cross(c - a)
            })
            .filter(|n| n.dot(normal) > 0.0)
            .sum();
        Some((face, sum.normalize_or(normal)))
    }

    /// The cut round the model through `spots`. One spot takes the
    /// narrowest way round there; more of them steer it. `flat` keeps the
    /// cut a plane, as close to the spots as one goes.
    pub fn ring(&self, spots: &[Vec3], flat: bool) -> Result<Ring, RingError> {
        let first = *spots.first().ok_or(RingError::Open)?;
        let looks: Vec<(u32, Vec3)> = spots
            .iter()
            .map(|p| self.at(*p))
            .collect::<Option<_>>()
            .ok_or(RingError::Open)?;
        let from = looks[0].0;
        let length = |n: Vec3, most: f32| {
            self.walk(&|p: Vec3| (p - first).dot(n), from, most)
                .map(|(line, _)| line)
        };
        let normal = if spots.len() == 1 {
            self.narrowest(looks[0].1, |n, most| {
                length(n, most).map(|line| closed_length(&line))
            })
            .map(|n| self.square_to_limb(first, looks[0].1, n))
            .ok_or(RingError::Open)?
        } else {
            self.through_all(spots, &looks, &length)
                .ok_or(RingError::Open)?
        };
        let middle = spots.iter().sum::<Vec3>() / spots.len() as f32;
        let frame = Frame::new(middle, normal);
        let plane = |p: Vec3| (p - middle).dot(normal);
        let bend = if flat || spots.len() < 3 {
            Bend::default()
        } else {
            let span = spots
                .iter()
                .map(|p| p.distance(middle) * 2.0)
                .fold(0.0, f32::max);
            let across = self
                .walk(&plane, from, f32::MAX)
                .map_or(span, |(line, _)| closed_length(&line) / PI)
                .max(span);
            let heights: Vec<(Vec2, f32)> = spots
                .iter()
                .map(|p| {
                    let q = frame.to_plane(*p);
                    (q.truncate(), q.z)
                })
                .collect();
            Bend::through(&heights, across)
        };
        let mut ring = Ring {
            frame,
            bend,
            line: Vec::new(),
            faces: Vec::new(),
            outline: Vec::new(),
        };
        let (line, faces) = self
            .walk(&|p| ring.height(p), from, f32::MAX)
            .ok_or(RingError::Open)?;
        (ring.line, ring.faces) = (line, faces);
        let near = (ring.across() * if flat { 0.25 } else { 0.06 }).max(0.1);
        if spots.iter().any(|p| away(*p, &ring.line) > near) {
            return Err(RingError::Apart);
        }
        ring.outline = self.outline(&ring);
        Ok(ring)
    }

    /// The plane with the shortest way round, for one spot on a surface
    /// that looks along `up`. It must go through the limb there, not just
    /// graze it, so it stays near upright on the surface.
    fn narrowest(&self, up: Vec3, length: impl Fn(Vec3, f32) -> Option<f32>) -> Option<Vec3> {
        let (a, b) = up.any_orthonormal_pair();
        let mut best = (f32::MAX, Vec3::ZERO);
        let attempt = |n: Vec3, best: &mut (f32, Vec3)| {
            if let Some(l) = length(n, best.0)
                && l < best.0
            {
                *best = (l, n);
                return true;
            }
            false
        };
        for k in 0..36 {
            let (s, c) = (k as f32 * PI / 36.0).sin_cos();
            attempt(a * c + b * s, &mut best);
        }
        if best.1 == Vec3::ZERO {
            return None;
        }
        let start = best.1;
        for step in [10.0f32, 5.0, 2.5, 1.0] {
            let step = step.to_radians().tan();
            loop {
                let (u, v) = best.1.any_orthonormal_pair();
                let better = [u, -u, v, -v].into_iter().any(|d| {
                    let n = (best.1 + d * step).normalize();
                    n.dot(up).abs() < 0.6 && n.dot(start) > 0.7 && attempt(n, &mut best)
                });
                if !better {
                    break;
                }
            }
        }
        Some(best.1)
    }

    /// The plane at `first` turned from `narrow`, the shortest way round,
    /// to lie square across the limb. On one that tapers the shortest way
    /// leans to its thin end.
    fn square_to_limb(&self, first: Vec3, up: Vec3, narrow: Vec3) -> Vec3 {
        let around = |n: Vec3, off: f32| -> Option<(Vec3, f32)> {
            let p = first + n * off;
            let (_, _, from, _) = self.bvh.closest_point(p, self.size)?;
            let (line, _) = self.walk(&|q: Vec3| (q - p).dot(n), from, f32::MAX)?;
            let (mut sum, mut long) = (Vec3::ZERO, 0.0);
            for (i, a) in line.iter().enumerate() {
                let b = line[(i + 1) % line.len()];
                let l = a.distance(b);
                sum += (*a + b) * (0.5 * l);
                long += l;
            }
            Some((sum / long, long))
        };
        let Some((_, least)) = around(narrow, 0.0) else {
            return narrow;
        };
        let step = least / PI * 0.12;
        let mut n = narrow;
        for _ in 0..8 {
            let (Some((a, la)), Some((b, lb))) = (around(n, -step), around(n, step)) else {
                break;
            };
            // Where it runs into the body the middle jumps: no guide.
            if la.max(lb) > la.min(lb) * 1.5 {
                break;
            }
            let along = (b - a).normalize_or(n);
            if along.dot(narrow) < 0.7 || along.dot(up).abs() > 0.7 {
                break;
            }
            n = along;
        }
        match around(n, 0.0) {
            Some((_, long)) if long < least * 1.25 => n,
            _ => narrow,
        }
    }

    /// The plane through several spots: close to all of them, and where
    /// they leave it free, as short a way round as there is.
    fn through_all(
        &self,
        spots: &[Vec3],
        looks: &[(u32, Vec3)],
        length: &(impl Fn(Vec3, f32) -> Option<Vec<Vec3>> + Sync),
    ) -> Option<Vec3> {
        let middle = spots.iter().sum::<Vec3>() / spots.len() as f32;
        // The way the spots are strung out most.
        let mut spread = Mat3::ZERO;
        for p in spots {
            let d = *p - middle;
            spread += Mat3::from_cols(d * d.x, d * d.y, d * d.z);
        }
        let far = spots
            .iter()
            .map(|p| *p - middle)
            .max_by(|a, b| a.length().total_cmp(&b.length()))?;
        let mut along = far.try_normalize()?;
        for _ in 0..40 {
            along = (spread * along).normalize_or(along);
        }
        let (a, b) = along.any_orthonormal_pair();
        let look = looks.iter().map(|l| l.1).sum::<Vec3>() / looks.len() as f32;
        let judge = |angle: f32| -> Option<(f32, f32, Vec3)> {
            let (s, c) = angle.sin_cos();
            let n = a * c + b * s;
            // Spots that all look one way are on one face of the limb: go
            // through it, not under its skin.
            if n.dot(look).abs() > 0.75 {
                return None;
            }
            let line = length(n, f32::MAX)?;
            let long = closed_length(&line);
            let across = long / PI;
            let off = spots
                .iter()
                .map(|p| (*p - middle).dot(n).powi(2))
                .sum::<f32>()
                / spots.len() as f32;
            // A way round that leaves a spot out is a last resort.
            let missed = spots
                .iter()
                .filter(|p| away(**p, &line) > across * 0.35)
                .count();
            Some((
                long,
                40.0 * off / (across * across) + 10.0 * missed as f32,
                n,
            ))
        };
        let all: Vec<(f32, (f32, f32, Vec3))> = (0..60)
            .into_par_iter()
            .map(|k| k as f32 * PI / 60.0)
            .filter_map(|t| Some((t, judge(t)?)))
            .collect();
        let short = all.iter().map(|x| x.1.0).fold(f32::MAX, f32::min);
        let score = |j: &(f32, f32, Vec3)| j.0 / short + j.1;
        let mut best = all
            .into_iter()
            .min_by(|x, y| score(&x.1).total_cmp(&score(&y.1)))?;
        for step in [1.5f32, 0.75, 0.35] {
            for t in [best.0 - step.to_radians(), best.0 + step.to_radians()] {
                if let Some(j) = judge(t)
                    && score(&j) < score(&best.1)
                {
                    best = (t, j);
                }
            }
        }
        Some(best.1.2)
    }

    /// The cut's outline on its plane: the way round, and round any hollow
    /// inside it.
    fn outline(&self, ring: &Ring) -> Vec<[Vec2; 2]> {
        let line = ring.flat_line();
        let n = line.len();
        let mut out: Vec<[Vec2; 2]> = (0..n).map(|i| [line[i], line[(i + 1) % n]]).collect();
        let (mut lo, mut hi) = (Vec2::splat(f32::MAX), Vec2::splat(f32::MIN));
        for p in &line {
            lo = lo.min(*p);
            hi = hi.max(*p);
        }
        let mine: std::collections::HashSet<u32> = ring.faces.iter().copied().collect();
        let within: Vec<[Vec2; 2]> = self
            .faces
            .par_iter()
            .enumerate()
            .filter_map(|(t, face)| {
                let q = face.map(|c| ring.frame.to_plane(self.corners[c as usize]));
                if q.iter().all(|p| p.x < lo.x || p.y < lo.y)
                    || q.iter().all(|p| p.x > hi.x || p.y > hi.y)
                    || mine.contains(&(t as u32))
                {
                    return None;
                }
                let h = q.map(|p| p.z - ring.bend.at(p.truncate()));
                let mut ends = (0..3).filter_map(|k| {
                    let j = (k + 1) % 3;
                    ((h[k] > 0.0) != (h[j] > 0.0))
                        .then(|| q[k].lerp(q[j], h[k] / (h[k] - h[j])).truncate())
                });
                let pair = [ends.next()?, ends.next()?];
                inside((pair[0] + pair[1]) * 0.5, &out).then_some(pair)
            })
            .collect();
        out.extend(within);
        out
    }

    /// `usual` standing at `seat` and turned: as big as suits the limb, or
    /// as near to `wide` and `long` as fits inside it. None where the limb
    /// is too thin for any.
    pub fn peg(
        &self,
        ring: &Ring,
        usual: &Connectors,
        seat: &Seat,
        [wide, long]: [Option<f32>; 2],
        turn: Quat,
    ) -> Option<Peg> {
        let first = ring.fitted(usual, seat, wide, long)?;
        let frame = Peg::stance(ring, seat.at, turn)?;
        let stands = |c: &Connectors| c.stands(&self.bvh, &frame, Vec3::ZERO);
        let found = if first.kind == ConnectorKind::Magnet {
            std::iter::successors(Some(first), |c| {
                let less = ring.fitted(usual, seat, Some(c.size_mm - 0.1), None)?;
                (less.size_mm < c.size_mm).then_some(less)
            })
            .find(stands)
        } else {
            // Thinner, shorter or both: the one that holds best. Length
            // past one and a half times the width adds little.
            let hold = |c: &Connectors| c.size_mm * c.depth_mm.min(c.size_mm * 1.5);
            let mut sizes: Vec<Connectors> = (0..12)
                .map(|k| 0.9f32.powi(k))
                .flat_map(|w| (0..12).map(move |k| (w, 0.86f32.powi(k))))
                .map(|(w, l)| Connectors {
                    size_mm: first.size_mm * w,
                    depth_mm: first.depth_mm * l,
                    ..first
                })
                .filter(|c| c.size_mm >= 0.9)
                .collect();
            sizes.sort_by(|a, b| hold(b).total_cmp(&hold(a)));
            sizes.into_iter().find(stands)
        };
        Some(Peg {
            connectors: found?,
            frame,
        })
    }

    /// Whether each ring frees a piece, with all of them cut. Turns each
    /// so its normal points to the smaller side, the limb.
    pub fn free(&self, rings: &mut [Ring]) -> Vec<Frees> {
        let mut part = vec![NONE; self.faces.len()];
        for ring in rings.iter() {
            for &f in &ring.faces {
                part[f as usize] = NONE - 1;
            }
        }
        let mut areas: Vec<f32> = Vec::new();
        for start in 0..self.faces.len() {
            if part[start] != NONE {
                continue;
            }
            let id = areas.len() as u32;
            let mut area = 0.0;
            let mut stack = vec![start as u32];
            part[start] = id;
            while let Some(t) = stack.pop() {
                let [a, b, c] = self.faces[t as usize].map(|c| self.corners[c as usize]);
                area += (b - a).cross(c - a).length();
                for n in self.over[t as usize] {
                    if n != NONE && part[n as usize] == NONE {
                        part[n as usize] = id;
                        stack.push(n);
                    }
                }
            }
            areas.push(area);
        }
        rings
            .iter_mut()
            .map(|ring| {
                let mut sides = [None::<u32>; 2];
                for &f in &ring.faces {
                    for n in self.over[f as usize] {
                        if n == NONE || part[n as usize] >= NONE - 1 {
                            continue;
                        }
                        let id = part[n as usize];
                        let c = self.faces[n as usize].map(|c| self.corners[c as usize]);
                        let side = usize::from(ring.height((c[0] + c[1] + c[2]) / 3.0) > 0.0);
                        if sides[side].is_none_or(|s| areas[s as usize] < areas[id as usize]) {
                            sides[side] = Some(id);
                        }
                    }
                }
                match sides {
                    [Some(a), Some(b)] if a == b => Frees::Joined,
                    [Some(a), Some(b)] => {
                        if areas[b as usize] > areas[a as usize] {
                            ring.turn_over();
                        }
                        Frees::Apart
                    }
                    _ => Frees::Apart,
                }
            })
            .collect()
    }
}

/// How far `p` is from a closed line.
fn away(p: Vec3, line: &[Vec3]) -> f32 {
    (0..line.len())
        .map(|i| {
            let (a, b) = (line[i], line[(i + 1) % line.len()]);
            let ab = b - a;
            let t = ((p - a).dot(ab) / ab.length_squared().max(1e-12)).clamp(0.0, 1.0);
            (a + ab * t).distance(p)
        })
        .fold(f32::MAX, f32::min)
}

/// Halves every edge longer than `most`, over and over, keeping the mesh
/// joined up.
fn split_long(mesh: &mut Mesh, most: f32) {
    for _ in 0..12 {
        let mut mids: HashMap<(u32, u32), u32> = HashMap::new();
        for t in mesh.indices.chunks_exact(3) {
            for k in 0..3 {
                let (a, b) = (t[k].min(t[(k + 1) % 3]), t[k].max(t[(k + 1) % 3]));
                let [p, q] = [a, b].map(|i| Vec3::from_array(mesh.vertices[i as usize]));
                if p.distance_squared(q) > most * most {
                    mids.entry((a, b)).or_insert_with(|| {
                        mesh.vertices.push(p.lerp(q, 0.5).to_array());
                        mesh.vertices.len() as u32 - 1
                    });
                }
            }
        }
        if mids.is_empty() || mesh.indices.len() > 12_000_000 {
            return;
        }
        let mut out = Vec::with_capacity(mesh.indices.len() * 2);
        for t in mesh.indices.chunks_exact(3) {
            let m = [0, 1, 2].map(|k| {
                let (a, b) = (t[k], t[(k + 1) % 3]);
                mids.get(&(a.min(b), a.max(b))).copied()
            });
            match m.iter().flatten().count() {
                0 => out.extend_from_slice(t),
                3 => {
                    let [x, y, z] = m.map(|m| m.unwrap_or(0));
                    out.extend([t[0], x, z, x, t[1], y, z, y, t[2], x, y, z]);
                }
                1 => {
                    let k = m.iter().position(Option::is_some).unwrap_or(0);
                    let x = m[k].unwrap_or(0);
                    let [a, b, c] = [t[k], t[(k + 1) % 3], t[(k + 2) % 3]];
                    out.extend([a, x, c, x, b, c]);
                }
                _ => {
                    // The edge from `a` to `b` stays whole.
                    let k = m.iter().position(Option::is_none).unwrap_or(0);
                    let [a, b, c] = [t[k], t[(k + 1) % 3], t[(k + 2) % 3]];
                    let (x, y) = (m[(k + 1) % 3].unwrap_or(0), m[(k + 2) % 3].unwrap_or(0));
                    out.extend([a, b, x, a, x, y, y, x, c]);
                }
            }
        }
        mesh.indices = out;
    }
}

/// A model with limbs cut off.
pub struct LimbCut {
    /// The pieces, largest first.
    pub parts: Vec<Mesh>,
    pub pins: Vec<Mesh>,
    pub made: usize,
    pub wanted: usize,
}

/// Cuts a model along `rings`, with a peg or none for each. A peg stands on
/// the body unless it is flipped.
pub fn cut_limbs(
    mesh: &Mesh,
    rings: &[Ring],
    pegs: &[Option<Peg>],
    cancel: Option<&CancelToken>,
) -> Result<LimbCut, CsgError> {
    let mut solid = Solid::from_mesh(mesh)?;
    for ring in rings {
        solid = solid.subtract(&ring.kerf()?, cancel)?;
    }
    let shells = connected_shells(&solid.to_mesh());
    let trees: Vec<Bvh> = shells
        .iter()
        .map(|m| Bvh::build(&m.vertices, &m.indices))
        .collect();
    // The shell each side of each cut belongs to: the limb's, and the
    // body's.
    let mut sides = Vec::with_capacity(rings.len());
    for ring in rings {
        let (spot, _) = ring.thickest().ok_or(CsgError::Empty)?;
        let from = ring.lift(spot);
        let hit = |way: Vec3| {
            trees
                .iter()
                .enumerate()
                .filter_map(|(k, tree)| Some((k, tree.raycast(from, way, KERF_MM * 2.0)?.t)))
                .min_by(|a, b| a.1.total_cmp(&b.1))
                .map(|(k, _)| k)
        };
        match (hit(ring.frame.normal), hit(-ring.frame.normal)) {
            (Some(limb), Some(body)) if limb != body => sides.push([limb, body]),
            (Some(_), Some(_)) => return Err(CsgError::Joined),
            _ => return Err(CsgError::Empty),
        }
    }
    let mut parts: Vec<Option<Mesh>> = vec![None; shells.len()];
    for &k in sides.iter().flatten() {
        parts[k] = Some(shells[k].clone());
    }
    // Loose parts and hollows no cut touches go with the piece they are in
    // or nearest to.
    for (k, shell) in shells.iter().enumerate() {
        if sides.iter().flatten().any(|&s| s == k) {
            continue;
        }
        let Some(p) = shell.vertices.first().map(|v| Vec3::from_array(*v)) else {
            continue;
        };
        let near = (0..shells.len())
            .filter(|s| sides.iter().flatten().any(|t| t == s))
            .filter_map(|s| Some((s, trees[s].closest_point(p, f32::MAX.sqrt())?.0)))
            .min_by(|a, b| a.1.total_cmp(&b.1));
        if let Some((s, _)) = near
            && let Some(part) = &mut parts[s]
        {
            part.append(shell);
        }
    }
    let mut out = LimbCut {
        parts: Vec::new(),
        pins: Vec::new(),
        made: 0,
        wanted: 0,
    };
    for ((ring, &[limb, body]), peg) in rings.iter().zip(&sides).zip(pegs) {
        let Some(peg) = peg.filter(|p| p.connectors.kind != ConnectorKind::None) else {
            continue;
        };
        let (Some(a), Some(b)) = (&parts[limb], &parts[body]) else {
            continue;
        };
        let c = &peg.connectors;
        // How far the cut lies above and below the peg's foot across it.
        let f = peg.frame;
        let wide = c.shape.outer_radius(c.size_mm * 0.5 + c.clearance_mm);
        let uneven = (0..16)
            .filter_map(|k| {
                let d = Vec2::from_angle(k as f32 * PI / 8.0) * wide;
                let p = f.to_world(d.extend(0.0));
                let on = ring.crossing(p, f.normal)?;
                Some((on - p).dot(f.normal).abs())
            })
            .fold(KERF_MM, f32::max);
        let seam = Seam {
            frame: &f,
            segments: &[],
            height: &|_| 0.0,
            uneven,
        };
        let solids = [Solid::from_mesh(a)?, Solid::from_mesh(b)?];
        let done: CutPieces = join(mesh, solids, &seam, c, &[Vec2::ZERO], cancel)?;
        parts[limb] = Some(done.ahead);
        parts[body] = Some(done.behind);
        out.pins.extend(done.pins);
        out.made += done.made;
        out.wanted += done.wanted;
    }
    out.parts = parts.into_iter().flatten().collect();
    out.parts
        .sort_by(|a, b| Solid::volume_of(b).total_cmp(&Solid::volume_of(a)));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::csg::boolean;
    use crate::mesh::{BooleanOp, box_mesh};
    use crate::shapes;

    fn rod(r: f32, from: Vec3, to: Vec3) -> Mesh {
        let long = from.distance(to);
        let f = Frame::new(from, to - from);
        let mesh = shapes::cylinder(r, long);
        let low = mesh.bounds().map_or(0.0, |(lo, _)| lo[2]);
        mesh.transformed(|p| f.to_world(Vec3::new(p[0], p[1], p[2] - low)).to_array())
    }

    fn joined(parts: &[Mesh]) -> Mesh {
        parts[1..].iter().fold(parts[0].clone(), |all, p| {
            boolean(&all, p, BooleanOp::Union, None).expect("joins")
        })
    }

    /// A body with an arm out to each side at one height.
    fn figure() -> Mesh {
        joined(&[
            box_mesh([-10.0, -8.0, 0.0], [10.0, 8.0, 60.0]),
            rod(4.0, Vec3::new(5.0, 0.0, 45.0), Vec3::new(40.0, 0.0, 45.0)),
            rod(4.0, Vec3::new(-5.0, 0.0, 45.0), Vec3::new(-40.0, 0.0, 45.0)),
        ])
    }

    fn closed(mesh: &Mesh) -> bool {
        let mut m = mesh.clone();
        m.weld(1e-5);
        m.health().closed()
    }

    fn cut(mesh: &Mesh, tracer: &Tracer, rings: &mut [Ring], peg: Option<Peg>) -> LimbCut {
        assert!(tracer.free(rings).iter().all(|f| *f == Frees::Apart));
        let pegs = vec![peg; rings.len()];
        let done = cut_limbs(mesh, rings, &pegs, None).expect("cuts");
        assert!(done.parts.iter().all(closed), "every piece is closed");
        done
    }

    #[test]
    fn one_click_goes_round_the_arm_square_to_it() {
        let mesh = figure();
        let tracer = Tracer::new(&mesh);
        let ring = tracer.ring(&[Vec3::new(20.0, -4.0, 45.0)], false).unwrap();
        assert!(ring.frame.normal.x.abs() > 0.99, "{:?}", ring.frame.normal);
        assert!((ring.across() - 8.0).abs() < 0.3, "{}", ring.across());
        let done = cut(&mesh, &tracer, &mut [ring], None);
        assert_eq!(done.parts.len(), 2, "the other arm stays on");
        let arm = Solid::volume_of(&done.parts[1]);
        let want = PI * 16.0 * 20.0;
        assert!((arm / want - 1.0).abs() < 0.02, "{arm} for {want}");
        let whole = Solid::volume_of(&mesh);
        let left = whole - Solid::volume_of(&done.parts[0]) - arm;
        assert!((0.0..2.0).contains(&left), "{left} mm³ lost");
    }

    #[test]
    fn clicks_in_any_order_bend_the_cut_through_them() {
        let mesh = figure();
        let tracer = Tracer::new(&mesh);
        // Further out on top and below than at the sides.
        let on = |deg: f32, x: f32| {
            let (s, c) = deg.to_radians().sin_cos();
            Vec3::new(x, 4.0 * c, 45.0 + 4.0 * s)
        };
        let spots = [
            on(90.0, 22.0),
            on(0.0, 20.0),
            on(270.0, 22.0),
            on(180.0, 20.0),
        ];
        let ring = tracer.ring(&spots, false).unwrap();
        for p in spots {
            assert!(away(p, &ring.line) < 0.1, "{p} is off the line");
        }
        let done = cut(&mesh, &tracer, &mut [ring.clone()], None);
        assert_eq!(done.parts.len(), 2);
        let level = tracer.ring(&spots, true).unwrap();
        assert!(level.length() < ring.length());
    }

    #[test]
    fn a_limb_held_at_both_ends_needs_two_rings() {
        // A handle on the side of a block.
        let mesh = joined(&[
            box_mesh([-20.0, -10.0, 0.0], [0.0, 10.0, 60.0]),
            rod(3.0, Vec3::new(-5.0, 0.0, 15.0), Vec3::new(20.0, 0.0, 15.0)),
            rod(3.0, Vec3::new(-5.0, 0.0, 45.0), Vec3::new(20.0, 0.0, 45.0)),
            box_mesh([14.0, -4.0, 10.0], [22.0, 4.0, 50.0]),
        ]);
        let tracer = Tracer::new(&mesh);
        let ring = |z: f32| tracer.ring(&[Vec3::new(7.0, -3.0, z)], false).unwrap();
        let mut one = vec![ring(15.0)];
        assert_eq!(tracer.free(&mut one), [Frees::Joined]);
        assert!(matches!(
            cut_limbs(&mesh, &one, &[None], None),
            Err(CsgError::Joined)
        ));
        let mut two = vec![ring(15.0), ring(45.0)];
        let done = cut(&mesh, &tracer, &mut two, None);
        assert_eq!(done.parts.len(), 2);
    }

    #[test]
    fn a_peg_sized_for_the_limb_joins_the_pieces() {
        let mesh = figure();
        let tracer = Tracer::new(&mesh);
        for kind in [
            ConnectorKind::Plug,
            ConnectorKind::Dowel,
            ConnectorKind::Magnet,
        ] {
            let ring = tracer.ring(&[Vec3::new(20.0, -4.0, 45.0)], false).unwrap();
            let usual = Connectors {
                kind,
                shape: ConnectorShape::DShape,
                ..Connectors::default()
            };
            let seat = ring.seat(None).unwrap();
            let peg = tracer
                .peg(&ring, &usual, &seat, [None; 2], Quat::from_rotation_z(0.5))
                .unwrap();
            assert!(!peg.preview().indices.is_empty());
            let done = cut(&mesh, &tracer, &mut [ring], Some(peg));
            assert_eq!((done.made, done.wanted), (1, 1), "{kind:?}");
            let (_, hi) = done.parts[0].bounds().unwrap();
            assert_eq!(hi[0] > 20.5, kind == ConnectorKind::Plug, "peg on the body");
        }
    }

    #[test]
    fn a_peg_can_be_moved_turned_and_sized() {
        let tracer = Tracer::new(&rod(10.0, Vec3::ZERO, Vec3::new(60.0, 0.0, 0.0)));
        let ring = tracer.ring(&[Vec3::new(30.0, -10.0, 0.0)], false).unwrap();
        let seat = ring.seat(Some(Vec3::new(30.0, 4.0, 0.0))).unwrap();
        assert!(seat.at.distance(Vec3::new(30.0, 4.0, 0.0)) < 0.1);
        let usual = Connectors {
            kind: ConnectorKind::Plug,
            shape: ConnectorShape::Square,
            ..Connectors::default()
        };
        // Wider than the wall allows, it stops short of it.
        let big = [Some(50.0), Some(9.0)];
        let c = tracer
            .peg(&ring, &usual, &seat, big, Quat::IDENTITY)
            .unwrap();
        assert!(c.connectors.size_mm < 2.0 * seat.room);
        let c = ring.fitted(&usual, &seat, Some(4.0), None).unwrap();
        assert_eq!(c.size_mm, 4.0);
        let size = |deg: f32| {
            let turn = Quat::from_rotation_z(deg.to_radians());
            let peg = Peg {
                connectors: c,
                frame: Peg::stance(&ring, seat.at, turn).unwrap(),
            };
            let (lo, hi) = peg.preview().bounds().unwrap();
            assert!(
                ((lo[1] + hi[1]) * 0.5 - 4.0).abs() < 0.1,
                "stands where put"
            );
            hi[1] - lo[1]
        };
        // A square on its corner is wider.
        assert!((size(45.0) / size(0.0) - 2f32.sqrt()).abs() < 0.02);
    }

    #[test]
    fn a_peg_shown_in_a_tapering_limb_is_the_one_made() {
        // A cone: less room the further the socket goes.
        let n = 48;
        let mut mesh = Mesh::default();
        for k in 0..n {
            let p = Vec2::from_angle(k as f32 * PI * 2.0 / n as f32) * 8.0;
            mesh.vertices.push([p.x, p.y, 0.0]);
        }
        mesh.vertices.extend([[0.0; 3], [0.0, 0.0, 24.0]]);
        for k in 0..n {
            let j = (k + 1) % n;
            mesh.indices.extend([n, j, k, n + 1, k, j]);
        }
        let tracer = Tracer::new(&mesh);
        for kind in [
            ConnectorKind::Plug,
            ConnectorKind::Dowel,
            ConnectorKind::Magnet,
        ] {
            let nodes: Vec<Vec3> = (0..8)
                .map(|k| (Vec2::from_angle(k as f32 * PI / 4.0) * 4.0).extend(12.0))
                .collect();
            let mut rings = [tracer.ring(&nodes, false).unwrap()];
            tracer.free(&mut rings);
            let usual = Connectors {
                kind,
                ..Connectors::default()
            };
            let seat = rings[0].seat(None).unwrap();
            let want = [Some(6.0), Some(20.0)];
            let peg = tracer
                .peg(&rings[0], &usual, &seat, want, Quat::IDENTITY)
                .unwrap();
            let done = cut(&mesh, &tracer, &mut rings, Some(peg));
            assert_eq!(done.made, 1, "{kind:?}");
        }
    }

    #[test]
    fn a_tapering_limb_is_cut_square_across() {
        let n = 64;
        let mut mesh = Mesh::default();
        for (r, x) in [(8.0, 0.0), (3.0, 20.0)] {
            for k in 0..n {
                let p = Vec2::from_angle(k as f32 * PI * 2.0 / n as f32) * r;
                mesh.vertices.push([x, p.x, p.y]);
            }
        }
        mesh.vertices.extend([[0.0; 3], [20.0, 0.0, 0.0]]);
        for k in 0..n {
            let j = (k + 1) % n;
            mesh.indices.extend([2 * n, j, k, 2 * n + 1, n + k, n + j]);
            mesh.indices.extend([k, j, n + j, k, n + j, n + k]);
        }
        let tracer = Tracer::new(&mesh);
        let ring = tracer.ring(&[Vec3::new(10.0, -5.5, 0.0)], false).unwrap();
        assert!(ring.frame.normal.x.abs() > 0.998, "{:?}", ring.frame.normal);
    }

    #[test]
    fn a_limb_wraps_into_nodes_that_make_the_same_cut() {
        let tracer = Tracer::new(&figure());
        let click = Vec3::new(20.0, -4.0, 45.0);
        let ring = tracer.ring(&[click], false).unwrap();
        let mut nodes = ring.nodes(8, click);
        assert_eq!(nodes.len(), 8);
        assert!(nodes[0].distance(click) < 0.3);
        let again = tracer.ring(&nodes, false).unwrap();
        assert!((again.length() - ring.length()).abs() < 0.05);
        // One moved along the arm takes the cut with it, the far side not.
        nodes[0].x += 2.0;
        let moved = tracer.ring(&nodes, false).unwrap();
        assert!(away(nodes[0], &moved.line) < 0.1);
        assert!(away(nodes[4], &moved.line) < 0.1);
        nodes.remove(3);
        assert!(tracer.ring(&nodes, false).is_ok());
    }

    #[test]
    fn a_hollow_arm_keeps_its_walls() {
        let solid = rod(6.0, Vec3::ZERO, Vec3::new(50.0, 0.0, 0.0));
        let core = rod(4.0, Vec3::new(3.0, 0.0, 0.0), Vec3::new(47.0, 0.0, 0.0));
        let mesh = boolean(&solid, &core, BooleanOp::Difference, None).unwrap();
        let tracer = Tracer::new(&mesh);
        let ring = tracer.ring(&[Vec3::new(20.0, -6.0, 0.0)], false).unwrap();
        let done = cut(&mesh, &tracer, &mut [ring], None);
        assert_eq!(done.parts.len(), 2);
        let both: f32 = done.parts.iter().map(Solid::volume_of).sum();
        assert!((both / Solid::volume_of(&mesh) - 1.0).abs() < 0.01);
    }

    #[test]
    fn a_surface_with_a_hole_has_no_way_round() {
        let mut mesh = rod(6.0, Vec3::ZERO, Vec3::new(50.0, 0.0, 0.0));
        // Take the wall away along one side.
        let keep: Vec<u32> = mesh
            .indices
            .chunks_exact(3)
            .filter(|t| {
                !t.iter().all(|&i| {
                    let v = mesh.vertices[i as usize];
                    v[2] > 4.0
                })
            })
            .flatten()
            .copied()
            .collect();
        assert!(keep.len() < mesh.indices.len());
        mesh.indices = keep;
        let tracer = Tracer::new(&mesh);
        assert!(tracer.ring(&[Vec3::new(20.0, 0.0, -6.0)], false).is_err());
    }

    #[test]
    fn a_leaning_peg_still_joins_the_pieces() {
        let mesh = rod(10.0, Vec3::ZERO, Vec3::new(60.0, 0.0, 0.0));
        let tracer = Tracer::new(&mesh);
        for (kind, shape) in [
            (ConnectorKind::Plug, ConnectorShape::Square),
            (ConnectorKind::Dowel, ConnectorShape::DShape),
            (ConnectorKind::Plug, ConnectorShape::Sphere),
            (ConnectorKind::Dowel, ConnectorShape::Sphere),
        ] {
            for flip in [false, true] {
                let mut rings = [tracer.ring(&[Vec3::new(25.0, -10.0, 0.0)], false).unwrap()];
                tracer.free(&mut rings);
                let usual = Connectors {
                    kind,
                    shape,
                    flip,
                    ..Connectors::default()
                };
                let ring = &rings[0];
                let seat = ring.seat(None).unwrap();
                let turn = Quat::from_rotation_x(25f32.to_radians());
                let size = [Some(5.0), Some(6.0)];
                let peg = tracer.peg(ring, &usual, &seat, size, turn).unwrap();
                assert!(ring.height(ring.crossing(peg.middle(), peg.frame.normal).unwrap()) < 0.01);
                let far = Quat::from_rotation_x(80f32.to_radians());
                assert!(Peg::stance(ring, seat.at, far).is_none());
                let (long, wide) = (peg.reach(), peg.connectors.size_mm);
                let done = cut(&mesh, &tracer, &mut rings, Some(peg));
                assert_eq!((done.parts.len(), done.made), (2, 1), "{kind:?} {shape:?}");
                if (kind, shape) == (ConnectorKind::Dowel, ConnectorShape::Sphere) {
                    let ball = PI / 6.0 * wide.powi(3);
                    let got = Solid::volume_of(&done.pins[0]);
                    assert!((got / ball - 1.0).abs() < 0.05, "{got} for {ball}");
                    assert!((long - wide * 0.5).abs() < 1e-3);
                }
            }
        }
    }
}
