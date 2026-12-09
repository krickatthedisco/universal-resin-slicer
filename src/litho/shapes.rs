//! The shapes: where each puts its pictures, how its sheet bends, and the
//! pieces that stand it up, hold its light or hang it.

use super::outline;
use super::parts;
use super::picture::Picture;
use super::sheet::{self, Grid};
use super::{Detail, Fit, Fitting, FrameStyle, Hanger, Litho, Shape, Stand, Top};
use crate::mesh::Mesh;
use anyhow::Result;
use rayon::prelude::*;
use std::f32::consts::{FRAC_PI_2, PI, TAU};

/// Most corners on a sheet whose plain faces are drawn as strips, and on a
/// ball, where every cell has its own triangles.
const MOST_CORNERS: f32 = 1_600_000.0;
const MOST_CORNERS_BALL: f32 = 800_000.0;

/// A sampled sheet: its corners, what is known at each, and how it bends.
pub(super) struct Body {
    pub grid: Grid,
    /// Distance to the edge, front depth, back depth.
    pub samples: Vec<[f32; 3]>,
    pub place: Box<dyn Fn(f32, f32, f32) -> [f32; 3] + Send + Sync>,
}

impl Body {
    pub fn mesh(&self) -> Mesh {
        sheet::mesh(&self.grid, &self.samples, &self.place)
    }

    /// The box round the sheet's inside corners, front and back faces.
    pub fn extent(&self) -> Option<([f32; 3], [f32; 3])> {
        let nu = self.grid.nu();
        let mut found = None::<([f32; 3], [f32; 3])>;
        for (n, &[sdf, front, back]) in self.samples.iter().enumerate() {
            if sdf >= 0.0 {
                continue;
            }
            let (u, v) = (self.grid.u(n % nu), self.grid.vs[n / nu]);
            for t in [front, back] {
                let p = (self.place)(u, v, t);
                let (lo, hi) = found.get_or_insert((p, p));
                for axis in 0..3 {
                    lo[axis] = lo[axis].min(p[axis]);
                    hi[axis] = hi[axis].max(p[axis]);
                }
            }
        }
        found
    }
}

/// A shape worked out: its sheet, and what goes with it.
pub(super) struct Built {
    pub body: Body,
    /// Solids printed with the sheet, overlapping it.
    pub parts: Vec<Mesh>,
    /// A piece of its own: the cube's lid.
    pub lid: Option<Mesh>,
    /// The boxes the parts fill, low and high corners, worked out at any
    /// detail: a preview has no parts, but knows how big they make it.
    pub boxes: Vec<([f32; 3], [f32; 3])>,
    pub notes: Vec<String>,
}

pub(super) fn build(
    s: &Litho,
    sides: &[Picture],
    lid: Option<&Picture>,
    detail: Detail,
) -> Result<Built> {
    match s.shape {
        Shape::Flat | Shape::Curved => plate(s, sides, detail),
        Shape::Globe => globe(s, sides, detail),
        Shape::Cylinder | Shape::Lampshade | Shape::Prism | Shape::Cube => {
            tube(s, sides, lid, detail)
        }
    }
}

/// The step between samples on a sheet `across` by `up` millimetres.
fn step_for(s: &Litho, detail: Detail, across: f32, up: f32, most: f32) -> f32 {
    let area = (across * up).max(1.0);
    match detail {
        Detail::Print => s.step_mm.max((area / most).sqrt()),
        Detail::Preview(side) => across.max(up) / side.max(10.0),
    }
}

/// How thick the sheet is where: the picture's relief, and the frame.
#[derive(Clone, Copy, Debug)]
struct Look {
    thinnest: f32,
    thickest: f32,
    negative: bool,
    /// The relief on the front instead of the back.
    outside: bool,
    /// The frame's width and thickness.
    frame: f32,
    thick: f32,
    style: FrameStyle,
    raise: f32,
}

impl Look {
    fn of(s: &Litho) -> Look {
        Look {
            thinnest: s.thinnest_mm,
            thickest: s.thickest_mm,
            negative: s.negative,
            outside: s.relief_outside,
            frame: s.frame_mm,
            thick: s.frame_thick_mm,
            style: s.frame_style,
            raise: s.raise_mm,
        }
    }

    /// Front and back depth where the picture is `gray`.
    fn relief(&self, gray: f32) -> [f32; 2] {
        let dark = if self.negative { gray } else { 1.0 - gray };
        let depth = self.thinnest + dark.clamp(0.0, 1.0) * (self.thickest - self.thinnest);
        if self.outside {
            [self.thickest - depth, self.thickest]
        } else {
            [0.0, depth]
        }
    }

    /// Front and back depth in the frame, `inset` in from its outer edge.
    fn frame_at(&self, inset: f32) -> [f32; 2] {
        let t = self.thick;
        match self.style {
            FrameStyle::Flat => [0.0, t],
            FrameStyle::Raised => [-self.raise, t],
            FrameStyle::Rounded | FrameStyle::Beveled => {
                let x = if self.frame > 0.0 {
                    (inset / self.frame).clamp(0.0, 1.0)
                } else {
                    1.0
                };
                let p = if self.style == FrameStyle::Rounded {
                    (1.0 - (1.0 - x) * (1.0 - x)).sqrt()
                } else {
                    x
                };
                let edge = (t * 0.4).max(self.thinnest.min(t));
                [(t - edge) * (1.0 - p), t]
            }
        }
    }

