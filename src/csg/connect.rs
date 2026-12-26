//! What holds the two pieces of a cut together: pegs and their sockets,
//! loose pins, and pockets for magnets, in several shapes and designs.
//!
//! A connector is drawn as its outline carried along a line through the
//! cut, wider or narrower from height to height. A socket is the same shape
//! moved out by the room to fit and a little deeper, so the faces of the
//! pieces meet before the peg touches the bottom. Before one is made, it is
//! checked all round to lie inside the model with a wall to spare, and made
//! shorter, or left out, where it would come through the skin.

use super::*;
use crate::bvh::Bvh;
use std::f32::consts::{FRAC_PI_2, PI, TAU};

/// How the two pieces of a cut find each other again.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConnectorKind {
    #[default]
    None,
    /// A peg on one piece, a socket in the other.
    Plug,
    /// Sockets in both pieces and loose pins to print alongside.
    Dowel,
    /// A pocket in each piece for a magnet.
    Magnet,
}

impl ConnectorKind {
    pub const ALL: [ConnectorKind; 4] = [
        ConnectorKind::None,
        ConnectorKind::Plug,
        ConnectorKind::Dowel,
        ConnectorKind::Magnet,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ConnectorKind::None => "None",
            ConnectorKind::Plug => "Pegs",
            ConnectorKind::Dowel => "Pins",
            ConnectorKind::Magnet => "Magnets",
        }
    }
}

/// How a peg or pin changes along its length.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConnectorDesign {
    /// The same all the way: grips by its sides.
    #[default]
    Straight,
    /// Narrower toward its tip: finds its own place, and glue holds it.
    Tapered,
    /// In three steps, each narrower: lines up first, then grips.
    Stepped,
    /// Split into four fingers with a lip that clicks into a groove.
    Snap,
}

impl ConnectorDesign {
    pub const ALL: [ConnectorDesign; 4] = [
        ConnectorDesign::Straight,
        ConnectorDesign::Tapered,
        ConnectorDesign::Stepped,
        ConnectorDesign::Snap,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ConnectorDesign::Straight => "Straight",
            ConnectorDesign::Tapered => "Tapered",
            ConnectorDesign::Stepped => "Stepped",
            ConnectorDesign::Snap => "Snap",
        }
    }

    /// What it is good for, for the person.
    pub fn about(self) -> &'static str {
        match self {
            ConnectorDesign::Straight => "Same width all along · grips by its sides",
            ConnectorDesign::Tapered => {
                "Narrows to its tip · slides home by itself, best with glue"
            }
            ConnectorDesign::Stepped => "Three steps · easy to start, then grips",
            ConnectorDesign::Snap => {
                "Split, with a lip that clicks in and holds without glue · for tough or flexible resin"
            }
        }
    }
}

/// What a connector or a drilled hole looks like across.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConnectorShape {
    #[default]
    Round,
    Triangle,
    Square,
    Pentagon,
    Hex,
    Octagon,
    /// A circle with one flat side, like a motor's shaft.
    DShape,
    /// A ball: half of it in each piece.
    Sphere,
}

impl ConnectorShape {
    /// Every shape a connector comes in.
    pub const CONNECTORS: [ConnectorShape; 8] = [
        ConnectorShape::Round,
        ConnectorShape::Sphere,
        ConnectorShape::Triangle,
        ConnectorShape::Square,
        ConnectorShape::Pentagon,
        ConnectorShape::Hex,
        ConnectorShape::Octagon,
        ConnectorShape::DShape,
    ];

    /// The outlines a straight hole can have.
    pub const ALL: [ConnectorShape; 7] = [
        ConnectorShape::Round,
        ConnectorShape::Triangle,
        ConnectorShape::Square,
        ConnectorShape::Pentagon,
        ConnectorShape::Hex,
        ConnectorShape::Octagon,
        ConnectorShape::DShape,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ConnectorShape::Round => "Round",
            ConnectorShape::Triangle => "Triangle",
            ConnectorShape::Square => "Square",
            ConnectorShape::Pentagon => "Pentagon",
            ConnectorShape::Hex => "Hex",
            ConnectorShape::Octagon => "Octagon",
            ConnectorShape::DShape => "D",
            ConnectorShape::Sphere => "Sphere",
        }
    }

    /// How many corners it has, if it has corners.
    fn corners(self) -> Option<usize> {
        match self {
            ConnectorShape::Triangle => Some(3),
            ConnectorShape::Square => Some(4),
            ConnectorShape::Pentagon => Some(5),
            ConnectorShape::Hex => Some(6),
            ConnectorShape::Octagon => Some(8),
            ConnectorShape::Round | ConnectorShape::DShape | ConnectorShape::Sphere => None,
        }
    }

    /// From its middle to a corner, for flats `half` from the middle.
    pub(super) fn outer_radius(self, half: f32) -> f32 {
        self.corners()
            .map_or(half, |n| half / (PI / n as f32).cos())
    }

    /// Points round the outline, counterclockwise, its flats `half` from
    /// the middle and all of it moved out by `grow`. `arc` is how many
    /// points a round side takes.
    fn outline(self, half: f32, grow: f32, arc: usize) -> Vec<Vec2> {
        let r = half + grow;
        if let Some(n) = self.corners() {
            let outer = self.outer_radius(r);
            // Standing on a flat.
            return (0..n)
                .map(|k| Vec2::from_angle(-FRAC_PI_2 + PI * (2 * k + 1) as f32 / n as f32) * outer)
                .collect();
        }
        if self == ConnectorShape::DShape {
            // The flat is a quarter of the way in, as on a motor's shaft.
            let dip = ((half * 0.5 + grow) / r.max(1e-6)).clamp(-1.0, 1.0).asin();
            return (0..arc)
                .map(|k| {
                    let t = k as f32 / (arc - 1) as f32;
                    Vec2::from_angle(-dip + (PI + 2.0 * dip) * t) * r
                })
                .collect();
        }
        (0..arc)
            .map(|k| Vec2::from_angle(TAU * k as f32 / arc as f32) * r)
            .collect()
    }

    /// Its outline round the middle, its flats `half` from it: to draw.
    pub fn points(self, half: f32) -> Vec<Vec2> {
        self.outline(half, 0.0, 32)
    }

    /// A straight peg or hole on a plane, from `z0` to `z1`.
    pub(super) fn prism(self, half: f32, z0: f32, z1: f32) -> Solid {
        loft(self, Vec2::ZERO, &[(z0, half), (z1, half)], 0.0)
            .unwrap_or_else(|_| Solid(Manifold::empty()))
    }
}

