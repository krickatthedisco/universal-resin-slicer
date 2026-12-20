//! Growing support trees from contact tips down to the plate.
//!
//! Each tip leaves the model along its surface normal (tilted no further
//! than the tip angle from straight down) and ends in a knee. From there the
//! knees are processed from the highest down. A knee may
//!
//! 1. join a trunk that already stands nearby,
//! 2. merge with a neighbouring knee or junction where their descent cones
//!    meet, making a new junction that is processed in turn,
//! 3. drop straight to the plate,
//! 4. step sideways to the nearest clear column when the model is below it,
//! 5. land on the model's own upper surface, or
//! 6. give up, when nothing above works (or the style allows only the plate).
//!
//! Every branch and trunk is checked against the model with the BVH, using
//! its radius plus the clearance, so supports go around the model instead of
//! through it. Branches never lean further from vertical than the branch angle,
//! which keeps every piece self-supporting as it prints.

use super::geom::section_ring;
use super::{SupportKind, SupportMode, SupportStyle, TipSize};
use crate::bvh::{Bvh, Hit};
use glam::{Vec2, Vec3};
use rayon::prelude::*;
use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};

#[derive(Clone, Copy, Debug)]
pub struct TipIn {
    pub id: u64,
    /// Contact point on the model.
    pub pos: Vec3,
    /// Outward surface normal there.
    pub normal: Vec3,
    pub size: TipSize,
    /// Holds an island: when no ordinary tip fits, a finer one, or a strut
    /// to the model below, is better than none.
    pub island: bool,
}

/// Summary of a routed pillar, used when routing manual supports against
/// automatic pillars without changing them.
#[derive(Clone, Copy, Debug)]
pub struct PillarInfo {
    pub x: f32,
    pub y: f32,
    pub top: f32,
    pub bottom: f32,
    pub r: f32,
    pub on_model: bool,
}

/// One manually placed tip with its chosen kind and optional pinned base.
#[derive(Clone, Copy, Debug)]
pub struct ManualTipIn {
    pub tip: TipIn,
    pub kind: SupportKind,
    pub base: Option<Vec3>,
}

#[derive(Clone, Copy, Debug)]
pub struct RouteParams {
    pub style: SupportStyle,
    /// Height the pillars stand on: the plate, or the top of a raft.
    pub bed_z: f32,
    pub platform_only: bool,
    pub braces: bool,
    pub brace_dist: f32,
    /// Brace lean from vertical.
    pub brace_angle: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Neck,
    Branch,
    Trunk,
    Brace,
}

#[derive(Clone, Copy, Debug)]
pub struct Seg {
    pub a: Vec3,
    pub ra: f32,
    pub b: Vec3,
    pub rb: f32,
    pub part: Part,
}

#[derive(Clone, Copy, Debug)]
pub struct Contact {
    pub support: u64,
    /// Point on the model surface.
    pub surface: Vec3,
    /// Unit direction from the surface out along the tip.
    pub dir: Vec3,
    pub r_contact: f32,
    /// Radius where the neck leaves the contact.
    pub r_neck: f32,
    /// How far the contact sinks into the model.
    pub depth: f32,
    /// Radius of the ball the contact ends in, or 0 for a cone.
    pub r_ball: f32,
}

#[derive(Clone, Copy, Debug)]
pub struct Foot {
    pub base: Vec3,
    pub r_base: f32,
    pub top: Vec3,
    pub r_top: f32,
    /// A trunk that lands on the model ends in a small contact, not a pad.
    pub on_model: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Forest {
    pub contacts: Vec<Contact>,
    pub segs: Vec<Seg>,
    /// Spheres that round off junctions and bends.
    pub joints: Vec<(Vec3, f32)>,
    pub feet: Vec<Foot>,
    /// Tips that could not reach the plate (or the model, when allowed).
    pub failed: Vec<u64>,
    /// Where trunks stand on the plate, for the raft.
    pub bed_points: Vec<(f32, f32)>,
    /// Tips whose support lands on the model instead of the plate.
    pub on_model: Vec<u64>,
    /// Where each routed tip's support lands (plate or model), by support id.
    pub bases: HashMap<u64, Vec3>,
}

impl Forest {
    pub fn append(&mut self, other: &Forest) {
        self.contacts.extend_from_slice(&other.contacts);
        self.segs.extend_from_slice(&other.segs);
        self.joints.extend_from_slice(&other.joints);
        self.feet.extend_from_slice(&other.feet);
        self.failed.extend_from_slice(&other.failed);
        self.bed_points.extend_from_slice(&other.bed_points);
        self.on_model.extend_from_slice(&other.on_model);
        for (&id, &base) in &other.bases {
            self.bases.insert(id, base);
        }
    }
}

/// Direction a tip leaves the surface: the outward normal, tilted toward
/// straight down until it is within `max_deg` of vertical.
pub fn tip_direction(normal: Vec3, max_deg: f32) -> Vec3 {
    let n = if normal.length_squared() > 1e-6 {
        normal.normalize()
    } else {
        -Vec3::Z
    };
    let max = max_deg.clamp(0.0, 80.0).to_radians();
    if -n.z >= max.cos() {
        return n;
    }
    let h = Vec2::new(n.x, n.y);
    if h.length() < 1e-5 {
        return -Vec3::Z;
    }
    let h = h.normalize() * max.sin();
    Vec3::new(h.x, h.y, -max.cos())
}

/// Radii and length of one tip.
#[derive(Clone, Copy, Debug)]
pub struct TipDims {
    pub r_contact: f32,
    pub r_top: f32,
    pub r_knee: f32,
    pub len: f32,
}

pub fn tip_dims(style: &SupportStyle, size: TipSize) -> TipDims {
    let f = size.factor();
    let r_contact = (style.contact_mm * 0.5 * f).max(0.04);
    let r_top = (style.tip_upper_mm * 0.5 * f).max(r_contact);
    let r_knee = (style.tip_lower_mm * 0.5 * f).max(r_top * 0.8);
    TipDims {
        r_contact,
        r_top,
        r_knee,
        len: style.tip_len_mm * (0.8 + 0.2 * f),
    }
}

#[derive(Clone, Copy, Debug)]
struct Neck {
    contact: Contact,
    knee: Vec3,
    r_top: f32,
    r_knee: f32,
    /// Runs straight to the plate: the tip is too low for a tree.
    stub: bool,
}

enum NeckResult {
    Ok(Neck),
    /// Direct model-to-model mini-support when an overhang sits closely above
    /// another upward-facing surface of the model.
    ModelBridge {
        contact: Contact,
        landing: Vec3,
        r_mid: f32,
    },
    /// On or under the plate: nothing to print.
    Skip,
    Blocked,
}

/// True when a neck from the contact `p` along `d` for `len` misses the
/// model. Near the contact only the thin tip has to fit, since it may sit in
/// a recess or beside a wall, so the test radius grows toward the knee.
fn neck_clear(bvh: &Bvh, p: Vec3, n: Vec3, d: Vec3, len: f32, dims: &TipDims) -> bool {
    let facing = d.dot(n).max(0.25);
    let knee_r = dims.r_knee * 0.85 + 0.1;
    let pieces = [
        (0.0, 0.4, dims.r_contact.max(dims.r_top * 0.6)),
        (0.4, 0.75, (dims.r_top + knee_r) * 0.5),
        (0.75, 1.0, knee_r),
    ];
    let mut first = len;
    for (f0, f1, r) in pieces {
        // A piece starts where it has left the surface by its own radius,
        // so the face the tip touches does not count against it.
        let t0 = (f0 * len).max((r + 0.05) / facing);
        let t1 = f1 * len;
        if t1 <= t0 {
            continue;
        }
        first = first.min(t0);
        if !bvh.segment_clear(p + d * t0, p + d * t1, r) {
            return false;
        }
    }
    // The stretch next to the contact that no piece covered must not cross
    // the model either.
    !bvh.ray_any(p + d * 0.02, d, (first - 0.02).max(0.0))
}

/// Ways a tip can leave the surface, best first: along its tilted normal,
/// straight down, then a fan of other leans.
fn neck_directions(n: Vec3, st: &SupportStyle) -> Vec<Vec3> {
    let pref = tip_direction(n, st.tip_tilt_deg);
    let mut fan = Vec::with_capacity(26);
    let tilt = st.tip_tilt_deg.clamp(10.0, 70.0);
    for lean in [tilt * 0.5, tilt, (tilt + 15.0).min(70.0)] {
        let (s, c) = lean.to_radians().sin_cos();
        for k in 0..8 {
            let az = k as f32 / 8.0 * std::f32::consts::TAU;
            fan.push(Vec3::new(s * az.cos(), s * az.sin(), -c));
        }
    }
    fan.sort_by(|a, b| b.dot(pref).total_cmp(&a.dot(pref)));
    let mut dirs = vec![pref, -Vec3::Z];
    dirs.extend(fan);
    dirs.retain(|d| d.dot(n) >= 0.2 && d.z <= -0.2);
    dirs
}

fn neck(tip: &TipIn, bvh: &Bvh, st: &SupportStyle, bed_z: f32, platform_only: bool) -> NeckResult {
    let usual = neck_with(tip, bvh, st, bed_z, platform_only, &[1.0, 0.65, 0.4], false);
    if !tip.island || !matches!(usual, NeckResult::Blocked) {
        return usual;
    }
    // An island has to be held, or the print starts a piece in mid-air.
    // Between strands of a lattice or the points of a fringe the usual tip
    // finds no room: a finer, shorter one may, and failing that a strut to
    // the model below, however short, holds it.
    let fine = TipIn {
        size: TipSize::Fine,
        ..*tip
    };
    neck_with(
        &fine,
        bvh,
        st,
        bed_z,
        platform_only,
        &[0.5, 0.3, 0.18],
        true,
    )
}

/// A tip's neck with knees at `scales` of the tip length. With `island`,
/// a strut to the model may be as short as the gap under the tip, and long
/// enough to reach the model however far below it lies.
fn neck_with(
    tip: &TipIn,
    bvh: &Bvh,
    st: &SupportStyle,
    bed_z: f32,
    platform_only: bool,
    scales: &[f32],
    island: bool,
) -> NeckResult {
    let dims = tip_dims(st, tip.size);
    let p = tip.pos;
    let avail = p.z - bed_z;
    if avail < 0.05 {
        return NeckResult::Skip;
    }
    let n = if tip.normal.length_squared() > 1e-6 {
        tip.normal.normalize()
    } else {
        -Vec3::Z
    };
    let contact = |d: Vec3| {
        let depth = seat_depth(bvh, p, d, st.contact_depth);
        Contact {
            support: tip.id,
            surface: p,
            dir: d,
            r_contact: dims.r_contact,
            r_neck: dims.r_top,
            depth,
            r_ball: if st.ball {
                fitted_ball(bvh, p, d, dims.r_top, dims.r_contact, depth)
            } else {
                0.0
            },
        }
    };
    let dirs = neck_directions(n, st);
    if avail > dims.len * 0.6 + 1.2 {
        // Room to maneuver around the knee: enough that a branch or trunk
        // can leave it without brushing the model.
        let want = dims.r_knee + st.clearance_mm * 0.75;
        let mut fallback: Option<(f32, Vec3, Vec3)> = None;
        for &d in &dirs {
            for &scale in scales {
                let len = dims.len * scale;
                let knee = p + d * len;
                if knee.z < bed_z + 1.0 || !neck_clear(bvh, p, n, d, len, &dims) {
                    continue;
                }
                let room = bvh
                    .closest_point(knee, want)
                    .map(|(dist, ..)| dist)
                    .unwrap_or(want);
                if room >= want * 0.999 {
                    if bvh.inside(knee) {
                        continue;
                    }
                    return NeckResult::Ok(Neck {
                        contact: contact(d),
                        knee,
                        r_top: dims.r_top,
                        r_knee: dims.r_knee,
                        stub: false,
                    });
                }
                if fallback.is_none_or(|(best, ..)| room > best) {
                    fallback = Some((room, d, knee));
                }
                // A shorter neck along the same line has even less room.
                break;
            }
        }
        if let Some((_, d, knee)) = fallback
            && !bvh.inside(knee)
        {
            return NeckResult::Ok(Neck {
                contact: contact(d),
                knee,
                r_top: dims.r_top,
                r_knee: dims.r_knee,
                stub: false,
            });
        }
    }
    // Too low for a tree, or nothing else fits: a stub to the plate.
    for &d in &dirs {
        let len = avail / -d.z;
        if len > dims.len + 3.0 && d != -Vec3::Z {
            // A long leaning stub would print as an unsupported overhang.
            continue;
        }
        if neck_clear(bvh, p, n, d, len, &dims) {
            return NeckResult::Ok(Neck {
                contact: contact(d),
                knee: p + d * len,
                r_top: dims.r_top,
                r_knee: dims.r_knee,
                stub: true,
            });
        }
    }
    // When on-model supports are allowed, bridge short gaps directly to an
    // upward-facing model surface below (e.g., upper jaw to lower jaw, fin to body).
    if !platform_only {
        let max_bridge = if island {
            avail.min(60.0)
        } else {
            (dims.len + 6.0).min(avail)
        };
        let r_mid = dims.r_top.max(dims.r_contact);
        let mut best: Option<(f32, Vec3, Vec3)> = None;
        for &d in dirs.iter().take(if island { dirs.len() } else { 12 }) {
            if -d.z < if island { 0.5 } else { 0.7 } {
                continue;
            }
            let min_bridge = if island {
                0.0
            } else if n.z <= -0.80 {
                1.8
            } else {
                3.0
            };
            let floor = if island { 0.05 } else { 0.25 };
            let strut = Strut {
                top: p,
                lean: d,
                r_foot: r_mid.max(dims.r_top),
                neck_max: st.tip_len_mm.min(1.6),
            };
            if let Some((t, landing)) = strut.landing(bvh, max_bridge, floor)
                && t >= min_bridge
                && !bvh.inside_wound(p + d * (t * 0.5 + 0.02))
            {
                // Shorter is better, and upright better than leaning.
                let score = t * (2.0 + d.z);
                if best.is_none_or(|(bs, _, _)| score < bs) {
                    best = Some((score, d, landing));
                }
            }
        }
        if let Some((_, d, landing)) = best {
            return NeckResult::ModelBridge {
                contact: contact(d),
                landing,
                r_mid,
            };
        }
    }
    NeckResult::Blocked
}

/// A strut from a tip at `top` down to the model, leaving it along `lean`:
/// it comes down to a knee just above its landing and stands on the
/// landing with an upright foot as wide as itself.
struct Strut {
    top: Vec3,
    lean: Vec3,
    r_foot: f32,
    /// The longest the neck at its top may be.
    neck_max: f32,
}

impl Strut {
    /// A gap shorter than this takes one short post instead of a neck and
    /// a branch.
    const SHORT: f32 = 0.8;

    /// How tall the foot stands on `landing`: tall enough that the low
    /// edge of the leaning piece above it stays over the foot, and at most
    /// half the drop.
    fn foot(&self, landing: Vec3) -> f32 {
        let lean_sin = (1.0 - self.lean.z * self.lean.z).max(0.0).sqrt();
        let drop = self.top.z - landing.z;
        (self.r_foot * lean_sin + 0.05).min(drop * 0.5).max(0.0)
    }

    /// Where the neck at the top ends and the branch down to the knee
    /// begins, on a strut that is not short.
    fn top_knee(&self, landing: Vec3) -> Vec3 {
        let span = (landing - self.top).length();
        self.top + self.lean * (span * 0.35).clamp(0.25, self.neck_max.max(0.25))
    }

