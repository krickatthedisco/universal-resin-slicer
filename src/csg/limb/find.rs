//! Finding the limbs of a figure by itself.
//!
//! Rings put round the figure all over are pushed along whatever they are
//! on, like a bracelet up an arm, over cuffs and hems, until they would
//! widen into the body. There is the joint, and all the rings on one limb
//! come to the same. The joints that share one body are the figure's own.

use super::{CancelToken, NONE, Ring, Tracer};
use glam::Vec3;
use rayon::prelude::*;
use std::collections::{BinaryHeap, VecDeque};
use std::f32::consts::PI;

/// About how many patches the surface is looked at in.
const PATCHES: usize = 12_000;
/// How many places the search starts from.
const MARKS: usize = 220;

struct Patches {
    middle: Vec<Vec3>,
    area: Vec<f32>,
    near: Vec<Vec<u32>>,
}

impl Tracer {
    /// The surface in small patches that touch, of its largest part.
    fn patches(&self) -> Patches {
        let n = self.corners.len();
        let mut each = vec![0.0f32; n];
        for t in &self.faces {
            let [a, b, c] = t.map(|v| self.corners[v as usize]);
            let area = (b - a).cross(c - a).length() / 6.0;
            for v in t {
                each[*v as usize] += area;
            }
        }
        // The largest part alone.
        let mut seen = vec![false; n];
        let mut best: (f32, Vec<u32>) = (0.0, Vec::new());
        for v in 0..n {
            if seen[v] {
                continue;
            }
            seen[v] = true;
            let mut all = vec![v as u32];
            let mut k = 0;
            while k < all.len() {
                for &o in self.near(all[k]) {
                    if !std::mem::replace(&mut seen[o as usize], true) {
                        all.push(o);
                    }
                }
                k += 1;
            }
            let area: f32 = all.iter().map(|&v| each[v as usize]).sum();
            if area > best.0 {
                best = (area, all);
            }
        }
        let share = best.0 / PATCHES as f32;
        let mut patch = vec![NONE; n];
        let mut out = Patches {
            middle: Vec::new(),
            area: Vec::new(),
            near: Vec::new(),
        };
        for &seed in &best.1 {
            if patch[seed as usize] != NONE {
                continue;
            }
            let id = out.area.len() as u32;
            let (mut area, mut sum, mut count) = (0.0, Vec3::ZERO, 0.0);
            let mut queue = VecDeque::from([seed]);
            patch[seed as usize] = id;
            while let Some(v) = queue.pop_front() {
                area += each[v as usize];
                sum += self.corners[v as usize];
                count += 1.0;
                for &o in self.near(v) {
                    if patch[o as usize] == NONE
                        && area + queue.len() as f32 * each[v as usize] < share
                    {
                        patch[o as usize] = id;
                        queue.push_back(o);
                    }
                }
            }
            out.area.push(area);
            out.middle.push(sum / count);
        }
        out.near = vec![Vec::new(); out.area.len()];
        for &v in &best.1 {
            for &o in self.near(v) {
                let (a, b) = (patch[v as usize], patch[o as usize]);
                if a != b && !out.near[a as usize].contains(&b) {
                    out.near[a as usize].push(b);
                }
            }
        }
        out
    }

