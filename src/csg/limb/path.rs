//! Lines on the surface of a model: the easiest way from place to place,
//! where creases are easy going and ridges are hard, and the way round a
//! limb that keeps to them.

use super::{NONE, Ring, RingError, Tracer, closed_length};
use glam::Vec3;
use rayon::prelude::*;
use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};
use std::f32::consts::PI;

#[derive(PartialEq)]
struct Step(f32, u32);
impl Eq for Step {}
impl PartialOrd for Step {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Step {
    fn cmp(&self, other: &Self) -> Ordering {
        other.0.total_cmp(&self.0).then(other.1.cmp(&self.1))
    }
}

impl Tracer {
    /// Works out which corners lie in a crease and which on a ridge: how
    /// far the surface round each rises above it, over a small reach.
    pub(super) fn find_creases(&mut self) {
        let n = self.corners.len();
        let count = self.links.len().max(1);
        let edge = (0..n)
            .into_par_iter()
            .map(|v| {
                self.near(v as u32)
                    .iter()
                    .map(|&o| self.corners[v].distance(self.corners[o as usize]))
                    .sum::<f32>()
            })
            .sum::<f32>()
            / count as f32;
        let reach = self.size * 0.006;
        let rounds = ((reach / edge.max(1e-6)).powi(2) as usize).clamp(4, 60);
        let mut smooth = self.corners.clone();
        for _ in 0..rounds {
            smooth = (0..n)
                .into_par_iter()
                .map(|v| {
                    let near = self.near(v as u32);
                    if near.is_empty() {
                        return smooth[v];
                    }
                    let sum: Vec3 = near.iter().map(|&o| smooth[o as usize]).sum();
                    (smooth[v] + sum / near.len() as f32) * 0.5
                })
                .collect();
        }
        self.crease = (0..n)
            .into_par_iter()
            .map(|v| ((smooth[v] - self.corners[v]).dot(self.normals[v]) / reach).clamp(-1.0, 1.0))
            .collect();
    }

    pub(super) fn near(&self, v: u32) -> &[u32] {
        &self.links[self.starts[v as usize] as usize..self.starts[v as usize + 1] as usize]
    }

    /// How hard the going is at a corner: easy in a crease.
    fn going(&self, v: u32) -> f32 {
        let c = self.crease[v as usize];
        if c > 0.0 {
            1.0 / (1.0 + 14.0 * c)
        } else {
            1.0 - 5.0 * c
        }
    }

    fn nearest_corner(&self, p: Vec3) -> Option<u32> {
        let (_, _, face, _) = self.bvh.closest_point(p, self.size)?;
        self.faces[face as usize].into_iter().min_by(|&a, &b| {
            let d = |v: u32| self.corners[v as usize].distance_squared(p);
            d(a).total_cmp(&d(b))
        })
    }

    /// The easiest way from `from` to `to` over edges `open` lets through,
    /// unless it costs more than `most`.
    fn way(
        &self,
        from: u32,
        to: u32,
        most: f32,
        cost: &(impl Fn(u32, u32) -> f32 + Sync),
    ) -> Option<(f32, Vec<u32>)> {
        let mut far: HashMap<u32, (f32, u32), Quick> = HashMap::default();
        let mut queue = BinaryHeap::from([Step(0.0, from)]);
        far.insert(from, (0.0, NONE));
        while let Some(Step(d, v)) = queue.pop() {
            if v == to {
                let mut out = vec![to];
                let mut at = to;
                while let Some(&(_, back)) = far.get(&at)
                    && back != NONE
                {
                    out.push(back);
                    at = back;
                }
                out.reverse();
                return Some((d, out));
            }
            if d > far[&v].0 {
                continue;
            }
            for &o in self.near(v) {
                let next = d + cost(v, o);
                if next < most && far.get(&o).is_none_or(|f| next < f.0) {
                    far.insert(o, (next, v));
                    queue.push(Step(next, o));
                }
            }
        }
        None
    }

    fn step(&self, a: u32, b: u32) -> f32 {
        let long = self.corners[a as usize].distance(self.corners[b as usize]);
        long * (self.going(a) + self.going(b)) * 0.5
    }

