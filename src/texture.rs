//! Textures pressed into the painted parts of a model's surface.
//!
//! The library has patterns for grip (knurling, cross-hatch, tread plate),
//! lines, tiles, nature (wood, stone, leather, hammered metal), fabric and
//! fuzzy skin noise, and takes any picture someone adds as their own: its
//! grey levels become heights, white standing highest.
//!
//! The painted area is split into small triangles, every edge shared with
//! its neighbour so the model stays closed, and each corner inside the paint
//! moves along the surface normal by the pattern's height there. Corners on
//! the edge of the paint stay where they are, so the texture blends into the
//! untouched surface without a crack.
//!
//! Flat patterns and pictures are laid on the model by a mapping: triplanar
//! (the three axis planes, blended by how much the surface faces each),
//! cuboid (each face takes one plane, only the seams blend), cylindrical
//! round an axis like a label on a can, along the outline seen from above,
//! spherical like a globe, or planar straight through from one side. Each
//! can be stretched, shifted, turned and softened, and the wrapped ones
//! close round the model a whole number of times so they meet without a
//! seam. Nature and noise patterns are solid: they fill space, so they meet
//! any shape without a seam. Faces pointing up or down can be left plain,
//! and a texture can stand out, sink in, or go both ways about mid grey.

use crate::mesh::Mesh;
use crate::paint::{Paint, TEXTURE};
use glam::{Vec2, Vec3};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::f32::consts::{FRAC_1_SQRT_2, PI, TAU};
use std::sync::{Arc, LazyLock, RwLock};

const SQRT_3: f32 = 1.732_050_8;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Pattern {
    /// Crossed diagonal grooves, like a knurled knob.
    #[default]
    Knurl,
    StraightKnurl,
    CrossHatch,
    /// Round domes in a grid.
    Bumps,
    Dots,
    TreadPlate,
    Serrated,
    /// Smooth parallel ridges.
    Ribs,
    Pinstripe,
    Waves,
    Chevron,
    Honeycomb,
    Squares,
    Bricks,
    Triangles,
    Diamonds,
    Studs,
    Scales,
    Quilted,
    EggCrate,
    Cubes,
    WoodGrain,
    Stone,
    Leather,
    Hammered,
    Crackle,
    Bark,
    Sand,
    /// Bands of strands that go over and under.
    Weave,
    Twill,
    CarbonFibre,
    Canvas,
    Knit,
    Net,
    /// Random roughness at every point: fuzzy skin.
    Fuzzy,
    Perlin,
    Billow,
    Ridged,
    Voronoi,
    /// A surface scanned from life, one of [`SCANS`]. It is known by its
    /// place in that list, so new scans only ever go at the end.
    Scan(u16),
    /// A picture someone added. Its grey levels are the heights.
    Custom(u64),
}

/// How a pattern is laid on the surface.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    /// A flat repeating tile, laid by the mapping.
    Flat,
    /// Fills space, so it needs no mapping.
    Solid,
    /// A random height at every corner of the split surface.
    Points,
    /// A picture, laid like a flat pattern.
    Picture,
}

/// The shelves of the texture library.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Category {
    #[default]
    Grip,
    Lines,
    Tiles,
    /// Scanned walls, paving, rock and gravel.
    Stone,
    /// Scanned bricks, roofs, boards and sheet metal.
    Buildings,
    Nature,
    Fabric,
    Noise,
    Mine,
}

impl Category {
    pub const ALL: [Category; 9] = [
        Category::Grip,
        Category::Lines,
        Category::Tiles,
        Category::Stone,
        Category::Buildings,
        Category::Nature,
        Category::Fabric,
        Category::Noise,
        Category::Mine,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Category::Grip => "Grip",
            Category::Lines => "Lines",
            Category::Tiles => "Tiles",
            Category::Stone => "Stone",
            Category::Buildings => "Buildings",
            Category::Nature => "Nature",
            Category::Fabric => "Fabric",
            Category::Noise => "Fuzzy skin",
            Category::Mine => "Mine",
        }
    }

    /// The patterns on this shelf. Mine holds the pictures added so far.
    pub fn patterns(self) -> Vec<Pattern> {
        match self {
            Category::Mine => pictures()
                .into_iter()
                .map(|(id, _)| Pattern::Custom(id))
                .collect(),
            _ => Pattern::BUILT_IN
                .into_iter()
                .chain(Pattern::scans())
                .filter(|p| p.category() == self)
                .collect(),
        }
    }
}

impl Pattern {
    /// Every pattern Amber draws itself, shelf by shelf.
    pub const BUILT_IN: [Pattern; 39] = [
        Pattern::Knurl,
        Pattern::StraightKnurl,
        Pattern::CrossHatch,
        Pattern::Bumps,
        Pattern::Dots,
        Pattern::TreadPlate,
        Pattern::Serrated,
        Pattern::Ribs,
        Pattern::Pinstripe,
        Pattern::Waves,
        Pattern::Chevron,
        Pattern::Honeycomb,
        Pattern::Squares,
        Pattern::Bricks,
        Pattern::Triangles,
        Pattern::Diamonds,
        Pattern::Studs,
        Pattern::Scales,
        Pattern::Quilted,
        Pattern::EggCrate,
        Pattern::Cubes,
        Pattern::WoodGrain,
        Pattern::Stone,
        Pattern::Leather,
        Pattern::Hammered,
        Pattern::Crackle,
        Pattern::Bark,
        Pattern::Sand,
        Pattern::Weave,
        Pattern::Twill,
        Pattern::CarbonFibre,
        Pattern::Canvas,
        Pattern::Knit,
        Pattern::Net,
        Pattern::Fuzzy,
        Pattern::Perlin,
        Pattern::Billow,
        Pattern::Ridged,
        Pattern::Voronoi,
    ];

    /// Every scanned surface, in the order of [`SCANS`].
    pub fn scans() -> impl Iterator<Item = Pattern> {
        (0..SCANS.len() as u16).map(Pattern::Scan)
    }

    /// The name on the pattern's tile, with the picture's own name for one
    /// someone added.
    pub fn name(self) -> String {
        match self {
            Pattern::Custom(id) => {
                picture(id).map_or_else(|| "Missing picture".into(), |m| m.name.clone())
            }
            _ => self.label().into(),
        }
    }

    pub fn label(self) -> &'static str {
        self.info().0
    }

    pub fn category(self) -> Category {
        self.info().1
    }

    /// One line on what the pattern looks like.
    pub fn about(self) -> &'static str {
        self.info().2
    }

    /// The repeat the pattern reads well at, in millimetres: big enough
    /// that its edges and grooves print on a resin printer and show at a
    /// glance. A picture of your own spans a good part of a model.
    pub fn size_mm(self) -> f32 {
        match self {
            Pattern::Knurl | Pattern::Dots => 1.6,
            Pattern::StraightKnurl => 1.2,
            Pattern::CrossHatch | Pattern::Serrated | Pattern::Ribs => 2.0,
            Pattern::Bumps | Pattern::Pinstripe | Pattern::CarbonFibre | Pattern::Canvas => 2.5,
            Pattern::Honeycomb
            | Pattern::Squares
            | Pattern::Studs
            | Pattern::Scales
            | Pattern::Leather
            | Pattern::Weave
            | Pattern::Twill
            | Pattern::Knit => 3.0,
            Pattern::Waves
            | Pattern::Triangles
            | Pattern::Diamonds
            | Pattern::EggCrate
            | Pattern::Cubes
            | Pattern::Hammered
            | Pattern::Net
            | Pattern::Perlin
            | Pattern::Billow
            | Pattern::Ridged
            | Pattern::Voronoi => 4.0,
            Pattern::Chevron | Pattern::Bricks | Pattern::Crackle => 5.0,
            Pattern::WoodGrain | Pattern::Stone | Pattern::Bark => 6.0,
            Pattern::TreadPlate | Pattern::Quilted => 8.0,
            Pattern::Sand | Pattern::Fuzzy => 1.0,
            Pattern::Scan(i) => scan(i).map_or(30.0, |s| s.size_mm),
            Pattern::Custom(_) => 30.0,
        }
    }

    /// Edges per repeat when the surface is split: fine patterns need more.
    fn detail(self) -> f32 {
        self.info().3
    }

    fn kind(self) -> Kind {
        match self {
            Pattern::Custom(_) | Pattern::Scan(_) => Kind::Picture,
            Pattern::Fuzzy => Kind::Points,
            Pattern::WoodGrain
            | Pattern::Stone
            | Pattern::Leather
            | Pattern::Hammered
            | Pattern::Crackle
            | Pattern::Bark
            | Pattern::Sand
            | Pattern::Perlin
            | Pattern::Billow
            | Pattern::Ridged
            | Pattern::Voronoi => Kind::Solid,
            _ => Kind::Flat,
        }
    }

    /// Laid on the surface by the mapping, so Box or Wrap matters.
    pub fn uses_mapping(self) -> bool {
        matches!(self.kind(), Kind::Flat | Kind::Picture)
    }

    /// Takes the octave and roughness settings.
    pub fn layered(self) -> bool {
        matches!(self, Pattern::Perlin | Pattern::Billow | Pattern::Ridged)
    }

    /// The angle setting turns it.
    pub fn turns(self) -> bool {
        !matches!(
            self,
            Pattern::Fuzzy
                | Pattern::Perlin
                | Pattern::Billow
                | Pattern::Ridged
                | Pattern::Voronoi
                | Pattern::Sand
        )
    }

    fn info(self) -> (&'static str, Category, &'static str, f32) {
        use Category::*;
        match self {
            Pattern::Knurl => (
                "Diamond knurl",
                Grip,
                "Crossed diagonal grooves that leave small pyramids, like a knurled knob",
                6.0,
            ),
            Pattern::StraightKnurl => (
                "Straight knurl",
                Grip,
                "Sharp parallel ridges, like the edge of a coin",
                8.0,
            ),
            Pattern::CrossHatch => ("Cross-hatch", Grip, "Square pyramids in a grid", 6.0),
            Pattern::Bumps => ("Bumps", Grip, "Round domes in a grid", 6.0),
            Pattern::Dots => ("Dots", Grip, "Small domes packed in staggered rows", 7.0),
            Pattern::TreadPlate => (
                "Tread plate",
                Grip,
                "Raised bars that alternate direction, like a steel step",
                9.0,
            ),
            Pattern::Serrated => (
                "Serrated",
                Grip,
                "Sloped teeth that grip one way, like a file",
                10.0,
            ),
            Pattern::Ribs => ("Ribs", Lines, "Smooth parallel ridges", 6.0),
            Pattern::Pinstripe => ("Pinstripe", Lines, "Thin raised lines with flat gaps", 12.0),
            Pattern::Waves => ("Waves", Lines, "Ridges that wander from side to side", 8.0),
            Pattern::Chevron => ("Chevron", Lines, "Zigzag bands", 9.0),
            Pattern::Honeycomb => (
                "Honeycomb",
                Tiles,
                "Hexagon tiles with grooves between them",
                9.0,
            ),
            Pattern::Squares => (
                "Squares",
                Tiles,
                "Square tiles with grooves between them",
                9.0,
            ),
            Pattern::Bricks => ("Bricks", Tiles, "Staggered bricks with mortar lines", 10.0),
            Pattern::Triangles => (
                "Triangles",
                Tiles,
                "Triangle tiles with grooves between them",
                10.0,
            ),
            Pattern::Diamonds => ("Diamonds", Tiles, "Diamond tiles, like argyle", 9.0),
            Pattern::Studs => ("Studs", Tiles, "Flat round studs in a grid", 9.0),
            Pattern::Scales => (
                "Scales",
                Tiles,
                "Overlapping round scales, like a fish or a dragon",
                9.0,
            ),
            Pattern::Quilted => (
                "Quilted",
                Tiles,
                "Padded diamonds, like a quilted jacket",
                6.0,
            ),
            Pattern::EggCrate => (
                "Egg crate",
                Tiles,
                "Smooth bumps and hollows in a grid",
                6.0,
            ),
            Pattern::Cubes => (
                "Cubes",
                Tiles,
                "Tumbling blocks: cube corners in a honeycomb",
                9.0,
            ),
            Pattern::WoodGrain => (
                "Wood grain",
                Nature,
                "Growth rings and fibres, running along the model's X axis",
                9.0,
            ),
            Pattern::Stone => (
                "Stone",
                Nature,
                "Rounded cobbles with gaps between them",
                9.0,
            ),
            Pattern::Leather => ("Leather", Nature, "Pebbled grain with soft creases", 10.0),
            Pattern::Hammered => (
                "Hammered",
                Nature,
                "Shallow dents, like hammered metal",
                8.0,
            ),
            Pattern::Crackle => (
                "Crackle",
                Nature,
                "Thin cracks, like dried mud or old glaze",
                14.0,
            ),
            Pattern::Bark => ("Bark", Nature, "Deep furrows along the model's Z axis", 9.0),
            Pattern::Sand => ("Sand", Nature, "Fine even grain", 10.0),
            Pattern::Weave => (
                "Basket weave",
                Fabric,
                "Bands of strands that go over and under",
                12.0,
            ),
            Pattern::Twill => (
                "Twill",
                Fabric,
                "Diagonal ribs of a woven twill, like denim",
                16.0,
            ),
            Pattern::CarbonFibre => (
                "Carbon fibre",
                Fabric,
                "Two-by-two twill of flat tows",
                12.0,
            ),
            Pattern::Canvas => ("Canvas", Fabric, "A fine plain weave", 14.0),
            Pattern::Knit => ("Knit", Fabric, "Rows of V stitches, like a jumper", 12.0),
            Pattern::Net => ("Net", Fabric, "Raised lines in a diamond mesh", 14.0),
            Pattern::Fuzzy => (
                "Classic",
                Noise,
                "Random height at every point, like FDM fuzzy skin",
                1.5,
            ),
            Pattern::Perlin => ("Perlin", Noise, "Smooth rolling noise", 8.0),
            Pattern::Billow => (
                "Billow",
                Noise,
                "Puffy rounded lumps with creases between them",
                8.0,
            ),
            Pattern::Ridged => ("Ridged", Noise, "Sharp crests, like a mountain range", 8.0),
            Pattern::Voronoi => (
                "Voronoi",
                Noise,
                "Flat facets at random heights, like a cut crystal",
                8.0,
            ),
            Pattern::Scan(i) => match scan(i) {
                Some(s) => (s.name, s.shelf, s.about, 12.0),
                None => (
                    "Missing scan",
                    Mine,
                    "A scan this Amber does not have",
                    12.0,
                ),
            },
            Pattern::Custom(_) => (
                "Picture",
                Mine,
                "Custom picture: white highest, black lowest",
                12.0,
            ),
        }
    }
}

/// How a flat pattern or picture is laid on the model. All of them work in
/// the model's own frame, so turning the model on the plate later does not
/// move the pattern on it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Mapping {
    /// Triplanar: on the three axis planes, blended by how much the surface
    /// faces each.
    #[default]
    Box,
    /// Cylindrical round the model's own X axis, like a label on a can.
    WrapX,
    WrapY,
    WrapZ,
    /// Cuboid: each face takes the one plane it faces most, so flat sides
    /// get the pattern unblended; only the seams between them blend.
    Cube,
    /// Planar, straight down from above through the whole model.
    FlatZ,
    /// Planar from the front, along Y.
    FlatY,
    /// Planar from the side, along X.
    FlatX,
    /// Spherical round the model's middle, like a globe.
    Sphere,
    /// Along the outline seen from above, round Z: repeats keep their size
    /// along flat walls and round corners.
    Outline,
    /// Planar along the aim: pressed straight through from any direction.
    Aimed,
    /// Cylindrical round the aim, an axis pointing any way.
    WrapAimed,
    /// Unrolled onto the surface in charts, like Blender's Unwrap: the
    /// pattern follows curves without streaks.
    Unwrap,
}

impl Mapping {
    /// In the order the menu shows them.
    pub const ALL: [Mapping; 13] = [
        Mapping::Box,
        Mapping::Cube,
        Mapping::Unwrap,
        Mapping::WrapZ,
        Mapping::WrapX,
        Mapping::WrapY,
        Mapping::WrapAimed,
        Mapping::Outline,
        Mapping::Sphere,
        Mapping::FlatZ,
        Mapping::FlatY,
        Mapping::FlatX,
        Mapping::Aimed,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Mapping::Box => "Triplanar",
            Mapping::Cube => "Cuboid (six sides)",
            Mapping::WrapZ => "Cylindrical around Z",
            Mapping::WrapX => "Cylindrical around X",
            Mapping::WrapY => "Cylindrical around Y",
            Mapping::Outline => "Outline around Z",
            Mapping::Sphere => "Spherical",
            Mapping::FlatZ => "Planar from above (XY)",
            Mapping::FlatY => "Planar from the front (XZ)",
            Mapping::FlatX => "Planar from the side (YZ)",
            Mapping::Aimed => "Planar from any direction",
            Mapping::WrapAimed => "Cylindrical around any axis",
            Mapping::Unwrap => "Follow the surface (unwrap)",
        }
    }

    /// What it suits, in a line.
    pub fn about(self) -> &'static str {
        match self {
            Mapping::Box => {
                "Projected from three sides, blended by facing · suits almost any shape"
            }
            Mapping::Cube => {
                "Each face takes its main side · clean flat sides, blended corners · for boxy parts"
            }
            Mapping::WrapZ | Mapping::WrapX | Mapping::WrapY => {
                "Wrapped round the axis like a can label · for knobs, handles, bottles and grips"
            }
            Mapping::Outline => {
                "Follows the outline from above, even round corners · for rounded boxes, trays and walls"
            }
            Mapping::Sphere => "Wrapped like a globe, gathered at the poles · for balls and domes",
            Mapping::FlatZ | Mapping::FlatY | Mapping::FlatX => {
                "Projected from one direction · for flat faces; parallel walls streak"
            }
            Mapping::Aimed => "Projected along any aim · for sloped faces and one-sided decals",
            Mapping::WrapAimed => "Wrapped round any axis · for tilted handles, arms and grips",
            Mapping::Unwrap => {
                "Unrolled onto the surface, squares kept square, seams lined up · for figures, organic shapes and curved panels"
            }
        }
    }

    fn axis(self) -> Option<Vec3> {
        match self {
            Mapping::WrapX => Some(Vec3::X),
            Mapping::WrapY => Some(Vec3::Y),
            Mapping::WrapZ => Some(Vec3::Z),
            _ => None,
        }
    }

    /// Changes plane somewhere, so the seam blend matters.
    pub fn blends(self) -> bool {
        !matches!(
            self,
            Mapping::FlatZ
                | Mapping::FlatY
                | Mapping::FlatX
                | Mapping::Sphere
                | Mapping::Aimed
                | Mapping::Unwrap
        )
    }

    /// Wraps round an axis, with flat end caps.
    pub fn has_caps(self) -> bool {
        matches!(
            self,
            Mapping::WrapX
                | Mapping::WrapY
                | Mapping::WrapZ
                | Mapping::WrapAimed
                | Mapping::Outline
        )
    }

    /// Points along the texture's aim, which the person can turn.
    pub fn aimed(self) -> bool {
        matches!(self, Mapping::Aimed | Mapping::WrapAimed | Mapping::Sphere)
    }
}

fn default_octaves() -> u8 {
    4
}

fn default_persistence() -> f32 {
    0.5
}

fn default_blend() -> f32 {
    0.5
}

fn default_cap() -> f32 {
    45.0
}

fn default_tilt() -> f32 {
    90.0
}

/// How a model's painted texture looks.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Texture {
    pub pattern: Pattern,
    /// How far the texture stands out of the surface, or cuts into it.
    pub depth_mm: f32,
    /// One repeat of the pattern.
    pub size_mm: f32,
    /// Cut in rather than stand out.
    #[serde(default)]
    pub sunken: bool,
    /// Turns the pattern on the surface. Wrapped, it leans it into a helix.
    #[serde(default)]
    pub angle_deg: f32,
    #[serde(default)]
    pub mapping: Mapping,
    /// Swaps high and low.
    #[serde(default)]
    pub invert: bool,
    /// Layers of finer detail in the noise patterns.
    #[serde(default = "default_octaves")]
    pub octaves: u8,
    /// How strong each finer layer is next to the one before.
    #[serde(default = "default_persistence")]
    pub persistence: f32,
    /// The height of one repeat when it differs from its width; zero keeps
    /// the repeat square.
    #[serde(default)]
    pub size_v_mm: f32,
    /// Shifts the pattern across and up, in repeats.
    #[serde(default)]
    pub offset: [f32; 2],
    /// How softly the planes blend where the mapping changes from one to
    /// the next: 0 is a hard seam, 1 a wide blend.
    #[serde(default = "default_blend")]
    pub blend: f32,
    /// Wrapped mappings: a surface within this many degrees of facing along
    /// the axis is an end, and takes the pattern flat.
    #[serde(default = "default_cap")]
    pub cap_deg: f32,
    /// Mid grey is the surface itself: light parts stand out and dark parts
    /// sink in, so the part keeps about the same volume.
    #[serde(default)]
    pub both_ways: bool,
    /// A picture shows once, at the middle of what is painted, instead of
    /// repeating; the rest of the paint stays plain.
    #[serde(default)]
    pub once: bool,
    /// Rounds off the pattern's sharp edges, 0 to 1.
    #[serde(default)]
    pub soften: f32,
    /// Faces pointing within this many degrees of straight up, in the
    /// model's own frame, stay plain. Zero textures them too.
    #[serde(default)]
    pub plain_top_deg: f32,
    /// The same for faces pointing down, such as a base that sits flat.
    #[serde(default)]
    pub plain_bottom_deg: f32,
    /// Where the aimed mappings point, in the model's own frame: turned
    /// round Z from +X toward +Y...
    #[serde(default)]
    pub aim_turn_deg: f32,
    /// ...and tilted up from level. Straight up, along +Z, by default.
    #[serde(default = "default_tilt")]
    pub aim_tilt_deg: f32,
}