    /// Front and back depth `inset` in from the edge, where the picture is
    /// `gray`, or `None` where there is no picture.
    fn at(&self, inset: f32, gray: Option<f32>) -> [f32; 2] {
        match gray {
            Some(g) if inset >= self.frame => self.relief(g),
            _ => self.frame_at(inset.max(0.0)),
        }
    }
}

/// Where a picture shows on a sheet: a rectangle of u and v.
struct Canvas {
    picture: Picture,
    /// u from, u to, v from, v to.
    rect: [f32; 4],
    repeat: f32,
    /// The rectangle runs round a loop this long.
    period: Option<f32>,
    /// Filling: the part of the picture that shows, across and up.
    /// Fitting: the part of the rectangle the picture covers.
    scale: [f32; 2],
    fit: Fit,
}

impl Canvas {
    fn new(
        picture: &Picture,
        rect: [f32; 4],
        repeat: u32,
        fit: Fit,
        period: Option<f32>,
        step: f32,
    ) -> Canvas {
        let repeat = repeat.max(1) as f32;
        let w = ((rect[1] - rect[0]) / repeat).max(0.1);
        let h = (rect[3] - rect[2]).max(0.1);
        let (ap, ar) = (picture.aspect(), w / h);
        let scale = match fit {
            Fit::Stretch => [1.0, 1.0],
            Fit::Fill if ap > ar => [ar / ap, 1.0],
            Fit::Fill => [1.0, ap / ar],
            Fit::Fit if ap > ar => [1.0, ar / ap],
            Fit::Fit => [ap / ar, 1.0],
        };
        // About one pixel a sample over the part that shows, each the mean
        // of the pixels it covers, so fine detail turns to shading.
        let (cols, rows) = match fit {
            Fit::Fill => (w / step / scale[0], h / step / scale[1]),
            Fit::Fit => (w * scale[0] / step, h * scale[1] / step),
            Fit::Stretch => (w / step, h / step),
        };
        let picture = picture
            .shrunk(cols.ceil() as u32 + 1, rows.ceil() as u32 + 1)
            .unwrap_or_else(|| picture.clone());
        Canvas {
            picture,
            rect,
            repeat,
            period,
            scale,
            fit,
        }
    }

    /// The gray level at (u, v), or `None` off the canvas.
    fn gray(&self, u: f32, v: f32) -> Option<f32> {
        let [u0, u1, v0, v1] = self.rect;
        let du = match self.period {
            Some(p) => (u - u0).rem_euclid(p),
            None => u - u0,
        };
        let x = du / (u1 - u0);
        let y = 1.0 - (v - v0) / (v1 - v0);
        if !(0.0..=1.0).contains(&x) || !(0.0..=1.0).contains(&y) {
            return None;
        }
        let x = if self.repeat > 1.0 {
            (x * self.repeat).fract()
        } else {
            x
        };
        let (x, y) = match self.fit {
            Fit::Stretch => (x, y),
            Fit::Fill => (
                0.5 + (x - 0.5) * self.scale[0],
                0.5 + (y - 0.5) * self.scale[1],
            ),
            Fit::Fit => {
                let x = 0.5 + (x - 0.5) / self.scale[0];
                let y = 0.5 + (y - 0.5) / self.scale[1];
                if !(0.0..=1.0).contains(&x) || !(0.0..=1.0).contains(&y) {
                    return Some(1.0);
                }
                (x, y)
            }
        };
        Some(self.picture.at(x, y))
    }
}

/// Samples for every corner of `grid`: `region` gives the distance to the
/// edge, below 0 inside; `gray` the picture there, if any.
fn sample(
    grid: &Grid,
    look: &Look,
    region: impl Fn(usize, f32, f32) -> f32 + Sync,
    gray: impl Fn(f32, f32) -> Option<f32> + Sync,
) -> Vec<[f32; 3]> {
    let (nu, nv) = (grid.nu(), grid.nv());
    let mut out: Vec<[f32; 3]> = (0..nu * nv)
        .into_par_iter()
        .map(|n| {
            let (u, v) = (grid.us[n % nu], grid.vs[n / nu]);
            let d = region(n, u, v);
            let [front, back] = look.at(-d, gray(u, v));
            [d, front, back]
        })
        .collect();
    // Just outside the edge, carry on the depths from inside, so the cut
    // along the edge keeps the thickness the sheet has there.
    let wrap = grid.period.is_some();
    let carried: Vec<(usize, [f32; 2])> = (0..nu * nv)
        .into_par_iter()
        .filter_map(|n| {
            if out[n][0] < 0.0 {
                return None;
            }
            let (i, k) = ((n % nu) as isize, (n / nu) as isize);
            let (mut sum, mut count) = ([0.0f32; 2], 0);
            for dk in -1..=1 {
                for di in -1..=1 {
                    let (mut ni, nk) = (i + di, k + dk);
                    if nk < 0 || nk >= nv as isize {
                        continue;
                    }
                    if ni < 0 || ni >= nu as isize {
                        if !wrap {
                            continue;
                        }
                        ni = ni.rem_euclid(nu as isize);
                    }
                    let s = out[nk as usize * nu + ni as usize];
                    if s[0] < 0.0 {
                        sum[0] += s[1];
                        sum[1] += s[2];
                        count += 1;
                    }
                }
            }
            (count > 0).then(|| (n, [sum[0] / count as f32, sum[1] / count as f32]))
        })
        .collect();
    for (n, [front, back]) in carried {
        out[n][1] = front;
        out[n][2] = back;
    }
    out
}

