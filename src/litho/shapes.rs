//! The shapes: where each puts its pictures, how its sheet bends, and the
//! pieces that stand it up, hold its light or hang it.

use super::outline;
use super::parts;
use super::picture::Picture;
use super::sheet::{self, Grid};
use super::{
    CordSide, Detail, Fit, Fitting, FrameStyle, Hanger, Litho, Outline, ReliefCurve, Shape, Stand,
    Top,
};
use crate::mesh::Mesh;
use anyhow::Result;
use rayon::prelude::*;
use std::f32::consts::{FRAC_PI_2, PI, TAU};

/// Most corners on a sheet whose plain faces are drawn as strips, and on a
/// ball, where every cell has its own triangles.
const MOST_CORNERS: f32 = 2_400_000.0;
const MOST_CORNERS_BALL: f32 = 1_200_000.0;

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
    /// Pieces printed on their own: the cube's lid, the plate's light box.
    pub pieces: Vec<(&'static str, Mesh)>,
    /// The u from and to of each flat side that shows a picture, round a
    /// cube or prism, for a preview that lays them out apart. Empty for
    /// other shapes and a picture all the way round.
    pub panels: Vec<[f32; 2]>,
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
    let scale = (s.max_samples_m / 2.4).clamp(0.1, 10.0);
    match detail {
        Detail::Print => s.step_mm.max((area / (most * scale)).sqrt()),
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
    /// Symmetrical relief split 50/50 across front and back faces.
    double_sided: bool,
    /// Luminance-to-thickness mapping curve.
    curve: ReliefCurve,
    /// The frame's width and thickness.
    frame: f32,
    thick: f32,
    style: FrameStyle,
    raise: f32,
    /// How fast the picture may thin in from the frame, mm per mm, or 0
    /// for as fast as it likes. A wall leaning out as it prints needs
    /// this: a sudden step there leaves a lip on the inside that closes a
    /// groove all round, which pulls like a suction cup.
    taper: f32,
}

impl Look {
    fn of(s: &Litho) -> Look {
        Look {
            thinnest: s.thinnest_mm,
            thickest: s.thickest_mm,
            negative: s.negative,
            outside: s.relief_outside,
            double_sided: s.double_sided,
            curve: s.relief_curve,
            frame: s.frame_mm,
            thick: s.frame_thick_mm,
            style: s.frame_style,
            raise: s.raise_mm,
            // Bevel slope controlled by bevel_angle_deg (45° = 1.0 mm/mm).
            taper: if s.bevel && s.frame_mm > 0.0 {
                1.0 / s.bevel_angle_deg.clamp(15.0, 80.0).to_radians().tan()
            } else {
                0.0
            },
        }
    }

    /// How far in from the frame the bevel reaches before the picture is
    /// its own thickness everywhere.
    fn bevel_reach(&self) -> f32 {
        if self.taper > 0.0 {
            (self.thick.max(self.thickest) - self.thinnest).max(0.0) / self.taper
        } else {
            0.0
        }
    }

    /// Tapers the picture in from the frame for a wall that leans out by
    /// `lean` radians from upright as it prints: gentler than the bevel
    /// where it has to be.
    fn lean_out(&mut self, lean: f32) {
        if !self.outside && lean > 1f32.to_radians() {
            let most = 0.8 / lean.tan();
            self.taper = if self.taper > 0.0 {
                self.taper.min(most)
            } else {
                most
            };
        }
    }

    /// The flat back plane when relief faces outside: deep enough to hold
    /// both the frame and the thickest dark pixels without an inside step.
    fn back_plane(&self) -> f32 {
        self.thick.max(self.thickest)
    }

    /// Front and back depth where the picture is `gray`.
    fn relief(&self, gray: f32) -> [f32; 2] {
        let raw = (if self.negative { gray } else { 1.0 - gray }).clamp(0.0, 1.0);
        let mapped = match self.curve {
            ReliefCurve::Linear => raw,
            ReliefCurve::BeerLambert => {
                // Physical exponential attenuation: T = exp(-k * d).
                let light = 1.0 - raw;
                let k = 3.0_f32;
                let e = (-k).exp();
                let trans = e + (1.0 - e) * light;
                (-trans.ln() / k).clamp(0.0, 1.0)
            }
            ReliefCurve::Sigmoid => {
                let k = 6.0_f32;
                let s0 = 1.0 / (1.0 + (0.5 * k).exp());
                let s1 = 1.0 / (1.0 + (-0.5 * k).exp());
                let sx = 1.0 / (1.0 + (-k * (raw - 0.5)).exp());
                ((sx - s0) / (s1 - s0)).clamp(0.0, 1.0)
            }
        };
        let depth = self.thinnest + mapped * (self.thickest - self.thinnest);
        if self.double_sided {
            let mid = self.back_plane() * 0.5;
            [mid - depth * 0.5, mid + depth * 0.5]
        } else if self.outside {
            let back = self.back_plane();
            [back - depth, back]
        } else {
            [0.0, depth]
        }
    }

    /// Front and back depth in the frame, `inset` in from its outer edge.
    fn frame_at(&self, inset: f32) -> [f32; 2] {
        let t = self.thick;
        let (front_base, back) = if self.double_sided {
            let mid = self.back_plane() * 0.5;
            (mid - t * 0.5, mid + t * 0.5)
        } else if self.outside {
            let b = self.back_plane();
            (b - t, b)
        } else {
            (0.0, t)
        };
        match self.style {
            FrameStyle::Flat => [front_base, back],
            FrameStyle::Raised => [front_base - self.raise, back],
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
                [front_base + (t - edge) * (1.0 - p), back]
            }
        }
    }

    /// Front and back depth with separate outer-edge and picture-window
    /// insets: `outer_inset` shapes the outer frame edge, while `inner_inset`
    /// drives the 45° inner bevel from the frame down into the picture.
    fn at_window(&self, outer_inset: f32, inner_inset: f32, gray: Option<f32>) -> [f32; 2] {
        match gray {
            Some(g) if inner_inset >= self.frame => {
                let [front, back] = self.relief(g);
                if self.taper <= 0.0 {
                    return [front, back];
                }
                // In from the frame, the relief steps down from the frame's
                // inner crest no faster than the 45° taper allows.
                let reach = (inner_inset - self.frame) * self.taper;
                let [frame_f, frame_b] = self.frame_at(self.frame);
                if self.outside {
                    [front.min(frame_f + reach), back]
                } else {
                    [front, back.max(frame_b - reach)]
                }
            }
            _ => self.frame_at(outer_inset.max(0.0)),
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
    /// Filling: which part shows, -1 to 1 across (left to right) and up
    /// (bottom to top).
    focus: [f32; 2],
    /// Picture zoom multiplier inside the window.
    zoom: f32,
}

impl Canvas {
    #[allow(clippy::too_many_arguments)]
    fn new(
        picture: &Picture,
        rect: [f32; 4],
        repeat: u32,
        fit: Fit,
        focus: [f32; 2],
        period: Option<f32>,
        step: f32,
        zoom: f32,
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
            focus,
            zoom: zoom.clamp(0.5, 3.0),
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
            Fit::Fill => {
                let [sx, sy] = self.scale;
                (
                    0.5 + (x - 0.5) * sx + self.focus[0] * (1.0 - sx) * 0.5,
                    0.5 + (y - 0.5) * sy - self.focus[1] * (1.0 - sy) * 0.5,
                )
            }
            Fit::Fit => {
                let x = 0.5 + (x - 0.5) / self.scale[0];
                let y = 0.5 + (y - 0.5) / self.scale[1];
                if !(0.0..=1.0).contains(&x) || !(0.0..=1.0).contains(&y) {
                    return Some(1.0);
                }
                (x, y)
            }
        };
        let (x, y) = if (self.zoom - 1.0).abs() > 1e-4 {
            let zx = 0.5 + (x - 0.5) / self.zoom;
            let zy = 0.5 + (y - 0.5) / self.zoom;
            if !(0.0..=1.0).contains(&zx) || !(0.0..=1.0).contains(&zy) {
                return Some(1.0);
            }
            (zx, zy)
        } else {
            (x, y)
        };
        Some(self.picture.at(x, y))
    }
}

/// The gray a print shows at `at`, across from the left and up from the
/// bottom of a window, each from 0 to 1.
#[cfg(test)]
pub(super) fn printed_gray(
    picture: &Picture,
    window: [f32; 2],
    s: &Litho,
    crop: [f32; 2],
    at: [f32; 2],
) -> f32 {
    let rect = [0.0, window[0], 0.0, window[1]];
    let toned = picture.toned(&s.tone.turned(s.turn_of(0)));
    let step = window[0].min(window[1]) / 400.0;
    Canvas::new(&toned, rect, 1, s.fit, crop, None, step, s.zoom)
        .gray(at[0] * window[0], at[1] * window[1])
        .unwrap_or(1.0)
}

/// [`sample_cut`], with explicit `(outer_inset, inner_inset)` per sample so
/// multi-panel shapes bevel all four sides of every picture window while
/// keeping corners, socket holes and slots at full frame thickness.
fn sample_window(
    grid: &Grid,
    look: &Look,
    region: impl Fn(usize, f32, f32) -> f32 + Sync,
    cut: impl Fn(f32, f32) -> f32 + Sync,
    insets: impl Fn(usize, f32, f32, f32) -> (f32, f32) + Sync,
    gray: impl Fn(f32, f32) -> Option<f32> + Sync,
) -> Vec<[f32; 3]> {
    let (nu, nv) = (grid.nu(), grid.nv());
    let mut out: Vec<[f32; 3]> = (0..nu * nv)
        .into_par_iter()
        .map(|n| {
            let (u, v) = (grid.us[n % nu], grid.vs[n / nu]);
            let edge = region(n, u, v);
            let (outer_in, inner_in) = insets(n, u, v, edge);
            let [front, back] = look.at_window(outer_in, inner_in, gray(u, v));
            [edge.max(cut(u, v)), front, back]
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

/// How the light gets into a cube lit through its back wall, in the
/// back's u and v.
enum WayIn {
    /// A round hole for a lamp socket.
    Hole { centre: [f32; 2], radius: f32 },
    /// The whole back open inside its frame.
    Door { centre: [f32; 2], half: [f32; 2] },
    /// A doorway with a half-oval arch `rise` tall on top.
    Arch {
        centre: [f32; 2],
        half: [f32; 2],
        rise: f32,
    },
}

impl WayIn {
    /// Signed distance from (u, v) to the opening, below 0 inside it.
    fn distance(&self, p: [f32; 2]) -> f32 {
        match *self {
            WayIn::Hole { centre, radius } => outline::circle(p, centre, radius),
            WayIn::Door { centre, half } => {
                outline::boxed(p, centre, half, half[0].min(half[1]).min(3.0))
            }
            WayIn::Arch { centre, half, rise } => {
                let door = outline::boxed(p, centre, half, 0.0);
                if rise < 0.5 {
                    return door;
                }
                // Near enough a distance for an oval this flat.
                let top = [centre[0], centre[1] + half[1]];
                let (x, y) = ((p[0] - top[0]) / half[0], (p[1] - top[1]) / rise);
                let arch = (x.hypot(y) - 1.0) * half[0].min(rise);
                door.min(if p[1] >= top[1] { arch } else { f32::MAX })
            }
        }
    }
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

/// Vents where a lamp's wall meets the bed: wide, and tall to the top of
/// their arch, low enough to stay in the frame.
/// A slot under a socket ring, from its hole out to a vent: wide and tall.
const SLOT_MM: [f32; 2] = [3.0, 1.5];

/// Which ways on the bed a lamp's vents face, from the axis: one into each
/// gap between a socket ring's spokes, else two either side of the back.
/// A slot under the fitting leads out to the first.
fn vent_angles(s: &Litho, back: f32) -> Vec<f32> {
    if !s.vents {
        Vec::new()
    } else if s.fitting == Fitting::Socket && s.spokes > 0 {
        let n = s.spokes as f32;
        (0..s.spokes).map(|k| back + TAU * k as f32 / n).collect()
    } else {
        vec![back - TAU / 16.0, back + TAU / 16.0]
    }
}

/// A slab from `z0` to `z1` with slots through its bottom from its middle
/// out along each of `slots`, `far` long, `size` wide and tall.
#[allow(clippy::too_many_arguments)]
fn slotted_slab(
    lo: [f32; 2],
    hi: [f32; 2],
    z0: f32,
    z1: f32,
    slots: &[f32],
    [w, h]: [f32; 2],
    far: f32,
    sdf: impl Fn([f32; 2]) -> f32 + Sync,
) -> Mesh {
    if slots.is_empty() {
        return parts::slab(lo, hi, z0, z1, sdf);
    }
    let cut = |p: [f32; 2]| {
        slots
            .iter()
            .map(|&a| slot(p, a, w, far))
            .fold(f32::MAX, f32::min)
    };
    let top = (z0 + h).min(z1);
    let mut mesh = parts::slab(lo, hi, z0, top, |p| sdf(p).max(-cut(p)));
    if z1 > top + 0.05 {
        mesh.append(&parts::slab(lo, hi, top - 0.05, z1, &sdf));
    }
    mesh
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
    let poly = s.outline.polygon(w, h, s.form());
    let top_mid = outline::top_at(&poly, w * 0.5).unwrap_or(h);
    // A tab with a hole above the middle of the top: its centre, the
    // hole's radius and the tab's.
    let boxed = s.boxed();
    let tab = (s.hanger == Hanger::Hole && !boxed).then(|| {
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
    // Measured far enough in to reach past the frame and its bevel.
    let field = outline::field(&poly, &grid, fw + look.bevel_reach() + 4.0 * step);
    let canvas = Canvas::new(
        pic,
        [fw, w - fw, fw, h - fw],
        1,
        s.fit,
        s.crop_of(0),
        None,
        step,
        s.zoom,
    );
    let samples = sample_window(
        &grid,
        &look,
        |n, u, v| match tab {
            Some((c, r, outer)) => field[n]
                .min(outline::circle([u, v], c, outer))
                .max(-outline::circle([u, v], c, r)),
            None => field[n],
        },
        |_, _| f32::MIN,
        |n, u, v, edge| match tab {
            // Keep the hanger tab hole rim at full frame thickness while
            // beveling the plate's outer outline cleanly.
            Some((c, _, outer)) => {
                let outer_sdf = field[n].min(outline::circle([u, v], c, outer));
                (-outer_sdf, -field[n])
            }
            None => (-edge, -edge),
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
            "Curve eased to {:.0}° so the plate clears itself",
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
    if s.stand == Stand::Foot && !boxed {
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
    if s.hanger == Hanger::Loop && !boxed {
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
    let mut pieces = Vec::new();
    if boxed {
        // How far the relief stands out behind the frame, into the box.
        let behind = if look.outside {
            0.0
        } else {
            (s.thickest_mm - look.thick).max(0.0)
        };
        let plate_thick = if look.outside {
            look.back_plane()
        } else {
            look.thick
        };
        let made = light_box(s, &poly, [w, h], fw, plate_thick, behind, print, &mut notes);
        if let Some(mesh) = made {
            pieces.push(("Light box", mesh));
        }
    }
    Ok(Built {
        body: Body {
            grid,
            samples,
            place,
        },
        parts,
        pieces,
        panels: Vec::new(),
        boxes,
        notes,
    })
}

/// A box behind a flat plate that holds a light: a back, walls that follow
/// the plate's outline, and a ledge the plate's frame rests on, so the
/// plate presses in flush with the front. It prints on its back, open side
/// up. `behind` is how far the relief stands out behind the frame, which
/// is `thick` deep. The mesh is only made for printing.
#[allow(clippy::too_many_arguments)]
fn light_box(
    s: &Litho,
    poly: &[[f32; 2]],
    [w, h]: [f32; 2],
    fw: f32,
    thick: f32,
    behind: f32,
    print: bool,
    notes: &mut Vec<String>,
) -> Option<Mesh> {
    let (wall, fit, depth) = (s.box_wall_mm, s.box_fit_mm, s.box_depth_mm);
    let back_t = if s.box_back_mm > 0.0 {
        s.box_back_mm
    } else {
        wall
    };
    let floor_t = if s.box_floor_mm > 0.0 {
        s.box_floor_mm
    } else {
        wall
    };
    let extra_floor = (floor_t - wall).max(0.0);
    if depth < behind + 3.0 {
        notes.push(format!(
            "The relief stands {behind:.1} mm behind the frame, nearly the box's {depth:.0} mm · a deeper box leaves room for the light"
        ));
    }
    if !print {
        return None;
    }
    // A coarser outline is plenty for the box, and quicker to measure.
    let every = poly.len().div_ceil(240).max(1);
    let poly: Vec<[f32; 2]> = poly
        .iter()
        .step_by(every)
        .map(|p| [p[0] - w * 0.5, p[1] - h * 0.5])
        .collect();
    let bottom = poly.iter().map(|p| p[1]).fold(f32::MAX, f32::min);
    let top_y = poly.iter().map(|p| p[1]).fold(f32::MIN, f32::max);
    let out = |p: [f32; 2]| outline::polygon(p, &poly);
    // A flat foot when the outline has no flat bottom to stand on.
    let foot_w = (w * 0.6).clamp(20.0_f32.min(w), w);
    let flat = outline::rise_to_width(&poly, w * 0.3, h) < 0.5;
    let foot = (s.box_foot && !flat).then(|| {
        let rise = outline::rise_to_width(&poly, foot_w, h * 0.45);
        let lo = bottom - fit - floor_t;
        (
            [0.0, lo + (rise + fit + floor_t) * 0.5],
            [foot_w * 0.5, (rise + fit + floor_t) * 0.5],
        )
    });
    // Independent thicker bottom floor wall when box_floor_mm > box_wall_mm.
    let floor_bar = (extra_floor > 0.05).then(|| {
        let bar_w = if flat {
            w * 0.5 + fit + wall
        } else {
            foot_w * 0.5
        };
        let half_y = (extra_floor + wall * 0.5) * 0.5;
        let cy = bottom - fit - floor_t + half_y;
        ([0.0, cy], [bar_w, half_y])
    });
    let outer = |p: [f32; 2]| {
        let mut d = out(p) - fit - wall;
        if let Some((c, half)) = foot {
            d = d.min(outline::boxed(p, c, half, 0.0));
        }
        if let Some((c, half)) = floor_bar {
            d = d.min(outline::boxed(p, c, half, 0.0));
        }
        d
    };
    // The keyhole high up, under the top's middle.
    let key = if s.keyhole {
        outline::top_at(&poly, 0.0).map(|top| [0.0, top - s.keyhole_drop_mm])
    } else {
        None
    };
    let head_r = s.keyhole_head_mm * 0.5;
    let slot_r = head_r * 0.5;
    let back_sdf = |p: [f32; 2]| {
        let mut d = outer(p);
        if let Some(c) = key {
            let head = outline::circle(p, c, head_r);
            let slot = outline::boxed(
                p,
                [c[0], c[1] + head_r * 0.9],
                [slot_r, head_r * 0.9],
                slot_r,
            );
            d = d.max(-head.min(slot));
        }
        d
    };
    let rest = if s.box_ledge_width_mm > 0.0 {
        s.box_ledge_width_mm
    } else {
        (fw - 0.8).max(1.0)
    };
    let ledge = s.box_ledge_mm;
    let top_back = back_t + depth;
    let top = top_back + thick;
    let (mut lo, mut hi) = ([f32::MAX; 2], [f32::MIN; 2]);
    for p in &poly {
        for a in 0..2 {
            lo[a] = lo[a].min(p[a] - fit - wall - 1.0);
            hi[a] = hi[a].max(p[a] + fit + wall + 1.0);
        }
    }
    if let Some((c, half)) = foot {
        lo[1] = lo[1].min(c[1] - half[1] - 1.0);
    }
    if let Some((c, half)) = floor_bar {
        lo[1] = lo[1].min(c[1] - half[1] - 1.0);
    }
    let mut mesh = parts::slab(lo, hi, 0.0, back_t, back_sdf);
    // Openings low in its walls, on the back: cord on the chosen side, plus
    // suction-relief vents so the inside stays open to the resin vat.
    let side_x = |sign: f32| {
        let far = poly.iter().map(|p| sign * p[0]).fold(f32::MIN, f32::max);
        let ys: Vec<f32> = poly
            .iter()
            .filter(|p| sign * p[0] > far - 0.5)
            .map(|p| p[1])
            .collect();
        [sign * far, ys.iter().sum::<f32>() / ys.len() as f32]
    };
    // Each opening: (center, half_xy, height_up_from_back).
    let mut openings: Vec<([f32; 2], [f32; 2], f32)> = Vec::new();
    let [vw, vh] = s.vent_size_mm;
    let wall_reach = fit + wall.max(floor_t) + 1.5;
    let cord = s.cord_mm.min(depth - 1.0);
    let mut left_used = false;
    let mut right_used = false;
    if cord > 0.5 {
        match s.cord_side {
            CordSide::Right => {
                openings.push((side_x(1.0), [wall_reach, cord * 0.5], cord));
                right_used = true;
            }
            CordSide::Left => {
                openings.push((side_x(-1.0), [wall_reach, cord * 0.5], cord));
                left_used = true;
            }
            CordSide::Bottom => {
                openings.push(([0.0, bottom], [cord * 0.5, wall_reach], cord));
            }
            CordSide::Top => {
                openings.push(([0.0, top_y], [cord * 0.5, wall_reach], cord));
            }
        }
    }
    if s.vents {
        if !left_used {
            openings.push((side_x(-1.0), [wall_reach, vw * 0.5], vh));
        }
        if !right_used {
            openings.push((side_x(1.0), [wall_reach, vw * 0.5], vh));
        }
    }
    let ring = |p: [f32; 2]| outer(p).max(-(out(p) - fit));
    // From the back up, a band to the top of each opening in turn, cut by
    // the openings that reach that high.
    let mut tops: Vec<f32> = openings.iter().map(|o| o.2).collect();
    tops.sort_by(f32::total_cmp);
    tops.dedup();
    let mut z = back_t - 0.2;
    for &up in &tops {
        let open: Vec<_> = openings.iter().filter(|o| o.2 >= up).collect();
        mesh.append(&parts::slab(lo, hi, z, back_t + up, |p| {
            open.iter().fold(ring(p), |d, &&(c, half, _)| {
                d.max(-outline::boxed(p, c, half, 0.0))
            })
        }));
        z = back_t + up - 0.05;
    }
    mesh.append(&parts::slab(lo, hi, z, top, ring));
    mesh.append(&parts::slab(lo, hi, top_back - ledge, top_back, |p| {
        outer(p).max(-(out(p) + rest))
    }));
    // Under the ledge, steps that slope in at 45°, so it builds out from
    // the wall a little each layer and needs no supports.
    let reach = fit + rest;
    let steps = (reach / 0.5).ceil().max(1.0) as usize;
    let dz = reach / steps as f32;
    for k in 1..steps {
        // Step k down from the ledge reaches in one part in `steps` less
        // than the one above it.
        let edge = fit - reach * (steps - k) as f32 / steps as f32;
        let z1 = top_back - ledge - dz * (k - 1) as f32;
        let z0 = (z1 - dz - 0.05).max(back_t - 0.2);
        if z0 < z1 {
            mesh.append(&parts::slab(lo, hi, z0, z1, |p| {
                outer(p).max(-(out(p) - edge))
            }));
        }
    }
    // Built lying on its back, open side up: the way it prints.
    Some(mesh)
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
                pts, at, miters, ..
            } => {
                let n = pts.len();
                let u = u.rem_euclid(at[n]);
                let j = at.partition_point(|&a| a <= u).saturating_sub(1).min(n - 1);
                let f = ((u - at[j]) / (at[j + 1] - at[j])).clamp(0.0, 1.0);
                let (a, b) = (pts[j], pts[(j + 1) % n]);
                let (ma, mb) = (miters[j], miters[(j + 1) % n]);
                // Interpolate between the two mitered corners at depth `t`:
                // perpendicular distance stays exact `t` across the whole face
                // and inner walls never fold back or self-intersect at corners.
                let pa = [a[0] - t * ma[0], a[1] - t * ma[1]];
                let pb = [b[0] - t * mb[0], b[1] - t * mb[1]];
                [pa[0] + f * (pb[0] - pa[0]), pa[1] + f * (pb[1] - pa[1]), v]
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

    /// The u where the wall's bottom lies along `angle` on the bed, seen
    /// from its axis.
    fn u_toward(&self, angle: f32) -> f32 {
        match self {
            Wall::Round { rref, .. } => ((angle - FRAC_PI_2) * rref).rem_euclid(self.period()),
            Wall::Panels { pts, at, .. } => {
                let d = [angle.cos(), angle.sin()];
                let cross = |a: [f32; 2], b: [f32; 2]| a[0] * b[1] - a[1] * b[0];
                let n = pts.len();
                (0..n)
                    .find_map(|j| {
                        let (a, b) = (pts[j], pts[(j + 1) % n]);
                        let e = [b[0] - a[0], b[1] - a[1]];
                        let den = cross(e, d);
                        if den.abs() < 1e-9 {
                            return None;
                        }
                        let t = -cross(a, d) / den;
                        let along = (a[0] + t * e[0]) * d[0] + (a[1] + t * e[1]) * d[1];
                        ((-1e-4..=1.0 + 1e-4).contains(&t) && along > 0.0)
                            .then(|| at[j] + t.clamp(0.0, 1.0) * (at[j + 1] - at[j]))
                    })
                    .unwrap_or(0.0)
            }
        }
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

/// The groove a cube's lid slides along, as Lithophane Maker's light box
/// has: round the top of the front and both sides, with the back wall
/// stopping at its floor so the lid slides in over it from behind.
struct Slide {
    /// How far the walls' inside face is from their outside, at the top.
    face: f32,
    /// The groove's floor and ceiling, up the wall.
    floor: f32,
    ceiling: f32,
    groove: f32,
    /// Vertical rise per millimetre of inward overhang (cotangent of overhang angle).
    slope: f32,
}

/// How far the lid's edge keeps from the wall in its groove.
const LID_PLAY_MM: f32 = 1.0;
/// The lip over the groove, up the wall.
const LIP_MM: f32 = 2.0;

impl Slide {
    fn new(s: &Litho, top: f32, span: f32) -> Slide {
        let face = s.frame_thick_mm.max(s.thickest_mm);
        let ceiling = top - LIP_MM;
        let max_groove = (span * 0.5 - face - 1.0).max(0.5);
        let groove = s.lid_groove_mm.clamp(0.5, 8.0).min(max_groove);
        let slope = 1.0 / s.bevel_angle_deg.clamp(15.0, 80.0).to_radians().tan();
        Slide {
            face,
            floor: ceiling - (lid_thick(s) + 2.0 * s.lid_fit_mm),
            ceiling,
            groove,
            slope,
        }
    }

    /// Mitred U-shaped rails round the inside of the left, front and right
    /// walls: one under the groove bevelled at the overhang angle so it prints
    /// without supports, and the lip over it flush with the cube's top.
    fn rails(&self, x0: f32, x1: f32, y0: f32, y1: f32) -> Mesh {
        let f = (self.face - 0.3).max(0.05);
        let g = self.face + self.groove;
        let top = self.ceiling + LIP_MM;
        let z_bot = (self.floor - (g - f) * self.slope).max(0.0);
        let mut mesh = Mesh::empty();
        if self.floor > z_bot + 0.05 {
            let under = [[f, z_bot], [g, self.floor], [f, self.floor]];
            mesh.append(&parts::miter_u(&under, x0, x1, y0, y1));
        }
        let flat = self.face + (self.groove * 0.6).min((self.groove - 0.25).max(0.2));
        let knee = (self.ceiling + (g - flat) * self.slope).min(top - 0.1);
        if knee > self.ceiling + 0.02 {
            let lip = [
                [f, self.ceiling],
                [flat, self.ceiling],
                [g, knee],
                [g, top],
                [f, top],
            ];
            mesh.append(&parts::miter_u(&lip, x0, x1, y0, y1));
        } else {
            let lip = [[f, self.ceiling], [g, self.ceiling], [g, top], [f, top]];
            mesh.append(&parts::miter_u(&lip, x0, x1, y0, y1));
        }
        mesh
    }
}

/// How thick a cube's lid is at most: its frame or its relief.
fn lid_thick(s: &Litho) -> f32 {
    s.frame_thick_mm.max(s.thickest_mm)
}

/// A cube's sliding lid, across and front to back: in the grooves at the
/// front and sides, and over the back wall to its outside.
pub(super) fn lid_size(s: &Litho) -> [f32; 2] {
    let [w, d] = s.cube_mm;
    let face = s.frame_thick_mm.max(s.thickest_mm);
    [w - 2.0 * (face + LID_PLAY_MM), d - face - LID_PLAY_MM]
}

/// The settings for a cube's lid: a flat plate the lid's size, with the
/// cube's look and its own crop. The picture comes already turned.
pub(super) fn lid_plate(s: &Litho) -> Litho {
    let [w, d] = lid_size(s);
    Litho {
        shape: Shape::Flat,
        outline: Outline::Rectangle,
        corner_mm: 0.0,
        width_mm: w,
        height_mm: d,
        frame_style: FrameStyle::Flat,
        stand: Stand::None,
        hanger: Hanger::None,
        light_box: false,
        turns: Vec::new(),
        crops: vec![s.lid_crop],
        ..s.clone()
    }
}

/// Builds a cube's sliding lid as one closed shell, printed upright and upside
/// down so its widest back edge sits on the bed (`z = 0`) with no overhangs.
/// The lower flange slides inside the box's groove while the raised crown and
/// 45° back wedge corners sit flush with the box's top rim.
fn lid_mesh(s: &Litho, sl: &Slide, pic: &Picture, detail: Detail) -> Mesh {
    let [w, d] = s.cube_mm;
    let face = sl.face;
    let top = sl.ceiling + LIP_MM;
    let slot_h = (top - sl.floor).max(face);
    let crown = (slot_h - face).max(0.0);
    let wing = (face + LID_PLAY_MM).min(w * 0.35);
    let d_lid = (d - wing).max(10.0);
    let wing = wing.min(d_lid * 0.45);
    let lip_play = s.lid_fit_mm.clamp(0.25, 1.0);
    let cap_inset = (face + sl.groove + lip_play).min(w * 0.45).min(d * 0.45);
    let front_cap = (d - cap_inset).clamp(wing.min(d_lid * 0.5), d_lid);

    // Widest at v = 0 (back edge on the bed), tapering inward at 45° over the
    // bottom `wing` mm to the sliding flange width.
    let poly = [
        [0.0, 0.0],
        [w, 0.0],
        [w - wing, wing],
        [w - wing, d_lid],
        [wing, d_lid],
        [wing, wing],
    ];
    let plate_s = lid_plate(s);
    let look = Look::of(&plate_s);
    let fw = s.frame_mm.min(w * 0.3).min(d_lid * 0.3);
    let u0 = fw.max(cap_inset + 0.5).min(w * 0.4);
    let u1 = (w - u0).max(u0 + 1.0);
    let v0 = fw.min(d_lid * 0.4);
    let v1 = (d_lid - fw).min(front_cap - 0.5).max(v0 + 1.0);

    let step = step_for(&plate_s, detail, w, d_lid, MOST_CORNERS);
    let m = 2.5 * step;
    // Pin rows and columns right inside the 45° bottom wedge tips so marching
    // squares preserves the full cube width at z = 0 regardless of `step`.
    let with_lines = |lines: Vec<f32>, extra: &[f32]| -> Vec<f32> {
        let mut out: Vec<f32> = lines
            .into_iter()
            .filter(|&x| extra.iter().all(|&e| (x - e).abs() > 0.004))
            .collect();
        out.extend_from_slice(extra);
        out.sort_by(f32::total_cmp);
        out
    };
    let grid = Grid {
        us: with_lines(Grid::even(-m, w + m, step), &[0.0, 0.02, w - 0.02, w]),
        vs: with_lines(Grid::even(-m, d_lid + m, step), &[0.0, 0.01]),
        period: None,
        poles: [false; 2],
        straight: true,
    };
    let canvas = Canvas::new(
        pic,
        [u0, u1, v0, v1],
        1,
        s.fit,
        s.lid_crop,
        None,
        step,
        s.zoom,
    );
    let nu = grid.nu();
    let nv = grid.nv();
    let mut samples: Vec<[f32; 3]> = grid.map(|u, v| {
        let sdf = outline::polygon([u, v], &poly);
        if sdf >= 0.0 {
            return [sdf, crown, slot_h];
        }
        let left_edge = v.min(cap_inset);
        let in_crown = u >= left_edge && (w - u) >= left_edge && v <= front_cap;
        if !in_crown {
            return [sdf, crown, slot_h];
        }
        let in_pic = (u - u0).min(u1 - u).min(v - v0).min(v1 - v);
        let [front, back] = if in_pic >= 0.0
            && let Some(gray) = canvas.gray(u0 + u1 - u, v0 + v1 - v)
        {
            let [rf, rb] = look.relief(gray);
            let depth = (rb - rf).clamp(0.1, (slot_h - 0.1).max(0.1));
            if look.double_sided {
                let mid = slot_h - face * 0.5;
                let mut f = (mid - depth * 0.5).max(0.0);
                let mut b = (mid + depth * 0.5).min(slot_h);
                if look.taper > 0.0 {
                    f = f.min(in_pic * look.taper);
                    b = b.max(slot_h - in_pic * look.taper);
                }
                [f, b]
            } else if look.outside {
                let mut f = (slot_h - depth).max(0.0);
                if look.taper > 0.0 {
                    f = f.min(in_pic * look.taper);
                }
                [f, slot_h]
            } else {
                let mut b = depth;
                if look.taper > 0.0 {
                    b = b.max(slot_h - in_pic * look.taper);
                }
                [0.0, b]
            }
        } else {
            [0.0, slot_h]
        };
        [sdf, front, back]
    });
    // Carry inner depths across the boundary so cut cells interpolate cleanly.
    let carried: Vec<(usize, [f32; 2])> = (0..nu * nv)
        .filter_map(|n| {
            if samples[n][0] < 0.0 {
                return None;
            }
            let (i, k) = ((n % nu) as isize, (n / nu) as isize);
            let (mut sum, mut count) = ([0.0f32; 2], 0u32);
            for dk in -1..=1 {
                let nk = k + dk;
                if nk < 0 || nk >= nv as isize {
                    continue;
                }
                for di in -1..=1 {
                    let ni = i + di;
                    if ni < 0 || ni >= nu as isize {
                        continue;
                    }
                    let s = samples[nk as usize * nu + ni as usize];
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
        samples[n][1] = front;
        samples[n][2] = back;
    }
    sheet::mesh(&grid, &samples, |u, v, t| [u - w * 0.5, t, v])
}

/// How tall a lamp, prism or cube is: as set, or to suit a first picture
/// of `aspect` shown `across` wide.
pub(super) fn tube_height(s: &Litho, across: f32, rise: f32, aspect: f32) -> f32 {
    if s.height_mm > 0.0 {
        s.height_mm
    } else {
        let length = across / aspect + 2.0 * s.frame_mm;
        (length * length - rise * rise).max(100.0).sqrt()
    }
    .clamp(10.0, 800.0)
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
                (first - 2.0 * fw.min(first * 0.3)).max(1.0)
            }
        }
    };
    let rise = (r1 - r0).abs();
    let height = tube_height(s, across, rise, pic.aspect());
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
    if r1 > r0 {
        look.lean_out((r1 - r0).atan2(height));
    }
    if rise > 0.0 {
        let lean = rise.atan2(height).to_degrees();
        if lean > 35.0 {
            notes.push(format!(
                "Wall leans {lean:.0}° from upright · hard to print without supports · a taller shade or closer end sizes lean less"
            ));
        }
    }
    let period = wall.period();
    let length = wall.length();
    look.frame = fw.min(length * 0.3);
    let fw = look.frame;
    // A preview of separate sides gives each its own share of samples.
    let step = match (&wall, detail) {
        (Wall::Panels { at, .. }, Detail::Preview(side)) if !s.panorama => {
            let widest = at.windows(2).map(|p| p[1] - p[0]).fold(0.0, f32::max);
            widest.max(length) / side.max(10.0)
        }
        _ => step_for(s, detail, period, length, MOST_CORNERS),
    };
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
    // A cube lit through its back stands on a floor of its own, and its
    // back wall has the way in for the light.
    let from_back = s.lit_from_back();
    let sunk = if s.fitting == Fitting::Light && !from_back {
        base_h - overlap
    } else {
        0.0
    };
    let (back_u, back_angle) = wall.back();
    let [notch_w, notch_h] = s.notch_mm;
    let body_notch = notch_h - sunk;
    let u_scale = wall.u_scale();
    let floor = if s.cube_floor_mm > 0.0 {
        s.cube_floor_mm
    } else {
        look.back_plane()
    };
    let way_in = match &wall {
        Wall::Panels { at, .. } if from_back && at.len() == 5 => {
            let (u0, u1) = (at[2], at[3]);
            let uc = (u0 + u1) * 0.5;
            Some(match s.fitting {
                // A doorway on the floor the light slides in through. Its
                // top is a low arch, so the wall over it builds up a little
                // each layer instead of spanning the gap at once.
                Fitting::Light => {
                    let w = (light_d + s.clearance_mm).min(u1 - u0 - 2.0 * fw);
                    let h = (light_h + s.clearance_mm).max(8.0);
                    let rise = (w * 0.35).min(length - floor - fw - h).max(0.0);
                    let h = h.min(length - floor - fw);
                    WayIn::Arch {
                        centre: [uc, floor + h * 0.5],
                        half: [w * 0.5, h * 0.5],
                        rise,
                    }
                }
                Fitting::Socket => WayIn::Hole {
                    centre: [uc, length * 0.5],
                    radius: s.socket_hole() * 0.5,
                },
                // The whole back open inside its frame.
                Fitting::Open => WayIn::Door {
                    centre: [uc, length * 0.5],
                    half: [
                        ((u1 - u0) * 0.5 - fw).max(1.0),
                        (length * 0.5 - fw).max(1.0),
                    ],
                },
            })
        }
        _ => None,
    };
    // A lid slides in along a groove round the top: the back stops at the
    // groove's floor.
    let slide = match &wall {
        Wall::Panels { pts, .. } if s.has_lid() && pts.len() == 4 => {
            let span = (pts[1][0] - pts[0][0]).min(pts[2][1] - pts[1][1]);
            Some(Slide::new(s, length, span))
        }
        _ => None,
    };
    let back_cut = |u: f32, v: f32| match (&slide, &wall) {
        (Some(sl), Wall::Panels { at, .. }) => {
            // Cut the back wall above the slot floor and offset the back-corner
            // cuts forward by `lid_fit_mm` so a full-width wedged lid slides in
            // freely with its outer faces flush with the box.
            let cut = s.lid_fit_mm.max(1e-4);
            (sl.floor - v).max(at[2] - cut - u).max(u - (at[3] + cut))
        }
        _ => f32::MAX,
    };
    // Vents where the wall meets the bed, or the floor, so the inside is
    // never a pocket closed all round while it prints. A doorway on the
    // floor or an open back lets resin in already, and a light's base has
    // a slot of its own under the wall.
    let angles = match (&way_in, s.fitting) {
        (Some(_), Fitting::Light | Fitting::Open) => Vec::new(),
        // Lit through the back with a socket there: two vents near the
        // back, at the floor.
        (Some(_), _) if s.vents => vec![back_angle - TAU / 16.0, back_angle + TAU / 16.0],
        (Some(_), _) => Vec::new(),
        _ => vent_angles(s, back_angle),
    };
    let wall_vents: Vec<f32> = if s.fitting == Fitting::Light && way_in.is_none() {
        Vec::new()
    } else {
        angles.iter().map(|&a| wall.u_toward(a)).collect()
    };
    let vent_v = if way_in.is_some() { floor } else { 0.0 };
    let first = &angles[..angles.len().min(1)];
    let region = |_: usize, u: f32, v: f32| {
        let band = (-v).max(v - length).max(-back_cut(u, v));
        if let Some(way) = &way_in {
            band.max(-way.distance([u, v]))
        } else if s.notch && body_notch > 0.5 {
            let cut = notch(u, v, back_u, period, u_scale, notch_w, body_notch, 0.0);
            band.max(-cut)
        } else {
            band
        }
    };
    let vents = |u: f32, v: f32| {
        wall_vents.iter().fold(f32::MIN, |d, &uc| {
            d.max(-notch(
                u,
                v,
                uc,
                period,
                u_scale,
                s.vent_size_mm[0],
                s.vent_size_mm[1],
                vent_v,
            ))
        })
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
    // Equal frame borders on all four sides of each panel picture, so a
    // square cube face holds a centered square picture with matching borders.
    let bar = match &wall {
        Wall::Panels { at, .. } if !s.panorama => {
            let shortest = at.windows(2).map(|p| p[1] - p[0]).fold(f32::MAX, f32::min);
            fw.min(shortest * 0.3)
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
                s.crop_of(0),
                Some(period),
                step,
                s.zoom,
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
                    s.crop_of(0),
                    Some(period),
                    step,
                    s.zoom,
                )],
                Vec::new(),
            )
        }
        Wall::Panels { at, .. } => {
            let canvases = (0..at.len() - 1)
                // Lit through its back, a cube's back is plain.
                .filter(|&j| !(way_in.is_some() && j == 2))
                .map(|j| {
                    Canvas::new(
                        &pics[j % pics.len()],
                        [at[j] + bar, at[j + 1] - bar, rows_lo, rows_hi],
                        1,
                        s.fit,
                        s.crop_of(j),
                        None,
                        step,
                        s.zoom,
                    )
                })
                .collect();
            (canvases, at.clone())
        }
    };
    let samples = sample_window(
        &grid,
        &look,
        region,
        vents,
        |_, u, v, _| {
            // Keep outer rims, corners, socket holes and the rear lid slot
            // flush at full outer dimensions on the bed while beveling all
            // four inner edges of every picture window at 45°.
            let v_inset = v.min(length - v);
            let inner_inset = if corners.is_empty() {
                v_inset
            } else {
                let u_dist = corners
                    .iter()
                    .map(|&c| {
                        let d = (u - c).rem_euclid(period);
                        d.min(period - d)
                    })
                    .fold(f32::MAX, f32::min);
                v_inset.min(u_dist + (fw - bar))
            };
            (fw, inner_inset)
        },
        |u, v| {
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
        },
    );
    let mut samples = samples;
    if way_in.is_some() && s.cube_back_mm > 0.0 {
        if let Wall::Panels { at, .. } = &wall {
            let (u0, u1) = (at[2], at[3]);
            let back_t = s.cube_back_mm;
            let nu = grid.nu();
            for (n, sample) in samples.iter_mut().enumerate() {
                let u = grid.u(n % nu);
                if u >= u0 && u <= u1 {
                    let front = if look.outside {
                        (look.back_plane() - back_t).max(0.0)
                    } else {
                        0.0
                    };
                    sample[1] = front;
                    sample[2] = front + back_t;
                }
            }
        }
    }
    let print = matches!(detail, Detail::Print);
    let mut parts = Vec::new();
    let mut boxes = Vec::new();
    let mut pieces = Vec::new();
    let [f0, b0] = look.frame_at(fw);
    let mid = wall.across((f0 + b0) * 0.5);
    let far = wall.outer_reach() + s.rim_mm + 2.0;
    if let Some(way) = &way_in {
        let (lo, hi) = wall.footprint();
        boxes.push(([lo[0], lo[1], 0.0], [hi[0], hi[1], floor]));
        if print {
            parts.push(parts::slab(lo, hi, 0.0, floor, |p| wall.section(p)));
        }
        let inside = [
            (hi[0] - lo[0]) - 2.0 * b0,
            (hi[1] - lo[1]) - 2.0 * b0,
            length - floor,
        ];
        match (s.fitting, way) {
            (Fitting::Socket, _) => {
                let [across, reach] = s.bulb_mm;
                if reach + 5.0 > inside[1] {
                    notes.push(format!(
                        "Bulb reaches {reach:.0} mm in, the cube is {:.0} mm deep inside · a deeper cube or a shorter bulb",
                        inside[1]
                    ));
                }
                if across + 4.0 > inside[0].min(inside[2]) {
                    notes.push(format!(
                        "Bulb {across:.0} mm across, the inside is {:.0} mm · a bigger cube or a smaller bulb",
                        inside[0].min(inside[2])
                    ));
                }
            }
            (Fitting::Light, WayIn::Arch { half, .. })
                if light_d + s.clearance_mm > half[0] * 2.0 + 0.01 =>
            {
                notes.push(
                    "Light wider than the back wall · pick a wider cube or a smaller light"
                        .to_string(),
                );
            }
            _ => {}
        }
    } else {
        match s.fitting {
            Fitting::Open => {}
            Fitting::Light => {
                let hole = (light_d + s.clearance_mm) * 0.5;
                if hole > wall.inner_reach(b0) {
                    notes.push(
                    "Light wider than the inside of the lamp · pick a wider lamp or a smaller light"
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
                    parts.push(slotted_slab(
                        [-reach, -reach],
                        [reach, reach],
                        -sunk,
                        overlap,
                        first,
                        s.vent_size_mm,
                        reach + 2.0,
                        |p| {
                            let outer = (wall.section(p) - s.rim_mm).min(outline::circle(
                                p,
                                [0.0, 0.0],
                                round,
                            ));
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
                    "Socket hole ({:.0} mm) as wide as the inside of the lamp · no ring to hold it",
                    hole * 2.0
                ));
                } else if print {
                    parts.push(slotted_slab(
                        [-far, -far],
                        [far, far],
                        0.0,
                        s.ring_thick_mm,
                        first,
                        SLOT_MM,
                        far + 2.0,
                        |p| socket_ring(p, s, back_angle, far).max(wall.section(p) + mid),
                    ));
                }
            }
        }
    }
    if print
        && let Some(sl) = &slide
        && let Wall::Panels { pts, .. } = &wall
    {
        // Mitred U-shaped rails along the inside of the left, front and right
        // walls, meeting cleanly at 45° front corners and ending on the 45°
        // back-corner mitres.
        parts.push(sl.rails(pts[0][0], pts[1][0], pts[0][1], pts[2][1] - s.lid_fit_mm));
        // The lid: slides in over the back wall with 45° wedge corners that
        // complete the cube's top rim, printed upside down so its widest back
        // edge sits on the bed with no overhangs.
        let plain = Picture::from_gray(2, 2, vec![0.0; 4])?;
        let mesh = lid_mesh(s, sl, lid_pic.unwrap_or(&plain), detail);
        pieces.push(("Lid", mesh));
    }
    // The sides that show a picture, for a preview of each.
    let panels = match &wall {
        Wall::Panels { at, .. } if !s.panorama => (0..at.len() - 1)
            .filter(|&j| !(way_in.is_some() && j == 2))
            .map(|j| [at[j], at[j + 1]])
            .collect(),
        _ => Vec::new(),
    };
    let place = Box::new(move |u, v, t| wall.place(u, v, t));
    Ok(Built {
        body: Body {
            grid,
            samples,
            place,
        },
        parts,
        pieces,
        panels,
        boxes,
        notes,
    })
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
    // Below the middle the shell leans out as it prints, most at the
    // opening.
    look.lean_out(-phi0);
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
    // Vents where the shell meets the bed, and a slot under the fitting,
    // as for lamps; a light's base has the slot alone.
    let angles = vent_angles(s, FRAC_PI_2);
    let shell_vents: Vec<f32> = if s.fitting == Fitting::Light {
        Vec::new()
    } else {
        angles
            .iter()
            .map(|&a| ((a - FRAC_PI_2) * r).rem_euclid(period))
            .collect()
    };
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
    let vents = |u: f32, v: f32| {
        shell_vents.iter().fold(f32::MIN, |d, &uc| {
            d.max(-notch(
                u,
                v,
                uc,
                period,
                rim_scale,
                s.vent_size_mm[0],
                s.vent_size_mm[1],
                v_open,
            ))
        })
    };
    let canvas = if s.whole_sphere {
        Canvas::new(
            pic,
            [0.0, period, -r * FRAC_PI_2, r * FRAC_PI_2],
            s.repeat,
            Fit::Stretch,
            [0.0, 0.0],
            Some(period),
            step,
            s.zoom,
        )
    } else {
        let top = if closed { v_top } else { v_top - fw };
        Canvas::new(
            pic,
            [0.0, period, v_open + fw, top],
            s.repeat,
            s.fit,
            s.crop_of(0),
            Some(period),
            step,
            s.zoom,
        )
    };
    let samples = sample_window(
        &grid,
        &look,
        region,
        vents,
        |_, _, _, edge| (fw, -edge),
        |u, v| {
            let (u, v) = if hangs {
                ((period * 0.5 - u).rem_euclid(period), -v)
            } else {
                (u, v)
            };
            canvas.gray(u, v)
        },
    );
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
            "Shell only {lean:.0}° from flat near the opening · prints poorly without supports · a wider opening helps"
        ));
    }
    if closed && !s.notch && !s.vents {
        notes.push(
            "Closed top makes a sealed hollow · suction on every layer, trapped resin · add a vent hole, a notch at the opening, or supports"
                .to_string(),
        );
    }
    let print = matches!(detail, Detail::Print);
    let mut parts = Vec::new();
    let mut boxes = Vec::new();
    // A ring under the opening's edge, so it stands flat on the bed.
    let [f0, b0] = look.frame_at(fw);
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
    // Each gap between a socket ring's spokes needs its own way out under
    // the edge; under a light's base it is off the bed, with none.
    let first = &angles[..angles.len().min(1)];
    let under_edge: &[f32] = if s.fitting == Fitting::Light {
        &[]
    } else {
        &angles
    };
    if print {
        parts.push(slotted_slab(
            [-r_out, -r_out],
            [r_out, r_out],
            z_out,
            z_in + 0.3,
            under_edge,
            SLOT_MM,
            reach + 2.0,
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
                    "Light wider than the globe's opening · widen the opening or pick a smaller light"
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
                parts.push(slotted_slab(
                    [-reach, -reach],
                    [reach, reach],
                    z_out - sunk,
                    z_out + overlap,
                    first,
                    s.vent_size_mm,
                    reach + 2.0,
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
                    "Socket hole ({:.0} mm) as wide as the opening · no ring to hold it",
                    hole * 2.0
                ));
            } else if print {
                parts.push(slotted_slab(
                    [-r_out, -r_out],
                    [r_out, r_out],
                    z_out,
                    z_out + s.ring_thick_mm,
                    first,
                    SLOT_MM,
                    r_out + 2.0,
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
        pieces: Vec::new(),
        panels: Vec::new(),
        boxes,
        notes,
    })
}
