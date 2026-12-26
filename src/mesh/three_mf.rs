//! 3MF packages: a ZIP of XML model parts. The root part's build places
//! objects by transforms. An object is a mesh, or other objects placed by
//! transforms of their own, perhaps kept in other parts of the package, as
//! Bambu Studio and Orca Slicer save them.

use super::Mesh;
use anyhow::{Context, Result, anyhow, bail, ensure};
use std::borrow::Cow;
use std::collections::HashMap;
use std::io::Read;
use std::path::Path;

/// More triangles than any plate prints: a file whose objects place one
/// another over and over stops here instead of filling memory.
const MOST_TRIANGLES: usize = 50_000_000;
/// What placing an object counts for beside its triangles.
const AN_OBJECT: usize = 50;
/// Objects inside objects, at most this deep.
const DEEPEST: u32 = 32;

/// The most a 3MF's model part and its relationships may unpack to.
const MOST_MODEL_BYTES: u64 = 512 * 1024 * 1024;
const MOST_RELS_BYTES: u64 = 1024 * 1024;
/// What all the model parts of a small file may unpack to together, however
/// well they are packed.
const SPARE_BYTES: u64 = 64 * 1024 * 1024;

/// Each object the package builds, placed as the file places it and named
/// by its object (`model` when the object has no name). A package with no
/// build gives every object that has a mesh, where its mesh lies.
pub(super) fn load(path: &Path) -> Result<Vec<(String, Mesh)>> {
    let file = std::fs::File::open(path)?;
    // XML packs to a tenth or so, nowhere near a hundredth.
    let mut room = SPARE_BYTES.saturating_add(file.metadata()?.len().saturating_mul(100));
    let mut zip = zip::ZipArchive::new(file).map_err(|err| anyhow!("3MF zip: {err}"))?;
    let mut parts = HashMap::new();
    let mut rels = String::new();
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).map_err(|err| anyhow!("3MF entry: {err}"))?;
        let name = entry.name().map(|n| n.to_string()).unwrap_or_default();
        let key = part_key(&name);
        // Each part read up to a limit, so a small file that unpacks to
        // gigabytes is refused before it fills the memory.
        if key.ends_with(".model") {
            let most = MOST_MODEL_BYTES.min(room);
            let mut xml = String::new();
            (&mut entry)
                .take(most + 1)
                .read_to_string(&mut xml)
                .map_err(|err| anyhow!("3MF read {name}: {err}"))?;
            ensure!(
                xml.len() as u64 <= most,
                "3MF part {name} unpacks to more than {} MiB, far more than it should",
                most >> 20
            );
            room -= xml.len() as u64;
            let part = read_part(&xml).with_context(|| format!("3MF part {name}"))?;
            parts.insert(key, part);
        } else if key == "/_rels/.rels" {
            (&mut entry)
                .take(MOST_RELS_BYTES + 1)
                .read_to_string(&mut rels)
                .map_err(|err| anyhow!("3MF read {name}: {err}"))?;
            ensure!(
                rels.len() as u64 <= MOST_RELS_BYTES,
                "3MF relationships part unpacks to more than 1 MiB"
            );
        }
    }
    build(&parts, &rels)
}

/// The meshes `parts` build, from the root part the relationships `rels`
/// name.
fn build(parts: &HashMap<String, Part>, rels: &str) -> Result<Vec<(String, Mesh)>> {
    let mut keys: Vec<&String> = parts.keys().collect();
    keys.sort();
    let named = tags(rels)
        .filter(|tag| tag.name == "Relationship" && !tag.closing)
        .find(|tag| attr(tag, "Type").is_some_and(|kind| kind.ends_with("/3dmodel")))
        .and_then(|tag| attr(&tag, "Target").map(|target| part_key(&target)));
    let Some(root) = named.filter(|key| parts.contains_key(key)).or_else(|| {
        keys.iter()
            .find(|key| !parts[**key].items.is_empty())
            .or(keys.first())
            .map(|key| (*key).clone())
    }) else {
        bail!("3MF archive has no model part");
    };
    let scale = parts[&root].scale;
    let mut out = Vec::new();
    if parts[&root].items.is_empty() {
        for key in keys {
            let mut ids: Vec<&u32> = parts[key].objects.keys().collect();
            ids.sort();
            for id in ids {
                let object = &parts[key].objects[id];
                if !object.mesh.indices.is_empty() {
                    out.push((object.name.clone(), object.mesh.clone()));
                }
            }
        }
    } else {
        let mut placed = 0;
        for item in &parts[&root].items {
            let key = item.path.as_deref().unwrap_or(&root);
            let mut mesh = Mesh::empty();
            place(parts, key, item.id, item.at, 0, &mut mesh, &mut placed)?;
            let name = parts[key].objects[&item.id].name.clone();
            out.push((name, mesh));
        }
    }
    out.retain(|(_, mesh)| !mesh.indices.is_empty());
    ensure!(!out.is_empty(), "3MF model has no triangles");
    if scale != 1.0 {
        for (_, mesh) in &mut out {
            for p in &mut mesh.vertices {
                *p = p.map(|c| c * scale);
            }
        }
    }
    Ok(out)
}