    /// The cuts that take a figure apart at its joints: shoulders, hips and
    /// neck, or whatever it has for limbs.
    /// None when stopped before it is done.
    pub fn limbs(&self, cancel: Option<&CancelToken>) -> Vec<Ring> {
        let going = || !cancel.is_some_and(CancelToken::is_cancelled);
        let patches = self.patches();
        let n = patches.area.len();
        if n < 200 {
            return Vec::new();
        }
        let whole: f32 = patches.area.iter().sum();
        let seeds = patches.spread_out();
        // Rings from all over, each pushed in to where its limb ends.
        let ends: Vec<Slid> = seeds
            .par_iter()
            .filter(|_| going())
            .flat_map_iter(|&p| self.push(patches.middle[p as usize], whole))
            .collect();
        // Those that end up together are one joint.
        let mut joints: Vec<(usize, Slid)> = Vec::new();
        for end in ends {
            let vote = if end.last { 2 } else { 1 };
            match joints.iter_mut().find(|(_, j)| {
                j.at.distance(end.at) < (j.long + end.long) / PI * 0.4 && j.way.dot(end.way) > 0.3
            }) {
                Some((count, j)) => {
                    *count += vote;
                    // The one that came the furthest knows the limb best.
                    if end.came > j.came {
                        *j = end;
                    }
                }
                None => joints.push((vote, end)),
            }
        }
        // The joints most rings come to are the figure's own.
        // Of two at one place, the tighter.
        let worth = |(count, j): &(usize, Slid)| *count as f32 / j.long.sqrt();
        joints.sort_by(|a, b| worth(b).total_cmp(&worth(a)));
        let most = joints.iter().map(|j| j.0).max().unwrap_or(0);
        let mut found: Vec<(bool, Vec<Ring>)> = joints
            .into_par_iter()
            .filter(|_| going())
            .filter(|(count, j)| *count >= 4.max(most / 20) && j.came > j.long / PI * 0.6)
            .filter_map(|(_, j)| {
                let (_, _, from, _) = self.bvh.closest_point(j.on, self.size)?;
                let ring = self.on_plane(j.at, j.way, from).ok()?;
                // Short and stout is a head: off at the neck. An arm or a
                // leg is narrow in many places, and comes off by the body.
                let (head, neck) = match self.reach(&ring) {
                    Some(reach) if reach < ring.across() * 2.6 => (true, self.at_neck(&ring, 0.88)),
                    // Held by its hair, perhaps: only a real pinch counts.
                    None => (false, self.at_neck(&ring, 0.6)),
                    _ => (false, None),
                };
                let head = head || neck.is_some();
                let ring = neck.unwrap_or(ring);
                // Along the crease, or flat if that runs into another cut.
                let mut ways: Vec<Ring> = self.into_crease(&ring, true).into_iter().collect();
                ways.push(ring);
                ways.retain(|r| roundness(r) > 0.45 && self.stands_out(r));
                (!ways.is_empty()).then_some((head, ways))
            })
            .collect();
        if !going() {
            return Vec::new();
        }
        // A neck is short: the shoulders make way for it.
        found.sort_by_key(|(head, _)| !head);
        self.choose(found.into_iter().map(|f| f.1).collect(), whole)
    }

    /// The neck near a ring, if there is one: tighter than the ring by far,
    /// and than what lies above and below it. A ring pushed down over a
    /// head loses hold where the jaw hangs over.
    fn at_neck(&self, ring: &Ring, pinch: f32) -> Option<Ring> {
        let rim: Vec<u32> = ring
            .crossed
            .iter()
            .map(|c| self.faces[c.face as usize][0])
            .collect();
        let mut band: Vec<u32> = self.within(&rim, ring.across() * 1.1).into_keys().collect();
        band.sort_unstable();
        let every = band.len().div_ceil(90).max(1);
        let limb = |r: &Ring| -> Option<f32> {
            let parting = self.part(std::slice::from_ref(r))?;
            let [a, b] = parting.sides[0];
            (a != b).then(|| parting.areas[a as usize].min(parting.areas[b as usize]))
        };
        let size = limb(ring);
        let mut tries: Vec<(f32, Vec3, Vec3, u32)> = band
            .par_iter()
            .step_by(every)
            .filter_map(|&v| {
                let p = self.corners[v as usize];
                let (normal, from, long) = self.plane_at(p)?;
                if long > ring.length() * pinch || long < ring.length() * 0.42 {
                    return None;
                }
                let f = |v: u32| (self.corners[v as usize] - p).dot(normal);
                let (line, _) = self.walk(f, from, f32::MAX)?;
                let middle = line.iter().sum::<Vec3>() / line.len() as f32;
                let wider = |way: f32| {
                    let off = normal * (way * long / PI * 0.5);
                    self.section(middle + off, normal, p + off, long * 4.0)
                        .is_none_or(|s| s.1 > long * 1.13)
                };
                (wider(1.0) && wider(-1.0)).then_some((long, p, normal, from))
            })
            .collect();
        tries.sort_by(|a, b| a.0.total_cmp(&b.0));
        tries.into_iter().take(12).find_map(|(_, p, normal, from)| {
            let way = if normal.dot(ring.frame.normal) < 0.0 {
                -normal
            } else {
                normal
            };
            let found = self.on_plane(p, way, from).ok()?;
            // It must take off much the same.
            let same = match (size, limb(&found)) {
                (Some(a), Some(b)) => b > a * 0.6 && b < a * 2.2,
                (None, None) => true,
                _ => false,
            };
            (same && way.dot(ring.frame.normal) > 0.3).then_some(found)
        })
    }

