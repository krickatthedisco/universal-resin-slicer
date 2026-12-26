//! A saved plate: models, supports, drain holes, and the print settings.
//!
//! The file is a zip named `.amber`. `plate.json` describes the job.
//! Each mesh is a little-endian `AMSH` blob so a round trip does not
//! move a vertex. Other programs may read and write these files:
//! `docs/amber-format.md` describes them, and a test here holds it to what
//! is written.

use crate::label::Label;
use crate::mesh::{FARTHEST_MM, Mesh};
use crate::paint::Paint;
use crate::printer::PrintSettings;
use crate::scene::{DrainHole, InfillPattern, ModelSupport, Object, VolumeKind, next_mesh_rev};
use crate::supports::Support;
use crate::texture::Texture;
use anyhow::{Context, Result, anyhow};
use glam::Vec3;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

/// A plate of one model list. A project of several plates is version 2, so
/// an Amber that reads only one refuses it rather than losing the rest.
const VERSION: u32 = 2;

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct PlateJson {
    version: u32,
    #[serde(default)]
    machine_id: String,
    #[serde(default)]
    rotate_180: bool,
    #[serde(default)]
    mirror_x: bool,
    #[serde(default)]
    mirror_y: bool,
    #[serde(default)]
    settings: PrintSettings,
    objects: Vec<ObjectJson>,
    #[serde(default)]
    supports: Vec<Support>,
    #[serde(default)]
    drains: Vec<DrainHole>,
    /// What each plate is called, the first included.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    names: Vec<String>,
    /// The plates after the first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    more: Vec<MoreJson>,
    /// The plate in view when the project was saved.
    #[serde(default, skip_serializing_if = "is_zero")]
    shown: usize,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// A plate after the first.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct MoreJson {
    objects: Vec<ObjectJson>,
    #[serde(default)]
    supports: Vec<Support>,
    #[serde(default)]
    drains: Vec<DrainHole>,
}

fn full_size() -> Vec3 {
    Vec3::ONE
}

fn default_wall() -> f32 {
    2.0
}

fn default_cap() -> f32 {
    1.5
}

fn default_infill_spacing() -> f32 {
    crate::scene::DEFAULT_INFILL_SPACING_MM
}