/// Adds object `id` of part `key` to `out`, moved by `at`, with the objects
/// it places. `placed` counts the triangles added so far, and each object as
/// some: empty ones that place one another twice over would never end.
fn place(
    parts: &HashMap<String, Part>,
    key: &str,
    id: u32,
    at: Affine,
    depth: u32,
    out: &mut Mesh,
    placed: &mut usize,
) -> Result<()> {
    ensure!(depth < DEEPEST, "3MF objects place one another in a loop");
    let object = parts
        .get(key)
        .and_then(|part| part.objects.get(&id))
        .with_context(|| format!("3MF names object {id} in {key}, and the file has none"))?;
    *placed += AN_OBJECT + object.mesh.indices.len() / 3;
    ensure!(
        *placed <= MOST_TRIANGLES
            && out.vertices.len() + object.mesh.vertices.len() <= 3 * MOST_TRIANGLES,
        "3MF places more than {MOST_TRIANGLES} triangles"
    );
    let base = out.vertices.len() as u32;
    out.vertices
        .extend(object.mesh.vertices.iter().map(|&p| at.apply(p)));
    // A mirror turns the faces inside out: wind them back.
    let flip = at.mirrors();
    for t in object.mesh.indices.chunks_exact(3) {
        let [a, b, c] = [t[0] + base, t[1] + base, t[2] + base];
        out.indices
            .extend_from_slice(&if flip { [a, c, b] } else { [a, b, c] });
    }
    for child in &object.components {
        let inner = child.path.as_deref().unwrap_or(key);
        place(
            parts,
            inner,
            child.id,
            at.after(&child.at),
            depth + 1,
            out,
            placed,
        )?;
    }
    Ok(())
}

/// What one model part holds.
struct Part {
    /// Millimetres in one of the part's units.
    scale: f32,
    objects: HashMap<u32, Object>,
    /// The build: the objects the package prints, and where.
    items: Vec<Placed>,
}

struct Object {
    name: String,
    mesh: Mesh,
    components: Vec<Placed>,
}

/// An object placed by a transform: one in another part when `path` says.
struct Placed {
    path: Option<String>,
    id: u32,
    at: Affine,
}