    /// What a line through some faces costs to go along.
    fn hardship(&self, line: &[Vec3], crossed: &[super::Crossed]) -> f32 {
        (0..line.len())
            .map(|i| {
                let j = (i + 1) % line.len();
                let face = self.faces[crossed[j].face as usize];
                let going: f32 = face.iter().map(|&v| self.going(v)).sum();
                line[i].distance(line[j]) * going / 3.0
            })
            .sum()
    }

    /// The straight way over the surface from `a` to `b`, and its cost.
    fn straight(&self, a: Vec3, b: Vec3) -> Option<(f32, Vec<Vec3>)> {
        let (_, _, from, up) = self.bvh.closest_point(a, self.size)?;
        let (_, _, to, down) = self.bvh.closest_point(b, self.size)?;
        if from == to {
            return Some((0.0, Vec::new()));
        }
        let across = (b - a).cross(up + down).try_normalize()?;
        let h = |v: u32| (self.corners[v as usize] - a).dot(across);
        let most = a.distance(b) * 2.5;
        let mut best: Option<(f32, Vec<Vec3>)> = None;
        // Out of the first face by either edge.
        for first in 0..2 {
            let (mut t, mut came) = (from, usize::MAX);
            let (mut line, mut cost, mut long) = (Vec::new(), 0.0, 0.0);
            let mut last = a;
            let done = loop {
                let face = self.faces[t as usize];
                let hs = face.map(h);
                let mut outs =
                    (0..3).filter(|&k| k != came && (hs[k] > 0.0) != (hs[(k + 1) % 3] > 0.0));
                let k = if t == from {
                    outs.nth(first)
                } else {
                    outs.next()
                };
                let Some(k) = k else {
                    break false;
                };
                let (p, q) = (face[k], face[(k + 1) % 3]);
                let [pp, pq] = [p, q].map(|v| self.corners[v as usize]);
                let at = pp.lerp(pq, hs[k] / (hs[k] - hs[(k + 1) % 3]));
                let step = at.distance(last);
                cost += step * (self.going(p) + self.going(q)) * 0.5;
                long += step;
                if long > most {
                    break false;
                }
                line.push(at);
                last = at;
                let next = self.over[t as usize][k];
                if next == NONE {
                    break false;
                }
                if next == to {
                    break true;
                }
                let there = self.faces[next as usize];
                let Some(k) = (0..3).find(|&k| {
                    let e = (there[k], there[(k + 1) % 3]);
                    e == (q, p) || e == (p, q)
                }) else {
                    break false;
                };
                (t, came) = (next, k);
            };
            if done && best.as_ref().is_none_or(|x| cost < x.0) {
                best = Some((cost, line));
            }
        }
        best
    }

    /// Everything within `most` of `from` over the surface, and how far.
    pub(super) fn within(&self, from: &[u32], most: f32) -> HashMap<u32, f32, Quick> {
        let mut far: HashMap<u32, f32, Quick> = HashMap::default();
        let mut queue = BinaryHeap::new();
        for &v in from {
            far.insert(v, 0.0);
            queue.push(Step(0.0, v));
        }
        while let Some(Step(d, v)) = queue.pop() {
            if d > far[&v] {
                continue;
            }
            for &o in self.near(v) {
                let next = d + self.corners[v as usize].distance(self.corners[o as usize]);
                if next < most && far.get(&o).is_none_or(|f| next < *f) {
                    far.insert(o, next);
                    queue.push(Step(next, o));
                }
            }
        }
        far
    }