impl Default for Texture {
    fn default() -> Self {
        Texture {
            pattern: Pattern::Knurl,
            depth_mm: 0.4,
            size_mm: 1.6,
            sunken: false,
            angle_deg: 0.0,
            mapping: Mapping::Box,
            invert: false,
            octaves: default_octaves(),
            persistence: default_persistence(),
            size_v_mm: 0.0,
            offset: [0.0; 2],
            blend: default_blend(),
            cap_deg: default_cap(),
            both_ways: false,
            once: false,
            soften: 0.0,
            plain_top_deg: 0.0,
            plain_bottom_deg: 0.0,
            aim_turn_deg: 0.0,
            aim_tilt_deg: default_tilt(),
        }
    }
}

impl Texture {
    fn sanitized(self) -> Texture {
        let finite =
            |v: f32, lo: f32, hi: f32, or: f32| if v.is_finite() { v.clamp(lo, hi) } else { or };
        let size_mm = finite(self.size_mm, 0.2, 200.0, 1.6);
        Texture {
            depth_mm: finite(self.depth_mm, 0.02, 5.0, 0.4),
            size_mm,
            angle_deg: finite(self.angle_deg, -180.0, 180.0, 0.0),
            octaves: self.octaves.clamp(1, 8),
            persistence: finite(self.persistence, 0.05, 0.95, 0.5),
            size_v_mm: if self.size_v_mm > 0.0 {
                finite(self.size_v_mm, 0.2, 200.0, size_mm)
            } else {
                0.0
            },
            offset: self.offset.map(|o| {
                if o.is_finite() {
                    o.rem_euclid(1.0)
                } else {
                    0.0
                }
            }),
            blend: finite(self.blend, 0.0, 1.0, default_blend()),
            cap_deg: finite(self.cap_deg, 0.0, 90.0, default_cap()),
            soften: finite(self.soften, 0.0, 1.0, 0.0),
            plain_top_deg: finite(self.plain_top_deg, 0.0, 90.0, 0.0),
            plain_bottom_deg: finite(self.plain_bottom_deg, 0.0, 90.0, 0.0),
            aim_turn_deg: finite(self.aim_turn_deg, -180.0, 180.0, 0.0),
            aim_tilt_deg: finite(self.aim_tilt_deg, -90.0, 90.0, default_tilt()),
            ..self
        }
    }

    /// The direction the aimed mappings point, a unit vector in the model's
    /// own frame.
    pub fn aim(&self) -> Vec3 {
        let (turn, tilt) = (
            self.aim_turn_deg.to_radians(),
            self.aim_tilt_deg.to_radians(),
        );
        // Square angles give the axes exactly, so straight down is the
        // same as the fixed mappings.
        let snap = |c: f32| if c.abs() < 1e-6 { 0.0 } else { c };
        let v = Vec3::new(
            snap(tilt.cos() * turn.cos()),
            snap(tilt.cos() * turn.sin()),
            snap(tilt.sin()),
        );
        v.try_normalize().unwrap_or(Vec3::Z)
    }

    /// Points the aim along `direction`, given in the model's own frame.
    pub fn aim_along(&mut self, direction: Vec3) {
        let Some(d) = direction.try_normalize() else {
            return;
        };
        self.aim_tilt_deg = d.z.clamp(-1.0, 1.0).asin().to_degrees();
        self.aim_turn_deg = if d.x.hypot(d.y) < 1e-6 {
            0.0
        } else {
            d.y.atan2(d.x).to_degrees()
        };
    }

    /// The height of one repeat.
    pub fn size_v(&self) -> f32 {
        if self.size_v_mm > 0.0 {
            self.size_v_mm
        } else {
            self.size_mm
        }
    }

    /// A fingerprint of the settings, for caches.
    pub fn key(&self) -> u64 {
        let t = self.sanitized();
        let mut h = crate::supports::Fnv::new();
        let (code, picture) = match t.pattern {
            Pattern::Custom(id) => (u64::MAX, id),
            Pattern::Scan(i) => (u64::MAX - 1, u64::from(i)),
            p => (
                Pattern::BUILT_IN.iter().position(|&b| b == p).unwrap_or(0) as u64,
                0,
            ),
        };
        h.u64(code);
        h.u64(picture);
        h.f32(t.depth_mm);
        h.f32(t.size_mm);
        h.u64(
            u64::from(t.sunken)
                | u64::from(t.invert) << 1
                | u64::from(t.both_ways) << 2
                | u64::from(t.once && matches!(t.pattern, Pattern::Custom(_))) << 32
                | (t.mapping as u64) << 3,
        );
        h.f32(t.angle_deg);
        for v in [
            t.size_v_mm,
            t.offset[0],
            t.offset[1],
            t.blend,
            t.cap_deg,
            t.soften,
            t.plain_top_deg,
            t.plain_bottom_deg,
            t.aim_turn_deg,
            t.aim_tilt_deg,
        ] {
            h.f32(v);
        }
        if t.pattern.layered() {
            h.u64(u64::from(t.octaves));
            h.f32(t.persistence);
        }
        h.finish()
    }
}

// ---------------------------------------------------------------------------
// Pictures people add.

/// A picture turned into heights: black is low, white is high, stretched
/// so the darkest grey is 0 and the lightest 1.
#[derive(Debug, PartialEq)]
pub struct Heightmap {
    pub name: String,
    pub width: u32,
    pub height: u32,
    data: Vec<u16>,
}

/// Pictures are shrunk to at most this many pixels on the long side.
const PICTURE_SIDE: u32 = 1024;

/// Reads a picture of any kind Amber knows, turned the way the camera that
/// took it says it should stand.
pub fn open_picture(bytes: &[u8]) -> image::ImageResult<image::DynamicImage> {
    use image::ImageDecoder;
    let mut decoder = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()?
        .into_decoder()?;
    let orientation = decoder
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut picture = image::DynamicImage::from_decoder(decoder)?;
    picture.apply_orientation(orientation);
    Ok(picture)
}

impl Heightmap {
    /// Reads a PNG, JPEG, BMP, WebP, TGA, TIFF or GIF picture. Colour turns
    /// to grey, and see-through parts count as black.
    pub fn from_picture(bytes: &[u8], name: &str) -> Result<Heightmap, String> {
        let picture =
            open_picture(bytes).map_err(|e| format!("Could not read the picture ({e})"))?;
        let grey = picture.into_luma_alpha16();
        let (w, h) = grey.dimensions();
        if w < 2 || h < 2 {
            return Err("Picture too small for a texture".into());
        }
        let mut flat = image::ImageBuffer::<image::Luma<u16>, Vec<u16>>::from_fn(w, h, |x, y| {
            let p = grey.get_pixel(x, y);
            image::Luma([((u32::from(p[0]) * u32::from(p[1])) / 65535) as u16])
        });
        let long = w.max(h);
        if long > PICTURE_SIDE {
            let k = PICTURE_SIDE as f32 / long as f32;
            let nw = ((w as f32 * k).round() as u32).max(2);
            let nh = ((h as f32 * k).round() as u32).max(2);
            flat = image::imageops::resize(&flat, nw, nh, image::imageops::FilterType::Triangle);
        }
        let (w, h) = flat.dimensions();
        let raw = flat.into_raw();
        let lo = raw.iter().copied().min().unwrap_or(0);
        let hi = raw.iter().copied().max().unwrap_or(0);
        if hi - lo < 256 {
            return Err("Picture is one flat shade · no texture in it".into());
        }
        let span = f32::from(hi - lo);
        let data = raw
            .iter()
            .map(|&v| (f32::from(v - lo) / span * 65535.0).round() as u16)
            .collect();
        Ok(Heightmap {
            name: tidy_name(name),
            width: w,
            height: h,
            data,
        })
    }

    /// Heights worked out by Amber, row by row from the top, any range:
    /// they are stretched so the lowest is 0 and the highest 1. The name
    /// is kept as given, cut to 40 characters.
    pub fn from_heights(
        name: &str,
        width: u32,
        height: u32,
        heights: &[f32],
    ) -> Result<Heightmap, String> {
        if width < 2 || height < 2 || heights.len() != width as usize * height as usize {
            return Err("A texture needs at least 2 × 2 heights".into());
        }
        let (lo, hi) = heights
            .iter()
            .filter(|h| h.is_finite())
            .fold((f32::MAX, f32::MIN), |(lo, hi), &h| (lo.min(h), hi.max(h)));
        // Also catches no finite heights at all, where lo > hi.
        if hi - lo <= 1e-4 || lo > hi {
            return Err("Came out as one flat shade · no texture in it".into());
        }
        let data = heights
            .iter()
            .map(|&h| {
                let t = if h.is_finite() {
                    (h - lo) / (hi - lo)
                } else {
                    0.0
                };
                (t.clamp(0.0, 1.0) * 65535.0).round() as u16
            })
            .collect();
        let mut name: String = name.chars().filter(|c| !c.is_control()).collect();
        if name.chars().count() > 40 {
            name = name
                .chars()
                .take(39)
                .collect::<String>()
                .trim_end()
                .to_string()
                + "…";
        }
        if name.trim().is_empty() {
            name = "Picture".into();
        }
        Ok(Heightmap {
            name,
            width,
            height,
            data,
        })
    }

    /// The height of one pixel, 0 to 1, counting rows from the top.
    pub fn at(&self, x: u32, y: u32) -> f32 {
        let i = (y.min(self.height - 1) * self.width + x.min(self.width - 1)) as usize;
        f32::from(self.data[i]) / 65535.0
    }

    /// A 16-bit grey PNG with the name in it, as saved in the library and
    /// in plate files.
    pub fn to_png(&self) -> Vec<u8> {
        let mut out = Vec::new();
        let mut encoder = png::Encoder::new(&mut out, self.width, self.height);
        encoder.set_color(png::ColorType::Grayscale);
        encoder.set_depth(png::BitDepth::Sixteen);
        let _ = encoder.add_itxt_chunk("Title".into(), self.name.clone());
        let bytes: Vec<u8> = self.data.iter().flat_map(|v| v.to_be_bytes()).collect();
        if let Ok(mut writer) = encoder.write_header() {
            let _ = writer.write_image_data(&bytes);
        }
        out
    }

    /// Reads a PNG written by [`Heightmap::to_png`], or any PNG at all.
    pub fn from_png(bytes: &[u8]) -> Result<Heightmap, String> {
        Self::from_png_named(bytes, "Picture")
    }

    /// As [`Heightmap::from_png`], with the name to use when the PNG has
    /// none of its own.
    pub fn from_png_named(bytes: &[u8], fallback: &str) -> Result<Heightmap, String> {
        let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
        let reader = decoder.read_info().map_err(|e| e.to_string())?;
        let info = reader.info();
        let title = info
            .utf8_text
            .iter()
            .find(|t| t.keyword == "Title")
            .and_then(|t| t.get_text().ok())
            .or_else(|| {
                info.uncompressed_latin1_text
                    .iter()
                    .find(|t| t.keyword == "Title")
                    .map(|t| t.text.clone())
            });
        let plain = info.color_type == png::ColorType::Grayscale
            && info.bit_depth == png::BitDepth::Sixteen;
        let (w, h) = (info.width, info.height);
        if plain && let Some(size) = reader.output_buffer_size() {
            let mut reader = reader;
            let mut buf = vec![0; size];
            reader.next_frame(&mut buf).map_err(|e| e.to_string())?;
            let data: Vec<u16> = buf
                .chunks_exact(2)
                .take(w as usize * h as usize)
                .map(|b| u16::from_be_bytes([b[0], b[1]]))
                .collect();
            if data.len() == w as usize * h as usize && w >= 2 && h >= 2 {
                return Ok(Heightmap {
                    name: tidy_name(title.as_deref().unwrap_or(fallback)),
                    width: w,
                    height: h,
                    data,
                });
            }
        }
        Heightmap::from_picture(bytes, title.as_deref().unwrap_or(fallback))
    }

    /// The picture's fingerprint. The same picture always gets the same one,
    /// whatever it is called.
    pub fn id(&self) -> u64 {
        let mut h = crate::supports::Fnv::new();
        h.u64(u64::from(self.width) << 32 | u64::from(self.height));
        for chunk in self.data.chunks(4) {
            let mut word = 0u64;
            for (i, v) in chunk.iter().enumerate() {
                word |= u64::from(*v) << (16 * i);
            }
            h.u64(word);
        }
        h.finish() | 1
    }

    /// The height at (u, v) in repeats: one repeat is the picture's width,
    /// and it tiles. The picture's top is at the top.
    fn sample(&self, u: f32, v: f32) -> f32 {
        let (w, h) = (self.width as f32, self.height as f32);
        let x = fract(u) * w - 0.5;
        let y = (1.0 - fract(v * w / h)) * h - 0.5;
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let at = |x: f32, y: f32| {
            let xi = (x as i64).rem_euclid(self.width as i64) as usize;
            let yi = (y as i64).rem_euclid(self.height as i64) as usize;
            f32::from(self.data[yi * self.width as usize + xi]) / 65535.0
        };
        let top = at(x0, y0) * (1.0 - fx) + at(x0 + 1.0, y0) * fx;
        let bottom = at(x0, y0 + 1.0) * (1.0 - fx) + at(x0 + 1.0, y0 + 1.0) * fx;
        top * (1.0 - fy) + bottom * fy
    }
}

/// A file name without its folder or extension, kept short.
fn tidy_name(name: &str) -> String {
    let base = std::path::Path::new(name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(name)
        .trim();
    let mut out: String = base.chars().filter(|c| !c.is_control()).take(40).collect();
    if out.is_empty() {
        out = "Picture".into();
    }
    out
}

/// A surface scanned from life: a grey picture that repeats without a seam,
/// light standing highest.
pub struct Scan {
    pub name: &'static str,
    pub about: &'static str,
    pub shelf: Category,
    /// The repeat it starts at: about as big as the surface would be on a 28
    /// to 32 mm miniature (1:56), with straws and weaves a little bigger so
    /// they print.
    pub size_mm: f32,
    png: &'static [u8],
}

macro_rules! scan {
    ($name:literal, $file:literal, $shelf:ident, $size:literal, $about:literal) => {
        Scan {
            name: $name,
            about: $about,
            shelf: Category::$shelf,
            size_mm: $size,
            png: include_bytes!(concat!("../assets/textures/", $file, ".png")),
        }
    };
}

/// Surfaces scanned by Poly Haven and given to everyone (CC0): see
/// `assets/textures/README.md`. A saved texture keeps its scan by its place
/// here, so new ones go at the end.
pub const SCANS: [Scan; 20] = [
    scan!(
        "Cobblestones",
        "cobblestones",
        Stone,
        42.0,
        "Rounded cobbles in rows, worn smooth"
    ),
    scan!(
        "Fan cobbles",
        "fan-cobbles",
        Stone,
        44.0,
        "Small setts laid in overlapping fans"
    ),
    scan!(
        "Crazy paving",
        "crazy-paving",
        Stone,
        36.0,
        "Flat slabs of every shape with open joints"
    ),
    scan!(
        "Stone setts",
        "stone-setts",
        Stone,
        33.0,
        "Square-cut stones in offset rows"
    ),
    scan!(
        "Stone wall",
        "stone-wall",
        Stone,
        34.0,
        "Many-sided stones fitted tight"
    ),
    scan!(
        "Slate wall",
        "slate-wall",
        Stone,
        44.0,
        "Thin slates stacked without mortar"
    ),
    scan!(
        "Rock ledges",
        "rock-ledges",
        Stone,
        36.0,
        "Big blocks of layered rock, split along the beds"
    ),
    scan!(
        "Rubble wall",
        "rubble-wall",
        Stone,
        26.0,
        "Rough stones set deep in mortar"
    ),
    scan!(
        "Cliff",
        "cliff",
        Stone,
        32.0,
        "Weathered rock in long bands"
    ),
    scan!(
        "Gravel",
        "gravel",
        Stone,
        32.0,
        "Loose stones and grit, for the ground of a base"
    ),
    scan!(
        "Brick wall",
        "brick-wall",
        Buildings,
        36.0,
        "Worn bricks in courses"
    ),
    scan!(
        "Herringbone",
        "herringbone",
        Buildings,
        32.0,
        "Brick paving laid in a herringbone"
    ),
    scan!(
        "Roof tiles",
        "roof-tiles",
        Buildings,
        36.0,
        "Rows of fluted clay tiles"
    ),
    scan!(
        "Roof slates",
        "roof-slates",
        Buildings,
        54.0,
        "Overlapping slates, rows staggered"
    ),
    scan!(
        "Thatch",
        "thatch",
        Buildings,
        18.0,
        "Reed thatch, the straws running down"
    ),
    scan!(
        "Rough planks",
        "rough-planks",
        Buildings,
        34.0,
        "Sawn boards of mixed lengths"
    ),
    scan!(
        "Floorboards",
        "floorboards",
        Buildings,
        26.0,
        "Long boards side by side"
    ),
    scan!(
        "Corrugated iron",
        "corrugated-iron",
        Buildings,
        20.0,
        "Sheet metal in even waves"
    ),
    scan!(
        "Burlap",
        "burlap",
        Fabric,
        8.0,
        "Coarse hessian weave, as on a sack"
    ),
    scan!(
        "Pine bark",
        "pine-bark",
        Nature,
        30.0,
        "Deep plates of pine bark"
    ),
];

fn scan(i: u16) -> Option<&'static Scan> {
    SCANS.get(usize::from(i))
}

/// A scan's heights, read from its picture the first time it is used.
fn scan_picture(i: u16) -> Option<Arc<Heightmap>> {
    static READ: LazyLock<Vec<std::sync::OnceLock<Option<Arc<Heightmap>>>>> =
        LazyLock::new(|| SCANS.iter().map(|_| std::sync::OnceLock::new()).collect());
    let s = scan(i)?;
    READ.get(usize::from(i))?
        .get_or_init(|| Heightmap::from_png_named(s.png, s.name).ok().map(Arc::new))
        .clone()
}

static PICTURES: LazyLock<RwLock<HashMap<u64, Arc<Heightmap>>>> = LazyLock::new(Default::default);

/// Makes a picture available to models, returning its id.
pub fn add_picture(map: Heightmap) -> u64 {
    let id = map.id();
    if let Ok(mut pictures) = PICTURES.write() {
        pictures.entry(id).or_insert_with(|| Arc::new(map));
    }
    id
}

pub fn picture(id: u64) -> Option<Arc<Heightmap>> {
    PICTURES.read().ok()?.get(&id).cloned()
}

/// Every picture added so far, by name.
pub fn pictures() -> Vec<(u64, Arc<Heightmap>)> {
    let mut all: Vec<_> = PICTURES
        .read()
        .map(|p| p.iter().map(|(id, m)| (*id, Arc::clone(m))).collect())
        .unwrap_or_default();
    all.sort_by(|a, b| {
        a.1.name
            .to_lowercase()
            .cmp(&b.1.name.to_lowercase())
            .then(a.0.cmp(&b.0))
    });
    all
}

pub fn forget_picture(id: u64) {
    if let Ok(mut pictures) = PICTURES.write() {
        pictures.remove(&id);
    }
}

/// Loads every picture saved in `dir` into the library, returning how many.
pub fn load_pictures(dir: &std::path::Path) -> usize {
    library_files(dir)
        .into_iter()
        .filter_map(|(_, map)| map)
        .map(add_picture)
        .count()
}

/// Every picture in the library folder, read. Amber keeps its own as PNG,
/// but a picture dropped in the folder by hand counts too.
fn library_files(dir: &std::path::Path) -> Vec<(std::path::PathBuf, Option<Heightmap>)> {
    const KINDS: [&str; 9] = [
        "png", "jpg", "jpeg", "bmp", "webp", "tga", "tif", "tiff", "gif",
    ];
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<_> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| KINDS.contains(&e.to_ascii_lowercase().as_str()))
        })
        .collect();
    found.sort();
    found
        .into_iter()
        .map(|path| {
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("Picture")
                .to_string();
            let png = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("png"));
            let map = std::fs::read(&path).ok().and_then(|bytes| {
                if png {
                    // A picture saved by Amber is named after its fingerprint
                    // and carries its real name inside.
                    let named = u64::from_str_radix(&stem, 16).is_err();
                    Heightmap::from_png_named(&bytes, if named { &stem } else { "Picture" }).ok()
                } else {
                    Heightmap::from_picture(&bytes, &stem).ok()
                }
            });
            (path, map)
        })
        .collect()
}

/// Takes a picture out of the library folder: the copy Amber saved and any
/// file it was read from. Returns how many files went.
pub fn delete_picture_files(dir: &std::path::Path, id: u64) -> usize {
    library_files(dir)
        .into_iter()
        .filter(|(_, map)| map.as_ref().is_some_and(|m| m.id() == id))
        .filter(|(path, _)| std::fs::remove_file(path).is_ok())
        .count()
}

/// Where a picture with this id is kept in the library folder.
pub fn picture_file(dir: &std::path::Path, id: u64) -> std::path::PathBuf {
    dir.join(format!("{id:016x}.png"))
}

// ---------------------------------------------------------------------------
// Noise.

fn fract(x: f32) -> f32 {
    x - x.floor()
}

/// 0 at whole numbers, 1 halfway between.
fn tri(t: f32) -> f32 {
    1.0 - 2.0 * (fract(t) - 0.5).abs()
}

/// Smooth step from 0 at `e0` to 1 at `e1`; either way round.
fn smooth(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn mix(mut x: u32) -> u32 {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb_352d);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846c_a68b);
    x ^= x >> 16;
    x
}

