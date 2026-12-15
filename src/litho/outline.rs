//! Outlines for flat and bent lithophanes, and distances to the edges of
//! the shapes everything is cut from.

use super::sheet::Grid;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::f32::consts::{FRAC_PI_2, PI, TAU};

/// The shape of a flat or bent plate, stretched to its width and height.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Outline {
    #[default]
    Rectangle,
    Oval,
    Heart,
    Hexagon,
    Octagon,
    Star,
    Arch,
    Diamond,
    Triangle,
    Pentagon,
    Capsule,
    Egg,
    Teardrop,
    Crescent,
    Cloud,
    Flower,
    Butterfly,
    Cross,
    Tree,
}

/// What some outlines take besides their size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Form {
    /// Rounds a rectangle's corners.
    pub corner: f32,
    /// A star's points, and how far in its inner corners come, as a part of
    /// its radius.
    pub points: u32,
    pub inner: f32,
}

impl Default for Form {
    fn default() -> Self {
        Form {
            corner: 0.0,
            points: 5,
            inner: 0.45,
        }
    }
}

impl Outline {
    pub const ALL: [Outline; 19] = [
        Outline::Rectangle,
        Outline::Oval,
        Outline::Heart,
        Outline::Hexagon,
        Outline::Octagon,
        Outline::Star,
        Outline::Arch,
        Outline::Diamond,
        Outline::Triangle,
        Outline::Pentagon,
        Outline::Capsule,
        Outline::Egg,
        Outline::Teardrop,
        Outline::Crescent,
        Outline::Cloud,
        Outline::Flower,
        Outline::Butterfly,
        Outline::Cross,
        Outline::Tree,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Outline::Rectangle => "Rectangle",
            Outline::Oval => "Oval or circle",
            Outline::Heart => "Heart",
            Outline::Hexagon => "Hexagon",
            Outline::Octagon => "Octagon",
            Outline::Star => "Star",
            Outline::Arch => "Arch",
            Outline::Diamond => "Diamond",
            Outline::Triangle => "Triangle",
            Outline::Pentagon => "Pentagon",
            Outline::Capsule => "Capsule",
            Outline::Egg => "Egg",
            Outline::Teardrop => "Teardrop",
            Outline::Crescent => "Crescent moon",
            Outline::Cloud => "Cloud",
            Outline::Flower => "Flower",
            Outline::Butterfly => "Butterfly",
            Outline::Cross => "Cross",
            Outline::Tree => "Christmas tree",
        }
    }

    /// The name on the command line.
    pub fn name(self) -> &'static str {
        match self {
            Outline::Rectangle => "rectangle",
            Outline::Oval => "oval",
            Outline::Heart => "heart",
            Outline::Hexagon => "hexagon",
            Outline::Octagon => "octagon",
            Outline::Star => "star",
            Outline::Arch => "arch",
            Outline::Diamond => "diamond",
            Outline::Triangle => "triangle",
            Outline::Pentagon => "pentagon",
            Outline::Capsule => "capsule",
            Outline::Egg => "egg",
            Outline::Teardrop => "teardrop",
            Outline::Crescent => "crescent",
            Outline::Cloud => "cloud",
            Outline::Flower => "flower",
            Outline::Butterfly => "butterfly",
            Outline::Cross => "cross",
            Outline::Tree => "tree",
        }
    }

    /// Its top dips at the middle, so a hanger goes into the dip.
    pub fn dips(self) -> bool {
        matches!(self, Outline::Heart | Outline::Butterfly)
    }

    pub fn from_name(name: &str) -> Option<Outline> {
        let name = name.trim();
        if name.eq_ignore_ascii_case("circle") || name.eq_ignore_ascii_case("round") {
            return Some(Outline::Oval);
        }
        Self::ALL
            .into_iter()
            .find(|o| o.name().eq_ignore_ascii_case(name))
    }

    /// The outline `w` by `h` with its lower left corner at the origin, as
    /// a closed loop.
    pub(super) fn polygon(self, w: f32, h: f32, form: Form) -> Vec<[f32; 2]> {
        let corner = form.corner;
        let fit = |pts: Vec<[f32; 2]>| -> Vec<[f32; 2]> {
            let (mut lo, mut hi) = ([f32::MAX; 2], [f32::MIN; 2]);
            for p in &pts {
                for a in 0..2 {
                    lo[a] = lo[a].min(p[a]);
                    hi[a] = hi[a].max(p[a]);
                }
            }
            let (sx, sy) = (w / (hi[0] - lo[0]), h / (hi[1] - lo[1]));
            pts.into_iter()
                .map(|p| [(p[0] - lo[0]) * sx, (p[1] - lo[1]) * sy])
                .collect()
        };
        let regular = |n: usize, start: f32| -> Vec<[f32; 2]> {
            fit((0..n)
                .map(|j| {
                    let a = start + TAU * j as f32 / n as f32;
                    [a.cos(), a.sin()]
                })
                .collect())
        };
        // A shape seen from its middle: how far out it reaches each way.
        let polar = |n: usize, r: &dyn Fn(f32) -> f32| -> Vec<[f32; 2]> {
            fit((0..n)
                .map(|j| {
                    let a = TAU * j as f32 / n as f32;
                    let r = r(a);
                    [r * a.cos(), r * a.sin()]
                })
                .collect())
        };
        let arc = |c: [f32; 2], r: f32, from: f32, to: f32, n: usize| {
            (0..=n).map(move |j| {
                let a = from + (to - from) * j as f32 / n as f32;
                [c[0] + r * a.cos(), c[1] + r * a.sin()]
            })
        };
        match self {
            Outline::Rectangle => rounded_rect(w, h, corner),
            Outline::Oval => fit((0..360)
                .map(|j| {
                    let a = TAU * j as f32 / 360.0;
                    [a.cos(), a.sin()]
                })
                .collect()),
            Outline::Heart => fit((0..720)
                .map(|j| {
                    let t = TAU * j as f32 / 720.0;
                    [
                        16.0 * t.sin().powi(3),
                        13.0 * t.cos()
                            - 5.0 * (2.0 * t).cos()
                            - 2.0 * (3.0 * t).cos()
                            - (4.0 * t).cos(),
                    ]
                })
                .collect()),
            Outline::Hexagon => regular(6, 0.0),
            Outline::Octagon => regular(8, PI / 8.0),
            Outline::Diamond => regular(4, 0.0),
            Outline::Star => {
                let n = form.points.clamp(3, 24) as usize * 2;
                let inner = form.inner.clamp(0.1, 0.95);
                fit((0..n)
                    .map(|j| {
                        let a = FRAC_PI_2 + TAU * j as f32 / n as f32;
                        let r = if j % 2 == 0 { 1.0 } else { inner };
                        [r * a.cos(), r * a.sin()]
                    })
                    .collect())
            }
            Outline::Triangle => regular(3, FRAC_PI_2),
            Outline::Pentagon => regular(5, FRAC_PI_2),
            Outline::Capsule => rounded_rect(w, h, 0.5 * w.min(h)),
            // Narrower toward the top.
            Outline::Egg => fit((0..360)
                .map(|j| {
                    let t = TAU * j as f32 / 360.0;
                    [t.cos() * (1.0 - 0.16 * t.sin()), 1.25 * t.sin()]
                })
                .collect()),
            // Round below, coming to a point at the top.
            Outline::Teardrop => fit((0..360)
                .map(|j| {
                    let t = TAU * j as f32 / 360.0;
                    [t.sin() * (t * 0.5).sin().powf(1.6), t.cos()]
                })
                .collect()),
            // A ball with a smaller one taken from its right side.
            Outline::Crescent => {
                let (r, cx) = (0.78f32, 0.42f32);
                let x = (1.0 - r * r + cx * cx) / (2.0 * cx);
                let y = (1.0 - x * x).max(0.0).sqrt();
                let outer = y.atan2(x);
                let inner = y.atan2(x - cx);
                let mut pts: Vec<[f32; 2]> =
                    arc([0.0, 0.0], 1.0, outer, TAU - outer, 180).collect();
                pts.extend(arc([cx, 0.0], r, TAU - inner, inner, 180).skip(1));
                pts.pop();
                fit(pts)
            }
            // Puffs on a flat bottom.
            Outline::Cloud => {
                let puffs = [
                    ([-0.62f32, -0.05f32], 0.38f32),
                    ([-0.22, 0.2], 0.5),
                    ([0.3, 0.16], 0.46),
                    ([0.7, -0.06], 0.34),
                    ([0.0, -0.12], 0.42),
                    ([-0.38, -0.16], 0.36),
                    ([0.38, -0.16], 0.36),
                ];
                polar(720, &|a| {
                    let d = [a.cos(), a.sin()];
                    let far = puffs
                        .iter()
                        .filter_map(|&(c, r)| {
                            let along = c[0] * d[0] + c[1] * d[1];
                            let off = c[0] * d[1] - c[1] * d[0];
                            (off.abs() < r).then(|| along + (r * r - off * off).sqrt())
                        })
                        .fold(0.0f32, f32::max);
                    if d[1] < -1e-3 {
                        far.min(-0.4 / d[1])
                    } else {
                        far
                    }
                })
            }
            // Six round petals, one at the top.
            Outline::Flower => polar(720, &|a| {
                0.55 + 0.45 * (3.0 * (a - FRAC_PI_2)).cos().abs().powf(0.7)
            }),
            // Big wings above, smaller below, a thin body between.
            Outline::Butterfly => polar(720, &|a| {
                let wing = if a.sin() >= 0.0 { 1.0 } else { 0.74 };
                0.2 + wing * (2.0 * a).sin().abs().powf(0.45)
            }),
            Outline::Cross => {
                let t = 0.24;
                fit(vec![
                    [-t, -1.0],
                    [t, -1.0],
                    [t, -t],
                    [1.0, -t],
                    [1.0, t],
                    [t, t],
                    [t, 1.0],
                    [-t, 1.0],
                    [-t, t],
                    [-1.0, t],
                    [-1.0, -t],
                    [-t, -t],
                ])
            }
            // Three tiers on a trunk.
            Outline::Tree => fit(vec![
                [-0.1, 0.0],
                [0.1, 0.0],
                [0.1, 0.15],
                [0.5, 0.15],
                [0.2, 0.5],
                [0.4, 0.5],
                [0.14, 0.84],
                [0.3, 0.84],
                [0.0, 1.25],
                [-0.3, 0.84],
                [-0.14, 0.84],
                [-0.4, 0.5],
                [-0.2, 0.5],
                [-0.5, 0.15],
                [-0.1, 0.15],
            ]),
            Outline::Arch => {
                let rise = (w * 0.5).min(h * 0.6);
                let mut pts = vec![[0.0, 0.0], [w, 0.0]];
                let n = 90;
                for j in 0..=n {
                    let a = PI * j as f32 / n as f32;
                    pts.push([w * 0.5 * (1.0 + a.cos()), h - rise + rise * a.sin()]);
                }
                pts
            }
        }
    }
}