    /// The cut along the easiest way through `nodes`, in turn and back to
    /// the first.
    pub fn through(&self, nodes: &[Vec3]) -> Result<Ring, RingError> {
        if nodes.len() < 3 {
            return Err(RingError::Few);
        }
        let ends: Vec<u32> = nodes
            .iter()
            .map(|p| self.nearest_corner(*p))
            .collect::<Option<_>>()
            .ok_or(RingError::Open)?;
        let legs: Vec<Option<Vec<Vec3>>> = (0..nodes.len())
            .into_par_iter()
            .map(|i| {
                let (a, b) = (ends[i], ends[(i + 1) % ends.len()]);
                if a == b {
                    return Some(Vec::new());
                }
                // Straight on, unless there is a crease to go along.
                let straight = self.straight(nodes[i], nodes[(i + 1) % ends.len()]);
                let most = straight.as_ref().map_or(f32::MAX, |s| s.0 * 0.85);
                match self.way(a, b, most, &|a, b| self.step(a, b)) {
                    Some((_, way)) => Some(
                        way[1..way.len() - 1]
                            .iter()
                            .map(|&v| self.corners[v as usize])
                            .collect(),
                    ),
                    None => straight.map(|s| s.1),
                }
            })
            .collect();
        let mut line: Vec<(Vec3, bool)> = Vec::new();
        for (node, leg) in nodes.iter().zip(legs) {
            let leg = leg.ok_or(RingError::Apart)?;
            line.push((*node, true));
            line.extend(leg.into_iter().map(|p| (p, false)));
        }
        self.along(line).or_else(|err| {
            // From corner to corner instead, all the way.
            let mut round = Vec::new();
            for i in 0..ends.len() {
                let (a, b) = (ends[i], ends[(i + 1) % ends.len()]);
                let (_, way) = self
                    .way(a, b, f32::MAX, &|a, b| self.step(a, b))
                    .ok_or(err)?;
                round.extend(&way[..way.len() - 1]);
            }
            self.beside(&round).ok_or(err)
        })
    }

    /// The cut right beside a closed line of corners. This one cannot lose
    /// the line: which side each corner next to it is on comes from going
    /// round every corner of the line, not from how things lie.
    fn beside(&self, way: &[u32]) -> Option<Ring> {
        // Where it comes back to a corner, the way there and back goes.
        let mut line: Vec<u32> = Vec::with_capacity(way.len());
        for &v in way {
            match line.iter().position(|&o| o == v) {
                Some(at) if line.len() - at < way.len() / 2 => line.truncate(at + 1),
                Some(_) => return None,
                None => line.push(v),
            }
        }
        let n = line.len();
        if n < 3 {
            return None;
        }
        let points: Vec<Vec3> = line.iter().map(|&v| self.corners[v as usize]).collect();
        let on: std::collections::HashSet<u32> = line.iter().copied().collect();
        let mut right: std::collections::HashSet<u32> = Default::default();
        let mut start = None;
        for i in 0..n {
            let (last, v, next) = (line[(i + n - 1) % n], line[i], line[(i + 1) % n]);
            // Round the corner to the right, from where the line came.
            let first = self.face_from(v, last)?;
            let (mut face, mut turns) = (first, 0);
            loop {
                let k = self.faces[face as usize].iter().position(|&c| c == v)?;
                let side = self.faces[face as usize][(k + 2) % 3];
                if side == next {
                    break;
                }
                if !on.contains(&side) {
                    right.insert(side);
                    start = start.or(Some(face));
                }
                face = self.over[face as usize][(k + 2) % 3];
                turns += 1;
                if face == NONE || turns > 200 {
                    return None;
                }
            }
        }
        // Nearer the line than halfway, so it stays in a tight crease.
        let f = |v: u32| if right.contains(&v) { -1.0 } else { 0.5 };
        let (round, crossed) = self.walk(f, start?, f32::MAX)?;
        let whole = closed_length(&points);
        (closed_length(&round) > whole * 0.5)
            .then(|| self.ring_of(round, crossed, super::newell(&points)).ok())
            .flatten()
    }

    /// The face that lies to the left of the edge from `v` to `to`.
    fn face_from(&self, v: u32, to: u32) -> Option<u32> {
        let first = self.home[v as usize];
        let (mut face, mut turns) = (first, 0);
        loop {
            let t = self.faces[face as usize];
            let k = t.iter().position(|&c| c == v)?;
            if t[(k + 1) % 3] == to {
                return Some(face);
            }
            face = self.over[face as usize][(k + 2) % 3];
            turns += 1;
            if face == NONE || face == first || turns > 200 {
                return None;
            }
        }
    }

    /// The cut along a closed line of corners, ironed smooth.
    fn along(&self, line: Vec<(Vec3, bool)>) -> Result<Ring, RingError> {
        let raw: Vec<Vec3> = line.iter().map(|p| p.0).collect();
        let smooth = self.iron(line);
        // Where ironing took it off the way it came, as it was.
        self.follow(&smooth).or_else(|_| self.follow(&raw))
    }