fn hash3(x: i32, y: i32, z: i32) -> u32 {
    mix((x as u32).wrapping_mul(0x8da6_b343)
        ^ (y as u32).wrapping_mul(0xd816_3841)
        ^ (z as u32).wrapping_mul(0xcb1a_b31f))
}

/// A hash as a number in 0..1.
fn unit(h: u32) -> f32 {
    (h >> 8) as f32 / 16_777_216.0
}

/// Smooth value noise in 0..1.
fn value_noise(p: Vec3) -> f32 {
    let base = p.floor();
    let f = p - base;
    let s = f * f * (Vec3::splat(3.0) - 2.0 * f);
    let (x, y, z) = (base.x as i32, base.y as i32, base.z as i32);
    let at = |i: i32, j: i32, k: i32| unit(hash3(x + i, y + j, z + k));
    let lerp = |a: f32, b: f32, t: f32| a + (b - a) * t;
    let x00 = lerp(at(0, 0, 0), at(1, 0, 0), s.x);
    let x10 = lerp(at(0, 1, 0), at(1, 1, 0), s.x);
    let x01 = lerp(at(0, 0, 1), at(1, 0, 1), s.x);
    let x11 = lerp(at(0, 1, 1), at(1, 1, 1), s.x);
    lerp(lerp(x00, x10, s.y), lerp(x01, x11, s.y), s.z)
}

/// Gradient noise, about -1..1 and 0 on average.
fn perlin(p: Vec3) -> f32 {
    let base = p.floor();
    let f = p - base;
    let fade = |t: f32| t * t * t * (t * (t * 6.0 - 15.0) + 10.0);
    let (u, v, w) = (fade(f.x), fade(f.y), fade(f.z));
    let (x, y, z) = (base.x as i32, base.y as i32, base.z as i32);
    let g = |i: i32, j: i32, k: i32| {
        let d = f - Vec3::new(i as f32, j as f32, k as f32);
        // The twelve edge directions of a cube.
        match hash3(x + i, y + j, z + k) % 12 {
            0 => d.x + d.y,
            1 => -d.x + d.y,
            2 => d.x - d.y,
            3 => -d.x - d.y,
            4 => d.x + d.z,
            5 => -d.x + d.z,
            6 => d.x - d.z,
            7 => -d.x - d.z,
            8 => d.y + d.z,
            9 => -d.y + d.z,
            10 => d.y - d.z,
            _ => -d.y - d.z,
        }
    };
    let lerp = |a: f32, b: f32, t: f32| a + (b - a) * t;
    let x00 = lerp(g(0, 0, 0), g(1, 0, 0), u);
    let x10 = lerp(g(0, 1, 0), g(1, 1, 0), u);
    let x01 = lerp(g(0, 0, 1), g(1, 0, 1), u);
    let x11 = lerp(g(0, 1, 1), g(1, 1, 1), u);
    lerp(lerp(x00, x10, v), lerp(x01, x11, v), w)
}

// Measured spread of `perlin`, of its size, and of a ridge folded from it,
// so each layer of noise is scaled to the same strength.
const PERLIN_SD: f32 = 0.27;
const FOLD_MEAN: f32 = 0.22;
const FOLD_SD: f32 = 0.156;
const RIDGE_MEAN: f32 = 0.51;
const RIDGE_SD: f32 = 0.28;

/// The cells of space around scattered points: the distance to the nearest
/// point, to the nearest wall between cells, and a random value for the cell.
struct Cells {
    near: f32,
    wall: f32,
    value: f32,
}

fn feature(c: [i32; 3]) -> (Vec3, u32) {
    let h = hash3(c[0], c[1], c[2]);
    let jitter = Vec3::new(
        unit(mix(h ^ 0x9e37_79b9)),
        unit(mix(h ^ 0x7f4a_7c15)),
        unit(mix(h ^ 0x94d0_49bb)),
    );
    (
        Vec3::new(c[0] as f32, c[1] as f32, c[2] as f32) + Vec3::splat(0.1) + jitter * 0.8,
        h,
    )
}

fn cells(p: Vec3) -> Cells {
    let b = p.floor();
    let base = [b.x as i32, b.y as i32, b.z as i32];
    let mut best = (f32::MAX, Vec3::ZERO, base, 0u32);
    for dz in -1..=1 {
        for dy in -1..=1 {
            for dx in -1..=1 {
                let c = [base[0] + dx, base[1] + dy, base[2] + dz];
                let (q, h) = feature(c);
                let d = (q - p).length_squared();
                if d < best.0 {
                    best = (d, q, c, h);
                }
            }
        }
    }
    let (d1, q1, c1, h1) = best;
    // The nearest wall is the bisecting plane to some neighbour of the
    // nearest point's cell.
    let mut wall = f32::MAX;
    for dz in -1..=1 {
        for dy in -1..=1 {
            for dx in -1..=1 {
                if dx == 0 && dy == 0 && dz == 0 {
                    continue;
                }
                let (q, _) = feature([c1[0] + dx, c1[1] + dy, c1[2] + dz]);
                let Some(dir) = (q - q1).try_normalize() else {
                    continue;
                };
                wall = wall.min(((q1 + q) * 0.5 - p).dot(dir));
            }
        }
    }
    Cells {
        near: d1.sqrt(),
        wall: wall.max(0.0),
        value: unit(mix(h1 ^ 0x2545_f491)),
    }
}

// ---------------------------------------------------------------------------
// Flat patterns.

/// The middle of the nearest cell of a honeycomb whose cells are one repeat
/// across, and the offset from it.
fn hex_cell(p: Vec2) -> (Vec2, Vec2) {
    let a = Vec2::new(p.x.round(), (p.y / SQRT_3).round() * SQRT_3);
    let b = Vec2::new(
        (p.x - 0.5).round() + 0.5,
        ((p.y / SQRT_3) - 0.5).round() * SQRT_3 + 0.5 * SQRT_3,
    );
    let (da, db) = (p - a, p - b);
    if da.length_squared() < db.length_squared() {
        (a, da)
    } else {
        (b, db)
    }
}

/// How far inside its hexagon an offset from the middle is, 0.5 at the
/// middle and 0 on the edge.
fn hex_inside(o: Vec2) -> f32 {
    let k =
        o.x.abs()
            .max((0.5 * o.x + 0.5 * SQRT_3 * o.y).abs())
            .max((-0.5 * o.x + 0.5 * SQRT_3 * o.y).abs());
    0.5 - k
}

/// A round dome of radius `r` at distance `d` from its middle.
fn dome(d: f32, r: f32) -> f32 {
    let x = d / r;
    if x < 1.0 { (1.0 - x * x).sqrt() } else { 0.0 }
}

/// A woven cloth on a grid of threads `per` to a repeat. `over` says whether
/// the thread running along v (the warp) is on top in a cell.
fn cloth(u: f32, v: f32, per: f32, over: impl Fn(i64, i64) -> bool) -> f32 {
    let (x, y) = (u * per, v * per);
    let (i, j) = (x.floor() as i64, y.floor() as i64);
    let (fx, fy) = (fract(x), fract(y));
    // Round across each thread, dipping where it goes under the next one.
    let across = |t: f32| (PI * t).sin().max(0.0).sqrt();
    if over(i, j) {
        let mut h = across(fx);
        if !over(i, j + 1) {
            h *= 0.55 + 0.45 * smooth(1.0, 0.55, fy);
        }
        if !over(i, j - 1) {
            h *= 0.55 + 0.45 * smooth(0.0, 0.45, fy);
        }
        0.3 + 0.7 * h
    } else {
        let mut h = across(fy);
        if over(i + 1, j) {
            h *= 0.55 + 0.45 * smooth(1.0, 0.55, fx);
        }
        if over(i - 1, j) {
            h *= 0.55 + 0.45 * smooth(0.0, 0.45, fx);
        }
        0.3 + 0.7 * h
    }
}

/// An elliptical bump: middle `c`, long axis along `dir` (unit), half
/// length `a`, half width `b`.
fn lozenge(p: Vec2, c: Vec2, dir: Vec2, a: f32, b: f32) -> f32 {
    let q = p - c;
    let s = q.dot(dir) / a;
    let t = (q.x * dir.y - q.y * dir.x) / b;
    let r = s * s + t * t;
    if r < 1.0 { (1.0 - r).sqrt() } else { 0.0 }
}

/// A flat pattern's height in 0..1 at (u, v), in repeats. Each repeats every
/// whole step in u, so it wraps round a can without a seam.
fn flat(pattern: Pattern, u: f32, v: f32) -> f32 {
    match pattern {
        // Two sets of diagonal grooves leave pyramids between them.
        Pattern::Knurl => tri(u + v).min(tri(u - v)),
        Pattern::StraightKnurl => tri(u),
        Pattern::CrossHatch => tri(u).min(tri(v)),
        Pattern::Bumps => dome((fract(u) - 0.5).hypot(fract(v) - 0.5), 0.4),
        Pattern::Dots => dome(hex_cell(Vec2::new(u, v)).1.length(), 0.4),
        Pattern::TreadPlate => {
            // Each cell holds one bar, turned the other way from its neighbours.
            // Two bars to a repeat each way, so it wraps round a can.
            let (i, j) = ((u * 2.0).floor() as i64, (v * 2.0).floor() as i64);
            let (x, y) = (fract(u * 2.0) - 0.5, fract(v * 2.0) - 0.5);
            let (s, t) = if (i + j).rem_euclid(2) == 0 {
                ((x + y) * FRAC_1_SQRT_2, (y - x) * FRAC_1_SQRT_2)
            } else {
                ((x - y) * FRAC_1_SQRT_2, (x + y) * FRAC_1_SQRT_2)
            };
            let d = (s.abs() - 0.24).max(0.0).hypot(t);
            smooth(0.15, 0.07, d)
        }
        Pattern::Serrated => {
            // A long ramp up, then a short steep drop.
            let f = fract(u);
            (f / 0.88).min((1.0 - f) / 0.12).min(1.0)
        }
        Pattern::Ribs => 0.5 + 0.5 * (u * TAU).cos(),
        Pattern::Pinstripe => smooth(0.11, 0.05, (fract(u) - 0.5).abs()),
        Pattern::Waves => {
            let w = u + 0.28 * (v * PI).sin();
            0.5 + 0.5 * (w * TAU).cos()
        }
        Pattern::Chevron => {
            let zig = (fract(v * 0.5) - 0.5).abs() * 2.0;
            smooth(0.22, 0.42, tri(u + zig))
        }
        Pattern::Honeycomb => smooth(0.035, 0.1, hex_inside(hex_cell(Vec2::new(u, v)).1)),
        Pattern::Squares => {
            let d = 0.5 - (fract(u) - 0.5).abs().max((fract(v) - 0.5).abs());
            smooth(0.035, 0.1, d)
        }
        Pattern::Bricks => {
            // Bricks twice as long as they are tall, every other row shifted.
            let row = (v * 2.0).floor();
            let uu = u + 0.5 * row.rem_euclid(2.0);
            let dx = 0.5 - (fract(uu) - 0.5).abs();
            let dy = (0.5 - (fract(v * 2.0) - 0.5).abs()) * 0.5;
            smooth(0.025, 0.075, dx.min(dy))
        }
        Pattern::Triangles => {
            // Three sets of lines at 60 degrees meet at the corners of the
            // triangles; each triangle has sides one repeat long.
            let h = SQRT_3 * 0.5;
            let line = |t: f32| (0.5 - (fract(t / h) - 0.5).abs()) * h;
            let d = line(v)
                .min(line(-SQRT_3 * 0.5 * u + 0.5 * v))
                .min(line(-SQRT_3 * 0.5 * u - 0.5 * v));
            smooth(0.025, 0.08, d)
        }
        Pattern::Diamonds => {
            let d = (0.5 - (fract(u + v) - 0.5).abs()).min(0.5 - (fract(u - v) - 0.5).abs())
                * FRAC_1_SQRT_2;
            smooth(0.025, 0.07, d)
        }
        Pattern::Studs => smooth(0.36, 0.3, (fract(u) - 0.5).hypot(fract(v) - 0.5)),
        Pattern::Scales => {
            // Rows half a repeat apart, each shifted half a repeat. A row lies
            // over the one below it, so a scale shows its lower, rounded part,
            // rising to its rim where it rests on the row beneath.
            let r = 0.56;
            let top = (v * 2.0).floor() + 1.0;
            let mut out = 0.0;
            for k in 0..4 {
                let row = top - k as f32;
                let cy = row * 0.5;
                let shift = 0.5 * row.rem_euclid(2.0);
                let cx = (u - shift).round() + shift;
                let d = (u - cx).hypot(v - cy);
                if d < r {
                    let x = d / r;
                    out = 0.1 + 0.9 * x * x * (1.0 - smooth(0.93, 1.0, x) * 0.15);
                    break;
                }
            }
            out
        }
        Pattern::Quilted => {
            let a = (fract(u + v) * PI).sin();
            let b = (fract(u - v) * PI).sin();
            (a * b).max(0.0).sqrt()
        }
        Pattern::EggCrate => 0.5 + 0.25 * ((u * TAU).cos() + (v * TAU).cos()),
        Pattern::Cubes => {
            // Each hexagon is a cube seen corner on: three faces sloping
            // away from its middle.
            let (_, o) = hex_cell(Vec2::new(u, v));
            let c = SQRT_3 * 0.5;
            let m = (o.x * c + o.y * 0.5).max(-o.x * c + o.y * 0.5).max(-o.y);
            1.0 - (m * SQRT_3).clamp(0.0, 1.0)
        }
        Pattern::Weave => {
            // Blocks half a repeat across, each of three strands, turned a
            // quarter from block to block.
            let (bu, bv) = (u * 2.0, v * 2.0);
            let cell = (bu.floor() + bv.floor()) as i64;
            let (across, along) = if cell.rem_euclid(2) == 0 {
                (bu, fract(bv))
            } else {
                (bv, fract(bu))
            };
            let strand = (fract(across * 3.0) * PI).sin().max(0.0).sqrt();
            let ends = smooth(0.0, 0.12, along) * smooth(1.0, 0.88, along);
            0.2 + 0.8 * strand * (0.6 + 0.4 * ends)
        }
        Pattern::Twill => cloth(u, v, 4.0, |i, j| (i + j).rem_euclid(4) < 2),
        Pattern::CarbonFibre => {
            let tows = cloth(u, v, 4.0, |i, j| (i + j).rem_euclid(4) < 2);
            // Fine fibres along each tow.
            let (i, j) = ((u * 4.0).floor() as i64, (v * 4.0).floor() as i64);
            let across = if (i + j).rem_euclid(4) < 2 { u } else { v };
            let fibres = 0.5 + 0.5 * (across * TAU * 24.0).cos();
            (0.85 * (tows - 0.3) / 0.7 + 0.15 * fibres).clamp(0.0, 1.0)
        }
        Pattern::Canvas => cloth(u, v, 4.0, |i, j| (i + j).rem_euclid(2) == 0),
        Pattern::Knit => {
            // Each stitch is a V of two slanted loops. Rows overlap a little.
            let row_h = 0.8;
            let row = (v / row_h).floor();
            let mut h: f32 = 0.0;
            for k in -1..=1 {
                let cy = (row + k as f32 + 0.5) * row_h;
                let cx = u.floor() + 0.5;
                for side in [-1.0f32, 1.0] {
                    for shift in [-1.0, 0.0, 1.0] {
                        let c = Vec2::new(cx + shift + side * 0.24, cy);
                        let dir = Vec2::new(side * 0.45, 0.9).normalize();
                        h = h.max(lozenge(Vec2::new(u, v), c, dir, 0.5, 0.22));
                    }
                }
            }
            h
        }
        Pattern::Net => {
            let a = 0.5 - (fract(u + v) - 0.5).abs();
            let b = 0.5 - (fract(u - v) - 0.5).abs();
            smooth(0.075, 0.03, a.min(b) * FRAC_1_SQRT_2)
        }
        _ => 0.0,
    }
}

// ---------------------------------------------------------------------------
// Solid patterns, in repeats.

fn wood(p: Vec3) -> f32 {
    // Rings round the X axis, pushed about by slow noise so they wander.
    let wander = value_noise(p * Vec3::new(0.08, 0.35, 0.35)) - 0.5;
    let r = p.y.hypot(p.z) + wander * 2.2;
    let ring = fract(r);
    // Soft wood wears away; the hard late wood of each year stands up.
    let late = ring.powf(2.6);
    let fibres = value_noise(p * Vec3::new(0.25, 7.0, 7.0));
    0.82 * late + 0.18 * fibres
}

fn stone(p: Vec3) -> f32 {
    // Rounded cobbles of a few heights, with gaps between them.
    let c = cells(p);
    let inside = c.wall / (c.wall + c.near).max(1e-6);
    let crown = (1.0 - (1.0 - inside).powi(2)).max(0.0).sqrt();
    smooth(0.0, 0.06, c.wall)
        * (0.5 + 0.5 * crown)
        * (0.8 + 0.2 * c.value)
        * (0.92 + 0.08 * value_noise(p * 4.0))
}

fn leather(p: Vec3) -> f32 {
    // Soft round pebbles pressed together, with fine pores.
    let c = cells(p);
    let pebble = smooth(0.0, 0.32, c.wall).sqrt();
    0.86 * pebble + 0.14 * value_noise(p * 4.5)
}

fn hammered(p: Vec3) -> f32 {
    // Round dents meeting in sharp ridges.
    let c = cells(p);
    (c.near / 0.65).min(1.0).powi(2)
}

fn crackle(p: Vec3) -> f32 {
    let c = cells(p);
    smooth(0.0, 0.05, c.wall) * (0.88 + 0.12 * c.value)
}

fn bark(p: Vec3) -> f32 {
    // Noise stretched long in Z, folded into ridges where it crosses zero.
    let q = p * Vec3::new(1.4, 1.4, 0.22);
    let a = 1.0 - (perlin(q) / (2.5 * PERLIN_SD)).abs().min(1.0);
    let b = 1.0
        - (perlin(q * 2.3 + Vec3::splat(7.1)) / (2.5 * PERLIN_SD))
            .abs()
            .min(1.0);
    (0.7 * a + 0.3 * b).powf(1.6)
}

fn sand(p: Vec3) -> f32 {
    let n = 0.5 * value_noise(p * 2.0)
        + 0.3 * value_noise(p * 4.7 + Vec3::splat(3.3))
        + 0.2 * value_noise(p * 9.3 + Vec3::splat(8.9));
    ((n - 0.5) * 2.0 + 0.5).clamp(0.0, 1.0)
}

// ---------------------------------------------------------------------------
// Reading heights.

/// The axis a wrapped pattern goes round, found from the painted surface.
#[derive(Clone, Copy, Debug)]
struct Wrap {
    axis: Vec3,
    e1: Vec3,
    e2: Vec3,
    /// A point on the axis, in printed millimetres.
    center: Vec3,
    /// Repeats round the axis: a whole number, so the ends meet.
    around: f32,
}

/// The middle and size of a spherical mapping, and its pole.
#[derive(Clone, Copy, Debug)]
struct Globe {
    center: Vec3,
    /// The pole, and two directions round the equator.
    pole: Vec3,
    e1: Vec3,
    e2: Vec3,
    radius: f32,
    /// Repeats round the equator: a whole number, so the ends meet.
    around: f32,
}

/// The outline seen from above that an outline mapping follows: a convex
/// loop, with the distance along it to each corner.
#[derive(Clone, Debug)]
struct Loop {
    corners: Vec<Vec2>,
    run: Vec<f32>,
    length: f32,
    /// Repeats round the loop: a whole number, so the ends meet.
    around: f32,
}

impl Loop {
    /// How far along the loop the point nearest `p` lies.
    fn at(&self, p: Vec2) -> f32 {
        let mut best = (f32::MAX, 0.0);
        for (i, &a) in self.corners.iter().enumerate() {
            let b = self.corners[(i + 1) % self.corners.len()];
            let ab = b - a;
            let len2 = ab.length_squared();
            let t = if len2 > 0.0 {
                ((p - a).dot(ab) / len2).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let d = (a + ab * t - p).length_squared();
            if d < best.0 {
                best = (d, self.run[i] + t * len2.sqrt());
            }
        }
        best.1
    }
}

/// What a mapping follows on one model, worked out once from the paint.
#[derive(Clone, Debug, Default)]
enum Laid {
    #[default]
    Plain,
    Wrap(Wrap),
    Globe(Globe),
    Loop(Loop),
}

/// Six directions round a circle, for softening.
const RING: [(f32, f32); 6] = [
    (1.0, 0.0),
    (0.5, 0.866_025_4),
    (-0.5, 0.866_025_4),
    (-1.0, 0.0),
    (-0.5, -0.866_025_4),
    (0.5, -0.866_025_4),
];

/// Everything needed to read a texture's height at a point.
struct Sampler {
    t: Texture,
    cos: f32,
    sin: f32,
    /// One repeat across and up, in millimetres.
    size_u: f32,
    size_v: f32,
    /// How far softening reaches, in repeats.
    soft: f32,
    /// How sharply the triplanar mapping favours the plane faced most.
    power: f32,
    map: Option<Arc<Heightmap>>,
    laid: Laid,
    /// Where a picture laid flat has its middle: the middle of the paint.
    centre: Option<Vec3>,
}

impl Sampler {
    fn new(t: Texture) -> Sampler {
        let t = t.sanitized();
        let (sin, cos) = t.angle_deg.to_radians().sin_cos();
        let map = match t.pattern {
            Pattern::Custom(id) => picture(id),
            Pattern::Scan(i) => scan_picture(i),
            _ => None,
        };
        Sampler {
            t,
            cos,
            sin,
            size_u: t.size_mm,
            size_v: t.size_v(),
            soft: t.soften * 0.12,
            // A blend of one half gives the fourth power the box always had.
            power: 2f32.powf(4.0 * (1.0 - t.blend)),
            map,
            laid: Laid::Plain,
            centre: None,
        }
    }

