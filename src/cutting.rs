//! Cutting a model into many pieces: on a grid of planes, into wedges round
//! an axis, or into pieces that each fit the printer. Every cut can carry
//! connectors, each piece gets a number and the side to write it on, and
//! the cuts are kept as a tree so the pieces can be put back together in
//! the reverse of the order they came apart.

use crate::csg::{self, CancelToken, ConnectorKind, Connectors, CsgError, Frame};
use crate::mesh::Mesh;
use glam::{Vec2, Vec3};
use serde::{Deserialize, Serialize};

/// An axis of the plate.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Axis {
    X,
    Y,
    #[default]
    Z,
}

impl Axis {
    pub const ALL: [Axis; 3] = [Axis::X, Axis::Y, Axis::Z];

    pub fn label(self) -> &'static str {
        match self {
            Axis::X => "X",
            Axis::Y => "Y",
            Axis::Z => "Z",
        }
    }

    pub fn unit(self) -> Vec3 {
        match self {
            Axis::X => Vec3::X,
            Axis::Y => Vec3::Y,
            Axis::Z => Vec3::Z,
        }
    }

    fn index(self) -> usize {
        match self {
            Axis::X => 0,
            Axis::Y => 1,
            Axis::Z => 2,
        }
    }

    /// The two axes across this one, in turn.
    fn across(self) -> (Vec3, Vec3) {
        match self {
            Axis::X => (Vec3::Y, Vec3::Z),
            Axis::Y => (Vec3::Z, Vec3::X),
            Axis::Z => (Vec3::X, Vec3::Y),
        }
    }
}

/// Planes square to each axis, the model cut into this many sections
/// along each. Staggered, each layer along Z has its planes across X and Y
/// moved half a section, like bricks, so no seam runs straight through.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct GridCut {
    pub sections: [u32; 3],
    #[serde(default)]
    pub stagger: bool,
}

impl Default for GridCut {
    fn default() -> Self {
        GridCut {
            sections: [2, 2, 1],
            stagger: false,
        }
    }
}

/// Wedges round an axis through the model, the first plane turned by
/// `start_deg`. `centre` moves the axis across the model, as a share of
/// its size along each of the two axes across it: 0 is the middle.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct RadialCut {
    pub pieces: u32,
    pub axis: Axis,
    #[serde(default)]
    pub start_deg: f32,
    #[serde(default)]
    pub centre: [f32; 2],
}

impl Default for RadialCut {
    fn default() -> Self {
        RadialCut {
            pieces: 4,
            axis: Axis::Z,
            start_deg: 0.0,
            centre: [0.0, 0.0],
        }
    }
}

/// Cut until every piece fits a printer of this size, turned whichever
/// way it fits best, with `margin_mm` to spare on each side.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct FitCut {
    pub volume: [f32; 3],
    #[serde(default = "default_margin")]
    pub margin_mm: f32,
}

fn default_margin() -> f32 {
    2.0
}

/// One piece of a model cut apart.
#[derive(Clone, Debug)]
pub struct Part {
    pub mesh: Mesh,
    /// Its number, from 1, bottom to top, front to back, left to right.
    pub number: usize,
    /// The roomiest of its cut faces to write the number on: a point on
    /// it, the way it faces out of the piece, and how tall the number can
    /// be there.
    pub face: Option<(Vec3, Vec3, f32)>,
}

/// A model cut into pieces.
#[derive(Clone, Debug, Default)]
pub struct Split {
    pub parts: Vec<Part>,
    /// Loose pins for the cuts that take them, standing on z = 0.
    pub pins: Vec<Mesh>,
    /// How to put the pieces back together, one step a line.
    pub sequence: Vec<String>,
    /// Connectors made, and how many were asked for.
    pub made: usize,
    pub wanted: usize,
}

/// Most pieces a cut may make: past this it stops and says so.
pub const MOST_PIECES: usize = 400;

/// A piece being cut, where it sits in the tree of cuts, and the cut faces
/// it has: a point on each plane and the way it faces out of the piece.
struct Piece {
    mesh: Mesh,
    node: usize,
    faces: Vec<(Vec3, Vec3)>,
}

