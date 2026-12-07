//! SVG artwork to emboss: a logo, a symbol, a signature.
//!
//! Every visible filled shape of a drawing is filled with its own rule
//! (non-zero or even-odd), every stroked line is outlined with its width,
//! joins, caps and dashes, and the lot is merged into one outline so
//! overlapping shapes print as one piece. Colour, gradients and opacity do
//! not matter: anything visible is solid.

use crate::emboss::Flat;
use lyon_tessellation::FillRule;
use lyon_tessellation::math::point;
use lyon_tessellation::path::Path;
use serde::{Deserialize, Serialize};
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex};
use usvg::tiny_skia_path::{self, PathSegment, PathStroker};

/// Artwork drawn on a model in place of text.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Art {
    /// The file it came from, for the model list.
    pub name: String,
    /// The SVG document itself, so a saved plate needs no other file.
    pub svg: Arc<str>,
    /// Width on the model. The height follows the drawing.
    pub width_mm: f32,
    /// Flipped left to right, for a stamp or a mould.
    #[serde(default)]
    pub mirror: bool,
}

impl Art {
    /// The drawing's size on the model, width then height.
    pub fn size_mm(&self) -> Option<[f32; 2]> {
        let drawing = drawing(&self.svg).ok()?;
        let scale = self.width_mm / drawing.size[0];
        Some([self.width_mm, drawing.size[1] * scale])
    }
}

/// A drawing's merged outline, in the drawing's own units, y up, centred.
pub struct Drawing {
    pub flat: Flat,
    /// Width and height of the outline.
    pub size: [f32; 2],
    /// The drawing has text, which is left out: it has to be turned into
    /// outlines in the drawing program first.
    pub has_text: bool,
    /// The drawing has pictures, which are left out.
    pub has_images: bool,
}

impl Drawing {
    /// The outline at `width_mm` wide, ready to extrude.
    pub fn at_width(&self, width_mm: f32, mirror: bool) -> Flat {
        self.flat.scaled(width_mm / self.size[0], mirror)
    }

    /// Something to tell the user about what was left out.
    pub fn note(&self) -> Option<&'static str> {
        match (self.has_text, self.has_images) {
            (true, true) => Some(
                "The drawing's text and pictures are left out. Turn text into outlines (paths) in your drawing program.",
            ),
            (true, false) => Some(
                "The drawing's text is left out. Turn it into outlines (paths) in your drawing program.",
            ),
            (false, true) => {
                Some("The drawing's pictures are left out; only shapes and lines can be raised.")
            }
            (false, false) => None,
        }
    }
}

/// Reads an SVG (or gzip-packed SVGZ) file's bytes into text.
pub fn svg_text(bytes: &[u8]) -> Result<String, String> {
    let bytes = if bytes.starts_with(&[0x1f, 0x8b]) {
        usvg::decompress_svgz(bytes)
            .map_err(|e| format!("That SVGZ file could not be unpacked ({e})."))?
    } else {
        bytes.to_vec()
    };
    String::from_utf8(bytes).map_err(|_| "That file is not an SVG drawing.".to_string())
}

/// The drawing in an SVG document. Drawings are kept for reuse, so
/// rebuilding the relief while dragging does not read the file again.
pub fn drawing(svg: &str) -> Result<Arc<Drawing>, String> {
    static KEPT: Mutex<Vec<(u64, Arc<Drawing>)>> = Mutex::new(Vec::new());
    let key = {
        let mut hasher = std::hash::DefaultHasher::new();
        svg.hash(&mut hasher);
        hasher.finish()
    };
    if let Some((_, found)) = KEPT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|(k, _)| *k == key)
    {
        return Ok(found.clone());
    }
    let drawing = Arc::new(read(svg)?);
    let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    kept.insert(0, (key, drawing.clone()));
    kept.truncate(8);
    Ok(drawing)
}

/// One shape to fill: a path in drawing units, and its fill rule.
struct Shape {
    path: tiny_skia_path::Path,
    rule: FillRule,
}

