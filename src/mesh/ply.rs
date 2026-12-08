//! PLY, as 3D scanners and photogrammetry tools write it: text or binary in
//! either byte order. Polygons are fanned into triangles; colours, normals
//! and any other properties are read past.

use super::Mesh;
use anyhow::{Context, Result, bail, ensure};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    F32,
    F64,
}

impl Kind {
    fn parse(word: &str) -> Result<Kind> {
        Ok(match word {
            "char" | "int8" => Kind::I8,
            "uchar" | "uint8" => Kind::U8,
            "short" | "int16" => Kind::I16,
            "ushort" | "uint16" => Kind::U16,
            "int" | "int32" => Kind::I32,
            "uint" | "uint32" => Kind::U32,
            "float" | "float32" => Kind::F32,
            "double" | "float64" => Kind::F64,
            other => bail!("the PLY file uses a value type Amber does not know: {other}"),
        })
    }

    fn size(self) -> usize {
        match self {
            Kind::I8 | Kind::U8 => 1,
            Kind::I16 | Kind::U16 => 2,
            Kind::I32 | Kind::U32 | Kind::F32 => 4,
            Kind::F64 => 8,
        }
    }
}

enum Property {
    Scalar {
        name: String,
        kind: Kind,
    },
    List {
        name: String,
        count: Kind,
        item: Kind,
    },
}

struct Element {
    name: String,
    count: usize,
    properties: Vec<Property>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    Text,
    Little,
    Big,
}

/// Values in the body, one at a time.
struct Values<'a> {
    format: Format,
    bytes: &'a [u8],
    at: usize,
    words: std::str::SplitAsciiWhitespace<'a>,
}

impl Values<'_> {
    fn next(&mut self, kind: Kind) -> Result<f64> {
        if self.format == Format::Text {
            let word = self.words.next().context("the PLY file ends early")?;
            return word
                .parse::<f64>()
                .ok()
                .with_context(|| format!("the PLY file has {word} where a number belongs"));
        }
        let size = kind.size();
        let raw = self
            .bytes
            .get(self.at..self.at + size)
            .context("the PLY file ends early")?;
        self.at += size;
        let mut b = [0u8; 8];
        b[..size].copy_from_slice(raw);
        if self.format == Format::Big {
            b[..size].reverse();
        }
        Ok(match kind {
            Kind::I8 => b[0] as i8 as f64,
            Kind::U8 => b[0] as f64,
            Kind::I16 => i16::from_le_bytes([b[0], b[1]]) as f64,
            Kind::U16 => u16::from_le_bytes([b[0], b[1]]) as f64,
            Kind::I32 => i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64,
            Kind::U32 => u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64,
            Kind::F32 => f32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64,
            Kind::F64 => f64::from_le_bytes(b),
        })
    }
}