/// Keeps the pieces and the tree of cuts as they are made.
struct Cutter<'a> {
    pieces: Vec<Piece>,
    /// Each node's two halves, once it is cut.
    children: Vec<Option<(usize, usize)>>,
    /// The cuts in the order they were made: which node they cut.
    order: Vec<usize>,
    connectors: Connectors,
    pins: Vec<Mesh>,
    made: usize,
    wanted: usize,
    cancel: Option<&'a CancelToken>,
}

impl<'a> Cutter<'a> {
    fn new(mesh: &Mesh, connectors: &Connectors, cancel: Option<&'a CancelToken>) -> Self {
        Cutter {
            pieces: vec![Piece {
                mesh: mesh.clone(),
                node: 0,
                faces: Vec::new(),
            }],
            children: vec![None],
            order: Vec::new(),
            connectors: *connectors,
            pins: Vec::new(),
            made: 0,
            wanted: 0,
            cancel,
        }
    }

    /// Cuts piece `i` on `frame`. True when it was cut in two; a plane
    /// that misses it leaves it be.
    fn cut(&mut self, i: usize, frame: &Frame) -> Result<bool, CsgError> {
        if !crosses(&self.pieces[i].mesh, frame) {
            return Ok(false);
        }
        let done = match csg::cut(&self.pieces[i].mesh, frame, &self.connectors, self.cancel) {
            Ok(done) => done,
            Err(CsgError::Empty) => return Ok(false),
            Err(err) => return Err(err),
        };
        if done.ahead.indices.is_empty() || done.behind.indices.is_empty() {
            return Ok(false);
        }
        self.made += done.made;
        self.wanted += done.wanted;
        self.pins.extend(done.pins);
        let parent = self.pieces[i].node;
        let (a, b) = (self.children.len(), self.children.len() + 1);
        self.children.push(None);
        self.children.push(None);
        self.children[parent] = Some((a, b));
        self.order.push(parent);
        let faces = std::mem::take(&mut self.pieces[i].faces);
        // The piece ahead of the plane faces back along its normal there.
        let mut ahead_faces = faces.clone();
        ahead_faces.push((frame.origin, -frame.normal));
        let mut behind_faces = faces;
        behind_faces.push((frame.origin, frame.normal));
        self.pieces[i] = Piece {
            mesh: done.behind,
            node: b,
            faces: behind_faces,
        };
        self.pieces.push(Piece {
            mesh: done.ahead,
            node: a,
            faces: ahead_faces,
        });
        Ok(true)
    }

    /// Cuts every piece the plane crosses.
    fn cut_all(&mut self, frame: &Frame) -> Result<(), CsgError> {
        let n = self.pieces.len();
        for i in 0..n {
            if self.pieces.len() >= MOST_PIECES {
                break;
            }
            self.cut(i, frame)?;
        }
        Ok(())
    }

    /// Numbers the pieces, finds where to write each number, and lists the
    /// order to put them together.
    fn finish(self) -> Split {
        let Cutter {
            pieces,
            children,
            order,
            connectors,
            pins,
            made,
            wanted,
            ..
        } = self;
        // Bottom to top, front to back, left to right, to the millimetre.
        let mut by_place: Vec<(i64, i64, i64, usize)> = pieces
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let (lo, _) = p.mesh.bounds().unwrap_or(([0.0; 3], [0.0; 3]));
                (
                    lo[2].round() as i64,
                    lo[1].round() as i64,
                    lo[0].round() as i64,
                    i,
                )
            })
            .collect();
        by_place.sort();
        let mut number_of_node = vec![0usize; children.len()];
        let mut parts = Vec::with_capacity(pieces.len());
        let mut numbered: Vec<(usize, Piece)> = Vec::new();
        let mut pieces: Vec<Option<Piece>> = pieces.into_iter().map(Some).collect();
        for (n, &(_, _, _, i)) in by_place.iter().enumerate() {
            if let Some(p) = pieces[i].take() {
                number_of_node[p.node] = n + 1;
                numbered.push((n + 1, p));
            }
        }
        for (number, piece) in numbered {
            let face = number_spot(&piece.mesh, &piece.faces, &connectors);
            parts.push(Part {
                mesh: piece.mesh,
                number,
                face,
            });
        }
        // The pieces under each node of the tree.
        fn leaves(
            node: usize,
            children: &[Option<(usize, usize)>],
            number: &[usize],
        ) -> Vec<usize> {
            match children[node] {
                Some((a, b)) => {
                    let mut out = leaves(a, children, number);
                    out.extend(leaves(b, children, number));
                    out.sort_unstable();
                    out
                }
                None => vec![number[node]],
            }
        }
        let sequence = order
            .iter()
            .rev()
            .filter_map(|&node| children[node])
            .map(|(a, b)| {
                let (mut one, mut other) = (
                    leaves(a, &children, &number_of_node),
                    leaves(b, &children, &number_of_node),
                );
                if one.first() > other.first() {
                    std::mem::swap(&mut one, &mut other);
                }
                format!("Join {} to {}", names(&one), names(&other))
            })
            .collect();
        Split {
            parts,
            pins,
            sequence,
            made,
            wanted,
        }
    }
}