    /// How far what the ring takes off reaches out from it. None where it
    /// is held somewhere else as well.
    fn reach(&self, ring: &Ring) -> Option<f32> {
        let parting = self.part(std::slice::from_ref(ring))?;
        let [ahead, behind] = parting.sides[0];
        if ahead == behind {
            return None;
        }
        let area = |s: u32| parting.areas[s as usize];
        let limb = if area(ahead) < area(behind) {
            ahead
        } else {
            behind
        };
        let middle = ring.line.iter().sum::<Vec3>() / ring.line.len() as f32;
        let far = parting
            .part
            .par_iter()
            .zip(&self.faces)
            .filter(|(p, _)| **p == limb)
            .map(|(_, f)| {
                let p = self.corners[f[0] as usize];
                (p - middle).dot(ring.frame.normal).abs()
            })
            .reduce(|| 0.0, f32::max);
        Some(far)
    }

    /// Whether what the ring takes off reaches out further than the ring is
    /// wide: a slab cut from a head or a belly does not.
    fn stands_out(&self, ring: &Ring) -> bool {
        self.reach(ring)
            .is_none_or(|reach| reach > ring.across() * 0.95)
    }

    /// The flat section through `at` across `way`, on the side `on` lies:
    /// its middle, how long it is round, and a place on it.
    fn section(&self, at: Vec3, way: Vec3, on: Vec3, most: f32) -> Option<(Vec3, f32, Vec3)> {
        let out = on - at;
        let out = (out - way * out.dot(way)).try_normalize()?;
        let hit = self.bvh.raycast(at, out, self.size)?;
        let f = |v: u32| (self.corners[v as usize] - at).dot(way);
        let (line, _) = self.walk(f, hit.tri, most)?;
        let (mut sum, mut long) = (Vec3::ZERO, 0.0);
        for (i, a) in line.iter().enumerate() {
            let b = line[(i + 1) % line.len()];
            let l = a.distance(b);
            sum += (*a + b) * (0.5 * l);
            long += l;
        }
        Some((sum / long, long, hit.point))
    }

    /// Pushes a ring at `p` along its limb both ways, each to the last
    /// place before it widens into something. Nothing where there is no
    /// limb, or where it ends.
    fn push(&self, p: Vec3, whole: f32) -> Vec<Slid> {
        let start = || {
            let (_, p, _, _) = self.bvh.closest_point(p, self.size)?;
            let (normal, from, long) = self.plane_at(p)?;
            let f = |v: u32| (self.corners[v as usize] - p).dot(normal);
            let (line, _) = self.walk(f, from, f32::MAX)?;
            Some(Slid {
                at: line.iter().sum::<Vec3>() / line.len() as f32,
                way: normal,
                on: p,
                long,
                came: 0.0,
                last: true,
            })
        };
        let Some(start) = start() else {
            return Vec::new();
        };
        // A ring round the body itself, or round a wrinkle.
        let girth = whole.sqrt();
        if start.long > girth * 0.75 || start.long < girth * 0.05 {
            return Vec::new();
        }
        let back = Slid {
            way: -start.way,
            ..start
        };
        [start, back]
            .into_iter()
            .flat_map(|s| self.slide(s, girth))
            .filter(|s| s.long < girth * 0.8)
            .collect()
    }

    /// The next place along the limb, where a ring is shortest.
    fn onward(&self, now: &Slid) -> Option<Slid> {
        let step = (now.long / PI * 0.16).max(self.size * 0.004);
        let at = now.at - now.way * step;
        let on = now.on - now.way * step;
        let look = |way: Vec3| self.section(at, way, on, now.long * 2.5);
        let mut best = look(now.way).map(|s| (s, now.way));
        for lean in [14f32, 6.0] {
            let mid = best.map_or(now.way, |b| b.1);
            let (u, v) = mid.any_orthonormal_pair();
            for d in [u, -u, v, -v] {
                let way = (mid + d * lean.to_radians().tan()).normalize();
                if way.dot(now.way) < 0.85 {
                    continue;
                }
                if let Some(s) = look(way)
                    && best.is_none_or(|b| s.1 < b.0.1 * 0.985)
                {
                    best = Some((s, way));
                }
            }
        }
        let ((middle, long, on), way) = best?;
        // It must still be round the same thing.
        (middle.distance(at) < now.long / PI * 0.5).then_some(Slid {
            at: middle,
            way,
            on,
            long,
            came: now.came + step,
            last: true,
        })
    }

