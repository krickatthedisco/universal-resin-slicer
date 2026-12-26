//! Cutting a limb off: a cut that goes round one part of a model and
//! leaves everything else alone.
//!
//! The cut is a closed line on the surface, through the places put there
//! and along the creases between them. The surface comes apart along that
//! line, and one smooth sheet across it closes both pieces, so their faces
//! match. Where the limb is hollow the sheet is taken away as a cut too
//! thin to print instead.

mod find;
mod path;
mod sheet;

use super::connect::{Fitted, Seam, fit};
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
use sheet::Sheet;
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
    /// Too few places to go round.
    Few,
    /// The line crosses itself, or turns too far for one face to close it.
    Tangled,
}

/// A face the cut goes through: which of its corners are on the limb's
/// side, and the edges the line comes in and goes out by.
#[derive(Clone, Copy, Debug)]
struct Crossed {
    face: u32,
    ahead: [bool; 3],
    from: u8,
    to: u8,
}

/// A cut round a limb.
#[derive(Clone, Debug)]
pub struct Ring {
    /// The plane the cut lies along. Its normal points to the limb once
    /// [`Tracer::free`] has found which side that is.
    pub frame: Frame,
    sheet: Sheet,
    /// The way round, on the surface: where it leaves each face crossed.
    pub line: Vec<Vec3>,
    crossed: Vec<Crossed>,
    /// The outline of the cut on its plane, hollows included.
    outline: Vec<[Vec2; 2]>,
    hollow: bool,
}