fn read_part(xml: &str) -> Result<Part> {
    let mut part = Part {
        scale: 1.0,
        objects: HashMap::new(),
        items: Vec::new(),
    };
    let mut current: Option<(u32, Object)> = None;
    let mut in_build = false;
    let mut rest = xml;
    while let Some((tag, after)) = next_tag(rest) {
        rest = after;
        match (tag.name, tag.closing) {
            ("model", false) => part.scale = unit_scale(attr(&tag, "unit").as_deref()),
            ("object", false) => {
                let id = number(&tag, "id").context("an object has no id")?;
                let object = Object {
                    name: attr(&tag, "name").map_or_else(|| "model".into(), Cow::into_owned),
                    mesh: Mesh::empty(),
                    components: Vec::new(),
                };
                if tag.empty {
                    part.objects.insert(id, object);
                } else {
                    current = Some((id, object));
                }
            }
            ("object", true) => {
                if let Some((id, object)) = current.take() {
                    let n = object.mesh.vertices.len();
                    if let Some(&bad) = object.mesh.indices.iter().find(|&&i| i as usize >= n) {
                        bail!("object {id} has a triangle on corner {bad} of {n}");
                    }
                    part.objects.insert(id, object);
                }
            }
            // The long lists of corners and triangles are read on every
            // core.
            ("vertices", false) if !tag.empty => {
                if let Some((id, object)) = &mut current {
                    let (list, after) = block(rest, tag.qualified)
                        .with_context(|| format!("object {id}'s corners never end"))?;
                    rest = after;
                    object.mesh.vertices =
                        read_list(list, "vertex", corner).with_context(|| {
                            format!("object {id} has a corner whose position is not a number")
                        })?;
                }
            }
            ("triangles", false) if !tag.empty => {
                if let Some((id, object)) = &mut current {
                    let (list, after) = block(rest, tag.qualified)
                        .with_context(|| format!("object {id}'s triangles never end"))?;
                    rest = after;
                    let triangles = read_list(list, "triangle", triangle).with_context(|| {
                        format!("object {id} has a triangle without three corners")
                    })?;
                    object.mesh.indices = triangles.concat();
                }
            }
            ("component", false) => {
                if let Some((_, object)) = &mut current {
                    object.components.push(placed(&tag)?);
                }
            }
            ("build", false) => in_build = !tag.empty,
            ("build", true) => in_build = false,
            ("item", false) if in_build => part.items.push(placed(&tag)?),
            _ => {}
        }
    }
    Ok(part)
}

/// The text inside an element whose start tag was just read: up to the
/// tag that closes `qualified`, and the text after that tag.
fn block<'a>(rest: &'a str, qualified: &str) -> Option<(&'a str, &'a str)> {
    let at = rest.find(&format!("</{qualified}"))?;
    let end = at + rest[at..].find('>')?;
    Some((&rest[..at], &rest[end + 1..]))
}

/// Every `name` tag in `list`, read by `read`, in order: the list is cut
/// into pieces at tags and the pieces read on every core. None when a tag
/// does not read.
fn read_list<T: Send + Clone>(
    list: &str,
    name: &str,
    read: impl Fn(&Tag) -> Option<T> + Sync,
) -> Option<Vec<T>> {
    use rayon::prelude::*;
    let bytes = list.as_bytes();
    // A comment could hold a `<` where a cut would land, so a list with
    // one is read in one piece.
    let count = if list.len() < 1 << 16 || list.contains("<!") {
        1
    } else {
        rayon::current_num_threads() * 4
    };
    let step = list.len() / count + 1;
    let mut cuts = vec![0];
    while let Some(&last) = cuts.last()
        && last < list.len()
    {
        let from = (last + step).min(list.len());
        let next = bytes[from..]
            .iter()
            .position(|&b| b == b'<')
            .map_or(list.len(), |k| from + k);
        cuts.push(next);
    }
    let pieces: Option<Vec<Vec<T>>> = cuts
        .par_windows(2)
        .map(|w| {
            let mut out = Vec::new();
            let mut rest = &list[w[0]..w[1]];
            while let Some((tag, after)) = next_tag(rest) {
                rest = after;
                if tag.name == name && !tag.closing {
                    out.push(read(&tag)?);
                }
            }
            Some(out)
        })
        .collect();
    Some(pieces?.concat())
}

/// A `vertex` tag's position, when it has three numbers.
fn corner(tag: &Tag) -> Option<[f32; 3]> {
    let mut p = [f32::NAN; 3];
    for (name, value) in attributes(tag.attrs) {
        let k = match name {
            "x" => 0,
            "y" => 1,
            "z" => 2,
            _ => continue,
        };
        p[k] = value.trim().parse().unwrap_or(f32::NAN);
    }
    p.iter().all(|c| c.is_finite()).then_some(p)
}

/// A `triangle` tag's three corners.
fn triangle(tag: &Tag) -> Option<[u32; 3]> {
    let mut t = [None; 3];
    for (name, value) in attributes(tag.attrs) {
        let k = match name {
            "v1" => 0,
            "v2" => 1,
            "v3" => 2,
            _ => continue,
        };
        t[k] = value.trim().parse::<u32>().ok();
    }
    let [Some(a), Some(b), Some(c)] = t else {
        return None;
    };
    Some([a, b, c])
}