/// Signed distance to an arched notch `w` wide and `h` tall, rising from
/// `v0` at `uc` round a loop `period` long, where one u is `scale` mm.
#[allow(clippy::too_many_arguments)]
fn notch(u: f32, v: f32, uc: f32, period: f32, scale: f32, w: f32, h: f32, v0: f32) -> f32 {
    let du = (u - uc).rem_euclid(period);
    let du = du.min(period - du) * scale;
    let half = w * 0.5;
    let y = v - v0;
    let spring = (h - half).max(0.0);
    let rect = (du - half).max(y - spring);
    let arch = du.hypot(y - spring) - half;
    rect.min(arch)
}

/// Signed distance to a slot `w` wide from the middle of the plate out
/// toward `angle`, `far` long.
fn slot(p: [f32; 2], angle: f32, w: f32, far: f32) -> f32 {
    let (c, s) = (angle.cos(), angle.sin());
    let x = p[0] * c + p[1] * s;
    let y = -p[0] * s + p[1] * c;
    outline::boxed([x, y], [far * 0.5, 0.0], [far * 0.5, w * 0.5], 0.0)
}

/// Signed distance to a socket ring: a ring round the hole with spokes out
/// to `far`, or a plate with a hole when there are no spokes. The spokes
/// keep clear of `back`.
fn socket_ring(p: [f32; 2], s: &Litho, back: f32, far: f32) -> f32 {
    let hole = s.socket_hole() * 0.5;
    let r = p[0].hypot(p[1]);
    if s.spokes == 0 {
        return hole - r;
    }
    let outer = hole + s.ring_mm;
    let ring = (r - outer).max(hole - r);
    let n = s.spokes as f32;
    let spokes = (0..s.spokes)
        .map(|j| {
            let a = back + PI * (2.0 * j as f32 + 1.0) / n;
            let dir = [a.cos(), a.sin()];
            outline::segment(
                p,
                [dir[0] * (outer - 1.0), dir[1] * (outer - 1.0)],
                [dir[0] * far, dir[1] * far],
            ) - s.spoke_mm * 0.5
        })
        .fold(f32::MAX, f32::min);
    ring.min(spokes.max(hole - r))
}

// ---------------------------------------------------------------------------
// Flat and curved plates

fn plate(s: &Litho, pics: &[Picture], detail: Detail) -> Result<Built> {
    let mut look = Look::of(s);
    let mut notes = Vec::new();
    let pic = &pics[0];
    let w = s.width_mm;
    let fw = look.frame.min(w * 0.3);
    let h = if s.height_mm > 0.0 {
        s.height_mm
    } else {
        ((w - 2.0 * fw).max(1.0) / pic.aspect() + 2.0 * fw).clamp(10.0, 1000.0)
    };
    look.frame = fw.min(h * 0.3);
    let fw = look.frame;
    let poly = s.outline.polygon(w, h, s.corner_mm);
    let top_mid = outline::top_at(&poly, w * 0.5).unwrap_or(h);
    // A tab with a hole above the middle of the top: its centre, the
    // hole's radius and the tab's.
    let tab = (s.hanger == Hanger::Hole).then(|| {
        let r = s.hanger_mm * 0.5;
        ([w * 0.5, top_mid + r + 1.0], r, r + fw.max(2.5))
    });
    let v_top = tab.map_or(h, |(c, _, outer)| h.max(c[1] + outer));
    let step = step_for(s, detail, w, v_top, MOST_CORNERS);
    let m = 2.5 * step;
    let grid = Grid {
        us: Grid::even(-m, w + m, step),
        vs: Grid::even(-m, v_top + m, step),
        period: None,
        poles: [false; 2],
        straight: true,
    };
    let field = outline::field(&poly, &grid, fw + 4.0 * step);
    let canvas = Canvas::new(pic, [fw, w - fw, fw, h - fw], 1, s.fit, None, step);
    let samples = sample(
        &grid,
        &look,
        |n, u, v| match tab {
            Some((c, r, outer)) => field[n]
                .min(outline::circle([u, v], c, outer))
                .max(-outline::circle([u, v], c, r)),
            None => field[n],
        },
        |u, v| canvas.gray(u, v),
    );
    // Bent, the plate's middle stays where a flat one would be and its ends
    // come back round an axis behind it.
    let deepest = s.thickest_mm.max(look.thick + look.raise);
    let mut bend = if s.shape == Shape::Curved {
        s.curve_deg.to_radians()
    } else {
        0.0
    };
    if bend > 0.0 && w / bend < 3.0 * deepest {
        bend = w / (3.0 * deepest);
        notes.push(format!(
            "The curve is eased to {:.0}° so the plate does not run into itself.",
            bend.to_degrees()
        ));
    }
    let radius = if bend > 0.0 { w / bend } else { 0.0 };
    let place: Box<dyn Fn(f32, f32, f32) -> [f32; 3] + Send + Sync> = if bend > 0.0 {
        Box::new(move |u, v, t| {
            let a = (u - w * 0.5) / radius;
            let k = radius - t;
            [k * a.sin(), radius - k * a.cos(), v]
        })
    } else {
        Box::new(move |u, v, t| [u - w * 0.5, t, v])
    };
    let print = matches!(detail, Detail::Print);
    let mut parts = Vec::new();
    let mut boxes = Vec::new();
    let [f, b] = look.frame_at(fw);
    let mid = (f + b) * 0.5;
    if s.stand == Stand::Foot {
        let [depth, tall] = s.stand_mm;
        // Deep enough in the foot to hold a third of the plate's width.
        let sink = outline::rise_to_width(&poly, w / 3.0, h * 0.3)
            .max(fw.min(1.5))
            .max(0.6);
        let tall = tall.max(sink + 0.8);
        if radius > 0.0 {
            let half = bend * 0.5;
            let middle = radius - mid;
            let (mut lo, mut hi) = ([f32::MAX; 2], [f32::MIN; 2]);
            for j in 0..=64 {
                let a = -half + bend * j as f32 / 64.0;
                for k in [middle - depth * 0.5, middle + depth * 0.5] {
                    let p = [k * a.sin(), radius - k * a.cos()];
                    for axis in 0..2 {
                        lo[axis] = lo[axis].min(p[axis]);
                        hi[axis] = hi[axis].max(p[axis]);
                    }
                }
            }
            boxes.push(([lo[0], lo[1], sink - tall], [hi[0], hi[1], sink]));
            if print {
                parts.push(parts::slab(lo, hi, sink - tall, sink, |p| {
                    let (x, y) = (p[0], radius - p[1]);
                    let across = (x.hypot(y) - middle).abs() - depth * 0.5;
                    let along = (x.atan2(y).abs() - half) * middle;
                    across.max(along)
                }));
            }
        } else {
            let half = [w * 0.5, depth * 0.5];
            let (lo, hi) = ([-half[0], mid - half[1]], [half[0], mid + half[1]]);
            boxes.push(([lo[0], lo[1], sink - tall], [hi[0], hi[1], sink]));
            if print {
                parts.push(parts::slab(lo, hi, sink - tall, sink, |p| {
                    outline::boxed(p, [0.0, mid], half, (depth * 0.5).min(3.0))
                }));
            }
        }
    }
    if s.hanger == Hanger::Loop {
        let minor = (look.thick * 0.5).clamp(1.0, 2.5);
        let major = s.hanger_mm * 0.5 + minor;
        let centre = [0.0, mid, top_mid + major - 1.0];
        boxes.push(ring_box(centre, major, minor));
        if print {
            parts.push(parts::torus(
                centre,
                [1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0],
                major,
                minor,
            ));
        }
    }
    Ok(Built {
        body: Body {
            grid,
            samples,
            place,
        },
        parts,
        lid: None,
        boxes,
        notes,
    })
}