    /// Finds the axis, middle or outline the mapping follows: `spots` are
    /// points on the painted surface with their areas, `corners` the corners
    /// of the painted faces, all in printed millimetres.
    fn fit(&mut self, spots: &[(Vec3, f32)], corners: &[Vec3]) {
        if !self.t.pattern.uses_mapping() || spots.is_empty() {
            return;
        }
        self.laid = match (self.t.mapping, self.t.mapping.axis()) {
            (_, Some(axis)) => Laid::Wrap(fit_wrap(axis, spots, self.size_u)),
            (Mapping::WrapAimed, _) => Laid::Wrap(fit_wrap(self.t.aim(), spots, self.size_u)),
            (Mapping::Sphere, _) => Laid::Globe(fit_globe(spots, self.size_u, self.t.aim())),
            (Mapping::Outline, _) => fit_loop(corners, self.size_u).map_or(Laid::Plain, Laid::Loop),
            _ => Laid::Plain,
        };
        // A picture laid flat sits with its middle at the middle of what is
        // painted, rather than wherever the model's origin puts it.
        if matches!(self.t.pattern, Pattern::Custom(_)) && matches!(self.laid, Laid::Plain) {
            let (sum, area) = spots
                .iter()
                .fold((Vec3::ZERO, 0.0), |(s, a), &(p, w)| (s + p * w, a + w));
            if area > 0.0 {
                self.centre = Some(sum / area);
            }
        }
    }

    fn flat(&self, u: f32, v: f32) -> f32 {
        match &self.map {
            Some(map) => map.sample(u, v),
            None => flat(self.t.pattern, u, v),
        }
    }

    /// The pattern at (u, v) in repeats, shifted, and softened when asked.
    fn rep(&self, u: f32, v: f32) -> f32 {
        let (u, v) = (u + self.t.offset[0], v + self.t.offset[1]);
        // A picture shown once is plain outside its first repeat: the
        // height that, after any inverting, leaves the surface as it is.
        if self.t.once
            && let Some(map) = &self.map
        {
            let tall = map.height as f32 / map.width.max(1) as f32;
            if !(0.0..1.0).contains(&u) || !(0.0..tall).contains(&v) {
                return if self.t.both_ways {
                    0.5
                } else if self.t.invert {
                    1.0
                } else {
                    0.0
                };
            }
        }
        if self.soft <= 0.0 {
            return self.flat(u, v);
        }
        let mut sum = 2.0 * self.flat(u, v);
        for (c, s) in RING {
            sum += self.flat(u + self.soft * c, v + self.soft * s);
        }
        sum / 8.0
    }

    /// The pattern at (x, y) millimetres on a plane: turned by the angle,
    /// then stretched to the repeat.
    fn tile(&self, x: f32, y: f32) -> f32 {
        let (u, v) = (x * self.cos + y * self.sin, -x * self.sin + y * self.cos);
        let [du, dv] = match (&self.centre, &self.map) {
            // A picture repeats its height up for every width across.
            (Some(_), Some(map)) => [0.5, 0.5 * map.height as f32 / map.width.max(1) as f32],
            _ => [0.0, 0.0],
        };
        self.rep(u / self.size_u + du, v / self.size_v + dv)
    }

    /// The angle leans a wrapped pattern into a spiral, which still meets
    /// itself all the way round: repeats across per repeat up.
    fn lean(&self) -> f32 {
        // Kept off upright, on the side it leans to.
        let side = if self.cos < -1e-6 { -1.0 } else { 1.0 };
        let cos = side * self.cos.abs().max(0.2);
        (self.sin / cos).clamp(-5.0, 5.0)
    }

    /// A solid pattern's height at `p`, in repeats.
    fn solid(&self, p: Vec3) -> f32 {
        // Turned about Z, and nudged off the noise lattice.
        let p = Vec3::new(
            p.x * self.cos + p.y * self.sin,
            -p.x * self.sin + p.y * self.cos,
            p.z,
        ) + Vec3::new(0.37, 0.71, 0.13);
        match self.t.pattern {
            Pattern::WoodGrain => wood(p),
            Pattern::Stone => stone(p),
            Pattern::Leather => leather(p),
            Pattern::Hammered => hammered(p),
            Pattern::Crackle => crackle(p),
            Pattern::Bark => bark(p),
            Pattern::Sand => sand(p),
            Pattern::Perlin => self.layers(p, |n| n / PERLIN_SD),
            Pattern::Billow => self.layers(p, |n| (n.abs() - FOLD_MEAN) / FOLD_SD),
            Pattern::Ridged => self.layers(p, |n| {
                let r = (1.0 - n.abs() / (2.5 * PERLIN_SD)).max(0.0);
                (r * r - RIDGE_MEAN) / RIDGE_SD
            }),
            Pattern::Voronoi => {
                let c = cells(p);
                0.8 * c.value + 0.2 * (c.near / 0.9).min(1.0)
            }
            _ => 0.0,
        }
    }

    /// Layers of noise, each twice as fine as the last, scaled so they add
    /// up to about 0..1. `shape` turns raw noise into a layer of spread 1.
    fn layers(&self, p: Vec3, shape: impl Fn(f32) -> f32) -> f32 {
        let (mut sum, mut amp, mut power, mut q) = (0.0, 1.0, 0.0, p);
        for o in 0..self.t.octaves {
            sum += shape(perlin(
                q + Vec3::new(o as f32 * 17.3, o as f32 * 5.9, o as f32 * 11.1),
            )) * amp;
            power += amp * amp;
            amp *= self.t.persistence;
            q *= 2.0;
        }
        0.5 + 0.5 * (sum / power.sqrt() / 2.2).clamp(-1.0, 1.0)
    }

    /// The height in 0..1 at `q` (printed millimetres, in the model's frame)
    /// on a surface facing `n`.
    fn at(&self, q: Vec3, n: Vec3) -> f32 {
        let h = match self.t.pattern.kind() {
            Kind::Points => {
                let k = (q * 1000.0).round();
                unit(hash3(k.x as i32, k.y as i32, k.z as i32))
            }
            Kind::Solid => self.solid(q / self.size_u),
            Kind::Flat | Kind::Picture => self.laid_at(q, n),
        };
        if self.t.invert { 1.0 - h } else { h }
    }

    /// The height at a point of an unwrapped chart, in millimetres on the
    /// flat.
    fn at_flat(&self, uv: Vec2) -> f32 {
        let h = self.tile(uv.x, uv.y);
        if self.t.invert { 1.0 - h } else { h }
    }

    /// A flat pattern or picture, laid by the mapping.
    fn laid_at(&self, q: Vec3, n: Vec3) -> f32 {
        // Measured from the middle of the paint; `tile` moves the picture
        // half its size, so its middle lands there.
        let q = q - self.centre.unwrap_or(Vec3::ZERO);
        match (&self.laid, self.t.mapping) {
            (Laid::Wrap(w), _) => self.wrapped(w, q, n),
            (Laid::Globe(g), _) => self.globe(g, q),
            (Laid::Loop(l), _) => self.outline(l, q, n),
            (_, Mapping::FlatZ) => self.tile(q.x, q.y),
            (_, Mapping::FlatY) => self.tile(q.x, q.z),
            (_, Mapping::FlatX) => self.tile(q.y, q.z),
            (_, Mapping::Aimed) => {
                // Seen along the aim, across and up as on a screen; the far
                // side reads the right way round from its own side.
                let aim = self.t.aim();
                let up = if aim.z.abs() > 0.99 { Vec3::Y } else { Vec3::Z };
                let v_dir = (up - aim * up.dot(aim)).normalize();
                let u_dir = v_dir.cross(aim);
                let s = if n.dot(aim) < 0.0 { -1.0 } else { 1.0 };
                self.tile(q.dot(u_dir) * s, q.dot(v_dir))
            }
            (_, Mapping::Cube) => self.planes(q, n, self.cube_weights(n)),
            _ => self.planes(q, n, n.abs().powf(self.power)),
        }
    }

    /// The three axis planes, each read the right way round from outside,
    /// mixed by the weights `w`.
    fn planes(&self, q: Vec3, n: Vec3, w: Vec3) -> f32 {
        let sum = w.x + w.y + w.z;
        if sum < 1e-9 {
            return 0.0;
        }
        let sign = |c: f32| if c < 0.0 { -1.0 } else { 1.0 };
        let mut h = 0.0;
        if w.x > 1e-4 * sum {
            h += w.x * self.tile(q.y * sign(n.x), q.z);
        }
        if w.y > 1e-4 * sum {
            h += w.y * self.tile(-q.x * sign(n.y), q.z);
        }
        if w.z > 1e-4 * sum {
            h += w.z * self.tile(q.x * sign(n.z), q.y);
        }
        h / sum
    }

    /// Cuboid: the plane a surface faces most takes it whole, but for a
    /// band either side of the seams, as wide as the blend asks.
    fn cube_weights(&self, n: Vec3) -> Vec3 {
        let a = n.abs();
        let band = 0.01 + 0.2 * self.t.blend;
        Vec3::new(
            smooth(-band, band, a.x - a.y.max(a.z)),
            smooth(-band, band, a.y - a.x.max(a.z)),
            smooth(-band, band, a.z - a.x.max(a.y)),
        )
    }

    /// How much a surface whose normal runs `up` along a wrap's axis
    /// counts as an end cap rather than a side, 0..1.
    fn cap_share(&self, up: f32) -> f32 {
        if self.t.cap_deg <= 0.0 {
            return 0.0;
        }
        let at = self.t.cap_deg.to_radians().cos();
        let band = (0.02 + 0.2 * self.t.blend).min(1.0 - at).max(1e-3);
        smooth(at - band, at + band, up.abs())
    }

    /// Wrapped round the axis; ends facing along it take the pattern flat.
    fn wrapped(&self, w: &Wrap, q: Vec3, n: Vec3) -> f32 {
        let r = q - w.center;
        let (x, y) = (r.dot(w.e1), r.dot(w.e2));
        let up = n.dot(w.axis);
        let cap = self.cap_share(up);
        let mut h = 0.0;
        if cap < 1.0 {
            let v = r.dot(w.axis) / self.size_v;
            let u = y.atan2(x) / TAU * w.around + v * self.lean();
            h += (1.0 - cap) * self.rep(u, v);
        }
        if cap > 0.0 {
            let s = if up < 0.0 { -1.0 } else { 1.0 };
            h += cap * self.tile(x * s, y);
        }
        h
    }

    /// Round the middle like a globe: across is the longitude, up the
    /// distance along the meridian.
    fn globe(&self, g: &Globe, q: Vec3) -> f32 {
        let r = q - g.center;
        let len = r.length();
        if len < 1e-6 {
            return self.rep(0.0, 0.0);
        }
        let v = (r.dot(g.pole) / len).clamp(-1.0, 1.0).asin() * g.radius / self.size_v;
        let u = r.dot(g.e2).atan2(r.dot(g.e1)) / TAU * g.around + v * self.lean();
        self.rep(u, v)
    }

    /// Along the outline seen from above; tops and bottoms take the
    /// pattern flat.
    fn outline(&self, l: &Loop, q: Vec3, n: Vec3) -> f32 {
        let cap = self.cap_share(n.z);
        let mut h = 0.0;
        if cap < 1.0 {
            let v = q.z / self.size_v;
            let u = l.at(Vec2::new(q.x, q.y)) / l.length * l.around + v * self.lean();
            h += (1.0 - cap) * self.rep(u, v);
        }
        if cap > 0.0 {
            let s = if n.z < 0.0 { -1.0 } else { 1.0 };
            h += cap * self.tile(q.x * s, q.y);
        }
        h
    }
}

/// Fits a sphere to the painted surface, so a dome painted only on top
/// still finds its middle. Falls back on the middle of the paint.
fn fit_globe(points: &[(Vec3, f32)], size: f32, pole: Vec3) -> Globe {
    let total: f32 = points.iter().map(|(_, w)| w).sum::<f32>().max(1e-12);
    let mean = points.iter().fold(Vec3::ZERO, |acc, (p, w)| acc + *p * *w) / total;
    // Least squares for |d|² + a·d + b = 0, about the mean.
    let mut m = [[0.0f64; 4]; 4];
    let mut rhs = [0.0f64; 4];
    for (p, w) in points {
        let d = *p - mean;
        let row = [f64::from(d.x), f64::from(d.y), f64::from(d.z), 1.0];
        let z = f64::from(d.length_squared());
        let w = f64::from(*w);
        for i in 0..4 {
            for j in 0..4 {
                m[i][j] += w * row[i] * row[j];
            }
            rhs[i] -= w * row[i] * z;
        }
    }
    let fitted = solve4(m, rhs).and_then(|x| {
        let c = Vec3::new(
            (-x[0] / 2.0) as f32,
            (-x[1] / 2.0) as f32,
            (-x[2] / 2.0) as f32,
        );
        let r2 = (x[0] * x[0] + x[1] * x[1] + x[2] * x[2]) / 4.0 - x[3];
        let r = r2.max(0.0).sqrt() as f32;
        (r2 > 0.0 && c.is_finite() && c.length() < 1e4 && r > 1e-3 && r < 1e4)
            .then_some((mean + c, r))
    });
    let (center, radius) = fitted.unwrap_or_else(|| {
        let r = points
            .iter()
            .map(|(p, w)| (*p - mean).length() * w)
            .sum::<f32>()
            / total;
        (mean, r.max(1e-3))
    });
    let (e1, e2) = across(pole);
    Globe {
        center,
        pole,
        e1,
        e2,
        radius,
        around: (TAU * radius / size).round().max(1.0),
    }
}

/// Solves a 4 by 4 system by elimination, or `None` when it has no single
/// answer.
fn solve4(mut m: [[f64; 4]; 4], mut b: [f64; 4]) -> Option<[f64; 4]> {
    let scale = m
        .iter()
        .flatten()
        .fold(0.0f64, |a, v| a.max(v.abs()))
        .max(1e-300);
    for col in 0..4 {
        let pivot = (col..4).max_by(|&i, &j| m[i][col].abs().total_cmp(&m[j][col].abs()))?;
        if m[pivot][col].abs() < 1e-12 * scale {
            return None;
        }
        m.swap(col, pivot);
        b.swap(col, pivot);
        let (top, rest) = m.split_at_mut(col + 1);
        let lead = top[col];
        for (offset, line) in rest.iter_mut().enumerate() {
            let f = line[col] / lead[col];
            for (cell, &above) in line.iter_mut().zip(&lead).skip(col) {
                *cell -= f * above;
            }
            b[col + 1 + offset] -= f * b[col];
        }
    }
    let mut x = [0.0; 4];
    for row in (0..4).rev() {
        let mut sum = b[row];
        for k in row + 1..4 {
            sum -= m[row][k] * x[k];
        }
        x[row] = sum / m[row][row];
    }
    x.iter().all(|v| v.is_finite()).then_some(x)
}

/// The convex outline of the painted surface seen from above, from the
/// corners of the painted faces.
fn fit_loop(corners: &[Vec3], size: f32) -> Option<Loop> {
    let mut pts: Vec<Vec2> = corners.iter().map(|p| Vec2::new(p.x, p.y)).collect();
    pts.sort_by(|a, b| a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y)));
    pts.dedup_by(|a, b| (*a - *b).length_squared() < 1e-10);
    if pts.len() < 3 {
        return None;
    }
    // Monotone chain: the lower hull left to right, then the upper back.
    let turn = |o: Vec2, a: Vec2, b: Vec2| (a - o).perp_dot(b - o);
    let mut hull: Vec<Vec2> = Vec::with_capacity(pts.len());
    for pass in [&pts[..], &pts.iter().rev().copied().collect::<Vec<_>>()[..]] {
        let start = hull.len();
        for &p in pass {
            while hull.len() >= start + 2
                && turn(hull[hull.len() - 2], hull[hull.len() - 1], p) <= 0.0
            {
                hull.pop();
            }
            hull.push(p);
        }
        hull.pop();
    }
    if hull.len() < 3 {
        return None;
    }
    let mut run = Vec::with_capacity(hull.len());
    let mut length = 0.0;
    for (i, &a) in hull.iter().enumerate() {
        run.push(length);
        length += (hull[(i + 1) % hull.len()] - a).length();
    }
    (length > 1e-3).then(|| Loop {
        corners: hull,
        run,
        length,
        around: (length / size).round().max(1.0),
    })
}

/// Fits the wrap axis to the painted surface: a circle through the painted
/// points seen down the axis, so a partly painted handle still finds its middle.
/// Two directions at right angles to `axis` and to each other, turning the
/// right way round it. For +Z they are +X and +Y.
fn across(axis: Vec3) -> (Vec3, Vec3) {
    let e1 = if axis.x.abs() > 0.9 { Vec3::Y } else { Vec3::X };
    let e1 = (e1 - axis * e1.dot(axis)).normalize();
    (e1, axis.cross(e1))
}

fn fit_wrap(axis: Vec3, points: &[(Vec3, f32)], size: f32) -> Wrap {
    let (e1, e2) = across(axis);
    let total: f32 = points.iter().map(|(_, w)| w).sum::<f32>().max(1e-12);
    let mean = points.iter().fold(Vec3::ZERO, |acc, (p, w)| acc + *p * *w) / total;
    let flat: Vec<(f32, f32, f32)> = points
        .iter()
        .map(|(p, w)| ((*p - mean).dot(e1), (*p - mean).dot(e2), *w))
        .collect();
    // Least squares for x² + y² + Dx + Ey + F = 0.
    let mut m = [[0.0f64; 3]; 3];
    let mut rhs = [0.0f64; 3];
    for &(x, y, w) in &flat {
        let (x, y, w) = (f64::from(x), f64::from(y), f64::from(w));
        let row = [x, y, 1.0];
        let z = x * x + y * y;
        for i in 0..3 {
            for j in 0..3 {
                m[i][j] += w * row[i] * row[j];
            }
            rhs[i] -= w * row[i] * z;
        }
    }
    let det = |m: &[[f64; 3]; 3]| {
        m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
            - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
            + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
    };
    let d = det(&m);
    let mut center = Vec2::ZERO;
    let mut radius = 0.0;
    if d.abs() > 1e-12 {
        let solve = |k: usize| {
            let mut mk = m;
            for (i, row) in mk.iter_mut().enumerate() {
                row[k] = rhs[i];
            }
            det(&mk) / d
        };
        let (dd, ee, ff) = (solve(0), solve(1), solve(2));
        let c = Vec2::new((-dd / 2.0) as f32, (-ee / 2.0) as f32);
        let r2 = dd * dd / 4.0 + ee * ee / 4.0 - ff;
        if r2 > 0.0 && c.is_finite() && c.length() < 1e4 {
            center = c;
            radius = r2.sqrt() as f32;
        }
    }
    if !(radius.is_finite() && radius > 1e-4) {
        center = Vec2::ZERO;
        radius = flat.iter().map(|&(x, y, w)| x.hypot(y) * w).sum::<f32>() / total;
    }
    let around = (TAU * radius / size).round().max(1.0);
    Wrap {
        axis,
        e1,
        e2,
        center: mean + e1 * center.x + e2 * center.y,
        around,
    }
}

// ---------------------------------------------------------------------------
// Pressing the texture in.

/// A model with its texture pressed in.
#[derive(Clone, Debug)]
pub struct Textured {
    pub mesh: Mesh,
    /// For each face of `mesh`, whether it lies in the painted area.
    pub painted: Vec<bool>,
}

/// A triangle being split: its corners, the face it came from, and where
/// each corner sits on that face.
#[derive(Clone, Copy)]
struct Piece {
    v: [u32; 3],
    face: u32,
    bary: [[f32; 3]; 3],
}