/// Heights from the cut and half-widths there, from one end to the other.
type Levels = Vec<(f32, f32)>;

/// The solid with `shape` for its outline at each of `levels`, round `at`
/// on the plane, moved out by `grow`.
fn loft(
    shape: ConnectorShape,
    at: Vec2,
    levels: &[(f32, f32)],
    grow: f32,
) -> Result<Solid, CsgError> {
    let widest = levels.iter().map(|l| l.1).fold(0.0, f32::max) + grow;
    let arc = ((widest * TAU / 0.3) as usize).clamp(24, 96);
    let mut mesh = Mesh::default();
    for &(z, half) in levels {
        for p in shape.outline(half.max(0.01), grow, arc) {
            mesh.vertices.push([at.x + p.x, at.y + p.y, z]);
        }
    }
    let n = (mesh.vertices.len() / levels.len().max(1)) as u32;
    let (bottom, top) = (mesh.vertices.len() as u32, mesh.vertices.len() as u32 + 1);
    for level in [levels.first(), levels.last()].into_iter().flatten() {
        mesh.vertices.push([at.x, at.y, level.0]);
    }
    let last = n * (levels.len() as u32 - 1);
    for i in 0..n {
        let j = (i + 1) % n;
        for ring in 0..levels.len() as u32 - 1 {
            let (a, b) = (ring * n, (ring + 1) * n);
            mesh.indices
                .extend_from_slice(&[a + i, a + j, b + j, a + i, b + j, b + i]);
        }
        mesh.indices
            .extend_from_slice(&[bottom, j, i, top, last + i, last + j]);
    }
    Solid::from_mesh(&mesh)
}

/// The same heights on the other side of the plane.
fn mirrored(levels: &[(f32, f32)]) -> Levels {
    levels.iter().rev().map(|&(z, half)| (-z, half)).collect()
}

/// Both sides of the plane at once, for a loose pin.
fn both_sides(levels: &[(f32, f32)]) -> Levels {
    let mut out = mirrored(levels);
    out.extend(levels.iter().filter(|l| l.0 > 0.0));
    out
}

