//! Solid modelling on triangle meshes: booleans, cuts on any plane with
//! connectors, simplifying, smoothing and hulls.
//!
//! The kernel is manifold-rust, a pure Rust port of the Manifold geometry
//! library. A clean closed mesh goes through its exact engine. A mesh that
//! still encloses a volume but crosses itself or has doubled walls goes
//! through its robust engine, which settles every case with exact
//! arithmetic rather than tolerances. A mesh with holes has no inside, so
//! it is refused: repair it first.

use crate::mesh::{BooleanOp, Mesh};
use glam::{Vec2, Vec3};
use manifold_rust::linalg::{Mat3x4, Vec3 as KVec3};
use manifold_rust::manifold::Manifold;
use manifold_rust::types::{BooleanConfig, BooleanEngine, Error as KernelError, MeshGL, OpType};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Once;

pub use manifold_rust::cancel::CancelToken;

/// Why a solid operation gave no shape.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CsgError {
    /// The mesh has holes in its surface, so it has no inside.
    Open,
    /// Nothing is left: the models do not overlap, or the cut misses.
    Empty,
    /// Stopped before it finished.
    Cancelled,
    /// The kernel could not work it out.
    Kernel(String),
}

impl std::fmt::Display for CsgError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Open => write!(f, "Model has holes in its surface · repair it first"),
            Self::Empty => write!(f, "Nothing would be left · the models must overlap"),
            Self::Cancelled => write!(f, "Stopped"),
            Self::Kernel(what) => write!(f, "Geometry failed ({what})"),
        }
    }
}

impl std::error::Error for CsgError {}

fn init() {
    static ONCE: Once = Once::new();
    // Auto takes the fast exact engine when that is provably safe and the
    // robust one otherwise, so damaged meshes still work.
    ONCE.call_once(|| BooleanConfig::set_default_engine(BooleanEngine::Auto));
}

fn checked(solid: Manifold) -> Result<Manifold, CsgError> {
    match solid.status() {
        KernelError::NoError => Ok(solid),
        KernelError::Cancelled => Err(CsgError::Cancelled),
        KernelError::NotClosed => Err(CsgError::Open),
        other => Err(CsgError::Kernel(format!("{other:?}"))),
    }
}

/// A closed shape the kernel can work on.
#[derive(Clone)]
pub struct Solid(Manifold);

impl Solid {
    /// Reads a mesh. Corners at exactly the same place become one, so a
    /// mesh read from an STL is joined up; nothing is moved.
    pub fn from_mesh(mesh: &Mesh) -> Result<Solid, CsgError> {
        init();
        let mut gl = to_gl(mesh)?;
        if gl.tri_verts.is_empty() {
            return Err(CsgError::Empty);
        }
        if gl_signed_volume(&gl) < 0.0 {
            // Inside out: every face turned the wrong way.
            for tri in gl.tri_verts.chunks_exact_mut(3) {
                tri.swap(1, 2);
            }
        }
        let strict = Manifold::from_mesh_gl(&gl);
        if strict.status() == KernelError::NoError && !strict.is_empty() {
            return Ok(Solid(strict));
        }
        // Not a clean two-faces-per-edge mesh: the robust engine takes it
        // as long as it still closes round a volume.
        let soup = checked(Manifold::from_mesh_gl_robust(&gl))?;
        if soup.is_empty() {
            return Err(CsgError::Open);
        }
        Ok(Solid(soup))
    }