/// The model with its painted parts textured, or `None` when nothing is
/// painted with texture. `scale` is the model's scale on the plate, so
/// sizes and depths are in printed millimetres.
pub fn apply(mesh: &Mesh, paint: &Paint, texture: &Texture, scale: Vec3) -> Option<Textured> {
    if !paint.fits(mesh) || !paint.has(TEXTURE) {
        return None;
    }
    let texture = texture.sanitized();
    // Work in printed millimetres, in the model's own frame. A mirror keeps
    // its sign here so normals still face out.
    let scale = Vec3::new(
        scale.x.abs().max(1e-4).copysign(scale.x),
        scale.y.abs().max(1e-4).copysign(scale.y),
        scale.z.abs().max(1e-4).copysign(scale.z),
    );
    let flips = scale.x * scale.y * scale.z < 0.0;
    // Faces with any texture on them are split down to the pattern's grain.
    // Faces facing straight up or down can be left plain, in the model's
    // own frame.
    let up_limit = |deg: f32| (deg > 0.0).then(|| deg.to_radians().cos() - 1e-6);
    let (top, bottom) = (
        up_limit(texture.plain_top_deg),
        up_limit(texture.plain_bottom_deg),
    );
    let plain = |n: Vec3| {
        let n = n.normalize_or_zero();
        top.is_some_and(|c| n.z >= c) || bottom.is_some_and(|c| -n.z >= c)
    };
    let facing = |a: Vec3, b: Vec3, c: Vec3| {
        let n = (b - a).cross(c - a);
        if flips { -n } else { n }
    };
    let mut textured = vec![false; mesh.indices.len() / 3];
    let mut painted_area = 0.0;
    let mut spots = Vec::new();
    let mut corners = Vec::new();
    paint.pieces(mesh, TEXTURE, |[a, b, c], face, _| {
        let (a, b, c) = (a * scale, b * scale, c * scale);
        if plain(facing(a, b, c)) {
            return;
        }
        textured[face as usize] = true;
        let area = (b - a).cross(c - a).length() * 0.5;
        painted_area += area;
        spots.push(((a + b + c) / 3.0, area));
        corners.extend([a, b, c]);
    });
    // Weld corners so neighbouring faces share their split points.
    let mut ids: HashMap<[i64; 3], u32> = HashMap::new();
    let mut points: Vec<Vec3> = Vec::new();
    let mut weld = |v: [f32; 3], points: &mut Vec<Vec3>| -> u32 {
        let key = v.map(|c| (c * 1.0e4).round() as i64);
        *ids.entry(key).or_insert_with(|| {
            points.push(Vec3::from_array(v) * scale);
            (points.len() - 1) as u32
        })
    };
    let mut whole = Vec::with_capacity(mesh.indices.len() / 3);
    for (face, t) in mesh.indices.chunks_exact(3).enumerate() {
        let v = [0, 1, 2].map(|k| weld(mesh.vertices[t[k] as usize], &mut points));
        if v[0] == v[1] || v[1] == v[2] || v[0] == v[2] {
            continue;
        }
        whole.push(Piece {
            v,
            face: face as u32,
            bary: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        });
    }
    // Unwrapped: each painted face's corners on the flat, worked out on
    // the faces as they are, before any is split.
    let flat_faces: Option<Vec<Option<[Vec2; 3]>>> =
        (texture.mapping == Mapping::Unwrap && texture.pattern.uses_mapping()).then(|| {
            let faces: Vec<[u32; 3]> = whole.iter().map(|p| p.v).collect();
            let on: Vec<bool> = whole.iter().map(|p| textured[p.face as usize]).collect();
            let flat = crate::unwrap::unwrap(&points, &faces, &on, Vec3::Z);
            let mut by_face = vec![None; mesh.indices.len() / 3];
            for (piece, uv) in whole.iter().zip(flat) {
                by_face[piece.face as usize] = uv;
            }
            by_face
        });
    let mut sampler = Sampler::new(texture);
    sampler.fit(&spots, &corners);
    // Even triangles about `target` across to start, then split finer
    // wherever the pattern bends between their corners: down to `least`,
    // until no flat triangle misses the pattern by more than about a
    // hundredth of a millimetre. Edges and creases get many small
    // triangles and flat parts few, so they come out crisp. A picture
    // starts at four of its pixels and splits down to one.
    // Nothing finer than the finest resin printer's pixel, or a picture's
    // own. Only edges and creases are split that far, so even a big model
    // rarely needs loosening; the even start takes at most a quarter of
    // the budget.
    let (even, pixel) = match texture.pattern {
        Pattern::Custom(_) | Pattern::Scan(_) => {
            let map = match texture.pattern {
                Pattern::Custom(id) => picture(id),
                Pattern::Scan(i) => scan_picture(i),
                _ => None,
            };
            let pixel = map.map_or(texture.size_mm / 64.0, |map| {
                texture.size_mm / map.width.max(map.height) as f32
            });
            (4.0 * pixel, pixel)
        }
        _ => (texture.size_mm / (2.0 * texture.pattern.detail()), 0.0),
    };
    let least = 0.02f32.max(pixel);
    let start = (painted_area / (0.433 * TRIANGLE_BUDGET / 4.0)).sqrt();
    let target = even.max(0.06).max(3.0 * least).max(start);
    let tol = (0.01 / texture.depth_mm.max(0.01)).clamp(0.005, 0.1);
    // Where a point lies on a face's flat, when the texture is unwrapped.
    let face_corners: Vec<[Vec3; 3]> = mesh
        .indices
        .chunks_exact(3)
        .map(|t| [0, 1, 2].map(|k| Vec3::from_array(mesh.vertices[t[k] as usize]) * scale))
        .collect();
    let height = |face: u32, p: Vec3| -> f32 {
        let [a, b, c] = face_corners[face as usize];
        if let Some(uv) = flat_faces.as_ref().and_then(|f| f[face as usize]) {
            let w = barycentric_of(a, b, c, p);
            return sampler.at_flat(uv[0] * w[0] + uv[1] * w[1] + uv[2] * w[2]);
        }
        sampler.at(p, facing(a, b, c).normalize_or_zero())
    };
    // Fuzzy skin moves each corner its own way: there is nothing to follow.
    let follows = texture.pattern.kind() != Kind::Points;
    // Big faces into pieces a few millimetres across first, to tile in
    // parallel.
    let whole = presplit(&mut points, whole, &textured, 3.0);
    let base = points.clone();
    let mut pieces = Vec::new();
    let mut finest = least;
    for attempt in 0..6 {
        let loose = 2f32.powi(attempt);
        let refine = Refine {
            height: &height,
            tol: tol * loose,
            least: least * loose.sqrt(),
        };
        finest = refine.least;
        points = base.clone();
        pieces = retile(
            &mut points,
            &whole,
            &textured,
            target,
            follows.then_some(&refine),
        );
        if (pieces.len() as f32) <= TRIANGLE_BUDGET {
            break;
        }
    }
    // A corner moves only when every piece around it is painted.
    let mut painted = vec![true; points.len()];
    let mut touched = vec![false; points.len()];
    let mut normals = vec![Vec3::ZERO; points.len()];
    let mut faces_on = Vec::with_capacity(pieces.len());
    for piece in &pieces {
        let middle =
            [0, 1, 2].map(|i| (piece.bary[0][i] + piece.bary[1][i] + piece.bary[2][i]) / 3.0);
        let [a, b, c] = piece.v.map(|i| points[i as usize]);
        let n = facing(a, b, c);
        let on = textured[piece.face as usize]
            && paint.state(piece.face, middle) & TEXTURE != 0
            && !plain(n);
        faces_on.push(on);
        for &i in &piece.v {
            painted[i as usize] &= on;
            touched[i as usize] = true;
            normals[i as usize] += n;
        }
    }
    // Unwrapped, each corner reads the pattern where it lies on the flat:
    // where it sits on its face, carried over to that face's flat corners.
    // A corner on a seam between charts takes the first chart's.
    let flat_points: Option<Vec<Option<Vec2>>> = flat_faces.as_ref().map(|by_face| {
        let mut at = vec![None; points.len()];
        for piece in &pieces {
            let Some(uv) = by_face[piece.face as usize] else {
                continue;
            };
            for (k, &v) in piece.v.iter().enumerate() {
                if at[v as usize].is_none() {
                    let b = piece.bary[k];
                    at[v as usize] = Some(uv[0] * b[0] + uv[1] * b[1] + uv[2] * b[2]);
                }
            }
        }
        at
    });
    let sign = if texture.sunken { -1.0 } else { 1.0 };
    // A pattern with a sheer step in it, such as scales or terraces, is
    // read over a spot a few of the finest triangles across at every
    // corner alike, so the step comes out as a clean bevel that narrow
    // rather than spikes along the triangles. Everywhere else the triangles
    // already follow the pattern to within the tolerance. A picture is
    // smooth between its pixels already, and fuzzy skin moves each corner
    // its own way.
    let spot = match texture.pattern {
        Pattern::Custom(_) | Pattern::Scan(_) => 1.2 * finest,
        _ if !follows => 0.0,
        _ => 1.5 * finest,
    };
    const AROUND: [(f32, f32); 6] = [
        (1.0, 0.0),
        (0.5, 0.866_025_4),
        (-0.5, 0.866_025_4),
        (-1.0, 0.0),
        (-0.5, -0.866_025_4),
        (0.5, -0.866_025_4),
    ];
    // Feather painted boundaries over 2 vertex rings so textured regions
    // taper smoothly into unpainted surfaces instead of forming jagged cliffs.
    let mut weight: Vec<f32> = (0..points.len())
        .map(|i| if painted[i] && touched[i] { 1.0 } else { 0.0 })
        .collect();
    if weight.iter().any(|&w| w == 0.0) && weight.iter().any(|&w| w > 0.0) {
        let mut sum = vec![0.0f32; points.len()];
        let mut cnt = vec![0u32; points.len()];
        for _ in 0..2 {
            sum.fill(0.0);
            cnt.fill(0);
            for piece in &pieces {
                let [a, b, c] = piece.v.map(|idx| idx as usize);
                let (wa, wb, wc) = (weight[a], weight[b], weight[c]);
                sum[a] += wb + wc;
                cnt[a] += 2;
                sum[b] += wa + wc;
                cnt[b] += 2;
                sum[c] += wa + wb;
                cnt[c] += 2;
            }
            for i in 0..points.len() {
                if painted[i] && touched[i] && cnt[i] > 0 {
                    let avg = sum[i] / cnt[i] as f32;
                    weight[i] = (weight[i] * 0.5 + avg * 0.5).clamp(0.0, 1.0);
                } else {
                    weight[i] = 0.0;
                }
            }
        }
    }
    let moved: Vec<Vec3> = points
        .par_iter()
        .enumerate()
        .map(|(i, q)| {
            let w = weight[i];
            if w <= 1e-4 {
                return *q / scale;
            }
            let Some(n) = normals[i].try_normalize() else {
                return *q / scale;
            };
            let h = match flat_points.as_ref().and_then(|at| at[i]) {
                Some(uv) if spot > 0.0 => {
                    let around: f32 = AROUND
                        .iter()
                        .map(|&(x, y)| sampler.at_flat(uv + Vec2::new(x, y) * spot))
                        .sum();
                    (sampler.at_flat(uv) + around) / 7.0
                }
                Some(uv) => sampler.at_flat(uv),
                None if spot > 0.0 => {
                    let (t1, t2) = n.any_orthonormal_pair();
                    let around: f32 = AROUND
                        .iter()
                        .map(|&(x, y)| sampler.at(*q + (t1 * x + t2 * y) * spot, n))
                        .sum();
                    (sampler.at(*q, n) + around) / 7.0
                }
                None => sampler.at(*q, n),
            };
            // Both ways, mid grey stays on the surface.
            let lift = if texture.both_ways { h - 0.5 } else { sign * h };
            (*q + n * (texture.depth_mm * lift * w)) / scale
        })
        .collect();
    let mut out = Mesh {
        vertices: moved.iter().map(|p| p.to_array()).collect(),
        indices: Vec::with_capacity(pieces.len() * 3),
    };
    for piece in &pieces {
        out.indices.extend(piece.v);
    }
    Some(Textured {
        mesh: out,
        painted: faces_on,
    })
}

/// Splits `piece` at the midpoints found on its edges, keeping its winding.
fn split(piece: &Piece, mids: &HashMap<(u32, u32), u32>, out: &mut Vec<Piece>) {
    let mid = |k: usize| {
        let (a, b) = (piece.v[k], piece.v[(k + 1) % 3]);
        mids.get(&(a.min(b), a.max(b))).copied()
    };
    let m = [mid(0), mid(1), mid(2)];
    let half = |k: usize| {
        let (p, q) = (piece.bary[k], piece.bary[(k + 1) % 3]);
        [0, 1, 2].map(|i| (p[i] + q[i]) * 0.5)
    };
    let corner = |k: usize| (piece.v[k], piece.bary[k]);
    let mut push = |a: (u32, [f32; 3]), b: (u32, [f32; 3]), c: (u32, [f32; 3])| {
        out.push(Piece {
            v: [a.0, b.0, c.0],
            face: piece.face,
            bary: [a.1, b.1, c.1],
        });
    };
    match m {
        [None, None, None] => out.push(*piece),
        [Some(m0), Some(m1), Some(m2)] => {
            let (h0, h1, h2) = ((m0, half(0)), (m1, half(1)), (m2, half(2)));
            push(corner(0), h0, h2);
            push(h0, corner(1), h1);
            push(h2, h1, corner(2));
            push(h0, h1, h2);
        }
        _ => {
            // Rotate so the split edges come first, then fan.
            let count = m.iter().filter(|x| x.is_some()).count();
            let start = if count == 1 {
                m.iter().position(Option::is_some).unwrap_or(0)
            } else {
                // Two split edges: start at the edge after the unsplit one.
                (m.iter().position(Option::is_none).unwrap_or(0) + 1) % 3
            };
            let (k0, k1, k2) = (start, (start + 1) % 3, (start + 2) % 3);
            let h0 = (m[k0].unwrap_or(0), half(k0));
            if count == 1 {
                // Edge k0 split: two triangles from its midpoint to the far corner.
                push(corner(k0), h0, corner(k2));
                push(h0, corner(k1), corner(k2));
            } else {
                // Edges k0 and k1 split, k2 whole.
                let h1 = (m[k1].unwrap_or(0), half(k1));
                push(h0, corner(k1), h1);
                push(corner(k0), h0, h1);
                push(corner(k0), h1, corner(k2));
            }
        }
    }
}

/// Splits textured faces at the middles of their edges until no edge is
/// longer than `most`, keeping every edge shared with the face across it.
/// A big face then tiles as many small ones, side by side on every core.
fn presplit(
    points: &mut Vec<Vec3>,
    pieces: Vec<Piece>,
    textured: &[bool],
    most: f32,
) -> Vec<Piece> {
    let mut pieces = pieces;
    // Only faces of a good shape: halving the long edges of a long thin
    // face would leave wedges thinner still near its ends.
    let fat = |piece: &Piece, points: &[Vec3]| {
        let [a, b, c] = piece.v.map(|i| points[i as usize]);
        let longest = (b - a).length().max((c - b).length()).max((a - c).length());
        let area2 = (b - a).cross(c - a).length();
        area2 > 0.25 * longest * longest
    };
    for _ in 0..24 {
        let mut mids: HashMap<(u32, u32), u32> = HashMap::new();
        for piece in &pieces {
            if !textured[piece.face as usize] || !fat(piece, points) {
                continue;
            }
            for k in 0..3 {
                let (a, b) = (piece.v[k], piece.v[(k + 1) % 3]);
                let key = (a.min(b), a.max(b));
                let long = (points[a as usize] - points[b as usize]).length() > most;
                if long && !mids.contains_key(&key) {
                    points.push((points[a as usize] + points[b as usize]) * 0.5);
                    mids.insert(key, (points.len() - 1) as u32);
                }
            }
        }
        if mids.is_empty() {
            break;
        }
        let mut next = Vec::with_capacity(pieces.len() * 2);
        for piece in &pieces {
            split(piece, &mids, &mut next);
        }
        pieces = next;
    }
    pieces
}

/// The most triangles a textured model is split into, roughly.
const TRIANGLE_BUDGET: f32 = 6.0e6;

/// Splits finer where the pattern bends: what it reads at a point on a
/// face, 0 to 1, how far a flat triangle may miss it, and the shortest
/// edge split again.
struct Refine<'a> {
    height: &'a (dyn Fn(u32, Vec3) -> f32 + Sync),
    tol: f32,
    least: f32,
}

/// Weights of `p` on the triangle `a b c`, after setting it onto its plane.
fn barycentric_of(a: Vec3, b: Vec3, c: Vec3, p: Vec3) -> [f32; 3] {
    let (v0, v1, v2) = (b - a, c - a, p - a);
    let (d00, d01, d11) = (v0.dot(v0), v0.dot(v1), v1.dot(v1));
    let (d20, d21) = (v2.dot(v0), v2.dot(v1));
    let denom = d00 * d11 - d01 * d01;
    if denom.abs() < 1e-20 {
        return [1.0, 0.0, 0.0];
    }
    let v = (d11 * d20 - d01 * d21) / denom;
    let w = (d00 * d21 - d01 * d20) / denom;
    [1.0 - v - w, v, w]
}

/// Points along an edge `len` millimetres long, from 0 to 1: `ts` to
/// start, halved again wherever the pattern bends there, down to `least`
/// millimetres apart. `h(t, off)` reads the pattern at `t`, `off`
/// millimetres to the side across the edge. A stretch is halved when the
/// pattern at its middle strays more than `tol` from the straight line
/// between its ends, along the edge or across it, so an edge is split as
/// finely as the faces either side of it will be.
fn refine_line(
    ts: Vec<f32>,
    len: f32,
    h: impl Fn(f32, f32) -> f32,
    tol: f32,
    least: f32,
) -> Vec<f32> {
    #[allow(clippy::too_many_arguments)]
    fn split(
        t0: f32,
        h0: f32,
        t1: f32,
        h1: f32,
        len: f32,
        h: &impl Fn(f32, f32) -> f32,
        tol: f32,
        least: f32,
        out: &mut Vec<f32>,
    ) {
        let span = (t1 - t0) * len;
        let m = (t0 + t1) * 0.5;
        // On an edge of a damaged file, longer than any model, the halves
        // never get short and the middle runs into an end.
        if span < 2.0 * least || !span.is_finite() || m <= t0 || m >= t1 {
            return;
        }
        let hm = h(m, 0.0);
        let along = (hm - (h0 + h1) * 0.5).abs();
        let half = span * 0.5;
        let across = (h(m, half) + h(m, -half) - 2.0 * hm).abs() * 0.5;
        if along.max(across) <= tol {
            return;
        }
        split(t0, h0, m, hm, len, h, tol, least, out);
        out.push(m);
        split(m, hm, t1, h1, len, h, tol, least, out);
    }
    // No edge of a model that prints is this long, and a damaged file's
    // would take all the memory.
    let least = least.max(len / 50_000.0);
    let heights: Vec<f32> = ts.iter().map(|&t| h(t, 0.0)).collect();
    let mut out = vec![ts[0]];
    for j in 1..ts.len() {
        split(
            ts[j - 1],
            heights[j - 1],
            ts[j],
            heights[j],
            len,
            &h,
            tol,
            least,
            &mut out,
        );
        out.push(ts[j]);
    }
    out
}

/// Splits the textured faces into triangles about `target` long on every
/// side, close to equilateral however long and thin a face was: points
/// spaced evenly along each edge, shared with the face across it, an even
/// lattice inside, joined by a Delaunay triangulation of the face. With
/// `refine`, edges and faces are split finer where the pattern bends. A
/// face left plain that borders a split edge is joined to the points on
/// it, so the model stays closed. New points are added to `points`.
fn retile(
    points: &mut Vec<Vec3>,
    pieces: &[Piece],
    textured: &[bool],
    target: f32,
    refine: Option<&Refine<'_>>,
) -> Vec<Piece> {
    // Points along every edge of a textured face, from its lower corner
    // to its higher one, worked out once for the two faces that share it.
    // Each with a face it lies on and the way across it in that face.
    let mut wanted: Vec<((u32, u32), u32, Vec3)> = Vec::new();
    let mut known: std::collections::HashSet<(u32, u32)> = std::collections::HashSet::new();
    for piece in pieces {
        if !textured[piece.face as usize] {
            continue;
        }
        let [p0, p1, p2] = piece.v.map(|i| points[i as usize]);
        let normal = (p1 - p0).cross(p2 - p0).normalize_or_zero();
        for k in 0..3 {
            let (a, b) = (piece.v[k], piece.v[(k + 1) % 3]);
            let key = (a.min(b), a.max(b));
            if known.insert(key) {
                let dir = (points[key.1 as usize] - points[key.0 as usize]).normalize_or_zero();
                wanted.push((key, piece.face, normal.cross(dir)));
            }
        }
    }
    let spans: Vec<Vec<f32>> = wanted
        .par_iter()
        .map(|&((a, b), face, across)| {
            let (pa, pb) = (points[a as usize], points[b as usize]);
            let len = (pb - pa).length();
            let n = (len / target).ceil().max(1.0) as usize;
            let ts: Vec<f32> = (0..=n).map(|j| j as f32 / n as f32).collect();
            match refine {
                Some(r) if len > 0.0 => refine_line(
                    ts,
                    len,
                    |t, off| (r.height)(face, pa.lerp(pb, t) + across * off),
                    r.tol,
                    r.least,
                ),
                _ => ts,
            }
        })
        .collect();
    let mut along: HashMap<(u32, u32), Vec<u32>> = HashMap::with_capacity(wanted.len());
    for (&(key, _, _), ts) in wanted.iter().zip(spans) {
        let (pa, pb) = (points[key.0 as usize], points[key.1 as usize]);
        let ids = ts[1..ts.len() - 1]
            .iter()
            .map(|&t| {
                points.push(pa.lerp(pb, t));
                (points.len() - 1) as u32
            })
            .collect();
        along.insert(key, ids);
    }
    let points_now: &[Vec3] = points;
    let tiled: Vec<Tiled> = pieces
        .par_iter()
        .map(|piece| {
            let edges = [0, 1, 2].map(|k| {
                let (a, b) = (piece.v[k], piece.v[(k + 1) % 3]);
                let on = along.get(&(a.min(b), a.max(b)));
                let mut ids: Vec<u32> = on.cloned().unwrap_or_default();
                if a > b {
                    ids.reverse();
                }
                ids
            });
            let inside = textured[piece.face as usize];
            if !inside && edges.iter().all(Vec::is_empty) {
                return Tiled::whole(*piece);
            }
            tile_face(
                piece,
                &edges,
                points_now,
                target,
                inside,
                refine.filter(|_| inside),
            )
        })
        .collect();
    let mut out = Vec::with_capacity(tiled.iter().map(|t| t.tris.len()).sum());
    for t in tiled {
        let first = points.len() as u32;
        points.extend(t.inner);
        for (refs, bary) in t.tris {
            let v = refs.map(|r| match r {
                Ref::Old(i) => i,
                Ref::New(i) => first + i,
            });
            out.push(Piece {
                v,
                face: t.face,
                bary,
            });
        }
    }
    out
}

/// A corner of a new triangle: a point the mesh had, or one of the face's
/// own new points inside it.
#[derive(Clone, Copy)]
enum Ref {
    Old(u32),
    New(u32),
}

/// One face split: its new points inside, and its triangles with where
/// each corner sits on the face.
struct Tiled {
    face: u32,
    inner: Vec<Vec3>,
    tris: Vec<([Ref; 3], [[f32; 3]; 3])>,
}