/// The levels carried on a little way past the plane.
fn rooted(levels: &[(f32, f32)], root: f32) -> Levels {
    let mut out = vec![(-root, levels[0].1)];
    out.extend_from_slice(levels);
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Connectors {
    pub kind: ConnectorKind,
    pub shape: ConnectorShape,
    pub design: ConnectorDesign,
    pub count: usize,
    /// Across the peg, pin or magnet; across the flats for one with sides.
    pub size_mm: f32,
    /// How long the pegs or pins are, or how tall the magnets.
    pub depth_mm: f32,
    /// Added all round the socket so the peg slides in.
    pub clearance_mm: f32,
    /// The pegs on the other piece.
    pub flip: bool,
    /// How much deeper a socket goes than its peg or magnet, so the pieces'
    /// faces meet before the peg touches the bottom.
    pub end_room_mm: f32,
    /// A bevel round a socket's mouth and a peg's tip, so the two find each
    /// other as the pieces come together.
    pub chamfer_mm: f32,
    /// A tapered peg's tip, as a share of its width at the root.
    pub tip_ratio: f32,
    /// How far a snap peg's lip stands out past the room to fit: more
    /// clicks harder and holds tighter.
    pub lip_mm: f32,
    /// The least wall left round a socket. Connectors stay this far in from
    /// the edge of the cut, and are made shorter where the skin is thinner.
    pub wall_mm: f32,
}

impl Default for Connectors {
    fn default() -> Self {
        Connectors {
            kind: ConnectorKind::None,
            shape: ConnectorShape::Round,
            design: ConnectorDesign::Straight,
            count: 2,
            size_mm: 5.0,
            depth_mm: 6.0,
            clearance_mm: 0.15,
            flip: false,
            end_room_mm: 0.2,
            chamfer_mm: 0.2,
            tip_ratio: 0.55,
            lip_mm: 0.25,
            wall_mm: 0.8,
        }
    }
}

/// How much of its length a connector may keep to fit.
const SHORTER: [f32; 4] = [1.0, 0.75, 0.5, 0.35];

impl Connectors {
    /// The least wall checked beside and past the parts of a socket away
    /// from the cut.
    const SKIN_MM: f32 = 0.55;
    /// How far pegs are rooted in their piece, and sockets cut past the
    /// plane so they open cleanly.
    const ROOT_MM: f32 = 0.5;

    pub(super) fn sanitized(self) -> Connectors {
        let finite =
            |v: f32, lo: f32, hi: f32, or: f32| if v.is_finite() { v.clamp(lo, hi) } else { or };
        let size_mm = finite(self.size_mm, 0.5, 50.0, 5.0);
        let c = Connectors {
            count: self.count.clamp(1, 12),
            size_mm,
            depth_mm: finite(self.depth_mm, 0.5, 100.0, 6.0),
            clearance_mm: finite(self.clearance_mm, 0.0, 2.0, 0.15),
            end_room_mm: finite(self.end_room_mm, 0.0, 5.0, 0.2),
            chamfer_mm: finite(self.chamfer_mm, 0.0, 3.0, 0.2).min(size_mm * 0.25),
            tip_ratio: finite(self.tip_ratio, 0.2, 1.0, 0.55),
            lip_mm: finite(self.lip_mm, 0.05, 2.0, 0.25).min(size_mm * 0.2),
            wall_mm: finite(self.wall_mm, 0.3, 10.0, 0.8),
            ..self
        };
        if c.kind == ConnectorKind::Magnet {
            // Magnets are round and straight.
            Connectors {
                shape: ConnectorShape::Round,
                design: ConnectorDesign::Straight,
                ..c
            }
        } else if c.shape == ConnectorShape::Sphere {
            // As long as it is wide: half of it stands out, or a whole
            // loose ball.
            Connectors {
                design: ConnectorDesign::Straight,
                chamfer_mm: 0.0,
                depth_mm: match c.kind {
                    ConnectorKind::Dowel => c.size_mm,
                    _ => c.size_mm * 0.5,
                },
                ..c
            }
        } else {
            c
        }
    }

    /// How far a connector's centre must stay from the edge of the cut.
    pub fn margin_mm(&self) -> f32 {
        let c = self.sanitized();
        c.shape
            .outer_radius(c.size_mm * 0.5 + c.clearance_mm + c.lip() + c.chamfer_mm)
            + c.wall_mm
    }

    /// Where the connectors of a cut with outline `segments` go when they
    /// are spread evenly, in the plane of the cut.
    pub fn spread(&self, segments: &[[Vec2; 2]]) -> Vec<Vec2> {
        let c = self.sanitized();
        let margin = c.margin_mm();
        connector_spots(segments, margin, margin * 2.0, c.count)
    }

    /// How far the lip of a snap peg stands out: past the room to fit, so
    /// it clicks.
    fn lip(&self) -> f32 {
        match self.design {
            ConnectorDesign::Snap => self.clearance_mm + self.lip_mm,
            _ => 0.0,
        }
    }

    /// How much deeper than its peg a socket goes.
    fn drop(&self) -> f32 {
        self.end_room_mm
    }

    /// The peg from the plane to its tip, `long` from it, or with `socket`
    /// the socket it goes in: ledges and bottom deeper by the end room and
    /// `extra`, so the pieces' faces meet first, and its mouth eased by the
    /// chamfer. A peg's tip is bevelled by the chamfer instead.
    fn profile(&self, long: f32, socket: bool, extra: f32) -> Levels {
        let drop = if socket { self.drop() + extra } else { 0.0 };
        let h = self.size_mm * 0.5;
        let end = long + drop;
        if self.shape == ConnectorShape::Sphere {
            const STEPS: usize = 16;
            return (0..=STEPS)
                .map(|k| {
                    let (up, out) = (PI * 0.5 * k as f32 / STEPS as f32).sin_cos();
                    (end * up, h * out)
                })
                .collect();
        }
        let mut out = match self.design {
            ConnectorDesign::Straight => vec![(0.0, h), (end, h)],
            ConnectorDesign::Tapered => {
                let tip = h * self.tip_ratio;
                vec![(0.0, h), (long, tip), (end, tip)]
            }
            ConnectorDesign::Stepped => {
                let (one, two) = (long * 0.4 + drop, long * 0.7 + drop);
                let (mid, tip) = (h * 0.75, h * 0.5);
                vec![
                    (0.0, h),
                    (one, h),
                    (one, mid),
                    (two, mid),
                    (two, tip),
                    (end, tip),
                ]
            }
            ConnectorDesign::Snap => {
                let lip = h + self.lip();
                vec![
                    (0.0, h),
                    (long * 0.6, h),
                    (long * 0.7, lip),
                    (long * 0.78, lip),
                    (long, h * 0.75),
                    (end, h * 0.75),
                ]
            }
        };
        // Two levels at one height draw nothing between them.
        out.dedup_by(|b, a| (b.0 - a.0).abs() < 1e-6 && (b.1 - a.1).abs() < 1e-6);
        let chamfer = self.chamfer_mm.min(h * 0.5);
        if chamfer > 0.0 && out.len() >= 2 {
            if socket {
                // The mouth flares out at 45°, as far in as the chamfer.
                let width = out[0].1;
                let deep = chamfer.min(out[1].0 * 0.5);
                if deep > 0.0 {
                    out[0] = (0.0, width + deep);
                    out.insert(1, (deep, width));
                }
            } else if self.kind != ConnectorKind::Magnet {
                // The tip's edge is taken off at 45°.
                let n = out.len();
                let (z, width) = out[n - 1];
                let bevel = chamfer.min((z - out[n - 2].0) * 0.5).min(width * 0.5);
                if bevel > 0.0 {
                    out[n - 1] = (z - bevel, width);
                    out.push((z, width - bevel));
                }
            }
        }
        out
    }

    /// Cuts the fingers of a snap peg: two slots crossing from near its
    /// root out past its tip, and at both ends of a loose pin.
    fn split_fingers(
        &self,
        peg: Solid,
        at: Vec2,
        levels: &[(f32, f32)],
    ) -> Result<Solid, CsgError> {
        if self.design != ConnectorDesign::Snap {
            return Ok(peg);
        }
        let width = (self.size_mm * 0.16).clamp(0.4, 2.0);
        // Well past the outline's corners: a slot ending on a corner leaves
        // the cut with faces that meet in a single line.
        let across = 2.0 * (self.shape.outer_radius(self.size_mm * 0.5 + self.lip()) + 1.0);
        let mut slots = Vec::new();
        for end in [levels[0].0, levels[levels.len() - 1].0] {
            // The root of a peg has no fingers.
            let widest = levels.iter().map(|l| l.1).fold(0.0, f32::max);
            let fingered = levels
                .iter()
                .any(|&(z, half)| half >= widest - 1e-4 && z * end > 0.0);
            if !fingered {
                continue;
            }
            let from = end * 0.25;
            let long = (end - from).abs() + 1.0;
            let mid = from + long * 0.5 * end.signum();
            for (x, y) in [(width, across), (across, width)] {
                slots.push(Solid(
                    Manifold::cube(
                        KVec3::new(f64::from(x), f64::from(y), f64::from(long)),
                        true,
                    )
                    .translate(KVec3::new(
                        f64::from(at.x),
                        f64::from(at.y),
                        f64::from(mid),
                    )),
                ));
            }
        }
        match Solid::union_all(slots, None)? {
            Some(slots) => peg.subtract(&slots, None),
            None => Ok(peg),
        }
    }

    /// How much of its length a connector at `spot` can keep with model
    /// left round its sockets. None when there is no room for it.
    fn kept(&self, bvh: &Bvh, frame: &Frame, spot: Vec3) -> Option<f32> {
        let c = self;
        let long = match c.kind {
            ConnectorKind::Dowel => c.depth_mm * 0.5,
            _ => c.depth_mm,
        };
        // The sides with a socket, which must not come through the skin.
        let sides: &[f32] = match (c.kind, c.flip) {
            (ConnectorKind::Plug, false) => &[1.0],
            (ConnectorKind::Plug, true) => &[-1.0],
            _ => &[1.0, -1.0],
        };
        SHORTER.into_iter().find(|&part| {
            let mut levels = c.profile(long * part, true, Connectors::SKIN_MM);
            // Just off the plane, where the piece's own face is.
            levels[0].0 = 0.03;
            sides.iter().all(|&side| {
                let turned;
                let levels = if side > 0.0 {
                    &levels
                } else {
                    turned = mirrored(&levels);
                    &turned
                };
                let grow = c.clearance_mm + Connectors::SKIN_MM;
                room_for(bvh, frame, c.shape, spot, levels, grow)
            })
        })
    }

    /// Whether one fits at `spot`, a place on the plane and a height from
    /// it, at its full length.
    pub(super) fn stands(&self, bvh: &Bvh, frame: &Frame, spot: Vec3) -> bool {
        self.sanitized().kept(bvh, frame, spot) == Some(1.0)
    }

    /// Where the connectors of a cut along `frame` would go, as the pegs,
    /// pins or magnets themselves standing across the plane: to show before
    /// cutting.
    pub fn preview(&self, segments: &[[Vec2; 2]], frame: &Frame, spots: &[Vec2]) -> Mesh {
        let c = self.sanitized();
        if c.kind == ConnectorKind::None {
            return Mesh::default();
        }
        init();
        let levels = match c.kind {
            ConnectorKind::Dowel => both_sides(&c.profile(c.depth_mm * 0.5, false, 0.0)),
            ConnectorKind::Magnet => both_sides(&c.profile(c.depth_mm, false, 0.0)),
            _ => {
                let peg = rooted(&c.profile(c.depth_mm, false, 0.0), Self::ROOT_MM);
                if c.flip { mirrored(&peg) } else { peg }
            }
        };
        let mut out = Mesh::default();
        let spread;
        let spots = if spots.is_empty() {
            spread = c.spread(segments);
            &spread
        } else {
            spots
        };
        for &spot in spots {
            if let Ok(body) = loft(c.shape, spot, &levels, 0.0) {
                out.append(&body.transformed(frame).to_mesh());
            }
        }
        out
    }
}

/// Whether the model is solid all round a connector standing at `at`, out
/// to `grow` past its sides.
fn room_for(
    bvh: &Bvh,
    frame: &Frame,
    shape: ConnectorShape,
    at: Vec3,
    levels: &[(f32, f32)],
    grow: f32,
) -> bool {
    let solid = |p: Vec2, z: f32| bvh.mostly_inside(frame.to_world(Vec3::new(p.x, p.y, at.z + z)));
    let middle = Vec2::new(at.x, at.y);
    levels.windows(2).all(|pair| {
        let ((z0, h0), (z1, h1)) = (pair[0], pair[1]);
        let steps = ((z1 - z0).abs() / 0.6).ceil().max(1.0) as usize;
        (0..=steps).all(|s| {
            let t = s as f32 / steps as f32;
            let z = z0 + (z1 - z0) * t;
            let half = h0 + (h1 - h0) * t;
            solid(middle, z)
                && shape
                    .outline(half, grow, 16)
                    .into_iter()
                    .all(|p| solid(middle + p, z))
        })
    })
}

/// The two pieces of a cut and anything to print with them.
pub struct CutPieces {
    /// The piece on the side the plane's normal points to.
    pub ahead: Mesh,
    pub behind: Mesh,
    /// Loose pins, standing on z = 0 round the origin.
    pub pins: Vec<Mesh>,
    /// Whether pegs stand out of the piece ahead, and of the one behind.
    pub pegged: [bool; 2],
    /// Connectors made, and how many were asked for.
    pub made: usize,
    pub wanted: usize,
    /// How many were made shorter than asked, to stay inside the model.
    pub shorter: usize,
}

/// Cuts a mesh on a plane and fits connectors across the cut, spread
/// evenly over it.
pub fn cut(
    mesh: &Mesh,
    frame: &Frame,
    connectors: &Connectors,
    cancel: Option<&CancelToken>,
) -> Result<CutPieces, CsgError> {
    cut_with(mesh, frame, connectors, &[], cancel)
}

/// Cuts a mesh on a plane and fits connectors at `spots`, points in the
/// plane of the cut, or spread evenly when there are none.
pub fn cut_with(
    mesh: &Mesh,
    frame: &Frame,
    connectors: &Connectors,
    spots: &[Vec2],
    cancel: Option<&CancelToken>,
) -> Result<CutPieces, CsgError> {
    // A mesh the exact cut cannot take, open or in tangled parts, is cut
    // face by face instead, without connectors.
    let Ok(solid) = Solid::from_mesh(mesh) else {
        return super::plane_cut_raw(mesh, frame, connectors, cancel);
    };
    let (ahead, behind) = match solid.split(frame, cancel) {
        Ok(pair) => pair,
        Err(CsgError::Cancelled) => return Err(CsgError::Cancelled),
        Err(_) => return super::plane_cut_raw(mesh, frame, connectors, cancel),
    };
    if ahead.is_empty() || behind.is_empty() {
        // The plane misses the model: there is nothing on one side.
        return Err(CsgError::Empty);
    }
    let segments = match connectors.kind {
        ConnectorKind::None => Vec::new(),
        _ => section(mesh, frame),
    };
    let flat = Seam {
        frame,
        segments: &segments,
        height: &|_| 0.0,
        uneven: 0.0,
    };
    join(mesh, [ahead, behind], &flat, connectors, spots, cancel)
}

/// A cut already made, for connectors to go across.
pub(super) struct Seam<'a> {
    pub frame: &'a Frame,
    /// The outline of the cut on the plane.
    pub segments: &'a [[Vec2; 2]],
    /// How far from the plane the cut lies at a point of it.
    pub height: &'a dyn Fn(Vec2) -> f32,
    /// The most that changes across a connector.
    pub uneven: f32,
}