/// A `w` by `h` rectangle from the origin with corners rounded `r`.
pub(super) fn rounded_rect(w: f32, h: f32, r: f32) -> Vec<[f32; 2]> {
    let r = r.clamp(0.0, 0.5 * w.min(h));
    if r < 0.01 {
        return vec![[0.0, 0.0], [w, 0.0], [w, h], [0.0, h]];
    }
    let n = ((r / 0.3).ceil() as usize).clamp(4, 48);
    let centres = [[w - r, r], [w - r, h - r], [r, h - r], [r, r]];
    let mut pts = Vec::with_capacity(4 * (n + 1));
    for (q, c) in centres.iter().enumerate() {
        let start = -FRAC_PI_2 + FRAC_PI_2 * q as f32;
        for j in 0..=n {
            let a = start + FRAC_PI_2 * j as f32 / n as f32;
            pts.push([c[0] + r * a.cos(), c[1] + r * a.sin()]);
        }
    }
    pts
}

/// Distance from `p` to the segment from `a` to `b`.
pub(super) fn segment(p: [f32; 2], a: [f32; 2], b: [f32; 2]) -> f32 {
    let (ax, ay) = (p[0] - a[0], p[1] - a[1]);
    let (bx, by) = (b[0] - a[0], b[1] - a[1]);
    let len2 = bx * bx + by * by;
    let t = if len2 > 0.0 {
        ((ax * bx + ay * by) / len2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (ax - t * bx).hypot(ay - t * by)
}

/// Signed distance from `p` to a circle round `c`: below 0 inside.
pub(super) fn circle(p: [f32; 2], c: [f32; 2], r: f32) -> f32 {
    (p[0] - c[0]).hypot(p[1] - c[1]) - r
}

/// Signed distance from `p` to a box round `c`, `half` across each way,
/// with corners rounded `r`.
pub(super) fn boxed(p: [f32; 2], c: [f32; 2], half: [f32; 2], r: f32) -> f32 {
    let r = r.clamp(0.0, half[0].min(half[1]));
    let q = [
        (p[0] - c[0]).abs() - half[0] + r,
        (p[1] - c[1]).abs() - half[1] + r,
    ];
    q[0].max(0.0).hypot(q[1].max(0.0)) + q[0].max(q[1]).min(0.0) - r
}

/// Signed distance from `p` to a polygon, by its edges: for small ones.
pub(super) fn polygon(p: [f32; 2], poly: &[[f32; 2]]) -> f32 {
    let n = poly.len();
    let mut d = f32::MAX;
    let mut inside = false;
    for j in 0..n {
        let (a, b) = (poly[j], poly[(j + 1) % n]);
        d = d.min(segment(p, a, b));
        if (a[1] <= p[1]) != (b[1] <= p[1]) {
            let x = a[0] + (p[1] - a[1]) / (b[1] - a[1]) * (b[0] - a[0]);
            if p[0] < x {
                inside = !inside;
            }
        }
    }
    if inside { -d } else { d }
}

/// Signed distance from each corner of `grid` to the polygon, below 0
/// inside; corners further than `band` from it come out as ±`band`. For
/// big polygons: each edge only visits the corners near it.
pub(super) fn field(poly: &[[f32; 2]], grid: &Grid, band: f32) -> Vec<f32> {
    let n = poly.len();
    let edges: Vec<([f32; 2], [f32; 2])> = (0..n).map(|j| (poly[j], poly[(j + 1) % n])).collect();
    let nu = grid.nu();
    let mut out = vec![band; nu * grid.nv()];
    out.par_chunks_mut(nu).enumerate().for_each(|(k, row)| {
        let v = grid.vs[k];
        let mut xs: Vec<f32> = Vec::new();
        for &(p, q) in &edges {
            if (p[1] <= v) != (q[1] <= v) {
                xs.push(p[0] + (v - p[1]) / (q[1] - p[1]) * (q[0] - p[0]));
            }
            if v < p[1].min(q[1]) - band || v > p[1].max(q[1]) + band {
                continue;
            }
            // The part of the edge within `band` of this row.
            let (lo, hi) = if (q[1] - p[1]).abs() < 1e-9 {
                (p[0].min(q[0]), p[0].max(q[0]))
            } else {
                let ta = ((v - band - p[1]) / (q[1] - p[1])).clamp(0.0, 1.0);
                let tb = ((v + band - p[1]) / (q[1] - p[1])).clamp(0.0, 1.0);
                let (ua, ub) = (p[0] + ta * (q[0] - p[0]), p[0] + tb * (q[0] - p[0]));
                (ua.min(ub), ua.max(ub))
            };
            let i0 = grid.us.partition_point(|&u| u < lo - band);
            let i1 = grid.us.partition_point(|&u| u <= hi + band);
            for (i, d) in row.iter_mut().enumerate().take(i1).skip(i0) {
                *d = d.min(segment([grid.us[i], v], p, q));
            }
        }
        for d in row.iter_mut() {
            *d = d.max(1e-6);
        }
        xs.sort_by(f32::total_cmp);
        for pair in xs.chunks_exact(2) {
            let i0 = grid.us.partition_point(|&u| u <= pair[0]);
            let i1 = grid.us.partition_point(|&u| u < pair[1]);
            for d in &mut row[i0.min(i1)..i1] {
                *d = -*d;
            }
        }
    });
    out
}

/// Where a line up through `u` last leaves the polygon: its top there.
pub(super) fn top_at(poly: &[[f32; 2]], u: f32) -> Option<f32> {
    let n = poly.len();
    (0..n)
        .filter_map(|j| {
            let (a, b) = (poly[j], poly[(j + 1) % n]);
            ((a[0] <= u) != (b[0] <= u)).then(|| a[1] + (u - a[0]) / (b[0] - a[0]) * (b[1] - a[1]))
        })
        .max_by(f32::total_cmp)
}

/// How far up from its bottom the polygon first reaches `width` across,
/// looking no higher than `most`.
pub(super) fn rise_to_width(poly: &[[f32; 2]], width: f32, most: f32) -> f32 {
    let n = poly.len();
    let bottom = poly.iter().map(|p| p[1]).fold(f32::MAX, f32::min);
    let steps = 200;
    for s in 0..=steps {
        let rise = most * s as f32 / steps as f32;
        let v = bottom + rise.max(1e-3);
        let xs: Vec<f32> = (0..n)
            .filter_map(|j| {
                let (a, b) = (poly[j], poly[(j + 1) % n]);
                ((a[1] <= v) != (b[1] <= v))
                    .then(|| a[0] + (v - a[1]) / (b[1] - a[1]) * (b[0] - a[0]))
            })
            .collect();
        let across = xs.iter().copied().fold(f32::MIN, f32::max)
            - xs.iter().copied().fold(f32::MAX, f32::min);
        if across >= width {
            return rise;
        }
    }
    most
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outlines_fill_their_box_and_the_field_finds_their_edges() {
        let grid = Grid {
            us: Grid::even(-2.0, 62.0, 0.5),
            vs: Grid::even(-2.0, 42.0, 0.5),
            period: None,
            poles: [false; 2],
            straight: true,
        };
        for outline in Outline::ALL {
            let form = Form {
                corner: 5.0,
                ..Form::default()
            };
            let poly = outline.polygon(60.0, 40.0, form);
            let (mut lo, mut hi) = ([f32::MAX; 2], [f32::MIN; 2]);
            for p in &poly {
                for a in 0..2 {
                    lo[a] = lo[a].min(p[a]);
                    hi[a] = hi[a].max(p[a]);
                }
            }
            assert!(lo[0].abs() < 1e-3 && lo[1].abs() < 1e-3, "{outline:?}");
            assert!((hi[0] - 60.0).abs() < 1e-3 && (hi[1] - 40.0).abs() < 1e-3);
            let f = field(&poly, &grid, 3.0);
            // The middle of each shape is inside; the corners of the box
            // around it are outside, except for a rectangle's.
            let corner = |u: f32, v: f32| {
                let i = grid.us.partition_point(|&x| x < u);
                let k = grid.vs.partition_point(|&x| x < v);
                (f[k * grid.nu() + i], [grid.us[i], grid.vs[k]])
            };
            // A crescent's middle is the bite taken out of it.
            if outline != Outline::Crescent {
                assert!(corner(30.0, 18.0).0 < 0.0, "{outline:?}");
            }
            assert!(f.iter().any(|&d| d < -2.0), "{outline:?} has no inside");
            // One loop, never crossing itself: its area is what the field
            // finds inside.
            let area: f32 = (0..poly.len())
                .map(|j| {
                    let (a, b) = (poly[j], poly[(j + 1) % poly.len()]);
                    a[0] * b[1] - b[0] * a[1]
                })
                .sum::<f32>()
                .abs()
                * 0.5;
            let cells = f.iter().filter(|&&d| d < 0.0).count() as f32 * 0.25;
            assert!(
                (cells - area).abs() < area * 0.05 + 20.0,
                "{outline:?}: {cells} {area}"
            );
            assert!(corner(-1.0, 20.0).0 > 0.0 && corner(61.0, 20.0).0 > 0.0);
            // Exact near the edge: compare with the slow distance.
            for &(u, v) in &[(30.0, 1.0), (2.0, 20.0), (45.0, 35.0), (10.0, 5.0)] {
                let (fast, p) = corner(u, v);
                let slow = polygon(p, &poly).clamp(-3.0, 3.0);
                assert!(
                    (fast - slow).abs() < 1e-3,
                    "{outline:?} at {p:?}: {fast} {slow}"
                );
            }
        }
        assert_eq!(Outline::from_name("Heart"), Some(Outline::Heart));
        assert_eq!(Outline::from_name("circle"), Some(Outline::Oval));
        assert_eq!(Outline::from_name("blob"), None);
    }

    #[test]
    fn a_heart_has_its_dip_at_the_top_and_its_point_at_the_bottom() {
        let poly = Outline::Heart.polygon(50.0, 40.0, Form::default());
        let dip = top_at(&poly, 25.0).unwrap();
        assert!(dip < 36.0 && dip > 25.0, "{dip}");
        assert!(top_at(&poly, 12.0).unwrap() > 38.0);
        // It narrows to a point: a third of its width only well up.
        assert!(rise_to_width(&poly, 50.0 / 3.0, 20.0) > 4.0);
        let square = Outline::Rectangle.polygon(50.0, 40.0, Form::default());
        assert!(rise_to_width(&square, 50.0 / 3.0, 20.0) < 0.2);
    }

    #[test]
    fn distances_to_simple_shapes() {
        assert!((circle([3.0, 4.0], [0.0, 0.0], 2.0) - 3.0).abs() < 1e-6);
        assert!((boxed([5.0, 0.0], [0.0, 0.0], [2.0, 1.0], 0.0) - 3.0).abs() < 1e-6);
        assert!((boxed([0.0, 0.0], [0.0, 0.0], [2.0, 1.0], 0.0) + 1.0).abs() < 1e-6);
        let square = rounded_rect(4.0, 4.0, 0.0);
        assert!((polygon([2.0, 2.0], &square) + 2.0).abs() < 1e-6);
        assert!((polygon([6.0, 2.0], &square) - 2.0).abs() < 1e-6);
        assert!((segment([1.0, 1.0], [0.0, 0.0], [2.0, 0.0]) - 1.0).abs() < 1e-6);
    }
}