    /// Takes the zigzag out of a line over corners, keeping it on the
    /// surface and on the places held.
    fn iron(&self, line: Vec<(Vec3, bool)>) -> Vec<Vec3> {
        let (mut p, held): (Vec<Vec3>, Vec<bool>) = line.into_iter().unzip();
        let n = p.len();
        if n < 5 {
            return p;
        }
        for round in 0..14 {
            // Forward, then a little back, so it does not shrink.
            let pull = if round % 2 == 0 { 0.6 } else { -0.35 };
            p = (0..n)
                .map(|i| {
                    if held[i] {
                        return p[i];
                    }
                    let mid = (p[(i + n - 1) % n] + p[(i + 1) % n]) * 0.5;
                    p[i] + (mid - p[i]) * pull
                })
                .collect();
        }
        let back = self.size * 0.03;
        p.par_iter()
            .map(|q| self.bvh.closest_point(*q, back).map_or(*q, |hit| hit.1))
            .collect()
    }

    /// The narrowest way round near `p`, along the creases there.
    pub fn wrap(&self, p: Vec3) -> Result<Ring, RingError> {
        let start = self.nearest_corner(p).ok_or(RingError::Open)?;
        // A click a little off the limb still means the limb: look round it.
        let reach = self.size * 0.045;
        let round = self.within(&[start], reach);
        let mut tries: Vec<(f32, Vec3)> = vec![(0.0, p)];
        for part in [0.45, 0.95] {
            let mut ring: Vec<(f32, Vec3)> = round
                .iter()
                .filter(|(_, d)| (**d / reach - part).abs() < 0.05)
                .map(|(v, d)| (*d, self.corners[*v as usize]))
                .collect();
            ring.sort_by(|a, b| a.1.x.total_cmp(&b.1.x).then(a.1.y.total_cmp(&b.1.y)));
            for _ in 0..7 {
                // The one furthest from those taken.
                let next = ring.iter().copied().max_by(|a, b| {
                    let gap = |q: Vec3| {
                        tries
                            .iter()
                            .map(|t| t.1.distance(q))
                            .fold(f32::MAX, f32::min)
                    };
                    gap(a.1).total_cmp(&gap(b.1))
                });
                tries.extend(next);
            }
        }
        let best = tries
            .into_par_iter()
            .filter_map(|(off, q)| Some((self.plane_at(q)?.2 + off * 1.5, q)))
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|x| x.1)
            .ok_or(RingError::Open)?;
        let best = self.plane_ring(best)?;
        Ok(self.into_crease(&best, false).unwrap_or(best))
    }

    /// The easiest way round the same limb near `ring`. `inward` keeps to
    /// the body's side of it, behind its normal.
    pub(super) fn into_crease(&self, ring: &Ring, inward: bool) -> Option<Ring> {
        let frees = |r: &Ring| {
            self.part(std::slice::from_ref(r))
                .is_some_and(|p| p.sides[0][0] != p.sides[0][1])
        };
        let free = frees(ring);
        // A chin that touches the collar makes a bridge: a line behind it
        // would leave the head on. Then look closer by.
        let first = if inward { 0.9 } else { 0.6 };
        [first, 0.4, 0.22].into_iter().find_map(|reach| {
            self.crease_within(ring, inward, reach)
                .filter(|r| !free || frees(r))
        })
    }