/// Connectors worked out for a cut: what to add to its pieces and what to
/// take away.
#[derive(Default)]
pub(super) struct Fitted {
    /// For the piece behind the cut, or the one ahead when flipped.
    pub pegs: Vec<Solid>,
    /// For the piece ahead, and for the one behind.
    pub sockets: [Vec<Solid>; 2],
    pub pins: Vec<Mesh>,
    pub made: usize,
    pub wanted: usize,
    pub shorter: usize,
}

/// Fits connectors across a cut through the model in `bvh`. At `spots`, or
/// spread evenly over the cut when there are none.
pub(super) fn fit(
    bvh: &Bvh,
    seam: &Seam,
    connectors: &Connectors,
    spots: &[Vec2],
    cancel: Option<&CancelToken>,
) -> Result<Fitted, CsgError> {
    let c = connectors.sanitized();
    let frame = seam.frame;
    let wanted = match c.kind {
        ConnectorKind::None => 0,
        _ if !spots.is_empty() => spots.len(),
        _ => c.count,
    };
    let mut out = Fitted {
        wanted,
        ..Fitted::default()
    };
    if wanted > 0 {
        let flat = if spots.is_empty() {
            c.spread(seam.segments)
        } else {
            spots.to_vec()
        };
        let spots: Vec<Vec3> = flat
            .into_iter()
            .map(|p| p.extend((seam.height)(p)))
            .collect();
        let long = match c.kind {
            ConnectorKind::Dowel => c.depth_mm * 0.5,
            _ => c.depth_mm,
        };
        let stopped = || cancel.is_some_and(CancelToken::is_cancelled);
        let keeps = |spot: Vec3| (!stopped()).then(|| c.kept(bvh, frame, spot)).flatten();
        let mut fitted: Vec<(Vec3, f32)> = spots
            .iter()
            .filter_map(|&spot| keeps(spot).map(|part| (spot, part)))
            // A magnet is as tall as it is.
            .filter(|&(_, part)| c.kind != ConnectorKind::Magnet || part == 1.0)
            .collect();
        if stopped() {
            return Err(CsgError::Cancelled);
        }
        if c.kind == ConnectorKind::Dowel {
            // Loose pins must all be the same, or nobody could tell which
            // goes where.
            let least = fitted.iter().map(|f| f.1).fold(1.0, f32::min);
            for f in &mut fitted {
                f.1 = least;
            }
        }
        // Roots reach through an uneven cut into the solid behind it.
        let root = Connectors::ROOT_MM + seam.uneven;
        let place = |levels: &[(f32, f32)], grow: f32, spot: Vec3| -> Result<Solid, CsgError> {
            let levels: Levels = levels.iter().map(|&(z, h)| (z + spot.z, h)).collect();
            Ok(loft(c.shape, Vec2::new(spot.x, spot.y), &levels, grow)?.transformed(frame))
        };
        for &(spot, part) in &fitted {
            let long = long * part;
            out.shorter += usize::from(part < 1.0);
            let peg = c.profile(long, false, 0.0);
            let socket = rooted(&c.profile(long, true, 0.0), root);
            match c.kind {
                ConnectorKind::Plug => {
                    let at = Vec2::new(spot.x, spot.y);
                    let mut peg = rooted(&peg, root);
                    if c.flip {
                        peg = mirrored(&peg);
                    }
                    let solid = c.split_fingers(loft(c.shape, at, &peg, 0.0)?, at, &peg)?;
                    out.pegs.push(
                        solid
                            .moved(KVec3::new(0.0, 0.0, f64::from(spot.z)))
                            .transformed(frame),
                    );
                    if c.flip {
                        out.sockets[1].push(place(&mirrored(&socket), c.clearance_mm, spot)?);
                    } else {
                        out.sockets[0].push(place(&socket, c.clearance_mm, spot)?);
                    }
                }
                ConnectorKind::Dowel | ConnectorKind::Magnet => {
                    out.sockets[0].push(place(&socket, c.clearance_mm, spot)?);
                    out.sockets[1].push(place(&mirrored(&socket), c.clearance_mm, spot)?);
                    if c.kind == ConnectorKind::Dowel {
                        let levels = both_sides(&peg);
                        let body = loft(c.shape, Vec2::ZERO, &levels, 0.0)?;
                        let pin = c.split_fingers(body, Vec2::ZERO, &levels)?;
                        out.pins
                            .push(pin.moved(KVec3::new(0.0, 0.0, f64::from(long))).to_mesh());
                    }
                }
                ConnectorKind::None => {}
            }
        }
        out.made = fitted.len();
    }
    Ok(out)
}

