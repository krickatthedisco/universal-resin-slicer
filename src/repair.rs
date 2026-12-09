//! Mesh check and repair.
//!
//! [`check`] finds what stops a model printing right and where it is;
//! [`fix`] mends it, one kind of problem or all of them in order;
//! [`crossing_faces`] and [`thin_faces`] are the deeper checks for faces
//! that pass through each other and walls too thin to print;
//! [`join_overlaps`] and [`rebuild_solid`] are the two ways to deal with
//! overlaps. `docs/mesh-repair.md` holds the requirements this follows.
//!
//! The check runs the same steps as the fix, on a copy, and counts what
//! each step finds, so the report always matches what Fix all would do.

use crate::bvh::Bvh;
use crate::csg::{self, CancelToken};
use crate::mesh::Mesh;
use glam::{DVec2, DVec3, Vec3};
use rayon::prelude::*;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::f64::consts::{PI, TAU};

const NONE: u32 = u32::MAX;

/// Distances and choices the user can change.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    /// Corners closer than this, in mm, become one corner.
    pub join_mm: f32,
    /// Loose parts smaller across than this share of the biggest part go.
    pub tiny_share: f32,
    /// Walls thinner than this, in mm, are reported.
    pub thin_mm: f32,
    /// Patch holes with a surface that follows the curve round them,
    /// instead of the flattest faces across the rim.
    pub smooth_fill: bool,
    /// Grid steps along the longest side when rebuilding as one solid.
    pub detail: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            join_mm: 0.001,
            tiny_share: 0.01,
            thin_mm: 0.4,
            smooth_fill: false,
            detail: 256,
        }
    }
}

/// What the check found. Each count is what the matching fix acts on.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Report {
    pub triangles: usize,
    /// Solid parts, not counting hollows.
    pub parts: usize,
    pub volume_mm3: f32,
    pub loose_corners: usize,
    pub broken_faces: usize,
    pub repeated_faces: usize,
    pub internal_walls: usize,
    pub doubled_edges: usize,
    pub pinched_corners: usize,
    /// Faces facing the wrong way, those in inside-out parts included.
    pub turned_faces: usize,
    pub inside_out_parts: usize,
    pub holes: usize,
    pub open_edges: usize,
    /// Across the largest hole, in mm.
    pub largest_hole_mm: f32,
    pub tiny_parts: usize,
    pub hidden_parts: usize,
    /// Hollows inside parts: reported, never changed.
    pub hollows: usize,
}

impl Report {
    /// Joining, cleaning and untangling: they never change the shape.
    pub fn tidy_count(&self) -> usize {
        self.loose_corners
            + self.broken_faces
            + self.repeated_faces
            + self.internal_walls
            + self.doubled_edges
            + self.pinched_corners
    }

    /// Nothing for Fix all to do.
    pub fn sound(&self) -> bool {
        self.tidy_count() == 0
            && self.turned_faces == 0
            && self.holes == 0
            && self.open_edges == 0
            && self.tiny_parts == 0
            && self.hidden_parts == 0
    }
}

/// What a fix changed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Done {
    pub joined_corners: usize,
    pub removed_faces: usize,
    pub removed_walls: usize,
    pub split_edges: usize,
    pub split_corners: usize,
    pub turned_faces: usize,
    pub closed_holes: usize,
    pub removed_parts: usize,
    pub removed_hidden: usize,
    pub filled_hollows: usize,
}

impl Done {
    pub fn changed(&self) -> bool {
        *self != Done::default()
    }

    /// "Joined 12 loose corners, closed 3 holes and turned 40 faces outward".
    pub fn summary(&self) -> String {
        let n = |count: usize, one: &str, many: &str| {
            if count == 1 {
                format!("1 {one}")
            } else {
                format!("{count} {many}")
            }
        };
        let mut parts = Vec::new();
        if self.joined_corners > 0 {
            parts.push(format!(
                "joined {}",
                n(self.joined_corners, "loose corner", "loose corners")
            ));
        }
        if self.removed_faces > 0 {
            parts.push(format!(
                "removed {}",
                n(
                    self.removed_faces,
                    "broken face",
                    "broken or repeated faces"
                )
            ));
        }
        if self.removed_walls > 0 {
            parts.push(format!(
                "took out {}",
                n(
                    self.removed_walls,
                    "face of an inside wall",
                    "faces of inside walls"
                )
            ));
        }
        if self.split_edges > 0 {
            parts.push(format!(
                "untangled {}",
                n(self.split_edges, "doubled edge", "doubled edges")
            ));
        }
        if self.split_corners > 0 && self.split_edges == 0 {
            parts.push(format!(
                "split {}",
                n(self.split_corners, "pinched corner", "pinched corners")
            ));
        }
        if self.turned_faces > 0 {
            parts.push(format!(
                "turned {} outward",
                n(self.turned_faces, "face", "faces")
            ));
        }
        if self.closed_holes > 0 {
            parts.push(format!("closed {}", n(self.closed_holes, "hole", "holes")));
        }
        if self.removed_parts > 0 {
            parts.push(format!(
                "removed {}",
                n(self.removed_parts, "tiny loose part", "tiny loose parts")
            ));
        }
        if self.removed_hidden > 0 {
            parts.push(format!(
                "removed {}",
                n(
                    self.removed_hidden,
                    "part hidden inside another",
                    "parts hidden inside others"
                )
            ));
        }
        if self.filled_hollows > 0 {
            parts.push(format!(
                "filled {}",
                n(self.filled_hollows, "hollow", "hollows")
            ));
        }
        let mut text = match parts.len() {
            0 => "nothing needed fixing".to_string(),
            1 => parts.remove(0),
            _ => {
                let last = parts.pop().unwrap_or_default();
                format!("{} and {last}", parts.join(", "))
            }
        };
        if let Some(first) = text.get_mut(..1) {
            first.make_ascii_uppercase();
        }
        text
    }
}

/// The kinds of marks the check leaves on a model.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Mark {
    /// The rim of a hole.
    Open,
    /// An edge shared by three or more faces.
    Doubled,
    /// Two pieces of surface meeting at one corner.
    Pinched,
    /// A face facing the wrong way.
    Turned,
    /// A face of a tiny loose part.
    Tiny,
    /// A face of a part hidden inside another.
    Hidden,
    /// A face of a hollow's wall.
    Hollow,
    /// A face that passes through another.
    Crossing,
    /// A face on a wall too thin to print.
    Thin,
}

impl Mark {
    /// What the colour stands for, for the legend.
    pub fn label(self) -> &'static str {
        match self {
            Mark::Open => "hole rims",
            Mark::Doubled => "doubled edges",
            Mark::Pinched => "pinched corners",
            Mark::Turned => "faces turned the wrong way",
            Mark::Tiny => "tiny loose parts",
            Mark::Hidden => "parts hidden inside others",
            Mark::Hollow => "hollows sealed inside",
            Mark::Crossing => "faces passing through others",
            Mark::Thin => "walls thinner than the limit",
        }
    }

    pub fn color(self) -> [f32; 3] {
        match self {
            Mark::Open => [1.0, 0.86, 0.2],
            Mark::Doubled => [1.0, 0.3, 0.25],
            Mark::Pinched => [1.0, 0.45, 0.85],
            Mark::Turned => [0.85, 0.35, 1.0],
            Mark::Tiny => [0.25, 0.85, 1.0],
            Mark::Hidden => [0.4, 0.55, 1.0],
            Mark::Hollow => [0.55, 0.85, 0.35],
            Mark::Crossing => [1.0, 0.25, 0.2],
            Mark::Thin => [0.1, 0.8, 0.7],
        }
    }
}

/// Where the problems are, in the model's own frame.
#[derive(Clone, Debug, Default)]
pub struct Marks {
    pub edges: Vec<([Vec3; 2], Mark)>,
    pub corners: Vec<(Vec3, Mark)>,
    pub faces: Vec<([Vec3; 3], Mark)>,
}

impl Marks {
    pub fn is_empty(&self) -> bool {
        self.edges.is_empty() && self.corners.is_empty() && self.faces.is_empty()
    }

    fn face(&mut self, mesh: &Mesh, f: usize, mark: Mark) {
        if let Some(t) = mesh.indices.get(f * 3..f * 3 + 3) {
            let p = |k: usize| Vec3::from_array(mesh.vertices[t[k] as usize]);
            self.faces.push(([p(0), p(1), p(2)], mark));
        }
    }

    /// A box drawn round some faces, never smaller across than `least`,
    /// so a speck too small to see on screen is still found.
    fn ring(&mut self, mesh: &Mesh, faces: &[u32], least: f32, mark: Mark) {
        let mut lo = Vec3::splat(f32::MAX);
        let mut hi = Vec3::splat(f32::MIN);
        for &f in faces {
            for &v in mesh
                .indices
                .get(f as usize * 3..f as usize * 3 + 3)
                .unwrap_or(&[])
            {
                let p = Vec3::from_array(mesh.vertices[v as usize]);
                lo = lo.min(p);
                hi = hi.max(p);
            }
        }
        if lo.x > hi.x {
            return;
        }
        let mid = (lo + hi) * 0.5;
        let half = ((hi - lo) * 0.65).max(Vec3::splat(least * 0.5));
        let corner = |i: usize| {
            mid + half
                * Vec3::new(
                    if i & 1 == 0 { -1.0 } else { 1.0 },
                    if i & 2 == 0 { -1.0 } else { 1.0 },
                    if i & 4 == 0 { -1.0 } else { 1.0 },
                )
        };
        for i in 0..8 {
            for bit in [1, 2, 4] {
                if i & bit == 0 {
                    self.edges.push(([corner(i), corner(i | bit)], mark));
                }
            }
        }
    }
}

/// Which problems a fix takes on. Each runs the steps that never change
/// the shape (joining corners, dropping broken faces, untangling) first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fix {
    /// Join loose corners, drop broken and repeated faces, untangle.
    Tidy,
    /// Tidy, then turn every face outward.
    Turn,
    /// Tidy, turn, and close holes.
    Holes,
    /// Tidy, and remove tiny loose parts.
    Tiny,
    /// Tidy, turn, and remove parts hidden inside others.
    Hidden,
    /// Tidy, turn, close holes so the inside is known, then fill every
    /// hollow: its walls go, and so does any part inside it, so the part
    /// prints solid. Never part of [`Fix::All`], which keeps hollows.
    Cavities,
    /// Everything, in order.
    All,
}

impl Fix {
    /// The button that runs it, beside its row of the report.
    pub fn label(self) -> &'static str {
        match self {
            Fix::Tidy => "Join and clean",
            Fix::Turn => "Turn outward",
            Fix::Holes => "Close",
            Fix::Tiny | Fix::Hidden => "Remove",
            Fix::Cavities => "Fill",
            Fix::All => "Fix all",
        }
    }
}

/// One line of the report: a problem, how many, and what fixes it.
#[derive(Clone, Debug)]
pub struct Row {
    pub label: &'static str,
    /// The label for one, in lower case.
    pub one: &'static str,
    pub count: usize,
    pub detail: Option<String>,
    pub help: &'static str,
    pub fix: Option<Fix>,
    pub mark: Option<Mark>,
}

impl Row {
    /// The count and what of, as in "1 hole" or "3 doubled edges".
    pub fn phrase(&self) -> String {
        if self.count == 1 {
            format!("1 {}", self.one)
        } else {
            format!("{} {}", self.count, self.label.to_lowercase())
        }
    }
}

impl Report {
    /// The problems found, in the order Fix all deals with them, then the
    /// hollows, which are kept.
    pub fn rows(&self) -> Vec<Row> {
        let row = |(label, one), count, help, fix, mark| Row {
            label,
            one,
            count,
            detail: None,
            help,
            fix,
            mark,
        };
        let mut rows = vec![
            row(
                ("Loose corners", "loose corner"),
                self.loose_corners,
                "Faces that meet but do not share the corner there, so the edges between them read as open.",
                Some(Fix::Tidy),
                None,
            ),
            row(
                ("Broken faces", "broken face"),
                self.broken_faces,
                "Faces with no area: two corners in one place, or all three in a line.",
                Some(Fix::Tidy),
                None,
            ),
            row(
                ("Repeated faces", "repeated face"),
                self.repeated_faces,
                "The same face more than once.",
                Some(Fix::Tidy),
                None,
            ),
            row(
                ("Inside walls", "inside wall"),
                self.internal_walls,
                "Faces back to back: a wall inside the model that cancels the solid on both sides of it.",
                Some(Fix::Tidy),
                None,
            ),
            row(
                ("Doubled edges", "doubled edge"),
                self.doubled_edges,
                "Edges shared by three or more faces: a fin, or two parts touching along a line. Untangling pairs the faces so each part closes on its own.",
                Some(Fix::Tidy),
                Some(Mark::Doubled),
            ),
            row(
                ("Pinched corners", "pinched corner"),
                self.pinched_corners,
                "Two pieces of surface touching at one corner only. Untangling gives each its own corner.",
                Some(Fix::Tidy),
                Some(Mark::Pinched),
            ),
        ];
        let mut turned = row(
            ("Faces turned the wrong way", "face turned the wrong way"),
            self.turned_faces,
            "Faces whose outside looks in. Layers are filled by which way faces look, so these print as holes or stripes.",
            Some(Fix::Turn),
            Some(Mark::Turned),
        );
        if self.inside_out_parts > 0 {
            turned.detail = Some(if self.inside_out_parts == 1 {
                "a whole part is inside out".into()
            } else {
                format!("{} parts are inside out", self.inside_out_parts)
            });
        }
        rows.push(turned);
        let mut holes = row(
            ("Holes", "hole"),
            self.holes.max(usize::from(self.open_edges > 0)),
            "Gaps in the surface. A layer through a hole has no inside, so it prints with streaks or missing walls.",
            Some(Fix::Holes),
            Some(Mark::Open),
        );
        if self.holes > 0 {
            holes.detail = Some(format!("largest {:.2} mm across", self.largest_hole_mm));
        } else if self.open_edges > 0 {
            holes.detail = Some(format!(
                "{} open edges that do not close a loop",
                self.open_edges
            ));
        }
        rows.push(holes);
        rows.push(row(
            ("Tiny loose parts", "tiny loose part"),
            self.tiny_parts,
            "Specks far smaller than the model, or parts with no inside: scan noise and leftovers that would fall into the vat.",
            Some(Fix::Tiny),
            Some(Mark::Tiny),
        ));
        rows.push(row(
            ("Parts hidden inside others", "part hidden inside another"),
            self.hidden_parts,
            "Parts wholly inside another part, facing the same way. They add nothing to the print.",
            Some(Fix::Hidden),
            Some(Mark::Hidden),
        ));
        let mut hollows = row(
            ("Hollows", "hollow"),
            self.hollows,
            "Spaces sealed inside parts, faced inward. Fix all keeps them, as a model made hollow on purpose has them. Fill makes the part solid: for a model that should not be hollow, or one whose hollow would trap resin. Amber's own Hollow, with drain holes, can hollow it again.",
            Some(Fix::Cavities),
            Some(Mark::Hollow),
        );
        hollows.detail = Some("kept by Fix all".into());
        rows.push(hollows);
        rows.retain(|r| r.count > 0);
        rows
    }
}