fn default_infill_thickness() -> f32 {
    crate::scene::DEFAULT_INFILL_THICKNESS_MM
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct ObjectJson {
    id: u64,
    name: String,
    #[serde(default)]
    position: Vec3,
    #[serde(default)]
    rotation_deg: Vec3,
    #[serde(default = "full_size")]
    scale: Vec3,
    #[serde(default)]
    hollow: bool,
    #[serde(default)]
    assembly: u64,
    #[serde(default)]
    kind: VolumeKind,
    #[serde(default = "default_wall")]
    wall_mm: f32,
    #[serde(default = "default_cap")]
    bottom_cap_mm: f32,
    #[serde(default = "default_cap")]
    top_cap_mm: f32,
    #[serde(default)]
    infill: InfillPattern,
    #[serde(default = "default_infill_spacing")]
    infill_spacing_mm: f32,
    #[serde(default = "default_infill_thickness")]
    infill_thickness_mm: f32,
    #[serde(default)]
    support: ModelSupport,
    mesh: String,
    /// Text settings, so the lettering can be edited after a reload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    label: Option<Label>,
    /// The zip entry holding the support and texture paint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    paint: Option<String>,
    #[serde(default)]
    texture: Texture,
    /// The model's own normal exposure, if it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    exposure_s: Option<f32>,
}

#[derive(Default)]
pub struct PlateData {
    pub machine_id: String,
    pub rotate_180: bool,
    pub mirror_x: bool,
    pub mirror_y: bool,
    pub settings: PrintSettings,
    /// The first plate's models, tips and holes.
    pub objects: Vec<Object>,
    pub supports: Vec<Support>,
    pub drains: Vec<DrainHole>,
    /// The plates after the first, in a project of several.
    pub more: Vec<PlateBody>,
    /// What each plate is called, the first included. Empty for a project
    /// of one plate with no name of its own.
    pub names: Vec<String>,
    /// The plate in view when the project was saved: 0 for the first.
    pub shown: usize,
}

/// A plate of a project after the first.
#[derive(Clone, Default)]
pub struct PlateBody {
    pub objects: Vec<Object>,
    pub supports: Vec<Support>,
    pub drains: Vec<DrainHole>,
}

/// Where a plate's copy recalls it came from, when it was opened from or
/// saved to a file.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
struct Note {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    from: Option<PathBuf>,
}

/// What a plate holds, read without its meshes.
#[derive(Clone, Debug)]
pub struct Summary {
    pub names: Vec<String>,
    pub supports: usize,
    /// For a copy kept while Amber ran: the file the plate was opened from
    /// or last saved to.
    pub from: Option<PathBuf>,
}

pub fn write_plate(path: &Path, plate: &PlateData) -> Result<()> {
    write_whole(path, plate, None)
}

/// Writes a copy of the plate that also notes the file it came from.
pub fn write_copy(path: &Path, plate: &PlateData, from: Option<&Path>) -> Result<()> {
    let note = Note {
        from: from.map(Path::to_path_buf),
    };
    write_whole(path, plate, Some(&note))
}

/// The plate is written beside the file and moved over it once whole, so a
/// crash or a full disk never leaves half a plate where the old one was.
fn write_whole(path: &Path, plate: &PlateData, note: Option<&Note>) -> Result<()> {
    let part = crate::mesh::staging_path(path, "part");
    let written = write_zip(&part, plate, note).and_then(|()| {
        std::fs::rename(&part, path).with_context(|| format!("could not write {}", path.display()))
    });
    if written.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    written
}

fn write_zip(path: &Path, plate: &PlateData, note: Option<&Note>) -> Result<()> {
    let file = std::fs::File::create(path)
        .with_context(|| format!("could not create {}", path.display()))?;
    let mut zip = ZipWriter::new(file);
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    // Pictures used as textures travel with the plate, once each.
    let mut pictures = std::collections::BTreeSet::new();
    let objects = write_objects(&mut zip, &plate.objects, "", &mut pictures)?;
    let mut more = Vec::with_capacity(plate.more.len());
    for (k, body) in plate.more.iter().enumerate() {
        // Each plate numbers its models from 1, so each has its own folder.
        let prefix = format!("plates/{}/", k + 2);
        more.push(MoreJson {
            objects: write_objects(&mut zip, &body.objects, &prefix, &mut pictures)?,
            supports: body.supports.clone(),
            drains: body.drains.clone(),
        });
    }
    let json = PlateJson {
        // A plate alone stays readable by an Amber that knows only one.
        version: if more.is_empty() { 1 } else { VERSION },
        machine_id: plate.machine_id.clone(),
        rotate_180: plate.rotate_180,
        mirror_x: plate.mirror_x,
        mirror_y: plate.mirror_y,
        settings: plate.settings.clone(),
        objects,
        supports: plate.supports.clone(),
        drains: plate.drains.clone(),
        names: plate.names.clone(),
        more,
        shown: plate.shown,
    };
    zip.start_file("plate.json", opts)?;
    zip.write_all(&serde_json::to_vec_pretty(&json)?)?;
    if let Some(note) = note {
        zip.start_file("note.json", opts)?;
        zip.write_all(&serde_json::to_vec_pretty(note)?)?;
    }
    zip.finish()?;
    Ok(())
}

/// Writes each object's mesh and paint under `prefix`, and any picture its
/// texture uses not in `pictures` yet. Returns what plate.json says of them.
fn write_objects(
    zip: &mut ZipWriter<std::fs::File>,
    objects: &[Object],
    prefix: &str,
    pictures: &mut std::collections::BTreeSet<u64>,
) -> Result<Vec<ObjectJson>> {
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    let mut saved = Vec::with_capacity(objects.len());
    for obj in objects {
        if let crate::texture::Pattern::Custom(id) = obj.texture.pattern
            && pictures.insert(id)
            && let Some(map) = crate::texture::picture(id)
        {
            zip.start_file(
                format!("textures/{id:016x}.png"),
                SimpleFileOptions::default().compression_method(CompressionMethod::Stored),
            )?;
            zip.write_all(&map.to_png())?;
        }
        let name = format!("{prefix}meshes/{}.amsh", obj.id);
        zip.start_file(&name, opts)?;
        zip.write_all(&encode_mesh(&obj.mesh))?;
        let paint = match obj.paint.as_deref() {
            Some(paint) if paint.fits(&obj.mesh) && !paint.is_empty() => {
                let entry = format!("{prefix}paint/{}.bin", obj.id);
                zip.start_file(&entry, opts)?;
                zip.write_all(&paint.to_bytes())?;
                Some(entry)
            }
            _ => None,
        };
        saved.push(ObjectJson {
            id: obj.id,
            name: obj.name.clone(),
            position: obj.position,
            rotation_deg: obj.rotation_deg,
            scale: obj.scale,
            hollow: obj.hollow,
            assembly: obj.assembly,
            kind: obj.kind,
            wall_mm: obj.wall_mm,
            bottom_cap_mm: obj.bottom_cap_mm,
            top_cap_mm: obj.top_cap_mm,
            infill: obj.infill,
            infill_spacing_mm: obj.infill_spacing_mm,
            infill_thickness_mm: obj.infill_thickness_mm,
            support: obj.support,
            mesh: name,
            label: obj.label.as_deref().cloned(),
            paint,
            texture: obj.texture,
            exposure_s: obj.exposure_s,
        });
    }
    Ok(saved)
}

/// A plate file, and how much more it may unpack to. A damaged or crafted
/// file of a few megabytes could otherwise fill the memory.
struct PlateZip {
    zip: ZipArchive<std::fs::File>,
    room: u64,
}

impl PlateZip {
    fn open(path: &Path) -> Result<Self> {
        let file = std::fs::File::open(path)
            .with_context(|| format!("could not open {}", path.display()))?;
        let packed = file.metadata()?.len();
        let zip = ZipArchive::new(file).context("that file is not an Amber plate")?;
        // Meshes and text pack to a tenth at best, nowhere near this.
        let room = SPARE_BYTES.saturating_add(packed.saturating_mul(100));
        Ok(Self { zip, room })
    }

    /// Unpacks one part whole. `None` when the file has no such part.
    fn read(&mut self, name: &str, most: u64) -> Result<Option<Vec<u8>>> {
        let entry = match self.zip.by_name(name) {
            Ok(entry) => entry,
            Err(zip::result::ZipError::FileNotFound) => return Ok(None),
            Err(err) => return Err(err).with_context(|| format!("could not read {name}")),
        };
        let most = most.min(self.room);
        let mut raw = Vec::new();
        entry.take(most + 1).read_to_end(&mut raw)?;
        if raw.len() as u64 > most {
            return Err(anyhow!(
                "{name} unpacks to more than {} MiB, far more than it should",
                most >> 20
            ));
        }
        self.room -= raw.len() as u64;
        Ok(Some(raw))
    }
}

fn open_zip(path: &Path) -> Result<(PlateZip, PlateJson)> {
    let mut zip = PlateZip::open(path)?;
    let raw = zip
        .read("plate.json", MOST_ENTRY_BYTES)?
        .context("that file has no plate.json")?;
    let json: PlateJson = serde_json::from_slice(&raw).context("plate.json could not be read")?;
    if json.version > VERSION {
        return Err(anyhow!(
            "Plate from a newer Amber (plate version {}) · this one reads up to version {VERSION}",
            json.version
        ));
    }
    Ok((zip, json))
}

/// The models' names and the number of tips, without reading the meshes.
pub fn summary(path: &Path) -> Result<Summary> {
    let (mut zip, json) = open_zip(path)?;
    let note: Note = zip
        .read("note.json", MOST_NOTE_BYTES)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_slice(&raw).ok())
        .unwrap_or_default();
    Ok(Summary {
        names: json
            .objects
            .into_iter()
            .chain(json.more.into_iter().flat_map(|plate| plate.objects))
            .map(|obj| obj.name)
            .collect(),
        supports: crate::supports::count(&json.supports),
        from: note.from,
    })
}