    /// The last place before a ring widens into the body, and those before
    /// any cuffs on the way: it may have been the body after all.
    fn slide(&self, start: Slid, girth: f32) -> Vec<Slid> {
        let mut out = Vec::new();
        let mut now = start;
        let mut lengths = vec![now.long];
        let mut path = vec![now];
        let mut widest = now.long;
        while lengths.len() < 110 {
            let Some(next) = self.onward(&now) else {
                // Lost all at once: into the body, unless it was running
                // out.
                if now.long > widest * 0.5 {
                    out.extend(joint(&path));
                }
                return out;
            };
            let recent = &lengths[lengths.len().saturating_sub(5)..];
            let usual = recent.iter().sum::<f32>() / recent.len() as f32;
            // Off the end of the limb.
            if next.long < widest * 0.3 {
                return out;
            }
            if next.long <= usual * 1.25 {
                widest = widest.max(next.long);
                lengths.push(next.long);
                now = next;
                path.push(now);
                continue;
            }
            // Wider at a stroke: a cuff or a hem, if the limb goes on much
            // the same past it, or else the body.
            out.extend(joint(&path).map(|j| Slid { last: false, ..j }));
            let Some(past) = self.over_cuff(next, usual, girth) else {
                if let Some(end) = out.last_mut()
                    && now.came - end.came < now.long / PI
                {
                    end.last = true;
                }
                return out;
            };
            widest = widest.max(past.long);
            lengths = vec![past.long];
            now = past;
            path.push(now);
        }
        out
    }

    /// Where a ring is once well past a cuff at `from`. None when it is the
    /// body that widens.
    fn over_cuff(&self, from: Slid, usual: f32, girth: f32) -> Option<Slid> {
        let mut now = from;
        let mut seen = vec![from.long];
        while now.came - from.came < usual / PI * 0.9 {
            // Loose shorts are wider by far than the leg in them, but not as
            // wide as a body.
            let most = if now.long < girth * 0.33 { 2.2 } else { 1.6 };
            if now.long > usual * most {
                return None;
            }
            now = self.onward(&now)?;
            seen.push(now.long);
        }
        // Past the cuff itself it keeps to one width.
        let rest = &seen[seen.len() / 3..];
        let low = rest.iter().copied().fold(f32::MAX, f32::min);
        let high = rest.iter().copied().fold(0.0, f32::max);
        (high < low * 1.22).then_some(now)
    }

    /// The cuts that take the most limbs off one body. A ring round the
    /// waist gathers those of both legs and keeps out the hips, so it is
    /// tried without each of the widest too.
    fn choose(&self, found: Vec<Vec<Ring>>, whole: f32) -> Vec<Ring> {
        let mut wide: Vec<usize> = (0..found.len()).collect();
        wide.sort_by(|&a, &b| found[b][0].across().total_cmp(&found[a][0].across()));
        std::iter::once(None)
            .chain(wide.into_iter().take(8).map(Some))
            .collect::<Vec<_>>()
            .into_par_iter()
            .map(|skip| self.choose_without(&found, skip, whole))
            // The first of the best.
            .reduce(Vec::new, |a, b| if b.len() > a.len() { b } else { a })
    }