    pub fn to_mesh(&self) -> Mesh {
        let gl = self.0.get_mesh_gl(-1);
        let stride = (gl.num_prop as usize).max(3);
        let vertices = gl
            .vert_properties
            .chunks_exact(stride)
            .map(|p| [p[0], p[1], p[2]])
            .collect();
        Mesh {
            vertices,
            indices: gl.tri_verts,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn volume(&self) -> f64 {
        self.0.volume()
    }

    /// The volume a closed mesh holds, in mm³.
    pub fn volume_of(mesh: &Mesh) -> f32 {
        Solid::from_mesh(mesh).map_or(0.0, |s| s.volume() as f32)
    }

    pub fn triangle_count(&self) -> usize {
        self.0.num_tri()
    }

    fn boolean(
        &self,
        other: &Solid,
        op: OpType,
        cancel: Option<&CancelToken>,
    ) -> Result<Solid, CsgError> {
        let out = self
            .0
            .boolean_with_engine_and_token(&other.0, op, BooleanEngine::Auto, cancel);
        Ok(Solid(checked(out)?))
    }

    pub fn union(&self, other: &Solid, cancel: Option<&CancelToken>) -> Result<Solid, CsgError> {
        self.boolean(other, OpType::Add, cancel)
    }

    pub fn subtract(&self, other: &Solid, cancel: Option<&CancelToken>) -> Result<Solid, CsgError> {
        self.boolean(other, OpType::Subtract, cancel)
    }

    pub fn intersect(
        &self,
        other: &Solid,
        cancel: Option<&CancelToken>,
    ) -> Result<Solid, CsgError> {
        self.boolean(other, OpType::Intersect, cancel)
    }

    /// Everything in `solids`, joined. Pairs are joined in a balanced tree
    /// so many small parts do not grow one big mesh over and over.
    pub fn union_all(
        mut solids: Vec<Solid>,
        cancel: Option<&CancelToken>,
    ) -> Result<Option<Solid>, CsgError> {
        while solids.len() > 1 {
            let mut next = Vec::with_capacity(solids.len().div_ceil(2));
            let mut iter = solids.into_iter();
            while let Some(a) = iter.next() {
                match iter.next() {
                    Some(b) => next.push(a.union(&b, cancel)?),
                    None => next.push(a),
                }
            }
            solids = next;
        }
        Ok(solids.pop())
    }

    fn transformed(&self, frame: &Frame) -> Solid {
        Solid(self.0.transform(&frame.world_matrix()))
    }

    fn bounds_diagonal(&self) -> f64 {
        let b = self.0.bounding_box();
        let d = KVec3::new(b.max.x - b.min.x, b.max.y - b.min.y, b.max.z - b.min.z);
        (d.x * d.x + d.y * d.y + d.z * d.z).sqrt()
    }

    /// The pieces on the side the plane's normal points to, and behind it.
    pub fn split(
        &self,
        frame: &Frame,
        cancel: Option<&CancelToken>,
    ) -> Result<(Solid, Solid), CsgError> {
        let reach = (self.bounds_diagonal() + (frame.origin.length() as f64)) * 2.0 + 10.0;
        let half = Solid(Manifold::cube(
            KVec3::new(2.0 * reach, 2.0 * reach, reach),
            false,
        ))
        .moved(KVec3::new(-reach, -reach, 0.0))
        .transformed(frame);
        let ahead = self.intersect(&half, cancel)?;
        let behind = self.subtract(&half, cancel)?;
        Ok((ahead, behind))
    }

    fn moved(&self, by: KVec3) -> Solid {
        Solid(self.0.translate(by))
    }

    /// Fewer triangles, keeping every point of the surface within
    /// `tolerance_mm` of where it was.
    pub fn simplify(&self, tolerance_mm: f32) -> Result<Solid, CsgError> {
        Ok(Solid(checked(
            self.0.simplify(f64::from(tolerance_mm.max(1e-4))),
        )?))
    }

    /// Rounds the surface into smooth curves, splitting each edge into
    /// `divisions` pieces. Edges sharper than `sharp_deg` stay sharp.
    pub fn smooth(&self, divisions: u32, sharp_deg: f32) -> Result<Solid, CsgError> {
        let smooth = checked(
            self.0
                .smooth_out(f64::from(sharp_deg.clamp(0.0, 180.0)), 0.0),
        )?;
        Ok(Solid(checked(smooth.refine(divisions.clamp(1, 8) as i32))?))
    }
}

/// The tightest convex shape round every corner of the mesh. The mesh need
/// not be closed.
pub fn hull(mesh: &Mesh) -> Result<Mesh, CsgError> {
    init();
    let points: Vec<KVec3> = mesh
        .vertices
        .iter()
        .filter(|v| v.iter().all(|c| c.is_finite()))
        .map(|v| KVec3::new(f64::from(v[0]), f64::from(v[1]), f64::from(v[2])))
        .collect();
    if points.len() < 4 {
        return Err(CsgError::Empty);
    }
    let solid = Solid(checked(Manifold::hull(&points))?);
    if solid.is_empty() {
        return Err(CsgError::Empty);
    }
    Ok(solid.to_mesh())
}

/// Two meshes baked into one.
pub fn boolean(
    a: &Mesh,
    b: &Mesh,
    op: BooleanOp,
    cancel: Option<&CancelToken>,
) -> Result<Mesh, CsgError> {
    let a = Solid::from_mesh(a)?;
    let b = Solid::from_mesh(b)?;
    let out = match op {
        BooleanOp::Union => a.union(&b, cancel)?,
        BooleanOp::Difference => a.subtract(&b, cancel)?,
        BooleanOp::Intersection => a.intersect(&b, cancel)?,
    };
    if out.is_empty() {
        return Err(CsgError::Empty);
    }
    Ok(out.to_mesh())
}

/// [`boolean`], falling back to the voxel method when a mesh has holes and
/// so no exact inside. The flag says the answer is only that close.
pub fn boolean_or_voxel(
    a: &Mesh,
    b: &Mesh,
    op: BooleanOp,
    cancel: Option<&CancelToken>,
) -> Result<(Mesh, bool), CsgError> {
    match boolean(a, b, op, cancel) {
        Err(CsgError::Open) => crate::mesh::mesh_boolean(a, b, op)
            .map(|m| (m, true))
            .ok_or(CsgError::Empty),
        other => other.map(|m| (m, false)),
    }
}

/// The parts joined, with the cut-outs taken away: one model's worth of
/// volumes baked into a single mesh.
pub fn combine(
    parts: &[Mesh],
    cuts: &[Mesh],
    cancel: Option<&CancelToken>,
) -> Result<Mesh, CsgError> {
    let parts = parts
        .iter()
        .map(Solid::from_mesh)
        .collect::<Result<Vec<_>, _>>()?;
    let mut solid = Solid::union_all(parts, cancel)?.ok_or(CsgError::Empty)?;
    let cuts = cuts
        .iter()
        .map(Solid::from_mesh)
        .collect::<Result<Vec<_>, _>>()?;
    if let Some(cut) = Solid::union_all(cuts, cancel)? {
        solid = solid.subtract(&cut, cancel)?;
    }
    if solid.is_empty() {
        return Err(CsgError::Empty);
    }
    Ok(solid.to_mesh())
}

// ---------------------------------------------------------------------------
// Planes.

/// A plane with its own right-handed 2D frame: `u` and `v` lie in it and
/// `normal` points out of it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Frame {
    pub origin: Vec3,
    pub u: Vec3,
    pub v: Vec3,
    pub normal: Vec3,
}

impl Frame {
    pub fn new(origin: Vec3, normal: Vec3) -> Frame {
        let normal = normal.try_normalize().unwrap_or(Vec3::Z);
        // The plane's own X follows the plate's X as far as it can, so
        // connector rows line up with the model.
        let seed = if normal.x.abs() < 0.9 {
            Vec3::X
        } else {
            Vec3::Y
        };
        let u = (seed - normal * seed.dot(normal)).normalize();
        let v = normal.cross(u);
        Frame {
            origin,
            u,
            v,
            normal,
        }
    }

    pub fn to_plane(&self, p: Vec3) -> Vec3 {
        let d = p - self.origin;
        Vec3::new(d.dot(self.u), d.dot(self.v), d.dot(self.normal))
    }

    pub fn to_world(&self, p: Vec3) -> Vec3 {
        self.origin + self.u * p.x + self.v * p.y + self.normal * p.z
    }