fn placed(tag: &Tag) -> Result<Placed> {
    let id = number(tag, "objectid").context("a component or build item names no object")?;
    let at = match attr(tag, "transform") {
        Some(text) => {
            Affine::parse(&text).with_context(|| format!("a transform reads {text:?}"))?
        }
        None => Affine::IDENTITY,
    };
    Ok(Placed {
        path: attr(tag, "path").map(|path| part_key(&path)),
        id,
        at,
    })
}

fn number(tag: &Tag, key: &str) -> Option<u32> {
    attr(tag, key)?.trim().parse().ok()
}

/// A part's name as a key: from the package root, in lower case, as the
/// package's own names and the paths in its parts may spell it either way.
fn part_key(name: &str) -> String {
    format!(
        "/{}",
        name.replace('\\', "/")
            .trim_start_matches('/')
            .to_ascii_lowercase()
    )
}

fn unit_scale(unit: Option<&str>) -> f32 {
    match unit.unwrap_or("millimeter").to_ascii_lowercase().as_str() {
        "micron" => 0.001,
        "centimeter" => 10.0,
        "inch" => 25.4,
        "foot" => 304.8,
        "meter" => 1000.0,
        _ => 1.0,
    }
}

/// A 3D affine map: the rows of a 3 × 4 matrix applied to points as
/// columns.
#[derive(Clone, Copy, Debug)]
struct Affine([[f64; 4]; 3]);

impl Affine {
    const IDENTITY: Self = Self([
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
    ]);

    /// A 3MF transform: twelve numbers, `m00 m01 m02 m10 … m32`, of a 4 × 3
    /// matrix that points multiply as rows, its last row the move.
    fn parse(text: &str) -> Option<Self> {
        let m: Vec<f64> = text
            .split_whitespace()
            .map(|v| v.parse().ok())
            .collect::<Option<_>>()?;
        (m.len() == 12 && m.iter().all(|v| v.is_finite())).then(|| {
            Self(std::array::from_fn(|i| {
                [m[i], m[3 + i], m[6 + i], m[9 + i]]
            }))
        })
    }

    /// This map after `inner`: points go through `inner` first.
    fn after(&self, inner: &Self) -> Self {
        let (a, b) = (&self.0, &inner.0);
        Self(std::array::from_fn(|i| {
            std::array::from_fn(|j| {
                let turned: f64 = (0..3).map(|k| a[i][k] * b[k][j]).sum();
                if j == 3 { turned + a[i][3] } else { turned }
            })
        }))
    }

    fn apply(&self, p: [f32; 3]) -> [f32; 3] {
        let [x, y, z] = p.map(f64::from);
        self.0
            .map(|row| (row[0] * x + row[1] * y + row[2] * z + row[3]) as f32)
    }

    /// Whether the map turns shapes inside out, as a mirror does.
    fn mirrors(&self) -> bool {
        let m = &self.0;
        let det = m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
            - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
            + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0]);
        det < 0.0
    }
}

/// One tag of an XML text.
struct Tag<'a> {
    /// Its name, without a namespace prefix.
    name: &'a str,
    /// Its name as written, with any prefix.
    qualified: &'a str,
    /// The text of its attributes.
    attrs: &'a str,
    /// `</name>`.
    closing: bool,
    /// `<name/>`, which opens and closes at once.
    empty: bool,
}

/// The tags of an XML text in order. Comments, declarations, character data
/// and the text between tags are passed over.
fn tags(xml: &str) -> impl Iterator<Item = Tag<'_>> {
    let mut rest = xml;
    std::iter::from_fn(move || {
        let (tag, after) = next_tag(rest)?;
        rest = after;
        Some(tag)
    })
}

