//! DragonFruit's scenes (`.voxl`): opened with their models, plates and
//! supports, and written for it to open.
//!
//! A scene is a container of chunks. After `VOXL`, a version (2, or 3 when
//! models share a mesh) and the number of chunks comes a directory of them:
//! a four-letter tag, an index, whether zlib packs it, where it starts and
//! its size packed and whole. `MODL` lists the models as JSON, and each
//! one's mesh is the `MESH` chunk of its place in the list, or of its
//! `chunkIndex`. `SCNE` names the plates, `SUPP` holds the supports, `META`
//! the printer and `EXTD` where on a plate positions are measured from.
//!
//! Written from DragonFruit's own description of the format and the reading
//! rules of SoulCrafted's `sc-voxl` (Apache-2.0). Lengths are millimetres.

use crate::catalog;
use crate::mesh::{self, Mesh};
use crate::plate::{PlateBody, PlateData};
use crate::printer::Machine;
use crate::scene::{Document, InfillPattern, VolumeKind};
use crate::supports::rod;
use anyhow::{Context, Result, ensure};
use glam::{EulerRot, Mat3, Quat, Vec3};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::Path;

/// The most one chunk, and all of them, may unpack to.
const MOST_CHUNK: u64 = 2 << 30;
const MOST_TOTAL: u64 = 4 << 30;
const MOST_CHUNKS: u32 = 10_000;
const HEADER: usize = 16;
const ENTRY: usize = 20;
/// How many sides a round support part has.
const SIDES: usize = 16;

/// A scene, ready to put in place of the plates on screen.
pub struct Opened {
    /// Its settings are the defaults: a scene has none of its own.
    pub plate: PlateData,
    /// The printer it was made for, and whether Amber knows it.
    pub printer: Option<String>,
    pub known: bool,
    /// What a person should know about how it came in.
    pub notes: Vec<String>,
}

pub fn read(path: &Path, current: Machine) -> Result<Opened> {
    let data = std::fs::read(path).with_context(|| format!("could not read {}", path.display()))?;
    read_bytes(&data, current)
}

/// Whether a file's name says it is a scene.
pub fn is_scene(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("voxl"))
}

// ---------------------------------------------------------------------------
// The container

struct Chunk {
    tag: [u8; 4],
    index: u16,
    packed: bool,
    from: usize,
    stored: usize,
    whole: u64,
}

struct Container<'a> {
    data: &'a [u8],
    chunks: Vec<Chunk>,
    /// Whether models may name another's mesh.
    shares: bool,
    left: u64,
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