/// What the deeper check found: faces through faces, and thin walls.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Deep {
    pub crossing: usize,
    pub thin: usize,
    pub thinnest_mm: Option<f32>,
    /// The limit the walls were held to.
    pub thin_mm: f32,
}

/// The deeper, slower checks: faces passing through others, and walls
/// thinner than `settings.thin_mm` with the model at `scale`. `None` when
/// stopped.
pub fn deep_check(
    mesh: &Mesh,
    scale: Vec3,
    settings: &Settings,
    cancel: Option<&CancelToken>,
) -> Option<(Deep, Marks)> {
    let crossing = crossing_faces(mesh, cancel)?;
    let (thin, thinnest_mm) = thin_faces(mesh, scale, settings.thin_mm, cancel)?;
    let mut marks = Marks::default();
    for &f in &crossing {
        marks.face(mesh, f as usize, Mark::Crossing);
    }
    for &f in &thin {
        marks.face(mesh, f as usize, Mark::Thin);
    }
    Some((
        Deep {
            crossing: crossing.len(),
            thin: thin.len(),
            thinnest_mm,
            thin_mm: settings.thin_mm,
        },
        marks,
    ))
}

/// Counts every problem, and where it is, without changing `mesh`.
pub fn check(mesh: &Mesh, settings: &Settings) -> (Report, Marks) {
    let mut report = Report {
        triangles: mesh.triangle_count(),
        ..Report::default()
    };
    let mut marks = Marks::default();
    let mut work = mesh.clone();
    report.loose_corners = join_corners(&mut work, settings.join_mm);
    let dropped = work.drop_bad_faces();
    report.broken_faces = dropped.broken;
    report.repeated_faces = dropped.repeated;
    report.internal_walls = dropped.walls;
    let (partner, doubled) = pair_faces(&work);
    report.doubled_edges = doubled.len();
    for &(a, b) in &doubled {
        let p = |v: u32| Vec3::from_array(work.vertices[v as usize]);
        marks.edges.push(([p(a), p(b)], Mark::Doubled));
    }
    let (_, split) = split_fans(&mut work, &partner);
    let on_doubled: std::collections::HashSet<u32> =
        doubled.iter().flat_map(|&(a, b)| [a, b]).collect();
    for v in split.into_iter().filter(|v| !on_doubled.contains(v)) {
        report.pinched_corners += 1;
        marks
            .corners
            .push((Vec3::from_array(work.vertices[v as usize]), Mark::Pinched));
    }
    let turned = turn_outward(&mut work);
    report.turned_faces = turned.len();
    for &f in &turned {
        marks.face(&work, f, Mark::Turned);
    }
    let (rims, open_edges) = rims(&work);
    report.open_edges = open_edges.len();
    report.holes = rims.len();
    for rim in &rims {
        report.largest_hole_mm = report.largest_hole_mm.max(rim_size(&work, rim) as f32);
    }
    for &(a, b, _) in &open_edges {
        let p = |v: u32| Vec3::from_array(work.vertices[v as usize]);
        marks.edges.push(([p(a), p(b)], Mark::Open));
    }
    // Parts are sorted as Fix all would find them: with holes closed.
    // The patches are marked too, so a hole shows as a film across it.
    let before_patches = work.triangle_count();
    if !rims.is_empty() {
        close_holes(&mut work, false);
        for f in before_patches..work.triangle_count() {
            marks.face(&work, f, Mark::Open);
        }
    }
    let parts = parts_of(&work);
    if !turned.is_empty() {
        let mut turned_in = vec![0usize; parts.len()];
        let part_of = face_parts(&parts, work.triangle_count());
        for &f in turned.iter().filter(|&&f| f < part_of.len()) {
            turned_in[part_of[f] as usize] += 1;
        }
        report.inside_out_parts = parts
            .iter()
            .zip(&turned_in)
            .filter(|(part, n)| **n * 2 > part.faces.len())
            .count();
    }
    let kinds = sort_parts(&work, &parts, settings.tiny_share);
    let ring_size = work.bounds().map_or(1.0, |(lo, hi)| {
        (Vec3::from_array(hi) - Vec3::from_array(lo)).length() * 0.03
    });
    for (part, kind) in parts.iter().zip(&kinds) {
        let mark = match kind {
            PartKind::Solid => {
                report.parts += 1;
                None
            }
            PartKind::Hollow => {
                report.hollows += 1;
                Some(Mark::Hollow)
            }
            PartKind::Tiny => {
                report.tiny_parts += 1;
                Some(Mark::Tiny)
            }
            PartKind::Hidden => {
                report.hidden_parts += 1;
                Some(Mark::Hidden)
            }
        };
        if let Some(mark) = mark {
            for &f in part
                .faces
                .iter()
                .filter(|&&f| (f as usize) < before_patches)
            {
                marks.face(&work, f as usize, mark);
            }
        }
        if *kind == PartKind::Tiny {
            marks.ring(&work, &part.faces, ring_size, Mark::Tiny);
        }
    }
    report.volume_mm3 = work.signed_volume_mm3().abs();
    (report, marks)
}

/// Mends `mesh` and says what changed. A sound mesh comes back as it was.
pub fn fix(mesh: &Mesh, which: Fix, settings: &Settings) -> (Mesh, Done) {
    let mut work = mesh.clone();
    let mut done = Done {
        joined_corners: join_corners(&mut work, settings.join_mm),
        ..Done::default()
    };
    let dropped = work.drop_bad_faces();
    done.removed_faces = dropped.broken + dropped.repeated;
    done.removed_walls = dropped.walls;
    let (partner, doubled) = pair_faces(&work);
    done.split_edges = doubled.len();
    done.split_corners = split_fans(&mut work, &partner).0;
    let turn = matches!(
        which,
        Fix::Turn | Fix::Holes | Fix::Hidden | Fix::Cavities | Fix::All
    );
    if turn {
        done.turned_faces = turn_outward(&mut work).len();
    }
    if matches!(which, Fix::Holes | Fix::Cavities | Fix::All) {
        done.closed_holes = close_holes(&mut work, settings.smooth_fill);
    }
    if which == Fix::Cavities {
        // First the hollows' walls; then whatever sat inside a hollow is
        // inside solid, facing the same way, and goes too.
        done.filled_hollows = drop_parts(&mut work, settings, PartKind::Hollow);
        if done.filled_hollows > 0 {
            done.removed_hidden = drop_parts(&mut work, settings, PartKind::Hidden);
        }
    }
    if matches!(which, Fix::Tiny | Fix::Hidden | Fix::All) {
        let parts = parts_of(&work);
        let kinds = sort_parts(&work, &parts, settings.tiny_share);
        let mut drop = vec![false; work.triangle_count()];
        for (part, kind) in parts.iter().zip(&kinds) {
            let gone = match kind {
                PartKind::Tiny if which != Fix::Hidden => {
                    done.removed_parts += 1;
                    true
                }
                PartKind::Hidden if which != Fix::Tiny => {
                    done.removed_hidden += 1;
                    true
                }
                _ => false,
            };
            if gone {
                for &f in &part.faces {
                    drop[f as usize] = true;
                }
            }
        }
        if drop.iter().any(|d| *d) {
            work.indices = work
                .indices
                .chunks_exact(3)
                .zip(&drop)
                .filter(|(_, d)| !**d)
                .flat_map(|(t, _)| [t[0], t[1], t[2]])
                .collect();
        }
    }
    if !done.changed() {
        return (mesh.clone(), done);
    }
    drop_unused_corners(&mut work);
    (work, done)
}

/// Removes every part of `kind`, as the parts sort now. Returns how many.
fn drop_parts(work: &mut Mesh, settings: &Settings, kind: PartKind) -> usize {
    let parts = parts_of(work);
    let kinds = sort_parts(work, &parts, settings.tiny_share);
    let mut drop = vec![false; work.triangle_count()];
    let mut count = 0;
    for (part, k) in parts.iter().zip(&kinds) {
        if *k == kind {
            count += 1;
            for &f in &part.faces {
                drop[f as usize] = true;
            }
        }
    }
    if count > 0 {
        work.indices = work
            .indices
            .chunks_exact(3)
            .zip(&drop)
            .filter(|(_, d)| !**d)
            .flat_map(|(t, _)| [t[0], t[1], t[2]])
            .collect();
    }
    count
}

/// Pulls apart what touches without joining: faces round an edge shared by
/// three or more are paired, and each fan of faces round a pinched corner
/// gets its own copy of it. The shape does not change. Returns how many
/// corners were copied.
pub(crate) fn untangle(mesh: &mut Mesh) -> usize {
    let (partner, _) = pair_faces(mesh);
    split_fans(mesh, &partner).0
}

// ---------------------------------------------------------------------------
// Joining corners

/// Joins each corner on an open edge to an earlier one on an open edge
/// within `tol` mm, so faces that meet at a point share it: the stitching
/// that closes cracks and joins up a mesh saved as loose triangles. Corners
/// inside a closed surface stay as they are, however close, so fine detail
/// is never pinched. Pairs across grid cells are found too. Corners no face
/// uses are dropped. Returns how many corners were joined.
fn join_corners(mesh: &mut Mesh, tol: f32) -> usize {
    let nv = mesh.vertices.len();
    if mesh.indices.iter().any(|&i| i as usize >= nv) {
        return 0;
    }
    let mut used = vec![false; nv];
    for &i in &mesh.indices {
        used[i as usize] = true;
    }
    // Corners on an edge with one face only.
    let mut loose = vec![false; nv];
    let edges = edge_list(mesh);
    let mut i = 0;
    while i < edges.len() {
        let mut j = i + 1;
        while j < edges.len() && edges[j].0 == edges[i].0 {
            j += 1;
        }
        if j - i == 1 {
            loose[(edges[i].0 >> 32) as usize] = true;
            loose[(edges[i].0 & 0xffff_ffff) as usize] = true;
        }
        i = j;
    }
    let tol = f64::from(tol.max(0.0));
    let inv = 1.0 / tol.max(1e-7);
    let cell = |p: [f32; 3]| p.map(|c| (f64::from(c) * inv).floor() as i64);
    let mut head: HashMap<[i64; 3], u32> = HashMap::with_capacity(nv);
    let mut next: Vec<u32> = Vec::with_capacity(nv);
    let mut kept: Vec<[f32; 3]> = Vec::with_capacity(nv);
    let mut remap = vec![NONE; nv];
    let mut joined = 0;
    let tol2 = tol * tol;
    for i in 0..nv {
        if !used[i] {
            continue;
        }
        let p = mesh.vertices[i];
        let mut found = NONE;
        if !loose[i] {
            remap[i] = kept.len() as u32;
            kept.push(p);
            next.push(NONE);
        } else if p.iter().all(|c| c.is_finite()) {
            let k = cell(p);
            'search: for dx in -1..=1 {
                for dy in -1..=1 {
                    for dz in -1..=1 {
                        let mut r = head
                            .get(&[k[0] + dx, k[1] + dy, k[2] + dz])
                            .copied()
                            .unwrap_or(NONE);
                        while r != NONE {
                            let q = kept[r as usize];
                            let d2: f64 = (0..3)
                                .map(|a| (f64::from(p[a]) - f64::from(q[a])).powi(2))
                                .sum();
                            if d2 <= tol2 {
                                found = r;
                                break 'search;
                            }
                            r = next[r as usize];
                        }
                    }
                }
            }
            if found == NONE {
                let id = kept.len() as u32;
                kept.push(p);
                next.push(head.insert(k, id).unwrap_or(NONE));
                remap[i] = id;
                continue;
            }
            remap[i] = found;
            joined += 1;
        } else {
            remap[i] = kept.len() as u32;
            kept.push(p);
            next.push(NONE);
        }
    }
    mesh.vertices = kept;
    for i in &mut mesh.indices {
        *i = remap.get(*i as usize).copied().unwrap_or(NONE);
    }
    joined
}