pub fn read_plate(path: &Path) -> Result<PlateData> {
    let (mut zip, json) = open_zip(path)?;
    // Pictures the textures use. One that cannot be read leaves its texture
    // flat rather than failing the plate.
    let names: Vec<String> = zip
        .zip
        .file_names()
        .filter_map(Result::ok)
        .filter(|n| n.starts_with("textures/") && n.ends_with(".png"))
        .map(|n| n.into_owned())
        .collect();
    for name in names {
        if let Ok(Some(raw)) = zip.read(&name, MOST_ENTRY_BYTES)
            && let Ok(map) = crate::texture::Heightmap::from_png(&raw)
        {
            crate::texture::add_picture(map);
        }
    }
    let objects = read_objects(&mut zip, json.objects)?;
    let (supports, drains) = at_hand(&objects, json.supports, json.drains);
    let mut more = Vec::with_capacity(json.more.len());
    for plate in json.more {
        let objects = read_objects(&mut zip, plate.objects)?;
        let (supports, drains) = at_hand(&objects, plate.supports, plate.drains);
        more.push(PlateBody {
            objects,
            supports,
            drains,
        });
    }
    Ok(PlateData {
        machine_id: json.machine_id,
        rotate_180: json.rotate_180,
        mirror_x: json.mirror_x,
        mirror_y: json.mirror_y,
        settings: json.settings,
        objects,
        supports,
        drains,
        more,
        names: json.names,
        shown: json.shown,
    })
}

/// The tips and holes that lie on or near their models. In a damaged file
/// one may be a kilometre up, with a pillar to match.
fn at_hand(
    objects: &[Object],
    mut supports: Vec<Support>,
    mut drains: Vec<DrainHole>,
) -> (Vec<Support>, Vec<DrainHole>) {
    let reach: std::collections::HashMap<u64, Vec3> = objects
        .iter()
        .map(|obj| {
            let far = obj
                .mesh
                .vertices
                .iter()
                .fold(Vec3::ZERO, |far, v| far.max(Vec3::from_array(*v).abs()));
            (obj.id, far + 10.0)
        })
        .collect();
    let plate = Vec3::splat(10_000.0);
    let near = |p: Vec3, most: Vec3| p.abs().cmple(most).all();
    supports.retain(|s| {
        let most = if s.local {
            reach.get(&s.object_id)
        } else {
            None
        };
        near(s.point(), *most.unwrap_or(&plate))
            && Vec3::from_array(s.normal).is_finite()
            && s.base.is_none_or(|b| near(Vec3::from_array(b), plate))
    });
    drains.retain(|d| {
        let most = d.object_id.and_then(|id| reach.get(&id));
        let sizes = [d.radius_mm, d.depth_mm, d.inner_radius_mm, d.extend_mm];
        near(d.origin, *most.unwrap_or(&plate))
            && d.axis.is_finite()
            && sizes.iter().all(|v| v.abs() <= plate.x)
    });
    (supports, drains)
}

/// The most one part of a plate file may unpack to: far more than any
/// mesh Amber can show, and little enough that a damaged or crafted file
/// cannot make it read without end.
const MOST_ENTRY_BYTES: u64 = 512 * 1024 * 1024;
/// The note says only where a plate came from.
const MOST_NOTE_BYTES: u64 = 1024 * 1024;
/// What the parts of a small file may unpack to together, however well they
/// are packed.
const SPARE_BYTES: u64 = 64 * 1024 * 1024;

/// The objects plate.json lists, with their meshes and paint from the zip.
fn read_objects(zip: &mut PlateZip, list: Vec<ObjectJson>) -> Result<Vec<Object>> {
    let mut objects = Vec::with_capacity(list.len());
    for saved in list {
        let mesh = {
            let raw = zip
                .read(&saved.mesh, MOST_ENTRY_BYTES)?
                .with_context(|| format!("missing mesh {}", saved.mesh))?;
            // Other programs may keep to a kind of mesh file they know.
            let mesh = match saved.mesh.rsplit_once('.') {
                Some((_, ext)) if !raw.starts_with(b"AMSH") => {
                    crate::mesh::from_bytes(&raw, &ext.to_ascii_lowercase())
                }
                _ => decode_mesh(&raw),
            };
            mesh.with_context(|| format!("bad mesh {}", saved.mesh))?
        };
        // A placement no model could have would be worked on for hours.
        let reach = mesh
            .vertices
            .iter()
            .flatten()
            .fold(0.0f32, |far, c| far.max(c.abs()));
        anyhow::ensure!(
            saved.rotation_deg.is_finite()
                && saved.position.abs().max_element() <= FARTHEST_MM
                && reach * saved.scale.abs().max_element() <= FARTHEST_MM,
            "{} is placed more than 10 km away · the file is damaged",
            saved.name
        );
        // Paint that cannot be read, or no longer fits its mesh, is left
        // off rather than failing the whole plate.
        let paint = saved.paint.as_ref().and_then(|entry| {
            let raw = zip.read(entry, MOST_ENTRY_BYTES).ok()??;
            Paint::from_bytes(&raw).filter(|paint| paint.fits(&mesh))
        });
        objects.push(Object {
            id: saved.id,
            name: saved.name,
            mesh: std::sync::Arc::new(mesh),
            position: saved.position,
            rotation_deg: saved.rotation_deg,
            scale: saved.scale,
            hollow: saved.hollow,
            assembly: saved.assembly,
            kind: saved.kind,
            wall_mm: saved.wall_mm,
            bottom_cap_mm: saved.bottom_cap_mm,
            top_cap_mm: saved.top_cap_mm,
            infill: saved.infill,
            infill_spacing_mm: saved.infill_spacing_mm,
            infill_thickness_mm: saved.infill_thickness_mm,
            support: saved.support,
            mesh_rev: 1,
            bounds_min: [0.0; 3],
            bounds_max: [0.0; 3],
            label: saved.label.map(Box::new),
            paint: paint.map(Arc::new),
            paint_rev: next_mesh_rev(),
            texture: saved.texture,
            exposure_s: saved.exposure_s,
        });
    }
    Ok(objects)
}