impl<'a> Container<'a> {
    fn open(data: &'a [u8]) -> Result<Container<'a>> {
        ensure!(
            data.first() != Some(&b'{'),
            "a scene from before DragonFruit's first release, which DragonFruit no longer opens either"
        );
        ensure!(data.starts_with(b"VOXL"), "not a DragonFruit scene");
        ensure!(data.len() >= HEADER, "the scene is cut short");
        let version = u16_at(data, 4);
        ensure!(version >= 2, "an obsolete scene, version {version}");
        ensure!(
            version <= 3,
            "a scene from a newer DragonFruit (version {version}) · Amber reads up to version 3"
        );
        let count = u32_at(data, 8);
        ensure!(count <= MOST_CHUNKS, "the scene claims {count} parts");
        let end = HEADER + count as usize * ENTRY;
        ensure!(end <= data.len(), "the scene is cut short");
        let mut chunks = Vec::with_capacity(count as usize);
        for e in data[HEADER..end].chunks_exact(ENTRY) {
            let how = u16_at(e, 6);
            ensure!(how <= 1, "a part of the scene is packed in an unknown way");
            chunks.push(Chunk {
                tag: [e[0], e[1], e[2], e[3]],
                index: u16_at(e, 4),
                packed: how == 1,
                from: u32_at(e, 8) as usize,
                stored: u32_at(e, 12) as usize,
                whole: u64::from(u32_at(e, 16)),
            });
        }
        Ok(Container {
            data,
            chunks,
            shares: version >= 3,
            left: MOST_TOTAL,
        })
    }

    /// A chunk's bytes, or `None` when the scene has no such chunk.
    fn chunk(&mut self, tag: &[u8; 4], index: u16) -> Result<Option<Vec<u8>>> {
        let named = |c: &&Chunk| c.tag == *tag && c.index == index;
        let Some(c) = self.chunks.iter().find(named) else {
            return Ok(None);
        };
        let name = || format!("{} {index}", String::from_utf8_lossy(tag));
        let stored = c
            .from
            .checked_add(c.stored)
            .and_then(|end| self.data.get(c.from..end))
            .with_context(|| format!("part {} of the scene is cut short", name()))?;
        ensure!(
            c.whole <= MOST_CHUNK.min(self.left),
            "part {} of the scene unpacks to {} bytes",
            name(),
            c.whole
        );
        let bytes = if c.packed {
            let mut out = Vec::with_capacity(c.whole.min(16 << 20) as usize);
            flate2::read::ZlibDecoder::new(stored)
                .take(c.whole + 1)
                .read_to_end(&mut out)
                .with_context(|| format!("part {} of the scene is damaged", name()))?;
            out
        } else {
            stored.to_vec()
        };
        ensure!(
            bytes.len() as u64 == c.whole,
            "part {} of the scene is not the size it says",
            name()
        );
        self.left -= c.whole;
        Ok(Some(bytes))
    }

    /// A chunk of JSON. One that is missing or not JSON reads as nothing.
    fn json(&mut self, tag: &[u8; 4]) -> Result<Value> {
        Ok(self
            .chunk(tag, 0)?
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or(Value::Null))
    }
}

// ---------------------------------------------------------------------------
// Reading

fn number(v: &Value) -> Option<f32> {
    v.as_f64().map(|n| n as f32).filter(|n| n.is_finite())
}

fn vec3(v: &Value) -> Option<Vec3> {
    Some(Vec3::new(
        number(&v["x"])?,
        number(&v["y"])?,
        number(&v["z"])?,
    ))
}

fn list(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}

/// Letters and digits alone, for names written this way or that.
fn plain(name: &str) -> String {
    name.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// Amber's printer for the one a scene names.
fn printer(meta: &Value) -> Option<&'static catalog::PrinterProfile> {
    let of = &meta["printer"]["printer"];
    let words: Vec<String> = ["officialPresetId", "id", "name"]
        .iter()
        .filter_map(|key| of[*key].as_str())
        .map(plain)
        .filter(|word| !word.is_empty())
        .collect();
    let all = catalog::all();
    let same = words.iter().find_map(|word| {
        all.iter().copied().find(|p| {
            plain(p.id) == *word
                || plain(p.name) == *word
                || plain(&format!("{} {}", p.vendor, p.name)) == *word
        })
    });
    // Or one whose name says more, or less, with a plate the same size:
    // "Saturn 4 Ultra" there is "Saturn 4 Ultra 12K" here.
    let volume = &of["buildVolumeMm"];
    let (w, d) = (number(&volume["width"]), number(&volume["depth"]));
    let fits = |p: &catalog::PrinterProfile| {
        w.is_some_and(|w| (w - p.size_x).abs() < 1.0)
            && d.is_some_and(|d| (d - p.size_y).abs() < 1.0)
    };
    same.or_else(|| {
        all.iter().copied().filter(|p| fits(p)).find(|p| {
            let id = plain(p.id);
            words
                .iter()
                .any(|word| word.len() > 5 && (id.contains(word) || word.contains(&id)))
        })
    })
}

struct Model {
    id: String,
    name: String,
    hidden: bool,
    /// Supports drawn as a model.
    props: bool,
    plate: usize,
    mesh: Mesh,
    /// Where its middle stands in the scene.
    at: Vec3,
    turn: Quat,
    scale: Vec3,
    hollow: Option<Value>,
}

pub fn read_bytes(data: &[u8], current: Machine) -> Result<Opened> {
    let mut file = Container::open(data)?;
    let meta = file.json(b"META")?;
    let scene = file.json(b"SCNE")?;
    let extra = file.json(b"EXTD")?;
    let supports = file.json(b"SUPP")?;
    let entries = file
        .chunk(b"MODL", 0)?
        .context("the scene lists no models")?;
    let entries: Value = serde_json::from_slice(&entries).context("the model list is damaged")?;

    let mut notes = Vec::new();
    let found = printer(&meta);
    let machine = found.map_or(current, Machine::from_profile);
    let printer_name = meta["printer"]["printer"]["name"]
        .as_str()
        .map(str::to_owned);

    let ids: Vec<&str> = list(&scene["plates"])
        .iter()
        .filter_map(|p| p["id"].as_str())
        .collect();
    let plate_of = |v: &Value| {
        v.as_str()
            .and_then(|id| ids.iter().position(|p| *p == id))
            .unwrap_or(0)
    };

    let mut models = Vec::new();
    let (mut lost, mut holes) = (0usize, 0usize);
    for (i, entry) in list(&entries)
        .iter()
        .enumerate()
        .take(usize::from(u16::MAX))
    {
        match model(&mut file, entry, i as u16, plate_of(&entry["plateId"]))? {
            Some(m) => models.push(m),
            None => lost += 1,
        }
        let changes = &entry["meshModifiers"];
        if changes["holePunchesBakedIntoGeometry"].as_bool() != Some(true) {
            holes += list(&changes["holePunches"]).len();
        }
    }
    ensure!(
        !models.is_empty(),
        "the scene holds no models Amber can read"
    );
    if lost > 0 {
        notes.push(format!("{lost} left out: no mesh in the file"));
    }
    if holes > 0 {
        notes.push(format!(
            "{holes} holes not cut in DragonFruit yet are left out"
        ));
    }

    // Positions are measured from the middle of the plate unless the scene
    // says from its front left corner.
    let corner = extra["plateOriginMode"].as_str() == Some("front_left");
    let size = Vec3::new(machine.size_x, machine.size_y, machine.size_z);
    let volume = &meta["printer"]["printer"]["buildVolumeMm"];
    let made_for = match (number(&volume["width"]), number(&volume["depth"])) {
        (Some(w), Some(d)) => Vec3::new(w, d, 0.0),
        _ => Vec3::new(size.x, size.y, 0.0),
    };
    let flat = Vec3::new(size.x, size.y, 0.0);
    let origin = if corner {
        (flat - made_for) * 0.5
    } else {
        flat * 0.5
    };

    let mut parts = supports_of(&supports, &models);
    let count = ids.len().max(1);
    let mut bodies = Vec::with_capacity(count);
    let mut names = Vec::with_capacity(count);
    let mut supported = 0;
    for plate in 0..count {
        let here: Vec<&Model> = models.iter().filter(|m| m.plate == plate).collect();
        // Plates stand side by side in a scene, the first where positions
        // are measured from. The others keep how their models stand to each
        // other, in the middle.
        let shift = if plate == 0 {
            origin
        } else {
            let (mut lo, mut hi) = (Vec3::MAX, Vec3::MIN);
            for m in &here {
                let (a, b) = m.bounds();
                (lo, hi) = (lo.min(a), hi.max(b));
            }
            let middle = (lo + hi) * 0.5;
            flat * 0.5 - Vec3::new(middle.x, middle.y, 0.0)
        };
        let mut doc = Document::new();
        let mut aside = Vec::new();
        let mut held: Vec<(u64, &Model)> = Vec::new();
        let mut props = Vec::new();
        for m in here {
            let id = doc.add_mesh(m.name.clone(), m.mesh.clone());
            if let Some(obj) = doc.object_mut(id) {
                obj.position = m.at + shift;
                let (x, y, z) = m.turn.to_euler(EulerRot::XYZ);
                obj.rotation_deg = Vec3::new(x.to_degrees(), y.to_degrees(), z.to_degrees());
                obj.scale = m.scale;
                if let Some(hollow) = &m.hollow {
                    hollow_out(obj, hollow);
                }
            }
            if let Some(mut mesh) = parts.remove(&m.id) {
                let middle = middle_of(&mesh);
                for v in &mut mesh.vertices {
                    *v = (Vec3::from_array(*v) - middle).to_array();
                }
                supported += 1;
                doc.add_solid(
                    format!("{} supports", m.name),
                    mesh,
                    middle + shift,
                    Some((id, VolumeKind::Part)),
                );
            }
            if m.hidden {
                aside.push(id);
            }
            if m.props {
                props.push((id, m));
            } else {
                held.push((id, m));
            }
        }
        // Supports that are a model are part of the one they stand under.
        for (id, prop) in props {
            let (lo, hi) = prop.bounds();
            let under = |m: &Model| {
                let (a, b) = m.bounds();
                a.x < hi.x && b.x > lo.x && a.y < hi.y && b.y > lo.y
            };
            let host = held.iter().find(|(_, m)| under(m)).or(held.first());
            let group = host
                .and_then(|(host, _)| doc.object(*host))
                .map(crate::scene::Object::assembly_id);
            if let (Some(group), Some(obj)) = (group, doc.object_mut(id)) {
                obj.assembly = group;
            }
        }
        doc.touch();
        if !aside.is_empty() {
            // DragonFruit does not print a hidden model, nor does Amber one
            // that waits beside the plate.
            doc.set_aside(&aside, size.x, size.y);
        }
        names.push(
            list(&scene["plates"])
                .get(plate)
                .and_then(|p| p["name"].as_str())
                .or_else(|| scene["plateName"].as_str().filter(|_| count == 1))
                .filter(|name| !name.trim().is_empty())
                .map_or_else(|| format!("Plate {}", plate + 1), str::to_owned),
        );
        bodies.push(PlateBody {
            objects: doc.objects,
            supports: Vec::new(),
            drains: Vec::new(),
        });
    }
    if supported > 0 {
        notes.push(
            "supports are kept as DragonFruit drew them, each a part of its model · delete it to have Amber make its own"
                .into(),
        );
    }
    let first = bodies.remove(0);
    Ok(Opened {
        plate: PlateData {
            machine_id: found.map(|p| p.id.to_string()).unwrap_or_default(),
            rotate_180: machine.rotate_180,
            mirror_x: machine.mirror_x,
            mirror_y: machine.mirror_y,
            objects: first.objects,
            more: bodies,
            names,
            shown: plate_of(&scene["activePlateId"]),
            ..PlateData::default()
        },
        printer: printer_name,
        known: found.is_some(),
        notes,
    })
}

/// One entry of the model list with its mesh, or `None` when its mesh is not
/// in the file.
fn model(file: &mut Container, entry: &Value, index: u16, plate: usize) -> Result<Option<Model>> {
    let named = entry["mesh"]["chunkIndex"]
        .as_u64()
        .and_then(|n| u16::try_from(n).ok())
        .filter(|_| file.shares);
    // The mesh as it was before DragonFruit thinned it out to show, if the
    // file has that too.
    let whole = file.chunk(b"ORIG", index)?;
    let original = whole.is_some();
    let Some(bytes) = whole.map_or_else(
        || file.chunk(b"MESH", named.unwrap_or(index)),
        |b| Ok(Some(b)),
    )?
    else {
        return Ok(None);
    };
    let name = entry["name"].as_str().unwrap_or("Model").trim();
    let kind = entry["mesh"]["fileName"]
        .as_str()
        .and_then(|f| f.rsplit_once('.'))
        .map_or("stl", |(_, ext)| ext)
        .to_ascii_lowercase();
    let mut mesh = mesh::from_bytes(&bytes, &kind)
        .with_context(|| format!("the mesh of {name} is damaged"))?;
    let place = &entry["transform"];
    let (Some(at), Some(turn), Some(scale)) = (
        vec3(&place["position"]),
        vec3(&place["rotation"]),
        vec3(&place["scale"]),
    ) else {
        return Ok(None);
    };
    // Placements work on a mesh with its middle at nothing.
    let recorded = list(&entry["nativePreview"]["cPre"]);
    let middle = match recorded {
        [x, y, z] if original => Vec3::new(
            number(x).unwrap_or(0.0),
            number(y).unwrap_or(0.0),
            number(z).unwrap_or(0.0),
        ),
        _ => middle_of(&mesh),
    };
    for v in &mut mesh.vertices {
        *v = (Vec3::from_array(*v) - middle).to_array();
    }
    let hollowing = &entry["meshModifiers"]["hollowing"];
    let wanted = hollowing["enabled"].as_bool() == Some(true)
        && hollowing["bakedIntoGeometry"].as_bool() != Some(true);
    Ok(Some(Model {
        id: entry["id"].as_str().unwrap_or_default().to_owned(),
        name: if name.is_empty() { "Model" } else { name }.to_owned(),
        hidden: entry["visible"].as_bool() == Some(false),
        props: entry["isSupportGeometry"].as_bool() == Some(true),
        plate,
        mesh,
        at,
        // About the plate's own axes: X first, then Y, then Z.
        turn: Quat::from_rotation_z(turn.z)
            * Quat::from_rotation_y(turn.y)
            * Quat::from_rotation_x(turn.x),
        scale,
        hollow: wanted.then(|| hollowing.clone()),
    }))
}

impl Model {
    fn bounds(&self) -> (Vec3, Vec3) {
        let m = Mat3::from_quat(self.turn) * Mat3::from_diagonal(self.scale);
        self.mesh
            .vertices
            .iter()
            .fold((Vec3::MAX, Vec3::MIN), |(lo, hi), v| {
                let p = m * Vec3::from_array(*v) + self.at;
                (lo.min(p), hi.max(p))
            })
    }
}

fn middle_of(mesh: &Mesh) -> Vec3 {
    mesh.bounds().map_or(Vec3::ZERO, |(lo, hi)| {
        (Vec3::from_array(lo) + Vec3::from_array(hi)) * 0.5
    })
}

/// Hollows a model as asked for but not yet done in DragonFruit.
fn hollow_out(obj: &mut crate::scene::Object, how: &Value) {
    obj.hollow = true;
    let wall = number(&how["shellThicknessMm"])
        .unwrap_or(2.0)
        .clamp(0.4, 8.0);
    (obj.wall_mm, obj.bottom_cap_mm, obj.top_cap_mm) = (wall, wall, wall);
    match (how["mode"].as_str(), how["openFace"].as_str()) {
        (Some("shell_open_face"), Some("z_min")) => obj.bottom_cap_mm = 0.0,
        (Some("shell_open_face"), Some("z_max")) => obj.top_cap_mm = 0.0,
        (Some("infill"), _) => {
            obj.infill = if how["infillMode"].as_str() == Some("pillar") {
                InfillPattern::Pillars
            } else {
                InfillPattern::Lattice
            };
            if let Some(cell) = number(&how["infillCellMm"]) {
                obj.infill_spacing_mm = cell.clamp(3.0, 30.0);
            }
            if let Some(r) = number(&how["infillBeamRadiusMm"]) {
                obj.infill_thickness_mm = (2.0 * r).clamp(0.4, 4.0);
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Supports

/// Builds the solid parts of supports, one after another.
#[derive(Default)]
struct Builder {
    mesh: Mesh,
}

impl Builder {
    fn rod(&mut self, a: Vec3, ra: f32, b: Vec3, rb: f32) {
        self.mesh.append(&rod(a, ra, b, rb, SIDES, true));
    }

    fn ball(&mut self, at: Vec3, r: f32) {
        if r > 0.01 {
            self.mesh.append(&ball(at, r));
        }
    }

    /// A line of rods of one width with rounded joins.
    fn line(&mut self, points: &[Vec3], r: f32) {
        for pair in points.windows(2) {
            self.rod(pair[0], r, pair[1], r);
        }
        for p in points.iter().skip(1).take(points.len().saturating_sub(2)) {
            self.ball(*p, r);
        }
    }

    /// The foot of a support, down to the plate, and where its shaft starts.
    fn root(&mut self, root: &Value, shaft: f32) -> Option<Vec3> {
        let at = vec3(&root["transform"]["pos"])?;
        let r = half(&root["diameter"]).unwrap_or(1.0);
        let disk = number(&root["diskHeight"]).unwrap_or(0.5).max(0.05);
        let cone = number(&root["coneHeight"]).unwrap_or(1.0).max(0.05);
        // On a raft, which a scene does not hold, it stands a little up.
        let floor = if at.z > 0.0 && at.z < 6.0 { 0.0 } else { at.z };
        let up = |z: f32| Vec3::new(at.x, at.y, z);
        let (rim, top) = (up(at.z + disk), up(at.z + disk + cone));
        self.rod(up(floor), r, rim, r);
        self.rod(rim, r, top, shaft);
        self.ball(top, shaft);
        Some(top)
    }

    /// The shafts from `start` up to the last joint or to `end`. Gives back
    /// where they stop and how thick they are there.
    fn shafts(&mut self, segments: &[Value], start: Vec3, end: Option<Vec3>) -> (Vec3, f32) {
        let mut at = start;
        let mut r = 0.5;
        for (i, seg) in segments.iter().enumerate() {
            r = half(&seg["diameter"]).unwrap_or(r);
            let from = vec3(&seg["bottomJoint"]["pos"]).unwrap_or(at);
            let last = i + 1 == segments.len();
            let to = vec3(&seg["topJoint"]["pos"]).or(if last { end } else { None });
            let Some(to) = to else {
                continue;
            };
            self.line(&curve(seg, from, to), r);
            self.ball(from, r);
            self.ball(to, half(&seg["topJoint"]["diameter"]).unwrap_or(r).max(r));
            at = to;
        }
        (at, r)
    }

    /// The cone a support touches the model with, out from its socket.
    fn cone(&mut self, cone: &Cone, socket: Vec3) {
        let out = (cone.tip - socket).normalize_or(Vec3::Z);
        self.ball(socket, cone.body);
        self.rod(socket, cone.body, cone.tip + out * cone.into, cone.contact);
    }
}

/// A closed ball: rings of corners between two poles.
fn ball(at: Vec3, r: f32) -> Mesh {
    use std::f32::consts::{PI, TAU};
    let rings = SIDES / 2;
    let mut vertices = vec![(at + Vec3::Z * r).to_array()];
    for i in 1..rings {
        let (s, c) = (PI * i as f32 / rings as f32).sin_cos();
        for j in 0..SIDES {
            let (y, x) = (TAU * j as f32 / SIDES as f32).sin_cos();
            vertices.push((at + Vec3::new(x * s, y * s, c) * r).to_array());
        }
    }
    let last = vertices.len() as u32;
    vertices.push((at - Vec3::Z * r).to_array());
    let n = SIDES as u32;
    let corner = |ring: u32, j: u32| 1 + (ring - 1) * n + j % n;
    let mut indices = Vec::new();
    for j in 0..n {
        indices.extend([0, corner(1, j), corner(1, j + 1)]);
        for ring in 1..rings as u32 - 1 {
            let (a, b) = (corner(ring, j), corner(ring, j + 1));
            let (c, d) = (corner(ring + 1, j), corner(ring + 1, j + 1));
            indices.extend([a, c, d, a, d, b]);
        }
        let low = rings as u32 - 1;
        indices.extend([last, corner(low, j + 1), corner(low, j)]);
    }
    Mesh { vertices, indices }
}

fn half(v: &Value) -> Option<f32> {
    number(v).map(|d| (d * 0.5).clamp(0.02, 20.0))
}

/// The way from `a` to `b`: straight, or bent as the part says.
fn curve(part: &Value, a: Vec3, b: Vec3) -> Vec<Vec3> {
    let (Some(p), Some(q)) = (vec3(&part["controlPoint1"]), vec3(&part["controlPoint2"])) else {
        return vec![a, b];
    };
    let steps = part["resolution"].as_u64().unwrap_or(12).clamp(2, 64) as usize;
    (0..=steps)
        .map(|k| {
            let t = k as f32 / steps as f32;
            let s = 1.0 - t;
            a * (s * s * s) + p * (3.0 * s * s * t) + q * (3.0 * s * t * t) + b * (t * t * t)
        })
        .collect()
}

struct Cone {
    tip: Vec3,
    /// Into the model.
    axis: Vec3,
    contact: f32,
    body: f32,
    long: f32,
    into: f32,
}

impl Cone {
    fn of(v: &Value) -> Option<Cone> {
        let shape = &v["profile"];
        let contact = half(&shape["contactDiameterMm"]).unwrap_or(0.2);
        Some(Cone {
            tip: vec3(&v["pos"])?,
            axis: vec3(&v["normal"])?.normalize_or(Vec3::Z),
            contact,
            body: half(&shape["bodyDiameterMm"]).unwrap_or(0.6).max(contact),
            long: number(&shape["lengthMm"]).unwrap_or(3.0).clamp(0.1, 50.0),
            into: number(&shape["penetrationMm"])
                .unwrap_or(0.05)
                .clamp(0.0, 1.0),
        })
    }

    /// Its wide end, on the side `from` lies.
    fn socket(&self, from: Vec3) -> Vec3 {
        let (a, b) = (
            self.tip - self.axis * self.long,
            self.tip + self.axis * self.long,
        );
        if a.distance_squared(from) <= b.distance_squared(from) {
            a
        } else {
            b
        }
    }
}

/// Each model's supports as one mesh, by the model's id.
fn supports_of(all: &Value, models: &[Model]) -> HashMap<String, Mesh> {
    let mut built: HashMap<String, Builder> = HashMap::new();
    let to = |v: &Value| -> String {
        let id = v["modelId"].as_str().unwrap_or_default();
        let known = models.iter().any(|m| m.id == id);
        match models.first() {
            Some(first) if !known => first.id.clone(),
            _ => id.to_owned(),
        }
    };
    let by_id = |key: &str| -> HashMap<&str, &Value> {
        list(&all[key])
            .iter()
            .filter_map(|v| Some((v["id"].as_str()?, v)))
            .collect()
    };
    let (mut roots, mut knots) = (by_id("roots"), by_id("knots"));
    // A kickstand comes with its own foot and knot.
    let mut stands = Vec::new();
    for v in list(&all["kickstands"]) {
        for (part, into) in [("root", &mut roots), ("hostKnot", &mut knots)] {
            if let Some(id) = v[part]["id"].as_str() {
                into.insert(id, &v[part]);
            }
        }
        stands.push(if v["kickstand"].is_object() {
            &v["kickstand"]
        } else {
            v
        });
    }
    let find = |from: &HashMap<&str, &Value>, id: &Value| -> Option<Value> {
        from.get(id.as_str()?).map(|v| (*v).clone())
    };
    let knot = |id: &Value| -> Option<(Vec3, f32)> {
        let k = find(&knots, id)?;
        Some((vec3(&k["pos"])?, half(&k["diameter"]).unwrap_or(0.5)))
    };
    let first_width = |v: &Value| half(&list(&v["segments"]).first()?["diameter"]);

    for v in list(&all["trunks"]) {
        let b = built.entry(to(v)).or_default();
        let width = first_width(v)
            .or_else(|| half(&v["baseDiameterMm"]))
            .unwrap_or(0.6);
        let Some(start) = find(&roots, &v["rootId"]).and_then(|r| b.root(&r, width)) else {
            continue;
        };
        let cone = Cone::of(&v["contactCone"]);
        tipped(b, v, start, cone.as_ref());
    }
    for v in list(&all["branches"]) {
        let Some((start, r)) = knot(&v["parentKnotId"]) else {
            continue;
        };
        let b = built.entry(to(v)).or_default();
        b.ball(start, r);
        let cone = Cone::of(&v["contactCone"]);
        tipped(b, v, start, cone.as_ref());
    }
    for v in list(&all["leaves"]) {
        let (Some((start, r)), Some(cone)) =
            (knot(&v["parentKnotId"]), Cone::of(&v["contactCone"]))
        else {
            continue;
        };
        let b = built.entry(to(v)).or_default();
        b.ball(start, r);
        b.cone(&cone, start);
    }
    for v in list(&all["stumps"]) {
        let (Some(foot), Some(cone)) = (vec3(&v["rootPos"]), Cone::of(&v["contactCone"])) else {
            continue;
        };
        let b = built.entry(to(v)).or_default();
        let top = foot + Vec3::Z * number(&v["rootHeight"]).unwrap_or(1.0).max(0.05);
        let r = half(&v["rootTopDiameter"]).unwrap_or(0.75);
        b.rod(
            Vec3::new(
                foot.x,
                foot.y,
                if foot.z < 6.0 {
                    foot.z.min(0.0)
                } else {
                    foot.z
                },
            ),
            half(&v["rootBaseDiameter"]).unwrap_or(1.0),
            top,
            r,
        );
        b.ball(top, half(&v["joint"]["diameter"]).unwrap_or(r));
        tipped(b, v, top, Some(&cone));
    }
    // Between two places on the model.
    for v in list(&all["sticks"]) {
        let (Some(one), Some(two)) = (Cone::of(&v["contactConeA"]), Cone::of(&v["contactConeB"]))
        else {
            continue;
        };
        let b = built.entry(to(v)).or_default();
        let (from, end) = (one.socket(two.tip), two.socket(one.tip));
        b.cone(&one, from);
        let (at, r) = b.shafts(list(&v["segments"]), from, Some(end));
        if at.distance(end) > 1e-3 {
            b.rod(at, r, end, r);
        }
        b.cone(&two, end);
    }
    for v in list(&all["twigs"]) {
        let ends = (
            vec3(&v["contactDiskA"]["pos"]),
            vec3(&v["contactDiskB"]["pos"]),
        );
        let (Some(from), Some(end)) = ends else {
            continue;
        };
        let b = built.entry(to(v)).or_default();
        let (at, r) = b.shafts(list(&v["segments"]), from, Some(end));
        if at.distance(end) > 1e-3 {
            b.rod(at, r, end, r);
        }
    }
    // Between supports.
    for v in list(&all["braces"]) {
        let (Some((from, _)), Some((end, _))) = (knot(&v["startKnotId"]), knot(&v["endKnotId"]))
        else {
            continue;
        };
        let r = half(&v["profile"]["diameter"]).unwrap_or(0.4);
        let b = built.entry(to(v)).or_default();
        b.line(&curve(&v["curve"], from, end), r);
        b.ball(from, r);
        b.ball(end, r);
    }
    for v in stands {
        let width = first_width(v)
            .or_else(|| half(&v["profile"]["bodyDiameterMm"]))
            .unwrap_or(0.6);
        let b = built.entry(to(v)).or_default();
        let (Some(start), Some((end, r))) = (
            find(&roots, &v["rootId"]).and_then(|root| b.root(&root, width)),
            knot(&v["hostKnotId"]),
        ) else {
            continue;
        };
        let (at, thick) = b.shafts(list(&v["segments"]), start, None);
        let last = half(&v["profile"]["terminalEndDiameterMm"]).unwrap_or(thick);
        b.rod(at, thick.max(0.1), end, last);
        b.ball(end, r.max(last));
    }
    built
        .into_iter()
        .filter(|(_, b)| b.mesh.triangle_count() > 0)
        .map(|(id, b)| (id, b.mesh))
        .collect()
}

/// The shafts of `v` from `start`, and the cone at their end.
fn tipped(b: &mut Builder, v: &Value, start: Vec3, cone: Option<&Cone>) {
    let segments = list(&v["segments"]);
    let Some(cone) = cone else {
        b.shafts(segments, start, None);
        return;
    };
    let before = segments
        .iter()
        .rev()
        .find_map(|s| vec3(&s["topJoint"]["pos"]))
        .unwrap_or(start);
    let socket = cone.socket(before);
    let (at, r) = b.shafts(segments, start, Some(socket));
    // The last joint is the cone's socket, or the shaft goes on to it.
    if at.distance(socket) > cone.long * 0.5 {
        b.rod(at, r, socket, r);
        b.cone(cone, socket);
    } else {
        b.cone(cone, at);
    }
}

// ---------------------------------------------------------------------------
// Writing

/// Writes models as they stand on `machine`'s plate, and their supports, as
/// a scene DragonFruit opens.
pub fn write(
    path: &Path,
    parts: &[(String, Mesh)],
    supports: &str,
    machine: Machine,
) -> Result<()> {
    let bytes = to_bytes(parts, supports, machine)?;
    let part = mesh::staging_path(path, "part");
    let written = std::fs::write(&part, bytes)
        .and_then(|()| std::fs::rename(&part, path))
        .with_context(|| format!("could not write {}", path.display()));
    if written.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    written
}

/// The scene's bytes. The part named `supports`, if there is one, is marked
/// as supports.
fn to_bytes(parts: &[(String, Mesh)], supports: &str, machine: Machine) -> Result<Vec<u8>> {
    ensure!(
        !parts.is_empty() && parts.len() < usize::from(u16::MAX),
        "nothing to write"
    );
    let middle = Vec3::new(machine.size_x, machine.size_y, 0.0) * 0.5;
    let mut chunks: Vec<([u8; 4], u16, Vec<u8>)> = Vec::new();
    let mut models = Vec::with_capacity(parts.len());
    for (i, (name, mesh)) in parts.iter().enumerate() {
        let at = middle_of(mesh);
        let mut centred = mesh.clone();
        for v in &mut centred.vertices {
            *v = (Vec3::from_array(*v) - at).to_array();
        }
        let bytes = mesh::stl_bytes(&centred);
        let place = at - middle;
        let mut model = json!({
            "id": format!("amber-{}", i + 1),
            "name": name,
            "visible": true,
            "color": "#e0a458",
            "polygonCount": mesh.triangle_count(),
            "fileSizeBytes": bytes.len(),
            "transform": {
                "position": { "x": place.x, "y": place.y, "z": place.z },
                "rotation": { "x": 0.0, "y": 0.0, "z": 0.0 },
                "scale": { "x": 1.0, "y": 1.0, "z": 1.0 }
            },
            "mesh": {
                "mode": "embedded-chunk",
                "fileName": format!("{name}.stl"),
                "mimeType": "model/stl",
                "uncompressedSizeBytes": bytes.len()
            }
        });
        if name == supports {
            model["isSupportGeometry"] = true.into();
        }
        models.push(model);
        chunks.push((*b"MESH", i as u16, bytes));
    }
    let now = stamp();
    let meta = json!({
        "generator": "Amber",
        "generatorVersion": crate::VERSION,
        "createdAt": now,
        "updatedAt": now,
        "units": "mm",
        "coordinateSystem": "right-handed-z-up"
    });
    let scene = json!({ "activeModelId": "amber-1", "selectedModelIds": [] });
    // Amber's supports go as a model: DragonFruit has no such pillars.
    let none = json!({
        "version": 1,
        "meta": { "source": "amber", "objectCenter": { "x": 0, "y": 0, "z": 0 } },
        "roots": [], "trunks": [], "branches": [], "leaves": [], "braces": [], "knots": []
    });
    let extra = json!({ "plateOriginMode": "center" });
    for (tag, value) in [
        (b"META", &meta),
        (b"SCNE", &scene),
        (b"MODL", &Value::Array(models)),
        (b"SUPP", &none),
        (b"EXTD", &extra),
    ] {
        chunks.push((*tag, 0, serde_json::to_vec(value)?));
    }

    let mut out = Vec::new();
    out.extend_from_slice(b"VOXL");
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(chunks.len() as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    let mut at = HEADER + chunks.len() * ENTRY;
    let mut body = Vec::new();
    for (tag, index, bytes) in chunks {
        let whole = bytes.len();
        let mut zlib = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        zlib.write_all(&bytes)?;
        let packed = zlib.finish()?;
        let too_big = || "the scene is too big for a .voxl file";
        out.extend_from_slice(&tag);
        out.extend_from_slice(&index.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        for n in [at, packed.len(), whole] {
            out.extend_from_slice(&u32::try_from(n).with_context(too_big)?.to_le_bytes());
        }
        at += packed.len();
        body.extend_from_slice(&packed);
    }
    out.extend_from_slice(&body);
    Ok(out)
}

/// Now, as `2026-12-26T09:30:00.000Z`.
fn stamp() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let (y, m, d) = crate::goo::civil_from_days((secs / 86_400) as i64);
    let rem = secs % 86_400;
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.000Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

#[cfg(test)]
mod tests;