impl Tiled {
    fn whole(piece: Piece) -> Tiled {
        Tiled {
            face: piece.face,
            inner: Vec::new(),
            tris: vec![(piece.v.map(Ref::Old), piece.bary)],
        }
    }
}

/// A point of a face being triangulated, with its place in the face's list.
#[derive(Clone, Copy)]
struct Site {
    at: spade::Point2<f64>,
    id: usize,
}

impl spade::HasPosition for Site {
    type Scalar = f64;
    fn position(&self) -> spade::Point2<f64> {
        self.at
    }
}

/// The Delaunay triangulation of the points `at` for which `keep` holds,
/// made all at once. `None` when it cannot be made.
fn delaunay(
    at: &[[f64; 2]],
    keep: impl Fn(usize) -> bool,
) -> Option<spade::DelaunayTriangulation<Site>> {
    use spade::Triangulation;
    let sites: Vec<Site> = at
        .iter()
        .enumerate()
        .filter(|&(j, _)| keep(j))
        .map(|(id, q)| Site {
            at: spade::Point2::new(q[0], q[1]),
            id,
        })
        .collect();
    spade::DelaunayTriangulation::bulk_load(sites).ok()
}

/// Splits one face: the points on its edges, in order round it, and with
/// `inside` an even lattice `target` apart within it, split finer where
/// `refine` finds the pattern bending.
fn tile_face(
    piece: &Piece,
    edges: &[Vec<u32>; 3],
    points: &[Vec3],
    target: f32,
    inside: bool,
    refine: Option<&Refine<'_>>,
) -> Tiled {
    use spade::Triangulation;
    let corners = piece.v.map(|i| points[i as usize]);
    let [a, b, c] = corners.map(|p| p.as_dvec3());
    let normal = (b - a).cross(c - a);
    // Round the face: each corner, then the points on the edge after it,
    // with which of the face's edges each lies on.
    let mut ring: Vec<u32> = Vec::new();
    let mut on: Vec<u8> = Vec::new();
    for k in 0..3 {
        ring.push(piece.v[k]);
        on.push((1 << k) | (1 << ((k + 2) % 3)));
        ring.extend(&edges[k]);
        on.extend(std::iter::repeat_n(1 << k, edges[k].len()));
    }
    let bary_of = |w: [f64; 3]| -> [f32; 3] {
        [0, 1, 2].map(|i| {
            (w[0] * f64::from(piece.bary[0][i])
                + w[1] * f64::from(piece.bary[1][i])
                + w[2] * f64::from(piece.bary[2][i])) as f32
        })
    };
    if normal.length_squared() < 1e-18 {
        // A face with no area: a fan from its first corner keeps the
        // neighbours joined, and covers nothing.
        let tris = (1..ring.len().saturating_sub(1))
            .map(|j| {
                (
                    [Ref::Old(ring[0]), Ref::Old(ring[j]), Ref::Old(ring[j + 1])],
                    [piece.bary[0]; 3],
                )
            })
            .collect();
        return Tiled {
            face: piece.face,
            inner: Vec::new(),
            tris,
        };
    }
    // The face's own flat frame: x along its first edge.
    let e1 = (b - a).normalize();
    let e2 = normal.normalize().cross(e1);
    let flat = |p: glam::DVec3| [(p - a).dot(e1), (p - a).dot(e2)];
    let lift = |q: [f64; 2]| a + e1 * q[0] + e2 * q[1];
    let [fa, fb, fc] = [a, b, c].map(flat);
    let area2 = (fb[0] - fa[0]) * (fc[1] - fa[1]) - (fb[1] - fa[1]) * (fc[0] - fa[0]);
    let weights = |q: [f64; 2]| -> [f64; 3] {
        let w1 = ((q[0] - fa[0]) * (fc[1] - fa[1]) - (q[1] - fa[1]) * (fc[0] - fa[0])) / area2;
        let w2 = ((fb[0] - fa[0]) * (q[1] - fa[1]) - (fb[1] - fa[1]) * (q[0] - fa[0])) / area2;
        [1.0 - w1 - w2, w1, w2]
    };
    let mut refs: Vec<Ref> = ring.iter().map(|&i| Ref::Old(i)).collect();
    let mut at: Vec<[f64; 2]> = ring
        .iter()
        .map(|&i| flat(points[i as usize].as_dvec3()))
        .collect();
    let mut inner = Vec::new();
    // Distance from each edge's line, inward.
    let sides = [(fa, fb), (fb, fc), (fc, fa)];
    let lengths = sides.map(|(p, q)| (q[0] - p[0]).hypot(q[1] - p[1]));
    let clear = |q: [f64; 2]| -> f64 {
        sides
            .iter()
            .zip(lengths)
            .map(|(&(p, r), len)| {
                ((r[0] - p[0]) * (q[1] - p[1]) - (r[1] - p[1]) * (q[0] - p[0])) / len
            })
            .fold(f64::MAX, f64::min)
    };
    let step = f64::from(target);
    if inside {
        let (lo, hi) = [fa, fb, fc]
            .iter()
            .fold(([f64::MAX; 2], [f64::MIN; 2]), |(lo, hi), q| {
                (
                    [lo[0].min(q[0]), lo[1].min(q[1])],
                    [hi[0].max(q[0]), hi[1].max(q[1])],
                )
            });
        let row = step * 0.866_025_4;
        let rows = ((hi[1] - lo[1]) / row).ceil() as i64;
        for r in 0..=rows {
            let y = lo[1] + r as f64 * row;
            let shift = if r % 2 == 0 { 0.0 } else { step * 0.5 };
            let cols = ((hi[0] - lo[0]) / step).ceil() as i64 + 1;
            for k in 0..=cols {
                let q = [lo[0] + shift + k as f64 * step, y];
                if clear(q) >= step * 0.55 {
                    refs.push(Ref::New(inner.len() as u32));
                    inner.push(lift(q).as_vec3());
                    at.push(q);
                    on.push(0);
                }
            }
        }
    }
    // Points along an edge are rounded off it by a hair. Where one falls
    // inside the line of its neighbours, the triangulation fills the sliver
    // of a pocket there: three points of the outline taken against its
    // direction. It lies outside the face, and may run its whole length.
    let n = ring.len();
    let pocket = |i: usize, j: usize, k: usize| {
        i < n && j < n && k < n && (j + n - i) % n + (k + n - j) % n + (i + n - k) % n != n
    };
    // Finer where the pattern bends: each triangle is split in four while
    // the pattern at the middle of an edge, or of the triangle, strays from
    // the flat triangle. Points on the face's edges were placed with the
    // edge and are only followed here; points hard by an edge are left out
    // so no sliver forms along it. The points found are triangulated all
    // at once at the end, which is far quicker than adding them one by one
    // to a long, narrow face.
    if let Some(r) = refine {
        let face = piece.face;
        let height = |q: [f64; 2]| (r.height)(face, lift(q).as_vec3());
        let mut h: Vec<f32> = at.iter().map(|&q| height(q)).collect();
        let least = f64::from(r.least);
        let mut stack: Vec<[usize; 3]> = delaunay(&at, |_| true)
            .map(|dt| {
                dt.inner_faces()
                    .map(|f| f.vertices().map(|v| v.data().id))
                    .filter(|&[i, j, k]| !pocket(i, j, k))
                    .collect()
            })
            .unwrap_or_default();
        let mut middles: HashMap<(i64, i64), usize> = HashMap::new();
        let key = |q: [f64; 2]| ((q[0] * 1e6).round() as i64, (q[1] * 1e6).round() as i64);
        let dist = |p: [f64; 2], q: [f64; 2]| (p[0] - q[0]).hypot(p[1] - q[1]);
        while let Some([i, j, k]) = stack.pop() {
            let longest = dist(at[i], at[j])
                .max(dist(at[j], at[k]))
                .max(dist(at[k], at[i]));
            if longest < 2.0 * least {
                continue;
            }
            let mut worst = 0.0f32;
            let mut mids = [0usize; 3];
            for (slot, (p, q)) in [(i, j), (j, k), (k, i)].into_iter().enumerate() {
                let m = [(at[p][0] + at[q][0]) * 0.5, (at[p][1] + at[q][1]) * 0.5];
                let n = *middles.entry(key(m)).or_insert_with(|| {
                    at.push(m);
                    h.push(height(m));
                    on.push(on[p] & on[q]);
                    // Not a point of the face yet: only once it is kept.
                    refs.push(Ref::Old(u32::MAX));
                    at.len() - 1
                });
                worst = worst.max((h[n] - (h[p] + h[q]) * 0.5).abs());
                mids[slot] = n;
            }
            // The middle of the triangle too, when its edges are close.
            if worst <= r.tol {
                let centre = [
                    (at[i][0] + at[j][0] + at[k][0]) / 3.0,
                    (at[i][1] + at[j][1] + at[k][1]) / 3.0,
                ];
                if (height(centre) - (h[i] + h[j] + h[k]) / 3.0).abs() <= r.tol {
                    continue;
                }
            }
            for &n in &mids {
                // Keep a middle inside the face, clear of its edges.
                if on[n] == 0
                    && matches!(refs[n], Ref::Old(u32::MAX))
                    && clear(at[n]) > 0.3 * longest
                {
                    refs[n] = Ref::New(inner.len() as u32);
                    inner.push(lift(at[n]).as_vec3());
                }
            }
            let [mij, mjk, mki] = mids;
            stack.extend([[i, mij, mki], [mij, j, mjk], [mki, mjk, k], [mij, mjk, mki]]);
        }
    }
    // Every point of the face, the middles left out excepted.
    let kept = |j: usize| !matches!(refs[j], Ref::Old(u32::MAX));
    let Some(dt) = delaunay(&at, kept) else {
        return Tiled::whole(*piece);
    };
    let mut faces: Vec<[usize; 3]> = dt
        .inner_faces()
        .map(|f| f.vertices().map(|v| v.data().id))
        .filter(|&[i, j, k]| !pocket(i, j, k))
        .collect();
    if let Some(r) = refine {
        let face = piece.face;
        follow_the_pattern(&mut faces, &at, |q| (r.height)(face, lift(q).as_vec3()));
    }
    let tris = faces
        .into_iter()
        .map(|[i, j, k]| {
            let bary = [i, j, k].map(|n| bary_of(weights(at[n])));
            ([refs[i], refs[j], refs[k]], bary)
        })
        .collect();
    Tiled {
        face: piece.face,
        inner,
        tris,
    }
}

/// Turns the shared edge of two triangles the other way wherever the
/// pattern runs along the other diagonal: a step or a crease that crosses
/// the triangles at an angle then comes out as a straight wall or ridge
/// instead of a saw tooth, since both triangles sit on one side of it.
/// Each diagonal is judged by how far the pattern at its middle strays
/// from the mean of its ends; the edge turns only when that is clearly
/// better, and only where the two triangles make a convex shape. Corners
/// stay where they are, so only which ones are joined changes. `faces`
/// wind one way in the flat `at`.
fn follow_the_pattern(faces: &mut [[usize; 3]], at: &[[f64; 2]], height: impl Fn([f64; 2]) -> f32) {
    // Not worth turning for less than this much of the pattern's height.
    const MARGIN: f32 = 0.02;
    let mut h: HashMap<usize, f32> = HashMap::new();
    let height_at =
        |j: usize, h: &mut HashMap<usize, f32>| *h.entry(j).or_insert_with(|| height(at[j]));
    let mid = |a: usize, b: usize| [(at[a][0] + at[b][0]) * 0.5, (at[a][1] + at[b][1]) * 0.5];
    let cross = |o: [f64; 2], a: [f64; 2], b: [f64; 2]| {
        (a[0] - o[0]) * (b[1] - o[1]) - (a[1] - o[1]) * (b[0] - o[0])
    };
    for _ in 0..3 {
        // Each edge with the triangle on either side of it.
        let mut sides: HashMap<(usize, usize), [(usize, usize); 2]> = HashMap::new();
        for (t, f) in faces.iter().enumerate() {
            for k in 0..3 {
                let (a, b) = (f[k], f[(k + 1) % 3]);
                let slot = sides
                    .entry((a.min(b), a.max(b)))
                    .or_insert([(usize::MAX, 0); 2]);
                let side = if slot[0].0 == usize::MAX { 0 } else { 1 };
                slot[side] = (t, k);
            }
        }
        let mut busy = vec![false; faces.len()];
        let mut turned = 0;
        for ((a, b), [(t1, k1), (t2, k2)]) in sides {
            if t1 == usize::MAX || t2 == usize::MAX || busy[t1] || busy[t2] {
                continue;
            }
            // The corners across the edge from it, in each triangle.
            let c = faces[t1][(k1 + 2) % 3];
            let d = faces[t2][(k2 + 2) % 3];
            let [ha, hb, hc, hd] = [a, b, c, d].map(|j| height_at(j, &mut h));
            let (lo, hi) = [ha, hb, hc, hd]
                .iter()
                .fold((f32::MAX, f32::MIN), |(l, u), &v| (l.min(v), u.max(v)));
            if hi - lo < 1e-4 {
                continue;
            }
            let now = (height(mid(a, b)) - (ha + hb) * 0.5).abs();
            let other = (height(mid(c, d)) - (hc + hd) * 0.5).abs();
            if other + MARGIN >= now {
                continue;
            }
            // Only a convex shape can be split the other way: a and b on
            // either side of the line from c to d. And not into a sliver.
            let (sa, sb) = (cross(at[c], at[d], at[a]), cross(at[c], at[d], at[b]));
            if sa * sb >= 0.0 {
                continue;
            }
            let span = |p: usize, q: usize| {
                let (dx, dy) = (at[p][0] - at[q][0], at[p][1] - at[q][1]);
                dx * dx + dy * dy
            };
            let shape = |area2: f64, p: usize, q: usize, r: usize| {
                area2.abs() / span(p, q).max(span(q, r)).max(span(r, p)).max(1e-30)
            };
            if shape(sa, c, d, a) < 0.12 || shape(sb, c, d, b) < 0.12 {
                continue;
            }
            // The two new triangles, wound as the old ones: c d a and d c b,
            // in whichever order keeps them turning the same way.
            let ccw = cross(at[faces[t1][0]], at[faces[t1][1]], at[faces[t1][2]]) > 0.0;
            let mut first = [c, d, a];
            let mut second = [d, c, b];
            if (cross(at[first[0]], at[first[1]], at[first[2]]) > 0.0) != ccw {
                first.swap(0, 1);
            }
            if (cross(at[second[0]], at[second[1]], at[second[2]]) > 0.0) != ccw {
                second.swap(0, 1);
            }
            faces[t1] = first;
            faces[t2] = second;
            busy[t1] = true;
            busy[t2] = true;
            turned += 1;
        }
        if turned == 0 {
            break;
        }
    }
}

// ---------------------------------------------------------------------------
// Previews.

/// A shaded square picture of the texture, `px` pixels across and about two
/// repeats wide, as RGBA. `dark` picks colours for a dark background.
pub fn swatch(texture: &Texture, px: usize, dark: bool) -> Vec<u8> {
    let px = px.max(4);
    let (heights, step) = swatch_heights(texture, px);
    let n = px + 2;
    swatch_shade(&heights, n, px, step, dark)
}

/// Heights for a swatch, with a pixel's border round it for the shading,
/// and the size of a pixel in repeats.
fn swatch_heights(texture: &Texture, px: usize) -> (Vec<f32>, f32) {
    let t = texture.sanitized();
    let sampler = Sampler::new(t);
    let span = match t.pattern {
        Pattern::Custom(_) | Pattern::Scan(_) => 1.0,
        Pattern::Fuzzy => 5.0,
        Pattern::Leather => 6.0,
        Pattern::Stone | Pattern::Hammered | Pattern::Crackle | Pattern::Voronoi => 4.0,
        Pattern::WoodGrain
        | Pattern::Bark
        | Pattern::Sand
        | Pattern::Perlin
        | Pattern::Billow
        | Pattern::Ridged => 3.0,
        _ => 2.0,
    };
    let step = span / px as f32;
    let n = px + 2;
    let mut heights = vec![0.0f32; n * n];
    heights
        .par_chunks_mut(n)
        .enumerate()
        .for_each(|(row, out)| {
            let v = (px as f32 - row as f32 + 0.5) * step;
            for (col, h) in out.iter_mut().enumerate() {
                let u = (col as f32 - 0.5) * step;
                let raw = match t.pattern.kind() {
                    Kind::Flat | Kind::Picture => sampler.tile(u * t.size_mm, v * t.size_mm),
                    // Seen from the front, so wood and bark show their grain.
                    Kind::Solid => sampler.solid(Vec3::new(u, 0.43, v)),
                    Kind::Points => {
                        // Random corners of even triangles joined by flat facets.
                        let p = Vec2::new(u, v) * 4.0;
                        let (a, b) = (p.x - p.y / SQRT_3, p.y * 2.0 / SQRT_3);
                        let (i, j) = (a.floor(), b.floor());
                        let (fa, fb) = (a - i, b - j);
                        let at =
                            |di: f32, dj: f32| unit(hash3((i + di) as i32, (j + dj) as i32, 7));
                        if fa + fb < 1.0 {
                            at(0.0, 0.0)
                                + (at(1.0, 0.0) - at(0.0, 0.0)) * fa
                                + (at(0.0, 1.0) - at(0.0, 0.0)) * fb
                        } else {
                            at(1.0, 1.0)
                                + (at(0.0, 1.0) - at(1.0, 1.0)) * (1.0 - fa)
                                + (at(1.0, 0.0) - at(1.0, 1.0)) * (1.0 - fb)
                        }
                    }
                };
                let raw = if t.invert { 1.0 - raw } else { raw };
                *h = if t.sunken { 1.0 - raw } else { raw };
            }
        });
    (heights, step)
}