/// The box round an upright ring across the x axis: a hanging loop.
fn ring_box(centre: [f32; 3], major: f32, minor: f32) -> ([f32; 3], [f32; 3]) {
    let e = major + minor;
    (
        [centre[0] - e, centre[1] - minor, centre[2] - e],
        [centre[0] + e, centre[1] + minor, centre[2] + e],
    )
}

// ---------------------------------------------------------------------------
// Lamps with upright walls

/// The wall of a lamp, as it prints: its fitting end on the bed.
enum Wall {
    /// Round, `r0` at the bottom to `r1` at the top on the outside. u runs
    /// round at radius `rref`; v up the slant.
    Round {
        r0: f32,
        r1: f32,
        height: f32,
        slant: f32,
        rref: f32,
    },
    /// Flat sides through `pts`, counterclockwise seen from above. u runs
    /// round the outside, reaching corner `j` at `at[j]`.
    Panels {
        pts: Vec<[f32; 2]>,
        at: Vec<f32>,
        normals: Vec<[f32; 2]>,
        miters: Vec<[f32; 2]>,
        height: f32,
    },
}

impl Wall {
    fn panels(pts: Vec<[f32; 2]>, height: f32) -> Wall {
        let n = pts.len();
        let mut at = vec![0.0];
        let mut normals = Vec::with_capacity(n);
        for j in 0..n {
            let (a, b) = (pts[j], pts[(j + 1) % n]);
            let len = (b[0] - a[0]).hypot(b[1] - a[1]);
            at.push(at[j] + len);
            normals.push([(b[1] - a[1]) / len, -(b[0] - a[0]) / len]);
        }
        let miters = (0..n)
            .map(|j| {
                let (p, q) = (normals[(j + n - 1) % n], normals[j]);
                let k = 1.0 + p[0] * q[0] + p[1] * q[1];
                [(p[0] + q[0]) / k, (p[1] + q[1]) / k]
            })
            .collect();
        Wall::Panels {
            pts,
            at,
            normals,
            miters,
            height,
        }
    }

    fn period(&self) -> f32 {
        match self {
            Wall::Round { rref, .. } => TAU * rref,
            Wall::Panels { at, .. } => at[at.len() - 1],
        }
    }

    /// How far v runs, bottom to top.
    fn length(&self) -> f32 {
        match self {
            Wall::Round { slant, .. } => *slant,
            Wall::Panels { height, .. } => *height,
        }
    }

    /// How far a depth reaches across: a slanted wall is thickened so it
    /// keeps its thickness square to its face.
    fn across(&self, t: f32) -> f32 {
        match self {
            Wall::Round { height, slant, .. } => t * slant / height,
            Wall::Panels { .. } => t,
        }
    }

    fn columns(&self, step: f32) -> Vec<f32> {
        match self {
            Wall::Round { .. } => Grid::around(self.period(), step),
            Wall::Panels { at, .. } => {
                let mut us = Vec::new();
                for j in 0..at.len() - 1 {
                    let len = at[j + 1] - at[j];
                    let n = ((len / step).round() as usize).max(2);
                    us.extend((0..n).map(|q| at[j] + len * q as f32 / n as f32));
                }
                us
            }
        }
    }