/// A list of part numbers as words: "part 3", "parts 1 and 2", "parts 1 to 4".
fn names(numbers: &[usize]) -> String {
    match numbers {
        [] => "nothing".into(),
        [one] => format!("part {one}"),
        [a, b] => format!("parts {a} and {b}"),
        _ => {
            let run = numbers.windows(2).all(|w| w[1] == w[0] + 1);
            if run {
                format!("parts {} to {}", numbers[0], numbers[numbers.len() - 1])
            } else {
                let (last, rest) = numbers.split_last().unwrap_or((&0, &[]));
                let rest: Vec<String> = rest.iter().map(usize::to_string).collect();
                format!("parts {} and {last}", rest.join(", "))
            }
        }
    }
}

/// The mesh has corners on both sides of the plane.
fn crosses(mesh: &Mesh, frame: &Frame) -> bool {
    let (mut ahead, mut behind) = (false, false);
    for v in &mesh.vertices {
        let z = frame.to_plane(Vec3::from_array(*v)).z;
        ahead |= z > 1e-4;
        behind |= z < -1e-4;
        if ahead && behind {
            return true;
        }
    }
    false
}

/// Where to write a piece's number: the spot on its cut faces furthest
/// from their edges and from any connector, with the number's height.
fn number_spot(
    mesh: &Mesh,
    faces: &[(Vec3, Vec3)],
    connectors: &Connectors,
) -> Option<(Vec3, Vec3, f32)> {
    let mut best: Option<(f32, Vec3, Vec3)> = None;
    for &(origin, outward) in faces {
        // A frame whose normal points into the piece, so the section is
        // taken just inside it.
        let frame = Frame::new(origin - outward * 0.01, outward);
        let segments = csg::section(mesh, &frame);
        if segments.len() < 3 {
            continue;
        }
        let spots = if connectors.kind == ConnectorKind::None {
            Vec::new()
        } else {
            let margin = connectors.margin_mm();
            csg::connector_spots(&segments, margin, margin * 2.0, connectors.count)
        };
        let reach = connectors.margin_mm();
        let (mut lo, mut hi) = (Vec2::splat(f32::MAX), Vec2::splat(f32::MIN));
        for [a, b] in &segments {
            lo = lo.min(a.min(*b));
            hi = hi.max(a.max(*b));
        }
        let size = hi - lo;
        let steps = 24;
        for j in 0..=steps {
            for i in 0..=steps {
                let p = lo + size * Vec2::new(i as f32, j as f32) / steps as f32;
                if !csg::inside(p, &segments) {
                    continue;
                }
                let mut room = csg::distance_to_edge(p, &segments);
                for s in &spots {
                    room = room.min((p - *s).length() - reach);
                }
                if best.is_none_or(|(r, _, _)| room > r) {
                    best = Some((room, frame.to_world(Vec3::new(p.x, p.y, 0.0)), outward));
                }
            }
        }
    }
    let (room, at, outward) = best?;
    // A number about as tall as the room round it, within reason.
    let height = (room * 1.2).clamp(0.0, 12.0);
    (height >= 2.0).then_some((at + outward * 0.01, outward, height))
}