fn swatch_shade(heights: &[f32], n: usize, px: usize, step: f32, dark: bool) -> Vec<u8> {
    // Relief about a fifth of a repeat tall, lit from the upper left.
    let relief = 0.2 / step;
    let light = Vec3::new(-0.5, 0.55, 0.67).normalize();
    let half = (light + Vec3::Z).normalize();
    let (base, ambient) = if dark {
        (Vec3::new(0.86, 0.72, 0.52), 0.2)
    } else {
        (Vec3::new(0.78, 0.62, 0.42), 0.28)
    };
    let mut rgba = vec![0u8; px * px * 4];
    for row in 0..px {
        for col in 0..px {
            let at = |r: usize, c: usize| heights[r * n + c];
            let (r, c) = (row + 1, col + 1);
            let dx = (at(r, c + 1) - at(r, c - 1)) * 0.5 * relief;
            let dy = (at(r - 1, c) - at(r + 1, c)) * 0.5 * relief;
            let normal = Vec3::new(-dx, -dy, 1.0).normalize();
            let diffuse = normal.dot(light).max(0.0);
            let shine = normal.dot(half).max(0.0).powf(30.0) * 0.25;
            let colour = base * (ambient + (1.0 - ambient) * diffuse) + Vec3::splat(shine);
            let o = (row * px + col) * 4;
            for k in 0..3 {
                rgba[o + k] = (colour[k].clamp(0.0, 1.0) * 255.0).round() as u8;
            }
            rgba[o + 3] = 255;
        }
    }
    rgba
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::box_mesh;
    use crate::paint::{Paint, SUPPORTS};

    fn top_painted(size: f32) -> (Mesh, Paint) {
        let mesh = box_mesh([0.0; 3], [size, size, size]);
        let mut paint = Paint::new(&mesh);
        let top: Vec<u32> = (0..12u32)
            .filter(|&f| {
                let t = &mesh.indices[f as usize * 3..f as usize * 3 + 3];
                t.iter()
                    .all(|&i| mesh.vertices[i as usize][2] > size - 0.01)
            })
            .collect();
        paint.fill(&mesh, &top, TEXTURE, TEXTURE);
        (mesh, paint)
    }

    /// A closed cylinder round Z with `n` sides.
    fn cylinder(radius: f32, height: f32, n: usize) -> Mesh {
        let mut mesh = Mesh::empty();
        for i in 0..n {
            let a = i as f32 / n as f32 * TAU;
            let (s, c) = a.sin_cos();
            mesh.vertices.push([radius * c, radius * s, 0.0]);
            mesh.vertices.push([radius * c, radius * s, height]);
        }
        let bottom = mesh.vertices.len() as u32;
        mesh.vertices.push([0.0, 0.0, 0.0]);
        mesh.vertices.push([0.0, 0.0, height]);
        for i in 0..n as u32 {
            let j = (i + 1) % n as u32;
            let (a0, a1, b0, b1) = (2 * i, 2 * i + 1, 2 * j, 2 * j + 1);
            mesh.indices.extend([a0, b0, b1, a0, b1, a1]);
            mesh.indices.extend([bottom, b0, a0]);
            mesh.indices.extend([bottom + 1, a1, b1]);
        }
        mesh
    }

    #[test]
    fn every_pattern_has_a_name_a_shelf_and_a_note() {
        let mut names = std::collections::HashSet::new();
        for p in Pattern::BUILT_IN {
            assert!(names.insert(p.label()), "{p:?} shares a name");
            assert!(!p.about().is_empty());
            assert_ne!(p.category(), Category::Mine);
            assert!(Category::ALL.contains(&p.category()));
        }
        for p in Pattern::scans() {
            assert!(names.insert(p.label()), "{p:?} shares a name");
            assert!(!p.about().is_empty());
            assert_ne!(p.category(), Category::Mine);
        }
        let shelved: usize = Category::ALL
            .iter()
            .filter(|&&c| c != Category::Mine)
            .map(|c| c.patterns().len())
            .sum();
        assert_eq!(shelved, Pattern::BUILT_IN.len() + SCANS.len());
    }

    #[test]
    fn every_scan_reads_repeats_and_spans_its_heights() {
        for p in Pattern::scans() {
            let Pattern::Scan(i) = p else { unreachable!() };
            let map = scan_picture(i).unwrap_or_else(|| panic!("{p:?} does not read"));
            assert_eq!((map.width, map.height), (512, 512), "{p:?}");
            let (mut lo, mut hi) = (f32::MAX, f32::MIN);
            for y in 0..map.height {
                for x in 0..map.width {
                    let h = map.at(x, y);
                    lo = lo.min(h);
                    hi = hi.max(h);
                }
            }
            assert!(hi - lo > 0.9, "{p:?} only spans {lo}..{hi}");
            // A whole repeat lands on the same height, so it meets itself.
            for k in 0..200 {
                let (u, v) = (
                    (k as f32 * 0.618_034).fract(),
                    (k as f32 * 0.754_877_7).fract(),
                );
                let (a, b) = (map.sample(u, v), map.sample(u + 1.0, v - 1.0));
                assert!((a - b).abs() < 1e-3, "{p:?} at ({u}, {v})");
            }
        }
    }

    #[test]
    fn flat_patterns_stay_in_range_vary_and_repeat_round_a_can() {
        for p in Pattern::BUILT_IN {
            if p.kind() != Kind::Flat {
                continue;
            }
            let (mut lo, mut hi) = (f32::MAX, f32::MIN);
            for i in 0..4000 {
                let u = (i as f32 * 0.6180339).fract() * 3.0 - 1.0;
                let v = (i as f32 * 0.7548776).fract() * 3.0 - 1.0;
                let h = flat(p, u, v);
                assert!((0.0..=1.0).contains(&h), "{p:?} at ({u}, {v}) is {h}");
                lo = lo.min(h);
                hi = hi.max(h);
                // A whole repeat along u lands on the same height, so a
                // wrapped pattern meets itself.
                let again = flat(p, u + 1.0, v);
                assert!(
                    (h - again).abs() < 2e-3,
                    "{p:?} does not repeat in u at ({u}, {v}): {h} vs {again}"
                );
            }
            assert!(hi - lo > 0.6, "{p:?} only spans {lo}..{hi}");
        }
    }

    #[test]
    fn solid_patterns_stay_in_range_and_vary() {
        for p in Pattern::BUILT_IN {
            if p.kind() != Kind::Solid {
                continue;
            }
            let sampler = Sampler::new(Texture {
                pattern: p,
                ..Texture::default()
            });
            let (mut lo, mut hi, mut sum) = (f32::MAX, f32::MIN, 0.0);
            let count = 6000;
            for i in 0..count {
                let q = Vec3::new(
                    (i as f32 * 0.6180339).fract() * 9.0,
                    (i as f32 * 0.7548776).fract() * 9.0,
                    (i as f32 * 0.5698403).fract() * 9.0,
                );
                let h = sampler.solid(q);
                assert!((0.0..=1.0).contains(&h), "{p:?} gave {h}");
                lo = lo.min(h);
                hi = hi.max(h);
                sum += h;
            }
            let mean = sum / count as f32;
            assert!(hi - lo > 0.6, "{p:?} only spans {lo}..{hi}");
            assert!(
                (0.05..0.97).contains(&mean),
                "{p:?} sits at {mean} on average"
            );
        }
    }

    #[test]
    fn noise_layers_keep_their_spread() {
        // The constants scaling each layer match the noise they scale.
        let count = 40_000;
        let (mut s, mut s2, mut a, mut a2, mut r, mut r2) =
            (0.0f64, 0.0f64, 0.0f64, 0.0f64, 0.0f64, 0.0f64);
        for i in 0..count {
            let q = Vec3::new(
                (i as f32 * 0.6180339).fract() * 40.0,
                (i as f32 * 0.7548776).fract() * 40.0,
                (i as f32 * 0.5698403).fract() * 40.0,
            );
            let n = f64::from(perlin(q));
            s += n;
            s2 += n * n;
            a += n.abs();
            a2 += n * n;
            let ridge = (1.0 - n.abs() / (2.5 * f64::from(PERLIN_SD)))
                .max(0.0)
                .powi(2);
            r += ridge;
            r2 += ridge * ridge;
        }
        let c = f64::from(count);
        let sd = (s2 / c - (s / c).powi(2)).sqrt();
        let fold_mean = a / c;
        let fold_sd = (a2 / c - fold_mean * fold_mean).sqrt();
        let ridge_mean = r / c;
        let ridge_sd = (r2 / c - ridge_mean * ridge_mean).sqrt();
        let near = |got: f64, want: f32| (got - f64::from(want)).abs() < f64::from(want) * 0.15;
        assert!(near(sd, PERLIN_SD), "perlin spread {sd}");
        assert!(near(fold_mean, FOLD_MEAN), "fold mean {fold_mean}");
        assert!(near(fold_sd, FOLD_SD), "fold spread {fold_sd}");
        assert!(near(ridge_mean, RIDGE_MEAN), "ridge mean {ridge_mean}");
        assert!(near(ridge_sd, RIDGE_SD), "ridge spread {ridge_sd}");
    }

    #[test]
    fn a_picture_shown_once_leaves_the_rest_plain_and_sits_in_the_middle() {
        // A 20 mm square face, painted, with a picture 8 mm wide shown once:
        // a bright square in the middle of the picture stands out there.
        let mesh = box_mesh([0.0; 3], [20.0, 20.0, 2.0]);
        let mut paint = Paint::new(&mesh);
        let top: Vec<u32> = (0..mesh.indices.len() as u32 / 3)
            .filter(|&f| {
                let t = &mesh.indices[f as usize * 3..f as usize * 3 + 3];
                t.iter().all(|&i| mesh.vertices[i as usize][2] > 1.99)
            })
            .collect();
        paint.fill(&mesh, &top, TEXTURE, TEXTURE);
        let heights: Vec<f32> = (0..64 * 64)
            .map(|i| {
                let (x, y) = (i % 64, i / 64);
                if (24..40).contains(&x) && (24..40).contains(&y) {
                    1.0
                } else {
                    0.3
                }
            })
            .collect();
        let id = add_picture(Heightmap::from_heights("middle", 64, 64, &heights).unwrap());
        let texture = Texture {
            pattern: Pattern::Custom(id),
            size_mm: 8.0,
            depth_mm: 1.0,
            mapping: Mapping::FlatZ,
            once: true,
            ..Texture::default()
        };
        let out = apply(&mesh, &paint, &texture, Vec3::ONE).unwrap().mesh;
        assert!(out.health().closed());
        let top_at = |x: f32, y: f32| {
            out.vertices
                .iter()
                .filter(|v| (v[0] - x).abs() < 0.3 && (v[1] - y).abs() < 0.3 && v[2] > 1.5)
                .map(|v| v[2])
                .fold(f32::MIN, f32::max)
        };
        // The picture's bright middle at the middle of the face.
        assert!(
            (top_at(10.0, 10.0) - 3.0).abs() < 0.05,
            "{}",
            top_at(10.0, 10.0)
        );
        // Its darker edge inside the picture, and plain outside it.
        assert!(
            (top_at(7.0, 7.0) - 2.0).abs() < 0.05,
            "{}",
            top_at(7.0, 7.0)
        );
        assert!(
            (top_at(2.0, 2.0) - 2.0).abs() < 1e-3,
            "{}",
            top_at(2.0, 2.0)
        );
        assert!((top_at(18.0, 3.0) - 2.0).abs() < 1e-3);
        forget_picture(id);
    }

    #[test]
    fn a_spiral_leans_the_way_its_angle_does() {
        for deg in [
            -170.0f32, -135.0, -90.0, -45.0, 0.0, 30.0, 90.0, 135.0, 180.0,
        ] {
            let texture = Texture {
                angle_deg: deg,
                ..Texture::default()
            };
            let tangent = deg.to_radians().tan();
            let want = if deg.abs() == 90.0 {
                5.0f32.copysign(deg)
            } else {
                tangent
            };
            let lean = Sampler::new(texture).lean();
            assert!((lean - want).abs() < 1e-3, "{deg}°: {lean}, not {want}");
        }
    }

    #[test]
    fn long_thin_faces_split_into_even_triangles_that_join_up() {
        // A can of 96 long thin sides: every edge shared by two triangles,
        // and the triangles near even, not slivers down each side.
        let mesh = cylinder(10.0, 30.0, 96);
        let mut paint = Paint::new(&mesh);
        let all: Vec<u32> = (0..mesh.indices.len() as u32 / 3).collect();
        paint.fill(&mesh, &all, TEXTURE, TEXTURE);
        let texture = Texture {
            depth_mm: 0.0,
            ..Texture::default()
        };
        let out = apply(&mesh, &paint, &texture, Vec3::ONE).unwrap().mesh;
        let health = out.health();
        assert!(health.closed() && health.flipped == 0, "{health:?}");
        let mut worst = 0usize;
        for t in out.indices.chunks_exact(3) {
            let [a, b, c] = [0, 1, 2].map(|k| Vec3::from_array(out.vertices[t[k] as usize]));
            let longest = (b - a).length().max((c - b).length()).max((a - c).length());
            let area = (b - a).cross(c - a).length() * 0.5;
            // An equilateral triangle has area 0.43 times its side squared.
            if area < 0.05 * longest * longest {
                worst += 1;
            }
        }
        let share = worst as f32 / (out.indices.len() / 3) as f32;
        assert!(share < 0.02, "{share} of the triangles are slivers");
    }

    #[test]
    fn a_textured_top_stays_closed_and_only_the_top_moves() {
        for pattern in Pattern::BUILT_IN
            .into_iter()
            .chain(Pattern::scans().take(2))
        {
            for sunken in [false, true] {
                let (mesh, paint) = top_painted(20.0);
                let texture = Texture {
                    pattern,
                    depth_mm: 0.5,
                    size_mm: 2.0,
                    sunken,
                    ..Texture::default()
                };
                let out = apply(&mesh, &paint, &texture, Vec3::ONE).unwrap().mesh;
                let health = out.health();
                assert!(health.closed(), "{pattern:?} {sunken}: {health:?}");
                assert_eq!(health.flipped, 0);
                let (min, max) = out.bounds().unwrap();
                if sunken {
                    assert!((max[2] - 20.0).abs() < 1e-4 && min[2] > -1e-4);
                    // Something cut below the top somewhere.
                    assert!(out.vertices.iter().any(|v| v[2] < 19.8), "{pattern:?}");
                } else {
                    assert!(
                        max[2] > 20.2 && max[2] <= 20.5 + 1e-4,
                        "{pattern:?} top {}",
                        max[2]
                    );
                }
                // The sides and bottom did not move.
                for v in &out.vertices {
                    assert!(
                        v[0] >= -1e-4
                            && v[0] <= 20.0 + 1e-4
                            && v[1] >= -1e-4
                            && v[1] <= 20.0 + 1e-4
                    );
                }
            }
        }
    }

    #[test]
    fn a_painted_dab_textures_only_inside_it() {
        let mesh = box_mesh([0.0; 3], [40.0, 40.0, 10.0]);
        let mut paint = Paint::new(&mesh);
        paint.brush(&mesh, Vec3::new(20.0, 20.0, 10.0), 6.0, TEXTURE, TEXTURE);
        let texture = Texture {
            pattern: Pattern::Bumps,
            depth_mm: 0.6,
            size_mm: 1.5,
            ..Texture::default()
        };
        let out = apply(&mesh, &paint, &texture, Vec3::ONE).unwrap().mesh;
        assert!(out.health().closed());
        for v in &out.vertices {
            if v[2] > 10.01 {
                let r = (v[0] - 20.0).hypot(v[1] - 20.0);
                assert!(r < 6.5, "raised point {r} mm out");
            }
        }
        assert!(out.vertices.iter().any(|v| v[2] > 10.4));
    }

    #[test]
    fn support_paint_alone_textures_nothing() {
        let mesh = box_mesh([0.0; 3], [10.0; 3]);
        let mut paint = Paint::new(&mesh);
        paint.brush(
            &mesh,
            Vec3::new(5.0, 5.0, 10.0),
            3.0,
            SUPPORTS,
            crate::paint::BLOCK,
        );
        assert!(apply(&mesh, &paint, &Texture::default(), Vec3::ONE).is_none());
    }

    #[test]
    fn a_scaled_model_keeps_the_printed_size_of_the_pattern() {
        let (mesh, paint) = top_painted(10.0);
        let texture = Texture {
            pattern: Pattern::Ribs,
            depth_mm: 0.5,
            size_mm: 2.0,
            ..Texture::default()
        };
        // Twice the size on the plate: in model units the ribs are half as
        // tall and half as far apart.
        let out = apply(&mesh, &paint, &texture, Vec3::splat(2.0))
            .unwrap()
            .mesh;
        let (_, max) = out.bounds().unwrap();
        assert!((max[2] - 10.25).abs() < 0.02, "{}", max[2]);
    }

    #[test]
    fn a_squashed_model_still_raises_the_texture_square_to_the_surface() {
        // Half as tall on the plate: the top still rises by the full depth in
        // printed millimetres, which is twice that in model units.
        let (mesh, paint) = top_painted(10.0);
        let texture = Texture {
            pattern: Pattern::Ribs,
            depth_mm: 0.5,
            size_mm: 2.0,
            ..Texture::default()
        };
        let out = apply(&mesh, &paint, &texture, Vec3::new(1.0, 1.0, 0.5))
            .unwrap()
            .mesh;
        let (_, max) = out.bounds().unwrap();
        assert!((max[2] - 11.0).abs() < 0.02, "{}", max[2]);
    }

    #[test]
    fn classic_fuzz_moves_each_corner_its_own_way_and_stays_closed() {
        let (mesh, paint) = top_painted(20.0);
        let texture = Texture {
            pattern: Pattern::Fuzzy,
            depth_mm: 0.3,
            size_mm: 0.8,
            ..Texture::default()
        };
        let out = apply(&mesh, &paint, &texture, Vec3::ONE).unwrap().mesh;
        assert!(out.health().closed());
        let tops: Vec<f32> = out
            .vertices
            .iter()
            .filter(|v| v[2] > 20.0 + 1e-4)
            .map(|v| v[2])
            .collect();
        assert!(tops.len() > 200);
        let mean = tops.iter().sum::<f32>() / tops.len() as f32;
        assert!((mean - 20.15).abs() < 0.05, "{mean}");
    }

    #[test]
    fn a_wrapped_pattern_goes_round_a_can_a_whole_number_of_times() {
        let mesh = cylinder(10.0, 20.0, 96);
        let mut paint = Paint::new(&mesh);
        let side: Vec<u32> = (0..mesh.indices.len() as u32 / 3)
            .filter(|f| f % 4 < 2)
            .collect();
        paint.fill(&mesh, &side, TEXTURE, TEXTURE);
        let texture = Texture {
            pattern: Pattern::Ribs,
            depth_mm: 0.5,
            size_mm: 2.0,
            mapping: Mapping::WrapZ,
            ..Texture::default()
        };
        let out = apply(&mesh, &paint, &texture, Vec3::ONE).unwrap().mesh;
        assert!(out.health().closed());
        // Round 10 mm at 2 mm a rib: 31 ribs. Count them on a band halfway
        // up: they run straight up, so any height in it reads the same.
        let mut ring: Vec<(f32, f32)> = out
            .vertices
            .iter()
            .filter(|v| (v[2] - 10.0).abs() < 0.25)
            .map(|v| (v[1].atan2(v[0]), v[0].hypot(v[1])))
            .collect();
        ring.sort_by(|a, b| a.0.total_cmp(&b.0));
        assert!(ring.len() >= 150, "{}", ring.len());
        // Up and down past a band round the middle, so a corner on a rib's
        // smoothed edge is not counted twice.
        let (low, high) = (10.15, 10.35);
        let mut up = ring[0].1 > 10.25;
        let mut crossings = 0;
        for &(_, r) in ring.iter().chain(ring.first()) {
            if (up && r < low) || (!up && r > high) {
                up = !up;
                crossings += 1;
            }
        }
        assert_eq!(crossings, 62, "{} crossings", crossings);
    }

    #[test]
    fn a_wrap_finds_the_middle_of_a_half_painted_handle() {
        let pts: Vec<(Vec3, f32)> = (0..50)
            .map(|i| {
                let a = i as f32 / 49.0 * PI;
                (
                    Vec3::new(30.0 + 6.0 * a.cos(), 12.0 + 6.0 * a.sin(), i as f32 * 0.1),
                    1.0,
                )
            })
            .collect();
        let wrap = fit_wrap(Vec3::Z, &pts, 1.0);
        assert!(
            (wrap.center.x - 30.0).abs() < 1e-2 && (wrap.center.y - 12.0).abs() < 1e-2,
            "{:?}",
            wrap.center
        );
        assert_eq!(wrap.around, (TAU * 6.0).round());
    }

    fn gradient_png(w: u32, h: u32) -> Vec<u8> {
        let mut out = Vec::new();
        let mut encoder = png::Encoder::new(&mut out, w, h);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        let mut data = Vec::new();
        for _y in 0..h {
            for x in 0..w {
                let g = (40 + x * 150 / w.max(1)) as u8;
                data.extend([g, g, g, 255]);
            }
        }
        writer.write_image_data(&data).unwrap();
        drop(writer);
        out
    }

    #[test]
    fn a_picture_becomes_stretched_heights_and_round_trips() {
        let map = Heightmap::from_picture(&gradient_png(64, 32), "/some/folder/Grain.png").unwrap();
        assert_eq!(map.name, "Grain");
        assert_eq!((map.width, map.height), (64, 32));
        // Stretched: darkest 0, lightest 1.
        assert_eq!(map.data.iter().copied().min(), Some(0));
        assert_eq!(map.data.iter().copied().max(), Some(65535));
        let png = map.to_png();
        let back = Heightmap::from_png(&png).unwrap();
        assert_eq!(back, map);
        assert_eq!(back.id(), map.id());
        // Sampled left to right it rises.
        assert!(map.sample(0.1, 0.25) < map.sample(0.9, 0.25));
    }

    #[test]
    fn a_big_picture_is_shrunk_and_a_flat_one_refused() {
        let map = Heightmap::from_picture(&gradient_png(3000, 1500), "big").unwrap();
        assert_eq!((map.width, map.height), (1024, 512));
        let mut flat = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut flat, 8, 8);
            encoder.set_color(png::ColorType::Grayscale);
            let mut writer = encoder.write_header().unwrap();
            writer.write_image_data(&[128; 64]).unwrap();
        }
        assert!(Heightmap::from_picture(&flat, "flat").is_err());
        assert!(Heightmap::from_picture(b"not a picture", "junk").is_err());
    }

    #[test]
    fn the_library_folder_reads_pictures_by_name_and_forgets_them() {
        let dir = std::env::temp_dir().join(format!("amber-library-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // One dropped in by hand, one saved by Amber under its fingerprint.
        std::fs::write(dir.join("Oak bark.png"), gradient_png(24, 24)).unwrap();
        let saved = Heightmap::from_picture(&gradient_png(40, 20), "Linen").unwrap();
        std::fs::write(picture_file(&dir, saved.id()), saved.to_png()).unwrap();
        std::fs::write(dir.join("notes.txt"), "not a picture").unwrap();
        let found = library_files(&dir);
        assert_eq!(found.len(), 2);
        let names: Vec<String> = found
            .iter()
            .filter_map(|(_, m)| m.as_ref())
            .map(|m| m.name.clone())
            .collect();
        assert!(names.contains(&"Oak bark".to_string()), "{names:?}");
        assert!(names.contains(&"Linen".to_string()), "{names:?}");
        assert_eq!(load_pictures(&dir), 2);
        let bark = found
            .iter()
            .filter_map(|(_, m)| m.as_ref())
            .find(|m| m.name == "Oak bark")
            .unwrap()
            .id();
        assert_eq!(delete_picture_files(&dir, bark), 1);
        assert!(!dir.join("Oak bark.png").exists());
        assert_eq!(delete_picture_files(&dir, saved.id()), 1);
        assert!(library_files(&dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_picture_texture_presses_in_where_it_is_light() {
        let map = Heightmap::from_picture(&gradient_png(32, 32), "ramp").unwrap();
        let id = add_picture(map);
        assert!(pictures().iter().any(|(p, _)| *p == id));
        let (mesh, paint) = top_painted(20.0);
        let texture = Texture {
            pattern: Pattern::Custom(id),
            depth_mm: 0.5,
            size_mm: 4.0,
            ..Texture::default()
        };
        let out = apply(&mesh, &paint, &texture, Vec3::ONE).unwrap().mesh;
        assert!(out.health().closed());
        let (_, max) = out.bounds().unwrap();
        assert!(max[2] > 20.4, "{}", max[2]);
        // An unknown picture leaves the surface flat rather than failing.
        let missing = Texture {
            pattern: Pattern::Custom(12345),
            ..texture
        };
        let out = apply(&mesh, &paint, &missing, Vec3::ONE).unwrap().mesh;
        let (_, max) = out.bounds().unwrap();
        assert!((max[2] - 20.0).abs() < 1e-4);
    }

    #[test]
    fn old_texture_settings_still_load() {
        let old = r#"{"pattern":"Fuzzy","depth_mm":0.3,"size_mm":1.2,"sunken":true}"#;
        let t: Texture = serde_json::from_str(old).unwrap();
        assert_eq!(t.pattern, Pattern::Fuzzy);
        assert!(t.sunken);
        assert_eq!(t.mapping, Mapping::Box);
        assert_eq!(t.octaves, 4);
        let custom = Texture {
            pattern: Pattern::Custom(u64::MAX - 5),
            ..Texture::default()
        };
        let json = serde_json::to_string(&custom).unwrap();
        assert_eq!(serde_json::from_str::<Texture>(&json).unwrap(), custom);
    }

    #[test]
    fn keys_tell_settings_apart() {
        let a = Texture::default();
        let mut seen = std::collections::HashSet::new();
        for t in [
            a,
            Texture {
                angle_deg: 30.0,
                ..a
            },
            Texture {
                mapping: Mapping::WrapZ,
                ..a
            },
            Texture { invert: true, ..a },
            Texture { sunken: true, ..a },
            Texture {
                pattern: Pattern::Ribs,
                ..a
            },
            Texture {
                pattern: Pattern::Custom(7),
                ..a
            },
            Texture {
                pattern: Pattern::Custom(8),
                ..a
            },
            Texture {
                pattern: Pattern::Perlin,
                ..a
            },
            Texture {
                pattern: Pattern::Perlin,
                octaves: 6,
                ..a
            },
        ] {
            assert!(seen.insert(t.key()), "{t:?}");
        }
        // Octaves mean nothing to a pattern without layers.
        assert_eq!(a.key(), Texture { octaves: 7, ..a }.key());
    }

    /// A box with every face painted.
    fn all_painted(lo: [f32; 3], hi: [f32; 3]) -> (Mesh, Paint) {
        let mesh = box_mesh(lo, hi);
        let mut paint = Paint::new(&mesh);
        let faces: Vec<u32> = (0..mesh.indices.len() as u32 / 3).collect();
        paint.fill(&mesh, &faces, TEXTURE, TEXTURE);
        (mesh, paint)
    }

    #[test]
    fn every_mapping_keeps_the_model_closed_and_the_relief_in_range() {
        for mapping in Mapping::ALL {
            for pattern in [Pattern::Squares, Pattern::Ribs, Pattern::Honeycomb] {
                let (mesh, paint) = all_painted([0.0; 3], [20.0, 14.0, 10.0]);
                let texture = Texture {
                    pattern,
                    mapping,
                    depth_mm: 0.4,
                    size_mm: 2.5,
                    ..Texture::default()
                };
                let out = apply(&mesh, &paint, &texture, Vec3::ONE).unwrap().mesh;
                let health = out.health();
                assert!(health.closed(), "{mapping:?} {pattern:?}: {health:?}");
                let (lo, hi) = out.bounds().unwrap();
                assert!(
                    lo.iter()
                        .zip([0.0, 0.0, 0.0])
                        .all(|(a, b)| *a >= b - 0.4 - 1e-3),
                    "{mapping:?} {lo:?}"
                );
                assert!(
                    hi.iter()
                        .zip([20.0, 14.0, 10.0])
                        .all(|(a, b)| *a <= b + 0.4 + 1e-3),
                    "{mapping:?} {hi:?}"
                );
                // Something stands out on every mapping, on some side.
                let out_of_box =
                    (0..3).any(|k| lo[k] < -0.05 || hi[k] > [20.0, 14.0, 10.0][k] + 0.05);
                assert!(out_of_box, "{mapping:?} {pattern:?} left it flat");
            }
        }
    }

    /// The sampler set up for `texture` on a painted mesh, as `apply` sets it.
    fn fitted(texture: Texture, mesh: &Mesh) -> Sampler {
        let mut spots = Vec::new();
        let mut corners = Vec::new();
        for t in mesh.indices.chunks_exact(3) {
            let [a, b, c] = [0, 1, 2].map(|k| Vec3::from_array(mesh.vertices[t[k] as usize]));
            spots.push(((a + b + c) / 3.0, (b - a).cross(c - a).length() * 0.5));
            corners.extend([a, b, c]);
        }
        let mut sampler = Sampler::new(texture);
        sampler.fit(&spots, &corners);
        sampler
    }

    #[test]
    fn wrapped_globe_and_outline_patterns_meet_themselves_at_the_seam() {
        let can = cylinder(10.0, 20.0, 96);
        let side = Vec3::X;
        for (mapping, mesh) in [
            (Mapping::WrapZ, can.clone()),
            (Mapping::Sphere, can.clone()),
            (
                Mapping::Outline,
                box_mesh([-15.0, -10.0, 0.0], [15.0, 10.0, 20.0]),
            ),
        ] {
            let sampler = fitted(
                Texture {
                    pattern: Pattern::Squares,
                    mapping,
                    size_mm: 2.3,
                    ..Texture::default()
                },
                &mesh,
            );
            // Either side of the seam behind the model, on its back wall.
            for z in [3.0, 7.7, 12.1] {
                let (a, b) = match mapping {
                    Mapping::Outline => (Vec3::new(-15.0, -0.001, z), Vec3::new(-15.0, 0.001, z)),
                    _ => (Vec3::new(-10.0, -0.001, z), Vec3::new(-10.0, 0.001, z)),
                };
                let n = if mapping == Mapping::Outline {
                    -side
                } else {
                    a.normalize() * Vec3::new(1.0, 1.0, 0.0)
                };
                let (ha, hb) = (sampler.at(a, n), sampler.at(b, n));
                assert!(
                    (ha - hb).abs() < 0.05,
                    "{mapping:?} at z {z}: {ha} against {hb}"
                );
            }
        }
    }

    #[test]
    fn an_outline_keeps_its_repeat_along_the_walls_and_round_the_corners() {
        let mesh = box_mesh([0.0, 0.0, 0.0], [30.0, 20.0, 10.0]);
        let corners: Vec<Vec3> = mesh.vertices.iter().map(|v| Vec3::from_array(*v)).collect();
        let outline = fit_loop(&corners, 4.0).unwrap();
        assert!((outline.length - 100.0).abs() < 1e-3, "{}", outline.length);
        assert_eq!(outline.around, 25.0);
        // Walking along the walls moves along the loop at the same pace,
        // corners included.
        let walk = [
            (Vec2::new(5.0, 0.0), Vec2::new(25.0, 0.0)),
            (Vec2::new(30.0, 4.0), Vec2::new(30.0, 16.0)),
            (Vec2::new(29.0, 0.0), Vec2::new(30.0, 1.0)),
        ];
        for (a, b) in walk {
            let (sa, sb) = (outline.at(a), outline.at(b));
            let along = (sb - sa).rem_euclid(outline.length);
            let expect = if a.y == 0.0 && b.y == 0.0 {
                b.x - a.x
            } else if a.x == b.x {
                b.y - a.y
            } else {
                2.0
            };
            assert!((along - expect).abs() < 1e-3, "{a} to {b}: {along}");
        }
    }

    #[test]
    fn a_globe_finds_the_middle_of_a_dome_painted_on_top() {
        let mut pts = Vec::new();
        for i in 0..40 {
            for j in 0..10 {
                let (lon, lat) = (i as f32 / 40.0 * TAU, 0.2 + j as f32 / 10.0 * 1.2);
                let d = Vec3::new(lat.cos() * lon.cos(), lat.cos() * lon.sin(), lat.sin());
                pts.push((Vec3::new(50.0, 40.0, 5.0) + d * 12.0, 1.0));
            }
        }
        let globe = fit_globe(&pts, 2.0, Vec3::Z);
        assert!(
            (globe.center - Vec3::new(50.0, 40.0, 5.0)).length() < 1e-2,
            "{:?}",
            globe.center
        );
        assert!((globe.radius - 12.0).abs() < 1e-2);
        assert_eq!(globe.around, (TAU * 12.0 / 2.0).round());
        // A flat patch has no sphere: it falls back on its middle.
        let flat: Vec<(Vec3, f32)> = (0..30)
            .map(|i| (Vec3::new(i as f32, (i * 7 % 5) as f32, 0.0), 1.0))
            .collect();
        assert!(fit_globe(&flat, 2.0, Vec3::Z).center.is_finite());
    }

    #[test]
    fn a_cuboid_gives_each_face_one_plane_and_blends_only_the_seams() {
        let sampler = Sampler::new(Texture {
            mapping: Mapping::Cube,
            ..Texture::default()
        });
        let w = sampler.cube_weights(Vec3::new(0.9, 0.43, 0.0).normalize());
        assert!(w.x > 0.999 && w.y < 1e-3 && w.z < 1e-3, "{w}");
        let w = sampler.cube_weights(Vec3::new(1.0, 1.0, 0.0).normalize());
        assert!(
            (w.x - 0.5).abs() < 1e-4 && (w.y - 0.5).abs() < 1e-4 && w.z < 1e-3,
            "{w}"
        );
        // Triplanar blends the same face.
        let tri = Vec3::new(0.9, 0.43, 0.0)
            .normalize()
            .abs()
            .powf(Sampler::new(Texture::default()).power);
        assert!(tri.y / (tri.x + tri.y) > 0.03);
    }

    #[test]
    fn planar_mappings_press_straight_through() {
        for (mapping, along) in [
            (Mapping::FlatZ, Vec3::Z),
            (Mapping::FlatY, Vec3::Y),
            (Mapping::FlatX, Vec3::X),
        ] {
            let sampler = Sampler::new(Texture {
                pattern: Pattern::Squares,
                mapping,
                size_mm: 3.0,
                ..Texture::default()
            });
            for i in 0..50 {
                let q = Vec3::new(i as f32 * 0.37, i as f32 * 0.61, i as f32 * 0.29);
                let n = Vec3::new(0.3, -0.5, 0.8).normalize();
                assert!(
                    (sampler.at(q, n) - sampler.at(q + along * 7.3, -n)).abs() < 1e-5,
                    "{mapping:?}"
                );
            }
        }
    }

    #[test]
    fn stretch_shift_and_soften_change_the_tile() {
        let base = Texture {
            pattern: Pattern::Pinstripe,
            size_mm: 2.0,
            ..Texture::default()
        };
        let tall = Sampler::new(Texture {
            size_v_mm: 5.0,
            ..base
        });
        for i in 0..40 {
            let (x, y) = (i as f32 * 0.31, i as f32 * 0.17);
            assert!((tall.tile(x, y) - tall.tile(x + 2.0, y + 5.0)).abs() < 1e-4);
        }
        let plain = Sampler::new(base);
        let moved = Sampler::new(Texture {
            offset: [0.25, 0.5],
            ..base
        });
        for i in 0..40 {
            let (u, v) = (i as f32 * 0.131, i as f32 * 0.071);
            assert!((moved.rep(u, v) - plain.rep(u + 0.25, v + 0.5)).abs() < 1e-5);
        }
        // Softened, the stripes lose their sharp tops and floors.
        let soft = Sampler::new(Texture {
            soften: 1.0,
            ..base
        });
        let range = |s: &Sampler| {
            let hs: Vec<f32> = (0..400).map(|i| s.rep(i as f32 / 400.0, 0.3)).collect();
            let lo = hs.iter().copied().fold(f32::MAX, f32::min);
            let hi = hs.iter().copied().fold(f32::MIN, f32::max);
            hi - lo
        };
        assert!(
            range(&soft) < range(&plain) - 0.05,
            "{} vs {}",
            range(&soft),
            range(&plain)
        );
    }

    #[test]
    fn plain_top_and_bottom_stay_flat() {
        let (mesh, paint) = all_painted([0.0; 3], [20.0, 20.0, 10.0]);
        let texture = Texture {
            pattern: Pattern::Bumps,
            depth_mm: 0.5,
            size_mm: 2.0,
            plain_top_deg: 20.0,
            plain_bottom_deg: 20.0,
            ..Texture::default()
        };
        let out = apply(&mesh, &paint, &texture, Vec3::ONE).unwrap();
        assert!(out.mesh.health().closed());
        let (lo, hi) = out.mesh.bounds().unwrap();
        assert!(
            lo[2].abs() < 1e-5 && (hi[2] - 10.0).abs() < 1e-5,
            "{lo:?} {hi:?}"
        );
        // The walls still stand out.
        assert!(hi[0] > 20.2 && lo[1] < -0.2, "{lo:?} {hi:?}");
    }

    #[test]
    fn both_ways_keeps_about_the_same_volume() {
        let (mesh, paint) = all_painted([0.0; 3], [20.0, 20.0, 20.0]);
        let volume = |both_ways: bool, sunken: bool| {
            let texture = Texture {
                pattern: Pattern::EggCrate,
                depth_mm: 1.0,
                size_mm: 2.0,
                both_ways,
                sunken,
                ..Texture::default()
            };
            apply(&mesh, &paint, &texture, Vec3::ONE)
                .unwrap()
                .mesh
                .signed_volume_mm3()
        };
        let plain = 8000.0;
        let both = volume(true, false);
        assert!((both - plain).abs() < plain * 0.01, "{both}");
        assert!(volume(false, false) > plain + 500.0);
        assert!(volume(false, true) < plain - 500.0);
    }

    #[test]
    fn new_texture_settings_change_the_key_and_old_plates_get_defaults() {
        let a = Texture::default();
        for b in [
            Texture {
                mapping: Mapping::Cube,
                ..a
            },
            Texture {
                size_v_mm: 3.0,
                ..a
            },
            Texture {
                offset: [0.2, 0.0],
                ..a
            },
            Texture { blend: 0.9, ..a },
            Texture { cap_deg: 30.0, ..a },
            Texture {
                both_ways: true,
                ..a
            },
            Texture { soften: 0.4, ..a },
            Texture {
                plain_top_deg: 10.0,
                ..a
            },
            Texture {
                plain_bottom_deg: 10.0,
                ..a
            },
        ] {
            assert_ne!(a.key(), b.key(), "{b:?}");
        }
        let old: Texture =
            serde_json::from_str(r#"{"pattern":"Knurl","depth_mm":0.4,"size_mm":1.6}"#).unwrap();
        assert_eq!(old.blend, 0.5);
        assert_eq!(old.cap_deg, 45.0);
        assert_eq!(old.size_v(), 1.6);
        assert!(!old.both_ways && old.plain_bottom_deg == 0.0);
    }

    #[test]
    fn aimed_mappings_read_like_the_fixed_ones_they_point_along() {
        let can = cylinder(10.0, 20.0, 96);
        let make = |mapping, turn: f32, tilt: f32| {
            fitted(
                Texture {
                    pattern: Pattern::Squares,
                    mapping,
                    size_mm: 2.3,
                    aim_turn_deg: turn,
                    aim_tilt_deg: tilt,
                    ..Texture::default()
                },
                &can,
            )
        };
        let spots: Vec<Vec3> = (0..300)
            .map(|i| {
                let a = i as f32 * 0.37;
                Vec3::new(10.0 * a.cos(), 10.0 * a.sin(), (i as f32 * 0.53) % 20.0)
            })
            .collect();
        // Planar from straight above and from the front, a cylinder round
        // Z and a globe with its pole up.
        for (aimed, fixed, turn, tilt, n) in [
            (Mapping::Aimed, Mapping::FlatZ, 0.0, 90.0, Some(Vec3::Z)),
            (
                Mapping::Aimed,
                Mapping::FlatY,
                -90.0,
                0.0,
                Some(Vec3::NEG_Y),
            ),
            (Mapping::WrapAimed, Mapping::WrapZ, 0.0, 90.0, None),
            (Mapping::Sphere, Mapping::Sphere, 0.0, 90.0, None),
        ] {
            let (a, b) = (make(aimed, turn, tilt), make(fixed, 0.0, 90.0));
            for q in &spots {
                let n = n.unwrap_or(*q * Vec3::new(1.0, 1.0, 0.0) / 10.0);
                let (ha, hb) = (a.at(*q, n), b.at(*q, n));
                assert!(
                    (ha - hb).abs() < 1e-5,
                    "{aimed:?} at {q}: {ha} against {hb}"
                );
            }
        }
        // Turned round, the same pattern reads along the new axis: a
        // cylinder round X on a can lying along X.
        let lying = Mesh {
            vertices: can.vertices.iter().map(|v| [v[2], v[0], v[1]]).collect(),
            indices: can.indices.clone(),
        };
        let texture = |mapping| Texture {
            pattern: Pattern::Ribs,
            mapping,
            size_mm: 2.0,
            aim_turn_deg: 0.0,
            aim_tilt_deg: 0.0,
            ..Texture::default()
        };
        let (a, b) = (
            fitted(texture(Mapping::WrapAimed), &lying),
            fitted(texture(Mapping::WrapX), &lying),
        );
        for q in &spots {
            let (q, n) = (Vec3::new(q.z, q.x, q.y), Vec3::new(0.0, q.x, q.y) / 10.0);
            assert!((a.at(q, n) - b.at(q, n)).abs() < 1e-5, "at {q}");
        }
    }

    #[test]
    fn a_tilted_aim_turns_the_globe_and_the_plane_with_it() {
        let mut t = Texture::default();
        assert_eq!(t.aim(), Vec3::Z);
        for d in [Vec3::X, Vec3::NEG_Y, Vec3::new(1.0, 1.0, 1.0), Vec3::NEG_Z] {
            t.aim_along(d);
            assert!(
                (t.aim() - d.normalize()).length() < 1e-5,
                "{d}: {}",
                t.aim()
            );
        }
        // Aimed from the side, the pattern on a wall facing that way is the
        // one planar-from-above gives a floor facing up, turned to suit.
        let flat = Texture {
            pattern: Pattern::Squares,
            mapping: Mapping::FlatZ,
            size_mm: 3.1,
            ..Texture::default()
        };
        let side = Texture {
            mapping: Mapping::Aimed,
            aim_turn_deg: 0.0,
            aim_tilt_deg: 0.0,
            ..flat
        };
        let cube = box_mesh([0.0, 0.0, 0.0], [10.0, 10.0, 10.0]);
        let (floor, wall) = (fitted(flat, &cube), fitted(side, &cube));
        for i in 0..200 {
            let (u, v) = ((i as f32 * 0.61) % 10.0, (i as f32 * 0.29) % 10.0);
            // Seen from +X, across is +Y and up is +Z.
            let hw = wall.at(Vec3::new(10.0, u, v), Vec3::X);
            let hf = floor.at(Vec3::new(u, v, 10.0), Vec3::Z);
            assert!((hw - hf).abs() < 1e-5, "({u}, {v}): {hw} against {hf}");
        }
    }

    #[test]
    fn an_unwrapped_texture_keeps_its_repeat_round_a_bent_wall() {
        // A half pipe: ribs laid on the unrolled wall go round it at the
        // repeat asked for, as a wrap would, and the model stays closed.
        let mesh = cylinder(10.0, 20.0, 96);
        let mut paint = Paint::new(&mesh);
        let side: Vec<u32> = (0..mesh.indices.len() as u32 / 3)
            .filter(|f| f % 4 < 2 && f / 4 < 48)
            .collect();
        paint.fill(&mesh, &side, TEXTURE, TEXTURE);
        let texture = Texture {
            pattern: Pattern::Ribs,
            depth_mm: 0.5,
            size_mm: 2.0,
            mapping: Mapping::Unwrap,
            ..Texture::default()
        };
        let out = apply(&mesh, &paint, &texture, Vec3::ONE).unwrap().mesh;
        assert!(out.health().closed());
        let mut ring: Vec<(f32, f32)> = out
            .vertices
            .iter()
            .filter(|v| (v[2] - 10.0).abs() < 0.25)
            .map(|v| (v[1].atan2(v[0]), v[0].hypot(v[1])))
            .filter(|(a, _)| *a > 0.05 && *a < PI - 0.05)
            .collect();
        ring.sort_by(|a, b| a.0.total_cmp(&b.0));
        assert!(ring.len() >= 60, "{}", ring.len());
        let raised: Vec<bool> = ring.iter().map(|(_, r)| *r > 10.25).collect();
        let crossings = raised.windows(2).filter(|w| w[0] != w[1]).count();
        // Half way round 10 mm is 31.4 mm: about 15 ribs, two edges each,
        // give or take one where the charts meet.
        assert!((26..=34).contains(&crossings), "{crossings} crossings");
        // Each rib is about as wide as the repeat says.
        let lift: f32 = ring.iter().map(|(_, r)| r - 10.0).sum::<f32>() / ring.len() as f32;
        assert!(lift > 0.1 && lift < 0.4, "{lift}");
    }

    #[test]
    fn every_swatch_is_drawn_with_light_and_shade() {
        for pattern in Pattern::BUILT_IN.into_iter().chain(Pattern::scans()) {
            let rgba = swatch(
                &Texture {
                    pattern,
                    ..Texture::default()
                },
                48,
                true,
            );
            assert_eq!(rgba.len(), 48 * 48 * 4);
            let lum: Vec<u8> = rgba.chunks_exact(4).map(|p| p[1]).collect();
            let lo = *lum.iter().min().unwrap();
            let hi = *lum.iter().max().unwrap();
            assert!(hi - lo > 30, "{pattern:?} swatch is flat: {lo}..{hi}");
        }
    }
}

/// Draws the whole library on one sheet, for checking the patterns by eye:
/// `AMBER_SHEET=/path/sheet.png cargo test --lib texture_sheet -- --ignored`.
#[cfg(test)]
mod sheet {
    use super::*;

    #[test]
    #[ignore]
    fn texture_sheet() {
        let Ok(path) = std::env::var("AMBER_SHEET") else {
            return;
        };
        let px = 128;
        let cols = 8;
        let all: Vec<Pattern> = Pattern::BUILT_IN
            .into_iter()
            .chain(Pattern::scans())
            .collect();
        let rows = all.len().div_ceil(cols);
        let (w, h) = (cols * (px + 4), rows * (px + 4));
        let mut sheet = vec![30u8; w * h * 4];
        for (i, pattern) in all.iter().enumerate() {
            let rgba = swatch(
                &Texture {
                    pattern: *pattern,
                    ..Texture::default()
                },
                px,
                true,
            );
            let (ox, oy) = ((i % cols) * (px + 4) + 2, (i / cols) * (px + 4) + 2);
            for y in 0..px {
                let src = &rgba[y * px * 4..(y + 1) * px * 4];
                let at = ((oy + y) * w + ox) * 4;
                sheet[at..at + px * 4].copy_from_slice(src);
            }
        }
        let file = std::fs::File::create(path).unwrap();
        let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), w as u32, h as u32);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&sheet)
            .unwrap();
    }
}