/// Fits connectors between two pieces that are cut apart: the one ahead of
/// the cut and the one behind it.
fn join(
    mesh: &Mesh,
    [mut ahead, mut behind]: [Solid; 2],
    seam: &Seam,
    connectors: &Connectors,
    spots: &[Vec2],
    cancel: Option<&CancelToken>,
) -> Result<CutPieces, CsgError> {
    let mut done = Fitted::default();
    if connectors.kind != ConnectorKind::None {
        let bvh = Bvh::build(&mesh.vertices, &mesh.indices);
        done = fit(&bvh, seam, connectors, spots, cancel)?;
    }
    let mut pegged = [false; 2];
    if let Some(pegs) = Solid::union_all(done.pegs, cancel)? {
        if connectors.flip {
            ahead = ahead.union(&pegs, cancel)?;
        } else {
            behind = behind.union(&pegs, cancel)?;
        }
        pegged[usize::from(!connectors.flip)] = true;
    }
    let [sockets_ahead, sockets_behind] = done.sockets;
    if let Some(sockets) = Solid::union_all(sockets_ahead, cancel)? {
        ahead = ahead.subtract(&sockets, cancel)?;
    }
    if let Some(sockets) = Solid::union_all(sockets_behind, cancel)? {
        behind = behind.subtract(&sockets, cancel)?;
    }
    Ok(CutPieces {
        ahead: ahead.to_mesh(),
        behind: behind.to_mesh(),
        pins: done.pins,
        pegged,
        made: done.made,
        wanted: done.wanted,
        shorter: done.shorter,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::box_mesh;

    fn closed(mesh: &Mesh) -> bool {
        let mut m = mesh.clone();
        m.weld(1e-5);
        m.health().closed()
    }

    /// Two pieces of a 30 mm cube with one connector through the middle.
    fn cut_cube(c: Connectors) -> CutPieces {
        let block = box_mesh([0.0; 3], [30.0; 3]);
        let frame = Frame::new(Vec3::splat(15.0), Vec3::Z);
        cut(&block, &frame, &c, None).unwrap()
    }

    #[test]
    fn every_shape_and_design_fits_its_socket_without_touching() {
        for shape in ConnectorShape::CONNECTORS {
            for design in ConnectorDesign::ALL {
                for kind in [ConnectorKind::Plug, ConnectorKind::Dowel] {
                    let c = Connectors {
                        kind,
                        shape,
                        design,
                        count: 1,
                        size_mm: 6.0,
                        depth_mm: 8.0,
                        clearance_mm: 0.2,
                        flip: false,
                        ..Connectors::default()
                    };
                    let what = format!("{} {} {}", shape.label(), design.label(), kind.label());
                    let long = match (shape, kind) {
                        (ConnectorShape::Sphere, _) => 3.0,
                        (_, ConnectorKind::Plug) => 8.0,
                        _ => 4.0,
                    };
                    let pieces = cut_cube(c);
                    assert_eq!((pieces.made, pieces.shorter), (1, 0), "{what}");
                    assert!(closed(&pieces.ahead) && closed(&pieces.behind), "{what}");
                    // Put back together, the pieces only touch at the cut.
                    let ahead = Solid::from_mesh(&pieces.ahead).unwrap();
                    let reach = match pieces.pins.first() {
                        Some(pin) => {
                            assert!(closed(pin), "{what}");
                            let mut pin = pin.clone();
                            pin.translate([15.0, 15.0, 15.0 - long]);
                            let pin = Solid::from_mesh(&pin).unwrap();
                            let behind = Solid::from_mesh(&pieces.behind).unwrap();
                            let shared = behind.intersect(&pin, None).unwrap().volume()
                                + ahead.intersect(&pin, None).unwrap().volume();
                            assert!(shared < 0.01, "{what}: {shared} mm³ in the same place");
                            pin.to_mesh().bounds().unwrap().1[2]
                        }
                        None => {
                            let behind = Solid::from_mesh(&pieces.behind).unwrap();
                            let shared = ahead.intersect(&behind, None).unwrap().volume();
                            assert!(shared < 0.01, "{what}: {shared} mm³ in the same place");
                            pieces.behind.bounds().unwrap().1[2]
                        }
                    };
                    // And the peg is a real one, all the way in.
                    assert!((reach - 15.0 - long).abs() < 1e-3, "{what}: {reach}");
                }
            }
        }
    }

    #[test]
    fn connectors_go_where_they_are_put_and_not_through_the_edge() {
        let c = Connectors {
            kind: ConnectorKind::Plug,
            count: 1,
            ..Connectors::default()
        };
        let block = box_mesh([0.0; 3], [30.0; 3]);
        let frame = Frame::new(Vec3::splat(15.0), Vec3::Z);
        // Three in the middle of the face, and one on its very edge.
        let spots = [
            Vec2::new(-6.0, 0.0),
            Vec2::new(6.0, 0.0),
            Vec2::new(0.0, 7.0),
            Vec2::new(14.8, 0.0),
        ];
        let pieces = cut_with(&block, &frame, &c, &spots, None).unwrap();
        assert_eq!((pieces.made, pieces.wanted), (3, 4));
        // Each peg stands where it was put: the lower piece reaches up past
        // the cut there and nowhere else.
        let high: Vec<Vec3> = pieces
            .behind
            .vertices
            .iter()
            .map(|v| Vec3::from_array(*v))
            .filter(|v| v.z > 16.0)
            .collect();
        for spot in &spots[..3] {
            let at = Vec2::new(15.0 + spot.x, 15.0 + spot.y);
            assert!(
                high.iter().any(|v| Vec2::new(v.x, v.y).distance(at) < 3.0),
                "no peg at {spot}"
            );
        }
        assert!(
            high.iter().all(|v| v.x < 27.0),
            "a peg went through the edge"
        );
    }

    #[test]
    fn the_fit_settings_shape_the_peg_and_its_socket() {
        let c = Connectors {
            kind: ConnectorKind::Plug,
            design: ConnectorDesign::Tapered,
            size_mm: 6.0,
            chamfer_mm: 0.4,
            end_room_mm: 0.5,
            tip_ratio: 0.5,
            ..Connectors::default()
        }
        .sanitized();
        let peg = c.profile(8.0, false, 0.0);
        let socket = c.profile(8.0, true, 0.0);
        // The socket's mouth is eased by the chamfer and it goes deeper by
        // the end room; the peg's tip is bevelled and narrows to half.
        assert!((socket[0].1 - (3.0 + 0.4)).abs() < 1e-4, "{socket:?}");
        assert!((socket.last().unwrap().0 - 8.5).abs() < 1e-4, "{socket:?}");
        assert!((peg.last().unwrap().0 - 8.0).abs() < 1e-4, "{peg:?}");
        assert!(peg.last().unwrap().1 < 1.5, "{peg:?}");
        assert!(
            peg.iter()
                .any(|&(z, w)| (z - 7.6).abs() < 1e-3 && (w - 1.5).abs() < 0.05)
        );
        // And the pieces still go together without touching.
        let pieces = cut_cube(Connectors { count: 1, ..c });
        let shared = Solid::from_mesh(&pieces.ahead)
            .unwrap()
            .intersect(&Solid::from_mesh(&pieces.behind).unwrap(), None)
            .unwrap()
            .volume();
        assert!(shared < 0.01, "{shared} mm³ in the same place");
    }

    #[test]
    fn a_snap_pegs_lip_is_wider_than_the_mouth_of_its_socket() {
        let c = Connectors {
            kind: ConnectorKind::Plug,
            design: ConnectorDesign::Snap,
            count: 1,
            ..Connectors::default()
        };
        let pieces = cut_cube(c);
        // Pulled half way out, the lip is in the mouth and pushes on it.
        let mut pulled = pieces.behind.clone();
        pulled.translate([0.0, 0.0, -3.0]);
        let shared = Solid::from_mesh(&pieces.ahead)
            .unwrap()
            .intersect(&Solid::from_mesh(&pulled).unwrap(), None)
            .unwrap()
            .volume();
        assert!(shared > 0.2, "comes out without a click: {shared}");
    }

    #[test]
    fn pegs_go_on_the_other_piece_when_turned_round() {
        let c = Connectors {
            kind: ConnectorKind::Plug,
            count: 1,
            flip: true,
            ..Connectors::default()
        };
        let pieces = cut_cube(c);
        assert_eq!(pieces.pegged, [true, false]);
        let (lo, _) = pieces.ahead.bounds().unwrap();
        assert!((lo[2] - 9.0).abs() < 1e-3, "{}", lo[2]);
        let other = cut_cube(Connectors { flip: false, ..c });
        assert_eq!(other.pegged, [false, true]);
    }

    #[test]
    fn magnets_get_a_pocket_each_side_and_no_pins() {
        let pieces = cut_cube(Connectors {
            kind: ConnectorKind::Magnet,
            shape: ConnectorShape::Hex,
            count: 1,
            size_mm: 5.0,
            depth_mm: 2.0,
            clearance_mm: 0.1,
            ..Connectors::default()
        });
        assert!(pieces.pins.is_empty());
        assert_eq!(pieces.pegged, [false, false]);
        let pocket = PI * 2.6 * 2.6 * 2.2;
        for piece in [&pieces.ahead, &pieces.behind] {
            let taken = 13500.0 - piece.volume_mm3();
            assert!((taken - pocket).abs() < 1.0, "{taken} vs {pocket}");
        }
    }

    #[test]
    fn a_connector_never_comes_out_through_the_skin() {
        // A roof: 20 mm wide at the bottom, closing to a ridge 18 mm up.
        let roof = Mesh {
            vertices: vec![
                [0.0, 0.0, 0.0],
                [40.0, 0.0, 0.0],
                [40.0, 20.0, 0.0],
                [0.0, 20.0, 0.0],
                [0.0, 10.0, 18.0],
                [40.0, 10.0, 18.0],
            ],
            indices: vec![
                0, 2, 1, 0, 3, 2, 0, 1, 5, 0, 5, 4, 1, 2, 5, 2, 3, 4, 2, 4, 5, 3, 0, 4,
            ],
        };
        assert!(closed(&roof) && roof.signed_volume_mm3() > 0.0);
        let frame = Frame::new(Vec3::new(20.0, 10.0, 6.0), Vec3::Z);
        let c = Connectors {
            kind: ConnectorKind::Plug,
            count: 2,
            size_mm: 4.0,
            depth_mm: 12.0,
            ..Connectors::default()
        };
        let pieces = cut(&roof, &frame, &c, None).unwrap();
        assert!(pieces.made > 0 && pieces.shorter == pieces.made);
        // The pegs stay inside the roof as it was, and so do the sockets:
        // the piece above is as tall as before.
        let whole = Solid::from_mesh(&roof).unwrap();
        let outside = Solid::from_mesh(&pieces.behind)
            .unwrap()
            .subtract(&whole, None)
            .unwrap();
        assert!(outside.volume() < 0.01, "{} mm³ outside", outside.volume());
        let (_, top) = pieces.ahead.bounds().unwrap();
        assert!((top[2] - 18.0).abs() < 1e-3);
        // Where nothing fits, nothing is made.
        let high = Frame::new(Vec3::new(20.0, 10.0, 14.0), Vec3::Z);
        let pieces = cut(&roof, &high, &c, None).unwrap();
        assert_eq!((pieces.made, pieces.wanted), (0, 2));
    }

    #[test]
    fn every_shape_is_as_wide_as_asked() {
        // From the middle to the nearest side is half the size, or half
        // that to the flat of a D.
        for shape in ConnectorShape::CONNECTORS {
            let points = shape.outline(3.0, 0.0, 64);
            let n = points.len();
            let nearest = (0..n)
                .map(|k| {
                    let (a, b) = (points[k], points[(k + 1) % n]);
                    let t = (-a.dot(b - a) / (b - a).length_squared()).clamp(0.0, 1.0);
                    (a + (b - a) * t).length()
                })
                .fold(f32::MAX, f32::min);
            let expect = if shape == ConnectorShape::DShape {
                1.5
            } else {
                3.0
            };
            assert!(
                (nearest - expect).abs() < 0.02,
                "{}: {nearest}",
                shape.label()
            );
        }
    }
}