    fn crease_within(&self, ring: &Ring, inward: bool, reach: f32) -> Option<Ring> {
        let across = ring.across();
        let middle = ring.line.iter().sum::<Vec3>() / ring.line.len() as f32;
        let rim: Vec<u32> = ring
            .crossed
            .iter()
            .flat_map(|c| self.faces[c.face as usize])
            .collect();
        let band = self.within(&rim, across * reach);
        // A seam along the limb, for a way round to cross just once.
        let out = ring.line[0] - middle;
        let n = ring.frame.normal;
        let out = (out - n * out.dot(n)).try_normalize()?;
        let side = n.cross(out);
        let seam = |a: u32, b: u32| {
            let [p, q] = [a, b].map(|v| self.corners[v as usize] - middle);
            let (s, t) = (p.dot(side), q.dot(side));
            (s >= 0.0) != (t >= 0.0) && p.lerp(q, s / (s - t)).dot(out) > 0.0
        };
        let cost = |a: u32, b: u32| {
            let Some(off) = band.get(&b) else {
                return f32::INFINITY;
            };
            if seam(a, b) {
                return f32::INFINITY;
            }
            // Pushed in along a limb, it must not go back out: a mouth is a
            // crease too.
            let out = (self.corners[b as usize] - middle).dot(n) / across;
            let drift = match (inward, out > 0.0) {
                (true, true) => 40.0 * out * out + 2.0 * off / across,
                (true, false) => 0.35 * off / across,
                _ => 0.9 * off / across,
            };
            self.step(a, b) * (1.0 + drift)
        };
        let mut gates: Vec<(u32, u32)> = band
            .keys()
            .filter(|&&v| (self.corners[v as usize] - middle).dot(side) >= 0.0)
            .flat_map(|&v| self.near(v).iter().map(move |&o| (v, o)))
            .filter(|&(v, o)| band.contains_key(&o) && seam(v, o))
            .collect();
        gates.sort_unstable();
        gates.dedup_by_key(|g| g.0);
        // Every few of a fine mesh are as good as all.
        let skip = gates.len().div_ceil(72);
        let most = std::sync::Mutex::new(f32::MAX);
        let (_, way) = gates
            .par_iter()
            .step_by(skip.max(1))
            .filter_map(|&(a, b)| {
                let limit = most.lock().map_or(f32::MAX, |m| *m);
                let found = self.way(a, b, limit, &cost)?;
                if let Ok(mut m) = most.lock() {
                    *m = m.min(found.0);
                }
                Some(found)
            })
            .min_by(|a, b| a.0.total_cmp(&b.0))?;
        // Worth it only where there is a crease to go along: a line over
        // corners is never as straight as the flat cut.
        let cost: f32 = way
            .iter()
            .zip(way.iter().skip(1))
            .map(|(&a, &b)| self.step(a, b))
            .sum();
        if cost > self.hardship(&ring.line, &ring.crossed) * 0.96 {
            return None;
        }
        let line = way
            .iter()
            .map(|&v| (self.corners[v as usize], false))
            .collect();
        let long: f32 = way
            .iter()
            .zip(way.iter().skip(1))
            .map(|(&a, &b)| self.corners[a as usize].distance(self.corners[b as usize]))
            .sum();
        // Smooth, if that is still all of it.
        let found = self
            .along(line)
            .ok()
            .filter(|r| r.length() > long * 0.6)
            .or_else(|| self.beside(&way))?;
        // It must still be the same limb.
        (found.length() < ring.length() * 1.7 && found.length() > ring.length() * 0.45)
            .then_some(found)
    }

    /// The order that goes round once: as given, or by where each lies
    /// round the middle, whichever is shorter.
    pub fn in_order(&self, nodes: &[Vec3]) -> Vec<Vec3> {
        if nodes.len() < 4 {
            return nodes.to_vec();
        }
        let n = nodes.len() as f32;
        let middle = nodes.iter().sum::<Vec3>() / n;
        let axis = super::flattest(nodes);
        let (u, v) = axis.any_orthonormal_pair();
        let mut round = nodes.to_vec();
        let angle = |p: &Vec3| {
            let d = *p - middle;
            d.dot(v).atan2(d.dot(u)).rem_euclid(2.0 * PI)
        };
        round.sort_by(|a, b| angle(a).total_cmp(&angle(b)));
        if closed_length(&round) < closed_length(nodes) * 0.98 {
            round
        } else {
            nodes.to_vec()
        }
    }
}

/// A quick hash for corner numbers.
#[derive(Clone, Copy, Default)]
pub(super) struct Mix(u64);
impl std::hash::Hasher for Mix {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.write_u32(u32::from(*b));
        }
    }
    fn write_u32(&mut self, v: u32) {
        self.0 = (self.0 ^ u64::from(v)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        self.0 ^= self.0 >> 29;
    }
}
pub(super) type Quick = std::hash::BuildHasherDefault<Mix>;