fn read(svg: &str) -> Result<Drawing, String> {
    // Pictures are left out, so never go looking for their files.
    let options = usvg::Options {
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_data: Box::new(|_, _, _| None),
            resolve_string: Box::new(|_, _| None),
        },
        ..usvg::Options::default()
    };
    let tree = usvg::Tree::from_str(svg, &options)
        .map_err(|e| format!("That SVG could not be read ({e})."))?;
    let mut shapes = Vec::new();
    let mut has_images = false;
    collect(tree.root(), &mut shapes, &mut has_images);
    let empty = || "That SVG has no filled shapes or lines to raise.".to_string();
    // Curves are flattened finely for the drawing's own size.
    let extent = shapes
        .iter()
        .map(|s| {
            let b = s.path.bounds();
            b.width().max(b.height())
        })
        .fold(0.0f32, f32::max);
    if !(extent.is_finite() && extent > 0.0) {
        return Err(empty());
    }
    let tolerance = extent * 2e-4;
    // Each shape is filled with its own rule; its outline then goes round
    // its filled area counter-clockwise (holes clockwise), so the merged
    // outline fills with the non-zero rule as the union of all shapes.
    let mut merged = Path::builder();
    for shape in &shapes {
        let Some(flat) = Flat::fill(&to_lyon(&shape.path), tolerance, shape.rule) else {
            continue;
        };
        for ring in flat.loops() {
            merged.begin(point(ring[0][0], ring[0][1]));
            for p in &ring[1..] {
                merged.line_to(point(p[0], p[1]));
            }
            merged.end(true);
        }
    }
    let mut flat = Flat::fill(&merged.build(), tolerance, FillRule::NonZero).ok_or_else(empty)?;
    let (min, max) = flat.bounds();
    let size = [max[0] - min[0], max[1] - min[1]];
    if !(size[0] > 0.0 && size[1] > 0.0) {
        return Err(empty());
    }
    let middle = [(min[0] + max[0]) * 0.5, (min[1] + max[1]) * 0.5];
    for p in &mut flat.points {
        p[0] -= middle[0];
        p[1] -= middle[1];
    }
    Ok(Drawing {
        flat,
        size,
        has_text: svg.contains("<text") || svg.contains(":text"),
        has_images,
    })
}

/// Gathers every visible fill and stroke under `group`, in drawing units.
fn collect(group: &usvg::Group, out: &mut Vec<Shape>, has_images: &mut bool) {
    for node in group.children() {
        match node {
            usvg::Node::Group(inner) => {
                if inner.opacity().get() > 0.0 {
                    collect(inner, out, has_images);
                }
            }
            usvg::Node::Path(path) => {
                if !path.is_visible() {
                    continue;
                }
                let transform = path.abs_transform();
                if let Some(fill) = path.fill()
                    && fill.opacity().get() > 0.0
                    && let Some(data) = path.data().clone().transform(transform)
                {
                    let rule = match fill.rule() {
                        usvg::FillRule::NonZero => FillRule::NonZero,
                        usvg::FillRule::EvenOdd => FillRule::EvenOdd,
                    };
                    out.push(Shape { path: data, rule });
                }
                if let Some(stroke) = path.stroke()
                    && stroke.opacity().get() > 0.0
                {
                    let mut style = stroke.to_tiny_skia();
                    let scale = PathStroker::compute_resolution_scale(&transform);
                    let line = match style.dash.take() {
                        Some(dash) => path.data().dash(&dash, scale),
                        None => Some(path.data().clone()),
                    };
                    if let Some(outline) = line
                        .and_then(|line| line.stroke(&style, scale))
                        .and_then(|outline| outline.transform(transform))
                    {
                        out.push(Shape {
                            path: outline,
                            rule: FillRule::NonZero,
                        });
                    }
                }
            }
            usvg::Node::Image(_) => *has_images = true,
            usvg::Node::Text(_) => {}
        }
    }
}