/// Cuts on a grid of planes square to the axes.
pub fn grid(
    mesh: &Mesh,
    grid: &GridCut,
    connectors: &Connectors,
    cancel: Option<&CancelToken>,
) -> Result<Split, CsgError> {
    let (lo, hi) = mesh.bounds().ok_or(CsgError::Empty)?;
    let (lo, hi) = (Vec3::from_array(lo), Vec3::from_array(hi));
    let size = hi - lo;
    let n = grid.sections.map(|s| s.clamp(1, 20));
    let mut cutter = Cutter::new(mesh, connectors, cancel);
    // Layers along Z first, so a staggered grid can move each layer's
    // other planes.
    for k in 1..n[2] {
        let z = lo.z + size.z * k as f32 / n[2] as f32;
        cutter.cut_all(&Frame::new(Vec3::new(lo.x, lo.y, z), Vec3::Z))?;
    }
    let layer = |p: &Piece| {
        let (plo, phi) = p.mesh.bounds().unwrap_or(([0.0; 3], [0.0; 3]));
        let mid = (plo[2] + phi[2]) * 0.5;
        ((mid - lo.z) / size.z.max(1e-6) * n[2] as f32).floor() as i64
    };
    for (axis, normal) in [(0usize, Vec3::X), (1, Vec3::Y)] {
        if n[axis] < 2 {
            continue;
        }
        let step = size[axis] / n[axis] as f32;
        let count = cutter.pieces.len();
        for i in 0..count {
            let shift = if grid.stagger && layer(&cutter.pieces[i]).rem_euclid(2) == 1 {
                0.5
            } else {
                0.0
            };
            // A staggered layer has its planes half a section along, so
            // one more plane fits in it.
            let planes: Vec<f32> = if shift > 0.0 {
                (0..n[axis]).map(|j| (j as f32 + 0.5) * step).collect()
            } else {
                (1..n[axis]).map(|j| j as f32 * step).collect()
            };
            // Every piece the cuts of this one make is cut by the next
            // plane too.
            let mut mine = vec![i];
            for offset in planes {
                let mut at = lo;
                at[axis] += offset;
                let frame = Frame::new(at, normal);
                let mut next = Vec::new();
                for &p in &mine {
                    let before = cutter.pieces.len();
                    if cutter.pieces.len() < MOST_PIECES && cutter.cut(p, &frame)? {
                        next.push(before);
                    }
                    next.push(p);
                }
                mine = next;
            }
        }
    }
    Ok(cutter.finish())
}

/// Cuts into wedges round an axis.
pub fn radial(
    mesh: &Mesh,
    radial: &RadialCut,
    connectors: &Connectors,
    cancel: Option<&CancelToken>,
) -> Result<Split, CsgError> {
    let (lo, hi) = mesh.bounds().ok_or(CsgError::Empty)?;
    let (lo, hi) = (Vec3::from_array(lo), Vec3::from_array(hi));
    let middle = (lo + hi) * 0.5;
    let size = hi - lo;
    let axis = radial.axis.unit();
    let (e1, e2) = radial.axis.across();
    let centre = middle
        + e1 * radial.centre[0] * size.dot(e1).abs()
        + e2 * radial.centre[1] * size.dot(e2).abs();
    let n = radial.pieces.clamp(1, 36);
    let mut cutter = Cutter::new(mesh, connectors, cancel);
    if n < 2 {
        return Ok(cutter.finish());
    }
    let start = radial.start_deg.to_radians();
    let normal_at = |angle: f32| {
        let dir = e1 * angle.cos() + e2 * angle.sin();
        axis.cross(dir)
    };
    if n % 2 == 0 {
        // Whole planes through the axis, each cutting every piece it
        // crosses, so each cut can carry connectors.
        for k in 0..n / 2 {
            let angle = start + std::f32::consts::TAU * k as f32 / n as f32;
            cutter.cut_all(&Frame::new(centre, normal_at(angle)))?;
        }
        return Ok(cutter.finish());
    }
    // An odd number: each wedge is what lies between its two planes.
    // Whole planes would cut the wedge across the axis in two, so these
    // cuts go without connectors.
    let plain = Connectors {
        kind: ConnectorKind::None,
        ..*connectors
    };
    let solid = csg::Solid::from_mesh(mesh)?;
    let mut wedges = Vec::new();
    for k in 0..n {
        let a0 = start + std::f32::consts::TAU * k as f32 / n as f32;
        let a1 = start + std::f32::consts::TAU * (k + 1) as f32 / n as f32;
        // Ahead of the first plane, behind the second.
        let (ahead, _) = solid.split(&Frame::new(centre, normal_at(a0)), cancel)?;
        let (_, wedge) = ahead.split(&Frame::new(centre, normal_at(a1)), cancel)?;
        if !wedge.is_empty() {
            wedges.push((
                wedge.to_mesh(),
                vec![(centre, -normal_at(a0)), (centre, normal_at(a1))],
            ));
        }
    }
    let mut split = Split::default();
    let count = wedges.len();
    for (i, (mesh, faces)) in wedges.into_iter().enumerate() {
        let face = number_spot(&mesh, &faces, &plain);
        split.parts.push(Part {
            mesh,
            number: i + 1,
            face,
        });
    }
    if count > 1 {
        split.sequence.push(format!(
            "Join {} round the axis",
            names(&(1..=count).collect::<Vec<_>>())
        ));
    }
    Ok(split)
}