    fn place(&self, u: f32, v: f32, t: f32) -> [f32; 3] {
        match self {
            Wall::Round {
                r0,
                r1,
                height,
                slant,
                rref,
            } => {
                let a = u / rref + FRAC_PI_2;
                let r = r0 + (r1 - r0) * v / slant - t * slant / height;
                [r * a.cos(), r * a.sin(), v * height / slant]
            }
            Wall::Panels {
                pts,
                at,
                normals,
                miters,
                ..
            } => {
                let n = pts.len();
                let u = u.rem_euclid(at[n]);
                let j = at.partition_point(|&a| a <= u).saturating_sub(1).min(n - 1);
                let (p, off) = if (u - at[j]).abs() < 1e-4 {
                    (pts[j], miters[j])
                } else if (at[j + 1] - u).abs() < 1e-4 {
                    (pts[(j + 1) % n], miters[(j + 1) % n])
                } else {
                    let f = (u - at[j]) / (at[j + 1] - at[j]);
                    let (a, b) = (pts[j], pts[(j + 1) % n]);
                    (
                        [a[0] + f * (b[0] - a[0]), a[1] + f * (b[1] - a[1])],
                        normals[j],
                    )
                };
                [p[0] - t * off[0], p[1] - t * off[1], v]
            }
        }
    }

    /// Signed distance from a point on the bed to the wall's outside at
    /// its bottom.
    fn section(&self, p: [f32; 2]) -> f32 {
        match self {
            Wall::Round { r0, .. } => p[0].hypot(p[1]) - r0,
            Wall::Panels { pts, .. } => outline::polygon(p, pts),
        }
    }

    /// The widest circle that fits inside the wall at its bottom, `depth`
    /// in from its outside.
    fn inner_reach(&self, depth: f32) -> f32 {
        match self {
            Wall::Round { r0, .. } => r0 - self.across(depth),
            Wall::Panels { pts, .. } => -outline::polygon([0.0, 0.0], pts) - depth,
        }
    }

    /// The box round the wall's bottom, seen from above.
    fn footprint(&self) -> ([f32; 2], [f32; 2]) {
        match self {
            Wall::Round { r0, .. } => ([-r0, -r0], [*r0, *r0]),
            Wall::Panels { pts, .. } => {
                pts.iter()
                    .fold(([f32::MAX; 2], [f32::MIN; 2]), |(lo, hi), p| {
                        (
                            [lo[0].min(p[0]), lo[1].min(p[1])],
                            [hi[0].max(p[0]), hi[1].max(p[1])],
                        )
                    })
            }
        }
    }

    /// The furthest the wall's bottom reaches from its axis.
    fn outer_reach(&self) -> f32 {
        match self {
            Wall::Round { r0, .. } => *r0,
            Wall::Panels { pts, .. } => pts.iter().map(|p| p[0].hypot(p[1])).fold(0.0, f32::max),
        }
    }

    /// Where the back is: u, and the direction on the bed.
    fn back(&self) -> (f32, f32) {
        let u = match self {
            Wall::Round { .. } => 0.0,
            Wall::Panels { at, .. } => (at[1] * 0.5 + self.period() * 0.5) % self.period(),
        };
        let p = self.place(u, 0.0, 0.0);
        (u, p[1].atan2(p[0]))
    }

    /// Millimetres round the bottom for one u.
    fn u_scale(&self) -> f32 {
        match self {
            Wall::Round { r0, rref, .. } => r0 / rref,
            Wall::Panels { .. } => 1.0,
        }
    }

    /// Turning the lamp over takes u to this less u: the back as it
    /// prints comes to the front, and each side still lands on a side.
    fn turn_over(&self) -> f32 {
        match self {
            Wall::Round { .. } => self.period() * 0.5,
            Wall::Panels { at, .. } => {
                let (back, _) = self.back();
                let j = at.partition_point(|&a| a <= back).clamp(1, at.len() - 1);
                at[j]
            }
        }
    }
}