    /// The lowest point of the leaning piece's end over `landing`, and how
    /// far below the landing it lies: none when the foot is tall enough,
    /// some on a short drop, where the foot is at most half the drop.
    fn lowest(&self, landing: Vec3) -> (Vec3, f32) {
        let knee = landing + Vec3::Z * self.foot(landing);
        let from = if (landing - self.top).length() < Self::SHORT {
            self.top
        } else {
            self.top_knee(landing)
        };
        let axis = (knee - from).normalize_or_zero();
        // The end's rim drops lowest on the side the piece comes from.
        let rim = (axis * axis.z - Vec3::Z).normalize_or_zero();
        let low = knee + rim * self.r_foot;
        (low, landing.z - low.z)
    }

    /// Where the strut lands, as a distance from just off the tip and a
    /// point: the first face it meets within `max_t` that looks up more
    /// than `floor`, with the model under it at least as thick as the low
    /// edge of the strut's end reaches below it. A thinner sheet, a crease
    /// or a sculpt's loose skin, is gone through to what lies under it: on
    /// the sheet that edge would hang under it, a piece of its own in
    /// mid-air. None when the strut meets a face that does not look up.
    fn landing(&self, bvh: &Bvh, max_t: f32, floor: f32) -> Option<(f32, Vec3)> {
        let from = self.top + self.lean * 0.04;
        let mut t0 = 0.0;
        for _ in 0..4 {
            let hit = bvh.raycast(from + self.lean * t0, self.lean, max_t - t0)?;
            let t = t0 + hit.t;
            if hit.normal.z <= floor {
                return None;
            }
            let (_, below) = self.lowest(hit.point);
            let thin = below > 0.0
                && bvh
                    .raycast(hit.point - Vec3::Z * 0.01, -Vec3::Z, below + 0.04)
                    .is_some();
            if !thin {
                return Some((t, hit.point));
            }
            // Through the sheet along the strut, out of its underside.
            let out = bvh.raycast(hit.point + self.lean * 0.01, self.lean, 0.6)?;
            t0 = t + 0.01 + out.t + 0.02;
            if t0 >= max_t {
                return None;
            }
        }
        None
    }
}

/// How wide a ball contact is: half again as wide as the neck that leaves
/// it, or as the contact if that is wider. The neck, where it comes out of
/// the ball, is then the narrowest place between the model and the support,
/// and it is outside the model: the support snaps off there and leaves the
/// ball's cap on the face, a nub to sand flush, instead of tearing a crater
/// out of the face as a cone that snaps at the face can.
///
/// A ball under a tip that leans, `dir` looking down, hangs its lowest point
/// off to one side of the neck by its radius times the sine of the lean.
/// Past the neck's own radius that point prints as a speck of its own in
/// mid-air, so a ball that hangs from a leaning tip is no wider than keeps
/// its lowest point over the neck. A ball under a foot rests on the model
/// and keeps its size.
pub fn ball_radius(r_neck: f32, r_contact: f32, dir: Vec3) -> f32 {
    let mut r = (r_neck * 1.5).max(r_contact);
    let lean = (1.0 - dir.z * dir.z).max(0.0).sqrt();
    if dir.z < 0.0 && lean > 1e-3 {
        r = r.min((r_neck * 0.85 / lean).max(r_neck));
    }
    r.max(0.08)
}

/// Where the middle of a ball contact `r` wide sits, on `surface` and
/// leaving the face along `dir`: sunk into the model only as deep as
/// `depth`, and never past seven tenths of its radius, so its widest ring
/// stays outside the face.
pub fn ball_middle(surface: Vec3, dir: Vec3, r: f32, depth: f32) -> Vec3 {
    surface + dir * (r - depth.min(r * 0.7))
}

/// The ball a contact at `surface` ends in, leaving the face along `dir`:
/// as wide as [`ball_radius`] has it, or narrower where the model comes
/// near in front of the face. A ball through a thin sheet there would
/// print the piece of it that comes out the far side of the sheet in
/// mid-air. A ball under a foot must also rest on the model: where the
/// face falls away under it, its lowest point would print as a speck in
/// mid-air. (A ball that hangs from a tip has its lowest point over the
/// neck.) Its widest ring may brush the face it holds, which only makes
/// the joint a little wider. 0, a cone, where not even a ball as wide as
/// the neck fits.
fn fitted_ball(
    bvh: &Bvh,
    surface: Vec3,
    dir: Vec3,
    r_neck: f32,
    r_contact: f32,
    depth: f32,
) -> f32 {
    let want = ball_radius(r_neck, r_contact, dir);
    let least = r_neck.max(0.08).min(want);
    let ahead = bvh
        .raycast(surface + dir * 0.01, dir, want * 2.0 + 0.2)
        .map_or(f32::MAX, |h| h.t + 0.01);
    let (u, v) = dir.any_orthonormal_pair();
    for k in 0..3 {
        let r = want + (least - want) * k as f32 / 2.0;
        let mid = ball_middle(surface, dir, r, depth);
        let out = (mid - surface).dot(dir);
        let gap = 0.03;
        if out + r + gap > ahead {
            continue;
        }
        // Under a foot, the model must lie right under the lowest point.
        if dir.z >= 0.0 && !bvh.inside(mid - Vec3::Z * (r + 0.03)) {
            continue;
        }
        // Under a hanging tip, a ring halfway round to the front catches a
        // sheet under the face that the line straight down from it misses.
        // Over a foot a sheet only fuses to the ball's top, which stands
        // on the rest of the ball.
        let ring = |i: usize| {
            let a = i as f32 / 8.0 * std::f32::consts::TAU;
            let (s, c) = std::f32::consts::FRAC_PI_4.sin_cos();
            mid + (dir * s + (u * a.cos() + v * a.sin()) * c) * r
        };
        if dir.z >= 0.0 || (0..8).all(|i| bvh.segment_clear(ring(i), ring(i + 1), 0.01)) {
            return r;
        }
    }
    0.0
}

/// How deep a contact may sink into the model at `surface`, along `-dir`:
/// `depth`, or less where the model is thinner than that, so the contact's
/// point stays inside instead of coming out the far side. Out there it
/// would print as a spike on a finished face, or hang under a thin fin as
/// a piece of its own.
fn seat_depth(bvh: &Bvh, surface: Vec3, dir: Vec3, depth: f32) -> f32 {
    match bvh.raycast(surface - dir * 0.01, -dir, depth + 0.05) {
        Some(hit) => (hit.t * 0.6).min(depth).max(0.02),
        None => depth,
    }
}

/// Pieces for a tip that needs no tree: a stub straight to the plate or a
/// strut to the model. False when the tip found no way down.
fn place_simple(
    forest: &mut Forest,
    tip: &TipIn,
    result: &NeckResult,
    st: &SupportStyle,
    bvh: &Bvh,
) -> bool {
    match result {
        NeckResult::Skip => {}
        NeckResult::Blocked => return false,
        NeckResult::ModelBridge {
            contact,
            landing,
            r_mid,
        } => {
            // The strut comes down along its lean to a knee just above the
            // landing and stands on it with an upright foot as wide as the
            // strut. A strut that met the model at its lean would leave the
            // low edge of its end in the air beside the landing; over the
            // foot, that edge always has the foot under it.
            let d = contact.dir;
            let r_foot = r_mid.max(contact.r_neck);
            let strut = Strut {
                top: contact.surface,
                lean: d,
                r_foot,
                neck_max: st.tip_len_mm.min(1.6),
            };
            let span = (landing - contact.surface).length();
            let foot = strut.foot(*landing);
            let knee = *landing + Vec3::Z * foot;
            if span < Strut::SHORT {
                // One short post runs from the tip straight to the knee, at
                // its own lean: the contact is set along the post, or the
                // rim of a contact set along the face would hang out under
                // the post's low side, a speck in mid-air.
                let along = (knee - contact.surface).normalize_or(d);
                let depth = seat_depth(bvh, contact.surface, along, st.contact_depth);
                forest.contacts.push(Contact {
                    dir: along,
                    depth,
                    r_ball: if st.ball {
                        fitted_ball(
                            bvh,
                            contact.surface,
                            along,
                            contact.r_neck,
                            contact.r_contact,
                            depth,
                        )
                    } else {
                        0.0
                    },
                    ..*contact
                });
            } else {
                forest.contacts.push(*contact);
            }
            let depth = seat_depth(bvh, *landing, Vec3::Z, contact.depth);
            forest.contacts.push(Contact {
                support: contact.support,
                surface: *landing,
                dir: Vec3::Z,
                r_contact: contact.r_contact,
                r_neck: contact.r_neck,
                depth,
                r_ball: if st.ball {
                    fitted_ball(
                        bvh,
                        *landing,
                        Vec3::Z,
                        contact.r_neck,
                        contact.r_contact,
                        depth,
                    )
                } else {
                    0.0
                },
            });
            if foot > 0.02 {
                forest.segs.push(Seg {
                    a: *landing,
                    ra: r_foot,
                    b: knee,
                    rb: r_foot,
                    part: Part::Neck,
                });
            }
            if span < Strut::SHORT {
                // A gap thinner than two necks: one short post fills it.
                forest.segs.push(Seg {
                    a: contact.surface,
                    ra: *r_mid,
                    b: knee,
                    rb: r_foot,
                    part: Part::Neck,
                });
            } else {
                let top_knee = strut.top_knee(*landing);
                if (top_knee - contact.surface).length() > 0.05 {
                    forest.segs.push(Seg {
                        a: contact.surface,
                        ra: contact.r_neck,
                        b: top_knee,
                        rb: *r_mid,
                        part: Part::Neck,
                    });
                }
                if (top_knee - knee).length() > 0.05 {
                    forest.segs.push(Seg {
                        a: top_knee,
                        ra: *r_mid,
                        b: knee,
                        rb: r_foot,
                        part: Part::Branch,
                    });
                    forest.joints.push((top_knee, *r_mid));
                }
            }
            // The knee is rounded off, by a ball no deeper than the foot is
            // tall, so it never reaches below the landing.
            let round = r_foot.min(foot);
            if round > 0.05 {
                forest.joints.push((knee, round));
            }
            forest.on_model.push(tip.id);
            forest.bases.insert(tip.id, *landing);
        }
        NeckResult::Ok(n) if n.stub => {
            forest.contacts.push(n.contact);
            forest.segs.push(Seg {
                a: n.contact.surface,
                ra: n.r_top,
                b: n.knee,
                rb: n.r_knee.max(n.r_top),
                part: Part::Neck,
            });
            forest.bed_points.push((n.knee.x, n.knee.y));
            forest.bases.insert(tip.id, n.knee);
        }
        NeckResult::Ok(_) => return false,
    }
    true
}

/// The way a foot leaves a face that looks up: the way a tip would leave
/// a face looking the opposite way, turned over.
fn up_tip_direction(normal: Vec3, max_deg: f32) -> Vec3 {
    -tip_direction(-normal, max_deg)
}

/// Which way the model looks around `p`, a point on a face that looks up:
/// across the plane through where four rays dropped around it meet the
/// model, or along `face`, that face's own normal, when one misses. One
/// face of a sculpt can lean well off the surface it is part of, and a
/// foot set along it would lean with it.
fn surface_up(bvh: &Bvh, p: Vec3, face: Vec3) -> Vec3 {
    const R: f32 = 0.4;
    let drop = |dx: f32, dy: f32| {
        let from = Vec3::new(p.x + dx, p.y + dy, p.z + R * 3.0);
        bvh.raycast(from, -Vec3::Z, R * 6.0)
            .filter(|h| h.normal.z > 0.0)
            .map(|h| h.point)
    };
    let (Some(e), Some(w), Some(n), Some(s)) =
        (drop(R, 0.0), drop(-R, 0.0), drop(0.0, R), drop(0.0, -R))
    else {
        return face;
    };
    let up = (e - w).cross(n - s);
    if up.z <= 1e-6 {
        return face;
    }
    up.normalize()
}

/// The tip a support `r` wide stands on where it rests on the model at
/// `landing`: a tip turned over, leaving the face along `d` for `len`, with
/// the contact, radii and depth a tip has.
fn foot_tip(bvh: &Bvh, st: &SupportStyle, landing: Vec3, d: Vec3, len: f32, r: f32) -> Neck {
    let dims = tip_dims(st, TipSize::default());
    let depth = seat_depth(bvh, landing, d, st.contact_depth);
    Neck {
        contact: Contact {
            support: 0,
            surface: landing,
            dir: d,
            r_contact: dims.r_contact,
            r_neck: dims.r_top,
            depth,
            r_ball: if st.ball {
                fitted_ball(bvh, landing, d, dims.r_top, dims.r_contact, depth)
            } else {
                0.0
            },
        },
        knee: landing + d * len,
        r_top: dims.r_top,
        r_knee: dims.r_knee.min(r),
        stub: false,
    }
}

/// The ways a foot may leave a face looking along `n`, best first: along
/// the normal tilted no further from upright than a tip may lean, then
/// straight up.
fn foot_directions(n: Vec3, st: &SupportStyle) -> Vec<Vec3> {
    let lean = up_tip_direction(n, st.tip_tilt_deg);
    if lean.z < 0.999 {
        vec![lean, Vec3::Z]
    } else {
        vec![Vec3::Z]
    }
}

/// How a trunk coming straight down from `a` stands on the model it meets
/// at `hit`: on a tip turned over, set where its knee comes out right under
/// `a`, so the trunk and the taper under it stand straight on the knee.
/// The tip and the height where the trunk ends, with every piece clear of
/// the model but the contact; None when nothing fits, leaning or upright.
fn stand_on_model(
    bvh: &Bvh,
    st: &SupportStyle,
    a: Vec3,
    floor: f32,
    hit: &Hit,
    r: f32,
) -> Option<(Neck, f32)> {
    let dims = tip_dims(st, TipSize::default());
    let n0 = surface_up(bvh, hit.point, hit.normal);
    let dirs = foot_directions(n0, st);
    for scale in [1.0, 0.65, 0.4] {
        let len = dims.len * scale;
        for &d in &dirs {
            let (landing, n) = if d.z >= 0.999 {
                (hit.point, n0)
            } else {
                // The knee is `len` along `d` from the landing, so the
                // landing lies that far back against the lean.
                let from = Vec3::new(a.x - d.x * len, a.y - d.y * len, a.z);
                let Some(h) = bvh.raycast(from, -Vec3::Z, a.z - floor) else {
                    continue;
                };
                if h.normal.z <= 0.25 {
                    continue;
                }
                let n = surface_up(bvh, h.point, h.normal);
                // The same face, or one that leans the same way.
                if up_tip_direction(n, st.tip_tilt_deg).dot(d) < 0.94 {
                    continue;
                }
                (h.point, n)
            };
            let knee = landing + d * len;
            if knee.z > a.z - 0.3 || bvh.inside(knee) || !neck_clear(bvh, landing, n, d, len, &dims)
            {
                continue;
            }
            if let Some(end) = trunk_end(bvh, st, knee, a.z, dims.r_knee.min(r), r) {
                return Some((foot_tip(bvh, st, landing, d, len, r), end));
            }
        }
    }
    None
}

/// The tip a branch leaning down from `a`, `r_branch` wide there, stands
/// on where it meets the model at `hit`: a tip turned over, as under a
/// trunk, with its knee where the branch reaches it within the branch
/// angle, and the branch clear of the model on its way there.
fn lean_onto_model(
    bvh: &Bvh,
    st: &SupportStyle,
    a: Vec3,
    r_branch: f32,
    hit: &Hit,
    lean_tan: f32,
    clearance: f32,
) -> Option<Neck> {
    let dims = tip_dims(st, TipSize::default());
    let n = surface_up(bvh, hit.point, hit.normal);
    let dirs = foot_directions(n, st);
    for scale in [1.0, 0.65, 0.4] {
        let len = (dims.len * scale).min(hit.t * 0.45);
        for &d in &dirs {
            let knee = hit.point + d * len;
            let reach = Vec2::new(knee.x - a.x, knee.y - a.y).length();
            if knee.z > a.z - 0.3 || reach > (a.z - knee.z) * lean_tan + 1e-3 {
                continue;
            }
            if !bvh.inside(knee)
                && neck_clear(bvh, hit.point, n, d, len, &dims)
                && path_clear(bvh, a, knee, r_branch * 0.85, clearance * 0.3)
            {
                return Some(foot_tip(bvh, st, hit.point, d, len, r_branch));
            }
        }
    }
    None
}

/// The height where a trunk coming down to `top` ends over a foot's knee.
/// A taper stands on the knee, `r_knee` wide there, and widens to the
/// trunk's `r` no faster than two out for three up, so each layer of it
/// stands on the one below. The trunk ends as low as keeps the taper and
/// the trunk clear of the model, corners and all: beside a bump or in a
/// crease it ends higher, on a longer taper that stays thin where the
/// model is near. None when no height below `top` does.
fn trunk_end(
    bvh: &Bvh,
    st: &SupportStyle,
    knee: Vec3,
    top: f32,
    r_knee: f32,
    r: f32,
) -> Option<f32> {
    let (_, corner) = section_ring(st.section, 10);
    let at = |z: f32| Vec3::new(knee.x, knee.y, z);
    let lowest = knee.z + ((r - r_knee).max(0.0) * 1.5).max(0.3);
    if lowest > top {
        return None;
    }
    let highest = (lowest + 6.0).min(top);
    // As drawn: a tall trunk is up to a fifth thicker.
    let drawn = |end: f32| r * (1.0 + ((top - end - 40.0) / 200.0).clamp(0.0, 0.20));
    for gap in [st.clearance_mm, st.clearance_mm * 0.4] {
        // The trunk above the highest end is there whatever the end.
        if top - highest > 1e-3 && !path_clear(bvh, at(top), at(highest), drawn(lowest), gap) {
            continue;
        }
        let mut end = lowest;
        loop {
            let w = drawn(end);
            let span = end - knee.z;
            // The taper in four pieces, each as wide as its upper end, and
            // allowed nearer the model at the knee than up at the trunk.
            let taper = (0..4).all(|k| {
                let (f0, f1) = (k as f32 / 4.0, (k + 1) as f32 / 4.0);
                let reach =
                    (r_knee + (w - r_knee) * f1) * corner + 0.05 + (gap - 0.05).max(0.0) * f1;
                bvh.segment_clear(at(knee.z + span * f0), at(knee.z + span * f1), reach)
            });
            if taper
                && (highest - end < 1e-3
                    || bvh.segment_clear(at(end), at(highest), w * corner + gap))
            {
                return Some(end);
            }
            if end >= highest - 1e-3 {
                break;
            }
            end = (end + 0.4).min(highest);
        }
    }
    None
}

/// Clearance test for a branch or trunk leaving a node. A knee may hug the
/// surface it supports closer than the full clearance, so the first stretch
/// only has to clear the radius; the rest keeps the full gap.
fn path_clear(bvh: &Bvh, a: Vec3, b: Vec3, r: f32, clearance: f32) -> bool {
    let len = (b - a).length();
    if len < 1e-5 {
        return true;
    }
    let d = (b - a) / len;
    let ease = (r + clearance * 2.0).min(len * 0.5);
    bvh.segment_clear(a, a + d * ease, r * 0.9 + 0.04)
        && bvh.segment_clear(a + d * ease, b, r + clearance)
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Fate {
    Pending,
    Into(u32),
    Pillar,
    Failed,
}

struct Node {
    pos: Vec3,
    r: f32,
    weight: u32,
    fate: Fate,
    /// Tip index, for knees.
    tip: Option<u32>,
    /// The branch this node grew toward its parent, as an index into the
    /// owned pieces, so it can be withdrawn if the parent fails.
    branch: Option<usize>,
    /// Pillar index when `fate == Fate::Pillar`.
    pillar: Option<u32>,
    /// Child node indices that merged into this node.
    children: Vec<u32>,
    /// Routed on its own after a merge it was part of failed.
    solo: bool,
}

struct Pillar {
    x: f32,
    y: f32,
    top: f32,
    bottom: f32,
    weight: u32,
    on_model: bool,
    /// On the model, the tip it stands on: a tip turned over, its knee
    /// right under the trunk, or where a leaning branch comes down to it.
    foot: Option<Neck>,
    /// Radius chosen when it was planted; grows as branches join.
    r: f32,
}

struct Grid {
    cell: f32,
    map: HashMap<(i32, i32), Vec<u32>>,
}

impl Grid {
    fn new(cell: f32) -> Self {
        Self {
            cell: cell.max(0.5),
            map: HashMap::new(),
        }
    }
    fn key(&self, x: f32, y: f32) -> (i32, i32) {
        (
            (x / self.cell).floor() as i32,
            (y / self.cell).floor() as i32,
        )
    }
    fn insert(&mut self, id: u32, x: f32, y: f32) {
        let k = self.key(x, y);
        self.map.entry(k).or_default().push(id);
    }
    fn near(&self, x: f32, y: f32, r: f32, out: &mut Vec<u32>) {
        out.clear();
        let (cx, cy) = self.key(x, y);
        let reach = (r / self.cell).ceil() as i32;
        for dx in -reach..=reach {
            for dy in -reach..=reach {
                if let Some(list) = self.map.get(&(cx + dx, cy + dy)) {
                    out.extend_from_slice(list);
                }
            }
        }
    }
}

#[derive(PartialEq)]
struct Key(f32, u32);
impl Eq for Key {}
impl PartialOrd for Key {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Key {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0
            .total_cmp(&other.0)
            .then_with(|| other.1.cmp(&self.1))
    }
}

/// Where two descending nodes can meet, leaning no more than `k`
/// (horizontal per vertical) from either.
fn junction(a: Vec3, b: Vec3, k: f32) -> Vec3 {
    let d = Vec2::new(b.x - a.x, b.y - a.y).length();
    let (hi, lo) = if a.z >= b.z { (a, b) } else { (b, a) };
    if d < 1e-5 || (hi.z - lo.z) * k >= d {
        return lo;
    }
    let zj = (a.z + b.z - d / k) * 0.5;
    let t = ((a.z - zj) * k / d).clamp(0.0, 1.0);
    let xy = Vec2::new(a.x, a.y).lerp(Vec2::new(b.x, b.y), t);
    Vec3::new(xy.x, xy.y, zj)
}

/// Trunk radius for a node carrying `weight` tips.
fn weight_radius(trunk_r: f32, weight: u32) -> f32 {
    trunk_r * (0.85 + 0.12 * (weight.max(1) as f32).sqrt()).min(1.25)
}

pub fn route(tips: &[TipIn], bvh: &Bvh, p: &RouteParams) -> Forest {
    route_with_pillars(tips, bvh, p).0
}

pub fn route_with_pillars(tips: &[TipIn], bvh: &Bvh, p: &RouteParams) -> (Forest, Vec<PillarInfo>) {
    let st = p.style.sanitized();
    let mut forest = Forest::default();
    if tips.is_empty() {
        return (forest, Vec::new());
    }
    let floor = p.bed_z;
    let k = st.branch_deg.to_radians().tan().clamp(0.2, 2.5);
    let clearance = st.clearance_mm;
    let trunk_r = st.trunk_mm * 0.5;
    let foot_h = st.foot_mm;
    let reach = st.cluster_mm;
    let max_w = st.max_tips_per_trunk.max(1);
    let tree = st.mode == SupportMode::Tree;

    let necks: Vec<NeckResult> = tips
        .par_iter()
        .map(|t| neck(t, bvh, &st, floor, p.platform_only))
        .collect();

    let mut nodes: Vec<Node> = Vec::with_capacity(tips.len() * 2);
    // Pieces owned by a node: drawn only if that node reaches the ground.
    let mut owned: Vec<(u32, Seg)> = Vec::new();
    let mut owned_joints: Vec<(u32, Vec3, f32)> = Vec::new();
    let mut owned_contacts: Vec<(u32, Contact)> = Vec::new();
    for (i, result) in necks.iter().enumerate() {
        match result {
            NeckResult::Ok(n) => {
                let id = nodes.len() as u32;
                nodes.push(Node {
                    pos: n.knee,
                    r: n.r_knee,
                    weight: 1,
                    fate: Fate::Pending,
                    tip: Some(i as u32),
                    branch: None,
                    pillar: None,
                    children: Vec::new(),
                    solo: false,
                });
                owned_contacts.push((id, n.contact));
                owned.push((
                    id,
                    Seg {
                        a: n.contact.surface,
                        ra: n.r_top,
                        b: n.knee,
                        rb: n.r_knee,
                        part: Part::Neck,
                    },
                ));
                owned_joints.push((id, n.knee, n.r_knee));
            }
            other => {
                if !place_simple(&mut forest, &tips[i], other, &st, bvh) {
                    forest.failed.push(tips[i].id);
                }
            }
        }
    }

    let mut dropped: Vec<bool> = Vec::new();
    let mut heap: BinaryHeap<Key> = nodes
        .iter()
        .enumerate()
        .map(|(i, n)| Key(n.pos.z, i as u32))
        .collect();
    let mut node_grid = Grid::new(reach);
    for (i, n) in nodes.iter().enumerate() {
        node_grid.insert(i as u32, n.pos.x, n.pos.y);
    }
    let mut pillars: Vec<Pillar> = Vec::new();
    let mut pillar_grid = Grid::new(reach);
    let mut near = Vec::new();
    let center = bvh
        .bounds()
        .map(|(lo, hi)| (lo + hi) * 0.5)
        .unwrap_or(Vec3::ZERO);
    let min_junction = floor + foot_h + 0.8;

    while let Some(Key(_, id)) = heap.pop() {
        let ia = id as usize;
        if nodes[ia].fate != Fate::Pending {
            continue;
        }
        let a = nodes[ia].pos;
        let ra = nodes[ia].r;
        let wa = nodes[ia].weight;

        if tree && !nodes[ia].solo {
            // (score, kind, target, junction)
            let mut options: Vec<(f32, bool, u32, Vec3)> = Vec::new();
            pillar_grid.near(a.x, a.y, reach, &mut near);
            for &q in &near {
                let pq = &pillars[q as usize];
                if pq.on_model || pq.weight + wa > max_w {
                    continue;
                }
                let dh = Vec2::new(pq.x - a.x, pq.y - a.y).length();
                if dh > reach {
                    continue;
                }
                let zj = a.z - dh / k;
                if zj > pq.top + 1e-3 || zj < pq.bottom + foot_h + 1.0 {
                    continue;
                }
                let j = Vec3::new(pq.x, pq.y, zj);
                options.push(((j - a).length(), true, q, j));
            }
            node_grid.near(a.x, a.y, reach, &mut near);
            for &b in &near {
                if b == id {
                    continue;
                }
                let nb = &nodes[b as usize];
                if nb.fate != Fate::Pending || nb.pos.z > a.z + 1e-4 || nb.weight + wa > max_w {
                    continue;
                }
                let dh = Vec2::new(nb.pos.x - a.x, nb.pos.y - a.y).length();
                if dh > reach {
                    continue;
                }
                let j = junction(a, nb.pos, k);
                if j.z < min_junction {
                    continue;
                }
                let score = (a - j).length() + (nb.pos - j).length();
                if score > reach * 1.8 {
                    continue;
                }
                options.push((score, false, b, j));
            }
            options.sort_by(|x, y| x.0.total_cmp(&y.0));
            let mut done = false;
            for &(_, to_pillar, target, j) in options.iter().take(6) {
                if to_pillar {
                    let rq = weight_radius(trunk_r, pillars[target as usize].weight + wa);
                    if !path_clear(bvh, a, j, ra.max(rq * 0.8), clearance) {
                        continue;
                    }
                    let pq = &mut pillars[target as usize];
                    pq.weight += wa;
                    pq.r = pq.r.max(rq);
                    nodes[ia].branch = Some(owned.len());
                    owned.push((
                        id,
                        Seg {
                            a,
                            ra,
                            b: j,
                            rb: (ra * 1.1).min(pq.r),
                            part: Part::Branch,
                        },
                    ));
                    owned_joints.push((id, j, (ra * 1.1).min(pq.r)));
                    // A joined pillar always stands, so this node is grounded.
                    nodes[ia].fate = Fate::Pillar;
                    nodes[ia].pillar = Some(target);
                    done = true;
                    break;
                }
                let ib = target as usize;
                let b = nodes[ib].pos;
                let rb = nodes[ib].r;
                let w = wa + nodes[ib].weight;
                let rj = weight_radius(trunk_r, w).max(ra).max(rb);
                let at_b = (j - b).length_squared() < 1e-8;
                if !path_clear(bvh, a, j, ra.max(rj * 0.8), clearance) {
                    continue;
                }
                if !at_b && !path_clear(bvh, b, j, rb.max(rj * 0.8), clearance) {
                    continue;
                }
                if at_b {
                    // `a` reaches straight into `b`, which carries on down.
                    nodes[ia].branch = Some(owned.len());
                    owned.push((
                        id,
                        Seg {
                            a,
                            ra,
                            b,
                            rb: rj,
                            part: Part::Branch,
                        },
                    ));
                    nodes[ia].fate = Fate::Into(target);
                    nodes[ib].children.push(id);
                    nodes[ib].weight = w;
                    nodes[ib].r = rj;
                    owned_joints.push((target, b, rj));
                } else {
                    let jid = nodes.len() as u32;
                    nodes.push(Node {
                        pos: j,
                        r: rj,
                        weight: w,
                        fate: Fate::Pending,
                        tip: None,
                        branch: None,
                        pillar: None,
                        children: vec![id, target],
                        solo: false,
                    });
                    nodes[ia].branch = Some(owned.len());
                    owned.push((
                        id,
                        Seg {
                            a,
                            ra,
                            b: j,
                            rb: rj,
                            part: Part::Branch,
                        },
                    ));
                    nodes[ib].branch = Some(owned.len());
                    owned.push((
                        target,
                        Seg {
                            a: b,
                            ra: rb,
                            b: j,
                            rb: rj,
                            part: Part::Branch,
                        },
                    ));
                    owned_joints.push((jid, j, rj));
                    nodes[ia].fate = Fate::Into(jid);
                    nodes[ib].fate = Fate::Into(jid);
                    node_grid.insert(jid, j.x, j.y);
                    heap.push(Key(j.z, jid));
                }
                done = true;
                break;
            }
            if done {
                continue;
            }
        }

        // Straight down, then a step aside to the nearest clear column. If
        // neither fits with the full clearance, try again with a smaller gap
        // before resting on the model: a pillar close to the model is easier
        // to clean up than a mark on a finished surface.
        let rt = weight_radius(trunk_r, wa).max(ra);
        let outward = {
            let v = Vec2::new(a.x - center.x, a.y - center.y);
            if v.length() > 1e-4 {
                v.normalize()
            } else {
                Vec2::X
            }
        };
        let mut landed = false;
        let ground = Vec3::new(a.x, a.y, floor);
        if !bvh.ray_any(a, -Vec3::Z, a.z - floor + 0.01) {
            for gap in [clearance, clearance * 0.4] {
                if path_clear(bvh, a, ground, rt, gap) {
                    let q = pillars.len() as u32;
                    pillars.push(Pillar {
                        x: a.x,
                        y: a.y,
                        top: a.z,
                        bottom: floor,
                        weight: wa,
                        on_model: false,
                        foot: None,
                        r: rt,
                    });
                    pillar_grid.insert(q, a.x, a.y);
                    owned_joints.push((id, a, rt));
                    nodes[ia].fate = Fate::Pillar;
                    nodes[ia].pillar = Some(q);
                    landed = true;
                    break;
                }
            }
        }
        if !landed
            && let Some(s) = side_step(
                bvh,
                a,
                ra,
                rt,
                clearance,
                clearance * 0.4,
                outward,
                k,
                floor,
                foot_h,
                reach,
            )
        {
            nodes[ia].branch = Some(owned.len());
            owned.push((
                id,
                Seg {
                    a,
                    ra,
                    b: s,
                    rb: rt,
                    part: Part::Branch,
                },
            ));
            owned_joints.push((id, s, rt));
            let q = pillars.len() as u32;
            pillars.push(Pillar {
                x: s.x,
                y: s.y,
                top: s.z,
                bottom: floor,
                weight: wa,
                on_model: false,
                foot: None,
                r: rt,
            });
            pillar_grid.insert(q, s.x, s.y);
            nodes[ia].fate = Fate::Pillar;
            nodes[ia].pillar = Some(q);
            landed = true;
        }
        if landed {
            continue;
        }

        // Rest on the model below (straight down first, then angled within branch_deg).
        if !p.platform_only {
            let r_model = weight_radius(trunk_r, wa).max(ra).min(trunk_r * 1.2);
            if let Some(hit) = bvh.raycast(a, -Vec3::Z, a.z - floor)
                && hit.t >= 0.8
                && hit.normal.z > 0.25
                && let Some((foot, end)) = stand_on_model(bvh, &st, a, floor, &hit, r_model)
            {
                let q = pillars.len() as u32;
                pillars.push(Pillar {
                    x: a.x,
                    y: a.y,
                    top: a.z,
                    bottom: end,
                    weight: wa,
                    on_model: true,
                    foot: Some(foot),
                    r: r_model,
                });
                pillar_grid.insert(q, a.x, a.y);
                owned_joints.push((id, a, r_model.max(ra)));
                nodes[ia].fate = Fate::Pillar;
                nodes[ia].pillar = Some(q);
                continue;
            }
            // Try leaning rays within the branch angle to land on a sloped
            // surface. The branch comes down to the knee of a tip turned
            // over, standing on the landing as a straight trunk's does, and
            // meets it there with a tip's small knee ball.
            let max_lean = st.branch_deg.clamp(15.0, 45.0);
            let lean_tan = max_lean.to_radians().tan();
            let r_branch = r_model.max(ra);
            let mut best_angled: Option<(f32, Neck)> = None;
            for lean in [15.0f32, 28.0, max_lean - 6.0] {
                let lean = lean.min(max_lean);
                let (s, c) = lean.to_radians().sin_cos();
                for az_i in 0..8 {
                    let az = az_i as f32 / 8.0 * std::f32::consts::TAU;
                    let dir = Vec3::new(s * az.cos(), s * az.sin(), -c);
                    let max_t = ((a.z - floor) / c).min(45.0);
                    let Some(hit) = bvh.raycast(a, dir, max_t) else {
                        continue;
                    };
                    if hit.t < 1.2
                        || hit.normal.z <= 0.25
                        || best_angled.is_some_and(|(bt, _)| hit.t >= bt)
                    {
                        continue;
                    }
                    if let Some(foot) =
                        lean_onto_model(bvh, &st, a, r_branch, &hit, lean_tan, clearance)
                    {
                        best_angled = Some((hit.t, foot));
                    }
                }
                if best_angled.is_some() {
                    break;
                }
            }
            if let Some((_, foot)) = best_angled {
                let knee = foot.knee;
                nodes[ia].branch = Some(owned.len());
                owned.push((
                    id,
                    Seg {
                        a,
                        ra: r_branch,
                        b: knee,
                        rb: foot.r_knee,
                        part: Part::Branch,
                    },
                ));
                owned_joints.push((id, a, r_branch));
                let q = pillars.len() as u32;
                pillars.push(Pillar {
                    x: knee.x,
                    y: knee.y,
                    top: knee.z,
                    bottom: knee.z,
                    weight: wa,
                    on_model: true,
                    foot: Some(foot),
                    r: foot.r_knee,
                });
                pillar_grid.insert(q, knee.x, knee.y);
                nodes[ia].fate = Fate::Pillar;
                nodes[ia].pillar = Some(q);
                continue;
            }
        }
        nodes[ia].fate = Fate::Failed;
        // Branches that merged into this node get another try on their own.
        let kids = std::mem::take(&mut nodes[ia].children);
        for c_u32 in kids {
            let c = c_u32 as usize;
            if nodes[c].fate != Fate::Into(id) {
                continue;
            }
            if let Some(b) = nodes[c].branch.take() {
                if dropped.len() <= b {
                    dropped.resize(b + 1, false);
                }
                dropped[b] = true;
            }
            nodes[c].fate = Fate::Pending;
            nodes[c].solo = true;
            heap.push(Key(nodes[c].pos.z, c_u32));
        }
    }

    // Which nodes reached the ground, following merges downward.
    let mut grounded = vec![None::<bool>; nodes.len()];
    fn resolve(i: usize, nodes: &[Node], memo: &mut [Option<bool>]) -> bool {
        let mut chain = Vec::new();
        let mut cur = i;
        let result = loop {
            if let Some(v) = memo[cur] {
                break v;
            }
            match nodes[cur].fate {
                Fate::Pillar => break true,
                Fate::Into(j) => {
                    chain.push(cur);
                    cur = j as usize;
                }
                Fate::Pending | Fate::Failed => break false,
            }
        };
        memo[cur] = Some(result);
        for c in chain {
            memo[c] = Some(result);
        }
        result
    }
    for i in 0..nodes.len() {
        resolve(i, &nodes, &mut grounded);
    }
    let ok = |i: u32| grounded[i as usize].unwrap_or(false);
    for (i, n) in nodes.iter().enumerate() {
        if let Some(t) = n.tip
            && !ok(i as u32)
        {
            forest.failed.push(tips[t as usize].id);
        }
    }
    for (owner, c) in owned_contacts {
        if ok(owner) {
            forest.contacts.push(c);
        }
    }
    dropped.resize(owned.len(), false);
    for (i, (owner, s)) in owned.into_iter().enumerate() {
        if ok(owner) && !dropped[i] {
            forest.segs.push(s);
        }
    }
    for (owner, at, r) in owned_joints {
        if ok(owner) {
            forest.joints.push((at, r));
        }
    }

    // Trunks and feet. Tall trunks get thicker.
    let pad_r = if st.foot_diam_mm > 0.05 {
        st.foot_diam_mm * 0.5
    } else {
        trunk_r * 2.1
    };
    let mut on_model_tips = std::mem::take(&mut forest.on_model);
    for pq in &pillars {
        let h = pq.top - pq.bottom;
        let r = pq.r * (1.0 + ((h - 40.0) / 200.0).clamp(0.0, 0.20));
        if pq.on_model {
            let cone_top = Vec3::new(pq.x, pq.y, pq.bottom);
            if h > 0.05 {
                forest.segs.push(Seg {
                    a: cone_top,
                    ra: r,
                    b: Vec3::new(pq.x, pq.y, pq.top),
                    rb: r,
                    part: Part::Trunk,
                });
            }
            // The foot is a tip turned over: the same contact and neck,
            // leaving the landing as a tip leaves the face it holds. A taper
            // stands straight on the knee and widens to the trunk, so neck,
            // taper and trunk meet face to face, with no ball between them
            // to hang out over the thinner piece below. A neck that leans
            // meets the taper with the small ball a tip's knee has, and so
            // does a branch that comes down leaning onto the knee.
            let Some(foot) = pq.foot else {
                continue;
            };
            forest.contacts.push(foot.contact);
            forest.segs.push(Seg {
                a: foot.contact.surface,
                ra: foot.r_top,
                b: foot.knee,
                rb: foot.r_knee,
                part: Part::Neck,
            });
            let tapered = (cone_top - foot.knee).length() > 0.05;
            if tapered {
                forest.segs.push(Seg {
                    a: foot.knee,
                    ra: foot.r_knee,
                    b: cone_top,
                    rb: r,
                    part: Part::Branch,
                });
            }
            if !tapered || foot.contact.dir.z < 0.999 {
                forest.joints.push((foot.knee, foot.r_knee));
            }
            continue;
        }
        let fh = foot_h.min(h * 0.45).max(0.0);
        let foot_top = Vec3::new(pq.x, pq.y, pq.bottom + fh);
        if pq.top - foot_top.z > 0.05 {
            forest.segs.push(Seg {
                a: foot_top,
                ra: r,
                b: Vec3::new(pq.x, pq.y, pq.top),
                rb: r,
                part: Part::Trunk,
            });
        }
        if fh > 0.05 {
            forest.feet.push(Foot {
                base: Vec3::new(pq.x, pq.y, pq.bottom),
                r_base: pad_r.max(r * 1.6),
                top: foot_top,
                r_top: r,
                on_model: false,
            });
        }
        forest.bed_points.push((pq.x, pq.y));
    }
    // Record each grounded tip's base and which tips ended on the model.
    for n in nodes.iter() {
        let Some(t) = n.tip else { continue };
        let mut cur = n;
        let mut guard = 0;
        while let Fate::Into(j) = cur.fate {
            cur = &nodes[j as usize];
            guard += 1;
            if guard > 10_000 {
                break;
            }
        }
        if cur.fate == Fate::Pillar
            && let Some(pid) = cur.pillar
        {
            let pq = &pillars[pid as usize];
            forest
                .bases
                .insert(tips[t as usize].id, Vec3::new(pq.x, pq.y, pq.bottom));
            if pq.on_model {
                on_model_tips.push(tips[t as usize].id);
            }
        }
    }
    forest.on_model = on_model_tips;

    // A tip that found no way down, even one whose neck fitted but whose
    // knee was boxed in, gets a strut where supports may stand on the model.
    // An island tip gets the strut of last resort: a fine tip straight to
    // the plate or to the model below it, however short. Any other tip gets
    // its usual strut to the model below, which is what a gap too low for a
    // trunk to stand in, such as a jaw over a jaw, takes.
    if !p.platform_only && !forest.failed.is_empty() {
        let failed = std::mem::take(&mut forest.failed);
        for id in failed {
            let held = tips.iter().find(|t| t.id == id).is_some_and(|tip| {
                if tip.island {
                    let fine = TipIn {
                        size: TipSize::Fine,
                        ..*tip
                    };
                    let strut = neck_with(&fine, bvh, &st, floor, false, &[], true);
                    place_simple(&mut forest, tip, &strut, &st, bvh)
                } else {
                    // Only a strut to the model: a thin stub all the way to
                    // the plate is for an island, and for nothing else.
                    let strut = neck_with(tip, bvh, &st, floor, false, &[], false);
                    matches!(strut, NeckResult::ModelBridge { .. })
                        && place_simple(&mut forest, tip, &strut, &st, bvh)
                }
            });
            if !held {
                forest.failed.push(id);
            }
        }
    }

    let pillar_info: Vec<PillarInfo> = pillars
        .iter()
        .map(|pq| {
            let h = pq.top - pq.bottom;
            let r = pq.r * (1.0 + ((h - 40.0) / 200.0).clamp(0.0, 0.20));
            PillarInfo {
                x: pq.x,
                y: pq.y,
                top: pq.top,
                bottom: pq.bottom,
                r,
                on_model: pq.on_model,
            }
        })
        .collect();

    if p.braces {
        brace(&pillars, bvh, &st, p, &mut forest);
    }
    (forest, pillar_info)
}

/// Route one manually placed support against `auto_pillars` without modifying
/// any automatic pillar.
pub fn route_manual_one(
    input: &ManualTipIn,
    auto_pillars: &[PillarInfo],
    bvh: &Bvh,
    p: &RouteParams,
) -> Forest {
    let st = p.style.sanitized();
    let tip = input.tip;
    let floor = p.bed_z;
    let k = st.branch_deg.to_radians().tan().clamp(0.2, 2.5);
    let clearance = st.clearance_mm;
    let trunk_r = st.trunk_mm * 0.5;
    let foot_h = st.foot_mm;
    let reach = st.cluster_mm;
    let pad_r = if st.foot_diam_mm > 0.05 {
        st.foot_diam_mm * 0.5
    } else {
        trunk_r * 2.1
    };
    let kind = match input.kind {
        SupportKind::Auto => {
            if st.mode == SupportMode::Tree {
                SupportKind::Tree
            } else {
                SupportKind::Straight
            }
        }
        other => other,
    };

    // Pinned base: route directly from the tip's knee to the pinned point.
    if let Some(base_pt) = input.base {
        let mut forest = Forest::default();
        let res = neck(&tip, bvh, &st, floor, p.platform_only);
        match res {
            NeckResult::Ok(n) if !n.stub => {
                let on_bed = base_pt.z <= floor + 0.15;
                if on_bed {
                    let h = (n.knee.z - floor).max(0.0);
                    let r =
                        weight_radius(trunk_r, 1) * (1.0 + ((h - 40.0) / 200.0).clamp(0.0, 0.20));
                    let fh = foot_h.min(h * 0.45).max(0.0);
                    let foot_top = Vec3::new(base_pt.x, base_pt.y, floor + fh);
                    let ground = Vec3::new(base_pt.x, base_pt.y, floor);
                    let r_seg = n.r_knee.max(r * 0.8);
                    let clear = n.knee.z > foot_top.z + 0.05
                        && path_clear(bvh, n.knee, foot_top, r_seg, clearance)
                        && (fh <= 0.05
                            || bvh.segment_clear(foot_top, ground, r + clearance * 0.25));
                    if clear {
                        forest.contacts.push(n.contact);
                        forest.segs.push(Seg {
                            a: n.contact.surface,
                            ra: n.r_top,
                            b: n.knee,
                            rb: n.r_knee,
                            part: Part::Neck,
                        });
                        forest.joints.push((n.knee, n.r_knee));
                        forest.segs.push(Seg {
                            a: n.knee,
                            ra: r_seg,
                            b: foot_top,
                            rb: r,
                            part: if kind == SupportKind::Brace {
                                Part::Brace
                            } else {
                                Part::Trunk
                            },
                        });
                        if fh > 0.05 {
                            forest.feet.push(Foot {
                                base: ground,
                                r_base: pad_r.max(r * 1.6),
                                top: foot_top,
                                r_top: r,
                                on_model: false,
                            });
                        }
                        forest.bed_points.push((base_pt.x, base_pt.y));
                        forest.bases.insert(tip.id, ground);
                        // If standing tall and vertical, tie into a nearby auto pillar if clear.
                        if p.braces
                            && h > st.lone_pillar_mm
                            && Vec2::new(base_pt.x - n.knee.x, base_pt.y - n.knee.y).length() < 0.5
                        {
                            let self_post = Post {
                                x: base_pt.x,
                                y: base_pt.y,
                                bottom: floor,
                                top: n.knee.z,
                                on_model: false,
                                r,
                            };
                            tie_manual_post_to_auto(
                                &self_post,
                                auto_pillars,
                                bvh,
                                &st,
                                p,
                                &mut forest,
                            );
                        }
                        return forest;
                    }
                    forest.failed.push(tip.id);
                    return forest;
                } else if !p.platform_only
                    && n.knee.z > base_pt.z + 0.1
                    && path_clear(bvh, n.knee, base_pt, n.r_knee, clearance)
                {
                    forest.contacts.push(n.contact);
                    forest.segs.push(Seg {
                        a: n.contact.surface,
                        ra: n.r_top,
                        b: n.knee,
                        rb: n.r_knee,
                        part: Part::Neck,
                    });
                    forest.joints.push((n.knee, n.r_knee));
                    forest.segs.push(Seg {
                        a: n.knee,
                        ra: n.r_knee,
                        b: base_pt,
                        rb: n.r_knee,
                        part: if kind == SupportKind::Brace {
                            Part::Brace
                        } else {
                            Part::Branch
                        },
                    });
                    forest.joints.push((base_pt, n.r_knee));
                    forest.on_model.push(tip.id);
                    forest.bases.insert(tip.id, base_pt);
                    return forest;
                } else {
                    forest.failed.push(tip.id);
                    return forest;
                }
            }
            other => {
                if !place_simple(&mut forest, &tip, &other, &st, bvh) {
                    forest.failed.push(tip.id);
                }
                return forest;
            }
        }
    }

    // Mini: short strut straight down onto the model below (within 15 mm).
    if kind == SupportKind::Mini {
        let mut forest = Forest::default();
        let strut = neck_with(&tip, bvh, &st, floor, false, &[], false);
        if let NeckResult::ModelBridge { landing, .. } = strut
            && (landing - tip.pos).length() <= 15.0
            && place_simple(&mut forest, &tip, &strut, &st, bvh)
        {
            return forest;
        }
        if let NeckResult::Ok(n) = neck(&tip, bvh, &st, floor, false)
            && !n.stub
        {
            let r_model = weight_radius(trunk_r, 1).max(n.r_knee).min(trunk_r * 1.2);
            if let Some(hit) = bvh.raycast(n.knee, -Vec3::Z, (n.knee.z - floor).min(15.0))
                && hit.t >= 0.8
                && hit.normal.z > 0.25
                && let Some((foot, end)) = stand_on_model(bvh, &st, n.knee, floor, &hit, r_model)
            {
                forest.contacts.push(n.contact);
                forest.segs.push(Seg {
                    a: n.contact.surface,
                    ra: n.r_top,
                    b: n.knee,
                    rb: n.r_knee,
                    part: Part::Neck,
                });
                forest.joints.push((n.knee, r_model.max(n.r_knee)));
                let cone_top = Vec3::new(n.knee.x, n.knee.y, end);
                if n.knee.z - end > 0.05 {
                    forest.segs.push(Seg {
                        a: cone_top,
                        ra: r_model,
                        b: n.knee,
                        rb: r_model,
                        part: Part::Trunk,
                    });
                }
                forest.contacts.push(foot.contact);
                forest.segs.push(Seg {
                    a: foot.contact.surface,
                    ra: foot.r_top,
                    b: foot.knee,
                    rb: foot.r_knee,
                    part: Part::Neck,
                });
                if (cone_top - foot.knee).length() > 0.05 {
                    forest.segs.push(Seg {
                        a: foot.knee,
                        ra: foot.r_knee,
                        b: cone_top,
                        rb: r_model,
                        part: Part::Branch,
                    });
                }
                if (cone_top - foot.knee).length() <= 0.05 || foot.contact.dir.z < 0.999 {
                    forest.joints.push((foot.knee, foot.r_knee));
                }
                forest.on_model.push(tip.id);
                forest
                    .bases
                    .insert(tip.id, Vec3::new(n.knee.x, n.knee.y, end));
                return forest;
            }
        }
        // No model surface below within 15 mm: fall through to a standalone drop.
    }

    // Brace: diagonal strut from the tip's knee to the nearest clear auto pillar.
    if kind == SupportKind::Brace
        && !auto_pillars.is_empty()
        && let NeckResult::Ok(n) = neck(&tip, bvh, &st, floor, p.platform_only)
        && !n.stub
    {
        let r_brace = (st.brace_mm * 0.5).max(n.r_knee * 0.85);
        let lean = p.brace_angle.clamp(20.0, 70.0).to_radians().tan();
        let max_len = p.brace_dist.clamp(1.0, 40.0) * 1.6;
        let mut best: Option<(f32, Vec3, Vec3)> = None;
        for pq in auto_pillars {
            if pq.on_model {
                continue;
            }
            let dh = Vec2::new(pq.x - n.knee.x, pq.y - n.knee.y).length();
            if dh < 0.5 || dh > max_len {
                continue;
            }
            let zj = (n.knee.z - dh / lean).min(pq.top - 0.2);
            if zj < pq.bottom + foot_h + 0.5 || zj >= n.knee.z - 0.2 {
                continue;
            }
            let j = Vec3::new(pq.x, pq.y, zj);
            let seg_len = n.knee.distance(j);
            let slope = dh.atan2(n.knee.z - zj).to_degrees();
            if seg_len > max_len || !(20.0..=70.0).contains(&slope) {
                continue;
            }
            if best.is_some_and(|(d, _, _)| seg_len >= d) {
                continue;
            }
            if path_clear(bvh, n.knee, j, r_brace, clearance) {
                best = Some((seg_len, j, Vec3::new(pq.x, pq.y, pq.bottom)));
            }
        }
        if let Some((_, j, base)) = best {
            let mut forest = Forest::default();
            forest.contacts.push(n.contact);
            forest.segs.push(Seg {
                a: n.contact.surface,
                ra: n.r_top,
                b: n.knee,
                rb: n.r_knee,
                part: Part::Neck,
            });
            forest.joints.push((n.knee, n.r_knee));
            forest.segs.push(Seg {
                a: n.knee,
                ra: r_brace,
                b: j,
                rb: r_brace,
                part: Part::Brace,
            });
            forest.joints.push((j, r_brace));
            forest.bases.insert(tip.id, base);
            return forest;
        }
    }

    // Tree: branch into the nearest clear automatic pillar (read-only).
    if kind == SupportKind::Tree
        && !auto_pillars.is_empty()
        && let NeckResult::Ok(n) = neck(&tip, bvh, &st, floor, p.platform_only)
        && !n.stub
    {
        let mut options: Vec<(f32, Vec3, f32, Vec3)> = Vec::new();
        for pq in auto_pillars {
            if pq.on_model {
                continue;
            }
            let dh = Vec2::new(pq.x - n.knee.x, pq.y - n.knee.y).length();
            if dh > reach {
                continue;
            }
            let zj = n.knee.z - dh / k;
            if zj > pq.top + 1e-3 || zj < pq.bottom + foot_h + 1.0 {
                continue;
            }
            let j = Vec3::new(pq.x, pq.y, zj);
            options.push((
                (j - n.knee).length(),
                j,
                pq.r,
                Vec3::new(pq.x, pq.y, pq.bottom),
            ));
        }
        options.sort_by(|a, b| a.0.total_cmp(&b.0));
        for (_, j, pr, base) in options.into_iter().take(6) {
            let rb = n.r_knee.max(pr * 0.8);
            if !path_clear(bvh, n.knee, j, rb, clearance) {
                continue;
            }
            let mut forest = Forest::default();
            forest.contacts.push(n.contact);
            forest.segs.push(Seg {
                a: n.contact.surface,
                ra: n.r_top,
                b: n.knee,
                rb: n.r_knee,
                part: Part::Neck,
            });
            forest.joints.push((n.knee, n.r_knee));
            forest.segs.push(Seg {
                a: n.knee,
                ra: n.r_knee,
                b: j,
                rb,
                part: Part::Branch,
            });
            forest.joints.push((j, rb));
            forest.bases.insert(tip.id, base);
            return forest;
        }
    }

    // Standalone drop (Straight, or Tree/Mini/Brace fallback): route this single
    // tip cleanly without touching auto_pillars.
    let mut single_params = *p;
    single_params.style.mode = SupportMode::Pillars;
    single_params.braces = false;
    let (mut forest, single_pillars) = route_with_pillars(&[tip], bvh, &single_params);
    if p.braces {
        let mut needs_group = Vec::new();
        for sp in &single_pillars {
            let h = sp.top - sp.bottom;
            if sp.on_model || h <= st.lone_pillar_mm {
                continue;
            }
            let post = Post {
                x: sp.x,
                y: sp.y,
                bottom: sp.bottom,
                top: sp.top,
                on_model: false,
                r: sp.r,
            };
            if !tie_manual_post_to_auto(&post, auto_pillars, bvh, &st, p, &mut forest) {
                needs_group.push(Pillar {
                    x: sp.x,
                    y: sp.y,
                    top: sp.top,
                    bottom: sp.bottom,
                    weight: 1,
                    on_model: false,
                    foot: None,
                    r: sp.r,
                });
            }
        }
        if !needs_group.is_empty() {
            brace(&needs_group, bvh, &st, p, &mut forest);
        }
    }
    forest
}

/// Route a group of Auto-kind manual tips as one small forest (using the
/// model's normal tree or pillars router, with braces and tall-pillar
/// grouping) against `auto_pillars` without modifying any automatic pillar.
pub fn route_manual_group(
    tips: &[TipIn],
    auto_pillars: &[PillarInfo],
    bvh: &Bvh,
    p: &RouteParams,
) -> Forest {
    if tips.is_empty() {
        return Forest::default();
    }
    let st = p.style.sanitized();
    let mut group_params = *p;
    group_params.braces = false;
    let (mut forest, group_pillars) = route_with_pillars(tips, bvh, &group_params);
    if p.braces && !group_pillars.is_empty() {
        let own_posts: Vec<Post> = group_pillars
            .iter()
            .map(|q| Post {
                x: q.x,
                y: q.y,
                bottom: q.bottom,
                top: q.top,
                on_model: q.on_model,
                r: q.r,
            })
            .collect();
        let anchor_posts: Vec<Post> = auto_pillars
            .iter()
            .map(|q| Post {
                x: q.x,
                y: q.y,
                bottom: q.bottom,
                top: q.top,
                on_model: q.on_model,
                r: q.r,
            })
            .collect();
        brace_posts(own_posts, &anchor_posts, bvh, &st, p, &mut forest);
    }
    forest
}

/// Tie a tall manual post into the nearest clear automatic pillar without
/// modifying any automatic pillar.
fn tie_manual_post_to_auto(
    post: &Post,
    auto_pillars: &[PillarInfo],
    bvh: &Bvh,
    st: &SupportStyle,
    p: &RouteParams,
    forest: &mut Forest,
) -> bool {
    let r = st.brace_mm * 0.5;
    let lean = p.brace_angle.clamp(20.0, 70.0).to_radians().tan();
    let max_len = p.brace_dist.clamp(1.0, 40.0) * 1.45;
    let min_top = post.bottom + st.foot_mm + 1.0;
    let mut best: Option<(f32, Seg)> = None;
    for pq in auto_pillars {
        if pq.on_model {
            continue;
        }
        let target = Post {
            x: pq.x,
            y: pq.y,
            bottom: pq.bottom,
            top: pq.top,
            on_model: false,
            r: pq.r,
        };
        let d = post.at().distance(target.at());
        if best.is_some_and(|(bd, _)| d >= bd) {
            continue;
        }
        if let Some((_, seg)) = tie_in_strut(post, &target, bvh, r, lean, max_len, min_top) {
            best = Some((d, seg));
        }
    }
    if let Some((_, seg)) = best {
        forest.segs.push(seg);
        forest.joints.push((seg.a, r));
        forest.joints.push((seg.b, r));
        return true;
    }
    false
}

/// The nearest point beside `a`, reachable by a branch that leans no more
/// than the branch angle, from which a trunk drops clear to the plate.
/// Directions away from the model's middle are tried first.
#[allow(clippy::too_many_arguments)]
fn side_step(
    bvh: &Bvh,
    a: Vec3,
    ra: f32,
    rt: f32,
    gap_full: f32,
    gap_tight: f32,
    outward: Vec2,
    k: f32,
    floor: f32,
    foot_h: f32,
    reach: f32,
) -> Option<Vec3> {
    let mut dirs = [Vec2::ZERO; 8];
    for (i, slot) in dirs.iter_mut().enumerate() {
        let t = i as f32 / 8.0 * std::f32::consts::TAU;
        *slot = Vec2::new(t.cos(), t.sin());
    }
    dirs.sort_by(|x, y| y.dot(outward).total_cmp(&x.dot(outward)));
    let max_step = reach.max(8.0) * 1.5;
    let mut tight_fallback: Option<Vec3> = None;
    for &dist in &[1.2f32, 2.4, 4.0, 6.0, 8.5, 11.5] {
        if dist > max_step {
            break;
        }
        let zs = a.z - dist / k;
        if zs < floor + foot_h + 0.5 {
            break;
        }
        for dir in &dirs {
            let s = Vec3::new(a.x + dir.x * dist, a.y + dir.y * dist, zs);
            if bvh.ray_any(s, -Vec3::Z, s.z - floor + 0.01) {
                continue;
            }
            let ground = Vec3::new(s.x, s.y, floor);
            if bvh.segment_clear(s, ground, rt + gap_full)
                && path_clear(bvh, a, s, ra.max(rt * 0.8), gap_full)
            {
                return Some(s);
            }
            if tight_fallback.is_none()
                && bvh.segment_clear(s, ground, rt + gap_tight)
                && path_clear(bvh, a, s, ra.max(rt * 0.8), gap_tight)
            {
                tight_fallback = Some(s);
            }
        }
    }
    tight_fallback
}

/// A post the braces tie together: a pillar the router planted, or one
/// added here so that a tall pillar does not stand alone.
#[derive(Clone, Copy)]
struct Post {
    x: f32,
    y: f32,
    bottom: f32,
    top: f32,
    on_model: bool,
    r: f32,
}

impl Post {
    fn at(&self) -> Vec2 {
        Vec2::new(self.x, self.y)
    }

    fn height(&self) -> f32 {
        self.top - self.bottom
    }
}

/// Diagonal braces between neighbouring pillars, and groups for the tall
/// ones. A thin pillar taller than the style's `lone_pillar_mm` sways under
/// the peel and snaps, so each one is tied into a group of at least
/// `pillar_group` posts that brace each other as a triangular tower. Where
/// no other pillar stands near enough, posts of its own are added beside
/// it: they stand on the plate, clear of the model, and carry nothing but
/// the braces.
fn brace(pillars: &[Pillar], bvh: &Bvh, st: &SupportStyle, p: &RouteParams, forest: &mut Forest) {
    let posts: Vec<Post> = pillars
        .iter()
        .map(|q| Post {
            x: q.x,
            y: q.y,
            bottom: q.bottom,
            top: q.top,
            on_model: q.on_model,
            r: q.r,
        })
        .collect();
    brace_posts(posts, &[], bvh, st, p, forest);
}

fn post_start_z(q: &Post, st: &SupportStyle) -> f32 {
    if q.on_model {
        q.bottom + 0.8
    } else {
        q.bottom + st.foot_mm + 1.0
    }
}

/// True when at least one X-brace rung between `a` and `b` fits their shared
/// vertical span and clears the model.
fn pair_has_clear_rung(
    a: &Post,
    b: &Post,
    bvh: &Bvh,
    st: &SupportStyle,
    r: f32,
    lean: f32,
) -> bool {
    let d = a.at().distance(b.at());
    if d < 0.5 {
        return false;
    }
    let rise = d / lean;
    let mut z = post_start_z(a, st).max(post_start_z(b, st));
    let top = a.top.min(b.top) - 1.2;
    let mut from_a = true;
    let mut rungs = 0;
    while z + rise <= top && rungs < 400 {
        let (p0, p1) = if from_a {
            (Vec3::new(a.x, a.y, z), Vec3::new(b.x, b.y, z + rise))
        } else {
            (Vec3::new(b.x, b.y, z), Vec3::new(a.x, a.y, z + rise))
        };
        if bvh.segment_clear(p0, p1, r + 0.3) {
            return true;
        }
        z += rise;
        from_a = !from_a;
        rungs += 1;
    }
    false
}

/// Brace `own_posts` against each other and against read-only `anchors`.
/// Never creates anchor-to-anchor pairs or modifies anchors.
fn brace_posts(
    mut posts: Vec<Post>,
    anchors: &[Post],
    bvh: &Bvh,
    st: &SupportStyle,
    p: &RouteParams,
    forest: &mut Forest,
) {
    let own_count = posts.len();
    posts.extend_from_slice(anchors);
    let max_d = p.brace_dist.clamp(1.0, 40.0);
    let r = st.brace_mm * 0.5;
    let lean = p.brace_angle.clamp(20.0, 70.0).to_radians().tan();
    let min_h = 4.0f32.min(st.lone_pillar_mm);
    let tall: Vec<usize> = (0..posts.len())
        .filter(|&i| posts[i].height() > min_h)
        .collect();
    let mut grid = Grid::new(max_d);
    for &i in &tall {
        grid.insert(i as u32, posts[i].x, posts[i].y);
    }
    let mut pairs = std::collections::BTreeSet::new();
    let mut near = Vec::new();
    for &i in &tall {
        if i >= own_count {
            continue;
        }
        grid.near(posts[i].x, posts[i].y, max_d, &mut near);
        let mut best: Vec<(f32, usize)> = near
            .iter()
            .map(|&j| j as usize)
            .filter(|&j| j != i)
            .map(|j| (posts[j].at().distance(posts[i].at()), j))
            .filter(|(d, _)| *d > 0.5 && *d <= max_d)
            .collect();
        best.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut picked = 0usize;
        for &(_, j) in &best {
            let key = (i.min(j), i.max(j));
            if pairs.contains(&key) || pair_has_clear_rung(&posts[i], &posts[j], bvh, st, r, lean) {
                pairs.insert(key);
                picked += 1;
                if picked >= 2 {
                    break;
                }
            }
        }
    }
    group_tall_posts(&mut posts, own_count, &mut pairs, bvh, st, p, forest);
    let pairs_vec: Vec<(usize, usize)> = pairs.into_iter().collect();
    let brace_segs: Vec<Seg> = pairs_vec
        .par_iter()
        .flat_map_iter(|&(i, j)| {
            let (a, b) = (&posts[i], &posts[j]);
            let d = a.at().distance(b.at());
            let rise = d / lean;
            let mut z = post_start_z(a, st).max(post_start_z(b, st));
            let top = a.top.min(b.top) - 1.2;
            let mut from_a = true;
            let mut rungs = 0;
            let mut local = Vec::new();
            while z + rise <= top && rungs < 400 {
                let (p0, p1) = if from_a {
                    (Vec3::new(a.x, a.y, z), Vec3::new(b.x, b.y, z + rise))
                } else {
                    (Vec3::new(b.x, b.y, z), Vec3::new(a.x, a.y, z + rise))
                };
                if bvh.segment_clear(p0, p1, r + 0.3) {
                    local.push(Seg {
                        a: p0,
                        ra: r,
                        b: p1,
                        rb: r,
                        part: Part::Brace,
                    });
                }
                z += rise;
                from_a = !from_a;
                rungs += 1;
            }
            local
        })
        .collect();
    forest.segs.extend(brace_segs);
}

/// A diagonal brace tying the top of `from` up into `to`, clear of the model.
/// Returns the trimmed top height of `from` and the brace segment.
fn tie_in_strut(
    from: &Post,
    to: &Post,
    bvh: &Bvh,
    r: f32,
    lean: f32,
    max_len: f32,
    min_top: f32,
) -> Option<(f32, Seg)> {
    let d = from.at().distance(to.at());
    if d < 0.5 || d > max_len {
        return None;
    }
    let rise = d / lean;
    let to_min = if to.on_model {
        to.bottom + 0.8
    } else {
        to.bottom + 0.5
    };
    let z_join = (from.top + rise).min(to.top - 0.35);
    let from_top = z_join - rise;
    if from_top < min_top || z_join < to_min || z_join <= from_top + 0.1 {
        return None;
    }
    let p0 = Vec3::new(from.x, from.y, from_top);
    let p1 = Vec3::new(to.x, to.y, z_join);
    if p0.distance(p1) > max_len {
        return None;
    }
    if !bvh.segment_clear(p0, p1, r + 0.3) {
        return None;
    }
    Some((
        from_top,
        Seg {
            a: p0,
            ra: r,
            b: p1,
            rb: r,
            part: Part::Brace,
        },
    ))
}

/// Ties every pillar taller than the style's `lone_pillar_mm` into a group
/// of `pillar_group` posts: its braced neighbours, and new posts beside it
/// where too few stand near. Each new post ends where its top brace joins
/// the host pillar. New posts go into `posts`, with their braces in `pairs`,
/// their columns, crown braces and feet in `forest`.
#[allow(clippy::too_many_arguments)]
fn group_tall_posts(
    posts: &mut Vec<Post>,
    own_count: usize,
    pairs: &mut std::collections::BTreeSet<(usize, usize)>,
    bvh: &Bvh,
    st: &SupportStyle,
    p: &RouteParams,
    forest: &mut Forest,
) {
    let want = st.pillar_group as usize;
    if want < 2 {
        return;
    }
    let lone = st.lone_pillar_mm;
    let max_d = p.brace_dist.clamp(1.0, 40.0);
    let clearance = st.clearance_mm;
    let r_post = (st.trunk_mm * 0.5).max(0.2);
    let r_brace = st.brace_mm * 0.5;
    let lean = p.brace_angle.clamp(20.0, 70.0).to_radians().tan();
    let max_len = max_d * 1.45;
    let pad_r = if st.foot_diam_mm > 0.05 {
        st.foot_diam_mm * 0.5
    } else {
        r_post * 2.1
    };
    let floor = p.bed_z;
    let mut order: Vec<usize> = (0..own_count)
        .filter(|&i| posts[i].height() > lone)
        .collect();
    // The tallest first, as their towers are the widest.
    order.sort_by(|&a, &b| posts[b].height().total_cmp(&posts[a].height()));
    for i in order {
        let partners = |posts: &Vec<Post>, pairs: &std::collections::BTreeSet<(usize, usize)>| {
            pairs
                .iter()
                .filter_map(|&(a, b)| {
                    if a == i {
                        Some(b)
                    } else if b == i {
                        Some(a)
                    } else {
                        None
                    }
                })
                .filter(|&j| posts[j].height() > lone.min(posts[i].height()) * 0.5)
                .collect::<Vec<usize>>()
        };
        let mine = partners(posts, pairs);
        // Already in a triangle of braced posts, and in a group big enough?
        let in_triangle = mine.iter().any(|&a| {
            mine.iter()
                .any(|&b| a != b && pairs.contains(&(a.min(b), a.max(b))))
        });
        if mine.len() + 1 >= want && (want < 3 || in_triangle) {
            continue;
        }
        let pi = posts[i];
        let h = pi.height();
        if pi.on_model {
            // On-model pillars never spawn new posts on the model; link them
            // to farther clear existing pillars or add crown tie-ins.
            let mut near_posts: Vec<(f32, usize)> = (0..posts.len())
                .filter(|&j| j != i && !pairs.contains(&(i.min(j), i.max(j))))
                .map(|j| (posts[j].at().distance(pi.at()), j))
                .filter(|&(d, _)| d >= 0.5 && d <= max_d * 1.25)
                .collect();
            near_posts.sort_by(|a, b| a.0.total_cmp(&b.0));
            for (_, j) in near_posts {
                let pj = posts[j];
                if pair_has_clear_rung(&pi, &pj, bvh, st, r_brace, lean) {
                    pairs.insert((i.min(j), i.max(j)));
                } else {
                    let strut =
                        tie_in_strut(&pi, &pj, bvh, r_brace, lean, max_len, post_start_z(&pi, st))
                            .or_else(|| {
                                tie_in_strut(
                                    &pj,
                                    &pi,
                                    bvh,
                                    r_brace,
                                    lean,
                                    max_len,
                                    post_start_z(&pj, st),
                                )
                            });
                    if let Some((_, seg)) = strut {
                        pairs.insert((i.min(j), i.max(j)));
                        forest.segs.push(seg);
                        forest.joints.push((seg.a, r_brace));
                        forest.joints.push((seg.b, r_brace));
                    }
                }
                if partners(posts, pairs).len() + 1 >= want {
                    break;
                }
            }
            if partners(posts, pairs).is_empty() {
                let r_wide = (pi.r * 1.35).min(st.trunk_mm * 0.9);
                for seg in &mut forest.segs {
                    if seg.part == Part::Trunk
                        && (seg.a.x - pi.x).abs() < 1e-3
                        && (seg.a.y - pi.y).abs() < 1e-3
                        && (seg.b.x - pi.x).abs() < 1e-3
                        && (seg.b.y - pi.y).abs() < 1e-3
                        && bvh.segment_clear(seg.a, seg.b, r_wide + clearance * 0.5)
                    {
                        seg.ra = seg.ra.max(r_wide);
                        seg.rb = seg.rb.max(r_wide);
                    }
                }
            }
            continue;
        }
        let min_top = floor + st.foot_mm + 1.0;
        // A wider tower for a taller pillar, within the brace reach.
        let side = (h / 8.0).clamp(3.0, max_d.max(3.0));
        // Where a new post may stand: on the plate, its column clear of the
        // model, apart from the other posts.
        let fits = |posts: &Vec<Post>, at: Vec2, top: f32| -> bool {
            if posts
                .iter()
                .any(|q| q.at().distance(at) < q.r + r_post + 0.6)
            {
                return false;
            }
            let base = Vec3::new(at.x, at.y, floor);
            let head = Vec3::new(at.x, at.y, top);
            !bvh.ray_any(head, -Vec3::Z, top - floor + 0.01)
                && bvh.segment_clear(base, head, r_post + clearance)
        };
        // A candidate post whose column clears the model and whose top ties
        // into the host pillar with a clear brace.
        let post_for = |posts: &Vec<Post>, at: Vec2| -> Option<(Post, Seg)> {
            let mut top = pi.top - 1.0;
            let lowest = (floor + h * 0.55).max(min_top);
            while top >= lowest {
                let candidate = Post {
                    x: at.x,
                    y: at.y,
                    bottom: floor,
                    top,
                    on_model: false,
                    r: r_post,
                };
                if let Some((trimmed, crown)) =
                    tie_in_strut(&candidate, &pi, bvh, r_brace, lean, max_len, min_top)
                    && fits(posts, at, trimmed)
                {
                    let mut final_post = candidate;
                    final_post.top = trimmed;
                    return Some((final_post, crown));
                }
                top -= h * 0.1;
            }
            None
        };
        let mut added: Vec<(Post, Vec<Seg>)> = Vec::new();
        if let Some(&a) = mine.first() {
            // One partner: a third post at the far corner of a triangle on
            // the two, on whichever side has room.
            let pa = posts[a];
            let mid = (pi.at() + pa.at()) * 0.5;
            let along = pa.at() - pi.at();
            let len = along.length().max(1e-3);
            let across = Vec2::new(-along.y, along.x) / len;
            let mut fallback: Option<(Post, Vec<Seg>)> = None;
            'found: for scale in [0.87, 0.65, 0.45] {
                for sign in [1.0f32, -1.0] {
                    let at = mid + across * (sign * len.max(side * 0.6) * scale);
                    if let Some((post, crown_i)) = post_for(posts, at) {
                        if let Some((_, crown_a)) =
                            tie_in_strut(&post, &pa, bvh, r_brace, lean, max_len, post.top - 0.01)
                        {
                            added.push((post, vec![crown_i, crown_a]));
                            break 'found;
                        }
                        if fallback.is_none() {
                            fallback = Some((post, vec![crown_i]));
                        }
                    }
                }
            }
            if added.is_empty()
                && let Some(pick) = fallback
            {
                added.push(pick);
            }
            if let Some((h_post, _)) = added.first() {
                let n = posts.len();
                posts.push(*h_post);
                pairs.insert((i.min(n), i.max(n)));
                pairs.insert((a.min(n), a.max(n)));
            }
        } else {
            // Alone: two posts making a triangle with it.
            'pair: for scale in [1.0f32, 0.75, 0.55] {
                for step in 0..12 {
                    let turn = step as f32 / 12.0 * std::f32::consts::TAU;
                    let s = side * scale;
                    let a1 = pi.at() + Vec2::new(turn.cos(), turn.sin()) * s;
                    let t2 = turn + std::f32::consts::FRAC_PI_3;
                    let a2 = pi.at() + Vec2::new(t2.cos(), t2.sin()) * s;
                    let Some((post1, crown1)) = post_for(posts, a1) else {
                        continue;
                    };
                    let Some((post2, crown2)) = post_for(posts, a2) else {
                        continue;
                    };
                    if post1.at().distance(post2.at()) < post1.r + post2.r + 0.6 {
                        continue;
                    }
                    added.push((post1, vec![crown1]));
                    added.push((post2, vec![crown2]));
                    break 'pair;
                }
            }
            if added.len() == 2 {
                let n = posts.len();
                posts.push(added[0].0);
                posts.push(added[1].0);
                pairs.insert((i.min(n), i.max(n)));
                pairs.insert((i.min(n + 1), i.max(n + 1)));
                pairs.insert((n, n + 1));
            }
        }
        // Groups of more than three get further posts round the pillar.
        let mut extra = 0;
        while partners(posts, pairs).len() + 1 < want && extra < 6 {
            extra += 1;
            let turn = extra as f32 * 2.4;
            let at = pi.at() + Vec2::new(turn.cos(), turn.sin()) * side;
            if let Some((post, crown)) = post_for(posts, at) {
                let n = posts.len();
                posts.push(post);
                pairs.insert((i.min(n), i.max(n)));
                added.push((post, vec![crown]));
            }
        }
        // No helper post could tie into `pi`: link to a nearby existing
        // pillar or thicken `pi`'s trunk where it clears the model.
        if added.is_empty() && mine.is_empty() {
            let mut linked = false;
            let mut near_posts: Vec<(f32, usize)> = (0..posts.len())
                .filter(|&j| j != i && !pairs.contains(&(i.min(j), i.max(j))))
                .map(|j| (posts[j].at().distance(pi.at()), j))
                .filter(|&(d, _)| d >= 0.5 && d <= max_d * 1.25)
                .collect();
            near_posts.sort_by(|a, b| a.0.total_cmp(&b.0));
            for (_, j) in near_posts {
                let pj = posts[j];
                let strut =
                    tie_in_strut(&pi, &pj, bvh, r_brace, lean, max_len, post_start_z(&pi, st))
                        .or_else(|| {
                            tie_in_strut(
                                &pj,
                                &pi,
                                bvh,
                                r_brace,
                                lean,
                                max_len,
                                post_start_z(&pj, st),
                            )
                        });
                if let Some((_, seg)) = strut {
                    pairs.insert((i.min(j), i.max(j)));
                    forest.segs.push(seg);
                    linked = true;
                    break;
                }
            }
            if !linked {
                let r_wide = (pi.r * 1.35).min(st.trunk_mm * 0.9);
                for seg in &mut forest.segs {
                    if seg.part == Part::Trunk
                        && (seg.a.x - pi.x).abs() < 1e-3
                        && (seg.a.y - pi.y).abs() < 1e-3
                        && (seg.b.x - pi.x).abs() < 1e-3
                        && (seg.b.y - pi.y).abs() < 1e-3
                        && bvh.segment_clear(seg.a, seg.b, r_wide + clearance * 0.5)
                    {
                        seg.ra = seg.ra.max(r_wide);
                        seg.rb = seg.rb.max(r_wide);
                    }
                }
            }
            continue;
        }
        // The new posts' columns, crown tie-in braces, and feet.
        for (q, crowns) in added {
            let fh = st.foot_mm.min(q.height() * 0.45).max(0.0);
            let foot_top = Vec3::new(q.x, q.y, q.bottom + fh);
            forest.segs.push(Seg {
                a: foot_top,
                ra: q.r,
                b: Vec3::new(q.x, q.y, q.top),
                rb: q.r,
                part: Part::Trunk,
            });
            forest.joints.push((Vec3::new(q.x, q.y, q.top), q.r));
            forest.segs.extend(crowns);
            if fh > 0.05 {
                forest.feet.push(Foot {
                    base: Vec3::new(q.x, q.y, q.bottom),
                    r_base: pad_r.max(q.r * 1.6),
                    top: foot_top,
                    r_top: q.r,
                    on_model: false,
                });
            }
            forest.bed_points.push((q.x, q.y));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::{Mesh, box_mesh};
    use crate::supports::PRESETS;

    fn params(style: SupportStyle) -> RouteParams {
        RouteParams {
            style,
            bed_z: 0.0,
            platform_only: false,
            braces: true,
            brace_dist: 8.0,
            brace_angle: 45.0,
        }
    }

    fn tips_under(mesh: &Mesh, spacing: f32) -> Vec<TipIn> {
        let (lo, hi) = mesh.bounds().unwrap();
        let mut out = Vec::new();
        let mut id = 1;
        let mut x = lo[0] + spacing * 0.5;
        while x < hi[0] {
            let mut y = lo[1] + spacing * 0.5;
            while y < hi[1] {
                out.push(TipIn {
                    id,
                    pos: Vec3::new(x, y, lo[2]),
                    normal: -Vec3::Z,
                    size: TipSize::Normal,
                    island: false,
                });
                id += 1;
                y += spacing;
            }
            x += spacing;
        }
        out
    }

    fn all_clear(forest: &Forest, bvh: &Bvh) {
        for s in &forest.segs {
            if s.part == Part::Neck {
                continue;
            }
            assert!(
                bvh.segment_clear(s.a, s.b, s.ra.min(s.rb) * 0.9),
                "{:?} cuts into the model",
                s
            );
            let up = (s.b - s.a).normalize_or_zero();
            if s.part == Part::Branch || s.part == Part::Trunk {
                assert!(up.z.abs() >= 0.3, "{s:?} is too flat");
            }
        }
    }

    #[test]
    fn a_lifted_plate_grows_trees_not_a_forest_of_pillars() {
        let m = box_mesh([0.0, 0.0, 10.0], [24.0, 24.0, 12.0]);
        let bvh = Bvh::build(&m.vertices, &m.indices);
        let style = PRESETS[1].style;
        let tips = tips_under(&m, 3.0);
        let forest = route(&tips, &bvh, &params(style));
        assert!(forest.failed.is_empty(), "{:?}", forest.failed);
        assert_eq!(forest.contacts.len(), tips.len());
        let trunks = forest.bed_points.len();
        assert!(
            trunks * 3 <= tips.len(),
            "{trunks} trunks for {} tips",
            tips.len()
        );
        assert!(trunks >= tips.len() / style.max_tips_per_trunk as usize);
        all_clear(&forest, &bvh);
        // Every trunk stands on the plate.
        for f in &forest.feet {
            assert!(f.base.z.abs() < 1e-4);
        }
    }

    #[test]
    fn pillar_mode_drops_one_trunk_per_tip() {
        let m = box_mesh([0.0, 0.0, 10.0], [12.0, 12.0, 12.0]);
        let bvh = Bvh::build(&m.vertices, &m.indices);
        let mut style = PRESETS[1].style;
        style.mode = SupportMode::Pillars;
        let tips = tips_under(&m, 3.0);
        let forest = route(&tips, &bvh, &params(style));
        assert_eq!(forest.bed_points.len(), tips.len());
    }

    #[test]
    fn on_model_supports_use_bottom_contacts_and_cross_braces() {
        let mut wide = box_mesh([-25.0, -25.0, 0.0], [25.0, 25.0, 8.0]);
        wide.append(&box_mesh([-12.0, -12.0, 24.0], [12.0, 12.0, 28.0]));
        let bvh = Bvh::build(&wide.vertices, &wide.indices);
        let tips = vec![
            TipIn {
                id: 1,
                pos: Vec3::new(-4.0, 0.0, 24.0),
                normal: -Vec3::Z,
                size: TipSize::default(),
                island: false,
            },
            TipIn {
                id: 2,
                pos: Vec3::new(0.0, 0.0, 24.0),
                normal: -Vec3::Z,
                size: TipSize::default(),
                island: false,
            },
            TipIn {
                id: 3,
                pos: Vec3::new(4.0, 0.0, 24.0),
                normal: -Vec3::Z,
                size: TipSize::default(),
                island: false,
            },
        ];
        let mut st = PRESETS[1].style;
        st.mode = SupportMode::Pillars;
        let forest = route(
            &tips,
            &bvh,
            &RouteParams {
                style: st,
                bed_z: 0.0,
                platform_only: false,
                braces: true,
                brace_dist: 12.0,
                brace_angle: 45.0,
            },
        );
        assert_eq!(
            forest.on_model.len(),
            3,
            "all 3 tips should land on the model"
        );
        let bottom_contacts = forest
            .contacts
            .iter()
            .filter(|c| c.dir.z > 0.2 && (c.surface.z - 8.0).abs() < 0.5)
            .count();
        assert!(
            bottom_contacts >= 3,
            "expected mirrored bottom contacts, got {bottom_contacts}"
        );
        let braces = forest.segs.iter().filter(|s| s.part == Part::Brace).count();
        assert!(
            braces > 0,
            "expected cross-braces between on-model pillars, got 0"
        );
    }

    /// The tips under a ceiling at `z`, `x` apart along the x axis.
    fn tips_along(xs: &[f32], z: f32) -> Vec<TipIn> {
        xs.iter()
            .enumerate()
            .map(|(i, &x)| TipIn {
                id: i as u64 + 1,
                pos: Vec3::new(x, 0.0, z),
                normal: -Vec3::Z,
                size: TipSize::default(),
                island: false,
            })
            .collect()
    }

    /// The neck standing on `c`, a contact that looks up, and the taper
    /// that stands on the neck's knee.
    fn foot_of<'a>(forest: &'a Forest, c: &Contact) -> (&'a Seg, &'a Seg) {
        let neck = forest
            .segs
            .iter()
            .find(|s| s.part == Part::Neck && (s.a - c.surface).length() < 1e-4)
            .expect("a neck on the landing");
        let taper = forest
            .segs
            .iter()
            .find(|s| s.part == Part::Branch && (s.a - neck.b).length() < 1e-4)
            .expect("a taper on the knee");
        (neck, taper)
    }

    /// No ball on the foot standing on `c`, its neck or the taper on its
    /// knee, is wider than a tip's knee ball.
    fn no_ball_wider_than_a_knee(forest: &Forest, c: &Contact, dims: &TipDims) {
        let on = |p: Vec3, s: &Seg| {
            let ab = s.b - s.a;
            let t = ((p - s.a).dot(ab) / ab.length_squared().max(1e-9)).clamp(0.0, 1.0);
            (s.a + ab * t - p).length() < 1e-3
        };
        let foot: Vec<&Seg> = forest
            .segs
            .iter()
            .filter(|s| s.part == Part::Neck && (s.a - c.surface).length() < 1e-4)
            .flat_map(|neck| {
                let taper = forest
                    .segs
                    .iter()
                    .filter(move |s| s.part == Part::Branch && (s.a - neck.b).length() < 1e-4);
                std::iter::once(neck).chain(taper)
            })
            .collect();
        assert!(!foot.is_empty(), "no neck on the foot at {}", c.surface);
        for &(at, r) in &forest.joints {
            assert!(
                !foot.iter().any(|s| on(at, s)) || r <= dims.r_knee + 1e-5,
                "a ball {r} wide at {at} on the foot at {}",
                c.surface
            );
        }
    }

    #[test]
    fn a_trunk_on_the_model_stands_on_a_tip_turned_over() {
        let mut m = box_mesh([-25.0, -25.0, 0.0], [25.0, 25.0, 8.0]);
        m.append(&box_mesh([-12.0, -12.0, 24.0], [12.0, 12.0, 28.0]));
        let bvh = Bvh::build(&m.vertices, &m.indices);
        let mut st = PRESETS[1].style;
        st.mode = SupportMode::Pillars;
        let dims = tip_dims(&st, TipSize::default());
        let forest = route(&tips_along(&[-4.0, 0.0, 4.0], 24.0), &bvh, &params(st));
        assert_eq!(forest.on_model.len(), 3);
        let feet: Vec<&Contact> = forest.contacts.iter().filter(|c| c.dir.z > 0.2).collect();
        assert_eq!(feet.len(), 3);
        for c in feet {
            // The contact a tip has, square to the floor.
            assert!((c.r_contact - dims.r_contact).abs() < 1e-5);
            assert!((c.r_neck - dims.r_top).abs() < 1e-5);
            assert!(c.dir.z > 0.999);
            // The neck a tip has: as long, and as thin at both ends.
            let (neck, taper) = foot_of(&forest, c);
            assert!(((neck.b - neck.a).length() - dims.len).abs() < 1e-3);
            assert!((neck.ra - dims.r_top).abs() < 1e-5);
            assert!((neck.rb - dims.r_knee).abs() < 1e-5);
            // The taper stands straight on the knee, widens no faster than
            // two out for three up, and meets the trunk face to face.
            assert!(Vec2::new(taper.b.x - taper.a.x, taper.b.y - taper.a.y).length() < 1e-4);
            assert!((taper.ra - neck.rb).abs() < 1e-5);
            assert!(taper.rb - taper.ra <= (taper.b.z - taper.a.z) * 2.0 / 3.0 + 1e-4);
            let trunk = forest
                .segs
                .iter()
                .find(|s| s.part == Part::Trunk && (s.a - taper.b).length() < 1e-4)
                .expect("the trunk on the taper");
            assert!((trunk.ra - taper.rb).abs() < 1e-5);
            // Upright pieces meet face to face: no ball on the foot at all.
            assert!(
                forest
                    .joints
                    .iter()
                    .all(|&(at, _)| (at - c.surface).length() > dims.len + 3.0),
                "a ball on the upright foot at {}",
                c.surface
            );
        }
        all_clear(&forest, &bvh);
    }

    #[test]
    fn on_a_slope_the_foot_meets_the_face_square_on() {
        // A slab tilted 30 degrees, wide enough that the trunks from the
        // ceiling above it cannot get round it to the plate.
        let (s, c) = 30f32.to_radians().sin_cos();
        let mut m = box_mesh([-40.0, -40.0, -3.0], [40.0, 40.0, 3.0])
            .transformed(|[x, y, z]| [x * c - z * s, y, x * s + z * c + 25.0]);
        m.append(&box_mesh([-8.0, -8.0, 45.0], [8.0, 8.0, 49.0]));
        let bvh = Bvh::build(&m.vertices, &m.indices);
        let slope = Vec3::new(-s, 0.0, c);
        let mut st = PRESETS[1].style;
        st.mode = SupportMode::Pillars;
        let dims = tip_dims(&st, TipSize::default());
        let forest = route(&tips_along(&[-4.0, 0.0, 4.0], 45.0), &bvh, &params(st));
        assert!(forest.failed.is_empty());
        assert_eq!(forest.on_model.len(), 3);
        let feet: Vec<&Contact> = forest.contacts.iter().filter(|c| c.dir.z > 0.2).collect();
        assert_eq!(feet.len(), 3);
        for c in feet {
            // Square to the face, as a tip on a face that leans so little is.
            assert!(
                c.dir.dot(slope) > 0.999,
                "{:?} is not square to the slope",
                c.dir
            );
            let (neck, taper) = foot_of(&forest, c);
            assert!(((neck.b - neck.a).length() - dims.len).abs() < 1e-3);
            // The knee comes out right under the trunk, so the taper on it
            // stands straight, and it takes a tip's small knee ball.
            assert!(Vec2::new(taper.b.x - taper.a.x, taper.b.y - taper.a.y).length() < 1e-4);
            assert!(
                forest
                    .joints
                    .iter()
                    .any(|&(at, r)| (at - neck.b).length() < 1e-4 && (r - dims.r_knee).abs() < 1e-5)
            );
            no_ball_wider_than_a_knee(&forest, c, &dims);
        }
        all_clear(&forest, &bvh);
    }

    #[test]
    fn a_trunk_never_cuts_into_the_model_beside_its_landing() {
        // A thin post beside where the trunk would come straight down from
        // the ceiling: the trunk's middle line misses it, its side would not.
        let mut m = box_mesh([-25.0, -25.0, 0.0], [25.0, 25.0, 8.0]);
        m.append(&box_mesh([-12.0, -12.0, 24.0], [12.0, 12.0, 28.0]));
        m.append(&box_mesh([0.4, -0.5, 8.0], [1.4, 0.5, 19.0]));
        let bvh = Bvh::build(&m.vertices, &m.indices);
        let mut st = PRESETS[1].style;
        st.mode = SupportMode::Pillars;
        let dims = tip_dims(&st, TipSize::default());
        let forest = route(&tips_along(&[0.0], 24.0), &bvh, &params(st));
        assert!(forest.failed.is_empty());
        assert_eq!(forest.on_model, vec![1]);
        // Nothing but the necks at the contacts comes near the model, not
        // even a corner of a six-sided piece.
        let (_, corner) = section_ring(st.section, 10);
        for s in forest.segs.iter().filter(|s| s.part != Part::Neck) {
            assert!(
                bvh.segment_clear(s.a, s.b, s.ra.max(s.rb) * corner),
                "{s:?} cuts into the model"
            );
        }
        for c in forest.contacts.iter().filter(|c| c.dir.z > 0.2) {
            no_ball_wider_than_a_knee(&forest, c, &dims);
        }
    }

    #[test]
    fn a_ball_contact_fits_the_room_in_front_of_its_face() {
        // A ceiling, a thin sheet hanging 0.3 mm under part of it, and a wall
        // standing just beside another part.
        let mut m = box_mesh([-10.0, -10.0, 20.0], [10.0, 10.0, 22.0]);
        m.append(&box_mesh([2.0, -10.0, 19.6], [10.0, 10.0, 19.7]));
        m.append(&box_mesh([-4.0, 3.15, 15.0], [4.0, 4.0, 20.0]));
        let bvh = Bvh::build(&m.vertices, &m.indices);
        let st = PRESETS[1].style;
        let dims = tip_dims(&st, TipSize::Normal);
        let down = -Vec3::Z;
        let want = ball_radius(dims.r_top, dims.r_contact, down);
        let fit = |x: f32, y: f32| {
            fitted_ball(
                &bvh,
                Vec3::new(x, y, 20.0),
                down,
                dims.r_top,
                dims.r_contact,
                st.contact_depth,
            )
        };
        // In the open the ball is as wide as it wants.
        assert!((fit(-5.0, -5.0) - want).abs() < 1e-5);
        // Over the sheet no ball as wide as the neck fits whole: a cone.
        assert_eq!(fit(6.0, 0.0), 0.0);
        // A foot standing on the lip of a step, leaning out over the drop:
        // whatever ball it gets rests on the model.
        let lip = Vec3::new(-9.97, 0.0, 22.0);
        let out = Vec3::new(-0.7, 0.0, 0.71).normalize();
        let whole = ball_radius(dims.r_top, dims.r_contact, out);
        let hangs = ball_middle(lip, out, whole, st.contact_depth) - Vec3::Z * (whole + 0.03);
        assert!(
            !bvh.inside(hangs),
            "the whole ball would rest on the step anyway"
        );
        let r = fitted_ball(&bvh, lip, out, dims.r_top, dims.r_contact, st.contact_depth);
        assert!(r < whole);
        if r > 0.0 {
            let mid = ball_middle(lip, out, r, st.contact_depth);
            assert!(
                bvh.inside(mid - Vec3::Z * (r + 0.03)),
                "a ball {r} wide hangs off the lip"
            );
        }
        // A sheet in front of the face but off its middle line, which the
        // line straight out misses: the ring halfway to the front finds it.
        let off = fit(1.9, -5.0);
        assert!(
            off < want,
            "a ball {off} wide goes through the sheet's edge"
        );
    }

    #[test]
    fn an_overhang_above_a_ledge_steps_around_it_or_lands_on_it() {
        // An upper shelf directly above a lower block: straight down is blocked.
        let mut m = box_mesh([0.0, 0.0, 0.0], [20.0, 20.0, 8.0]);
        m.append(&box_mesh([-4.0, 5.0, 16.0], [24.0, 15.0, 18.0]));
        let bvh = Bvh::build(&m.vertices, &m.indices);
        let style = PRESETS[1].style;
        let tips = vec![TipIn {
            id: 7,
            pos: Vec3::new(10.0, 10.0, 16.0),
            normal: -Vec3::Z,
            size: TipSize::Normal,
            island: false,
        }];
        let forest = route(&tips, &bvh, &params(style));
        assert!(forest.failed.is_empty());
        all_clear(&forest, &bvh);
        // With the plate only, it must find a way down beside the block, or fail.
        let mut only = params(style);
        only.platform_only = true;
        let forest = route(&tips, &bvh, &only);
        if forest.failed.is_empty() {
            assert!(forest.on_model.is_empty());
            all_clear(&forest, &bvh);
            assert!(forest.feet.iter().all(|f| !f.on_model));
        }
        // A tip right over the middle of a wide block cannot reach the plate.
        let mut wide = box_mesh([-30.0, -30.0, 0.0], [50.0, 50.0, 8.0]);
        wide.append(&box_mesh([5.0, 5.0, 16.0], [15.0, 15.0, 18.0]));
        let bvh = Bvh::build(&wide.vertices, &wide.indices);
        let forest = route(&tips, &bvh, &only);
        assert_eq!(forest.failed, vec![7]);
        let forest = route(&tips, &bvh, &params(style));
        assert!(forest.failed.is_empty());
        assert_eq!(forest.on_model, vec![7]);
        assert!(
            forest
                .contacts
                .iter()
                .any(|c| c.dir.z > 0.2 && (c.surface.z - 8.0).abs() < 1.0)
        );
        assert!(forest.feet.iter().all(|f| !f.on_model));
    }

    #[test]
    fn tips_on_a_slope_lean_out_and_low_tips_become_stubs() {
        let d = tip_direction(Vec3::new(1.0, 0.0, -0.2).normalize(), 50.0);
        assert!((d.z + 50f32.to_radians().cos()).abs() < 1e-4);
        assert!(d.x > 0.0);
        let d = tip_direction(-Vec3::Z, 50.0);
        assert_eq!(d, -Vec3::Z);
        let m = box_mesh([0.0, 0.0, 1.5], [6.0, 6.0, 4.0]);
        let bvh = Bvh::build(&m.vertices, &m.indices);
        let tips = vec![TipIn {
            id: 1,
            pos: Vec3::new(3.0, 3.0, 1.5),
            normal: -Vec3::Z,
            size: TipSize::Normal,
            island: false,
        }];
        let forest = route(&tips, &bvh, &params(PRESETS[1].style));
        assert!(forest.failed.is_empty());
        assert_eq!(forest.bed_points.len(), 1);
        assert!(forest.segs.iter().all(|s| s.part == Part::Neck));
    }

    #[test]
    fn junction_respects_the_lean_limit() {
        let k = 1.0;
        let j = junction(Vec3::new(0.0, 0.0, 10.0), Vec3::new(4.0, 0.0, 10.0), k);
        assert!((j.x - 2.0).abs() < 1e-4 && (j.z - 8.0).abs() < 1e-4);
        // A lower node within reach is joined directly.
        let j = junction(Vec3::new(0.0, 0.0, 10.0), Vec3::new(2.0, 0.0, 5.0), k);
        assert!((j - Vec3::new(2.0, 0.0, 5.0)).length() < 1e-5);
    }

    #[test]
    fn an_island_tip_over_a_narrow_gap_gets_a_strut() {
        // A shelf 0.4 mm above a wide block: no tree fits under it.
        let mut m = box_mesh([-20.0, -20.0, 0.0], [20.0, 20.0, 10.0]);
        m.append(&box_mesh([-5.0, -5.0, 10.4], [5.0, 5.0, 12.0]));
        let bvh = Bvh::build(&m.vertices, &m.indices);
        let tip = |island| TipIn {
            id: 1,
            pos: Vec3::new(0.0, 0.0, 10.4),
            normal: -Vec3::Z,
            size: TipSize::Normal,
            island,
        };
        let style = PRESETS[1].style;
        let plain = route(&[tip(false)], &bvh, &params(style));
        assert_eq!(plain.failed, vec![1], "an ordinary tip has no way down");
        let held = route(&[tip(true)], &bvh, &params(style));
        assert!(held.failed.is_empty(), "the island is held");
        assert_eq!(held.on_model, vec![1]);
        all_clear(&held, &bvh);
    }

    #[test]
    fn a_short_strut_goes_through_a_sheet_its_end_would_hang_under() {
        // A sheet 0.03 mm thick, 0.2 mm under an island, over a floor.
        let mut m = box_mesh([-20.0, -20.0, 0.0], [20.0, 20.0, 8.0]);
        m.append(&box_mesh([-20.0, -20.0, 10.17], [20.0, 20.0, 10.2]));
        let bvh = Bvh::build(&m.vertices, &m.indices);
        let lean = Vec3::new(0.5, 0.0, -0.75f32.sqrt());
        let strut = Strut {
            top: Vec3::new(0.0, 0.0, 10.4),
            lean,
            r_foot: 0.25,
            neck_max: 1.6,
        };
        // Standing on the sheet, the low edge of its end would hang under it.
        let on_sheet = Vec3::new(0.2 * (30f32).to_radians().tan(), 0.0, 10.2);
        let (low, below) = strut.lowest(on_sheet);
        assert!(below > 0.05, "{below}");
        assert!(!bvh.inside_wound(low - Vec3::Z * 0.03));
        let (_, landing) = strut.landing(&bvh, 30.0, 0.05).expect("a landing");
        assert!(
            (landing.z - 8.0).abs() < 1e-3,
            "it stands on the floor: {landing}"
        );
        let (_, below) = strut.lowest(landing);
        assert!(
            below <= 0.0,
            "nothing of it reaches below the floor: {below}"
        );
        // Over solid ground the first face takes it, as before.
        let solid = box_mesh([-20.0, -20.0, 0.0], [20.0, 20.0, 10.2]);
        let bvh = Bvh::build(&solid.vertices, &solid.indices);
        let (_, landing) = strut.landing(&bvh, 30.0, 0.05).expect("a landing");
        assert!((landing.z - 10.2).abs() < 1e-3, "{landing}");
    }

    #[test]
    fn a_tall_lone_pillar_stands_in_a_braced_triangle() {
        // One tip 40 mm over an empty plate.
        let m = box_mesh([-1.0, -1.0, 40.0], [1.0, 1.0, 42.0]);
        let bvh = Bvh::build(&m.vertices, &m.indices);
        let tips = [TipIn {
            id: 1,
            pos: Vec3::new(0.0, 0.0, 40.0),
            normal: -Vec3::Z,
            size: TipSize::Normal,
            island: false,
        }];
        let style = PRESETS[1].style;
        assert!(style.lone_pillar_mm < 30.0 && style.pillar_group == 3);
        let forest = route(&tips, &bvh, &params(style));
        assert!(forest.failed.is_empty());
        // The pillar and two posts beside it, each on a foot of its own...
        assert_eq!(forest.feet.len(), 3, "a pillar and two posts");
        assert_eq!(forest.bed_points.len(), 3);
        // ...braced to each other all the way up, on all three sides.
        let braces: Vec<&Seg> = forest
            .segs
            .iter()
            .filter(|s| s.part == Part::Brace)
            .collect();
        assert!(braces.len() >= 12, "{} braces", braces.len());
        let top = braces.iter().map(|s| s.a.z.max(s.b.z)).fold(0.0, f32::max);
        assert!(top > 30.0, "braces reach {top}");
        let posts: Vec<Vec2> = forest
            .feet
            .iter()
            .map(|f| Vec2::new(f.base.x, f.base.y))
            .collect();
        for (i, a) in posts.iter().enumerate() {
            for b in &posts[i + 1..] {
                let tied = braces.iter().any(|s| {
                    let (p, q) = (Vec2::new(s.a.x, s.a.y), Vec2::new(s.b.x, s.b.y));
                    (p.distance(*a) < 1e-3 && q.distance(*b) < 1e-3)
                        || (p.distance(*b) < 1e-3 && q.distance(*a) < 1e-3)
                });
                assert!(tied, "every side of the triangle is braced");
            }
        }
        all_clear(&forest, &bvh);
        // A short pillar, or groups of one, stand alone.
        let mut alone = style;
        alone.pillar_group = 1;
        assert_eq!(route(&tips, &bvh, &params(alone)).feet.len(), 1);
        let mut short = style;
        short.lone_pillar_mm = 60.0;
        assert_eq!(route(&tips, &bvh, &params(short)).feet.len(), 1);
    }

    #[test]
    fn every_helper_post_top_ties_into_a_nearby_pillar() {
        // One tall tip beside an overhanging shelf that blocks part of the
        // ring around it: every helper post that is placed must end at a
        // crown brace connecting to a nearby pillar, with no bare stub.
        let mut m = box_mesh([-1.0, -1.0, 36.0], [1.0, 1.0, 38.0]);
        m.append(&box_mesh([2.0, -8.0, 20.0], [12.0, 8.0, 22.0]));
        let bvh = Bvh::build(&m.vertices, &m.indices);
        let tips = [TipIn {
            id: 1,
            pos: Vec3::new(0.0, 0.0, 36.0),
            normal: -Vec3::Z,
            size: TipSize::Normal,
            island: false,
        }];
        let style = PRESETS[1].style;
        let forest = route(&tips, &bvh, &params(style));
        assert!(forest.failed.is_empty());
        let host = Vec2::new(0.0, 0.0);
        let braces: Vec<&Seg> = forest
            .segs
            .iter()
            .filter(|s| s.part == Part::Brace)
            .collect();
        let helper_trunks: Vec<&Seg> = forest
            .segs
            .iter()
            .filter(|s| s.part == Part::Trunk && Vec2::new(s.a.x, s.a.y).distance(host) > 0.5)
            .collect();
        assert!(!helper_trunks.is_empty(), "tall pillar gets helper posts");
        for trunk in helper_trunks {
            let top = if trunk.b.z >= trunk.a.z {
                trunk.b
            } else {
                trunk.a
            };
            let tied_at_top = braces.iter().any(|b| {
                (b.a.distance(top) < 0.05
                    && Vec2::new(b.b.x, b.b.y).distance(Vec2::new(top.x, top.y)) > 0.5)
                    || (b.b.distance(top) < 0.05
                        && Vec2::new(b.a.x, b.a.y).distance(Vec2::new(top.x, top.y)) > 0.5)
            });
            assert!(tied_at_top, "helper post top {top} ends without a brace");
        }
        all_clear(&forest, &bvh);
    }

    #[test]
    fn tall_on_model_pillar_braces_past_blocked_neighbours() {
        // An on-model floor with two vertical walls (like teeth) blocking the
        // two nearest neighbours of the pillar at (0, 0), while a farther
        // neighbour at (-7, 0) has a clear line of sight.
        let mut m = box_mesh([-12.0, -12.0, 10.0], [12.0, 12.0, 12.0]);
        m.append(&box_mesh([1.6, -1.5, 12.0], [2.4, 1.5, 28.0]));
        m.append(&box_mesh([-1.5, 1.6, 12.0], [1.5, 2.4, 28.0]));
        let bvh = Bvh::build(&m.vertices, &m.indices);

        let make_pillar = |x: f32, y: f32| Pillar {
            x,
            y,
            top: 28.0,
            bottom: 12.0,
            weight: 1,
            on_model: true,
            foot: None,
            r: 0.6,
        };
        let pillars = [
            make_pillar(0.0, 0.0),
            make_pillar(4.0, 0.0),
            make_pillar(0.0, 4.5),
            make_pillar(-7.0, 0.0),
        ];

        let mut style = PRESETS[1].style;
        style.lone_pillar_mm = 5.0;
        style.pillar_group = 3;
        let mut p = params(style);
        p.brace_dist = 12.0;
        p.brace_angle = 45.0;

        let mut forest = Forest::default();
        brace(&pillars, &bvh, &style, &p, &mut forest);

        let host = Vec2::new(0.0, 0.0);
        let far = Vec2::new(-7.0, 0.0);
        let blocked_1 = Vec2::new(4.0, 0.0);
        let blocked_2 = Vec2::new(0.0, 4.5);

        let connects = |s: &Seg, u: Vec2, v: Vec2| {
            let a = Vec2::new(s.a.x, s.a.y);
            let b = Vec2::new(s.b.x, s.b.y);
            (a.distance(u) < 0.05 && b.distance(v) < 0.05)
                || (a.distance(v) < 0.05 && b.distance(u) < 0.05)
        };

        assert!(
            forest
                .segs
                .iter()
                .any(|s| s.part == Part::Brace && connects(s, host, far)),
            "tall on-model pillar should brace to its farther clear neighbour"
        );
        assert!(
            !forest
                .segs
                .iter()
                .any(|s| connects(s, host, blocked_1) || connects(s, host, blocked_2)),
            "no brace may pass through the blocking obstacles"
        );
        assert!(
            forest.segs.iter().all(|s| s.part == Part::Brace) && forest.feet.is_empty(),
            "no new posts may be added standing on the model"
        );
        all_clear(&forest, &bvh);
    }
}