/// Drops corners no face uses, keeping the rest in their order.
fn drop_unused_corners(mesh: &mut Mesh) {
    let mut remap = vec![NONE; mesh.vertices.len()];
    for &i in &mesh.indices {
        remap[i as usize] = 0;
    }
    let mut kept = Vec::with_capacity(mesh.vertices.len());
    for (v, slot) in remap.iter_mut().enumerate() {
        if *slot == 0 {
            *slot = kept.len() as u32;
            kept.push(mesh.vertices[v]);
        }
    }
    if kept.len() == mesh.vertices.len() {
        return;
    }
    for i in &mut mesh.indices {
        *i = remap[*i as usize];
    }
    mesh.vertices = kept;
}

// ---------------------------------------------------------------------------
// Untangling

/// Every side of every face as `(lo << 32 | hi, face * 3 + side)`, sorted.
fn edge_list(mesh: &Mesh) -> Vec<(u64, u32)> {
    let mut edges = Vec::with_capacity(mesh.indices.len());
    for (f, t) in mesh.indices.chunks_exact(3).enumerate() {
        for side in 0..3 {
            let (u, v) = (t[side], t[(side + 1) % 3]);
            let (lo, hi) = if u < v { (u, v) } else { (v, u) };
            edges.push((u64::from(lo) << 32 | u64::from(hi), (f * 3 + side) as u32));
        }
    }
    edges.par_sort_unstable();
    edges
}

fn dv(mesh: &Mesh, v: u32) -> DVec3 {
    let p = mesh.vertices[v as usize];
    DVec3::new(f64::from(p[0]), f64::from(p[1]), f64::from(p[2]))
}

/// The face's normal, not normalised: as long as twice its area.
fn face_cross(mesh: &Mesh, f: usize) -> DVec3 {
    let t = &mesh.indices[f * 3..f * 3 + 3];
    let (a, b, c) = (dv(mesh, t[0]), dv(mesh, t[1]), dv(mesh, t[2]));
    (b - a).cross(c - a)
}

/// The face across each side of each face, or `NONE`; and the edges with
/// three or more faces, whose faces are paired by angle round the edge.
fn pair_faces(mesh: &Mesh) -> (Vec<u32>, Vec<(u32, u32)>) {
    let edges = edge_list(mesh);
    let mut partner = vec![NONE; mesh.indices.len()];
    let mut doubled = Vec::new();
    let mut i = 0;
    while i < edges.len() {
        let mut j = i + 1;
        while j < edges.len() && edges[j].0 == edges[i].0 {
            j += 1;
        }
        match j - i {
            1 => {}
            2 => {
                let (a, b) = (edges[i].1, edges[i + 1].1);
                partner[a as usize] = b;
                partner[b as usize] = a;
            }
            _ => {
                let key = edges[i].0;
                doubled.push(((key >> 32) as u32, key as u32));
                pair_round_edge(mesh, key, &edges[i..j], &mut partner);
            }
        }
        i = j;
    }
    (partner, doubled)
}

/// Pairs the faces round an edge shared by three or more. Going round the
/// edge, each pair of neighbours either holds solid between them or open
/// space; the pairing that holds the most solid wins, so two parts that
/// touch along the edge come apart and an odd face is left on its own.
fn pair_round_edge(mesh: &Mesh, key: u64, group: &[(u64, u32)], partner: &mut [u32]) {
    let (lo, hi) = ((key >> 32) as u32, key as u32);
    let a = dv(mesh, lo);
    let e = (dv(mesh, hi) - a).normalize_or_zero();
    if e == DVec3::ZERO {
        return;
    }
    let u = e.any_orthonormal_vector();
    let w = e.cross(u);
    struct Side {
        fs: u32,
        angle: f64,
        /// The face's outside looks toward larger angles.
        on: bool,
        /// The face runs the edge from `lo` to `hi`.
        up: bool,
    }
    let mut sides: Vec<Side> = group
        .iter()
        .map(|&(_, fs)| {
            let f = fs as usize / 3;
            let side = fs as usize % 3;
            let t = &mesh.indices[f * 3..f * 3 + 3];
            let d = dv(mesh, t[(side + 2) % 3]) - a;
            let d = d - e * d.dot(e);
            let angle = d.dot(w).atan2(d.dot(u));
            let toward = -angle.sin() * u + angle.cos() * w;
            Side {
                fs,
                angle,
                on: face_cross(mesh, f).dot(toward) > 0.0,
                up: t[side] == lo,
            }
        })
        .collect();
    sides.sort_by(|x, y| x.angle.total_cmp(&y.angle));
    let k = sides.len();
    let score = |offset: usize| -> usize {
        (0..k / 2)
            .map(|m| {
                let (x, y) = (
                    &sides[(offset + 2 * m) % k],
                    &sides[(offset + 2 * m + 1) % k],
                );
                2 * usize::from(!x.on && y.on) + usize::from(x.up != y.up)
            })
            .sum()
    };
    let tries = if k.is_multiple_of(2) { 2 } else { k };
    let offset = (0..tries)
        .max_by_key(|&o| (score(o), Reverse(o)))
        .unwrap_or(0);
    for m in 0..k / 2 {
        let x = sides[(offset + 2 * m) % k].fs;
        let y = sides[(offset + 2 * m + 1) % k].fs;
        partner[x as usize] = y;
        partner[y as usize] = x;
    }
}

struct UnionFind(Vec<u32>);

impl UnionFind {
    fn new(n: usize) -> Self {
        UnionFind((0..n as u32).collect())
    }

    fn find(&mut self, mut x: u32) -> u32 {
        while self.0[x as usize] != x {
            let up = self.0[self.0[x as usize] as usize];
            self.0[x as usize] = up;
            x = up;
        }
        x
    }

    fn union(&mut self, a: u32, b: u32) {
        let (a, b) = (self.find(a), self.find(b));
        if a != b {
            self.0[a.max(b) as usize] = a.min(b);
        }
    }
}

/// Gives each fan of faces round a corner, joined through paired edges,
/// its own copy of the corner. Returns how many copies were made, and the
/// corners that needed them.
fn split_fans(mesh: &mut Mesh, partner: &[u32]) -> (usize, Vec<u32>) {
    let corners = mesh.indices.len();
    let mut uf = UnionFind::new(corners);
    for (c, &p) in partner.iter().enumerate().take(corners) {
        if p == NONE || (p as usize) < c {
            continue;
        }
        let (f, side) = (c / 3, c % 3);
        let (g, gside) = (p as usize / 3, p as usize % 3);
        for k in [side, (side + 1) % 3] {
            let v = mesh.indices[f * 3 + k];
            let m = if mesh.indices[g * 3 + gside] == v {
                gside
            } else if mesh.indices[g * 3 + (gside + 1) % 3] == v {
                (gside + 1) % 3
            } else {
                continue;
            };
            uf.union((f * 3 + k) as u32, (g * 3 + m) as u32);
        }
    }
    let mut owner = vec![NONE; mesh.vertices.len()];
    let mut copies: HashMap<u32, u32> = HashMap::new();
    let mut split = Vec::new();
    for c in 0..corners {
        let v = mesh.indices[c] as usize;
        let root = uf.find(c as u32);
        if owner[v] == NONE {
            owner[v] = root;
            continue;
        }
        if owner[v] == root {
            continue;
        }
        let new = match copies.get(&root) {
            Some(&new) => new,
            None => {
                let new = mesh.vertices.len() as u32;
                mesh.vertices.push(mesh.vertices[v]);
                copies.insert(root, new);
                split.push(v as u32);
                new
            }
        };
        mesh.indices[c] = new;
    }
    split.sort_unstable();
    split.dedup();
    (copies.len(), split)
}

// ---------------------------------------------------------------------------
// Turning

/// Turns every face to agree with its part and every part to face out,
/// keeping hollows hollow. Returns the faces turned.
fn turn_outward(mesh: &mut Mesh) -> Vec<usize> {
    let before = mesh.indices.clone();
    mesh.orient();
    if mesh.indices.len() != before.len() {
        // Orient dropped faces the caller had not cleaned: nothing lines up.
        return Vec::new();
    }
    before
        .chunks_exact(3)
        .zip(mesh.indices.chunks_exact(3))
        .enumerate()
        .filter(|(_, (a, b))| a != b)
        .map(|(f, _)| f)
        .collect()
}

// ---------------------------------------------------------------------------
// Holes

/// One hole: its corners in the order the faces beside it run them, and
/// the face beside each rim edge `corners[k] → corners[k + 1]`.
struct Rim {
    corners: Vec<u32>,
    faces: Vec<u32>,
}

/// The holes, as closed rims, and every open edge as `(from, to, face)`.
fn rims(mesh: &Mesh) -> (Vec<Rim>, Vec<(u32, u32, u32)>) {
    let edges = edge_list(mesh);
    let mut open = Vec::new();
    let mut i = 0;
    while i < edges.len() {
        let mut j = i + 1;
        while j < edges.len() && edges[j].0 == edges[i].0 {
            j += 1;
        }
        if j - i == 1 {
            let fs = edges[i].1 as usize;
            let (f, side) = (fs / 3, fs % 3);
            let t = &mesh.indices[f * 3..f * 3 + 3];
            open.push((t[side], t[(side + 1) % 3], f as u32));
        }
        i = j;
    }
    let mut leaving: HashMap<u32, Vec<usize>> = HashMap::new();
    for (k, &(a, _, _)) in open.iter().enumerate() {
        leaving.entry(a).or_default().push(k);
    }
    let mut used = vec![false; open.len()];
    let mut rims = Vec::new();
    for start in 0..open.len() {
        if used[start] {
            continue;
        }
        used[start] = true;
        let (first, mut at, face) = open[start];
        let mut corners = vec![first];
        let mut faces = vec![face];
        let mut whole = false;
        for _ in 0..open.len() {
            if at == first {
                whole = true;
                break;
            }
            let Some(next) = leaving
                .get(&at)
                .and_then(|out| out.iter().copied().find(|&k| !used[k]))
            else {
                break;
            };
            used[next] = true;
            corners.push(at);
            faces.push(open[next].2);
            at = open[next].1;
        }
        if whole && corners.len() >= 3 {
            rims.push(Rim { corners, faces });
        }
    }
    (rims, open)
}

fn rim_size(mesh: &Mesh, rim: &Rim) -> f64 {
    let mut lo = DVec3::splat(f64::MAX);
    let mut hi = DVec3::splat(f64::MIN);
    for &v in &rim.corners {
        let p = dv(mesh, v);
        lo = lo.min(p);
        hi = hi.max(p);
    }
    (hi - lo).length()
}

/// Closes every hole. Returns how many.
fn close_holes(mesh: &mut Mesh, smooth: bool) -> usize {
    let (rims, _) = rims(mesh);
    let mut closed = 0;
    // Corners round each rim, for the smooth patch to follow.
    let around = if smooth {
        rim_neighbours(mesh, &rims)
    } else {
        HashMap::new()
    };
    for rim in &rims {
        let mut tris = patch(mesh, rim);
        if tris.is_empty() {
            continue;
        }
        if smooth {
            tris = smooth_patch(mesh, rim, tris, &around);
        }
        for t in tris {
            mesh.indices.extend(t);
        }
        closed += 1;
    }
    closed
}

/// The faces that close one rim, wound to match the faces round it.
fn patch(mesh: &Mesh, rim: &Rim) -> Vec<[u32; 3]> {
    let n = rim.corners.len();
    if n < 3 {
        return Vec::new();
    }
    if n == 3 {
        return vec![[rim.corners[2], rim.corners[1], rim.corners[0]]];
    }
    if n <= 120
        && let Some(tris) = best_patch(mesh, rim)
    {
        return tris;
    }
    clip_ears(mesh, rim)
}