fn tube(s: &Litho, pics: &[Picture], lid_pic: Option<&Picture>, detail: Detail) -> Result<Built> {
    let mut look = Look::of(s);
    let mut notes = Vec::new();
    let hangs = s.hangs();
    let pic = &pics[0];
    let repeat = s.repeat as f32;
    let fw = look.frame;
    // The wall's outline first, then its height.
    let (r0, r1) = match s.shape {
        Shape::Lampshade if hangs => (s.top_mm * 0.5, s.bottom_mm * 0.5),
        Shape::Lampshade => (s.bottom_mm * 0.5, s.top_mm * 0.5),
        _ => (s.diameter_mm * 0.5, s.diameter_mm * 0.5),
    };
    let outline: Option<Vec<[f32; 2]>> = match s.shape {
        Shape::Prism => {
            let n = s.sides as usize;
            let rc = s.side_mm / (2.0 * (PI / n as f32).sin());
            Some(
                (0..n)
                    .map(|j| {
                        let a = -FRAC_PI_2 - PI / n as f32 + TAU * j as f32 / n as f32;
                        [rc * a.cos(), rc * a.sin()]
                    })
                    .collect(),
            )
        }
        Shape::Cube => {
            let [w, d] = s.cube_mm;
            Some(vec![
                [-w * 0.5, -d * 0.5],
                [w * 0.5, -d * 0.5],
                [w * 0.5, d * 0.5],
                [-w * 0.5, d * 0.5],
            ])
        }
        _ => None,
    };
    // How wide one picture is round the lamp.
    let across = match &outline {
        None => PI * (r0 + r1) / repeat,
        Some(pts) => {
            let perimeter: f32 = (0..pts.len())
                .map(|j| {
                    let (a, b) = (pts[j], pts[(j + 1) % pts.len()]);
                    (b[0] - a[0]).hypot(b[1] - a[1])
                })
                .sum();
            let first = (pts[1][0] - pts[0][0]).hypot(pts[1][1] - pts[0][1]);
            if s.panorama {
                perimeter / repeat
            } else {
                (first - fw).max(1.0)
            }
        }
    };
    let rise = (r1 - r0).abs();
    let height = if s.height_mm > 0.0 {
        s.height_mm
    } else {
        let length = across / pic.aspect() + 2.0 * fw;
        (length * length - rise * rise).max(100.0).sqrt()
    }
    .clamp(10.0, 800.0);
    let wall = match outline {
        Some(pts) => Wall::panels(pts, height),
        None => Wall::Round {
            r0,
            r1,
            height,
            slant: height.hypot(r1 - r0),
            rref: r0.max(r1),
        },
    };
    if rise > 0.0 {
        let lean = rise.atan2(height).to_degrees();
        if lean > 35.0 {
            notes.push(format!(
                "The wall leans {lean:.0}° from upright, which is a lot to print without supports. A taller lampshade, or ends closer in size, lean less."
            ));
        }
    }
    let period = wall.period();
    let length = wall.length();
    look.frame = fw.min(length * 0.3);
    let fw = look.frame;
    let step = step_for(s, detail, period, length, MOST_CORNERS);
    let m = 2.5 * step;
    let grid = Grid {
        us: wall.columns(step),
        vs: Grid::even(-m, length + m, step),
        period: Some(period),
        poles: [false; 2],
        straight: true,
    };
    // The light base the lamp stands on, below z = 0.
    let [light_d, light_h] = s.light_size();
    let base_h = if s.base_mm > 0.0 {
        s.base_mm
    } else {
        light_h + 1.0
    };
    let overlap = (base_h * 0.5).min(1.0);
    let sunk = if s.fitting == Fitting::Light {
        base_h - overlap
    } else {
        0.0
    };
    let (back_u, back_angle) = wall.back();
    let [notch_w, notch_h] = s.notch_mm;
    let body_notch = notch_h - sunk;
    let u_scale = wall.u_scale();
    let region = |_: usize, u: f32, v: f32| {
        let band = (-v).max(v - length);
        if s.notch && body_notch > 0.5 {
            let cut = notch(u, v, back_u, period, u_scale, notch_w, body_notch, 0.0);
            band.max(-cut)
        } else {
            band
        }
    };
    // Pictures as the lamp stands in use: turned over with it when it
    // hangs.
    let turn = wall.turn_over();
    let in_use = |u: f32, v: f32| {
        if hangs {
            ((turn - u).rem_euclid(period), length - v)
        } else {
            (u, v)
        }
    };
    let (rows_lo, rows_hi) = (fw, length - fw);
    // Bars of frame at the corners between pictures.
    let bar = match &wall {
        Wall::Panels { at, .. } if !s.panorama => {
            let shortest = at.windows(2).map(|p| p[1] - p[0]).fold(f32::MAX, f32::min);
            (fw * 0.5).min(shortest * 0.2)
        }
        _ => 0.0,
    };
    let (canvases, corners): (Vec<Canvas>, Vec<f32>) = match &wall {
        Wall::Round { .. } => (
            vec![Canvas::new(
                pic,
                [0.0, period, rows_lo, rows_hi],
                s.repeat,
                s.fit,
                Some(period),
                step,
            )],
            Vec::new(),
        ),
        Wall::Panels { at, .. } if s.panorama => {
            let middle = at[1] * 0.5;
            (
                vec![Canvas::new(
                    pic,
                    [
                        middle - period * 0.5,
                        middle + period * 0.5,
                        rows_lo,
                        rows_hi,
                    ],
                    s.repeat,
                    s.fit,
                    Some(period),
                    step,
                )],
                Vec::new(),
            )
        }
        Wall::Panels { at, .. } => {
            let canvases = (0..at.len() - 1)
                .map(|j| {
                    Canvas::new(
                        &pics[j % pics.len()],
                        [at[j] + bar, at[j + 1] - bar, rows_lo, rows_hi],
                        1,
                        s.fit,
                        None,
                        step,
                    )
                })
                .collect();
            (canvases, at.clone())
        }
    };
    let samples = sample(&grid, &look, region, |u, v| {
        // The bars at the corners between pictures are frame.
        let near_corner = corners.iter().any(|&c| {
            let d = (u - c).rem_euclid(period);
            d.min(period - d) < bar
        });
        if near_corner {
            return None;
        }
        let (u, v) = in_use(u, v);
        canvases.iter().find_map(|c| c.gray(u, v))
    });
    let print = matches!(detail, Detail::Print);
    let mut parts = Vec::new();
    let mut boxes = Vec::new();
    let mut lid = None;
    let [f0, b0] = look.frame_at(0.0);
    let mid = wall.across((f0 + b0) * 0.5);
    let far = wall.outer_reach() + s.rim_mm + 2.0;
    match s.fitting {
        Fitting::Open => {}
        Fitting::Light => {
            let hole = (light_d + s.clearance_mm) * 0.5;
            if hole > wall.inner_reach(b0) {
                notes.push(
                    "The light is wider than the inside of the lamp, so the lamp's wall sits over the light's hole. Pick a wider lamp or a smaller light."
                        .to_string(),
                );
            }
            let reach = far.max(hole + 5.0 + s.rim_mm);
            let (lo, hi) = wall.footprint();
            let round = hole + 4.0;
            boxes.push((
                [
                    (lo[0] - s.rim_mm).min(-round),
                    (lo[1] - s.rim_mm).min(-round),
                    -sunk,
                ],
                [
                    (hi[0] + s.rim_mm).max(round),
                    (hi[1] + s.rim_mm).max(round),
                    overlap,
                ],
            ));
            if print {
                parts.push(parts::slab(
                    [-reach, -reach],
                    [reach, reach],
                    -sunk,
                    overlap,
                    |p| {
                        let outer =
                            (wall.section(p) - s.rim_mm).min(outline::circle(p, [0.0, 0.0], round));
                        let ring = outer.max(-outline::circle(p, [0.0, 0.0], hole));
                        if s.notch {
                            ring.max(-slot(p, back_angle, notch_w, reach + 2.0))
                        } else {
                            ring
                        }
                    },
                ));
            }
        }
        Fitting::Socket => {
            let hole = s.socket_hole() * 0.5;
            if hole + 1.0 >= wall.inner_reach(b0) {
                notes.push(format!(
                    "The socket hole, {:.0} mm, is as wide as the inside of the lamp, so there is no ring to hold it.",
                    hole * 2.0
                ));
            } else if print {
                parts.push(parts::slab(
                    [-far, -far],
                    [far, far],
                    0.0,
                    s.ring_thick_mm,
                    |p| socket_ring(p, s, back_angle, far).max(wall.section(p) + mid),
                ));
            }
        }
    }
    if print
        && s.has_lid()
        && let Some(pts) = match &wall {
            Wall::Panels { pts, .. } => Some(pts),
            Wall::Round { .. } => None,
        }
    {
        let w = pts[1][0] - pts[0][0];
        let d = pts[2][1] - pts[1][1];
        lid = Some(cube_lid(s, &look, w, d, lid_pic, step));
    }
    let place = Box::new(move |u, v, t| wall.place(u, v, t));
    Ok(Built {
        body: Body {
            grid,
            samples,
            place,
        },
        parts,
        lid,
        boxes,
        notes,
    })
}