/// The next tag in `xml`, and the text after it.
fn next_tag(xml: &str) -> Option<(Tag<'_>, &str)> {
    let mut rest = xml;
    loop {
        let at = rest.find('<')?;
        rest = &rest[at + 1..];
        if rest.starts_with(['!', '?']) {
            let close = if rest.starts_with("!--") {
                "-->"
            } else if rest.starts_with("![CDATA[") {
                "]]>"
            } else if rest.starts_with('?') {
                "?>"
            } else {
                ">"
            };
            rest = &rest[rest.find(close)? + close.len()..];
            continue;
        }
        let end = tag_end(rest)?;
        let mut body = &rest[..end];
        let after = &rest[end + 1..];
        let closing = body.starts_with('/');
        if closing {
            body = &body[1..];
        }
        let empty = body.ends_with('/');
        if empty {
            body = &body[..body.len() - 1];
        }
        let (qualified, attrs) =
            body.split_at(body.find(char::is_whitespace).unwrap_or(body.len()));
        let name = qualified.rsplit(':').next().unwrap_or(qualified);
        let tag = Tag {
            name,
            qualified,
            attrs,
            closing,
            empty,
        };
        return Some((tag, after));
    }
}

/// Where a tag that starts `text` ends: its first `>` outside a quoted
/// value.
fn tag_end(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let first = text.find('>')?;
    // Mostly the values use one kind of quote and hold no `>`: the first
    // `>` is the end when the quotes before it pair up.
    let head = &bytes[..first];
    let (double, single) = head.iter().fold((0, 0), |(d, s), &b| {
        (d + usize::from(b == b'"'), s + usize::from(b == b'\''))
    });
    if (single == 0 && double % 2 == 0) || (double == 0 && single % 2 == 0) {
        return Some(first);
    }
    let mut quote = None;
    bytes.iter().position(|&b| match quote {
        Some(q) => {
            if b == q {
                quote = None;
            }
            false
        }
        None if b == b'"' || b == b'\'' => {
            quote = Some(b);
            false
        }
        None => b == b'>',
    })
}

/// A tag's attributes: each name without its namespace prefix, and its
/// value as written.
fn attributes(attrs: &str) -> impl Iterator<Item = (&str, &str)> {
    let mut rest = attrs;
    std::iter::from_fn(move || {
        let eq = rest.find('=')?;
        let name = rest[..eq].trim();
        let after = rest[eq + 1..].trim_start();
        let quote = after.chars().next().filter(|&c| c == '"' || c == '\'')?;
        let value = &after[1..];
        let close = value.find(quote)?;
        rest = &value[close + 1..];
        Some((name.rsplit(':').next().unwrap_or(name), &value[..close]))
    })
}

/// The value of a tag's attribute `key`, entities turned back into
/// characters.
fn attr<'a>(tag: &Tag<'a>, key: &str) -> Option<Cow<'a, str>> {
    attributes(tag.attrs)
        .find(|&(name, _)| name == key)
        .map(|(_, value)| unescape(value))
}

