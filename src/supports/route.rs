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

use super::{SupportMode, SupportStyle, TipSize};
use crate::bvh::Bvh;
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
    pub ball: bool,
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
        landing_normal: Vec3,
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
    let contact = |d: Vec3| Contact {
        support: tip.id,
        surface: p,
        dir: d,
        r_contact: dims.r_contact,
        r_neck: dims.r_top,
        depth: st.contact_depth,
        ball: st.ball,
    };
    let dirs = neck_directions(n, st);
    if avail > dims.len * 0.6 + 1.2 {
        // Room to maneuver around the knee: enough that a branch or trunk
        // can leave it without brushing the model.
        let want = dims.r_knee + st.clearance_mm * 0.75;
        let mut fallback: Option<(f32, Vec3, Vec3)> = None;
        for &d in &dirs {
            for scale in [1.0, 0.65, 0.4] {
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
        let max_bridge = (dims.len + 6.0).min(avail);
        let mut best: Option<(f32, Vec3, Vec3, Vec3)> = None;
        for &d in dirs.iter().take(12) {
            if -d.z < 0.7 {
                continue;
            }
            let min_bridge = if n.z <= -0.80 { 1.8 } else { 3.0 };
            if let Some(hit) = bvh.raycast(p + d * 0.04, d, max_bridge)
                && hit.t >= min_bridge
                && hit.normal.z > 0.25
                && !bvh.inside_wound(p + d * (hit.t * 0.5))
            {
                if best.is_none_or(|(bt, _, _, _)| hit.t < bt) {
                    best = Some((hit.t, d, hit.point, hit.normal));
                }
            }
        }
        if let Some((_, d, landing, landing_normal)) = best {
            return NeckResult::ModelBridge {
                contact: contact(d),
                landing,
                landing_normal,
                r_mid: dims.r_top.max(dims.r_contact),
            };
        }
    }
    NeckResult::Blocked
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
    /// Where it lands on the model, when it does.
    landing: Vec3,
    /// Outward surface normal where it lands (Vec3::Z on the build plate).
    landing_normal: Vec3,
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
    let st = p.style.sanitized();
    let mut forest = Forest::default();
    if tips.is_empty() {
        return forest;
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
            NeckResult::Skip => {}
            NeckResult::Blocked => forest.failed.push(tips[i].id),
            NeckResult::ModelBridge {
                contact,
                landing,
                landing_normal,
                r_mid,
            } => {
                let d = contact.dir;
                let span = (landing - contact.surface).length();
                let up_dir = if span < 2.0 {
                    -d
                } else {
                    let ud = -tip_direction(-*landing_normal, st.tip_tilt_deg);
                    if ud.z > 0.2 { ud } else { -d }
                };
                let neck_h = (span * 0.35).clamp(0.25, st.tip_len_mm.min(1.6));
                let bottom_knee = *landing + up_dir * neck_h;
                let top_knee = contact.surface + d * neck_h;
                forest.contacts.push(*contact);
                forest.contacts.push(Contact {
                    support: contact.support,
                    surface: *landing,
                    dir: up_dir,
                    r_contact: contact.r_contact,
                    r_neck: contact.r_neck,
                    depth: contact.depth,
                    ball: contact.ball,
                });
                if (top_knee - contact.surface).length() > 0.05 {
                    forest.segs.push(Seg {
                        a: contact.surface,
                        ra: contact.r_neck,
                        b: top_knee,
                        rb: *r_mid,
                        part: Part::Neck,
                    });
                }
                if (bottom_knee - *landing).length() > 0.05 {
                    forest.segs.push(Seg {
                        a: *landing,
                        ra: contact.r_neck,
                        b: bottom_knee,
                        rb: *r_mid,
                        part: Part::Neck,
                    });
                }
                if (top_knee - bottom_knee).length() > 0.05 {
                    forest.segs.push(Seg {
                        a: top_knee,
                        ra: *r_mid,
                        b: bottom_knee,
                        rb: *r_mid,
                        part: Part::Branch,
                    });
                    forest.joints.push((top_knee, *r_mid));
                    forest.joints.push((bottom_knee, *r_mid));
                }
                forest.on_model.push(tips[i].id);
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
            }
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
                        landing: ground,
                        landing_normal: Vec3::Z,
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
                landing: Vec3::new(s.x, s.y, floor),
                landing_normal: Vec3::Z,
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
            let cone_h = (st.tip_len_mm * 0.5).clamp(0.6, 2.0);
            if let Some(hit) = bvh.raycast(a, -Vec3::Z, a.z - floor)
                && hit.t >= 0.8
                && hit.normal.z > 0.25
            {
                let top = hit.point.z + cone_h;
                let q = pillars.len() as u32;
                pillars.push(Pillar {
                    x: a.x,
                    y: a.y,
                    top: a.z,
                    bottom: top.min(a.z),
                    weight: wa,
                    on_model: true,
                    landing: hit.point,
                    landing_normal: hit.normal,
                    r: r_model,
                });
                pillar_grid.insert(q, a.x, a.y);
                owned_joints.push((id, a, r_model.max(ra)));
                nodes[ia].fate = Fate::Pillar;
                nodes[ia].pillar = Some(q);
                continue;
            }
            // Try angled downward rays within branch_deg to land on a sloped model surface.
            let max_lean = st.branch_deg.clamp(15.0, 45.0);
            let mut best_angled: Option<(f32, Vec3, Vec3, Vec3)> = None;
            for lean in [18.0f32.min(max_lean), max_lean] {
                let (s, c) = lean.to_radians().sin_cos();
                for az_i in 0..8 {
                    let az = az_i as f32 / 8.0 * std::f32::consts::TAU;
                    let dir = Vec3::new(s * az.cos(), s * az.sin(), -c);
                    let max_t = ((a.z - floor) / c).min(45.0);
                    if let Some(hit) = bvh.raycast(a, dir, max_t)
                        && hit.t >= 1.2
                        && hit.normal.z > 0.25
                        && best_angled.is_none_or(|(bt, _, _, _)| hit.t < bt)
                    {
                        let end = hit.point - dir * cone_h.min(hit.t * 0.45);
                        if path_clear(bvh, a, end, r_model * 0.85, clearance * 0.3) {
                            best_angled = Some((hit.t, dir, hit.point, hit.normal));
                        }
                    }
                }
                if best_angled.is_some() {
                    break;
                }
            }
            if let Some((t, dir, landing, landing_normal)) = best_angled {
                let ch = cone_h.min(t * 0.45);
                let cone_top = landing - dir * ch;
                nodes[ia].branch = Some(owned.len());
                owned.push((
                    id,
                    Seg {
                        a,
                        ra,
                        b: cone_top,
                        rb: r_model,
                        part: Part::Branch,
                    },
                ));
                owned_joints.push((id, a, r_model.max(ra)));
                let q = pillars.len() as u32;
                pillars.push(Pillar {
                    x: cone_top.x,
                    y: cone_top.y,
                    top: cone_top.z,
                    bottom: cone_top.z,
                    weight: wa,
                    on_model: true,
                    landing,
                    landing_normal,
                    r: r_model,
                });
                pillar_grid.insert(q, cone_top.x, cone_top.y);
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
            let up_dir = {
                let ud = -tip_direction(-pq.landing_normal, st.tip_tilt_deg);
                if ud.z > 0.2 { ud } else { Vec3::Z }
            };
            let bdims = tip_dims(&st, TipSize::default());
            let r_contact = bdims.r_contact;
            let r_neck = bdims.r_top;
            let span = (cone_top - pq.landing).length();
            let neck_len = (bdims.len * 0.7).clamp(0.6, 2.2).min(span.max(0.4));
            let bottom_knee = pq.landing + up_dir * neck_len;
            let r_knee = bdims.r_knee.min(r);
            forest.contacts.push(Contact {
                support: 0,
                surface: pq.landing,
                dir: up_dir,
                r_contact,
                r_neck,
                depth: st.contact_depth,
                ball: st.ball,
            });
            if (bottom_knee - pq.landing).length() > 0.05 {
                forest.segs.push(Seg {
                    a: pq.landing,
                    ra: r_neck,
                    b: bottom_knee,
                    rb: r_knee,
                    part: Part::Neck,
                });
                forest.joints.push((bottom_knee, r_knee));
            }
            if (cone_top - bottom_knee).length() > 0.05 {
                forest.segs.push(Seg {
                    a: bottom_knee,
                    ra: r_knee,
                    b: cone_top,
                    rb: r,
                    part: Part::Branch,
                });
                forest.joints.push((cone_top, r));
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
    // Which tips ended on the model: any tip whose chain reaches a model pillar.
    // Cheap enough to recompute: walk each knee down its merges.
    if pillars.iter().any(|q| q.on_model) {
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
                && cur.pillar.is_some_and(|pid| pillars[pid as usize].on_model)
            {
                on_model_tips.push(tips[t as usize].id);
            }
        }
    }
    forest.on_model = on_model_tips;

    if p.braces {
        brace(&pillars, bvh, &st, p, &mut forest);
    }
    forest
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

fn brace(pillars: &[Pillar], bvh: &Bvh, st: &SupportStyle, p: &RouteParams, forest: &mut Forest) {
    let tall: Vec<usize> = (0..pillars.len())
        .filter(|&i| pillars[i].top - pillars[i].bottom > 4.0)
        .collect();
    if tall.len() < 2 {
        return;
    }
    let max_d = p.brace_dist.clamp(1.0, 40.0);
    let mut grid = Grid::new(max_d);
    for &i in &tall {
        grid.insert(i as u32, pillars[i].x, pillars[i].y);
    }
    let mut pairs = std::collections::BTreeSet::new();
    let mut near = Vec::new();
    for &i in &tall {
        grid.near(pillars[i].x, pillars[i].y, max_d, &mut near);
        let mut best: Vec<(f32, usize)> = near
            .iter()
            .map(|&j| j as usize)
            .filter(|&j| j != i)
            .map(|j| {
                let d =
                    Vec2::new(pillars[j].x - pillars[i].x, pillars[j].y - pillars[i].y).length();
                (d, j)
            })
            .filter(|(d, _)| *d > 0.5 && *d <= max_d)
            .collect();
        best.sort_by(|a, b| a.0.total_cmp(&b.0));
        for &(_, j) in best.iter().take(2) {
            pairs.insert((i.min(j), i.max(j)));
        }
    }
    let r = st.brace_mm * 0.5;
    let lean = p.brace_angle.clamp(20.0, 70.0).to_radians().tan();
    let pairs_vec: Vec<(usize, usize)> = pairs.into_iter().collect();
    let brace_segs: Vec<Seg> = pairs_vec
        .par_iter()
        .flat_map_iter(|&(i, j)| {
            let (a, b) = (&pillars[i], &pillars[j]);
            let d = Vec2::new(b.x - a.x, b.y - a.y).length();
            let rise = d / lean;
            let start_z = |q: &Pillar| {
                if q.on_model {
                    q.bottom + 0.8
                } else {
                    q.bottom + st.foot_mm + 1.0
                }
            };
            let mut z = start_z(a).max(start_z(b));
            let top = a.top.min(b.top) - 1.2;
            let mut from_a = true;
            let mut rungs = 0;
            let mut local = Vec::new();
            while z + rise <= top && rungs < 12 {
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
            },
            TipIn {
                id: 2,
                pos: Vec3::new(0.0, 0.0, 24.0),
                normal: -Vec3::Z,
                size: TipSize::default(),
            },
            TipIn {
                id: 3,
                pos: Vec3::new(4.0, 0.0, 24.0),
                normal: -Vec3::Z,
                size: TipSize::default(),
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
}