    fn world_matrix(&self) -> Mat3x4 {
        let k = |v: Vec3| KVec3::new(f64::from(v.x), f64::from(v.y), f64::from(v.z));
        Mat3x4::from_cols(k(self.u), k(self.v), k(self.normal), k(self.origin))
    }
}

/// Where the plane crosses the mesh, as segments in the plane's 2D frame.
/// Corners exactly on the plane count as behind it, so the loops close.
pub fn section(mesh: &Mesh, frame: &Frame) -> Vec<[Vec2; 2]> {
    let mut out = Vec::new();
    for tri in mesh.indices.chunks_exact(3) {
        let p = [0, 1, 2].map(|k| frame.to_plane(Vec3::from(mesh.vertices[tri[k] as usize])));
        let mut ends = [Vec2::ZERO; 2];
        let mut n = 0;
        for (a, b) in [(0, 1), (1, 2), (2, 0)] {
            if (p[a].z > 0.0) != (p[b].z > 0.0) && n < 2 {
                let t = p[a].z / (p[a].z - p[b].z);
                let q = p[a] + (p[b] - p[a]) * t;
                ends[n] = Vec2::new(q.x, q.y);
                n += 1;
            }
        }
        if n == 2 {
            out.push(ends);
        }
    }
    out
}

pub(crate) fn inside(p: Vec2, segments: &[[Vec2; 2]]) -> bool {
    let mut odd = false;
    for [a, b] in segments {
        if (a.y > p.y) != (b.y > p.y) {
            let x = a.x + (p.y - a.y) / (b.y - a.y) * (b.x - a.x);
            if x > p.x {
                odd = !odd;
            }
        }
    }
    odd
}

pub(crate) fn distance_to_edge(p: Vec2, segments: &[[Vec2; 2]]) -> f32 {
    segments
        .iter()
        .map(|[a, b]| {
            let ab = *b - *a;
            let t = ((p - *a).dot(ab) / ab.length_squared().max(1e-12)).clamp(0.0, 1.0);
            (*a + ab * t - p).length()
        })
        .fold(f32::MAX, f32::min)
}

/// Spots for `count` connectors on a section, each at least `margin_mm`
/// from its edge. One goes where the section is thickest; more are spread
/// over it evenly. Fewer come back when fewer fit.
pub fn connector_spots(
    segments: &[[Vec2; 2]],
    margin_mm: f32,
    spacing_mm: f32,
    count: usize,
) -> Vec<Vec2> {
    if segments.is_empty() || count == 0 {
        return Vec::new();
    }
    let mut lo = Vec2::splat(f32::MAX);
    let mut hi = Vec2::splat(f32::MIN);
    for [a, b] in segments {
        lo = lo.min(a.min(*b));
        hi = hi.max(a.max(*b));
    }
    let size = hi - lo;
    let step = ((size.x * size.y) / 6000.0).sqrt().max(0.05);
    let nx = ((size.x / step) as usize).clamp(1, 400);
    let ny = ((size.y / step) as usize).clamp(1, 400);
    let mut room: Vec<(Vec2, f32)> = Vec::new();
    for iy in 0..ny {
        for ix in 0..nx {
            let p = lo
                + Vec2::new(
                    (ix as f32 + 0.5) * size.x / nx as f32,
                    (iy as f32 + 0.5) * size.y / ny as f32,
                );
            if inside(p, segments) {
                let d = distance_to_edge(p, segments);
                if d >= margin_mm {
                    room.push((p, d));
                }
            }
        }
    }
    if room.is_empty() {
        return Vec::new();
    }
    let thickest = room
        .iter()
        .copied()
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .map(|r| r.0)
        .unwrap_or(lo);
    if count == 1 {
        return vec![thickest];
    }
    // Seeds spread as far apart as they go, then a few rounds of k-means
    // over the room so they share it evenly.
    let mut spots = vec![thickest];
    while spots.len() < count {
        let far = room
            .iter()
            .map(|(p, _)| {
                (
                    *p,
                    spots
                        .iter()
                        .map(|s| s.distance(*p))
                        .fold(f32::MAX, f32::min),
                )
            })
            .max_by(|a, b| a.1.total_cmp(&b.1));
        match far {
            Some((p, d)) if d >= spacing_mm => spots.push(p),
            _ => break,
        }
    }
    for _ in 0..12 {
        let mut sum = vec![Vec2::ZERO; spots.len()];
        let mut n = vec![0usize; spots.len()];
        for (p, _) in &room {
            let k = (0..spots.len())
                .min_by(|&a, &b| {
                    spots[a]
                        .distance_squared(*p)
                        .total_cmp(&spots[b].distance_squared(*p))
                })
                .unwrap_or(0);
            sum[k] += *p;
            n[k] += 1;
        }
        for k in 0..spots.len() {
            if n[k] > 0 {
                let mean = sum[k] / n[k] as f32;
                // The mean of a bent region can fall outside it: take the
                // nearest spot that has room.
                spots[k] = room
                    .iter()
                    .map(|r| r.0)
                    .min_by(|a, b| {
                        a.distance_squared(mean)
                            .total_cmp(&b.distance_squared(mean))
                    })
                    .unwrap_or(mean);
            }
        }
    }
    let mut kept: Vec<Vec2> = Vec::new();
    for s in spots {
        if kept.iter().all(|k| k.distance(s) >= spacing_mm) {
            kept.push(s);
        }
    }
    kept
}

// ---------------------------------------------------------------------------
// Cuts.

/// How the two pieces of a cut find each other again.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConnectorKind {
    #[default]
    None,
    /// A peg on one piece, a socket in the other.
    Plug,
    /// Sockets in both pieces and loose pins to print alongside.
    Dowel,
}