/// A lid for a cube `w` by `d`: a plate, with a picture if there is one,
/// and a ridge under it that fits inside the walls. It prints top down.
fn cube_lid(s: &Litho, look: &Look, w: f32, d: f32, pic: Option<&Picture>, step: f32) -> Mesh {
    let t = look.thick;
    let clearance = 0.3;
    let ridge = 2.0;
    let drop = 4.0;
    let mut mesh = match pic {
        Some(pic) => {
            let fw = t + clearance + ridge + 1.0;
            let look = Look {
                frame: fw,
                style: FrameStyle::Flat,
                ..*look
            };
            let m = 2.5 * step;
            let grid = Grid {
                us: Grid::even(-m, w + m, step),
                vs: Grid::even(-m, d + m, step),
                period: None,
                poles: [false; 2],
                straight: true,
            };
            let canvas = Canvas::new(pic, [fw, w - fw, fw, d - fw], 1, s.fit, None, step);
            let half = [w * 0.5, d * 0.5];
            let samples = sample(
                &grid,
                &look,
                |_, u, v| outline::boxed([u, v], half, half, 0.0),
                |u, v| canvas.gray(u, v),
            );
            sheet::mesh(&grid, &samples, |u, v, depth| {
                [u - half[0], v - half[1], -depth]
            })
        }
        None => parts::slab([-w * 0.5, -d * 0.5], [w * 0.5, d * 0.5], -t, 0.0, |p| {
            outline::boxed(p, [0.0, 0.0], [w * 0.5, d * 0.5], 0.0)
        }),
    };
    let half = [
        (w * 0.5 - t - clearance).max(ridge + 1.0),
        (d * 0.5 - t - clearance).max(ridge + 1.0),
    ];
    let inner = [half[0] - ridge, half[1] - ridge];
    mesh.append(&parts::slab(
        [-half[0], -half[1]],
        half,
        -t - drop,
        -t + 0.3,
        |p| {
            outline::boxed(p, [0.0, 0.0], half, 0.0).max(-outline::boxed(p, [0.0, 0.0], inner, 0.0))
        },
    ));
    // Top down on the bed: turned over about X, which keeps it inside out
    // the right way.
    mesh.transformed(|p| [p[0], -p[1], -p[2]])
}

// ---------------------------------------------------------------------------
// Globes