pub(super) fn parse_ply(bytes: &[u8]) -> Result<Mesh> {
    ensure!(bytes.starts_with(b"ply"), "this is not a PLY file");
    let marker = b"end_header";
    let end = bytes
        .windows(marker.len())
        .position(|w| w == marker)
        .context("the PLY header never ends")?;
    let mut body = end + marker.len();
    while body < bytes.len() && bytes[body] != b'\n' {
        body += 1;
    }
    body = (body + 1).min(bytes.len());
    let header = String::from_utf8_lossy(&bytes[..end]);
    let mut format = None;
    let mut elements: Vec<Element> = Vec::new();
    for line in header.lines().skip(1) {
        let words: Vec<&str> = line.split_whitespace().collect();
        match words.as_slice() {
            ["format", kind, ..] => {
                format = Some(match *kind {
                    "ascii" => Format::Text,
                    "binary_little_endian" => Format::Little,
                    "binary_big_endian" => Format::Big,
                    other => bail!("the PLY format {other} is not one Amber knows"),
                })
            }
            ["element", name, count] => elements.push(Element {
                name: name.to_string(),
                count: count
                    .parse()
                    .ok()
                    .with_context(|| format!("the PLY file counts {count} {name}s"))?,
                properties: Vec::new(),
            }),
            ["property", "list", count, item, name] => elements
                .last_mut()
                .context("a PLY property comes before any element")?
                .properties
                .push(Property::List {
                    name: name.to_string(),
                    count: Kind::parse(count)?,
                    item: Kind::parse(item)?,
                }),
            ["property", kind, name] => elements
                .last_mut()
                .context("a PLY property comes before any element")?
                .properties
                .push(Property::Scalar {
                    name: name.to_string(),
                    kind: Kind::parse(kind)?,
                }),
            _ => {}
        }
    }
    let format = format.context("the PLY header names no format")?;
    let text = if format == Format::Text {
        std::str::from_utf8(&bytes[body..]).context("the PLY text is not readable")?
    } else {
        ""
    };
    let mut values = Values {
        format,
        bytes: &bytes[body..],
        at: 0,
        words: text.split_ascii_whitespace(),
    };
    // At least one byte or word per value: no header may ask for more room
    // than the file could fill.
    let room = bytes.len() - body;
    let mut vertices: Vec<[f32; 3]> = Vec::new();
    let mut indices: Vec<u32> = Vec::new();
    let mut polygon: Vec<u32> = Vec::new();
    for element in &elements {
        let is_vertex = element.name == "vertex";
        let is_face = element.name == "face";
        if is_vertex {
            vertices.reserve(element.count.min(room / 3));
        }
        let axis = |p: &Property| match p {
            Property::Scalar { name, .. } => match name.as_str() {
                "x" => Some(0),
                "y" => Some(1),
                "z" => Some(2),
                _ => None,
            },
            Property::List { .. } => None,
        };
        if is_vertex {
            let found: Vec<usize> = element.properties.iter().filter_map(axis).collect();
            ensure!(
                (0..3).all(|k| found.contains(&k)),
                "the PLY vertices have no x, y and z"
            );
        }
        // The face's corner list: vertex_indices by the standard, though
        // some tools call it vertex_index.
        let corners = element.properties.iter().position(|p| {
            matches!(p, Property::List { name, .. } if name == "vertex_indices" || name == "vertex_index")
        });
        for _ in 0..element.count {
            let mut point = [0f32; 3];
            for (k, property) in element.properties.iter().enumerate() {
                match property {
                    Property::Scalar { kind, .. } => {
                        let v = values.next(*kind)?;
                        if is_vertex && let Some(a) = axis(property) {
                            point[a] = v as f32;
                        }
                    }
                    Property::List { count, item, .. } => {
                        let n = values.next(*count)?;
                        ensure!(
                            (0.0..=65536.0).contains(&n),
                            "a PLY list claims {n} entries"
                        );
                        polygon.clear();
                        for _ in 0..n as usize {
                            let v = values.next(*item)?;
                            polygon.push(if v >= 0.0 { v as u32 } else { u32::MAX });
                        }
                        if is_face && Some(k) == corners {
                            let total = vertices.len() as u32;
                            if polygon.len() >= 3 && polygon.iter().all(|&i| i < total) {
                                for w in 1..polygon.len() - 1 {
                                    indices.extend([polygon[0], polygon[w], polygon[w + 1]]);
                                }
                            }
                        }
                    }
                }
            }
            if is_vertex {
                ensure!(
                    point.iter().all(|c| c.is_finite()),
                    "the PLY file has a vertex that is not a number"
                );
                vertices.push(point);
            }
        }
    }
    ensure!(
        !indices.is_empty(),
        "the PLY file has no faces: a point cloud needs meshing before it can print"
    );
    Ok(Mesh { vertices, indices })
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = "ply\nformat ascii 1.0\ncomment made by hand\nelement vertex 5\nproperty float x\nproperty float y\nproperty float z\nproperty uchar red\nelement face 2\nproperty list uchar int vertex_indices\nend_header\n0 0 0 255\n10 0 0 0\n10 10 0 0\n0 10 0 0\n5 5 8 0\n4 0 1 2 3\n3 0 1 4\n";

    #[test]
    fn text_ply_fans_polygons() {
        let mesh = parse_ply(TEXT.as_bytes()).unwrap();
        assert_eq!(mesh.vertices.len(), 5);
        assert_eq!(mesh.indices, [0, 1, 2, 0, 2, 3, 0, 1, 4]);
        assert_eq!(mesh.vertices[4], [5.0, 5.0, 8.0]);
    }

    fn binary(big: bool) -> Vec<u8> {
        let order = if big { "big" } else { "little" };
        let mut out = format!(
            "ply\r\nformat binary_{order}_endian 1.0\r\nelement vertex 3\r\nproperty double x\r\nproperty double y\r\nproperty double z\r\nproperty float nx\r\nelement edge 1\r\nproperty int vertex1\r\nproperty int vertex2\r\nelement face 1\r\nproperty uchar intensity\r\nproperty list uint8 uint32 vertex_index\r\nend_header\r\n"
        )
        .into_bytes();
        let f64b = |v: f64| {
            if big {
                v.to_be_bytes()
            } else {
                v.to_le_bytes()
            }
        };
        let f32b = |v: f32| {
            if big {
                v.to_be_bytes()
            } else {
                v.to_le_bytes()
            }
        };
        let u32b = |v: u32| {
            if big {
                v.to_be_bytes()
            } else {
                v.to_le_bytes()
            }
        };
        for p in [[0.0, 0.0, 0.0], [20.0, 0.0, 0.0], [0.0, 30.0, 5.0]] {
            for c in p {
                out.extend(f64b(c));
            }
            out.extend(f32b(1.0));
        }
        out.extend(u32b(0));
        out.extend(u32b(1));
        out.push(7);
        out.push(3);
        for i in [2u32, 1, 0] {
            out.extend(u32b(i));
        }
        out
    }

    #[test]
    fn binary_ply_reads_in_both_byte_orders() {
        for big in [false, true] {
            let mesh = parse_ply(&binary(big)).unwrap();
            assert_eq!(mesh.indices, [2, 1, 0]);
            assert_eq!(mesh.vertices[2], [0.0, 30.0, 5.0]);
        }
    }

    #[test]
    fn broken_ply_is_refused() {
        let short = &binary(false)[..binary(false).len() - 3];
        assert!(parse_ply(short).is_err());
        let cloud = "ply\nformat ascii 1.0\nelement vertex 1\nproperty float x\nproperty float y\nproperty float z\nend_header\n1 2 3\n";
        assert!(parse_ply(cloud.as_bytes()).is_err());
        let wrong = TEXT.replace("4 0 1 2 3", "4 0 1 2 9");
        // A face naming a vertex that is not there is left out.
        assert_eq!(parse_ply(wrong.as_bytes()).unwrap().indices, [0, 1, 4]);
        let huge = "ply\nformat binary_little_endian 1.0\nelement vertex 4000000000\nproperty float x\nproperty float y\nproperty float z\nend_header\n";
        assert!(parse_ply(huge.as_bytes()).is_err());
    }
}