    /// The cuts that each take a limb off one and the same body: not ones
    /// that cross, further out on a limb already cut, or through the body.
    fn choose_without(&self, found: &[Vec<Ring>], skip: Option<usize>, whole: f32) -> Vec<Ring> {
        let middle = |r: &Ring| r.line.iter().sum::<Vec3>() / r.line.len() as f32;
        let mut taken: std::collections::HashSet<u32> = Default::default();
        let mut out: Vec<Ring> = Vec::new();
        for (i, ways) in found.iter().enumerate() {
            if Some(i) == skip || out.len() >= 20 {
                continue;
            }
            let free = ways.iter().find(|ring| {
                let beside = out.iter().any(|r| {
                    middle(r).distance(middle(ring)) < ring.across().min(r.across()) * 0.35
                });
                !beside && !ring.crossed.iter().any(|c| taken.contains(&c.face))
            });
            if let Some(ring) = free {
                taken.extend(ring.crossed.iter().map(|c| c.face));
                out.push(ring.clone());
            }
        }
        // The body, and how many cuts take a good piece off it.
        let hub = |rings: &[Ring]| -> (usize, u32) {
            let Some(p) = self.part(rings) else {
                return (0, NONE);
            };
            let mut count: std::collections::HashMap<u32, usize> = Default::default();
            for [a, b] in &p.sides {
                let good = |s: u32| p.areas[s as usize] > whole * 0.02;
                if a != b && good(*a) && good(*b) {
                    *count.entry(*a).or_default() += 1;
                    *count.entry(*b).or_default() += 1;
                }
            }
            count
                .into_iter()
                .max_by(|x, y| {
                    let area = |s: u32| p.areas[s as usize];
                    x.1.cmp(&y.1).then(area(x.0).total_cmp(&area(y.0)))
                })
                .map_or((0, NONE), |(s, n)| (n, s))
        };
        // Leave out any whose going gives the body more limbs, then those
        // that do not touch it.
        loop {
            let now = hub(&out).0;
            let better = (0..out.len())
                .into_par_iter()
                .map(|k| {
                    let mut less = out.clone();
                    less.remove(k);
                    (hub(&less).0, k)
                })
                .max();
            match better {
                Some((n, k)) if n > now => {
                    out.remove(k);
                }
                _ => break,
            }
        }
        loop {
            let (_, body) = hub(&out);
            let Some(p) = self.part(&out) else {
                break;
            };
            let stray = p.sides.iter().rposition(|[a, b]| {
                let good = |s: u32| p.areas[s as usize] > whole * 0.02;
                a == b || (*a != body && *b != body) || !good(*a) || !good(*b)
            });
            match stray {
                Some(k) => {
                    out.remove(k);
                }
                None => break,
            }
        }
        self.free(&mut out);
        out
    }
}

/// A ring pushed in as far as it goes.
#[derive(Clone, Copy, Debug)]
struct Slid {
    at: Vec3,
    /// Out along the limb.
    way: Vec3,
    /// A place on it.
    on: Vec3,
    long: f32,
    /// How far it was pushed.
    came: f32,
    /// Where it stopped, not a cuff on the way.
    last: bool,
}

/// Where along the last of its way a ring best takes the limb off: at the
/// end, or a little before it where the limb has a neck. None when it only
/// ever widened, like one pushed down over a head: that is no limb.
fn joint(path: &[Slid]) -> Option<Slid> {
    let end = path.last()?;
    let across = end.long / PI;
    let first = path.iter().position(|s| end.came - s.came < across * 1.2)?;
    let (k, least) = path
        .iter()
        .enumerate()
        .skip(first)
        .min_by(|a, b| a.1.long.total_cmp(&b.1.long))?;
    let narrow = least.long < end.long * 0.8;
    // A neck is wider again further out.
    let before = path[..k]
        .iter()
        .rev()
        .take_while(|s| least.came - s.came < across * 1.5);
    let neck = before.map(|s| s.long).fold(0.0, f32::max) > least.long * 1.2;
    match (narrow, neck) {
        (true, true) => Some(*least),
        (true, false) if end.long > least.long * 1.75 => None,
        _ => Some(*end),
    }
}

/// One for a circle, less for a flat fold of cloth.
fn roundness(ring: &Ring) -> f32 {
    let area: f32 = ring
        .sheet
        .tris
        .iter()
        .map(|t| {
            let [a, b, c] = t.map(|i| ring.sheet.points[i as usize]);
            (b - a).perp_dot(c - a).abs() * 0.5
        })
        .sum();
    let long = ring.length();
    4.0 * PI * area / (long * long)
}

impl Patches {
    /// Places spread evenly over the surface.
    fn spread_out(&self) -> Vec<u32> {
        let n = self.area.len();
        let mut far = vec![f32::MAX; n];
        let mut places = Vec::with_capacity(MARKS);
        let mut next = 0u32;
        for _ in 0..MARKS {
            places.push(next);
            // Nearer to this one than to any before.
            let mut queue = BinaryHeap::from([(std::cmp::Reverse(0u64), next)]);
            far[next as usize] = 0.0;
            while let Some((std::cmp::Reverse(key), p)) = queue.pop() {
                let d = far[p as usize];
                if key > (d * 1e4) as u64 {
                    continue;
                }
                for &o in &self.near[p as usize] {
                    let next = d + self.middle[p as usize].distance(self.middle[o as usize]);
                    if next < far[o as usize] {
                        far[o as usize] = next;
                        queue.push((std::cmp::Reverse((next * 1e4) as u64), o));
                    }
                }
            }
            next = (0..n)
                .max_by(|&a, &b| far[a].total_cmp(&far[b]))
                .unwrap_or(0) as u32;
        }
        places
    }
}