/// Cuts until every piece fits the printer.
pub fn fit(
    mesh: &Mesh,
    fit: &FitCut,
    connectors: &Connectors,
    cancel: Option<&CancelToken>,
) -> Result<Split, CsgError> {
    let margin = fit.margin_mm.clamp(0.0, 20.0);
    let mut room = fit.volume.map(|v| (v - 2.0 * margin).max(1.0));
    room.sort_by(|a, b| b.total_cmp(a));
    let mut cutter = Cutter::new(mesh, connectors, cancel);
    // Pieces that still need cutting.
    let mut todo = vec![0usize];
    while let Some(i) = todo.pop() {
        if cutter.pieces.len() >= MOST_PIECES {
            break;
        }
        let Some((lo, hi)) = cutter.pieces[i].mesh.bounds() else {
            continue;
        };
        let size = Vec3::from_array(hi) - Vec3::from_array(lo);
        let mut dims = [(size.x, 0usize), (size.y, 1), (size.z, 2)];
        dims.sort_by(|a, b| b.0.total_cmp(&a.0));
        // Turned so its longest side lies along the printer's longest,
        // how far each side is over.
        let (worst, ratio) = dims
            .iter()
            .zip(room)
            .map(|(&(d, axis), r)| (axis, d / r))
            .fold((0, 0.0f32), |best, (axis, ratio)| {
                if ratio > best.1 { (axis, ratio) } else { best }
            });
        if ratio <= 1.0 + 1e-4 {
            continue;
        }
        // Into as many even pieces along that side as it takes, the first
        // cut nearest the middle.
        let k = ratio.ceil().max(2.0);
        let share = (k / 2.0).floor() / k;
        let mut at = Vec3::from_array(lo);
        at[worst] += size[worst] * share;
        let mut normal = Vec3::ZERO;
        normal[worst] = 1.0;
        let before = cutter.pieces.len();
        if cutter.cut(i, &Frame::new(at, normal))? {
            todo.push(i);
            todo.push(before);
        }
    }
    Ok(cutter.finish())
}

/// The planes a grid cut uses, for a preview: each with the heights it
/// cuts between when it serves only one staggered layer.
pub fn grid_planes(lo: Vec3, hi: Vec3, grid: &GridCut) -> Vec<(Frame, Option<(f32, f32)>)> {
    let size = hi - lo;
    let n = grid.sections.map(|s| s.clamp(1, 20));
    let mut out = Vec::new();
    for k in 1..n[2] {
        let z = lo.z + size.z * k as f32 / n[2] as f32;
        out.push((Frame::new(Vec3::new(lo.x, lo.y, z), Vec3::Z), None));
    }
    for (axis, normal) in [(0usize, Vec3::X), (1, Vec3::Y)] {
        if n[axis] < 2 {
            continue;
        }
        let step = size[axis] / n[axis] as f32;
        for layer in 0..n[2] {
            let (z0, z1) = (
                lo.z + size.z * layer as f32 / n[2] as f32,
                lo.z + size.z * (layer + 1) as f32 / n[2] as f32,
            );
            let shifted = grid.stagger && layer % 2 == 1;
            let offsets: Vec<f32> = if shifted {
                (0..n[axis]).map(|j| (j as f32 + 0.5) * step).collect()
            } else {
                (1..n[axis]).map(|j| j as f32 * step).collect()
            };
            for offset in offsets {
                let mut at = lo;
                at[axis] += offset;
                let range = (grid.stagger && n[2] > 1).then_some((z0, z1));
                out.push((Frame::new(at, normal), range));
            }
            if !grid.stagger {
                break;
            }
        }
    }
    out
}