fn encode_mesh(mesh: &Mesh) -> Vec<u8> {
    let mut buf = Vec::with_capacity(12 + mesh.vertices.len() * 12 + mesh.indices.len() * 4);
    buf.extend_from_slice(b"AMSH");
    buf.extend_from_slice(&(mesh.vertices.len() as u32).to_le_bytes());
    buf.extend_from_slice(&(mesh.indices.len() as u32).to_le_bytes());
    for v in &mesh.vertices {
        for c in v {
            buf.extend_from_slice(&c.to_le_bytes());
        }
    }
    for i in &mesh.indices {
        buf.extend_from_slice(&i.to_le_bytes());
    }
    buf
}

fn decode_mesh(raw: &[u8]) -> Result<Mesh> {
    if raw.len() < 12 || &raw[..4] != b"AMSH" {
        return Err(anyhow!("mesh header is not AMSH"));
    }
    let verts = u32::from_le_bytes(raw[4..8].try_into().unwrap()) as usize;
    let indices = u32::from_le_bytes(raw[8..12].try_into().unwrap()) as usize;
    let need = verts
        .checked_mul(12)
        .zip(indices.checked_mul(4))
        .and_then(|(v, i)| v.checked_add(i)?.checked_add(12))
        .ok_or_else(|| anyhow!("mesh header counts are too large"))?;
    if raw.len() < need {
        return Err(anyhow!("mesh is shorter than its header claims"));
    }
    let mut vertices = Vec::with_capacity(verts);
    let mut cursor = 12;
    for _ in 0..verts {
        let mut point = [0.0f32; 3];
        for c in &mut point {
            *c = f32::from_le_bytes(raw[cursor..cursor + 4].try_into().unwrap());
            cursor += 4;
        }
        vertices.push(point);
    }
    let mut index = Vec::with_capacity(indices);
    for _ in 0..indices {
        index.push(u32::from_le_bytes(
            raw[cursor..cursor + 4].try_into().unwrap(),
        ));
        cursor += 4;
    }
    let mesh = Mesh {
        vertices,
        indices: index,
    };
    mesh.ensure_sound()?;
    Ok(mesh)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::box_mesh;
    use crate::scene::Document;

    #[test]
    fn a_mesh_whose_header_claims_too_much_is_refused() {
        // Counts whose sizes overflow, and counts past the bytes there are.
        for (verts, indices) in [(u32::MAX, u32::MAX), (10, 0), (0, 300)] {
            let mut raw = b"AMSH".to_vec();
            raw.extend_from_slice(&verts.to_le_bytes());
            raw.extend_from_slice(&indices.to_le_bytes());
            raw.extend_from_slice(&[0u8; 64]);
            assert!(decode_mesh(&raw).is_err(), "{verts} {indices}");
        }
        // A mesh still goes round whole.
        let mesh = box_mesh([0.0; 3], [1.0, 2.0, 3.0]);
        let raw = encode_mesh(&mesh);
        assert_eq!(
            raw.len(),
            12 + mesh.vertices.len() * 12 + mesh.indices.len() * 4
        );
        assert_eq!(decode_mesh(&raw).unwrap().indices, mesh.indices);
    }

    /// Every name in a JSON value, however deep.
    fn names(value: &serde_json::Value, out: &mut std::collections::BTreeSet<String>) {
        match value {
            serde_json::Value::Object(map) => {
                for (name, inner) in map {
                    out.insert(name.clone());
                    names(inner, out);
                }
            }
            serde_json::Value::Array(list) => list.iter().for_each(|v| names(v, out)),
            _ => {}
        }
    }

    const SPEC: &str = include_str!("../docs/amber-format.md");

    #[test]
    fn the_published_format_names_everything_a_project_holds() {
        let mut doc = Document::new();
        let id = doc.add_mesh("cup".into(), box_mesh([0.0; 3], [10.0, 12.0, 8.0]));
        assert!(matches!(
            doc.add_support_at(Vec3::new(2.0, 2.0, 0.0), id),
            crate::scene::AddTip::Added(_)
        ));
        doc.punch_bottom_drain(id);
        doc.paint_all(id, crate::paint::TEXTURE, crate::paint::TEXTURE);
        let obj = doc.object_mut(id).unwrap();
        obj.exposure_s = Some(2.0);
        obj.label = Some(Box::new(Label::default()));
        let body = PlateBody {
            objects: doc.objects.clone(),
            supports: doc.supports.clone(),
            drains: doc.drains.clone(),
        };
        let data = PlateData {
            objects: doc.objects.clone(),
            supports: doc.supports.clone(),
            drains: doc.drains.clone(),
            more: vec![body],
            names: vec!["A".into(), "B".into()],
            shown: 1,
            ..Default::default()
        };
        let path = std::env::temp_dir().join(format!("amber-spec-{}.amber", std::process::id()));
        write_plate(&path, &data).unwrap();
        let (_, json) = open_zip(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        let mut used = std::collections::BTreeSet::new();
        names(&serde_json::to_value(json).unwrap(), &mut used);
        assert!(used.len() > 150, "{}", used.len());
        let missing: Vec<&String> = used
            .iter()
            .filter(|name| !SPEC.contains(&format!("`{name}`")))
            .collect();
        assert!(
            missing.is_empty(),
            "not in docs/amber-format.md: {missing:?}"
        );
    }

    #[test]
    fn a_project_written_by_the_published_format_alone_opens() {
        // The page's own example, with the STL it names.
        let json = SPEC
            .split("```json")
            .nth(1)
            .unwrap()
            .split("```")
            .next()
            .unwrap();
        let path = std::env::temp_dir().join(format!("amber-small-{}.amber", std::process::id()));
        let write = |json: &str| {
            let mut zip = ZipWriter::new(std::fs::File::create(&path).unwrap());
            zip.start_file("plate.json", SimpleFileOptions::default())
                .unwrap();
            zip.write_all(json.as_bytes()).unwrap();
            zip.start_file("meshes/1.stl", SimpleFileOptions::default())
                .unwrap();
            let mesh = box_mesh([0.0; 3], [10.0, 12.0, 8.0]);
            zip.write_all(&crate::mesh::stl_bytes(&mesh)).unwrap();
            zip.finish().unwrap();
        };
        write(json);
        let back = read_plate(&path).unwrap();
        assert_eq!(back.objects[0].name, "Knight");
        assert_eq!(back.objects[0].mesh.triangle_count(), 12);
        assert_eq!(back.settings.layer_mm, PrintSettings::default().layer_mm);
        let mut doc = Document::new();
        doc.load_plate(back.objects, back.supports, back.drains);
        let (lo, hi) = Document::world_bounds(&doc.objects[0]).unwrap();
        assert_eq!(
            (lo, hi),
            (Vec3::new(40.0, 30.0, 0.0), Vec3::new(50.0, 42.0, 8.0))
        );

        // Placed as the page says: scale, then Z, Y and X, then position.
        write(&json.replace(
            r#""position": [40, 30, 0]"#,
            r#""position": [40, 30, 5], "rotation_deg": [20, -35, 70], "scale": [1, 2, -1.5]"#,
        ));
        let back = read_plate(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        let turn = |a: f32, b: f32, deg: f32| {
            let (s, c) = deg.to_radians().sin_cos();
            (a * c - b * s, a * s + b * c)
        };
        let corner = Vec3::new(10.0, 12.0, 8.0);
        let mut p = corner * Vec3::new(1.0, 2.0, -1.5);
        (p.x, p.y) = turn(p.x, p.y, 70.0);
        (p.z, p.x) = turn(p.z, p.x, -35.0);
        (p.y, p.z) = turn(p.y, p.z, 20.0);
        p += Vec3::new(40.0, 30.0, 5.0);
        let ours = Document::matrix(&back.objects[0]).transform_point3(corner);
        assert!((ours - p).length() < 1e-3, "{ours} {p}");
    }

    #[test]
    fn a_project_of_several_plates_round_trips_each_with_its_name() {
        // Both plates number their models from 1, as each document does.
        let mut first = Document::new();
        let a = first.add_mesh("rook".into(), box_mesh([0.0; 3], [10.0, 10.0, 20.0]));
        let mut second = Document::new();
        let b = second.add_mesh("pawn".into(), box_mesh([0.0; 3], [6.0, 6.0, 9.0]));
        second.object_mut(b).unwrap().position = Vec3::new(20.0, 20.0, 5.0);
        assert!(matches!(
            second.add_support_at(Vec3::new(23.0, 23.0, 5.0), b),
            crate::scene::AddTip::Added(_)
        ));
        assert_eq!(a, b);
        let path = std::env::temp_dir().join(format!("amber-plates-{}.amber", std::process::id()));
        let data = PlateData {
            machine_id: "anycubic-photon-m3-max".into(),
            objects: first.objects.clone(),
            more: vec![PlateBody {
                objects: second.objects.clone(),
                supports: second.supports.clone(),
                drains: Vec::new(),
            }],
            names: vec!["Rooks".into(), "Pawns".into()],
            shown: 1,
            ..Default::default()
        };
        write_plate(&path, &data).unwrap();
        let summary = summary(&path).unwrap();
        let back = read_plate(&path).unwrap();
        // An Amber that reads one plate refuses the file instead of
        // dropping the second.
        let (_, json) = open_zip(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(json.version, 2);
        assert_eq!(summary.names, vec!["rook", "pawn"]);
        assert_eq!(back.names, vec!["Rooks", "Pawns"]);
        assert_eq!(back.shown, 1);
        assert_eq!(back.objects[0].name, "rook");
        assert_eq!(back.more.len(), 1);
        let pawn = &back.more[0].objects[0];
        assert_eq!(pawn.name, "pawn");
        assert_eq!(pawn.mesh.vertices, second.objects[0].mesh.vertices);
        assert_eq!(back.more[0].supports.len(), 1);
        assert_eq!(back.more[0].supports[0].object_id, b);
        // One plate alone is still version 1.
        let single = PlateData {
            objects: first.objects.clone(),
            ..Default::default()
        };
        write_plate(&path, &single).unwrap();
        let (_, json) = open_zip(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(json.version, 1);
    }

    #[test]
    fn a_plate_round_trips_the_model_support_and_hole() {
        let mut doc = Document::new();
        let id = doc.add_mesh("cup".into(), box_mesh([0.0, 0.0, 0.0], [10.0, 12.0, 8.0]));
        doc.object_mut(id).unwrap().position = Vec3::new(30.0, 4.0, 5.0);
        doc.object_mut(id).unwrap().hollow = true;
        doc.object_mut(id).unwrap().wall_mm = 1.6;
        doc.object_mut(id).unwrap().support.raft = true;
        doc.object_mut(id).unwrap().support.raft_kind = crate::supports::RaftKind::Grid;
        doc.tip_size = crate::supports::TipSize::Strong;
        assert!(matches!(
            doc.add_support_at(Vec3::new(32.0, 6.0, 5.0), id),
            crate::scene::AddTip::Added(_)
        ));
        doc.punch_bottom_drain(id);
        let support = doc.supports[0];
        let drain = doc.drains[0];
        let path = std::env::temp_dir().join(format!("amber-plate-{}.amber", std::process::id()));
        let data = PlateData {
            machine_id: "anycubic-photon-m3-max".into(),
            rotate_180: true,
            mirror_x: false,
            mirror_y: false,
            settings: PrintSettings::default(),
            objects: doc.objects.clone(),
            supports: doc.supports.clone(),
            drains: doc.drains.clone(),
            ..Default::default()
        };
        write_plate(&path, &data).unwrap();
        let back = read_plate(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(back.machine_id, "anycubic-photon-m3-max");
        assert!(back.rotate_180);
        assert_eq!(back.objects.len(), 1);
        assert_eq!(back.objects[0].id, id);
        assert_eq!(back.objects[0].name, "cup");
        assert!(back.objects[0].hollow);
        assert!((back.objects[0].wall_mm - 1.6).abs() < 1e-4);
        assert!(back.objects[0].support.raft);
        assert_eq!(
            back.objects[0].support.raft_kind,
            crate::supports::RaftKind::Grid
        );
        assert!((back.objects[0].position.x - 30.0).abs() < 1e-4);
        assert_eq!(
            back.objects[0].mesh.triangle_count(),
            doc.objects[0].mesh.triangle_count()
        );
        assert_eq!(back.objects[0].mesh.vertices, doc.objects[0].mesh.vertices);
        assert_eq!(back.supports.len(), 1);
        assert_eq!(back.supports[0].object_id, id);
        assert!((back.supports[0].x - support.x).abs() < 1e-3);
        assert!(back.supports[0].local);
        assert_eq!(back.supports[0].tip, crate::supports::TipSize::Strong);
        assert!(back.supports[0].normal().z < -0.99);
        assert_eq!(back.drains.len(), 1);
        assert!((back.drains[0].radius_mm - drain.radius_mm).abs() < 1e-4);
        assert_eq!(back.drains[0].object_id, Some(id));
        assert_eq!(back.drains[0].origin, drain.origin);
        let mut loaded = Document::new();
        loaded.load_plate(back.objects, back.supports, back.drains);
        let fresh = loaded.add_mesh("extra".into(), box_mesh([0.0, 0.0, 0.0], [1.0, 1.0, 1.0]));
        assert_ne!(fresh, id);
        assert_ne!(fresh, support.id);
        assert_ne!(fresh, drain.id);
    }

    #[test]
    fn an_old_plates_holes_join_their_model() {
        let mut doc = Document::new();
        let id = doc.add_mesh("cup".into(), box_mesh([0.0, 0.0, 0.0], [10.0, 12.0, 8.0]));
        doc.object_mut(id).unwrap().position = Vec3::new(30.0, 4.0, 5.0);
        // Before 0.3 a hole was kept in plate coordinates.
        let on_floor = crate::scene::DrainHole {
            id: 90,
            object_id: None,
            origin: Vec3::new(35.0, 10.0, 5.0),
            axis: Vec3::Z,
            radius_mm: 0.75,
            depth_mm: 2.0,
            inner_radius_mm: 0.75,
            extend_mm: 1.0,
        };
        let astray = crate::scene::DrainHole {
            id: 91,
            origin: Vec3::new(80.0, 60.0, 0.0),
            ..on_floor
        };
        let mut loaded = Document::new();
        loaded.load_plate(doc.objects.clone(), Vec::new(), vec![on_floor, astray]);
        let hole = loaded.drains[0];
        assert_eq!(hole.object_id, Some(id));
        assert!((loaded.drain_world(&hole).0 - on_floor.origin).length() < 1e-4);
        assert_eq!(loaded.drains[1].object_id, None);
        assert_eq!(loaded.drains[1].origin, astray.origin);
        // From now on it lifts with the model.
        loaded.object_mut(id).unwrap().position.z += 3.0;
        let lifted = loaded.drain_world(&loaded.drains[0]).0;
        assert!((lifted - on_floor.origin - Vec3::Z * 3.0).length() < 1e-4);
    }

    #[test]
    fn a_copy_notes_its_file_and_reads_back_without_meshes() {
        let mut doc = Document::new();
        let id = doc.add_mesh("cup".into(), box_mesh([0.0, 0.0, 0.0], [10.0, 12.0, 8.0]));
        doc.add_mesh("lid".into(), box_mesh([0.0, 0.0, 0.0], [10.0, 12.0, 2.0]));
        assert!(matches!(
            doc.add_support_at(Vec3::new(2.0, 2.0, 0.0), id),
            crate::scene::AddTip::Added(_)
        ));
        let data = PlateData {
            machine_id: "anycubic-photon-m3-max".into(),
            rotate_180: false,
            mirror_x: false,
            mirror_y: false,
            settings: PrintSettings::default(),
            objects: doc.objects.clone(),
            supports: doc.supports.clone(),
            drains: Vec::new(),
            ..Default::default()
        };
        let dir = std::env::temp_dir().join(format!("amber-copy-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let copy = dir.join("copy.amber");
        let from = dir.join("boat.amber");
        // Written twice: the second replaces the first whole.
        write_copy(&copy, &data, Some(&from)).unwrap();
        write_copy(&copy, &data, Some(&from)).unwrap();
        let summary = summary(&copy).unwrap();
        assert_eq!(summary.names, ["cup", "lid"]);
        assert_eq!(summary.supports, doc.supports.len());
        assert_eq!(summary.from.as_deref(), Some(from.as_path()));
        assert_eq!(read_plate(&copy).unwrap().objects.len(), 2);
        // A plain save notes nothing, and leaves nothing half-written beside it.
        write_plate(&from, &data).unwrap();
        assert!(super::summary(&from).unwrap().from.is_none());
        let mut left: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(left, ["boat.amber", "copy.amber"]);
    }

    #[test]
    fn a_plate_that_unpacks_without_end_is_refused() {
        // Blanks pack a thousandfold: a small file, a gigabyte of plate.json.
        let path = std::env::temp_dir().join(format!("amber-bomb-{}.amber", std::process::id()));
        let blanks = vec![b' '; 1 << 20];
        let pack = |parts: &[(&str, usize)]| {
            let mut zip = ZipWriter::new(std::fs::File::create(&path).unwrap());
            for &(name, mib) in parts {
                zip.start_file(name, SimpleFileOptions::default()).unwrap();
                if name == "note.json" {
                    zip.write_all(b"{}").unwrap();
                }
                for _ in 0..mib {
                    zip.write_all(&blanks).unwrap();
                }
            }
            zip.finish().unwrap();
        };
        pack(&[("plate.json", 300)]);
        assert!(std::fs::metadata(&path).unwrap().len() < 1 << 20);
        let told = |err: anyhow::Error| format!("{err:#}");
        assert!(told(read_plate(&path).map(|_| ()).unwrap_err()).contains("unpacks to more"));
        assert!(told(summary(&path).map(|_| ()).unwrap_err()).contains("unpacks to more"));
        // Many parts that each fit do not get past it together.
        pack(&[("a", 60), ("b", 60), ("c", 60)]);
        let mut zip = PlateZip::open(&path).unwrap();
        assert!(zip.read("a", MOST_ENTRY_BYTES).unwrap().is_some());
        assert!(zip.read("nothing", MOST_ENTRY_BYTES).unwrap().is_none());
        assert!(zip.read("b", MOST_ENTRY_BYTES).is_err());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn damaged_plates_are_refused_not_crashed_on() {
        let mut doc = Document::new();
        let id = doc.add_mesh("cup".into(), box_mesh([0.0; 3], [10.0, 12.0, 8.0]));
        doc.add_support_at(Vec3::new(2.0, 2.0, 0.0), id);
        doc.punch_bottom_drain(id);
        doc.paint_all(id, crate::paint::TEXTURE, crate::paint::TEXTURE);
        let data = PlateData {
            objects: doc.objects.clone(),
            supports: doc.supports.clone(),
            drains: doc.drains.clone(),
            ..Default::default()
        };
        let path = std::env::temp_dir().join(format!("amber-hurt-{}.amber", std::process::id()));
        write_plate(&path, &data).unwrap();
        let whole = std::fs::read(&path).unwrap();
        let mut zip = PlateZip::open(&path).unwrap();
        let names: Vec<String> = zip
            .zip
            .file_names()
            .filter_map(Result::ok)
            .map(|n| n.into_owned())
            .collect();
        let parts: Vec<(String, Vec<u8>)> = names
            .into_iter()
            .map(|name| {
                let raw = zip.read(&name, MOST_ENTRY_BYTES).unwrap().unwrap();
                (name, raw)
            })
            .collect();
        drop(zip);
        let read = |bytes: &[u8]| {
            std::fs::write(&path, bytes).unwrap();
            let _ = summary(&path);
            if let Ok(back) = read_plate(&path) {
                // What opens must be fit to work with.
                let mut doc = Document::new();
                doc.load_plate(back.objects, back.supports, back.drains);
                let _ = doc.solids();
            }
        };
        crate::damage::check("the file", &whole, 120, &read);
        // Inside the zip, where its checksums do not catch it first.
        for (hurt, raw) in &parts {
            crate::damage::check(hurt, raw, 120, |bytes| {
                let mut out = std::io::Cursor::new(Vec::new());
                let mut zip = ZipWriter::new(&mut out);
                for (name, raw) in &parts {
                    zip.start_file(name, SimpleFileOptions::default()).unwrap();
                    zip.write_all(if name == hurt { bytes } else { raw })
                        .unwrap();
                }
                zip.finish().unwrap();
                read(out.get_ref());
            });
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_damaged_mesh_is_refused() {
        let mesh = box_mesh([0.0; 3], [10.0; 3]);
        let good = encode_mesh(&mesh);
        assert!(decode_mesh(&good).is_ok());
        // A triangle on a corner the mesh does not have.
        let mut bad = good.clone();
        let last = bad.len() - 4;
        bad[last..].copy_from_slice(&999u32.to_le_bytes());
        assert!(decode_mesh(&bad).is_err());
        // A position that is not a number.
        let mut bad = good.clone();
        bad[12..16].copy_from_slice(&f32::NAN.to_le_bytes());
        assert!(decode_mesh(&bad).is_err());
        // Part of a triangle.
        let mut bad = good.clone();
        bad[8..12].copy_from_slice(&(mesh.indices.len() as u32 - 1).to_le_bytes());
        assert!(decode_mesh(&bad).is_err());
    }

    #[test]
    fn plates_saved_before_raft_kinds_open_with_skates() {
        let doc = {
            let mut doc = Document::new();
            doc.add_mesh("cup".into(), box_mesh([0.0, 0.0, 0.0], [10.0, 12.0, 8.0]));
            doc
        };
        let mut json = serde_json::to_value(doc.objects[0].support).unwrap();
        json.as_object_mut().unwrap().remove("raft_kind").unwrap();
        let old: crate::scene::ModelSupport = serde_json::from_value(json).unwrap();
        assert_eq!(old.raft_kind, crate::supports::RaftKind::Skate);
    }

    #[test]
    fn a_picture_texture_travels_with_the_plate() {
        use crate::texture::{Heightmap, Pattern, Texture};
        let mut doc = Document::new();
        let id = doc.add_mesh("knob".into(), box_mesh([0.0, 0.0, 0.0], [20.0, 20.0, 10.0]));
        assert!(doc.paint_all(id, crate::paint::TEXTURE, crate::paint::TEXTURE));
        // A small picture of stripes, as someone would add it.
        let mut png = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut png, 16, 16);
            encoder.set_color(png::ColorType::Grayscale);
            let mut writer = encoder.write_header().unwrap();
            let data: Vec<u8> = (0..256)
                .map(|i| if (i % 16) < 8 { 30 } else { 220 })
                .collect();
            writer.write_image_data(&data).unwrap();
        }
        let map = Heightmap::from_picture(&png, "stripes.png").unwrap();
        let picture = crate::texture::add_picture(map);
        let texture = Texture {
            pattern: Pattern::Custom(picture),
            depth_mm: 0.5,
            size_mm: 3.0,
            ..Texture::default()
        };
        assert!(doc.set_texture(id, texture));
        let path = std::env::temp_dir().join(format!("amber-picture-{}.amber", std::process::id()));
        let data = PlateData {
            machine_id: "anycubic-photon-m3-max".into(),
            rotate_180: false,
            mirror_x: false,
            mirror_y: false,
            settings: PrintSettings::default(),
            objects: doc.objects.clone(),
            supports: Vec::new(),
            drains: Vec::new(),
            ..Default::default()
        };
        write_plate(&path, &data).unwrap();
        // Opened on another computer: the picture is not in its library.
        crate::texture::forget_picture(picture);
        assert!(crate::texture::picture(picture).is_none());
        let back = read_plate(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(back.objects[0].texture, texture);
        let found = crate::texture::picture(picture).expect("the picture came back");
        assert_eq!(found.name, "stripes");
        assert!(back.objects[0].paint.is_some());
    }

    #[test]
    fn a_drawing_comes_back_with_its_svg() {
        let mut doc = Document::new();
        let id = doc.add_mesh("tag".into(), box_mesh([0.0, 0.0, 0.0], [40.0, 20.0, 5.0]));
        let label = crate::label::Label {
            art: Some(crate::art::Art {
                name: "dot.svg".into(),
                svg: r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><circle cx="5" cy="5" r="5"/></svg>"#
                    .into(),
                width_mm: 8.0,
                mirror: true,
            }),
            ..crate::label::Label::default()
        };
        let (art, _) = doc
            .add_label(
                id,
                Vec3::new(20.0, 10.0, 5.0),
                Vec3::Z,
                Vec3::Y,
                &label,
                false,
            )
            .unwrap();
        let path = std::env::temp_dir().join(format!("amber-art-{}.amber", std::process::id()));
        let data = PlateData {
            machine_id: "anycubic-photon-m3-max".into(),
            rotate_180: false,
            mirror_x: false,
            mirror_y: false,
            settings: PrintSettings::default(),
            objects: doc.objects.clone(),
            supports: Vec::new(),
            drains: Vec::new(),
            ..Default::default()
        };
        write_plate(&path, &data).unwrap();
        let back = read_plate(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        let saved = back.objects.iter().find(|o| o.id == art).unwrap();
        assert_eq!(
            saved.label.as_deref(),
            doc.object(art).unwrap().label.as_deref()
        );
        assert_eq!(saved.name, "SVG \"dot.svg\"");
    }

    #[test]
    fn text_comes_back_editable() {
        let mut doc = Document::new();
        let id = doc.add_mesh("tag".into(), box_mesh([0.0, 0.0, 0.0], [40.0, 20.0, 5.0]));
        let label = crate::label::Label {
            text: "Two\nlines".into(),
            ..crate::label::Label::default()
        };
        let (text, _) = doc
            .add_label(
                id,
                Vec3::new(20.0, 10.0, 5.0),
                Vec3::Z,
                Vec3::Y,
                &label,
                true,
            )
            .unwrap();
        let path = std::env::temp_dir().join(format!("amber-text-{}.amber", std::process::id()));
        let data = PlateData {
            machine_id: "anycubic-photon-m3-max".into(),
            rotate_180: false,
            mirror_x: false,
            mirror_y: false,
            settings: PrintSettings::default(),
            objects: doc.objects.clone(),
            supports: Vec::new(),
            drains: Vec::new(),
            ..Default::default()
        };
        write_plate(&path, &data).unwrap();
        let back = read_plate(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        let saved = back.objects.iter().find(|o| o.id == text).unwrap();
        assert_eq!(saved.kind, VolumeKind::Negative);
        assert_eq!(
            saved.label.as_deref(),
            doc.object(text).unwrap().label.as_deref()
        );
        let plain = back.objects.iter().find(|o| o.id == id).unwrap();
        assert!(plain.label.is_none());
    }
}