impl ConnectorKind {
    pub const ALL: [ConnectorKind; 3] = [
        ConnectorKind::None,
        ConnectorKind::Plug,
        ConnectorKind::Dowel,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ConnectorKind::None => "None",
            ConnectorKind::Plug => "Pegs",
            ConnectorKind::Dowel => "Pins",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConnectorShape {
    #[default]
    Round,
    Square,
    Hex,
}

impl ConnectorShape {
    pub const ALL: [ConnectorShape; 3] = [
        ConnectorShape::Round,
        ConnectorShape::Square,
        ConnectorShape::Hex,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ConnectorShape::Round => "Round",
            ConnectorShape::Square => "Square",
            ConnectorShape::Hex => "Hex",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Connectors {
    pub kind: ConnectorKind,
    pub shape: ConnectorShape,
    pub count: usize,
    /// Across the peg or pin; across the flats for square and hex.
    pub size_mm: f32,
    pub depth_mm: f32,
    /// Added all round the socket so the peg slides in.
    pub clearance_mm: f32,
}

impl Default for Connectors {
    fn default() -> Self {
        Connectors {
            kind: ConnectorKind::None,
            shape: ConnectorShape::Round,
            count: 2,
            size_mm: 5.0,
            depth_mm: 6.0,
            clearance_mm: 0.15,
        }
    }
}

impl Connectors {
    /// Smallest wall left round a socket.
    const WALL_MM: f32 = 0.8;

    fn sanitized(self) -> Connectors {
        let finite =
            |v: f32, lo: f32, hi: f32, or: f32| if v.is_finite() { v.clamp(lo, hi) } else { or };
        Connectors {
            count: self.count.clamp(1, 12),
            size_mm: finite(self.size_mm, 0.5, 50.0, 5.0),
            depth_mm: finite(self.depth_mm, 0.5, 100.0, 6.0),
            clearance_mm: finite(self.clearance_mm, 0.0, 2.0, 0.15),
            ..self
        }
    }

    /// How far a connector's centre must stay from the edge of the cut.
    pub fn margin_mm(&self) -> f32 {
        let c = self.sanitized();
        c.outer_radius(c.size_mm * 0.5 + c.clearance_mm) + Self::WALL_MM
    }

    fn outer_radius(&self, across_half: f32) -> f32 {
        match self.shape {
            ConnectorShape::Round => across_half,
            ConnectorShape::Square => across_half * std::f32::consts::SQRT_2,
            ConnectorShape::Hex => across_half / (std::f32::consts::PI / 6.0).cos(),
        }
    }

    /// A peg, pin or socket standing on the plane, from `z0` to `z1` in
    /// the plane's frame, `across_half` from its middle to a flat.
    fn body(&self, at: Vec2, across_half: f32, z0: f32, z1: f32) -> Solid {
        let (sides, turn) = match self.shape {
            ConnectorShape::Round => (
                ((across_half * 2.0 * std::f32::consts::PI / 0.3) as i32).clamp(24, 96),
                0.0,
            ),
            ConnectorShape::Square => (4, 45.0),
            ConnectorShape::Hex => (6, 0.0),
        };
        let r = self.outer_radius(across_half);
        let body = Manifold::cylinder(f64::from(z1 - z0), f64::from(r), f64::from(r), sides)
            .rotate(0.0, 0.0, turn)
            .translate(KVec3::new(f64::from(at.x), f64::from(at.y), f64::from(z0)));
        Solid(body)
    }

    /// Where the connectors of a cut along `frame` would go, as the pegs or
    /// pins themselves standing across the plane: to show before cutting.
    pub fn preview(&self, segments: &[[Vec2; 2]], frame: &Frame) -> Mesh {
        let c = self.sanitized();
        if c.kind == ConnectorKind::None {
            return Mesh::default();
        }
        init();
        let margin = c.margin_mm();
        let half = c.size_mm * 0.5;
        let mut out = Mesh::default();
        for spot in connector_spots(segments, margin, margin * 2.0, c.count) {
            let (z0, z1) = match c.kind {
                ConnectorKind::Dowel => (-c.depth_mm * 0.5, c.depth_mm * 0.5),
                _ => (-0.5, c.depth_mm),
            };
            out.append(&c.body(spot, half, z0, z1).transformed(frame).to_mesh());
        }
        out
    }
}

/// The two pieces of a cut and anything to print with them.
pub struct CutPieces {
    /// The piece on the side the plane's normal points to.
    pub ahead: Mesh,
    pub behind: Mesh,
    /// Loose pins, standing on z = 0 round the origin.
    pub pins: Vec<Mesh>,
    /// Connectors made, and how many were asked for.
    pub made: usize,
    pub wanted: usize,
}

/// Cuts a mesh on a plane and fits connectors across the cut.
pub fn cut(
    mesh: &Mesh,
    frame: &Frame,
    connectors: &Connectors,
    cancel: Option<&CancelToken>,
) -> Result<CutPieces, CsgError> {
    let solid = match Solid::from_mesh(mesh) {
        Ok(s) => s,
        Err(_) => return plane_cut_raw(mesh, frame, connectors, cancel),
    };
    let (mut ahead, mut behind) = match solid.split(frame, cancel) {
        Ok(pair) => pair,
        Err(CsgError::Cancelled) => return Err(CsgError::Cancelled),
        Err(_) => return plane_cut_raw(mesh, frame, connectors, cancel),
    };
    if ahead.is_empty() || behind.is_empty() {
        // The plane misses the model: there is nothing on one side.
        return Err(CsgError::Empty);
    }
    let c = connectors.sanitized();
    let mut pins = Vec::new();
    let mut made = 0;
    let wanted = if c.kind == ConnectorKind::None {
        0
    } else {
        c.count
    };
    if wanted > 0 {
        let segments = section(mesh, frame);
        let margin = c.margin_mm();
        let spots = connector_spots(&segments, margin, margin * 2.0, c.count);
        let half = c.size_mm * 0.5;
        let socket = half + c.clearance_mm;
        let mut pegs = Vec::new();
        let mut sockets_ahead = Vec::new();
        let mut sockets_behind = Vec::new();
        for spot in &spots {
            match c.kind {
                ConnectorKind::Plug => {
                    // The peg grows out of the piece behind, rooted half a
                    // millimetre in; the socket in the piece ahead is a
                    // little wider and deeper.
                    pegs.push(c.body(*spot, half, -0.5, c.depth_mm).transformed(frame));
                    sockets_ahead.push(
                        c.body(*spot, socket, -0.5, c.depth_mm + c.clearance_mm)
                            .transformed(frame),
                    );
                }
                ConnectorKind::Dowel => {
                    let reach = c.depth_mm * 0.5 + c.clearance_mm;
                    sockets_ahead.push(c.body(*spot, socket, -0.5, reach).transformed(frame));
                    sockets_behind.push(c.body(*spot, socket, -reach, 0.5).transformed(frame));
                    pins.push(c.body(Vec2::ZERO, half, 0.0, c.depth_mm).to_mesh());
                }
                ConnectorKind::None => {}
            }
        }
        if let Some(pegs) = Solid::union_all(pegs, cancel)? {
            behind = behind.union(&pegs, cancel)?;
        }
        if let Some(sockets) = Solid::union_all(sockets_ahead, cancel)? {
            ahead = ahead.subtract(&sockets, cancel)?;
        }
        if let Some(sockets) = Solid::union_all(sockets_behind, cancel)? {
            behind = behind.subtract(&sockets, cancel)?;
        }
        made = spots.len();
    }
    Ok(CutPieces {
        ahead: ahead.to_mesh(),
        behind: behind.to_mesh(),
        pins,
        made,
        wanted,
    })
}

/// Direct triangle-plane clipper and cut-face capper for non-manifold, open, or
/// multi-thousand-part meshes that the strict manifold boolean kernel rejects.
/// Clips every triangle across `frame`, caps the cut cross-section on both halves,
/// and returns exactly two clean halves without requiring a full mesh repair.
fn plane_cut_raw(
    mesh: &Mesh,
    frame: &Frame,
    connectors: &Connectors,
    cancel: Option<&CancelToken>,
) -> Result<CutPieces, CsgError> {
    use lyon_tessellation::FillRule;
    use lyon_tessellation::math::point as lyon_pt;
    use lyon_tessellation::path::Path as LyonPath;
    use std::collections::HashMap;

    const EPS: f32 = 1e-5;
    let mut ahead = Mesh::empty();
    let mut behind = Mesh::empty();
    let mut cut_segs: Vec<(Vec2, Vec2)> = Vec::new();

    let push_tri = |dst: &mut Mesh, a: Vec3, b: Vec3, c: Vec3| {
        if (b - a).cross(c - a).length_squared() < 1e-12 {
            return;
        }
        let base = dst.vertices.len() as u32;
        dst.vertices.push(a.to_array());
        dst.vertices.push(b.to_array());
        dst.vertices.push(c.to_array());
        dst.indices.extend_from_slice(&[base, base + 1, base + 2]);
    };

    for (idx, tri) in mesh.indices.chunks_exact(3).enumerate() {
        if idx & 4095 == 0 && cancel.is_some_and(|c| c.is_cancelled()) {
            return Err(CsgError::Cancelled);
        }
        let v = [
            Vec3::from_array(mesh.vertices[tri[0] as usize]),
            Vec3::from_array(mesh.vertices[tri[1] as usize]),
            Vec3::from_array(mesh.vertices[tri[2] as usize]),
        ];
        let d = [
            frame.to_plane(v[0]).z,
            frame.to_plane(v[1]).z,
            frame.to_plane(v[2]).z,
        ];
        if d[0] >= -EPS && d[1] >= -EPS && d[2] >= -EPS {
            push_tri(&mut ahead, v[0], v[1], v[2]);
            continue;
        }
        if d[0] <= EPS && d[1] <= EPS && d[2] <= EPS {
            push_tri(&mut behind, v[0], v[1], v[2]);
            continue;
        }

        // Rotate cyclically so vertex 0 is the lone vertex on its side of the plane.
        let pos = [d[0] > 0.0, d[1] > 0.0, d[2] > 0.0];
        let lone = if pos[0] != pos[1] && pos[0] != pos[2] {
            0
        } else if pos[1] != pos[0] && pos[1] != pos[2] {
            1
        } else {
            2
        };
        let i0 = lone;
        let i1 = (lone + 1) % 3;
        let i2 = (lone + 2) % 3;
        let (v0, v1, v2) = (v[i0], v[i1], v[i2]);
        let (d0, d1, d2) = (d[i0], d[i1], d[i2]);
        let t01 = (d0 / (d0 - d1)).clamp(0.0, 1.0);
        let t02 = (d0 / (d0 - d2)).clamp(0.0, 1.0);
        let p01 = v0.lerp(v1, t01);
        let p02 = v0.lerp(v2, t02);

        if d0 > 0.0 {
            push_tri(&mut ahead, v0, p01, p02);
            push_tri(&mut behind, p01, v1, v2);
            push_tri(&mut behind, p01, v2, p02);
        } else {
            push_tri(&mut behind, v0, p01, p02);
            push_tri(&mut ahead, p01, v1, v2);
            push_tri(&mut ahead, p01, v2, p02);
        }

        let q01 = frame.to_plane(p01).truncate();
        let q02 = frame.to_plane(p02).truncate();
        if q01.distance_squared(q02) > 1e-10 {
            if d0 > 0.0 {
                cut_segs.push((q01, q02));
            } else {
                cut_segs.push((q02, q01));
            }
        }
    }

    if ahead.indices.is_empty() || behind.indices.is_empty() {
        return Err(CsgError::Empty);
    }

    // Chain cut-plane segments into 2D loops (welding endpoints within 0.02 mm)
    // and cap the cut face specifically on both halves.
    let quant2 =
        |p: Vec2| -> [i32; 2] { [(p.x * 50.0).round() as i32, (p.y * 50.0).round() as i32] };
    let mut adj: HashMap<[i32; 2], Vec<usize>> = HashMap::new();
    for (idx, &(a, b)) in cut_segs.iter().enumerate() {
        adj.entry(quant2(a)).or_default().push(idx);
        adj.entry(quant2(b)).or_default().push(idx);
    }
    let mut used = vec![false; cut_segs.len()];
    let mut loops: Vec<Vec<Vec2>> = Vec::new();
    for start in 0..cut_segs.len() {
        if used[start] {
            continue;
        }
        used[start] = true;
        let mut pts = vec![cut_segs[start].0, cut_segs[start].1];
        loop {
            let tail = *pts.last().unwrap();
            let key = quant2(tail);
            let mut next_seg = None;
            if let Some(cands) = adj.get(&key) {
                for &ci in cands {
                    if !used[ci] {
                        let (a, b) = cut_segs[ci];
                        let nxt = if quant2(a) == key { b } else { a };
                        next_seg = Some((ci, nxt));
                        break;
                    }
                }
            }
            if let Some((ci, nxt)) = next_seg {
                used[ci] = true;
                if quant2(nxt) == quant2(pts[0]) && pts.len() >= 3 {
                    break;
                }
                pts.push(nxt);
            } else {
                break;
            }
        }
        if pts.len() >= 3 {
            loops.push(pts);
        }
    }

    if !loops.is_empty() {
        let mut builder = LyonPath::builder();
        for lp in &loops {
            builder.begin(lyon_pt(lp[0].x, lp[0].y));
            for p in &lp[1..] {
                builder.line_to(lyon_pt(p.x, p.y));
            }
            builder.end(true);
        }
        if let Some(flat) = crate::emboss::Flat::fill(&builder.build(), 0.01, FillRule::EvenOdd) {
            let world_pts: Vec<Vec3> = flat
                .points
                .iter()
                .map(|p| frame.to_world(Vec3::new(p[0], p[1], 0.0)))
                .collect();
            for &[i0, i1, i2] in &flat.tris {
                let a = world_pts[i0 as usize];
                let b = world_pts[i1 as usize];
                let c = world_pts[i2 as usize];
                // Behind cap faces +frame.normal; ahead cap faces -frame.normal.
                push_tri(&mut behind, a, b, c);
                push_tri(&mut ahead, a, c, b);
            }
        }
    }

    let c = connectors.sanitized();
    let wanted = if c.kind == ConnectorKind::None {
        0
    } else {
        c.count
    };
    Ok(CutPieces {
        ahead,
        behind,
        pins: Vec::new(),
        made: 0,
        wanted,
    })
}

// ---------------------------------------------------------------------------
// Holes.

/// A hole to drill: its shape across, and how deep it goes.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Hole {
    pub shape: ConnectorShape,
    /// Across the hole; across the flats for square and hex.
    pub size_mm: f32,
    pub depth_mm: f32,
    /// Right through the model, whatever the depth.
    pub through: bool,
}

impl Default for Hole {
    fn default() -> Self {
        Hole {
            shape: ConnectorShape::Round,
            size_mm: 6.2,
            depth_mm: 3.2,
            through: false,
        }
    }
}

impl Hole {
    /// The solid taken away: from just outside the surface at `at`, along
    /// `into` (pointing into the model), `reach_mm` deep for a hole
    /// right through.
    fn body(&self, at: Vec3, into: Vec3, reach_mm: f32) -> Solid {
        let frame = Frame::new(at, -into);
        let shape = Connectors {
            shape: self.shape,
            ..Connectors::default()
        };
        let depth = if self.through {
            reach_mm
        } else {
            self.depth_mm.clamp(0.05, 1000.0)
        };
        let half = (self.size_mm * 0.5).clamp(0.05, 500.0);
        shape
            .body(Vec2::ZERO, half, -depth, 0.5)
            .transformed(&frame)
    }

    /// The hole as a mesh, to show where a click would drill.
    pub fn preview(&self, at: Vec3, into: Vec3, reach_mm: f32) -> Mesh {
        init();
        self.body(at, into, reach_mm).to_mesh()
    }
}

/// Drills a hole into a mesh at `at`, along `into`.
pub fn drill(
    mesh: &Mesh,
    at: Vec3,
    into: Vec3,
    hole: &Hole,
    cancel: Option<&CancelToken>,
) -> Result<Mesh, CsgError> {
    let solid = Solid::from_mesh(mesh)?;
    let reach = solid.bounds_diagonal() as f32 * 2.0 + 2.0;
    let out = solid.subtract(&hole.body(at, into.normalize_or(-Vec3::Z), reach), cancel)?;
    if out.is_empty() {
        return Err(CsgError::Empty);
    }
    Ok(out.to_mesh())
}

// ---------------------------------------------------------------------------
// Mesh conversion.

fn to_gl(mesh: &Mesh) -> Result<MeshGL, CsgError> {
    let mut slot: HashMap<[u32; 3], u32> = HashMap::with_capacity(mesh.vertices.len());
    let mut props: Vec<f32> = Vec::with_capacity(mesh.vertices.len() * 3);
    let mut remap = Vec::with_capacity(mesh.vertices.len());
    for v in &mesh.vertices {
        if !v.iter().all(|c| c.is_finite()) {
            return Err(CsgError::Kernel("a corner is not a number".into()));
        }
        // + 0.0 folds -0.0 onto 0.0 so the two meet.
        let v = [v[0] + 0.0, v[1] + 0.0, v[2] + 0.0];
        let next = (props.len() / 3) as u32;
        let id = *slot.entry(v.map(f32::to_bits)).or_insert_with(|| {
            props.extend_from_slice(&v);
            next
        });
        remap.push(id);
    }
    let mut tris = Vec::with_capacity(mesh.indices.len());
    for t in mesh.indices.chunks_exact(3) {
        let Some(&[a, b, c]) = t
            .iter()
            .map(|&i| remap.get(i as usize).copied())
            .collect::<Option<Vec<u32>>>()
            .as_deref()
        else {
            return Err(CsgError::Kernel("a face points at a missing corner".into()));
        };
        if a != b && b != c && a != c {
            tris.extend_from_slice(&[a, b, c]);
        }
    }
    Ok(MeshGL {
        num_prop: 3,
        vert_properties: props,
        tri_verts: tris,
        ..Default::default()
    })
}

fn gl_signed_volume(gl: &MeshGL) -> f64 {
    let p = |i: u32| {
        let k = i as usize * 3;
        [
            f64::from(gl.vert_properties[k]),
            f64::from(gl.vert_properties[k + 1]),
            f64::from(gl.vert_properties[k + 2]),
        ]
    };
    gl.tri_verts
        .chunks_exact(3)
        .map(|t| {
            let (a, b, c) = (p(t[0]), p(t[1]), p(t[2]));
            a[0] * (b[1] * c[2] - b[2] * c[1]) - a[1] * (b[0] * c[2] - b[2] * c[0])
                + a[2] * (b[0] * c[1] - b[1] * c[0])
        })
        .sum::<f64>()
        / 6.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::box_mesh;

    fn cylinder(r: f32, z0: f32, z1: f32, at: [f32; 2]) -> Mesh {
        Solid(
            Manifold::cylinder(f64::from(z1 - z0), f64::from(r), f64::from(r), 64).translate(
                KVec3::new(f64::from(at[0]), f64::from(at[1]), f64::from(z0)),
            ),
        )
        .to_mesh()
    }

    fn closed(mesh: &Mesh) -> bool {
        let mut m = mesh.clone();
        m.weld(1e-5);
        m.health().closed()
    }

    #[test]
    fn a_hole_through_a_block_takes_exactly_its_volume() {
        let block = box_mesh([0.0; 3], [20.0, 20.0, 10.0]);
        let rod = cylinder(3.0, -1.0, 11.0, [10.0, 10.0]);
        let out = boolean(&block, &rod, BooleanOp::Difference, None).unwrap();
        assert!(closed(&out));
        let rod_area = Solid::from_mesh(&cylinder(3.0, 0.0, 10.0, [0.0, 0.0]))
            .unwrap()
            .volume();
        let expect = 4000.0 - rod_area;
        assert!(
            (f64::from(out.volume_mm3()) - expect).abs() < 0.01,
            "{} vs {expect}",
            out.volume_mm3()
        );
    }

    #[test]
    fn union_and_intersection_of_two_blocks() {
        let a = box_mesh([0.0; 3], [10.0; 3]);
        let b = box_mesh([5.0, 5.0, 5.0], [15.0; 3]);
        let joined = boolean(&a, &b, BooleanOp::Union, None).unwrap();
        assert!(closed(&joined));
        assert!(
            (joined.volume_mm3() - 1875.0).abs() < 0.01,
            "{}",
            joined.volume_mm3()
        );
        let both = boolean(&a, &b, BooleanOp::Intersection, None).unwrap();
        assert!((both.volume_mm3() - 125.0).abs() < 0.01);
        let apart = box_mesh([20.0; 3], [30.0; 3]);
        assert_eq!(
            boolean(&a, &apart, BooleanOp::Intersection, None).unwrap_err(),
            CsgError::Empty
        );
    }

    #[test]
    fn a_mesh_with_a_hole_is_refused_and_an_inside_out_one_is_turned() {
        let mut open = box_mesh([0.0; 3], [10.0; 3]);
        open.indices.truncate(open.indices.len() - 3);
        assert_eq!(Solid::from_mesh(&open).err(), Some(CsgError::Open));
        let mut inside_out = box_mesh([0.0; 3], [10.0; 3]);
        inside_out.flip_winding();
        let solid = Solid::from_mesh(&inside_out).unwrap();
        assert!((solid.volume() - 1000.0).abs() < 1e-6);
    }

    #[test]
    fn overlapping_shells_in_one_mesh_count_once() {
        // Two blocks in one mesh, crossing each other: no longer a clean
        // manifold, so this goes through the robust engine.
        let mut both = box_mesh([0.0; 3], [10.0; 3]);
        both.append(&box_mesh([5.0, 0.0, 0.0], [15.0, 10.0, 10.0]));
        let hole = cylinder(1.0, -1.0, 11.0, [7.5, 5.0]);
        let out = boolean(&both, &hole, BooleanOp::Difference, None).unwrap();
        let rod = Solid::from_mesh(&cylinder(1.0, 0.0, 10.0, [0.0, 0.0]))
            .unwrap()
            .volume();
        assert!(
            (f64::from(out.volume_mm3()) - (1500.0 - rod)).abs() < 0.05,
            "{}",
            out.volume_mm3()
        );
    }

    #[test]
    fn a_tilted_cut_keeps_all_the_volume_in_two_closed_pieces() {
        let block = box_mesh([0.0; 3], [20.0, 10.0, 10.0]);
        let frame = Frame::new(Vec3::new(10.0, 5.0, 5.0), Vec3::new(1.0, 0.0, 1.0));
        let pieces = cut(&block, &frame, &Connectors::default(), None).unwrap();
        assert!(closed(&pieces.ahead) && closed(&pieces.behind));
        let total = pieces.ahead.volume_mm3() + pieces.behind.volume_mm3();
        assert!((total - 2000.0).abs() < 0.01, "{total}");
        // Every corner of the piece ahead is on the far side of the plane.
        for v in &pieces.ahead.vertices {
            assert!(frame.to_plane(Vec3::from(*v)).z > -1e-3);
        }
        let miss = Frame::new(Vec3::new(0.0, 0.0, 50.0), Vec3::Z);
        assert!(cut(&block, &miss, &Connectors::default(), None).is_err());
    }

    #[test]
    fn pegs_go_on_one_piece_and_sockets_in_the_other() {
        let block = box_mesh([0.0; 3], [40.0, 12.0, 20.0]);
        let frame = Frame::new(Vec3::new(20.0, 6.0, 10.0), Vec3::Z);
        let connectors = Connectors {
            kind: ConnectorKind::Plug,
            count: 2,
            size_mm: 4.0,
            depth_mm: 5.0,
            clearance_mm: 0.2,
            ..Connectors::default()
        };
        let pieces = cut(&block, &frame, &connectors, None).unwrap();
        assert_eq!((pieces.made, pieces.wanted), (2, 2));
        assert!(closed(&pieces.ahead) && closed(&pieces.behind));
        // The pegs stand up out of the lower piece.
        let (_, top) = pieces.behind.bounds().unwrap();
        assert!((top[2] - 15.0).abs() < 1e-3, "{}", top[2]);
        let peg = std::f32::consts::PI * 4.0 * 5.0;
        assert!(
            (pieces.behind.volume_mm3() - (4800.0 + 2.0 * peg)).abs() < 2.0,
            "{}",
            pieces.behind.volume_mm3()
        );
        let socket = std::f32::consts::PI * 2.2 * 2.2 * 5.2;
        assert!(
            (pieces.ahead.volume_mm3() - (4800.0 - 2.0 * socket)).abs() < 2.0,
            "{}",
            pieces.ahead.volume_mm3()
        );
        assert!(pieces.pins.is_empty());
    }

    #[test]
    fn pins_leave_sockets_in_both_pieces() {
        let block = box_mesh([0.0; 3], [30.0, 30.0, 30.0]);
        let frame = Frame::new(Vec3::new(15.0, 15.0, 15.0), Vec3::Z);
        let connectors = Connectors {
            kind: ConnectorKind::Dowel,
            shape: ConnectorShape::Hex,
            count: 1,
            ..Connectors::default()
        };
        let pieces = cut(&block, &frame, &connectors, None).unwrap();
        assert_eq!(pieces.made, 1);
        assert_eq!(pieces.pins.len(), 1);
        assert!(pieces.ahead.volume_mm3() < 13500.0 - 50.0);
        assert!(pieces.behind.volume_mm3() < 13500.0 - 50.0);
        let (lo, hi) = pieces.pins[0].bounds().unwrap();
        assert!(lo[2].abs() < 1e-4 && (hi[2] - 6.0).abs() < 1e-4);
    }

    #[test]
    fn connector_spots_spread_along_a_long_section_and_stay_off_the_edge() {
        let block = box_mesh([0.0; 3], [60.0, 10.0, 10.0]);
        let frame = Frame::new(Vec3::new(30.0, 5.0, 5.0), Vec3::Z);
        let segments = section(&block, &frame);
        // Two triangles on each side of the block, so two segments a side.
        assert_eq!(segments.len(), 8);
        let spots = connector_spots(&segments, 3.0, 6.0, 2);
        assert_eq!(spots.len(), 2);
        let a = spots[0].x.min(spots[1].x);
        let b = spots[0].x.max(spots[1].x);
        // About a quarter of the way in from each end, on the middle line.
        assert!(
            (a + 15.0).abs() < 2.5 && (b - 15.0).abs() < 2.5,
            "{spots:?}"
        );
        for s in &spots {
            assert!(s.y.abs() < 2.1, "{s:?}");
        }
        // Nothing fits in a sliver.
        assert!(connector_spots(&segments, 6.0, 12.0, 2).is_empty());
    }

    #[test]
    fn simplify_flattens_a_finely_split_block_and_hull_fills_an_l() {
        let fine = crate::solids::Shape {
            size: Vec3::new(20.0, 20.0, 20.0),
            ..crate::solids::Shape::of(crate::solids::ShapeKind::Cylinder)
        }
        .mesh();
        let solid = Solid::from_mesh(&fine).unwrap();
        let coarse = solid.simplify(0.2).unwrap();
        assert!(coarse.triangle_count() < solid.triangle_count());
        assert!((coarse.volume() - solid.volume()).abs() / solid.volume() < 0.02);
        let mut l = box_mesh([0.0; 3], [20.0, 5.0, 5.0]);
        l.append(&box_mesh([0.0, 5.0, 0.0], [5.0, 20.0, 5.0]));
        let filled = hull(&l).unwrap();
        // The hull of the L: the outline (0,0) (20,0) (20,5) (5,20) (0,20),
        // 287.5 mm² across and 5 mm high.
        assert!(
            (filled.volume_mm3() - 1437.5).abs() < 0.01,
            "{}",
            filled.volume_mm3()
        );
        assert!(closed(&filled));
    }

    #[test]
    fn smooth_keeps_sharp_edges_and_rounds_the_rest() {
        let cube = box_mesh([0.0; 3], [10.0; 3]);
        let solid = Solid::from_mesh(&cube).unwrap();
        // The cube's edges are sharper than 60°, so it stays a cube.
        let kept = solid.smooth(4, 60.0).unwrap();
        assert!((kept.volume() - 1000.0).abs() < 1e-3, "{}", kept.volume());
        // With nothing kept sharp the surface still passes through every
        // corner and swells between them, towards the sphere through them.
        let round = solid.smooth(4, 180.0).unwrap();
        assert!(round.triangle_count() > 12 * 4);
        assert!(
            round.volume() > 1000.0 && round.volume() < 2721.0,
            "{}",
            round.volume()
        );
    }

    #[test]
    fn a_magnet_hole_is_as_deep_as_asked_and_a_through_hole_goes_through() {
        let block = box_mesh([0.0; 3], [20.0, 20.0, 10.0]);
        let hole = Hole {
            size_mm: 6.0,
            depth_mm: 3.0,
            ..Hole::default()
        };
        // Up into the bottom face.
        let out = drill(&block, Vec3::new(10.0, 10.0, 0.0), Vec3::Z, &hole, None).unwrap();
        assert!(closed(&out));
        let taken = 4000.0 - out.volume_mm3();
        let pocket = std::f32::consts::PI * 9.0 * 3.0;
        assert!(
            (taken - pocket).abs() < pocket * 0.01,
            "{taken} vs {pocket}"
        );
        let through = Hole {
            through: true,
            shape: ConnectorShape::Hex,
            ..hole
        };
        let out = drill(
            &block,
            Vec3::new(10.0, 10.0, 10.0),
            -Vec3::Z,
            &through,
            None,
        )
        .unwrap();
        // A hex 6 mm across the flats, all 10 mm.
        let hex = 6.0 * 6.0 * 3f32.sqrt() / 2.0 * 10.0;
        assert!(
            (4000.0 - out.volume_mm3() - hex).abs() < 0.05,
            "{}",
            out.volume_mm3()
        );
        let shown = through.preview(Vec3::new(10.0, 10.0, 10.0), -Vec3::Z, 30.0);
        assert!(shown.triangle_count() > 0);
    }

    #[test]
    fn combine_joins_parts_and_takes_away_cut_outs() {
        let parts = [
            box_mesh([0.0; 3], [10.0; 3]),
            box_mesh([10.0, 0.0, 0.0], [20.0, 10.0, 10.0]),
        ];
        let cuts = [box_mesh([5.0, 2.0, 2.0], [15.0, 8.0, 12.0])];
        let out = combine(&parts, &cuts, None).unwrap();
        assert!(closed(&out));
        assert!(
            (out.volume_mm3() - (2000.0 - 10.0 * 6.0 * 8.0)).abs() < 0.01,
            "{}",
            out.volume_mm3()
        );
    }
}

#[cfg(test)]
mod timing {
    use super::*;

    #[test]
    #[ignore]
    fn big_mesh_timing() {
        let ball = Solid(Manifold::sphere(30.0, 1024)).to_mesh();
        eprintln!("ball: {} triangles", ball.triangle_count());
        let rod =
            Solid(Manifold::cylinder(80.0, 5.0, 5.0, 64).translate(KVec3::new(0.0, 0.0, -40.0)))
                .to_mesh();
        let t = std::time::Instant::now();
        let solid = Solid::from_mesh(&ball).unwrap();
        eprintln!("import {:?}", t.elapsed());
        let t = std::time::Instant::now();
        let out = boolean(&ball, &rod, BooleanOp::Difference, None).unwrap();
        eprintln!(
            "drill {:?} -> {} triangles",
            t.elapsed(),
            out.triangle_count()
        );
        let t = std::time::Instant::now();
        let frame = Frame::new(Vec3::new(0.0, 0.0, 3.0), Vec3::new(0.2, 0.1, 1.0));
        let c = Connectors {
            kind: ConnectorKind::Plug,
            count: 3,
            ..Connectors::default()
        };
        let pieces = cut(&ball, &frame, &c, None).unwrap();
        eprintln!("cut+3 pegs {:?} made {}", t.elapsed(), pieces.made);
        let t = std::time::Instant::now();
        let s = solid.simplify(0.05).unwrap();
        eprintln!("simplify 0.05 {:?} -> {}", t.elapsed(), s.triangle_count());
        let t = std::time::Instant::now();
        let h = hull(&ball).unwrap();
        eprintln!("hull {:?} -> {}", t.elapsed(), h.triangle_count());
    }

    #[test]
    fn cut_handles_open_non_manifold_multipart_mesh_and_caps_cut_face() {
        // Two boxes merged into one mesh, with one face removed from the first box
        // so the mesh is open and non-manifold (Solid::from_mesh rejects it).
        let mut a = crate::mesh::box_mesh([0.0, -5.0, 0.0], [20.0, 5.0, 10.0]);
        // Drop one triangle so box A is open.
        a.indices.truncate(a.indices.len() - 3);
        let b = crate::mesh::box_mesh([0.0, -5.0, 0.0], [10.0, 5.0, 10.0])
            .transformed(|p| [p[0] + 25.0, p[1], p[2]]);
        a.append(&b);
        assert!(
            Solid::from_mesh(&a).is_err(),
            "test fixture must be non-manifold"
        );
        let frame = Frame::new(Vec3::new(5.0, 0.0, 5.0), Vec3::X);
        let pieces = cut(&a, &frame, &Connectors::default(), None)
            .expect("raw plane cut must succeed on open multi-part meshes");
        assert!(pieces.ahead.triangle_count() > 0);
        assert!(pieces.behind.triangle_count() > 0);
        // Verify cut-face cap triangles exist on x == 5.0 in both halves.
        let has_cap = |m: &Mesh| {
            m.indices.chunks_exact(3).any(|t| {
                t.iter()
                    .all(|&i| (m.vertices[i as usize][0] - 5.0).abs() < 1e-3)
            })
        };
        assert!(
            has_cap(&pieces.behind),
            "behind half must have capped cut face"
        );
        assert!(
            has_cap(&pieces.ahead),
            "ahead half must have capped cut face"
        );
    }
}