/// XML text with its entities turned back into characters.
fn unescape(text: &str) -> Cow<'_, str> {
    if !text.contains('&') {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let Some(end) = rest.find(';').filter(|&e| e <= 10) else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let entity = &rest[1..end];
        let ch = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => entity
                .strip_prefix("#x")
                .and_then(|h| u32::from_str_radix(h, 16).ok())
                .or_else(|| entity.strip_prefix('#').and_then(|d| d.parse().ok()))
                .and_then(char::from_u32),
        };
        match ch {
            Some(c) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    Cow::Owned(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CUBE: &str = r#"<mesh><vertices>
<vertex x="0" y="0" z="0"/><vertex x="10" y="0" z="0"/><vertex x="10" y="10" z="0"/><vertex x="0" y="10" z="0"/>
<vertex x="0" y="0" z="10"/><vertex x="10" y="0" z="10"/><vertex x="10" y="10" z="10"/><vertex x="0" y="10" z="10"/>
</vertices><triangles>
<triangle v1="0" v2="2" v3="1"/><triangle v1="0" v2="3" v3="2"/><triangle v1="4" v2="5" v3="6"/><triangle v1="4" v2="6" v3="7"/>
<triangle v1="0" v2="1" v3="5"/><triangle v1="0" v2="5" v3="4"/><triangle v1="1" v2="2" v3="6"/><triangle v1="1" v2="6" v3="5"/>
<triangle v1="2" v2="3" v3="7"/><triangle v1="2" v2="7" v3="6"/><triangle v1="3" v2="0" v3="4"/><triangle v1="3" v2="4" v3="7"/>
</triangles></mesh>"#;

    #[test]
    fn empty_objects_placed_over_and_over_end() {
        // Each places the next twice: four billion by the last.
        let mut xml = String::from(r#"<model unit="millimeter"><resources>"#);
        for id in 1..=30 {
            let next = id + 1;
            xml += &format!(
                r#"<object id="{id}"><components><component objectid="{next}"/><component objectid="{next}"/></components></object>"#
            );
        }
        xml += &format!(r#"<object id="31">{CUBE}</object></resources>"#);
        xml += r#"<build><item objectid="1"/></build></model>"#;
        let hollow = xml.replace(CUBE, "<mesh><vertices/><triangles/></mesh>");
        for xml in [&xml, &hollow] {
            assert!(build(&parts(&[("3D/a.model", xml)]), "").is_err());
        }
    }

    fn parts(list: &[(&str, &str)]) -> HashMap<String, Part> {
        list.iter()
            .map(|(name, xml)| (part_key(name), read_part(xml).unwrap()))
            .collect()
    }

    fn bounds(mesh: &Mesh) -> ([f32; 3], [f32; 3]) {
        mesh.bounds().unwrap()
    }

    fn near(a: [f32; 3], b: [f32; 3]) -> bool {
        a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-4)
    }

    /// Twice the signed volume of a closed mesh: positive when its faces
    /// wind outward.
    fn volume(mesh: &Mesh) -> f32 {
        mesh.indices
            .chunks_exact(3)
            .map(|t| {
                let [a, b, c] =
                    [0, 1, 2].map(|k| glam::Vec3::from_array(mesh.vertices[t[k] as usize]));
                a.dot(b.cross(c))
            })
            .sum::<f32>()
            / 6.0
    }

    #[test]
    fn items_are_placed_by_their_transforms() {
        let xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!-- a comment with <tags> inside -->
<model unit="centimeter" xmlns="http://schemas.microsoft.com/3dmanufacturing/core/2015/02">
<resources><object id="7" name="Lid &amp; box" type="model">{CUBE}</object></resources>
<build><item objectid="7" transform="1 0 0 0 1 0 0 0 1 5 0 0"/>
<item objectid='7' transform='0 1 0 -1 0 0 0 0 1 0 0 0'/></build></model>"#
        );
        let built = build(&parts(&[("3D/3dmodel.model", &xml)]), "").unwrap();
        assert_eq!(built.len(), 2);
        assert_eq!(built[0].0, "Lid & box");
        // Centimetres: the 10 unit cube is 100 mm, moved 50 mm along X.
        assert!(near(bounds(&built[0].1).0, [50.0, 0.0, 0.0]));
        assert!(near(bounds(&built[0].1).1, [150.0, 100.0, 100.0]));
        // A quarter turn about Z puts the cube on the -X side.
        assert!(near(bounds(&built[1].1).0, [-100.0, 0.0, 0.0]));
        assert!(near(bounds(&built[1].1).1, [0.0, 100.0, 100.0]));
        assert!(volume(&built[1].1) > 0.0);
    }

    #[test]
    fn components_in_other_parts_are_found_and_mirrors_wound_back() {
        let root = r#"<model unit="millimeter" xmlns:p="http://schemas.microsoft.com/3dmanufacturing/production/2015/06">
<resources><object id="2" p:UUID="x" type="model"><components>
<p:component p:path="/3D/Objects/object_1.model" objectid="1" transform="1 0 0 0 1 0 0 0 1 0 0 20"/>
<component p:path="/3D/Objects/object_1.model" objectid="1" transform="-1 0 0 0 1 0 0 0 1 0 0 0"/>
</components></object></resources>
<build><item objectid="2" transform="1 0 0 0 1 0 0 0 1 100 100 0" printable="1"/></build></model>"#;
        let object = format!(
            r#"<model unit="millimeter"><resources><object id="1" type="model">{CUBE}</object></resources><build/></model>"#
        );
        let rels = r#"<Relationships><Relationship Target="/3D/3dmodel.model" Id="rel-1" Type="http://schemas.microsoft.com/3dmanufacturing/2013/01/3dmodel"/></Relationships>"#;
        let built = build(
            &parts(&[
                ("3D/Objects/object_1.model", &object),
                ("3D/3dmodel.model", root),
            ]),
            rels,
        )
        .unwrap();
        assert_eq!(built.len(), 1);
        let (name, mesh) = &built[0];
        assert_eq!(name, "model");
        assert_eq!(mesh.triangle_count(), 24);
        // One cube lifted 20 mm, one mirrored onto the -X side, both moved
        // to 100, 100.
        assert!(near(bounds(mesh).0, [90.0, 100.0, 0.0]));
        assert!(near(bounds(mesh).1, [110.0, 110.0, 30.0]));
        // The mirrored cube's faces still wind outward.
        assert!((volume(mesh) - 2000.0).abs() < 1e-2, "{}", volume(mesh));
    }

    #[test]
    fn a_package_without_a_build_gives_each_mesh() {
        let xml = format!(
            r#"<model><resources><object id="3" name="a">{CUBE}</object><object id="4">{CUBE}</object></resources></model>"#
        );
        let built = build(&parts(&[("3D/model.model", &xml)]), "").unwrap();
        let names: Vec<&str> = built.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["a", "model"]);
    }

    /// A package laid out as Bambu Studio and Orca Slicer save one: the
    /// meshes in a part of their own, placed by the root part's components.
    pub(crate) fn write_split_package(path: &Path) {
        let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        let options = zip::write::SimpleFileOptions::default();
        let object = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><model unit="millimeter"><resources><object id="1" type="model">{CUBE}</object></resources><build/></model>"#
        );
        let root = r#"<?xml version="1.0" encoding="UTF-8"?>
<model unit="millimeter" xmlns:p="http://schemas.microsoft.com/3dmanufacturing/production/2015/06">
<resources>
<object id="2" name="Base" type="model"><components><component p:path="/3D/Objects/object_1.model" objectid="1"/></components></object>
<object id="3" name="Tower" type="model"><components><component p:path="/3D/Objects/object_1.model" objectid="1" transform="1 0 0 0 1 0 0 0 3 0 0 0"/></components></object>
</resources>
<build><item objectid="2" transform="1 0 0 0 1 0 0 0 1 100 100 0"/><item objectid="3" transform="1 0 0 0 1 0 0 0 1 130 100 0"/></build>
</model>"#;
        let rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Target="/3D/3dmodel.model" Id="rel-1" Type="http://schemas.microsoft.com/3dmanufacturing/2013/01/3dmodel"/></Relationships>"#;
        for (name, text) in [
            ("_rels/.rels", rels),
            ("3D/Objects/object_1.model", object.as_str()),
            ("3D/3dmodel.model", root),
        ] {
            zip.start_file(name, options).unwrap();
            std::io::Write::write_all(&mut zip, text.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
    }

    #[test]
    fn a_split_package_loads_each_object_in_its_place() {
        let path = std::env::temp_dir().join(format!("amber-split-{}.3mf", std::process::id()));
        write_split_package(&path);
        let built = load(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        let names: Vec<&str> = built.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["Base", "Tower"]);
        assert!(near(bounds(&built[0].1).0, [100.0, 100.0, 0.0]));
        assert!(near(bounds(&built[1].1).1, [140.0, 110.0, 30.0]));
    }

    /// A grid of `n` × `n` corners with uneven heights, two triangles a
    /// cell.
    fn grid(n: u32) -> Mesh {
        let mut mesh = Mesh::empty();
        for j in 0..n {
            for i in 0..n {
                let z = ((i * 7 + j * 13) % 29) as f32 * 0.137 - 1.9;
                mesh.vertices
                    .push([i as f32 * 0.37 - 11.1, j as f32 / 3.0, z]);
            }
        }
        for j in 0..n - 1 {
            for i in 0..n - 1 {
                let a = j * n + i;
                mesh.indices
                    .extend_from_slice(&[a, a + 1, a + n + 1, a, a + n + 1, a + n]);
            }
        }
        mesh
    }

    /// A mesh's lists as a 3MF object holds them, with a namespace prefix.
    fn lists(mesh: &Mesh) -> String {
        let mut xml = String::from("<m:vertices>\n");
        for v in &mesh.vertices {
            xml += &format!("<m:vertex x=\"{}\" y='{}' z=\"{}\"/>\n", v[0], v[1], v[2]);
        }
        xml += "</m:vertices><m:triangles>\n";
        for t in mesh.indices.chunks_exact(3) {
            xml += &format!(
                "<m:triangle v1=\"{}\" v2=\"{}\" v3=\"{}\"/>\n",
                t[0], t[1], t[2]
            );
        }
        xml + "</m:triangles>"
    }

    #[test]
    fn long_lists_are_read_in_pieces_and_come_out_in_order() {
        let mesh = grid(150);
        let text = lists(&mesh);
        assert!(text.len() > 1 << 19, "the lists must be long enough to cut");
        let model = |lists: &str| {
            format!(
                "<m:model><m:resources><m:object id='1' name='a > b'><m:mesh>{lists}</m:mesh></m:object></m:resources></m:model>"
            )
        };
        let read = |lists: &str| {
            read_part(&model(lists)).map(|mut part| {
                let object = part.objects.remove(&1).unwrap();
                assert_eq!(object.name, "a > b");
                object.mesh
            })
        };
        let got = read(&text).unwrap();
        assert_eq!(got.vertices, mesh.vertices);
        assert_eq!(got.indices, mesh.indices);
        // A comment with tags in it, in the middle of a list.
        let middle = text.len() / 3;
        let at = middle + text[middle..].find('<').unwrap();
        let commented = format!(
            "{}<!-- <m:vertex x=\"1\"/> < -->{}",
            &text[..at],
            &text[at..]
        );
        let got = read(&commented).unwrap();
        assert_eq!(got.vertices, mesh.vertices);
        assert_eq!(got.indices, mesh.indices);
        // One corner that is not a number, far into the list.
        let mut bad = mesh.clone();
        bad.vertices[20_000][2] = f32::INFINITY;
        let err = read(&lists(&bad)).unwrap_err();
        assert!(format!("{err:#}").contains("not a number"), "{err:#}");
        // One triangle naming a corner past what a u32 holds, far into the
        // list.
        let wild = text.replacen(
            &format!("v1=\"{}\"", mesh.indices[30_000 * 3]),
            "v1=\"4294967296\"",
            1,
        );
        assert!(wild.find("4294967296").unwrap() > text.len() / 2);
        let err = read(&wild).unwrap_err();
        assert!(format!("{err:#}").contains("three corners"), "{err:#}");
        // A list that never ends.
        let cut = &text[..text.find("</m:vertices>").unwrap()];
        assert!(read(cut).is_err());
    }

    #[test]
    fn broken_packages_are_refused() {
        let bad_corner = r#"<model><resources><object id="1"><mesh><vertices><vertex x="0" y="0" z="0"/></vertices>
<triangles><triangle v1="0" v2="1" v3="2"/></triangles></mesh></object></resources></model>"#;
        assert!(read_part(bad_corner).is_err());
        let not_a_number = r#"<model><resources><object id="1"><mesh><vertices><vertex x="nan" y="0" z="0"/></vertices></mesh></object></resources></model>"#;
        assert!(read_part(not_a_number).is_err());
        let short = r#"<model><resources><object id="1"><mesh><triangles><triangle v1="0" v2="1"/></triangles></mesh></object></resources></model>"#;
        assert!(read_part(short).is_err());
        let bad_transform =
            r#"<model><build><item objectid="1" transform="1 0 0"/></build></model>"#;
        assert!(read_part(bad_transform).is_err());
        // An item naming an object the file does not have.
        let missing =
            r#"<model><resources></resources><build><item objectid="9"/></build></model>"#;
        assert!(build(&parts(&[("3D/3dmodel.model", missing)]), "").is_err());
        // Objects that place each other in a loop.
        let looped = r#"<model><resources><object id="1"><components><component objectid="2"/></components></object>
<object id="2"><components><component objectid="1"/></components></object></resources>
<build><item objectid="1"/></build></model>"#;
        let err = build(&parts(&[("3D/3dmodel.model", looped)]), "").unwrap_err();
        assert!(format!("{err:#}").contains("loop"), "{err:#}");
    }
}