/// The planes a radial cut uses, through its axis, for a preview.
pub fn radial_planes(lo: Vec3, hi: Vec3, radial: &RadialCut) -> Vec<Frame> {
    let middle = (lo + hi) * 0.5;
    let size = hi - lo;
    let axis = radial.axis.unit();
    let (e1, e2) = radial.axis.across();
    let centre = middle
        + e1 * radial.centre[0] * size.dot(e1).abs()
        + e2 * radial.centre[1] * size.dot(e2).abs();
    let n = radial.pieces.clamp(1, 36);
    if n < 2 {
        return Vec::new();
    }
    let start = radial.start_deg.to_radians();
    let count = if n % 2 == 0 { n / 2 } else { n };
    (0..count)
        .map(|k| {
            let angle = start + std::f32::consts::TAU * k as f32 / n as f32;
            let dir = e1 * angle.cos() + e2 * angle.sin();
            Frame::new(centre, axis.cross(dir))
        })
        .collect()
}

/// The side lengths of a mesh's box, longest first./// The side lengths of a mesh's box, longest first.
pub fn sorted_size(mesh: &Mesh) -> [f32; 3] {
    let (lo, hi) = mesh.bounds().unwrap_or(([0.0; 3], [0.0; 3]));
    let mut d = [hi[0] - lo[0], hi[1] - lo[1], hi[2] - lo[2]];
    d.sort_by(|a, b| b.total_cmp(a));
    d
}