/// The triangulation of the rim that bends least where it meets its
/// neighbours and the rim, then has the least area: a hole in a flat face
/// gets a flat patch, a hole round a corner follows the corner.
fn best_patch(mesh: &Mesh, rim: &Rim) -> Option<Vec<[u32; 3]>> {
    let n = rim.corners.len();
    let pos: Vec<DVec3> = rim.corners.iter().map(|&v| dv(mesh, v)).collect();
    let beside: Vec<DVec3> = rim
        .faces
        .iter()
        .map(|&f| face_cross(mesh, f as usize).normalize_or_zero())
        .collect();
    // Triangle (i, m, j) goes in as corners j, m, i.
    let normal =
        |i: usize, m: usize, j: usize| (pos[m] - pos[j]).cross(pos[i] - pos[j]).normalize_or_zero();
    let area =
        |i: usize, m: usize, j: usize| 0.5 * (pos[m] - pos[j]).cross(pos[i] - pos[j]).length();
    let bend = |a: DVec3, b: DVec3| {
        if a == DVec3::ZERO || b == DVec3::ZERO {
            PI
        } else {
            a.dot(b).clamp(-1.0, 1.0).acos()
        }
    };
    let at = |i: usize, j: usize| i * n + j;
    let mut worst = vec![0.0f64; n * n];
    let mut total = vec![0.0f64; n * n];
    let mut best = vec![usize::MAX; n * n];
    for len in 2..n {
        for i in 0..n - len {
            let j = i + len;
            let mut chosen: Option<(f64, f64, usize)> = None;
            for m in i + 1..j {
                let tn = normal(i, m, j);
                let left = if m == i + 1 {
                    beside[i]
                } else {
                    normal(i, best[at(i, m)], m)
                };
                let right = if j == m + 1 {
                    beside[m]
                } else {
                    normal(m, best[at(m, j)], j)
                };
                let mut w = worst[at(i, m)]
                    .max(worst[at(m, j)])
                    .max(bend(tn, left))
                    .max(bend(tn, right));
                if i == 0 && j == n - 1 {
                    w = w.max(bend(tn, beside[n - 1]));
                }
                let a = total[at(i, m)] + total[at(m, j)] + area(i, m, j);
                let better = match chosen {
                    None => true,
                    Some((cw, ca, _)) => w < cw - 1e-9 || (w <= cw + 1e-9 && a < ca),
                };
                if better {
                    chosen = Some((w, a, m));
                }
            }
            let (w, a, m) = chosen?;
            worst[at(i, j)] = w;
            total[at(i, j)] = a;
            best[at(i, j)] = m;
        }
    }
    let mut tris = Vec::with_capacity(n - 2);
    let mut stack = vec![(0, n - 1)];
    while let Some((i, j)) = stack.pop() {
        if j < i + 2 {
            continue;
        }
        let m = best[at(i, j)];
        tris.push([rim.corners[j], rim.corners[m], rim.corners[i]]);
        stack.push((i, m));
        stack.push((m, j));
    }
    Some(tris)
}

/// For big holes: cuts off the sharpest corner of the rim, over and over.
fn clip_ears(mesh: &Mesh, rim: &Rim) -> Vec<[u32; 3]> {
    let n = rim.corners.len();
    let pos: Vec<DVec3> = rim.corners.iter().map(|&v| dv(mesh, v)).collect();
    // The patch faces against the rim's own turn.
    let mut turn = DVec3::ZERO;
    for k in 0..n {
        turn += pos[k].cross(pos[(k + 1) % n]);
    }
    let facing = -turn.normalize_or_zero();
    let mut prev: Vec<usize> = (0..n).map(|k| (k + n - 1) % n).collect();
    let mut next: Vec<usize> = (0..n).map(|k| (k + 1) % n).collect();
    let mut version = vec![0u32; n];
    let corner = |k: usize, prev: &[usize], next: &[usize]| {
        let (p, q) = (pos[prev[k]], pos[next[k]]);
        let angle = (p - pos[k]).angle_between(q - pos[k]);
        let angle = if angle.is_finite() { angle } else { PI };
        let face = (pos[k] - q).cross(p - q);
        if face.dot(facing) >= 0.0 {
            angle
        } else {
            TAU - angle
        }
    };
    let mut heap = BinaryHeap::new();
    for k in 0..n {
        heap.push(Reverse((corner(k, &prev, &next).to_bits(), k, 0u32)));
    }
    let mut tris = Vec::with_capacity(n - 2);
    let mut alive = n;
    while alive > 3 {
        let Some(Reverse((_, k, v))) = heap.pop() else {
            break;
        };
        if v != version[k] || next[k] == usize::MAX {
            continue;
        }
        let (p, q) = (prev[k], next[k]);
        tris.push([rim.corners[q], rim.corners[k], rim.corners[p]]);
        next[p] = q;
        prev[q] = p;
        next[k] = usize::MAX;
        alive -= 1;
        for j in [p, q] {
            version[j] += 1;
            heap.push(Reverse((corner(j, &prev, &next).to_bits(), j, version[j])));
        }
    }
    if let Some(a) = (0..n).find(|&k| next[k] != usize::MAX) {
        let b = next[a];
        let c = next[b];
        tris.push([rim.corners[c], rim.corners[b], rim.corners[a]]);
    }
    tris
}

/// The faces already round each rim corner.
fn rim_neighbours(mesh: &Mesh, rims: &[Rim]) -> HashMap<u32, Vec<u32>> {
    let mut around: HashMap<u32, Vec<u32>> = rims
        .iter()
        .flat_map(|r| r.corners.iter().map(|&v| (v, Vec::new())))
        .collect();
    for (f, t) in mesh.indices.chunks_exact(3).enumerate() {
        for &v in t {
            if let Some(list) = around.get_mut(&v) {
                list.push(f as u32);
            }
        }
    }
    around
}

/// Splits the long edges of a patch until its faces are about the size of
/// the faces round the hole, keeping the faces well shaped, then places the
/// new corners where the patch bends least, so it carries on the curve of
/// the surface round it instead of lying flat.
fn smooth_patch(
    mesh: &mut Mesh,
    rim: &Rim,
    mut tris: Vec<[u32; 3]>,
    around: &HashMap<u32, Vec<u32>>,
) -> Vec<[u32; 3]> {
    let n = rim.corners.len();
    let rim_len: f64 = (0..n)
        .map(|k| (dv(mesh, rim.corners[(k + 1) % n]) - dv(mesh, rim.corners[k])).length())
        .sum::<f64>()
        / n as f64;
    let limit = rim_len * 1.4;
    let first_new = mesh.vertices.len() as u32;
    let cap = 40 * n + 400;
    flip_to_fit(mesh, &mut tris);
    loop {
        let owners = patch_edges(&tris);
        let mut long: Vec<(f64, (u32, u32), usize, usize)> = owners
            .iter()
            .filter(|(_, fs)| fs.len() == 2)
            .map(|(&(a, b), fs)| ((dv(mesh, a) - dv(mesh, b)).length(), (a, b), fs[0], fs[1]))
            .filter(|(len, ..)| *len > limit)
            .collect();
        if long.is_empty() || tris.len() > cap {
            break;
        }
        long.sort_by(|x, y| y.0.total_cmp(&x.0));
        let mut touched = vec![false; tris.len()];
        let mut grew = false;
        for (_, (a, b), f, g) in long {
            if touched[f] || touched[g] || tris.len() > cap {
                continue;
            }
            let m = mesh.vertices.len() as u32;
            let mid = (dv(mesh, a) + dv(mesh, b)) * 0.5;
            mesh.vertices
                .push([mid.x as f32, mid.y as f32, mid.z as f32]);
            for face in [f, g] {
                let t = tris[face];
                let k = (0..3)
                    .find(|&k| {
                        let (u, v) = (t[k], t[(k + 1) % 3]);
                        (u == a && v == b) || (u == b && v == a)
                    })
                    .unwrap_or(0);
                let (u, v, w) = (t[k], t[(k + 1) % 3], t[(k + 2) % 3]);
                tris[face] = [u, m, w];
                tris.push([m, v, w]);
                touched[face] = true;
                touched.push(true);
            }
            grew = true;
        }
        if !grew {
            break;
        }
        flip_to_fit(mesh, &mut tris);
    }
    let inner: Vec<u32> = (first_new..mesh.vertices.len() as u32).collect();
    if inner.is_empty() {
        return tris;
    }
    // The faces round every corner that counts: the patch, and the model's
    // faces at the rim.
    let on_rim: std::collections::HashSet<u32> = rim.corners.iter().copied().collect();
    let mut faces_round: Vec<[u32; 3]> = tris.clone();
    for &v in &rim.corners {
        for &f in around.get(&v).map(Vec::as_slice).unwrap_or_default() {
            let t = &mesh.indices[f as usize * 3..f as usize * 3 + 3];
            faces_round.push([t[0], t[1], t[2]]);
        }
    }
    faces_round.sort_unstable();
    faces_round.dedup();
    let unknown: HashMap<u32, usize> = inner.iter().enumerate().map(|(k, &v)| (v, k)).collect();
    // Twice: the second time with the weights of the bent patch.
    for _ in 0..2 {
        // How strongly each edge pulls (the cotangents of the angles across
        // it) and the area round each corner, so the bending is measured
        // the same whatever the sizes of the faces.
        let mut pull: HashMap<(u32, u32), f64> = HashMap::new();
        let mut area: HashMap<u32, f64> = HashMap::new();
        for t in &faces_round {
            let p = t.map(|v| dv(mesh, v));
            let a = 0.5 * (p[1] - p[0]).cross(p[2] - p[0]).length();
            for k in 0..3 {
                *area.entry(t[k]).or_default() += a / 3.0;
                let (u, w) = (p[(k + 1) % 3] - p[k], p[(k + 2) % 3] - p[k]);
                let sin = u.cross(w).length().max(1e-12 * u.length() * w.length());
                let cot = (u.dot(w) / sin).clamp(-50.0, 50.0);
                let (i, j) = (t[(k + 1) % 3], t[(k + 2) % 3]);
                *pull.entry((i.min(j), i.max(j))).or_default() += 0.5 * cot;
            }
        }
        let mut near: HashMap<u32, Vec<(u32, f64)>> = HashMap::new();
        for (&(i, j), &w) in &pull {
            for (a, b) in [(i, j), (j, i)] {
                if unknown.contains_key(&a) || on_rim.contains(&a) {
                    near.entry(a).or_default().push((b, w));
                }
            }
        }
        // Each new corner and each rim corner gives one row: the bend there.
        // The new corners go where the rows add up to the least, by least
        // squares; with the rim corners counted, the patch meets the
        // surface round it without a crease.
        struct Row {
            cols: Vec<(usize, f64)>,
            known: DVec3,
        }
        let rows: Vec<Row> = inner
            .iter()
            .chain(rim.corners.iter())
            .map(|&v| {
                let list = near.get(&v).map(Vec::as_slice).unwrap_or_default();
                let scale = 1.0 / area.get(&v).copied().unwrap_or(1.0).max(1e-12).sqrt();
                let mut cols = Vec::with_capacity(list.len() + 1);
                let mut known = DVec3::ZERO;
                let mut total = 0.0;
                for &(m, w) in list {
                    total += w;
                    match unknown.get(&m) {
                        Some(&k) => cols.push((k, w * scale)),
                        None => known += dv(mesh, m) * (w * scale),
                    }
                }
                match unknown.get(&v) {
                    Some(&k) => cols.push((k, -total * scale)),
                    None => known -= dv(mesh, v) * (total * scale),
                }
                Row { cols, known }
            })
            .collect();
        let apply = |x: &[DVec3]| -> Vec<DVec3> {
            rows.iter()
                .map(|r| r.cols.iter().map(|&(k, c)| x[k] * c).sum())
                .collect()
        };
        let apply_back = |y: &[DVec3]| -> Vec<DVec3> {
            let mut out = vec![DVec3::ZERO; inner.len()];
            for (r, &yr) in rows.iter().zip(y) {
                for &(k, c) in &r.cols {
                    out[k] += yr * c;
                }
            }
            out
        };
        let dot =
            |a: &[DVec3], b: &[DVec3]| -> f64 { a.iter().zip(b).map(|(p, q)| p.dot(*q)).sum() };
        // Conjugate gradients on the least-squares problem.
        let mut x: Vec<DVec3> = inner.iter().map(|&v| dv(mesh, v)).collect();
        let mut r: Vec<DVec3> = rows
            .iter()
            .zip(apply(&x))
            .map(|(row, ax)| -row.known - ax)
            .collect();
        let mut s = apply_back(&r);
        let mut p = s.clone();
        let mut gamma = dot(&s, &s);
        let first = gamma;
        for _ in 0..4000 {
            if gamma <= first * 1e-24 || gamma <= 0.0 {
                break;
            }
            let q = apply(&p);
            let qq = dot(&q, &q);
            if qq <= 0.0 {
                break;
            }
            let alpha = gamma / qq;
            for (xi, &pi) in x.iter_mut().zip(&p) {
                *xi += pi * alpha;
            }
            for (ri, &qi) in r.iter_mut().zip(&q) {
                *ri -= qi * alpha;
            }
            s = apply_back(&r);
            let next = dot(&s, &s);
            let beta = next / gamma;
            gamma = next;
            for (pi, &si) in p.iter_mut().zip(&s) {
                *pi = si + *pi * beta;
            }
        }
        for (&v, p) in inner.iter().zip(&x) {
            if p.is_finite() {
                mesh.vertices[v as usize] = [p.x as f32, p.y as f32, p.z as f32];
            }
        }
    }
    tris
}

/// Each edge of a patch and the patch faces beside it.
fn patch_edges(tris: &[[u32; 3]]) -> HashMap<(u32, u32), Vec<usize>> {
    let mut owners: HashMap<(u32, u32), Vec<usize>> = HashMap::new();
    for (f, t) in tris.iter().enumerate() {
        for k in 0..3 {
            let (a, b) = (t[k], t[(k + 1) % 3]);
            owners.entry((a.min(b), a.max(b))).or_default().push(f);
        }
    }
    owners
}