impl Ring {
    fn height(&self, p: Vec3) -> f32 {
        let q = self.frame.to_plane(p);
        q.z - self.sheet.at(q.truncate())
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
        self.sheet.turn_over(over);
        for c in &mut self.crossed {
            c.ahead = c.ahead.map(|a| !a);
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
        self.frame.to_world(p.extend(self.sheet.at(p)))
    }

    /// The cut itself, a little wider than the limb: to show.
    pub fn face(&self) -> Mesh {
        let mut out = Mesh::default();
        for (p, z) in self.sheet.points.iter().zip(&self.sheet.z) {
            out.vertices
                .push(self.frame.to_world(p.extend(*z)).to_array());
        }
        for t in &self.sheet.tris {
            out.indices.extend(t);
        }
        // A lip past the skin, so the cut shows all the way round.
        let n = self.sheet.rim;
        let turn: f32 = (0..n)
            .map(|i| self.sheet.points[i].perp_dot(self.sheet.points[(i + 1) % n]))
            .sum::<f32>()
            .signum();
        let wide = self.across() * 0.07;
        let step = (n / 160).max(1);
        let lip: Vec<Vec3> = (0..n)
            .map(|i| {
                let p = &self.sheet.points;
                let along = (p[(i + step) % n] - p[(i + n - step) % n]).normalize_or_zero();
                let out = -along.perp() * turn;
                self.frame
                    .to_world((p[i] + out * wide).extend(self.sheet.z[i]))
            })
            .collect();
        let base = out.vertices.len() as u32;
        out.vertices.extend(lip.iter().map(|p| p.to_array()));
        for i in 0..n as u32 {
            let j = (i + 1) % n as u32;
            out.indices.extend([i, base + i, base + j, i, base + j, j]);
        }
        out
    }

    /// Whether the cut goes through a hollow inside the limb.
    fn hollow(&self) -> bool {
        self.hollow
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
        let n = if self.sheet.flat() { 1 } else { 160 };
        let half = KERF_MM * 0.5;
        let mut plate = Mesh::default();
        let (mut low, mut high) = (f32::MAX, f32::MIN);
        for side in [half, -half] {
            for j in 0..=n {
                for i in 0..=n {
                    let p = lo + (hi - lo) * Vec2::new(i as f32, j as f32) / n as f32;
                    let z = self.sheet.at(p) + side;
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
    /// Two cuts cross each other.
    Crossing,
}

/// The surface parted along some cuts.
struct Parting {
    /// The part each face is in, but for those a cut goes through.
    part: Vec<u32>,
    /// The parts ahead of and behind each cut.
    sides: Vec<[u32; 2]>,
    areas: Vec<f32>,
}

/// A model made ready to have cuts drawn round its limbs.
pub struct Tracer {
    corners: Vec<Vec3>,
    faces: Vec<[u32; 3]>,
    /// The face over each edge, from corner k to the next.
    over: Vec<[u32; 3]>,
    /// A face at each corner.
    home: Vec<u32>,
    /// Each corner's neighbours, one after another, and where they start.
    links: Vec<u32>,
    starts: Vec<u32>,
    normals: Vec<Vec3>,
    /// Above nothing in a crease, below it on a ridge.
    crease: Vec<f32>,
    bvh: Bvh,
    size: f32,
}

impl Tracer {
    /// Makes a model ready to trace on. A detailed one takes seconds; `None`
    /// when stopped before that.
    pub fn new(mesh: &Mesh, cancel: Option<&CancelToken>) -> Option<Tracer> {
        let going = || (!cancel.is_some_and(CancelToken::is_cancelled)).then_some(());
        let mut mesh = mesh.clone();
        mesh.weld(1e-4);
        going()?;
        let size = mesh.bounds().map_or(1.0, |(lo, hi)| {
            Vec3::from_array(hi).distance(Vec3::from_array(lo))
        });
        // Long faces are split, so a bent cut crosses them on its curve.
        split_long(&mut mesh, size / 120.0);
        going()?;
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
        let corners: Vec<Vec3> = mesh.vertices.iter().map(|v| Vec3::from_array(*v)).collect();
        let mut over = vec![[NONE; 3]; faces.len()];
        let mut starts = vec![0u32; corners.len() + 1];
        let runs = || edges.chunk_by(|a, b| (a.0, a.1) == (b.0, b.1));
        for run in runs() {
            starts[run[0].0 as usize + 1] += 1;
            starts[run[0].1 as usize + 1] += 1;
        }
        for i in 1..starts.len() {
            starts[i] += starts[i - 1];
        }
        let mut fill = starts.clone();
        let mut links = vec![0u32; starts[corners.len()] as usize];
        for run in runs() {
            for (a, b) in [(run[0].0, run[0].1), (run[0].1, run[0].0)] {
                links[fill[a as usize] as usize] = b;
                fill[a as usize] += 1;
            }
        }
        let mut home = vec![0u32; corners.len()];
        for (f, t) in faces.iter().enumerate() {
            for v in t {
                home[*v as usize] = f as u32;
            }
        }
        let mut normals = vec![Vec3::ZERO; corners.len()];
        for t in &faces {
            let [a, b, c] = t.map(|v| corners[v as usize]);
            let n = (b - a).cross(c - a);
            for v in t {
                normals[*v as usize] += n;
            }
        }
        for n in &mut normals {
            *n = n.normalize_or(Vec3::Z);
        }
        for run in edges.chunk_by(|a, b| (a.0, a.1) == (b.0, b.1)) {
            // Where four faces meet on an edge they go in pairs.
            for pair in run.chunks_exact(2) {
                over[pair[0].2 as usize][pair[0].3 as usize] = pair[1].2;
                over[pair[1].2 as usize][pair[1].3 as usize] = pair[0].2;
            }
        }
        going()?;
        let bvh = Bvh::build(&mesh.vertices, &mesh.indices);
        going()?;
        let mut tracer = Tracer {
            corners,
            faces,
            over,
            home,
            links,
            starts,
            normals,
            crease: Vec::new(),
            bvh,
            size,
        };
        tracer.find_creases();
        Some(tracer)
    }

    /// The way round the surface where `f`, a height for each corner, is
    /// nothing, from a face near `from`, unless it is longer than `most`.
    fn walk(
        &self,
        mut f: impl FnMut(u32) -> f32,
        from: u32,
        most: f32,
    ) -> Option<(Vec<Vec3>, Vec<Crossed>)> {
        let mut ends = |t: u32| self.faces[t as usize].map(&mut f);
        let crosses = |h: [f32; 3], k: usize| (h[k] > 0.0) != (h[(k + 1) % 3] > 0.0);
        // The face itself, or the nearest one the cut does cross.
        let mut start = None;
        let mut queue = std::collections::VecDeque::from([from]);
        let mut seen = std::collections::HashSet::from([from]);
        while let Some(t) = queue.pop_front() {
            let h = ends(t);
            if (0..3).any(|k| crosses(h, k)) {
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
        let (mut line, mut crossed) = (Vec::new(), Vec::<Crossed>::new());
        let mut length = 0.0;
        let h = ends(start);
        let mut t = start;
        let mut from = (0..3).find(|&k| crosses(h, k))?;
        loop {
            let h = ends(t);
            let k = (0..3).find(|&k| k != from && crosses(h, k))?;
            let face = self.faces[t as usize];
            let (a, b) = (face[k], face[(k + 1) % 3]);
            let [p, q] = [a, b].map(|v| self.corners[v as usize]);
            // Clear of the corners, so no two places on it fall together.
            let share = (h[k] / (h[k] - h[(k + 1) % 3])).clamp(0.06, 0.94);
            let p = p.lerp(q, share);
            if let Some(last) = line.last() {
                length += p.distance(*last);
            }
            line.push(p);
            crossed.push(Crossed {
                face: t,
                ahead: h.map(|h| h > 0.0),
                from: from as u8,
                to: k as u8,
            });
            let next = self.over[t as usize][k];
            if next == NONE || length > most || line.len() > self.faces.len() {
                return None;
            }
            let there = self.faces[next as usize];
            from = (0..3).find(|&k| {
                let (c, d) = (there[k], there[(k + 1) % 3]);
                (c, d) == (b, a) || (c, d) == (a, b)
            })?;
            t = next;
            if t == start {
                return (line.len() >= 3).then_some((line, crossed));
            }
        }
    }

    /// The cut along a closed line that lies on the surface.
    fn follow(&self, line: &[Vec3]) -> Result<Ring, RingError> {
        let n = line.len();
        if n < 3 {
            return Err(RingError::Few);
        }
        let hits: Vec<(u32, Vec3)> = line
            .iter()
            .map(|p| {
                let (_, _, face, _) = self.bvh.closest_point(*p, self.size)?;
                let up: Vec3 = self.faces[face as usize]
                    .iter()
                    .map(|&v| self.normals[v as usize])
                    .sum();
                Some((face, up.normalize_or(Vec3::Z)))
            })
            .collect::<Option<_>>()
            .ok_or(RingError::Open)?;
        let long = closed_length(line);
        // How far a corner is to the left of the line, going by the part of
        // the line it is near to: another part may pass close by on the far
        // side of a thin wall.
        let reach = n / 7 + 6;
        for from in [0, n / 3, 2 * n / 3] {
            let mut near = from;
            let mut known: HashMap<u32, f32, path::Quick> = HashMap::default();
            let f = |v: u32| {
                if let Some(h) = known.get(&v) {
                    return *h;
                }
                let p = self.corners[v as usize];
                let mut best = (f32::MAX, 0, 0.0);
                for o in 0..(2 * reach + 1).min(n) {
                    let i = (near + n + o - reach.min(n / 2)) % n;
                    let (a, b) = (line[i], line[(i + 1) % n]);
                    let ab = b - a;
                    let t = ((p - a).dot(ab) / ab.length_squared().max(1e-12)).clamp(0.0, 1.0);
                    let d = (a + ab * t).distance_squared(p);
                    if d < best.0 {
                        best = (d, i, t);
                    }
                }
                let (_, i, t) = best;
                near = i;
                let j = (i + 1) % n;
                let ahead = |i: usize| (line[(i + 1) % n] - line[i]).normalize_or_zero();
                let along = if t <= 0.0 {
                    ahead(i) + ahead((i + n - 1) % n)
                } else if t >= 1.0 {
                    ahead(i) + ahead(j)
                } else {
                    ahead(i)
                };
                let up = hits[i].1.lerp(hits[j].1, t);
                let h = (p - line[i].lerp(line[j], t)).dot(up.cross(along).normalize_or_zero());
                // A line along a row of corners goes just to one side of all.
                let h = h + self.size * 2e-5;
                known.insert(v, h);
                h
            };
            let Some((round, crossed)) = self.walk(f, hits[from].0, long * 3.0) else {
                continue;
            };
            // All of the line, not a loop off part of it.
            let gap = (long / PI * 0.12).max(self.size * 0.004);
            let kept = line
                .iter()
                .step_by((n / 24).max(1))
                .filter(|p| away(**p, &round) < gap)
                .count();
            if kept * 10 >= line.iter().step_by((n / 24).max(1)).count() * 9 {
                return self.ring_of(round, crossed, newell(line));
            }
        }
        Err(RingError::Open)
    }

    /// The cut along a walk round, its limb's side the way `ahead` points.
    fn ring_of(
        &self,
        line: Vec<Vec3>,
        crossed: Vec<Crossed>,
        ahead: Vec3,
    ) -> Result<Ring, RingError> {
        let middle = line.iter().sum::<Vec3>() / line.len() as f32;
        let mut normal = newell(&line).try_normalize().ok_or(RingError::Tangled)?;
        if normal.dot(ahead) < 0.0 {
            normal = -normal;
        }
        // The way it is looked at along that leaves the line clear of
        // itself: square to it, or a little off.
        let (u, v) = normal.any_orthonormal_pair();
        let tilts = std::iter::once(Vec2::ZERO).chain(
            (0..16).map(|k| Vec2::from_angle(k as f32 * PI / 4.0) * if k < 8 { 0.35 } else { 0.8 }),
        );
        for t in tilts {
            let frame = Frame::new(middle, normal + u * t.x + v * t.y);
            let flat: Vec<Vec3> = line.iter().map(|p| frame.to_plane(*p)).collect();
            if let Some(sheet) = Sheet::across(&flat) {
                let mut ring = Ring {
                    frame,
                    sheet,
                    line,
                    crossed,
                    outline: Vec::new(),
                    hollow: false,
                };
                ring.outline = self.outline(&ring);
                ring.hollow = ring.outline.len() > ring.sheet.rim && self.enclosed(&ring);
                return Ok(ring);
            }
        }
        Err(RingError::Tangled)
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

    /// The narrowest flat way round at `p`: the way its plane faces, a face
    /// on it and how long it is.
    fn plane_at(&self, p: Vec3) -> Option<(Vec3, u32, f32)> {
        let (from, up) = self.at(p)?;
        let round = |n: Vec3, most: f32| {
            let f = |v: u32| (self.corners[v as usize] - p).dot(n);
            self.walk(f, from, most)
                .map(|(line, _)| closed_length(&line))
        };
        let normal = self.square_to_limb(p, up, self.narrowest(up, round)?);
        Some((normal, from, round(normal, f32::MAX)?))
    }

    /// The flat cut with the narrowest way round at `p`.
    fn plane_ring(&self, p: Vec3) -> Result<Ring, RingError> {
        let (normal, from, _) = self.plane_at(p).ok_or(RingError::Open)?;
        self.on_plane(p, normal, from)
    }

    fn on_plane(&self, p: Vec3, normal: Vec3, from: u32) -> Result<Ring, RingError> {
        let (line, crossed) = self
            .walk(
                |v| (self.corners[v as usize] - p).dot(normal),
                from,
                f32::MAX,
            )
            .ok_or(RingError::Open)?;
        self.ring_of(line, crossed, normal)
    }

    /// The flat cut nearest to `nodes`.
    pub fn flat(&self, nodes: &[Vec3]) -> Result<Ring, RingError> {
        let first = *nodes.first().ok_or(RingError::Few)?;
        if nodes.len() < 3 {
            return self.plane_ring(first);
        }
        let middle = nodes.iter().sum::<Vec3>() / nodes.len() as f32;
        let (from, _) = self.at(first).ok_or(RingError::Open)?;
        let normal = flattest(nodes);
        self.on_plane(middle, normal, from)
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
            let (line, _) = self.walk(|v| (self.corners[v as usize] - p).dot(n), from, f32::MAX)?;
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

    /// Whether some of the cut lies in a space shut in by the model: a
    /// hollow, not the open air beside a fold.
    fn enclosed(&self, ring: &Ring) -> bool {
        let inner = &ring.sheet.points[ring.sheet.rim..];
        let empty: Vec<Vec3> = inner
            .par_iter()
            .map(|p| ring.lift(*p))
            .filter(|p| !self.bvh.mostly_inside(*p))
            .collect();
        let shut = empty
            .iter()
            .filter(|p| {
                (0..14).all(|k| {
                    // All round, evenly.
                    let z = 1.0 - (2 * k + 1) as f32 / 14.0;
                    let a = k as f32 * 2.399_963;
                    let r = (1.0 - z * z).sqrt();
                    let way = Vec3::new(r * a.cos(), r * a.sin(), z);
                    self.bvh.ray_any(**p, way, self.size * 2.0)
                })
            })
            .count();
        shut * 33 > inner.len()
    }

    /// The cut's outline on its plane: the way round, and round any hollow
    /// inside it.
    fn outline(&self, ring: &Ring) -> Vec<[Vec2; 2]> {
        let line = &ring.sheet.points[..ring.sheet.rim];
        let n = line.len();
        let mut out: Vec<[Vec2; 2]> = (0..n).map(|i| [line[i], line[(i + 1) % n]]).collect();
        let (mut lo, mut hi) = (Vec2::splat(f32::MAX), Vec2::splat(f32::MIN));
        for p in line {
            lo = lo.min(*p);
            hi = hi.max(*p);
        }
        let (low, high) = ring
            .sheet
            .z
            .iter()
            .fold((f32::MAX, f32::MIN), |(l, h), z| (l.min(*z), h.max(*z)));
        let clear = ring.across() * 0.04;
        let within: Vec<[Vec2; 2]> = self
            .faces
            .par_iter()
            .filter_map(|face| {
                let q = face.map(|c| ring.frame.to_plane(self.corners[c as usize]));
                let all = |f: &dyn Fn(&Vec3) -> bool| q.iter().all(f);
                if all(&|p| p.x < lo.x)
                    || all(&|p| p.y < lo.y)
                    || all(&|p| p.x > hi.x)
                    || all(&|p| p.y > hi.y)
                    || all(&|p| p.z < low)
                    || all(&|p| p.z > high)
                {
                    return None;
                }
                // Only where it comes inside the line.
                if q.iter().all(|p| ring.sheet.on(p.truncate()).is_none()) {
                    return None;
                }
                let h = q.map(|p| p.z - ring.sheet.at(p.truncate()));
                let mut ends = (0..3).filter_map(|k| {
                    let j = (k + 1) % 3;
                    ((h[k] > 0.0) != (h[j] > 0.0))
                        .then(|| q[k].lerp(q[j], h[k] / (h[k] - h[j])).truncate())
                });
                let pair = [ends.next()?, ends.next()?];
                let mid = (pair[0] + pair[1]) * 0.5;
                (inside(mid, &out) && distance_to_edge(mid, &out) > clear).then_some(pair)
            })
            .collect();
        // A fold of the skin that just pokes through is not a hollow.
        let long: f32 = within.iter().map(|[a, b]| a.distance(*b)).sum();
        if long > ring.across() * 0.5 {
            out.extend(within);
        }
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

    /// The parts the surface falls into along `rings`. None when two of
    /// them cross.
    fn part(&self, rings: &[Ring]) -> Option<Parting> {
        let mut part = vec![NONE; self.faces.len()];
        for ring in rings {
            for c in &ring.crossed {
                if std::mem::replace(&mut part[c.face as usize], NONE - 1) != NONE {
                    return None;
                }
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
                area += (b - a).cross(c - a).length() * 0.5;
                for n in self.over[t as usize] {
                    if n != NONE && part[n as usize] == NONE {
                        part[n as usize] = id;
                        stack.push(n);
                    }
                }
            }
            areas.push(area);
        }
        // Each side of a cut is one, all the way round.
        let base = areas.len();
        let mut root: Vec<u32> = (0..(base + rings.len() * 2) as u32).collect();
        fn top(root: &mut [u32], mut i: u32) -> u32 {
            while root[i as usize] != i {
                root[i as usize] = root[root[i as usize] as usize];
                i = root[i as usize];
            }
            i
        }
        for (r, ring) in rings.iter().enumerate() {
            for c in &ring.crossed {
                let Some(k) = (0..3u8).find(|k| *k != c.from && *k != c.to) else {
                    continue;
                };
                let next = self.over[c.face as usize][k as usize];
                if next != NONE && part[next as usize] < NONE - 1 {
                    let side = (base + r * 2) as u32 + u32::from(!c.ahead[k as usize]);
                    let a = top(&mut root, side);
                    let b = top(&mut root, part[next as usize]);
                    root[a as usize] = b;
                }
            }
        }
        areas.resize(root.len(), 0.0);
        for i in 0..base as u32 {
            let t = top(&mut root, i);
            if t != i {
                areas[t as usize] += areas[i as usize];
            }
        }
        for i in 0..root.len() as u32 {
            root[i as usize] = top(&mut root, i);
        }
        for p in &mut part {
            if *p < NONE - 1 {
                *p = root[*p as usize];
            }
        }
        let sides = (0..rings.len())
            .map(|r| [root[base + r * 2], root[base + r * 2 + 1]])
            .collect();
        Some(Parting { part, sides, areas })
    }

    /// Whether each ring frees a piece, with all of them cut. Turns each
    /// so its normal points to the smaller side, the limb.
    pub fn free(&self, rings: &mut [Ring]) -> Vec<Frees> {
        let Some(parting) = self.part(rings) else {
            return vec![Frees::Crossing; rings.len()];
        };
        rings
            .iter_mut()
            .zip(&parting.sides)
            .map(|(ring, [ahead, behind])| {
                if ahead == behind {
                    return Frees::Joined;
                }
                if parting.areas[*ahead as usize] > parting.areas[*behind as usize] {
                    ring.turn_over();
                }
                Frees::Apart
            })
            .collect()
    }

    /// The pieces the surface falls into along `rings`, each closed by the
    /// cut's face, and the pieces ahead of and behind each.
    fn come_apart(
        &self,
        rings: &[Ring],
        cancel: Option<&CancelToken>,
    ) -> Result<(Vec<Mesh>, Vec<[usize; 2]>), CsgError> {
        let parting = self.part(rings).ok_or(CsgError::Crossing)?;
        let mut names: HashMap<u32, usize> = HashMap::new();
        let mut pieces: Vec<(Mesh, HashMap<u32, u32, path::Quick>)> = Vec::new();
        let mut name = |id: u32, pieces: &mut Vec<_>| {
            *names.entry(id).or_insert_with(|| {
                pieces.push((Mesh::default(), HashMap::default()));
                pieces.len() - 1
            })
        };
        let corner = |piece: &mut (Mesh, HashMap<u32, u32, path::Quick>), v: u32| {
            *piece.1.entry(v).or_insert_with(|| {
                piece.0.vertices.push(self.corners[v as usize].to_array());
                piece.0.vertices.len() as u32 - 1
            })
        };
        let mut sides = Vec::with_capacity(rings.len());
        for (ring, [ahead, behind]) in rings.iter().zip(&parting.sides) {
            if cancel.is_some_and(CancelToken::is_cancelled) {
                return Err(CsgError::Cancelled);
            }
            if ahead == behind {
                return Err(CsgError::Joined);
            }
            let ids = [name(*ahead, &mut pieces), name(*behind, &mut pieces)];
            sides.push(ids);
            // The cut's face, seen from each side.
            let mut bases = [0u32; 2];
            for (side, id) in ids.into_iter().enumerate() {
                let mesh = &mut pieces[id].0;
                let base = mesh.vertices.len() as u32;
                bases[side] = base;
                mesh.vertices.extend(ring.line.iter().map(|p| p.to_array()));
                let inner = ring.sheet.points.iter().zip(&ring.sheet.z);
                mesh.vertices.extend(
                    inner
                        .skip(ring.sheet.rim)
                        .map(|(p, z)| ring.frame.to_world(p.extend(*z)).to_array()),
                );
                for &[a, b, c] in &ring.sheet.tris {
                    let t = if side == 0 { [a, c, b] } else { [a, b, c] };
                    mesh.indices.extend(t.map(|i| base + i));
                }
            }
            // The faces it goes through, in two or three each.
            let n = ring.crossed.len();
            for (i, c) in ring.crossed.iter().enumerate() {
                let face = self.faces[c.face as usize];
                let (into, out) = (((i + n - 1) % n) as u32, i as u32);
                let on = |edge: usize| {
                    if edge == c.from as usize { into } else { out }
                };
                // The corner by itself, between the two edges crossed.
                let Some(k) = (0..3usize).find(|&k| {
                    let around = [k, (k + 2) % 3];
                    around.contains(&(c.from as usize)) && around.contains(&(c.to as usize))
                }) else {
                    continue;
                };
                let (next, last) = (on(k), on((k + 2) % 3));
                let side = usize::from(!c.ahead[k]);
                let (one, two) = (ids[side], ids[1 - side]);
                let a = corner(&mut pieces[one], face[k]);
                pieces[one]
                    .0
                    .indices
                    .extend([a, bases[side] + next, bases[side] + last]);
                let p = corner(&mut pieces[two], face[(k + 1) % 3]);
                let q = corner(&mut pieces[two], face[(k + 2) % 3]);
                let (x, y) = (bases[1 - side] + next, bases[1 - side] + last);
                pieces[two].0.indices.extend([x, p, q, x, q, y]);
            }
        }
        // Everything no cut goes through, and loose parts with the piece
        // they are nearest to.
        let mut loose: HashMap<u32, Vec<u32>> = HashMap::new();
        for (f, &id) in parting.part.iter().enumerate() {
            if id >= NONE - 1 {
                continue;
            }
            if parting.sides.iter().flatten().any(|s| *s == id) {
                let piece = &mut pieces[name(id, &mut Vec::new())];
                let t = self.faces[f].map(|v| corner(piece, v));
                piece.0.indices.extend(t);
            } else {
                loose.entry(id).or_default().push(f as u32);
            }
        }
        if !loose.is_empty() {
            let trees: Vec<Bvh> = pieces
                .iter()
                .map(|(m, _)| Bvh::build(&m.vertices, &m.indices))
                .collect();
            for faces in loose.values() {
                let p = self.corners[self.faces[faces[0] as usize][0] as usize];
                let near = (0..trees.len())
                    .filter_map(|k| Some((k, trees[k].closest_point(p, self.size)?.0)))
                    .min_by(|a, b| a.1.total_cmp(&b.1));
                let Some((k, _)) = near else {
                    continue;
                };
                for &f in faces {
                    let t = self.faces[f as usize].map(|v| corner(&mut pieces[k], v));
                    pieces[k].0.indices.extend(t);
                }
            }
        }
        Ok((pieces.into_iter().map(|p| p.0).collect(), sides))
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

/// The way the area inside a closed line looks, going round it to the left.
fn newell(line: &[Vec3]) -> Vec3 {
    let middle = line.iter().sum::<Vec3>() / line.len() as f32;
    (0..line.len())
        .map(|i| (line[i] - middle).cross(line[(i + 1) % line.len()] - middle))
        .sum()
}

/// The normal of the plane nearest to some places.
fn flattest(p: &[Vec3]) -> Vec3 {
    let middle = p.iter().sum::<Vec3>() / p.len() as f32;
    let mut spread = Mat3::ZERO;
    for q in p {
        let d = *q - middle;
        spread += Mat3::from_cols(d * d.x, d * d.y, d * d.z);
    }
    // The way they spread least is the way they spread most turned round.
    let total = spread.x_axis.x + spread.y_axis.y + spread.z_axis.z;
    let rest = Mat3::from_diagonal(Vec3::splat(total.max(1e-9))) - spread;
    let mut n = Vec3::new(0.31, 0.57, 0.76);
    for _ in 0..200 {
        n = (rest * n).normalize_or(n);
    }
    n
}

/// Faces split at the middles of some of their edges, still joined up.
fn split_edges(faces: &[[u32; 3]], mids: &HashMap<(u32, u32), u32>) -> Vec<[u32; 3]> {
    let mut out = Vec::with_capacity(faces.len() * 2);
    for t in faces {
        let m = [0, 1, 2].map(|k| {
            let (a, b) = (t[k], t[(k + 1) % 3]);
            mids.get(&(a.min(b), a.max(b))).copied()
        });
        match m.iter().flatten().count() {
            0 => out.push(*t),
            3 => {
                let [x, y, z] = m.map(|m| m.unwrap_or(0));
                out.extend([[t[0], x, z], [x, t[1], y], [z, y, t[2]], [x, y, z]]);
            }
            1 => {
                let k = m.iter().position(Option::is_some).unwrap_or(0);
                let x = m[k].unwrap_or(0);
                let [a, b, c] = [t[k], t[(k + 1) % 3], t[(k + 2) % 3]];
                out.extend([[a, x, c], [x, b, c]]);
            }
            _ => {
                // The edge from `a` to `b` stays whole.
                let k = m.iter().position(Option::is_none).unwrap_or(0);
                let [a, b, c] = [t[k], t[(k + 1) % 3], t[(k + 2) % 3]];
                let (x, y) = (m[(k + 1) % 3].unwrap_or(0), m[(k + 2) % 3].unwrap_or(0));
                out.extend([[a, b, x], [a, x, y], [y, x, c]]);
            }
        }
    }
    out
}

/// Splits every edge longer than `most` into even pieces no longer, and the
/// faces with them, keeping the mesh joined up. A long thin face becomes a
/// strip as wide as it was: nothing is put inside it.
fn split_long(mesh: &mut Mesh, most: f32) {
    struct Splitter<'a> {
        corners: &'a mut Vec<[f32; 3]>,
        mids: HashMap<(u32, u32), u32>,
        most: f32,
        out: Vec<u32>,
    }
    impl Splitter<'_> {
        fn at(&self, v: u32) -> Vec3 {
            Vec3::from_array(self.corners[v as usize])
        }
        /// How often the edge is halved.
        fn halves(&self, a: u32, b: u32) -> u32 {
            let long = self.at(a).distance(self.at(b));
            (long / self.most).log2().ceil().clamp(0.0, 9.0) as u32
        }
        fn mid(&mut self, a: u32, b: u32) -> u32 {
            let key = (a.min(b), a.max(b));
            if let Some(&m) = self.mids.get(&key) {
                return m;
            }
            let m = self.corners.len() as u32;
            let p = self.at(key.0).lerp(self.at(key.1), 0.5);
            self.corners.push(p.to_array());
            self.mids.insert(key, m);
            m
        }
        /// The places along an edge, both ends too.
        fn along(&mut self, a: u32, b: u32, halves: u32) -> Vec<u32> {
            if halves == 0 {
                return vec![a, b];
            }
            let m = self.mid(a, b);
            let mut out = self.along(a, m, halves - 1);
            out.pop();
            out.extend(self.along(m, b, halves - 1));
            out
        }
        fn split(&mut self, t: [u32; 3], halves: [u32; 3]) {
            let [a, b, c] = t;
            let long = halves.iter().filter(|h| **h > 0).count();
            match long {
                0 => self.out.extend(t),
                // Broad: into four, each like it.
                3 => {
                    let [x, y, z] = [self.mid(a, b), self.mid(b, c), self.mid(c, a)];
                    let [h, i, j] = halves.map(|h| h - 1);
                    self.split([a, x, z], [h, i, j]);
                    self.split([x, b, y], [h, i, j]);
                    self.split([z, y, c], [h, i, j]);
                    self.split([y, z, x], [h, i, j]);
                }
                // One long side: a fan over it.
                1 => {
                    let k = halves.iter().position(|h| *h > 0).unwrap_or(0);
                    let side = self.along(t[k], t[(k + 1) % 3], halves[k]);
                    for pair in side.windows(2) {
                        self.out.extend([t[(k + 2) % 3], pair[0], pair[1]]);
                    }
                }
                // Two: a strip between them, down from where they meet.
                _ => {
                    let short = halves.iter().position(|h| *h == 0).unwrap_or(0);
                    let (l, r, top) = (t[short], t[(short + 1) % 3], t[(short + 2) % 3]);
                    let left = self.along(top, l, halves[(short + 2) % 3]);
                    let right = self.along(top, r, halves[(short + 1) % 3]);
                    self.out.extend([top, left[1], right[1]]);
                    let (mut i, mut j) = (1, 1);
                    while i + 1 < left.len() || j + 1 < right.len() {
                        let down = |v: u32, w: u32, s: &Self| s.at(v).distance_squared(s.at(w));
                        let go_left = j + 1 == right.len()
                            || (i + 1 < left.len()
                                && down(left[i + 1], right[j], self)
                                    < down(left[i], right[j + 1], self));
                        if go_left {
                            self.out.extend([left[i], left[i + 1], right[j]]);
                            i += 1;
                        } else {
                            self.out.extend([left[i], right[j + 1], right[j]]);
                            j += 1;
                        }
                    }
                }
            }
        }
    }
    let faces = std::mem::take(&mut mesh.indices);
    let mut splitter = Splitter {
        corners: &mut mesh.vertices,
        mids: HashMap::new(),
        most: most.max(1e-6),
        out: Vec::with_capacity(faces.len()),
    };
    for t in faces.chunks_exact(3) {
        let t = [t[0], t[1], t[2]];
        let halves = [0, 1, 2].map(|k| splitter.halves(t[k], t[(k + 1) % 3]));
        splitter.split(t, halves);
    }
    mesh.indices = splitter.out;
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
    tracer: &Tracer,
    mesh: &Mesh,
    rings: &[Ring],
    pegs: &[Option<Peg>],
    cancel: Option<&CancelToken>,
) -> Result<LimbCut, CsgError> {
    let (parts, sides) = if rings.iter().any(Ring::hollow) {
        cut_hollow(mesh, rings, cancel)?
    } else {
        tracer.come_apart(rings, cancel)?
    };
    let mut out = LimbCut {
        parts: Vec::new(),
        pins: Vec::new(),
        made: 0,
        wanted: 0,
    };
    // Every piece's pegs and sockets, for one go at each piece.
    let mut add: Vec<Vec<Solid>> = vec![Vec::new(); parts.len()];
    let mut take: Vec<Vec<Solid>> = vec![Vec::new(); parts.len()];
    for ((ring, &[limb, body]), peg) in rings.iter().zip(&sides).zip(pegs) {
        let Some(peg) = peg.filter(|p| p.connectors.kind != ConnectorKind::None) else {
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
        let done: Fitted = fit(&tracer.bvh, &seam, c, &[Vec2::ZERO], cancel)?;
        add[if c.flip { limb } else { body }].extend(done.pegs);
        let [ahead, behind] = done.sockets;
        take[limb].extend(ahead);
        take[body].extend(behind);
        out.pins.extend(done.pins);
        out.made += done.made;
        out.wanted += done.wanted;
    }
    let mut parts: Vec<(f32, Mesh)> = parts
        .into_par_iter()
        .zip(add)
        .zip(take)
        .map(|((part, add), take)| {
            if add.is_empty() && take.is_empty() {
                return Ok((volume(&part), part));
            }
            let mut solid = Solid::from_mesh(&part)?;
            if let Some(add) = Solid::union_all(add, cancel)? {
                solid = solid.union(&add, cancel)?;
            }
            if let Some(take) = Solid::union_all(take, cancel)? {
                solid = solid.subtract(&take, cancel)?;
            }
            Ok((solid.volume() as f32, solid.to_mesh()))
        })
        .collect::<Result<_, CsgError>>()?;
    parts.sort_by(|a, b| b.0.total_cmp(&a.0));
    out.parts = parts.into_iter().map(|p| p.1).collect();
    Ok(out)
}

fn volume(mesh: &Mesh) -> f32 {
    mesh.indices
        .chunks_exact(3)
        .map(|t| {
            let [a, b, c] =
                [t[0], t[1], t[2]].map(|i| Vec3::from_array(mesh.vertices[i as usize]).as_dvec3());
            a.dot(b.cross(c)) / 6.0
        })
        .sum::<f64>() as f32
}

/// The pieces of a model with hollows, and those ahead of and behind each
/// cut: a sheet too thin to print is taken away along each, walls and all.
fn cut_hollow(
    mesh: &Mesh,
    rings: &[Ring],
    cancel: Option<&CancelToken>,
) -> Result<(Vec<Mesh>, Vec<[usize; 2]>), CsgError> {
    let mut solid = Solid::from_mesh(mesh)?;
    for ring in rings {
        solid = solid.subtract(&ring.kerf()?, cancel)?;
    }
    let shells = connected_shells(&solid.to_mesh());
    let trees: Vec<Bvh> = shells
        .iter()
        .map(|m| Bvh::build(&m.vertices, &m.indices))
        .collect();
    let mut names: HashMap<usize, usize> = HashMap::new();
    let mut parts: Vec<(usize, Mesh)> = Vec::new();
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
        let (Some(limb), Some(body)) = (hit(ring.frame.normal), hit(-ring.frame.normal)) else {
            return Err(CsgError::Empty);
        };
        if limb == body {
            return Err(CsgError::Joined);
        }
        sides.push([limb, body].map(|k| {
            *names.entry(k).or_insert_with(|| {
                parts.push((k, shells[k].clone()));
                parts.len() - 1
            })
        }));
    }
    // Loose parts and hollows no cut touches go with the piece they are in
    // or nearest to.
    for (k, shell) in shells.iter().enumerate() {
        if names.contains_key(&k) {
            continue;
        }
        let Some(p) = shell.vertices.first().map(|v| Vec3::from_array(*v)) else {
            continue;
        };
        let near = parts
            .iter_mut()
            .filter_map(|(s, part)| Some((trees[*s].closest_point(p, 1e9)?.0, part)))
            .min_by(|a, b| a.0.total_cmp(&b.0));
        if let Some((_, part)) = near {
            part.append(shell);
        }
    }
    Ok((parts.into_iter().map(|p| p.1).collect(), sides))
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
        let done = cut_limbs(tracer, mesh, rings, &pegs, None).expect("cuts");
        assert!(done.parts.iter().all(closed), "every piece is closed");
        done
    }

    #[test]
    fn one_click_goes_round_the_arm_square_to_it() {
        let mesh = figure();
        let tracer = Tracer::new(&mesh, None).unwrap();
        let ring = tracer.wrap(Vec3::new(20.0, -4.0, 45.0)).unwrap();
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
        let tracer = Tracer::new(&mesh, None).unwrap();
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
        let ring = tracer.through(&tracer.in_order(&spots)).unwrap();
        for p in spots {
            assert!(away(p, &ring.line) < 0.1, "{p} is off the line");
        }
        let done = cut(&mesh, &tracer, &mut [ring.clone()], None);
        assert_eq!(done.parts.len(), 2);
        let level = tracer.flat(&spots).unwrap();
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
        let tracer = Tracer::new(&mesh, None).unwrap();
        let ring = |z: f32| tracer.wrap(Vec3::new(7.0, -3.0, z)).unwrap();
        let mut one = vec![ring(15.0)];
        assert_eq!(tracer.free(&mut one), [Frees::Joined]);
        assert!(matches!(
            cut_limbs(&tracer, &mesh, &one, &[None], None),
            Err(CsgError::Joined)
        ));
        let mut two = vec![ring(15.0), ring(45.0)];
        let done = cut(&mesh, &tracer, &mut two, None);
        assert_eq!(done.parts.len(), 2);
    }

    #[test]
    fn a_peg_sized_for_the_limb_joins_the_pieces() {
        let mesh = figure();
        let tracer = Tracer::new(&mesh, None).unwrap();
        for kind in [
            ConnectorKind::Plug,
            ConnectorKind::Dowel,
            ConnectorKind::Magnet,
        ] {
            let ring = tracer.wrap(Vec3::new(20.0, -4.0, 45.0)).unwrap();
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
        let tracer = Tracer::new(&rod(10.0, Vec3::ZERO, Vec3::new(60.0, 0.0, 0.0)), None).unwrap();
        let ring = tracer.wrap(Vec3::new(30.0, -10.0, 0.0)).unwrap();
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
        let tracer = Tracer::new(&mesh, None).unwrap();
        for kind in [
            ConnectorKind::Plug,
            ConnectorKind::Dowel,
            ConnectorKind::Magnet,
        ] {
            let nodes: Vec<Vec3> = (0..8)
                .map(|k| (Vec2::from_angle(k as f32 * PI / 4.0) * 4.0).extend(12.0))
                .collect();
            let mut rings = [tracer.through(&nodes).unwrap()];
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
        let tracer = Tracer::new(&mesh, None).unwrap();
        let ring = tracer.wrap(Vec3::new(10.0, -5.5, 0.0)).unwrap();
        assert!(ring.frame.normal.x.abs() > 0.998, "{:?}", ring.frame.normal);
    }

    #[test]
    fn a_limb_wraps_into_nodes_that_make_the_same_cut() {
        let tracer = Tracer::new(&figure(), None).unwrap();
        let click = Vec3::new(20.0, -4.0, 45.0);
        let ring = tracer.wrap(click).unwrap();
        let mut nodes = ring.nodes(8, click);
        assert_eq!(nodes.len(), 8);
        assert!(nodes[0].distance(click) < 0.3);
        let again = tracer.through(&nodes).unwrap();
        assert!((again.length() - ring.length()).abs() < 0.3);
        // One moved along the arm takes the cut with it, the far side not.
        nodes[0].x += 2.0;
        let moved = tracer.through(&nodes).unwrap();
        assert!(away(nodes[0], &moved.line) < 0.1);
        assert!(away(nodes[4], &moved.line) < 0.1);
        nodes.remove(3);
        assert!(tracer.through(&nodes).is_ok());
    }

    #[test]
    fn a_hollow_arm_keeps_its_walls() {
        let solid = rod(6.0, Vec3::ZERO, Vec3::new(50.0, 0.0, 0.0));
        let core = rod(4.0, Vec3::new(3.0, 0.0, 0.0), Vec3::new(47.0, 0.0, 0.0));
        let mesh = boolean(&solid, &core, BooleanOp::Difference, None).unwrap();
        let tracer = Tracer::new(&mesh, None).unwrap();
        let ring = tracer.wrap(Vec3::new(20.0, -6.0, 0.0)).unwrap();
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
        let tracer = Tracer::new(&mesh, None).unwrap();
        assert!(tracer.wrap(Vec3::new(20.0, 0.0, -6.0)).is_err());
    }

    #[test]
    fn a_leaning_peg_still_joins_the_pieces() {
        let mesh = rod(10.0, Vec3::ZERO, Vec3::new(60.0, 0.0, 0.0));
        let tracer = Tracer::new(&mesh, None).unwrap();
        for (kind, shape) in [
            (ConnectorKind::Plug, ConnectorShape::Square),
            (ConnectorKind::Dowel, ConnectorShape::DShape),
            (ConnectorKind::Plug, ConnectorShape::Sphere),
            (ConnectorKind::Dowel, ConnectorShape::Sphere),
        ] {
            for flip in [false, true] {
                let mut rings = [tracer.wrap(Vec3::new(25.0, -10.0, 0.0)).unwrap()];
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

    #[test]
    fn a_cut_near_a_crease_goes_into_it() {
        // An arm standing out of a body, clicked a little way along it.
        let mesh = joined(&[
            box_mesh([-20.0, -20.0, -20.0], [0.0, 20.0, 20.0]),
            rod(5.0, Vec3::new(-5.0, 0.0, 0.0), Vec3::new(30.0, 0.0, 0.0)),
        ]);
        let tracer = Tracer::new(&mesh, None).unwrap();
        let ring = tracer.wrap(Vec3::new(3.0, -5.0, 0.0)).unwrap();
        let off = ring.line.iter().map(|p| p.x.abs()).fold(0.0, f32::max);
        assert!(off < 0.6, "{off} mm out of the crease");
        let done = cut(&mesh, &tracer, &mut [ring], None);
        assert_eq!(done.parts.len(), 2);
    }

    #[test]
    fn a_figure_comes_apart_at_its_joints() {
        let ball = |r: f32, at: Vec3| {
            shapes::sphere(r).transformed(|p| (Vec3::from_array(p) + at).to_array())
        };
        let mesh = joined(&[
            rod(9.0, Vec3::new(0.0, 0.0, 30.0), Vec3::new(0.0, 0.0, 58.0)),
            rod(3.5, Vec3::new(0.0, 0.0, 55.0), Vec3::new(0.0, 0.0, 66.0)),
            ball(7.0, Vec3::new(0.0, 0.0, 70.0)),
            rod(3.0, Vec3::new(5.0, 0.0, 53.0), Vec3::new(38.0, 0.0, 48.0)),
            rod(3.0, Vec3::new(-5.0, 0.0, 53.0), Vec3::new(-30.0, 5.0, 70.0)),
            rod(4.0, Vec3::new(4.5, 0.0, 33.0), Vec3::new(10.0, 0.0, 0.0)),
            rod(4.0, Vec3::new(-4.5, 0.0, 33.0), Vec3::new(-12.0, 0.0, 0.0)),
        ]);
        let tracer = Tracer::new(&mesh, None).unwrap();
        let mut rings = tracer.limbs(None);
        let at: Vec<Vec3> = rings
            .iter()
            .map(|r| r.line.iter().sum::<Vec3>() / r.line.len() as f32)
            .collect();
        assert_eq!(rings.len(), 5, "{at:?}");
        let done = cut(&mesh, &tracer, &mut rings, None);
        assert_eq!(done.parts.len(), 6);
    }
}