fn globe(s: &Litho, pics: &[Picture], detail: Detail) -> Result<Built> {
    let mut look = Look::of(s);
    let mut notes = Vec::new();
    let hangs = s.hangs();
    let pic = &pics[0];
    let r = s.globe_mm * 0.5;
    let opening = (s.opening_mm * 0.5).clamp(0.15 * r, 0.95 * r);
    // The opening's edge, below the middle: it prints standing on it.
    let phi0 = -(opening / r).acos();
    let v_open = r * phi0;
    let closed = s.top != Top::Vent;
    let period = TAU * r;
    let step = step_for(s, detail, period, PI * r, MOST_CORNERS_BALL);
    let vent = (s.vent_mm * 0.5).clamp(3.0 * step, 0.5 * r);
    let v_top = if closed {
        r * FRAC_PI_2
    } else {
        r * (vent / r).acos()
    };
    look.frame = look.frame.max(1.5).min((v_top - v_open) * 0.2);
    let fw = look.frame;
    let m = 2.5 * step;
    let grid = Grid {
        us: Grid::around(period, step),
        vs: if closed {
            Grid::even(v_open - m, r * FRAC_PI_2, step)
        } else {
            Grid::even(v_open - m, v_top + m, step)
        },
        period: Some(period),
        poles: [false, closed],
        straight: false,
    };
    let [light_d, light_h] = s.light_size();
    let base_h = if s.base_mm > 0.0 {
        s.base_mm
    } else {
        light_h + 1.0
    };
    let overlap = (base_h * 0.5).min(1.0);
    let sunk = if s.fitting == Fitting::Light {
        base_h - overlap
    } else {
        0.0
    };
    let [notch_w, notch_h] = s.notch_mm;
    let body_notch = notch_h - sunk;
    let rim_scale = phi0.cos();
    let region = |_: usize, u: f32, v: f32| {
        let band = if closed {
            v_open - v
        } else {
            (v_open - v).max(v - v_top)
        };
        if s.notch && body_notch > 0.5 {
            band.max(-notch(
                u, v, 0.0, period, rim_scale, notch_w, body_notch, v_open,
            ))
        } else {
            band
        }
    };
    let canvas = if s.whole_sphere {
        Canvas::new(
            pic,
            [0.0, period, -r * FRAC_PI_2, r * FRAC_PI_2],
            s.repeat,
            Fit::Stretch,
            Some(period),
            step,
        )
    } else {
        let top = if closed { v_top } else { v_top - fw };
        Canvas::new(
            pic,
            [0.0, period, v_open + fw, top],
            s.repeat,
            s.fit,
            Some(period),
            step,
        )
    };
    let samples = sample(&grid, &look, region, |u, v| {
        let (u, v) = if hangs {
            ((period * 0.5 - u).rem_euclid(period), -v)
        } else {
            (u, v)
        };
        canvas.gray(u, v)
    });
    let place = Box::new(move |u: f32, v: f32, t: f32| {
        let (lon, lat) = (u / r + FRAC_PI_2, v / r);
        let k = r - t;
        [
            k * lat.cos() * lon.cos(),
            k * lat.cos() * lon.sin(),
            k * lat.sin(),
        ]
    });
    let lean = 90.0 - phi0.abs().to_degrees();
    if lean < 35.0 {
        notes.push(format!(
            "Near the opening the shell is only {lean:.0}° from flat, which prints poorly without supports. A wider opening helps."
        ));
    }
    if closed && !s.notch {
        notes.push(
            "A closed top makes a sealed hollow while it prints, which pulls on each layer and traps resin. A vent hole, a notch at the opening, or supports under it avoid that."
                .to_string(),
        );
    }
    let print = matches!(detail, Detail::Print);
    let mut parts = Vec::new();
    let mut boxes = Vec::new();
    // A ring under the opening's edge, so it stands flat on the bed.
    let [f0, b0] = look.frame_at(0.0);
    let (c, sn) = (phi0.cos(), phi0.sin());
    let (r_out, z_out) = ((r - f0) * c, (r - f0) * sn);
    let (r_in, z_in) = ((r - b0) * c, (r - b0) * sn);
    let back = FRAC_PI_2;
    let reach = r_out + s.rim_mm + 2.0;
    let cut = |p: [f32; 2], d: f32| {
        if s.notch {
            d.max(-slot(p, back, notch_w, reach + 2.0))
        } else {
            d
        }
    };
    if print {
        parts.push(parts::slab(
            [-r_out, -r_out],
            [r_out, r_out],
            z_out,
            z_in + 0.3,
            |p| {
                let d = p[0].hypot(p[1]);
                cut(p, (d - (r_out - 0.05)).max(r_in - d))
            },
        ));
    }
    match s.fitting {
        Fitting::Open => {}
        Fitting::Light => {
            let hole = (light_d + s.clearance_mm) * 0.5;
            if hole > r_in {
                notes.push(
                    "The light is wider than the globe's opening, so the globe sits over its hole. Widen the opening or pick a smaller light."
                        .to_string(),
                );
            }
            let outer = (r_out + s.rim_mm).max(hole + 4.0);
            let reach = reach.max(outer + 1.0);
            boxes.push((
                [-outer, -outer, z_out - sunk],
                [outer, outer, z_out + overlap],
            ));
            if print {
                parts.push(parts::slab(
                    [-reach, -reach],
                    [reach, reach],
                    z_out - sunk,
                    z_out + overlap,
                    |p| {
                        let d = p[0].hypot(p[1]);
                        cut(p, (d - outer).max(hole - d))
                    },
                ));
            }
        }
        Fitting::Socket => {
            let hole = s.socket_hole() * 0.5;
            if hole + 1.0 >= r_in {
                notes.push(format!(
                    "The socket hole, {:.0} mm, is as wide as the opening, so there is no ring to hold it.",
                    hole * 2.0
                ));
            } else if print {
                parts.push(parts::slab(
                    [-r_out, -r_out],
                    [r_out, r_out],
                    z_out,
                    z_out + s.ring_thick_mm,
                    |p| socket_ring(p, s, back, r_out).max(p[0].hypot(p[1]) - (r_out - 0.3)),
                ));
            }
        }
    }
    if s.top == Top::Loop {
        let minor = (look.thick * 0.5).clamp(1.0, 2.5);
        let major = s.hanger_mm * 0.5 + minor;
        let centre = [0.0, 0.0, r + major - 1.0];
        boxes.push(ring_box(centre, major, minor));
        if print {
            parts.push(parts::torus(
                centre,
                [1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0],
                major,
                minor,
            ));
        }
    }
    Ok(Built {
        body: Body {
            grid,
            samples,
            place,
        },
        parts,
        lid: None,
        boxes,
        notes,
    })
}