/// Flips edges inside a patch whose two faces make a thin pair, until no
/// two corners across an edge see it at more than half a turn between
/// them: the faces come out as round as they can be.
fn flip_to_fit(mesh: &Mesh, tris: &mut [[u32; 3]]) {
    let angle_at = |c: u32, a: u32, b: u32| {
        let (pc, pa, pb) = (dv(mesh, c), dv(mesh, a), dv(mesh, b));
        let angle = (pa - pc).angle_between(pb - pc);
        if angle.is_finite() { angle } else { 0.0 }
    };
    let normal =
        |t: [u32; 3]| (dv(mesh, t[1]) - dv(mesh, t[0])).cross(dv(mesh, t[2]) - dv(mesh, t[0]));
    for _ in 0..60 {
        let owners = patch_edges(tris);
        let mut touched = vec![false; tris.len()];
        let mut flipped = false;
        let mut edges: Vec<(&(u32, u32), &Vec<usize>)> = owners.iter().collect();
        edges.sort_unstable_by_key(|(e, _)| **e);
        for (&(lo, hi), fs) in edges {
            let [f, g] = fs.as_slice() else {
                continue;
            };
            let (f, g) = (*f, *g);
            if touched[f] || touched[g] {
                continue;
            }
            // f runs a → b → c, g runs b → a → d.
            let Some(k) = (0..3).find(|&k| {
                let (u, v) = (tris[f][k], tris[f][(k + 1) % 3]);
                (u, v) == (lo, hi) || (u, v) == (hi, lo)
            }) else {
                continue;
            };
            let (a, b, c) = (tris[f][k], tris[f][(k + 1) % 3], tris[f][(k + 2) % 3]);
            let Some(&d) = tris[g].iter().find(|&&v| v != a && v != b) else {
                continue;
            };
            if c == d || owners.contains_key(&(c.min(d), c.max(d))) {
                continue;
            }
            if angle_at(c, a, b) + angle_at(d, a, b) <= PI + 1e-9 {
                continue;
            }
            let (nf, ng) = ([c, a, d], [d, b, c]);
            let before = normal(tris[f]) + normal(tris[g]);
            if normal(nf).dot(before) <= 0.0 || normal(ng).dot(before) <= 0.0 {
                continue;
            }
            tris[f] = nf;
            tris[g] = ng;
            touched[f] = true;
            touched[g] = true;
            flipped = true;
        }
        if !flipped {
            break;
        }
    }
}

// ---------------------------------------------------------------------------
// Parts

struct Part {
    faces: Vec<u32>,
    lo: DVec3,
    hi: DVec3,
    volume: f64,
}

/// The pieces of surface that share no corner with each other.
fn parts_of(mesh: &Mesh) -> Vec<Part> {
    let mut uf = UnionFind::new(mesh.vertices.len());
    for t in mesh.indices.chunks_exact(3) {
        uf.union(t[0], t[1]);
        uf.union(t[0], t[2]);
    }
    let mut index: HashMap<u32, usize> = HashMap::new();
    let mut parts: Vec<Part> = Vec::new();
    for (f, t) in mesh.indices.chunks_exact(3).enumerate() {
        let root = uf.find(t[0]);
        let k = *index.entry(root).or_insert_with(|| {
            parts.push(Part {
                faces: Vec::new(),
                lo: DVec3::splat(f64::MAX),
                hi: DVec3::splat(f64::MIN),
                volume: 0.0,
            });
            parts.len() - 1
        });
        let part = &mut parts[k];
        part.faces.push(f as u32);
        let (a, b, c) = (dv(mesh, t[0]), dv(mesh, t[1]), dv(mesh, t[2]));
        part.lo = part.lo.min(a).min(b).min(c);
        part.hi = part.hi.max(a).max(b).max(c);
        part.volume += a.dot(b.cross(c)) / 6.0;
    }
    parts
}