/// The path for lyon, with y turned to point up.
fn to_lyon(path: &tiny_skia_path::Path) -> Path {
    let at = |p: tiny_skia_path::Point| point(p.x, -p.y);
    let mut builder = Path::builder();
    let mut open = false;
    let mut start = point(0.0, 0.0);
    for segment in path.segments() {
        match segment {
            PathSegment::MoveTo(p) => {
                if open {
                    builder.end(false);
                }
                start = at(p);
                builder.begin(start);
                open = true;
            }
            PathSegment::LineTo(p) => {
                if !open {
                    builder.begin(start);
                    open = true;
                }
                builder.line_to(at(p));
            }
            PathSegment::QuadTo(c, p) => {
                if !open {
                    builder.begin(start);
                    open = true;
                }
                builder.quadratic_bezier_to(at(c), at(p));
            }
            PathSegment::CubicTo(c1, c2, p) => {
                if !open {
                    builder.begin(start);
                    open = true;
                }
                builder.cubic_bezier_to(at(c1), at(c2), at(p));
            }
            PathSegment::Close => {
                if open {
                    builder.end(true);
                    open = false;
                }
            }
        }
    }
    if open {
        builder.end(false);
    }
    builder.build()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn svg(body: &str) -> String {
        format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" viewBox="0 0 100 100">{body}</svg>"#
        )
    }

    #[test]
    fn a_square_comes_out_its_own_size_and_centred() {
        let d = drawing(&svg(r#"<rect x="10" y="20" width="40" height="30"/>"#)).unwrap();
        assert!((d.size[0] - 40.0).abs() < 1e-3 && (d.size[1] - 30.0).abs() < 1e-3);
        assert!((d.flat.area() - 1200.0).abs() < 0.5);
        let (min, max) = d.flat.bounds();
        assert!((min[0] + max[0]).abs() < 1e-3 && (min[1] + max[1]).abs() < 1e-3);
        let flat = d.at_width(20.0, false);
        assert!((flat.area() - 300.0).abs() < 0.2);
    }

    #[test]
    fn overlapping_shapes_merge_whatever_their_direction() {
        // Two overlapping squares drawn in opposite directions: the overlap
        // must not cancel out.
        let d = drawing(&svg(
            r#"<path d="M0 0 H40 V40 H0 Z"/><path d="M20 20 V60 H60 V20 Z" fill="red"/>"#,
        ))
        .unwrap();
        assert!(
            (d.flat.area() - (1600.0 * 2.0 - 400.0)).abs() < 1.0,
            "{}",
            d.flat.area()
        );
    }

    #[test]
    fn even_odd_shapes_keep_their_holes() {
        let ring = r#"<path fill-rule="evenodd" d="M0 0 H50 V50 H0 Z M10 10 H40 V40 H10 Z"/>"#;
        let d = drawing(&svg(ring)).unwrap();
        assert!(
            (d.flat.area() - (2500.0 - 900.0)).abs() < 1.0,
            "{}",
            d.flat.area()
        );
        // Under the non-zero rule the same path, drawn the same way round
        // twice, is solid.
        let solid = drawing(&svg(&ring.replace("evenodd", "nonzero"))).unwrap();
        assert!(
            (solid.flat.area() - 2500.0).abs() < 1.0,
            "{}",
            solid.flat.area()
        );
    }

    #[test]
    fn strokes_become_outlines_and_hidden_things_stay_out() {
        // A 4 wide line 50 long with square caps: 58 by 4.
        let d = drawing(&svg(
            r#"<line x1="10" y1="10" x2="60" y2="10" stroke="black" stroke-width="4" stroke-linecap="square"/>
               <rect x="0" y="50" width="10" height="10" fill="none"/>
               <rect x="0" y="70" width="10" height="10" opacity="0"/>
               <rect x="0" y="90" width="10" height="10" visibility="hidden"/>"#,
        ))
        .unwrap();
        assert!(
            (d.size[0] - 54.0).abs() < 0.01 && (d.size[1] - 4.0).abs() < 0.01,
            "{:?}",
            d.size
        );
        assert!((d.flat.area() - 216.0).abs() < 0.5);
    }

    #[test]
    fn transforms_curves_and_dashes_are_followed() {
        let d = drawing(&svg(
            r#"<g transform="translate(50 50) scale(2)"><circle r="10"/></g>
               <path d="M0 90 H100" stroke="black" stroke-width="2" stroke-dasharray="10 10"/>"#,
        ))
        .unwrap();
        // The circle doubled to radius 20, the dashes are five 10 by 2 bars.
        let expect = std::f32::consts::PI * 400.0 + 5.0 * 20.0;
        assert!(
            (d.flat.area() - expect).abs() < 2.0,
            "{} vs {expect}",
            d.flat.area()
        );
    }

    #[test]
    fn mirroring_flips_and_stays_counter_clockwise() {
        let d = drawing(&svg(r#"<path d="M0 0 H30 V10 H10 V30 H0 Z"/>"#)).unwrap();
        let flat = d.at_width(30.0, true);
        assert!((flat.area() - d.flat.area()).abs() < 1e-2);
        for &[a, b, c] in &flat.tris {
            let (p, q, r) = (
                flat.points[a as usize],
                flat.points[b as usize],
                flat.points[c as usize],
            );
            assert!((q[0] - p[0]) * (r[1] - p[1]) - (q[1] - p[1]) * (r[0] - p[0]) > 0.0);
        }
    }

    #[test]
    fn text_and_empty_drawings_are_reported() {
        let d = drawing(&svg(
            r#"<rect width="5" height="5"/><text x="0" y="50">Hi</text>"#,
        ))
        .unwrap();
        assert!(d.has_text && d.note().is_some());
        assert!(drawing(&svg(r#"<text x="0" y="50">Hi</text>"#)).is_err());
        assert!(drawing("not an svg").is_err());
        assert!(drawing(&svg("")).is_err());
    }

    #[test]
    fn svgz_is_unpacked() {
        use std::io::Write;
        let text = svg(r#"<rect width="5" height="5"/>"#);
        let mut packed = Vec::new();
        {
            let mut gz = flate2::write::GzEncoder::new(&mut packed, flate2::Compression::default());
            gz.write_all(text.as_bytes()).unwrap();
        }
        assert_eq!(svg_text(&packed).unwrap(), text);
        assert_eq!(svg_text(text.as_bytes()).unwrap(), text);
        assert!(svg_text(&[0xff, 0xfe, 0x00]).is_err());
    }
}