/// Which of the plate's axes `axis` is, for messages.
pub fn axis_name(axis: usize) -> &'static str {
    Axis::ALL.get(axis).map_or("?", |a| a.label())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::box_mesh;

    fn volume(parts: &[Part]) -> f32 {
        parts.iter().map(|p| p.mesh.signed_volume_mm3()).sum()
    }

    #[test]
    fn a_grid_cuts_a_box_into_its_sections_and_keeps_its_volume() {
        let mesh = box_mesh([0.0; 3], [40.0, 30.0, 20.0]);
        let split = grid(
            &mesh,
            &GridCut {
                sections: [2, 3, 2],
                stagger: false,
            },
            &Connectors::default(),
            None,
        )
        .unwrap();
        assert_eq!(split.parts.len(), 12);
        assert!((volume(&split.parts) - 24_000.0).abs() < 1.0);
        for p in &split.parts {
            assert!(p.mesh.health().closed());
            let s = sorted_size(&p.mesh);
            assert!(
                (s[0] - 20.0).abs() < 0.01
                    && (s[1] - 10.0).abs() < 0.01
                    && (s[2] - 10.0).abs() < 0.01,
                "{s:?}"
            );
        }
        // Numbered bottom to top, front to back, left to right.
        let first = split.parts.iter().find(|p| p.number == 1).unwrap();
        let (lo, _) = first.mesh.bounds().unwrap();
        assert!(lo[0].abs() < 0.01 && lo[1].abs() < 0.01 && lo[2].abs() < 0.01);
        // Eleven joins put twelve pieces back together.
        assert_eq!(split.sequence.len(), 11);
        assert!(split.sequence.last().unwrap().contains("parts"));
    }

    #[test]
    fn a_staggered_grid_moves_every_other_layer_across() {
        let mesh = box_mesh([0.0; 3], [40.0, 10.0, 20.0]);
        let split = grid(
            &mesh,
            &GridCut {
                sections: [2, 1, 2],
                stagger: true,
            },
            &Connectors::default(),
            None,
        )
        .unwrap();
        // The bottom layer in two, the top in three: a half, a whole, a half.
        assert_eq!(split.parts.len(), 5);
        let mut top: Vec<f32> = split
            .parts
            .iter()
            .filter(|p| p.mesh.bounds().unwrap().0[2] > 5.0)
            .map(|p| sorted_size(&p.mesh)[0].min(sorted_size(&p.mesh)[1]))
            .collect();
        top.sort_by(f32::total_cmp);
        assert_eq!(top.len(), 3);
        assert!((volume(&split.parts) - 8_000.0).abs() < 1.0);
    }

    #[test]
    fn wedges_go_round_the_axis_with_or_without_connectors() {
        let mesh = crate::shapes::cylinder(20.0, 10.0);
        let whole = mesh.signed_volume_mm3();
        for pieces in [3, 4, 6] {
            let split = radial(
                &mesh,
                &RadialCut {
                    pieces,
                    axis: Axis::Z,
                    start_deg: 15.0,
                    centre: [0.0, 0.0],
                },
                &Connectors::default(),
                None,
            )
            .unwrap();
            assert_eq!(split.parts.len(), pieces as usize, "{pieces}");
            assert!((volume(&split.parts) - whole).abs() < whole * 0.01);
            for p in &split.parts {
                assert!(p.mesh.health().closed());
                let v = p.mesh.signed_volume_mm3();
                assert!(
                    (v - whole / pieces as f32).abs() < whole * 0.02,
                    "{pieces}: {v}"
                );
            }
        }
        // Pins across the cuts of an even count.
        let pinned = Connectors {
            kind: ConnectorKind::Dowel,
            count: 1,
            size_mm: 2.0,
            depth_mm: 4.0,
            ..Connectors::default()
        };
        let split = radial(
            &crate::shapes::cylinder(20.0, 10.0),
            &RadialCut::default(),
            &pinned,
            None,
        )
        .unwrap();
        assert_eq!(split.parts.len(), 4);
        assert!(
            split.made >= 2 && split.pins.len() == split.made,
            "{} {}",
            split.made,
            split.pins.len()
        );
    }

    #[test]
    fn a_model_bigger_than_the_printer_comes_apart_into_pieces_that_fit() {
        // 250 long on a printer 120 by 70 by 150: three across, and the
        // 100 wide side fits the 120 once it is turned.
        let mesh = box_mesh([0.0; 3], [250.0, 100.0, 60.0]);
        let split = fit(
            &mesh,
            &FitCut {
                volume: [120.0, 70.0, 150.0],
                margin_mm: 2.0,
            },
            &Connectors::default(),
            None,
        )
        .unwrap();
        let room = {
            let mut r = [116.0f32, 66.0, 146.0];
            r.sort_by(|a, b| b.total_cmp(a));
            r
        };
        for p in &split.parts {
            let s = sorted_size(&p.mesh);
            assert!(s.iter().zip(room).all(|(d, r)| *d <= r + 1e-3), "{s:?}");
        }
        assert!((volume(&split.parts) - 1_500_000.0).abs() < 10.0);
        assert!(split.parts.len() <= 6, "{}", split.parts.len());
        assert_eq!(split.sequence.len(), split.parts.len() - 1);
        // A piece that fits already is not cut.
        let small = fit(
            &box_mesh([0.0; 3], [50.0, 50.0, 50.0]),
            &FitCut {
                volume: [120.0, 70.0, 150.0],
                margin_mm: 2.0,
            },
            &Connectors::default(),
            None,
        )
        .unwrap();
        assert_eq!(small.parts.len(), 1);
        assert!(small.sequence.is_empty());
    }

    #[test]
    fn each_piece_has_a_cut_face_to_number() {
        let mesh = box_mesh([0.0; 3], [60.0, 40.0, 30.0]);
        let split = grid(
            &mesh,
            &GridCut {
                sections: [2, 1, 1],
                stagger: false,
            },
            &Connectors::default(),
            None,
        )
        .unwrap();
        for p in &split.parts {
            let (at, outward, height) = p.face.expect("a face to write on");
            // On the cut at x = 30, facing out of the piece.
            assert!((at.x - 30.0).abs() < 0.1, "{at}");
            let (lo, hi) = p.mesh.bounds().unwrap();
            let middle = (lo[0] + hi[0]) * 0.5;
            assert!(outward.x * (30.0 - middle) > 0.0);
            assert!(height >= 2.0);
        }
    }

    #[test]
    fn part_lists_read_as_words() {
        assert_eq!(names(&[3]), "part 3");
        assert_eq!(names(&[1, 2]), "parts 1 and 2");
        assert_eq!(names(&[1, 2, 3, 4]), "parts 1 to 4");
        assert_eq!(names(&[1, 3, 5]), "parts 1, 3 and 5");
    }
}