fn face_parts(parts: &[Part], faces: usize) -> Vec<u32> {
    let mut of = vec![0u32; faces];
    for (k, part) in parts.iter().enumerate() {
        for &f in &part.faces {
            of[f as usize] = k as u32;
        }
    }
    of
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PartKind {
    Solid,
    Hollow,
    Tiny,
    Hidden,
}

/// Which parts are solid, hollows, tiny or hidden inside another. A part
/// is tiny when it is smaller across than `share` of the biggest part, or
/// so flat it has no inside; the biggest part never is. A part inside
/// another that faces the same way adds nothing and is hidden; one that
/// faces the other way is a hollow.
fn sort_parts(mesh: &Mesh, parts: &[Part], share: f32) -> Vec<PartKind> {
    let size = |p: &Part| (p.hi - p.lo).length();
    let biggest = parts
        .iter()
        .enumerate()
        .max_by(|a, b| size(a.1).total_cmp(&size(b.1)))
        .map(|(k, _)| k);
    let shells: Vec<Vec<u32>> = parts.iter().map(|p| p.faces.clone()).collect();
    let parents = if parts.len() > 1 {
        mesh.shell_parents(&shells)
    } else {
        vec![None; parts.len()]
    };
    let top = biggest.map_or(0.0, |k| size(&parts[k]));
    parts
        .iter()
        .enumerate()
        .map(|(k, part)| {
            // So thin, or so folded on itself, that there is nothing inside.
            let flat = (part.hi - part.lo).min_element() < 0.005
                || part.volume.abs() < 1e-6 * size(part).powi(3);
            if Some(k) != biggest
                && parts.len() > 1
                && (size(part) < f64::from(share) * top || flat)
            {
                return PartKind::Tiny;
            }
            match parents[k] {
                Some(p) if (parts[p].volume > 0.0) == (part.volume > 0.0) => PartKind::Hidden,
                Some(_) if part.volume < 0.0 => PartKind::Hollow,
                _ => PartKind::Solid,
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Overlaps

/// Faces that pass through another face or lie on one, by testing each
/// against those near it. `None` when stopped.
pub fn crossing_faces(mesh: &Mesh, cancel: Option<&CancelToken>) -> Option<Vec<u32>> {
    let bvh = Bvh::build(&mesh.vertices, &mesh.indices);
    let (lo, hi) = mesh.bounds()?;
    let size = (Vec3::from_array(hi) - Vec3::from_array(lo)).length() as f64;
    let eps = (size * 1e-7).max(1e-9);
    let pad = Vec3::splat(eps as f32 * 4.0);
    let faces = mesh.triangle_count();
    let crossed: Vec<bool> = (0..faces)
        .into_par_iter()
        .map_init(Vec::new, |near, f| {
            if f % 4096 == 0 && cancel.is_some_and(CancelToken::is_cancelled) {
                return false;
            }
            let t = &mesh.indices[f * 3..f * 3 + 3];
            let p = |k: usize| Vec3::from_array(mesh.vertices[t[k] as usize]);
            let (a, b, c) = (p(0), p(1), p(2));
            bvh.triangles_in_box(a.min(b).min(c) - pad, a.max(b).max(c) + pad, near);
            near.iter()
                .any(|&g| g as usize != f && faces_cross(mesh, f, g as usize, eps))
        })
        .collect();
    if cancel.is_some_and(CancelToken::is_cancelled) {
        return None;
    }
    Some(
        crossed
            .iter()
            .enumerate()
            .filter(|(_, c)| **c)
            .map(|(f, _)| f as u32)
            .collect(),
    )
}

fn faces_cross(mesh: &Mesh, f: usize, g: usize, eps: f64) -> bool {
    let tf = &mesh.indices[f * 3..f * 3 + 3];
    let tg = &mesh.indices[g * 3..g * 3 + 3];
    match tf.iter().filter(|v| tg.contains(v)).count() {
        // The same face twice.
        3 => true,
        // Neighbours across an edge.
        2 => false,
        _ => {
            let pf = [dv(mesh, tf[0]), dv(mesh, tf[1]), dv(mesh, tf[2])];
            let pg = [dv(mesh, tg[0]), dv(mesh, tg[1]), dv(mesh, tg[2])];
            triangles_cross(&pf, &pg, eps)
        }
    }
}

/// The triangles pass through each other: they meet along a line of some
/// length that runs through the inside of both, or lie in one plane and
/// share some area. Touching along an edge or at a point does not count.
fn triangles_cross(a: &[DVec3; 3], b: &[DVec3; 3], eps: f64) -> bool {
    let na = (a[1] - a[0]).cross(a[2] - a[0]).normalize_or_zero();
    let nb = (b[1] - b[0]).cross(b[2] - b[0]).normalize_or_zero();
    if na == DVec3::ZERO || nb == DVec3::ZERO {
        return false;
    }
    // Each triangle's corners against the other's plane.
    let db = b.map(|p| na.dot(p - a[0]));
    let da = a.map(|p| nb.dot(p - b[0]));
    if db.iter().all(|d| d.abs() <= eps) {
        return coplanar_overlap(a, b, eps);
    }
    let straddles = |d: &[f64; 3]| d.iter().any(|&x| x > eps) && d.iter().any(|&x| x < -eps);
    if !straddles(&da) || !straddles(&db) {
        return false;
    }
    let line = na.cross(nb).normalize_or_zero();
    if line == DVec3::ZERO {
        return false;
    }
    // Where each triangle meets the other's plane, as a span along the
    // line the two planes share.
    let span = |t: &[DVec3; 3], d: &[f64; 3]| {
        let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
        for k in 0..3 {
            let m = (k + 1) % 3;
            let mut take = |p: DVec3| {
                let s = line.dot(p);
                lo = lo.min(s);
                hi = hi.max(s);
            };
            if d[k].abs() <= eps {
                take(t[k]);
            }
            if (d[k] > eps && d[m] < -eps) || (d[k] < -eps && d[m] > eps) {
                take(t[k] + (t[m] - t[k]) * (d[k] / (d[k] - d[m])));
            }
        }
        (lo, hi)
    };
    let (a0, a1) = span(a, &da);
    let (b0, b1) = span(b, &db);
    a1.min(b1) - a0.max(b0) > eps
}

/// Two triangles in one plane that share some area.
fn coplanar_overlap(a: &[DVec3; 3], b: &[DVec3; 3], eps: f64) -> bool {
    let n = (a[1] - a[0]).cross(a[2] - a[0]);
    let len = n.length();
    if len < 1e-300 {
        return false;
    }
    let n = n / len;
    if b.iter().any(|p| n.dot(*p - a[0]).abs() > eps * 8.0) {
        return false;
    }
    let axis = n.abs();
    let flat = |p: DVec3| {
        if axis.x >= axis.y && axis.x >= axis.z {
            DVec2::new(p.y, p.z)
        } else if axis.y >= axis.z {
            DVec2::new(p.x, p.z)
        } else {
            DVec2::new(p.x, p.y)
        }
    };
    let a2 = a.map(flat);
    let b2 = b.map(flat);
    // Separating axis test: any edge normal that keeps them apart (or just
    // touching) means no shared area.
    for tri in [&a2, &b2] {
        for k in 0..3 {
            let e = tri[(k + 1) % 3] - tri[k];
            let axis = DVec2::new(-e.y, e.x);
            let l = axis.length();
            if l < 1e-300 {
                continue;
            }
            let axis = axis / l;
            let span = |t: &[DVec2; 3]| {
                let d = t.map(|p| p.dot(axis));
                (d[0].min(d[1]).min(d[2]), d[0].max(d[1]).max(d[2]))
            };
            let (a0, a1) = span(&a2);
            let (b0, b1) = span(&b2);
            if a1 <= b0 + eps || b1 <= a0 + eps {
                return false;
            }
        }
    }
    true
}

// ---------------------------------------------------------------------------
// Thin walls

/// Faces on walls thinner than `limit_mm`, measured straight in from each
/// face to the wall opposite, with the model at `scale`; and the thinnest
/// wall found. `None` when stopped.
pub fn thin_faces(
    mesh: &Mesh,
    scale: Vec3,
    limit_mm: f32,
    cancel: Option<&CancelToken>,
) -> Option<(Vec<u32>, Option<f32>)> {
    let scaled = mesh.transformed(|p| [p[0] * scale.x, p[1] * scale.y, p[2] * scale.z]);
    let mirrored = scale.x * scale.y * scale.z < 0.0;
    let bvh = Bvh::build(&scaled.vertices, &scaled.indices);
    let nudge = 1e-4f32;
    let touch = 0.005f32;
    /// How far the side rays lean from straight in.
    const TILT: f32 = 25.0 * std::f32::consts::PI / 180.0;
    let found: Vec<Option<f32>> = (0..scaled.triangle_count())
        .into_par_iter()
        .map(|f| {
            if f % 4096 == 0 && cancel.is_some_and(CancelToken::is_cancelled) {
                return None;
            }
            let t = &scaled.indices[f * 3..f * 3 + 3];
            let p = |k: usize| Vec3::from_array(scaled.vertices[t[k] as usize]);
            let (a, b, c) = (p(0), p(1), p(2));
            let mut n = (b - a).cross(c - a).normalize_or_zero();
            if n == Vec3::ZERO {
                return None;
            }
            if mirrored {
                n = -n;
            }
            let start = (a + b + c) / 3.0 - n * nudge;
            // The wall opposite faces away from this one. Surfaces closer
            // than `touch` cross or touch here: the crossing check has them.
            let across = |dir: Vec3, reach: f32| {
                bvh.raycast(start, dir, reach)
                    .filter(|hit| hit.normal.dot(n) < -0.1 && hit.t + nudge > touch)
                    .map(|hit| hit.t + nudge)
            };
            let t = across(-n, limit_mm)?;
            // Rays leaning out to the sides must mostly agree, so a sharp
            // edge, where only the straight ray meets the far face soon,
            // is not taken for a thin wall.
            let (u, v) = n.any_orthonormal_pair();
            let (sin, cos) = TILT.sin_cos();
            let agree = [u, -u, v, -v]
                .into_iter()
                .filter(|&side| across(-n * cos + side * sin, limit_mm / cos).is_some())
                .count();
            (agree >= 2).then_some(t)
        })
        .collect();
    if cancel.is_some_and(CancelToken::is_cancelled) {
        return None;
    }
    let mut faces = Vec::new();
    let mut thinnest: Option<f32> = None;
    for (f, t) in found.iter().enumerate() {
        if let Some(t) = *t
            && t < limit_mm
        {
            faces.push(f as u32);
            thinnest = Some(thinnest.map_or(t, |m| m.min(t)));
        }
    }
    Some((faces, thinnest))
}

// ---------------------------------------------------------------------------
// Joining overlaps

/// Joins parts that pass through each other into one exact solid. Each
/// part must be closed; hollows stay with the part round them.
pub fn join_overlaps(
    mesh: &Mesh,
    settings: &Settings,
    cancel: Option<&CancelToken>,
) -> Result<Mesh, String> {
    let (mut work, _) = fix(mesh, Fix::Turn, settings);
    drop_unused_corners(&mut work);
    let parts = parts_of(&work);
    let shells: Vec<Vec<u32>> = parts.iter().map(|p| p.faces.clone()).collect();
    let parents = if parts.len() > 1 {
        work.shell_parents(&shells)
    } else {
        vec![None]
    };
    let mut groups: Vec<Vec<u32>> = Vec::new();
    let mut group_of = vec![usize::MAX; parts.len()];
    for (k, part) in parts.iter().enumerate() {
        if part.volume > 0.0 || parents[k].is_none() {
            group_of[k] = groups.len();
            groups.push(part.faces.clone());
        }
    }
    for (k, part) in parts.iter().enumerate() {
        if group_of[k] == usize::MAX
            && let Some(p) = parents[k]
            && group_of[p] != usize::MAX
        {
            groups[group_of[p]].extend(&part.faces);
        }
    }
    let mut solids = Vec::with_capacity(groups.len());
    for faces in &groups {
        let piece = Mesh {
            vertices: work.vertices.clone(),
            indices: faces
                .iter()
                .flat_map(|&f| {
                    let f = f as usize;
                    [
                        work.indices[f * 3],
                        work.indices[f * 3 + 1],
                        work.indices[f * 3 + 2],
                    ]
                })
                .collect(),
        };
        let mut piece = piece;
        drop_unused_corners(&mut piece);
        if !piece.health().closed() {
            return Err(
                "A part still has holes. Fix all closes them first, or Rebuild as one solid takes it as it is."
                    .into(),
            );
        }
        solids.push(csg::Solid::from_mesh(&piece).map_err(|e| e.to_string())?);
    }
    let joined = csg::Solid::union_all(solids, cancel)
        .map_err(|e| e.to_string())?
        .ok_or("Nothing would be left.")?;
    Ok(joined.to_mesh())
}

// ---------------------------------------------------------------------------
// Rebuilding as one solid

/// Where a ray along one axis crosses the surface, column by column.
struct Columns {
    /// Each column's crossings as (place along the axis, +1 going in or
    /// -1 coming out), sorted, in `cross[start[c]..start[c + 1]]`.
    cross: Vec<(f32, i8)>,
    start: Vec<u32>,
}

impl Columns {
    /// Columns along `axis` through the grid points of the other two axes,
    /// nudged off the grid a hair so they miss edges and corners.
    fn build(mesh: &Mesh, axis: usize, origin: DVec3, step: f64, dims: [usize; 3]) -> Columns {
        let (u, v) = match axis {
            0 => (1, 2),
            1 => (0, 2),
            _ => (0, 1),
        };
        let (nu, nv) = (dims[u], dims[v]);
        let nudge = [step * 0.000_371, step * 0.000_613];
        let mut hits: Vec<(u32, f32, i8)> = mesh
            .indices
            .par_chunks_exact(3)
            .fold(Vec::new, |mut out, t| {
                let p = [dv(mesh, t[0]), dv(mesh, t[1]), dv(mesh, t[2])];
                let n = (p[1] - p[0]).cross(p[2] - p[0]);
                if n[axis] == 0.0 {
                    return out;
                }
                let sign: i8 = if n[axis] > 0.0 { -1 } else { 1 };
                let q = p.map(|x| DVec2::new(x[u], x[v]));
                let area = (q[1] - q[0]).perp_dot(q[2] - q[0]);
                if area.abs() < 1e-300 {
                    return out;
                }
                let lo = q[0].min(q[1]).min(q[2]);
                let hi = q[0].max(q[1]).max(q[2]);
                let first = |x: f64, o: f64, d: f64| ((x - o - d) / step).ceil().max(0.0) as usize;
                let last = |x: f64, o: f64, d: f64| ((x - o - d) / step).floor() as i64;
                let (iu0, iv0) = (
                    first(lo.x, origin[u], nudge[0]),
                    first(lo.y, origin[v], nudge[1]),
                );
                let (iu1, iv1) = (
                    last(hi.x, origin[u], nudge[0]),
                    last(hi.y, origin[v], nudge[1]),
                );
                if iu1 < 0 || iv1 < 0 {
                    return out;
                }
                let iu1 = (iu1 as usize).min(nu - 1);
                let iv1 = (iv1 as usize).min(nv - 1);
                for iu in iu0..=iu1 {
                    for iv in iv0..=iv1 {
                        let s = DVec2::new(
                            origin[u] + iu as f64 * step + nudge[0],
                            origin[v] + iv as f64 * step + nudge[1],
                        );
                        let w0 = (q[2] - q[1]).perp_dot(s - q[1]) / area;
                        let w1 = (q[0] - q[2]).perp_dot(s - q[2]) / area;
                        let w2 = 1.0 - w0 - w1;
                        if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                            continue;
                        }
                        let along = w0 * p[0][axis] + w1 * p[1][axis] + w2 * p[2][axis];
                        out.push(((iu * nv + iv) as u32, along as f32, sign));
                    }
                }
                out
            })
            .reduce(Vec::new, |mut a, mut b| {
                a.append(&mut b);
                a
            });
        hits.par_sort_unstable_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
        let mut start = vec![0u32; nu * nv + 1];
        for &(c, _, _) in &hits {
            start[c as usize + 1] += 1;
        }
        for c in 0..nu * nv {
            start[c + 1] += start[c];
        }
        Columns {
            cross: hits.into_iter().map(|(_, at, s)| (at, s)).collect(),
            start,
        }
    }

    fn column(&self, c: usize) -> &[(f32, i8)] {
        &self.cross[self.start[c] as usize..self.start[c + 1] as usize]
    }

    /// Inside-or-not at each grid point along one column, by winding.
    fn fill(&self, c: usize, origin: f64, step: f64, out: &mut [bool]) {
        let col = self.column(c);
        let mut at = 0;
        let mut winding = 0i32;
        for (k, slot) in out.iter_mut().enumerate() {
            let x = (origin + k as f64 * step) as f32;
            while at < col.len() && col[at].0 < x {
                winding += i32::from(col[at].1);
                at += 1;
            }
            *slot = winding != 0;
        }
    }
}

/// Rebuilds the model as one closed solid through a grid `detail` steps
/// along its longest side. The inside is found by winding along all three
/// axes, with a vote, so a hole one way is outvoted by the other two; a
/// new surface is laid through the grid where inside meets outside, at the
/// true distance from the old surface, and simplified within a quarter
/// step. Fixes overlaps, holes and tangles at once; edges round off to
/// about one step.
pub fn rebuild_solid(
    mesh: &Mesh,
    detail: u32,
    cancel: Option<&CancelToken>,
) -> Result<Mesh, String> {
    let stopped = || cancel.is_some_and(CancelToken::is_cancelled);
    // Faces turned one way first, so winding means inside.
    let (mut work, _) = fix(mesh, Fix::Turn, &Settings::default());
    drop_unused_corners(&mut work);
    let (lo, hi) = work.bounds().ok_or("That model has no triangles.")?;
    let lo = DVec3::new(f64::from(lo[0]), f64::from(lo[1]), f64::from(lo[2]));
    let hi = DVec3::new(f64::from(hi[0]), f64::from(hi[1]), f64::from(hi[2]));
    let step = (hi - lo).max_element() / f64::from(detail.clamp(8, 768));
    if step <= 0.0 || !step.is_finite() {
        return Err("That model is too small to rebuild.".into());
    }
    let origin = lo - DVec3::splat(step * 1.5);
    let dims: [usize; 3] =
        std::array::from_fn(|a| (((hi[a] - lo[a]) + 3.0 * step) / step).ceil() as usize + 1);
    let [nx, ny, nz] = dims;
    let cols: Vec<Columns> = (0..3)
        .map(|a| Columns::build(&work, a, origin, step, dims))
        .collect();
    if stopped() {
        return Err("Stopped".into());
    }
    let bvh = Bvh::build(&work.vertices, &work.indices);
    let far = (2.0 * step) as f32;
    // Inside-or-not for every point of one layer, by vote. Layers come in
    // order, so each column along z keeps its place and winding so far.
    let mut along_z = vec![(0u32, 0i32); nx * ny];
    let mut layer_inside = |k: usize| -> Vec<bool> {
        let z = (origin.z + k as f64 * step) as f32;
        // Along x: column (j, k) gives the row of points along i.
        let along_x: Vec<Vec<bool>> = (0..ny)
            .into_par_iter()
            .map(|j| {
                let mut one = vec![false; nx];
                cols[0].fill(j * nz + k, origin.x, step, &mut one);
                one
            })
            .collect();
        // Along y: column (i, k) gives the points along j.
        let along_y: Vec<Vec<bool>> = (0..nx)
            .into_par_iter()
            .map(|i| {
                let mut one = vec![false; ny];
                cols[1].fill(i * nz + k, origin.y, step, &mut one);
                one
            })
            .collect();
        along_z
            .par_iter_mut()
            .enumerate()
            .map(|(c, (at, winding))| {
                let col = cols[2].column(c);
                while let Some(&(place, sign)) = col.get(*at as usize)
                    && place < z
                {
                    *winding += i32::from(sign);
                    *at += 1;
                }
                let (i, j) = (c / ny, c % ny);
                u8::from(*winding != 0) + u8::from(along_x[j][i]) + u8::from(along_y[i][j]) >= 2
            })
            .collect()
    };
    let point =
        |i: usize, j: usize, k: usize| origin + DVec3::new(i as f64, j as f64, k as f64) * step;
    // The distance from a point to the surface, negative inside, never zero.
    let value = |p: DVec3, inside: bool| -> f32 {
        let q = Vec3::new(p.x as f32, p.y as f32, p.z as f32);
        let d = bvh.closest_point(q, far).map_or(far, |hit| hit.0);
        let d = d.max(far * 1e-3);
        if inside { -d } else { d }
    };
    let mut out = Mesh::default();
    // Corners of the new surface, one per grid edge it crosses: edges in a
    // layer (along x, y and the xy diagonal) and edges up to the next
    // (z, xz, yz, xyz), by where they start.
    let flat_len = nx * ny;
    let mut below_edges = vec![NONE; flat_len * 3];
    let mut above_edges = vec![NONE; flat_len * 3];
    let mut up_edges = vec![NONE; flat_len * 4];
    let mut inside_below = layer_inside(0);
    let mut value_below = vec![f32::NAN; flat_len];
    for k in 1..nz {
        if stopped() {
            return Err("Stopped".into());
        }
        let inside_above = layer_inside(k);
        let mut value_above = vec![f32::NAN; flat_len];
        above_edges.fill(NONE);
        up_edges.fill(NONE);
        // Cubes the surface passes through.
        let mixed: Vec<usize> = (0..(nx - 1) * (ny - 1))
            .into_par_iter()
            .filter(|&c| {
                let (i, j) = (c / (ny - 1), c % (ny - 1));
                let at = |i: usize, j: usize| i * ny + j;
                let corners = [at(i, j), at(i + 1, j), at(i, j + 1), at(i + 1, j + 1)];
                let first = inside_below[corners[0]];
                corners
                    .iter()
                    .any(|&c| inside_below[c] != first || inside_above[c] != first)
            })
            .collect();
        if mixed.is_empty() {
            inside_below = inside_above;
            value_below = value_above;
            std::mem::swap(&mut below_edges, &mut above_edges);
            continue;
        }
        // Distances at the corners of those cubes, worked out once each.
        let mut need_below = vec![false; flat_len];
        let mut need_above = vec![false; flat_len];
        for &c in &mixed {
            let (i, j) = (c / (ny - 1), c % (ny - 1));
            for (di, dj) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                let at = (i + di) * ny + j + dj;
                need_below[at] = true;
                need_above[at] = true;
            }
        }
        value_below
            .par_iter_mut()
            .enumerate()
            .filter(|(c, v)| need_below[*c] && v.is_nan())
            .for_each(|(c, v)| *v = value(point(c / ny, c % ny, k - 1), inside_below[c]));
        value_above
            .par_iter_mut()
            .enumerate()
            .filter(|(c, _)| need_above[*c])
            .for_each(|(c, v)| *v = value(point(c / ny, c % ny, k), inside_above[c]));
        for &c in &mixed {
            let (i, j) = (c / (ny - 1), c % (ny - 1));
            march_cube(
                [i, j, k - 1],
                ny,
                [&value_below, &value_above],
                &mut [&mut below_edges, &mut above_edges],
                &mut up_edges,
                &point,
                &mut out,
            );
        }
        inside_below = inside_above;
        value_below = value_above;
        std::mem::swap(&mut below_edges, &mut above_edges);
    }
    if out.indices.is_empty() {
        return Err("No inside was found to rebuild.".into());
    }
    out.drop_bad_faces();
    drop_unused_corners(&mut out);
    if stopped() {
        return Err("Stopped".into());
    }
    // Far fewer faces, all within a quarter step of the rebuilt surface.
    // Merging leaves slivers along straight edges; those are mended, and
    // the simpler mesh is kept only if it is still sound.
    match csg::Solid::from_mesh(&out).and_then(|s| s.simplify((step * 0.25) as f32)) {
        Ok(solid) if !solid.is_empty() => {
            let mut simpler = solid.to_mesh();
            simpler.drop_bad_faces();
            drop_unused_corners(&mut simpler);
            if check(&simpler, &Settings::default()).0.sound() {
                Ok(simpler)
            } else {
                Ok(out)
            }
        }
        _ => Ok(out),
    }
}

/// The six tetrahedra of a grid cube, as the axes taken in turn from the
/// low corner to the high one. Neighbouring cubes split their shared faces
/// the same way, so the surface closes.
const TETS: [[usize; 3]; 6] = [
    [0, 1, 2],
    [0, 2, 1],
    [1, 0, 2],
    [1, 2, 0],
    [2, 0, 1],
    [2, 1, 0],
];

#[allow(clippy::too_many_arguments)]
fn march_cube(
    base: [usize; 3],
    ny: usize,
    values: [&[f32]; 2],
    layer_edges: &mut [&mut Vec<u32>; 2],
    up_edges: &mut [u32],
    point: &dyn Fn(usize, usize, usize) -> DVec3,
    out: &mut Mesh,
) {
    let value_at = |o: [usize; 3]| values[o[2]][(base[0] + o[0]) * ny + base[1] + o[1]];
    for perm in TETS {
        let mut corners = [[0usize; 3]; 4];
        for s in 1..4 {
            corners[s] = corners[s - 1];
            corners[s][perm[s - 1]] = 1;
        }
        let f = corners.map(value_at);
        let inside: Vec<usize> = (0..4).filter(|&s| f[s] < 0.0).collect();
        if inside.is_empty() || inside.len() == 4 {
            continue;
        }
        let outside: Vec<usize> = (0..4).filter(|&s| f[s] >= 0.0).collect();
        let mut corner_on = |a: usize, b: usize| -> u32 {
            let (lo, hi) = if a < b { (a, b) } else { (b, a) };
            edge_corner(
                base,
                corners[lo],
                corners[hi],
                f[lo],
                f[hi],
                ny,
                layer_edges,
                up_edges,
                point,
                out,
            )
        };
        let tris: Vec<[u32; 3]> = match (inside.as_slice(), outside.as_slice()) {
            ([a], [b, c, d]) | ([b, c, d], [a]) => {
                vec![[corner_on(*a, *b), corner_on(*a, *c), corner_on(*a, *d)]]
            }
            ([a, b], [c, d]) => {
                let (ac, ad, bd, bc) = (
                    corner_on(*a, *c),
                    corner_on(*a, *d),
                    corner_on(*b, *d),
                    corner_on(*b, *c),
                );
                vec![[ac, ad, bd], [ac, bd, bc]]
            }
            _ => Vec::new(),
        };
        // Faces look from inside toward outside.
        let centre = |set: &[usize]| {
            set.iter()
                .map(|&s| {
                    let o = corners[s];
                    point(base[0] + o[0], base[1] + o[1], base[2] + o[2])
                })
                .sum::<DVec3>()
                / set.len() as f64
        };
        let out_dir = centre(&outside) - centre(&inside);
        for t in tris {
            let p = t.map(|v| {
                let q = out.vertices[v as usize];
                DVec3::new(f64::from(q[0]), f64::from(q[1]), f64::from(q[2]))
            });
            let n = (p[1] - p[0]).cross(p[2] - p[0]);
            if n.dot(out_dir) < 0.0 {
                out.indices.extend([t[0], t[2], t[1]]);
            } else {
                out.indices.extend(t);
            }
        }
    }
}

/// The surface's corner on the grid edge from `a` to `b` (offsets in the
/// cube at `base`, `a` the lower), made once and shared.
#[allow(clippy::too_many_arguments)]
fn edge_corner(
    base: [usize; 3],
    a: [usize; 3],
    b: [usize; 3],
    fa: f32,
    fb: f32,
    ny: usize,
    layer_edges: &mut [&mut Vec<u32>; 2],
    up_edges: &mut [u32],
    point: &dyn Fn(usize, usize, usize) -> DVec3,
    out: &mut Mesh,
) -> u32 {
    let d = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
    let at = (base[0] + a[0]) * ny + base[1] + a[1];
    let slot = if d[2] == 0 {
        let kind = match (d[0], d[1]) {
            (1, 0) => 0,
            (0, 1) => 1,
            _ => 2,
        };
        &mut layer_edges[a[2]][at * 3 + kind]
    } else {
        let kind = match (d[0], d[1]) {
            (0, 0) => 0,
            (1, 0) => 1,
            (0, 1) => 2,
            _ => 3,
        };
        &mut up_edges[at * 4 + kind]
    };
    if *slot != NONE {
        return *slot;
    }
    let pa = point(base[0] + a[0], base[1] + a[1], base[2] + a[2]);
    let pb = point(base[0] + b[0], base[1] + b[1], base[2] + b[2]);
    let t = f64::from(fa) / (f64::from(fa) - f64::from(fb));
    let p = pa + (pb - pa) * t.clamp(0.0, 1.0);
    let id = out.vertices.len() as u32;
    out.vertices.push([p.x as f32, p.y as f32, p.z as f32]);
    *slot = id;
    id
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::box_mesh;

    fn report(mesh: &Mesh) -> Report {
        check(mesh, &Settings::default()).0
    }

    fn fixed(mesh: &Mesh) -> (Mesh, Done) {
        fix(mesh, Fix::All, &Settings::default())
    }

    fn joined(parts: &[Mesh]) -> Mesh {
        let mut out = Mesh::default();
        for p in parts {
            out.append(p);
        }
        out
    }

    /// Every face with its own corners, each moved a hair: an STL that was
    /// never joined up.
    fn loose(mesh: &Mesh) -> Mesh {
        let mut out = Mesh::default();
        for (f, t) in mesh.indices.chunks_exact(3).enumerate() {
            for (k, &v) in t.iter().enumerate() {
                let p = mesh.vertices[v as usize];
                let wobble = ((f * 3 + k) % 7) as f32 * 1e-4;
                out.vertices.push([p[0] + wobble, p[1] - wobble, p[2]]);
                out.indices.push(out.vertices.len() as u32 - 1);
            }
        }
        out
    }

    fn without_faces(mesh: &Mesh, keep: impl Fn(usize, [[f32; 3]; 3]) -> bool) -> Mesh {
        let mut out = mesh.clone();
        out.indices = mesh
            .indices
            .chunks_exact(3)
            .enumerate()
            .filter(|(f, t)| keep(*f, [0, 1, 2].map(|k| mesh.vertices[t[k] as usize])))
            .flat_map(|(_, t)| [t[0], t[1], t[2]])
            .collect();
        out
    }

    fn closed(mesh: &Mesh) -> bool {
        mesh.health().closed()
    }

    /// A cube `n` mm across whose every side is a grid of 1 mm squares,
    /// so holes of any shape can be cut in it.
    fn grid_box(n: usize) -> Mesh {
        let mut mesh = Mesh::default();
        let mut index: HashMap<[i64; 3], u32> = HashMap::new();
        let s = n as f32;
        // Each side as a corner and two directions whose cross points out.
        let sides: [([f32; 3], [f32; 3], [f32; 3]); 6] = [
            ([0.0, 0.0, 0.0], [0.0, 1.0, 0.0], [1.0, 0.0, 0.0]),
            ([0.0, 0.0, s], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]),
            ([0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]),
            ([0.0, s, 0.0], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0]),
            ([0.0, 0.0, 0.0], [0.0, 0.0, 1.0], [0.0, 1.0, 0.0]),
            ([s, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]),
        ];
        for (o, u, v) in sides {
            let mut corner = |a: usize, b: usize| -> u32 {
                let p: [f32; 3] = std::array::from_fn(|k| o[k] + u[k] * a as f32 + v[k] * b as f32);
                let key = p.map(|c| (c * 1000.0).round() as i64);
                *index.entry(key).or_insert_with(|| {
                    mesh.vertices.push(p);
                    mesh.vertices.len() as u32 - 1
                })
            };
            let mut quads = Vec::new();
            for a in 0..n {
                for b in 0..n {
                    quads.push([
                        corner(a, b),
                        corner(a + 1, b),
                        corner(a + 1, b + 1),
                        corner(a, b + 1),
                    ]);
                }
            }
            for [p, q, r, t] in quads {
                mesh.indices.extend([p, q, r, p, r, t]);
            }
        }
        mesh
    }

    #[test]
    fn a_never_joined_stl_reads_as_loose_corners_and_comes_out_whole() {
        let cube = box_mesh([0.0, 0.0, 0.0], [10.0, 10.0, 10.0]);
        let scattered = loose(&cube);
        let r = report(&scattered);
        assert!(r.loose_corners > 20, "{r:?}");
        assert_eq!(r.holes, 0, "{r:?}");
        assert_eq!(r.open_edges, 0, "{r:?}");
        let (out, done) = fixed(&scattered);
        assert!(done.joined_corners > 20);
        assert!(closed(&out));
        assert!(
            (out.volume_mm3() - 1000.0).abs() < 1.0,
            "{}",
            out.volume_mm3()
        );
        assert!(report(&out).sound(), "{:?}", report(&out));
    }

    #[test]
    fn corners_a_hair_apart_across_a_grid_line_still_join() {
        let mut cube = box_mesh([0.0; 3], [10.0; 3]);
        let origin = cube.vertices.iter().position(|p| *p == [0.0; 3]).unwrap() as u32;
        // Just below zero is the next cell of a 0.001 mm grid over.
        cube.vertices.push([-0.0004, 0.0, 0.0]);
        let copy = cube.vertices.len() as u32 - 1;
        let slot = cube.indices.iter().position(|&i| i == origin).unwrap();
        cube.indices[slot] = copy;
        assert!(!closed(&cube));
        let r = report(&cube);
        assert_eq!(r.loose_corners, 1, "{r:?}");
        assert_eq!(r.holes, 0, "{r:?}");
        let (out, done) = fixed(&cube);
        assert_eq!(done.joined_corners, 1);
        assert!(closed(&out));
        assert_eq!(out.vertices.len(), 8);
    }

    #[test]
    fn a_missing_face_is_one_hole_and_closes_flat() {
        let cube = box_mesh([0.0, 0.0, 0.0], [10.0, 10.0, 10.0]);
        let open = without_faces(&cube, |_, p| !p.iter().all(|q| q[2] == 10.0));
        let r = report(&open);
        assert_eq!(r.holes, 1, "{r:?}");
        assert_eq!(r.open_edges, 4);
        assert!((r.largest_hole_mm - 200f32.sqrt()).abs() < 1e-3);
        let (out, done) = fixed(&open);
        assert_eq!(done.closed_holes, 1);
        assert!(closed(&out));
        assert!(
            (out.volume_mm3() - 1000.0).abs() < 1e-2,
            "{}",
            out.volume_mm3()
        );
    }

    #[test]
    fn an_l_shaped_hole_closes_without_faces_crossing() {
        let mut mesh = grid_box(4);
        // Cut an L out of the top: the first column and the first row.
        mesh = without_faces(&mesh, |_, p| {
            let top = p.iter().all(|q| q[2] == 4.0);
            let x = (p[0][0] + p[1][0] + p[2][0]) / 3.0;
            let y = (p[0][1] + p[1][1] + p[2][1]) / 3.0;
            !(top && x > 1.0 && x < 3.0 && y > 1.0 && y < 4.0 && !(x > 2.0 && y > 2.0))
        });
        let r = report(&mesh);
        assert_eq!(r.holes, 1, "{r:?}");
        let (out, _) = fixed(&mesh);
        assert!(closed(&out));
        assert!(
            (out.volume_mm3() - 64.0).abs() < 1e-2,
            "{}",
            out.volume_mm3()
        );
        assert_eq!(crossing_faces(&out, None).map(|f| f.len()), Some(0));
    }

    #[test]
    fn a_hole_round_a_corner_follows_the_corner() {
        let mesh = grid_box(4);
        // Take away the faces touching the top front corner region.
        let cut = without_faces(&mesh, |_, p| {
            !p.iter().all(|q| q[0] >= 2.0 && q[1] <= 2.0 && q[2] >= 2.0)
        });
        assert!(report(&cut).holes >= 1);
        let (out, _) = fixed(&cut);
        assert!(closed(&out));
        assert_eq!(crossing_faces(&out, None).map(|f| f.len()), Some(0));
        assert!(
            out.volume_mm3() > 60.0 && out.volume_mm3() < 64.5,
            "{}",
            out.volume_mm3()
        );
    }

    #[test]
    fn a_smooth_patch_keeps_to_the_curve_of_a_ball() {
        let ball = crate::shapes::uv_sphere([0.0, 0.0, 0.0], 10.0, 48, 64);
        // A cap off the top: 5 mm across, about 0.32 mm high.
        let cut = without_faces(&ball, |_, p| !p.iter().all(|q| q[2] > 9.0));
        // The rim is the ring at 9.24 mm; every corner above it is new.
        let gap = |mesh: &Mesh| -> f32 {
            mesh.vertices
                .iter()
                .filter(|p| p[2] > 9.25)
                .map(|p| (10.0 - Vec3::from_array(*p).length()).abs())
                .fold(0.0, f32::max)
        };
        let settings = Settings {
            smooth_fill: true,
            ..Settings::default()
        };
        let (flat, _) = fix(&cut, Fix::Holes, &Settings::default());
        let (smooth, done) = fix(&cut, Fix::Holes, &settings);
        assert_eq!(done.closed_holes, 1);
        assert!(closed(&smooth));
        assert!(
            smooth.vertices.len() > flat.vertices.len(),
            "the patch gained corners"
        );
        // A flat cap sits the cap's height (0.76 mm) below the ball at its
        // middle; the smooth patch keeps close to the ball all over.
        let off = gap(&smooth);
        assert!(off < 0.1, "{off}");
        assert!(smooth.volume_mm3() > flat.volume_mm3());
    }

    #[test]
    fn flipped_faces_and_inside_out_parts_end_up_facing_out() {
        let mut cube = box_mesh([0.0, 0.0, 0.0], [10.0, 10.0, 10.0]);
        for f in [1usize, 4, 7] {
            cube.indices.swap(f * 3 + 1, f * 3 + 2);
        }
        let r = report(&cube);
        assert_eq!(r.turned_faces, 3, "{r:?}");
        let (out, done) = fixed(&cube);
        assert_eq!(done.turned_faces, 3);
        assert!(out.signed_volume_mm3() > 999.0);
        assert_eq!(out.health().flipped, 0);
        let mut inside_out = box_mesh([0.0, 0.0, 0.0], [10.0, 10.0, 10.0]);
        inside_out.flip_winding();
        let r = report(&inside_out);
        assert_eq!(r.inside_out_parts, 1, "{r:?}");
        let (out, _) = fixed(&inside_out);
        assert!(out.signed_volume_mm3() > 999.0);
    }

    #[test]
    fn a_hollow_stays_hollow() {
        let outer = box_mesh([0.0, 0.0, 0.0], [10.0, 10.0, 10.0]);
        let mut inner = box_mesh([2.0, 2.0, 2.0], [8.0, 8.0, 8.0]);
        inner.flip_winding();
        let hollow = joined(&[outer, inner]);
        let r = report(&hollow);
        assert_eq!(r.hollows, 1, "{r:?}");
        assert_eq!(r.parts, 1);
        assert!(r.sound(), "{r:?}");
        let (out, done) = fixed(&hollow);
        assert!(!done.changed(), "{done:?}");
        assert!((out.signed_volume_mm3() - (1000.0 - 216.0)).abs() < 1e-2);
    }

    #[test]
    fn fill_makes_a_hollow_solid_and_drops_what_sat_inside() {
        let outer = box_mesh([0.0, 0.0, 0.0], [10.0, 10.0, 10.0]);
        let mut inner = box_mesh([2.0, 2.0, 2.0], [8.0, 8.0, 8.0]);
        inner.flip_winding();
        // A ball in the hollow, as a rattle or a part left in a shell.
        let ball = box_mesh([4.0, 4.0, 4.0], [6.0, 6.0, 6.0]);
        let mesh = joined(&[outer.clone(), inner.clone(), ball]);
        let r = report(&mesh);
        assert_eq!(r.hollows, 1, "{r:?}");
        let row = r
            .rows()
            .into_iter()
            .find(|row| row.label == "Hollows")
            .unwrap();
        assert_eq!(row.fix, Some(Fix::Cavities));
        // Fix all keeps it.
        let (_, done) = fixed(&mesh);
        assert_eq!(done.filled_hollows, 0);
        let (out, done) = fix(&mesh, Fix::Cavities, &Settings::default());
        assert_eq!(done.filled_hollows, 1, "{done:?}");
        assert_eq!(done.removed_hidden, 1, "{done:?}");
        assert!(
            done.summary().contains("filled 1 hollow"),
            "{}",
            done.summary()
        );
        assert_eq!(out.triangle_count(), 12);
        assert!((out.signed_volume_mm3() - 1000.0).abs() < 1e-2);
        let after = report(&out);
        assert_eq!((after.hollows, after.parts), (0, 1), "{after:?}");
        // A solid model has nothing to fill.
        let (same, done) = fix(&outer, Fix::Cavities, &Settings::default());
        assert!(!done.changed());
        assert_eq!(same.triangle_count(), 12);
        // Two hollows side by side both fill.
        let mut second = box_mesh([8.5, 8.5, 8.5], [9.5, 9.5, 9.5]);
        second.flip_winding();
        let mut first = box_mesh([1.0, 1.0, 1.0], [7.0, 7.0, 7.0]);
        first.flip_winding();
        let two = joined(&[outer, first, second]);
        let (out, done) = fix(
            &two,
            Fix::Cavities,
            &Settings {
                tiny_share: 0.0,
                ..Settings::default()
            },
        );
        assert_eq!(done.filled_hollows, 2, "{done:?}");
        assert!((out.signed_volume_mm3() - 1000.0).abs() < 1e-2);
    }

    #[test]
    fn cubes_touching_at_a_corner_come_apart() {
        let a = box_mesh([0.0, 0.0, 0.0], [1.0, 1.0, 1.0]);
        let b = box_mesh([1.0, 1.0, 1.0], [2.0, 2.0, 2.0]);
        let mut both = joined(&[a, b]);
        both.weld(1e-6);
        assert_eq!(both.vertices.len(), 15);
        let r = report(&both);
        assert_eq!(r.pinched_corners, 1, "{r:?}");
        assert_eq!(r.doubled_edges, 0);
        let (out, done) = fixed(&both);
        assert_eq!(done.split_corners, 1);
        assert_eq!(out.vertices.len(), 16);
        assert!(closed(&out));
        assert_eq!(report(&out).parts, 2);
    }

    #[test]
    fn cubes_touching_along_an_edge_come_apart() {
        let a = box_mesh([0.0, 0.0, 0.0], [1.0, 1.0, 1.0]);
        let b = box_mesh([1.0, 1.0, 0.0], [2.0, 2.0, 1.0]);
        let mut both = joined(&[a, b]);
        both.weld(1e-6);
        let r = report(&both);
        assert_eq!(r.doubled_edges, 1, "{r:?}");
        let (out, done) = fixed(&both);
        assert_eq!(done.split_edges, 1);
        assert!(closed(&out), "{:?}", out.health());
        assert_eq!(report(&out).parts, 2);
        assert!((out.signed_volume_mm3() - 2.0).abs() < 1e-4);
    }

    #[test]
    fn a_fin_on_a_cube_is_cut_loose_and_cleared() {
        let mut cube = box_mesh([0.0, 0.0, 0.0], [10.0, 10.0, 10.0]);
        let a = cube
            .vertices
            .iter()
            .position(|p| *p == [0.0, 0.0, 10.0])
            .unwrap() as u32;
        let b = cube
            .vertices
            .iter()
            .position(|p| *p == [10.0, 0.0, 10.0])
            .unwrap() as u32;
        cube.vertices.push([5.0, -5.0, 15.0]);
        cube.indices.extend([a, b, cube.vertices.len() as u32 - 1]);
        let r = report(&cube);
        assert_eq!(r.doubled_edges, 1, "{r:?}");
        let (out, _) = fixed(&cube);
        assert!(closed(&out), "{:?}", out.health());
        assert!((out.signed_volume_mm3() - 1000.0).abs() < 1e-2);
        assert_eq!(report(&out).parts, 1);
    }

    #[test]
    fn a_speck_beside_a_model_is_a_tiny_part() {
        let big = box_mesh([0.0, 0.0, 0.0], [20.0, 20.0, 20.0]);
        let speck = box_mesh([30.0, 0.0, 0.0], [30.1, 0.1, 0.1]);
        let both = joined(&[big, speck]);
        let r = report(&both);
        assert_eq!(r.tiny_parts, 1, "{r:?}");
        assert_eq!(r.parts, 1);
        let (out, done) = fixed(&both);
        assert_eq!(done.removed_parts, 1);
        assert!((out.volume_mm3() - 8000.0).abs() < 1e-2);
        // A single small model is never tiny.
        assert_eq!(report(&box_mesh([0.0; 3], [0.1; 3])).tiny_parts, 0);
    }

    #[test]
    fn a_part_hidden_inside_another_is_removed() {
        let big = box_mesh([0.0, 0.0, 0.0], [10.0, 10.0, 10.0]);
        let inner = box_mesh([4.0, 4.0, 4.0], [6.0, 6.0, 6.0]);
        let both = joined(&[big, inner]);
        let r = report(&both);
        assert_eq!(r.hidden_parts, 1, "{r:?}");
        assert_eq!(r.hollows, 0);
        let (out, done) = fixed(&both);
        assert_eq!(done.removed_hidden, 1);
        assert_eq!(out.triangle_count(), 12);
    }

    #[test]
    fn overlapping_cubes_cross_and_join_into_one() {
        let a = box_mesh([0.0, 0.0, 0.0], [2.0, 2.0, 2.0]);
        let b = box_mesh([1.0, 1.0, 1.0], [3.0, 3.0, 3.0]);
        let both = joined(&[a.clone(), b]);
        let crossing = crossing_faces(&both, None).unwrap();
        assert!(!crossing.is_empty());
        assert_eq!(crossing_faces(&a, None).map(|f| f.len()), Some(0));
        let out = join_overlaps(&both, &Settings::default(), None).unwrap();
        assert!(closed(&out));
        assert!(
            (out.volume_mm3() - 15.0).abs() < 1e-3,
            "{}",
            out.volume_mm3()
        );
        assert_eq!(crossing_faces(&out, None).map(|f| f.len()), Some(0));
        // Cubes face to face share area: that counts as an overlap too.
        let c = box_mesh([2.0, 0.0, 0.0], [4.0, 2.0, 2.0]);
        let touching = joined(&[a, c]);
        assert!(!crossing_faces(&touching, None).unwrap().is_empty());
    }

    #[test]
    fn thin_walls_are_found_and_thick_ones_are_not() {
        let plate = box_mesh([0.0, 0.0, 0.0], [10.0, 10.0, 0.2]);
        let (faces, thinnest) = thin_faces(&plate, Vec3::ONE, 0.4, None).unwrap();
        assert_eq!(faces.len(), 4, "top and bottom");
        assert!((thinnest.unwrap() - 0.2).abs() < 1e-3);
        let cube = box_mesh([0.0, 0.0, 0.0], [5.0, 5.0, 5.0]);
        assert!(
            thin_faces(&cube, Vec3::ONE, 0.4, None)
                .unwrap()
                .0
                .is_empty()
        );
        // Scaled to a twentieth, the cube's walls are a quarter mm: thin.
        let (faces, _) = thin_faces(&cube, Vec3::splat(0.05), 0.4, None).unwrap();
        assert_eq!(faces.len(), 12);
    }

    #[test]
    fn rebuilding_turns_open_overlapping_boxes_into_one_solid() {
        let a = box_mesh([0.0, 0.0, 0.0], [10.0, 10.0, 10.0]);
        let b = box_mesh([5.0, 5.0, 5.0], [15.0, 15.0, 15.0]);
        // A face off each: no exact inside any more.
        let a = without_faces(&a, |f, _| f != 0);
        let b = without_faces(&b, |f, _| f != 5);
        let both = joined(&[a, b]);
        let out = rebuild_solid(&both, 48, None).unwrap();
        assert!(closed(&out), "{:?}", out.health());
        // The union holds 2000 - 125 mm³; edges round off a little.
        let v = out.volume_mm3();
        assert!((v - 1875.0).abs() < 60.0, "{v}");
        assert_eq!(crossing_faces(&out, None).map(|f| f.len()), Some(0));
        assert_eq!(report(&out).parts, 1);
        // Nothing left for a check to find, slivers from merging included.
        assert!(report(&out).sound(), "{:?}", report(&out));
        // The same for whole boxes overlapping at the usual detail.
        let whole = joined(&[
            box_mesh([0.0, 0.0, 0.0], [20.0, 20.0, 20.0]),
            box_mesh([10.0, 10.0, 10.0], [30.0, 30.0, 30.0]),
        ]);
        let out = rebuild_solid(&whole, 128, None).unwrap();
        assert!(report(&out).sound(), "{:?}", report(&out));
        assert_eq!(report(&out).parts, 1);
    }

    #[test]
    fn a_sound_model_goes_through_unchanged() {
        let ball = crate::shapes::sphere(10.0);
        assert!(report(&ball).sound(), "{:?}", report(&ball));
        let (out, done) = fixed(&ball);
        assert!(!done.changed(), "{done:?}");
        assert_eq!(out.indices, ball.indices);
        assert_eq!(out.vertices, ball.vertices);
        assert_eq!(done.summary(), "Nothing needed fixing");
    }

    #[test]
    fn the_summary_reads_as_a_sentence() {
        let done = Done {
            joined_corners: 12,
            closed_holes: 1,
            turned_faces: 40,
            ..Done::default()
        };
        assert_eq!(
            done.summary(),
            "Joined 12 loose corners, turned 40 faces outward and closed 1 hole"
        );
    }
}
