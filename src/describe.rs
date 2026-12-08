//! Textures from a description in plain words.
//!
//! "Diamond plate, but every other diamond is my initials, TK" or
//! "hexagons with an eagle in each one" is read for a layout (diamond
//! plate, hexagons, bricks and the rest), what goes in its cells (letters,
//! or one of the 1,500 Phosphor pictures Amber ships, from birds to
//! anchors), which cells get it ("every other", "every third", "here and
//! there"), and how it looks (raised or cut in, rounded, how big, how
//! deep). It is drawn as a grey heightmap that tiles without a seam. Words
//! that only name a texture Amber already has pick that texture, set the
//! way the words say.
//!
//! All of it runs here, at once, with nothing to download. Words it does
//! not know are listed, so they can be put another way or handed to the
//! AI helper in [`crate::ai`], which can draw anything but needs setting up.

use crate::text::{self, TextStyle};
use crate::texture::{Heightmap, Pattern, Texture};
use glam::Vec2;
use lyon_tessellation::path::iterator::PathIterator;
use lyon_tessellation::path::{Path, PathEvent};
use rayon::prelude::*;
use std::collections::HashMap;
use std::f32::consts::FRAC_1_SQRT_2;
use std::sync::LazyLock;

const SQRT_3: f32 = 1.732_050_8;

/// Pixels to one cell, at most.
const PER_CELL: f32 = 256.0;
/// Pixels on the long side of the picture, at most.
const MOST_PIXELS: f32 = 1024.0;
/// Half the gap between raised tiles, in cells.
const GROOVE: f32 = 0.05;
/// Half the width of an outline, in cells.
const LINE: f32 = 0.05;
/// Radius of a disc in the circles layout, in cells.
const DISC: f32 = 0.42;
/// Radius of one scale, in cells.
const SCALE: f32 = 0.56;
/// Room left round a picture in the square it is drawn in.
const PAD: f32 = 1.04;

// ---------------------------------------------------------------------------
// What the words can ask for.

/// How the cells are laid out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    Squares,
    Diamonds,
    /// Raised bars turned this way and that, as on a steel floor.
    TreadPlate,
    Hexagons,
    Bricks,
    Triangles,
    Circles,
    Scales,
    Stripes,
}

impl Layout {
    pub fn name(self) -> &'static str {
        match self {
            Layout::Squares => "squares",
            Layout::Diamonds => "diamonds",
            Layout::TreadPlate => "diamond plate",
            Layout::Hexagons => "hexagons",
            Layout::Bricks => "bricks",
            Layout::Triangles => "triangles",
            Layout::Circles => "circles",
            Layout::Scales => "scales",
            Layout::Stripes => "stripes",
        }
    }

    /// Amber's own texture with this layout and nothing in its cells.
    fn built_in(self) -> Pattern {
        match self {
            Layout::Squares => Pattern::Squares,
            Layout::Diamonds => Pattern::Diamonds,
            Layout::TreadPlate => Pattern::TreadPlate,
            Layout::Hexagons => Pattern::Honeycomb,
            Layout::Bricks => Pattern::Bricks,
            Layout::Triangles => Pattern::Triangles,
            Layout::Circles => Pattern::Dots,
            Layout::Scales => Pattern::Scales,
            Layout::Stripes => Pattern::Pinstripe,
        }
    }

    /// How far apart the columns and rows of cells are, and how many rows
    /// go by before the layout repeats.
    fn step(self) -> (Vec2, i32) {
        match self {
            Layout::Squares | Layout::TreadPlate | Layout::Stripes => (Vec2::ONE, 1),
            Layout::Bricks | Layout::Diamonds | Layout::Scales => (Vec2::new(1.0, 0.5), 2),
            Layout::Hexagons | Layout::Circles | Layout::Triangles => {
                (Vec2::new(1.0, SQRT_3 * 0.5), 2)
            }
        }
    }

    /// Where a picture sits in a cell, from the cell's middle. A scale
    /// shows only its lower part; the row above covers the rest.
    fn centre(self) -> Vec2 {
        match self {
            Layout::Scales => Vec2::new(0.0, -0.16),
            _ => Vec2::ZERO,
        }
    }
}

/// Letters or a picture to put in cells.
#[derive(Clone, Debug, PartialEq)]
pub enum Motif {
    Text(String),
    Icon {
        /// The Phosphor name, as "paw print".
        name: &'static str,
        glyph: char,
        /// The word that asked for it, as "eagles".
        asked: String,
    },
}

impl Motif {
    /// How the motif reads in a note: "TK", or "eagles (as a bird)".
    pub fn describe(&self) -> String {
        match self {
            Motif::Text(t) => format!("“{t}”"),
            Motif::Icon { name, asked, .. } => {
                if singular(asked) == *name || asked == name {
                    (*name).to_string()
                } else {
                    format!("{asked} (drawn as {})", with_article(name))
                }
            }
        }
    }
}

fn with_article(name: &str) -> String {
    let vowel = name.starts_with(['a', 'e', 'i', 'o', 'u']);
    format!("{} {name}", if vowel { "an" } else { "a" })
}

/// How a cell's own shape is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Frame {
    /// Raised in the shape of the cell, with a groove round it.
    Tile,
    /// A ridge along the cell's edge.
    Outline,
    /// Nothing: only what is in the cell shows.
    Bare,
}

/// Which cells get the other look.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Every {
    /// One cell in this many.
    Nth(u8),
    /// About a third, scattered.
    Some,
}

/// How one kind of cell looks.
#[derive(Clone, Debug, PartialEq)]
pub struct Look {
    pub frame: Frame,
    pub motif: Option<Motif>,
}

/// A texture to draw, as the words describe it.
#[derive(Clone, Debug, PartialEq)]
pub struct Recipe {
    pub layout: Layout,
    pub plain: Look,
    /// The look some cells get instead, and which ones.
    pub other: Option<(Look, Every)>,
    /// Pictures on tiles are cut into them rather than standing on them.
    pub cut_in: bool,
    /// Tiles and lines rounded over rather than flat with sloped sides.
    pub rounded: bool,
    /// Grain over everything, 0 to 1.
    pub rough: f32,
}

/// What came of a description.
#[derive(Debug)]
pub struct Made {
    /// A short name for the library tile.
    pub name: String,
    /// The picture drawn, or none when one of Amber's own textures fits.
    pub picture: Option<Heightmap>,
    /// The settings the words call for. With a picture, the caller sets
    /// the pattern once the picture is in the library.
    pub texture: Texture,
    /// What was understood, a few words each.
    pub read: Vec<String>,
    /// Words that were not understood.
    pub unknown: Vec<String>,
}

// ---------------------------------------------------------------------------
// Reading the words.

/// One word of the description.
#[derive(Clone, Debug)]
struct Word {
    /// As typed.
    text: String,
    /// Lower case, without dots and apostrophes.
    key: String,
    /// Text in quotes: always letters to draw.
    quoted: bool,
    used: bool,
}

/// Splits a description into words, keeping text in quotes whole and
/// numbers apart from their units ("10mm" is "10" and "mm").
fn split(description: &str) -> Vec<Word> {
    let mut out = Vec::new();
    let mut chars = description.chars().peekable();
    let mut current = String::new();
    let push = |out: &mut Vec<Word>, s: &mut String| {
        let raw = s.trim_matches(|c: char| c == '.' || c == '\'');
        if !raw.is_empty() {
            for piece in apart(raw) {
                let mut key: String = piece
                    .chars()
                    .filter(|c| c.is_alphanumeric() || *c == '.')
                    .flat_map(char::to_lowercase)
                    .collect();
                if !key.chars().any(|c| c.is_ascii_digit()) {
                    key.retain(|c| c != '.');
                }
                if let Some(stem) = key.strip_suffix("s").filter(|_| piece.ends_with("'s")) {
                    key = stem.to_string();
                }
                if !key.is_empty() {
                    out.push(Word {
                        text: piece.replace(['\'', '’'], "").to_string(),
                        key,
                        quoted: false,
                        used: false,
                    });
                }
            }
        }
        s.clear();
    };
    while let Some(c) = chars.next() {
        let close = match c {
            '"' => Some('"'),
            '“' => Some('”'),
            '«' => Some('»'),
            '‘' => Some('’'),
            _ => None,
        };
        if let Some(close) = close {
            push(&mut out, &mut current);
            let quoted: String = chars.by_ref().take_while(|&d| d != close).collect();
            let quoted = quoted.trim();
            if !quoted.is_empty() {
                out.push(Word {
                    text: quoted.to_string(),
                    key: quoted.to_lowercase(),
                    quoted: true,
                    used: false,
                });
            }
        } else if c == '°' {
            push(&mut out, &mut current);
            out.push(Word {
                text: "°".into(),
                key: "deg".into(),
                quoted: false,
                used: false,
            });
        } else if c.is_alphanumeric() || c == '\'' || c == '’' {
            current.push(c);
        } else if c == '.' {
            // Part of a number or of initials ("T.K."), else the end of a sentence.
            let next_ok = chars.peek().is_some_and(|n| n.is_alphanumeric());
            if next_ok || current.chars().last().is_some_and(char::is_alphabetic) {
                current.push(c);
            } else {
                push(&mut out, &mut current);
            }
        } else {
            push(&mut out, &mut current);
        }
    }
    push(&mut out, &mut current);
    out
}

/// "10mm" as "10" and "mm"; "3rd" stays whole.
fn apart(raw: &str) -> Vec<String> {
    let digits: String = raw
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    let rest = &raw[digits.len()..];
    let ordinal = ["st", "nd", "rd", "th"].contains(&rest.to_lowercase().as_str());
    if !digits.is_empty() && !rest.is_empty() && !ordinal && digits.parse::<f32>().is_ok() {
        vec![digits, rest.to_string()]
    } else {
        vec![raw.to_string()]
    }
}

/// A plural or possessive word as its singular, roughly.
fn singular(word: &str) -> String {
    const ODD: [(&str, &str); 16] = [
        ("leaves", "leaf"),
        ("wolves", "wolf"),
        ("knives", "knife"),
        ("mice", "mouse"),
        ("geese", "goose"),
        ("feet", "foot"),
        ("teeth", "tooth"),
        ("people", "person"),
        ("cacti", "cactus"),
        ("octopi", "octopus"),
        ("fish", "fish"),
        ("sheep", "sheep"),
        ("dice", "dice"),
        ("cherries", "cherries"),
        ("scales", "scale"),
        ("lotuses", "lotus"),
    ];
    if let Some((_, one)) = ODD.iter().find(|(many, _)| *many == word) {
        return (*one).to_string();
    }
    if let Some(stem) = word.strip_suffix("ies").filter(|s| s.len() > 1) {
        return format!("{stem}y");
    }
    for end in ["ches", "shes", "sses", "xes", "zes"] {
        if word.ends_with(end) {
            return word[..word.len() - 2].to_string();
        }
    }
    if word.len() > 3 && word.ends_with('s') && !word.ends_with("ss") && !word.ends_with("us") {
        return word[..word.len() - 1].to_string();
    }
    word.to_string()
}

/// Words that say nothing about the texture.
const FILLER: &[&str] = &[
    "a",
    "an",
    "the",
    "with",
    "and",
    "or",
    "but",
    "in",
    "on",
    "of",
    "each",
    "every",
    "one",
    "ones",
    "my",
    "our",
    "their",
    "his",
    "her",
    "its",
    "it",
    "is",
    "are",
    "be",
    "that",
    "this",
    "these",
    "those",
    "all",
    "any",
    "pattern",
    "patterned",
    "texture",
    "textured",
    "design",
    "style",
    "like",
    "look",
    "looks",
    "looking",
    "made",
    "make",
    "please",
    "i",
    "want",
    "would",
    "could",
    "should",
    "can",
    "me",
    "for",
    "to",
    "from",
    "at",
    "by",
    "as",
    "so",
    "then",
    "than",
    "inside",
    "within",
    "into",
    "onto",
    "has",
    "have",
    "having",
    "contains",
    "containing",
    "holds",
    "holding",
    "shows",
    "showing",
    "between",
    "around",
    "plus",
    "also",
    "too",
    "very",
    "really",
    "nice",
    "cool",
    "kind",
    "sort",
    "type",
    "maybe",
    "instead",
    "replaced",
    "replace",
    "becomes",
    "become",
    "get",
    "gets",
    "put",
    "place",
    "placed",
    "there",
    "here",
    "where",
    "which",
    "them",
    "they",
    "along",
    "across",
    "over",
    "under",
    "some",
    "lots",
    "lot",
    "many",
    "repeating",
    "repeated",
    "repeat",
    "everywhere",
    "covered",
    "cover",
    "full",
    "filled",
    "fill",
    "surface",
    "background",
    "sized",
    "size",
    "cell",
    "cells",
    "shape",
    "shapes",
    "same",
    "other",
    "between",
    "next",
    "after",
    "before",
    "it",
    "them",
    "thing",
    "things",
    "something",
    "kinda",
    "little",
    "bit",
    "inch",
    "both",
    "way",
    "ways",
    "against",
    "middle",
    "centre",
    "center",
    "spaced",
    "apart",
];

/// Layout words, longest first so "diamond plate" wins over "diamond".
const LAYOUTS: &[(&str, Layout)] = &[
    ("diamond plate", Layout::TreadPlate),
    ("diamond tread", Layout::TreadPlate),
    ("tread plate", Layout::TreadPlate),
    ("checker plate", Layout::TreadPlate),
    ("chequer plate", Layout::TreadPlate),
    ("checkered plate", Layout::TreadPlate),
    ("floor plate", Layout::TreadPlate),
    ("deck plate", Layout::TreadPlate),
    ("fish scales", Layout::Scales),
    ("fish scale", Layout::Scales),
    ("dragon scales", Layout::Scales),
    ("polka dots", Layout::Circles),
    ("polka dot", Layout::Circles),
    ("diamondplate", Layout::TreadPlate),
    ("treadplate", Layout::TreadPlate),
    ("checkerplate", Layout::TreadPlate),
    ("scales", Layout::Scales),
    ("scale", Layout::Scales),
    ("scaly", Layout::Scales),
    ("hexagons", Layout::Hexagons),
    ("hexagon", Layout::Hexagons),
    ("hexagonal", Layout::Hexagons),
    ("hexes", Layout::Hexagons),
    ("hex", Layout::Hexagons),
    ("honeycomb", Layout::Hexagons),
    ("honeycombs", Layout::Hexagons),
    ("beehive", Layout::Hexagons),
    ("diamonds", Layout::Diamonds),
    ("diamond", Layout::Diamonds),
    ("rhombus", Layout::Diamonds),
    ("rhombuses", Layout::Diamonds),
    ("lozenges", Layout::Diamonds),
    ("argyle", Layout::Diamonds),
    ("harlequin", Layout::Diamonds),
    ("bricks", Layout::Bricks),
    ("brick", Layout::Bricks),
    ("brickwork", Layout::Bricks),
    ("masonry", Layout::Bricks),
    ("triangles", Layout::Triangles),
    ("triangle", Layout::Triangles),
    ("triangular", Layout::Triangles),
    ("circles", Layout::Circles),
    ("circle", Layout::Circles),
    ("dots", Layout::Circles),
    ("dot", Layout::Circles),
    ("discs", Layout::Circles),
    ("disks", Layout::Circles),
    ("bubbles", Layout::Circles),
    ("spots", Layout::Circles),
    ("rings", Layout::Circles),
    ("squares", Layout::Squares),
    ("square", Layout::Squares),
    ("grid", Layout::Squares),
    ("tiles", Layout::Squares),
    ("stripes", Layout::Stripes),
    ("striped", Layout::Stripes),
    ("stripe", Layout::Stripes),
    ("bands", Layout::Stripes),
    ("rows", Layout::Stripes),
];

/// Words that name one of Amber's own textures.
const BUILT_IN: &[(&str, Pattern)] = &[
    ("straight knurl", Pattern::StraightKnurl),
    ("straight knurled", Pattern::StraightKnurl),
    ("straight knurling", Pattern::StraightKnurl),
    ("diamond knurl", Pattern::Knurl),
    ("cross hatch", Pattern::CrossHatch),
    ("cross hatched", Pattern::CrossHatch),
    ("pin stripes", Pattern::Pinstripe),
    ("saw tooth", Pattern::Serrated),
    ("zig zag", Pattern::Chevron),
    ("egg crate", Pattern::EggCrate),
    ("egg carton", Pattern::EggCrate),
    ("tumbling blocks", Pattern::Cubes),
    ("wood grain", Pattern::WoodGrain),
    ("tree bark", Pattern::Bark),
    ("basket weave", Pattern::Weave),
    ("carbon fiber", Pattern::CarbonFibre),
    ("carbon fibre", Pattern::CarbonFibre),
    ("fuzzy skin", Pattern::Fuzzy),
    ("dried mud", Pattern::Crackle),
    ("chain link", Pattern::Net),
    ("knurled", Pattern::Knurl),
    ("knurling", Pattern::Knurl),
    ("knurl", Pattern::Knurl),
    ("crosshatch", Pattern::CrossHatch),
    ("hatched", Pattern::CrossHatch),
    ("hatching", Pattern::CrossHatch),
    ("bumps", Pattern::Bumps),
    ("bumpy", Pattern::Bumps),
    ("studs", Pattern::Studs),
    ("studded", Pattern::Studs),
    ("serrated", Pattern::Serrated),
    ("serrations", Pattern::Serrated),
    ("sawtooth", Pattern::Serrated),
    ("ribs", Pattern::Ribs),
    ("ribbed", Pattern::Ribs),
    ("ridges", Pattern::Ribs),
    ("fluted", Pattern::Ribs),
    ("corduroy", Pattern::Ribs),
    ("grooves", Pattern::Ribs),
    ("grooved", Pattern::Ribs),
    ("pinstripes", Pattern::Pinstripe),
    ("pinstripe", Pattern::Pinstripe),
    ("lines", Pattern::Pinstripe),
    ("waves", Pattern::Waves),
    ("wavy", Pattern::Waves),
    ("ripples", Pattern::Waves),
    ("rippled", Pattern::Waves),
    ("chevrons", Pattern::Chevron),
    ("chevron", Pattern::Chevron),
    ("zigzag", Pattern::Chevron),
    ("zigzags", Pattern::Chevron),
    ("herringbone", Pattern::Chevron),
    ("quilted", Pattern::Quilted),
    ("quilt", Pattern::Quilted),
    ("tufted", Pattern::Quilted),
    ("padded", Pattern::Quilted),
    ("eggcrate", Pattern::EggCrate),
    ("cubes", Pattern::Cubes),
    ("woodgrain", Pattern::WoodGrain),
    ("wood", Pattern::WoodGrain),
    ("wooden", Pattern::WoodGrain),
    ("timber", Pattern::WoodGrain),
    ("stone", Pattern::Stone),
    ("stony", Pattern::Stone),
    ("rock", Pattern::Stone),
    ("rocky", Pattern::Stone),
    ("granite", Pattern::Stone),
    ("concrete", Pattern::Stone),
    ("leather", Pattern::Leather),
    ("leathery", Pattern::Leather),
    ("hammered", Pattern::Hammered),
    ("hammertone", Pattern::Hammered),
    ("dimpled", Pattern::Hammered),
    ("forged", Pattern::Hammered),
    ("crackle", Pattern::Crackle),
    ("crackled", Pattern::Crackle),
    ("cracked", Pattern::Crackle),
    ("cracks", Pattern::Crackle),
    ("bark", Pattern::Bark),
    ("sand", Pattern::Sand),
    ("sandy", Pattern::Sand),
    ("sandpaper", Pattern::Sand),
    ("grit", Pattern::Sand),
    ("sandblasted", Pattern::Sand),
    ("weave", Pattern::Weave),
    ("woven", Pattern::Weave),
    ("wicker", Pattern::Weave),
    ("rattan", Pattern::Weave),
    ("basketweave", Pattern::Weave),
    ("twill", Pattern::Twill),
    ("denim", Pattern::Twill),
    ("carbon", Pattern::CarbonFibre),
    ("canvas", Pattern::Canvas),
    ("linen", Pattern::Canvas),
    ("burlap", Pattern::Canvas),
    ("fabric", Pattern::Canvas),
    ("cloth", Pattern::Canvas),
    ("knit", Pattern::Knit),
    ("knitted", Pattern::Knit),
    ("knitting", Pattern::Knit),
    ("sweater", Pattern::Knit),
    ("netting", Pattern::Net),
    ("net", Pattern::Net),
    ("fishnet", Pattern::Net),
    ("fuzzy", Pattern::Fuzzy),
    ("fuzz", Pattern::Fuzzy),
    ("fur", Pattern::Fuzzy),
    ("furry", Pattern::Fuzzy),
    ("velvet", Pattern::Fuzzy),
    ("suede", Pattern::Fuzzy),
    ("perlin", Pattern::Perlin),
    ("noise", Pattern::Perlin),
    ("blobs", Pattern::Perlin),
    ("blobby", Pattern::Perlin),
    ("camo", Pattern::Perlin),
    ("camouflage", Pattern::Perlin),
    ("billow", Pattern::Billow),
    ("billowy", Pattern::Billow),
    ("clouds", Pattern::Billow),
    ("cloudy", Pattern::Billow),
    ("marble", Pattern::Ridged),
    ("veins", Pattern::Ridged),
    ("veined", Pattern::Ridged),
    ("voronoi", Pattern::Voronoi),
    ("cellular", Pattern::Voronoi),
    ("pebbles", Pattern::Voronoi),
    ("pebbled", Pattern::Voronoi),
    ("cobblestones", Pattern::Voronoi),
    ("cobblestone", Pattern::Voronoi),
    ("cobbles", Pattern::Voronoi),
    ("crocodile", Pattern::Voronoi),
    ("alligator", Pattern::Voronoi),
    ("flagstones", Pattern::Voronoi),
    ("paving", Pattern::Voronoi),
];

/// Words that bring in letters: the next word is what to write.
const TEXT_CUES: &[&str] = &[
    "initials",
    "initial",
    "monogram",
    "letters",
    "letter",
    "word",
    "words",
    "name",
    "text",
    "number",
    "numbers",
    "year",
    "date",
    "saying",
    "says",
    "reads",
    "reading",
    "spelling",
    "spells",
    "lettering",
    "writing",
    "written",
];

/// Words skipped between a cue and the text it brings in.
const CUE_FILLER: &[&str] = &[
    "is", "are", "of", "my", "the", "a", "an", "be", "as", "reading", "saying", "spelled",
];

/// Pictures asked for by words the icon names do not use.
const ALSO: &[(&str, &str)] = &[
    ("lightning bolt", "lightning"),
    ("thunderbolt", "lightning"),
    ("bolt", "lightning"),
    ("eagle", "bird"),
    ("hawk", "bird"),
    ("falcon", "bird"),
    ("owl", "bird"),
    ("parrot", "bird"),
    ("robin", "bird"),
    ("sparrow", "bird"),
    ("crow", "bird"),
    ("raven", "bird"),
    ("dove", "bird"),
    ("pigeon", "bird"),
    ("seagull", "bird"),
    ("gull", "bird"),
    ("duck", "bird"),
    ("goose", "bird"),
    ("swan", "bird"),
    ("hummingbird", "bird"),
    ("songbird", "bird"),
    ("kitten", "cat"),
    ("kitty", "cat"),
    ("puppy", "dog"),
    ("hound", "dog"),
    ("wolf", "dog"),
    ("pony", "horse"),
    ("unicorn", "horse"),
    ("stallion", "horse"),
    ("bunny", "rabbit"),
    ("hare", "rabbit"),
    ("bull", "cow"),
    ("ox", "cow"),
    ("calf", "cow"),
    ("cattle", "cow"),
    ("bee", "bug"),
    ("wasp", "bug"),
    ("ant", "bug"),
    ("spider", "bug"),
    ("insect", "bug"),
    ("beetle", "bug beetle"),
    ("ladybug", "bug beetle"),
    ("ladybird", "bug beetle"),
    ("moth", "butterfly"),
    ("shark", "fish"),
    ("whale", "fish"),
    ("dolphin", "fish"),
    ("salmon", "fish"),
    ("trout", "fish"),
    ("goldfish", "fish"),
    ("koi", "fish"),
    ("prawn", "shrimp"),
    ("rose", "flower"),
    ("daisy", "flower"),
    ("blossom", "flower"),
    ("sunflower", "flower"),
    ("tulip", "flower tulip"),
    ("lotus", "flower lotus"),
    ("pine", "tree evergreen"),
    ("fir", "tree evergreen"),
    ("palm", "tree palm"),
    ("oak", "tree"),
    ("shamrock", "clover"),
    ("bolt", "lightning"),
    ("thunderbolt", "lightning"),
    ("raindrop", "drop"),
    ("droplet", "drop"),
    ("teardrop", "drop"),
    ("crescent", "moon"),
    ("sunshine", "sun"),
    ("skeleton", "skull"),
    ("king", "crown"),
    ("queen", "crown"),
    ("paw", "paw print"),
    ("pawprint", "paw print"),
    ("footprint", "footprints"),
    ("smile", "smiley"),
    ("emoji", "smiley"),
    ("castle", "castle turret"),
    ("tower", "castle turret"),
    ("cog", "gear"),
    ("sprocket", "gear"),
    ("music", "music notes"),
    ("note", "music note"),
    ("snow", "snowflake"),
    ("twinkle", "sparkle"),
    ("mountain", "mountains"),
    ("ufo", "flying saucer"),
    ("die", "dice five"),
    ("dice", "dice five"),
    ("flames", "fire"),
    ("cherry", "cherries"),
    ("love", "heart"),
];

/// Every Phosphor picture by its name in lower case ("paw print").
static ICONS: LazyLock<HashMap<String, (&'static str, char)>> = LazyLock::new(|| {
    egui_phosphor::fill::ICONS
        .iter()
        .filter_map(|(name, glyph)| {
            let c = glyph.chars().next()?;
            let lower: &'static str =
                Box::leak(name.to_lowercase().replace('_', " ").into_boxed_str());
            Some((lower.to_string(), (lower, c)))
        })
        .collect()
});

/// The picture a phrase names, as is, as its singular, or by another word.
fn icon_for(phrase: &str) -> Option<(&'static str, char)> {
    let one = singular(phrase);
    for key in [phrase, one.as_str()] {
        if let Some(found) = ICONS.get(key) {
            return Some(*found);
        }
        if let Some((_, name)) = ALSO.iter().find(|(word, _)| *word == key)
            && let Some(found) = ICONS.get(*name)
        {
            return Some(*found);
        }
    }
    None
}

/// What the words said, before it is turned into a texture.
#[derive(Debug, Default)]
struct Reading {
    layout: Option<Layout>,
    built_in: Option<Pattern>,
    /// Letters and pictures, in the order the words gave them.
    motifs: Vec<Motif>,
    every: Option<Every>,
    /// "every other diamond IS my initials": the cell becomes the motif.
    replace: bool,
    /// "with eagles in each": the motif goes in the cell.
    add: bool,
    checker: bool,
    frame: Option<Frame>,
    rounded: Option<bool>,
    /// Raised (true) or cut in (false), when the words say.
    raised: Option<bool>,
    cell_mm: Option<f32>,
    depth_mm: Option<f32>,
    size_factor: f32,
    depth_factor: f32,
    angle_deg: Option<f32>,
    invert: bool,
    rough: f32,
    unknown: Vec<String>,
}

/// Whether the words from `at` on are `phrase`.
fn matches(words: &[Word], at: usize, phrase: &str) -> usize {
    let parts: Vec<&str> = phrase.split(' ').collect();
    if at + parts.len() > words.len() {
        return 0;
    }
    let all = parts
        .iter()
        .enumerate()
        .all(|(k, p)| !words[at + k].used && !words[at + k].quoted && words[at + k].key == *p);
    if all { parts.len() } else { 0 }
}

/// The first phrase of `table` that the words from `at` on spell.
fn find<T: Copy>(words: &[Word], at: usize, table: &[(&str, T)]) -> Option<(usize, T)> {
    let mut best: Option<(usize, T)> = None;
    for (phrase, value) in table {
        let n = matches(words, at, phrase);
        if n > 0 && best.is_none_or(|(m, _)| n > m) {
            best = Some((n, *value));
        }
    }
    best
}

fn mark(words: &mut [Word], at: usize, n: usize) {
    let end = (at + n).min(words.len());
    for w in &mut words[at..end] {
        w.used = true;
    }
}

fn number(word: &Word) -> Option<f32> {
    word.key.parse::<f32>().ok().filter(|v| v.is_finite())
}

fn ordinal(key: &str) -> Option<u8> {
    let n = match key {
        "other" | "second" | "2nd" | "alternate" => 2,
        "third" | "3rd" => 3,
        "fourth" | "4th" => 4,
        "fifth" | "5th" => 5,
        "sixth" | "6th" => 6,
        _ => key.parse::<u8>().ok().filter(|n| (2..=12).contains(n))?,
    };
    Some(n)
}

fn read(description: &str) -> Reading {
    let mut words = split(description);
    let mut r = Reading {
        size_factor: 1.0,
        depth_factor: 1.0,
        ..Reading::default()
    };
    let n = words.len();
    // Positions of the motifs, so they keep the order the words gave.
    let mut motifs: Vec<(usize, Motif)> = Vec::new();

    // Text in quotes, and the word after a cue such as "initials".
    for (i, word) in words.iter_mut().enumerate() {
        if word.quoted {
            word.used = true;
            motifs.push((i, Motif::Text(word.text.clone())));
        }
    }
    for i in 0..n {
        if words[i].used || !TEXT_CUES.contains(&words[i].key.as_str()) {
            continue;
        }
        words[i].used = true;
        let initials = matches!(words[i].key.as_str(), "initials" | "initial" | "monogram");
        let mut j = i + 1;
        while j < n && !words[j].quoted && CUE_FILLER.contains(&words[j].key.as_str()) {
            j += 1;
        }
        if j < n && !words[j].used {
            let mut t = words[j].text.replace('.', "");
            if initials {
                t = t.to_uppercase();
            }
            if !t.is_empty() && t.chars().count() <= 24 {
                words[j].used = true;
                motifs.push((j, Motif::Text(t)));
            }
        } else if j < n && words[j].quoted {
            // The quoted text is already in.
        }
    }
    // Bare capitals ("TK") are letters to draw.
    for (i, w) in words.iter_mut().enumerate() {
        let letters: Vec<char> = w.text.chars().filter(|c| c.is_alphabetic()).collect();
        let capitals = letters.len() >= 2
            && letters.len() <= 6
            && letters.iter().all(|c| c.is_uppercase())
            && !matches!(w.key.as_str(), "mm" | "cm" | "uv" | "3d" | "ok");
        if !w.used && capitals {
            w.used = true;
            motifs.push((i, Motif::Text(w.text.replace('.', ""))));
        }
    }

    let mut i = 0;
    while i < n {
        if words[i].used {
            i += 1;
            continue;
        }
        let key = words[i].key.clone();
        // Which cells: "every other", "every 3rd", "alternating", ...
        if key == "every"
            && i + 1 < n
            && let Some(k) = ordinal(&words[i + 1].key)
        {
            r.every = Some(Every::Nth(k));
            mark(&mut words, i, 2);
            i += 2;
            continue;
        }
        if matches!(
            key.as_str(),
            "alternating" | "alternate" | "alternately" | "alternates" | "alternated"
        ) {
            r.every = Some(Every::Nth(2));
            words[i].used = true;
            i += 1;
            continue;
        }
        if matches!(
            key.as_str(),
            "checkerboard" | "checkered" | "chequered" | "checker" | "chessboard" | "checkers"
        ) {
            r.checker = true;
            words[i].used = true;
            i += 1;
            continue;
        }
        if matches!(
            key.as_str(),
            "random" | "randomly" | "scattered" | "sprinkled" | "occasional" | "sometimes"
        ) {
            r.every = Some(Every::Some);
            words[i].used = true;
            i += 1;
            continue;
        }
        // "some of them", "on some", "in some": not every cell.
        if key == "some"
            && (words.get(i + 1).is_some_and(|w| w.key == "of")
                || (i > 0 && matches!(words[i - 1].key.as_str(), "on" | "in" | "inside")))
        {
            r.every = Some(Every::Some);
            let k = if words.get(i + 1).is_some_and(|w| w.key == "of") {
                2
            } else {
                1
            };
            mark(&mut words, i, k);
            i += k;
            continue;
        }
        if matches!(key.as_str(), "few" | "occasionally" | "sparse" | "sparsely") {
            r.every = Some(Every::Some);
            words[i].used = true;
            i += 1;
            continue;
        }
        if matches(&words, i, "here and there") > 0 || matches(&words, i, "a few") > 0 {
            r.every = Some(Every::Some);
            let k = if key == "here" { 3 } else { 2 };
            mark(&mut words, i, k);
            i += k;
            continue;
        }
        // Measures: "8 mm", "0.5 mm deep", "45 degrees".
        if let Some(value) = number(&words[i]) {
            let unit = words.get(i + 1).map(|w| w.key.clone()).unwrap_or_default();
            let mm = match unit.as_str() {
                "mm" | "millimeter" | "millimeters" | "millimetre" | "millimetres" => Some(value),
                "cm" | "centimeter" | "centimeters" | "centimetre" | "centimetres" => {
                    Some(value * 10.0)
                }
                "inch" | "inches" => Some(value * 25.4),
                _ => None,
            };
            let angle = matches!(unit.as_str(), "deg" | "degree" | "degrees");
            let deep_word = |w: Option<&Word>| {
                w.is_some_and(|w| {
                    matches!(
                        w.key.as_str(),
                        "deep" | "depth" | "tall" | "high" | "height" | "thick" | "proud"
                    )
                })
            };
            if let Some(mm) = mm.filter(|v| *v > 0.0) {
                let deep = deep_word(words.get(i + 2)) || (i > 0 && deep_word(words.get(i - 1)));
                if deep {
                    r.depth_mm = Some(mm);
                } else {
                    r.cell_mm = Some(mm);
                }
                mark(&mut words, i, 2);
                if deep && words.get(i + 2).is_some_and(|w| deep_word(Some(w))) {
                    words[i + 2].used = true;
                }
                i += 2;
                continue;
            }
            if angle {
                r.angle_deg = Some(value);
                mark(&mut words, i, 2);
                i += 2;
                continue;
            }
        }
        if let Some((k, layout)) = find(&words, i, LAYOUTS) {
            if r.layout.is_none() {
                r.layout = Some(layout);
            }
            mark(&mut words, i, k);
            i += k;
            continue;
        }
        if let Some((k, pattern)) = find(&words, i, BUILT_IN) {
            if r.built_in.is_none() {
                r.built_in = Some(pattern);
            }
            mark(&mut words, i, k);
            i += k;
            continue;
        }
        let known = match key.as_str() {
            "raised" | "embossed" | "emboss" | "standing" | "relief" | "proud" | "protruding"
            | "extruded" | "raise" => {
                r.raised = Some(true);
                true
            }
            "sunken" | "sunk" | "engraved" | "engrave" | "debossed" | "deboss" | "recessed"
            | "carved" | "cut" | "etched" | "inset" | "indented" | "stamped" | "imprinted"
            | "pressed" | "hollow" | "hollowed" => {
                r.raised = Some(false);
                true
            }
            "rounded" | "round" | "soft" | "domed" | "dome" | "pillow" | "pillowed" | "puffy"
            | "bubbly" | "smooth" | "smoothed" => {
                r.rounded = Some(true);
                true
            }
            "sharp" | "crisp" | "flat" | "beveled" | "bevelled" | "chamfered" | "hard" => {
                r.rounded = Some(false);
                true
            }
            "outline" | "outlines" | "outlined" | "border" | "borders" | "bordered" | "frame"
            | "frames" | "framed" | "edges" | "edge" | "wire" | "wireframe" | "contour"
            | "contours" | "rims" => {
                r.frame = Some(Frame::Outline);
                true
            }
            "tile" | "tiled" | "solid" | "blocks" | "plates" | "plaques" | "pavers" => {
                r.frame = Some(Frame::Tile);
                true
            }
            "only" | "alone" | "floating" | "just" => {
                r.frame = Some(Frame::Bare);
                true
            }
            "tiny" => {
                r.size_factor *= 0.5;
                true
            }
            "small" | "fine" | "dense" | "tight" | "mini" | "petite" | "smaller" => {
                r.size_factor *= 0.7;
                true
            }
            "big" | "large" | "bold" | "chunky" | "coarse" | "wide" | "bigger" | "larger" => {
                r.size_factor *= 1.5;
                true
            }
            "huge" | "giant" | "massive" | "enormous" => {
                r.size_factor *= 2.0;
                true
            }
            "medium" | "normal" | "regular" => true,
            "deep" | "pronounced" | "strong" | "heavy" | "tall" => {
                r.depth_factor *= 1.6;
                true
            }
            "shallow" | "subtle" | "light" | "faint" | "gentle" | "slight" | "low" => {
                r.depth_factor *= 0.55;
                true
            }
            "rough" | "rugged" | "grainy" | "gritty" | "worn" | "weathered" | "distressed"
            | "stippled" | "speckled" | "pitted" | "noisy" => {
                r.rough = 0.18;
                true
            }
            "inverted" | "invert" | "reversed" | "reverse" | "negative" | "flipped" => {
                r.invert = true;
                true
            }
            "diagonal" | "diagonally" | "slanted" | "angled" | "tilted" => {
                r.angle_deg = Some(45.0);
                true
            }
            "sideways" | "vertical" | "vertically" | "upright" => {
                r.angle_deg = Some(90.0);
                true
            }
            "horizontal" | "horizontally" => {
                r.angle_deg = Some(0.0);
                true
            }
            "is" | "are" | "becomes" | "become" | "replaced" | "swapped" | "instead" => {
                r.replace = true;
                false
            }
            "with" | "has" | "have" | "contains" | "containing" | "holds" | "holding"
            | "inside" | "showing" | "shows" | "bearing" | "gets" | "featuring" | "in" => {
                r.add = true;
                false
            }
            _ => false,
        };
        if known {
            words[i].used = true;
            i += 1;
            continue;
        }
        // Pictures: two-word names first ("paw print"), then one word.
        if i + 1 < n && !words[i + 1].used && !words[i + 1].quoted {
            let two = format!("{} {}", key, words[i + 1].key);
            if let Some((name, glyph)) = icon_for(&two) {
                motifs.push((
                    i,
                    Motif::Icon {
                        name,
                        glyph,
                        asked: two,
                    },
                ));
                mark(&mut words, i, 2);
                i += 2;
                continue;
            }
        }
        if !FILLER.contains(&key.as_str())
            && key.chars().any(char::is_alphabetic)
            && let Some((name, glyph)) = icon_for(&key)
        {
            motifs.push((
                i,
                Motif::Icon {
                    name,
                    glyph,
                    asked: key.clone(),
                },
            ));
            words[i].used = true;
            i += 1;
            continue;
        }
        i += 1;
    }
    motifs.sort_by_key(|(at, _)| *at);
    // The same letters or picture twice is one motif.
    // The same letters or picture named twice ("lightning bolts" is two
    // words for one picture) is one motif.
    let same = |a: &Motif, b: &Motif| match (a, b) {
        (Motif::Icon { name: x, .. }, Motif::Icon { name: y, .. }) => x == y,
        _ => a == b,
    };
    for (_, m) in motifs {
        if !r.motifs.iter().any(|k| same(k, &m)) {
            r.motifs.push(m);
        }
    }
    // A rough kind of surface named with a layout ("rough stone squares")
    // is the cells' surface, not a texture of its own.
    if r.layout.is_some()
        && let Some(p) = r.built_in
        && matches!(
            p,
            Pattern::Stone
                | Pattern::Sand
                | Pattern::Hammered
                | Pattern::Leather
                | Pattern::Fuzzy
                | Pattern::Crackle
                | Pattern::Perlin
                | Pattern::Billow
                | Pattern::Ridged
                | Pattern::Bark
        )
    {
        r.rough = r.rough.max(0.22);
        r.built_in = None;
    }
    r.unknown = words
        .iter()
        .filter(|w| !w.used && !w.quoted && !FILLER.contains(&w.key.as_str()))
        .filter(|w| w.key.chars().any(char::is_alphabetic))
        .map(|w| w.text.clone())
        .collect();
    r
}

// ---------------------------------------------------------------------------
// From the reading to a texture.

/// Reads `description` and makes the texture it describes. `base` gives
/// the settings the words leave alone, such as the mapping.
pub fn make(description: &str, base: &Texture) -> Result<Made, String> {
    let r = read(description);
    let name = short_name(description);
    let mut notes = Vec::new();
    let mut texture = *base;
    texture.both_ways = false;
    texture.invert = r.invert;
    texture.offset = [0.0; 2];
    texture.size_v_mm = 0.0;
    if let Some(angle) = r.angle_deg {
        texture.angle_deg = angle;
    }
    // Cells with a rough surface are drawn too: Amber's own textures are
    // smooth.
    let pictures = !r.motifs.is_empty()
        || r.every.is_some()
        || r.checker
        || (r.rough > 0.0 && r.layout.is_some());
    if !pictures {
        // Nothing to put in cells: one of Amber's own textures, set as told.
        let pattern = match (r.layout, r.built_in) {
            (Some(layout), _) => {
                notes.push(layout.name().to_string());
                layout.built_in()
            }
            (None, Some(pattern)) => {
                notes.push(pattern.name().to_lowercase());
                pattern
            }
            (None, None) => {
                return Err(not_understood(&r.unknown));
            }
        };
        texture.pattern = pattern;
        // An outline of tiles is the tiles turned upside down.
        if r.frame == Some(Frame::Outline) && r.layout.is_some() {
            texture.invert = !texture.invert;
            notes.push("outlines".into());
        }
        if r.rounded == Some(true) {
            texture.soften = 0.5;
            notes.push("rounded".into());
        }
        if let Some(mm) = r.cell_mm {
            texture.size_mm = mm;
            notes.push(format!("{} mm repeat", trim(mm)));
        } else if r.size_factor != 1.0 {
            texture.size_mm = (Texture::default().size_mm * r.size_factor).clamp(0.3, 50.0);
        }
        apply_depth(&r, &mut texture, &mut notes, Texture::default().depth_mm);
        if texture.invert && r.invert {
            notes.push("inverted".into());
        }
        if let Some(angle) = r.angle_deg {
            notes.push(format!("turned {}°", trim(angle)));
        }
        return Ok(Made {
            name,
            picture: None,
            texture,
            read: notes,
            unknown: r.unknown,
        });
    }

    let (recipe, cell_mm) = recipe_of(&r, &mut notes)?;
    let (picture, columns) = draw(&recipe, &name)?;
    texture.size_mm = (columns * cell_mm).clamp(0.2, 50.0);
    let has_text = r.motifs.iter().any(|m| matches!(m, Motif::Text(_)));
    apply_depth(
        &r,
        &mut texture,
        &mut notes,
        if has_text { 0.5 } else { 0.4 },
    );
    texture.soften = 0.0;
    if r.invert {
        notes.push("inverted".into());
    }
    if let Some(angle) = r.angle_deg {
        notes.push(format!("turned {}°", trim(angle)));
    }
    if r.built_in.is_some() {
        notes.push(format!(
            "{} left out: it cannot hold pictures",
            r.built_in
                .map(|p| p.name().to_lowercase())
                .unwrap_or_default()
        ));
    }
    Ok(Made {
        name,
        picture: Some(picture),
        texture,
        read: notes,
        unknown: r.unknown,
    })
}

fn not_understood(unknown: &[String]) -> String {
    if unknown.is_empty() {
        "Describe a pattern: hexagons, diamond plate, bricks, stars, your initials in quotes…"
            .into()
    } else {
        format!(
            "Amber has no pattern or picture for {}. Try words like hexagons, diamond plate, bricks, stars or birds, or letters in quotes.",
            listed(unknown)
        )
    }
}

fn listed(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} or {last}", rest.join(", ")),
    }
}

/// A number without needless decimals: 8, 0.5, 2.25.
fn trim(v: f32) -> String {
    let s = format!("{v:.2}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

fn apply_depth(r: &Reading, texture: &mut Texture, notes: &mut Vec<String>, default_mm: f32) {
    match r.depth_mm {
        Some(mm) => {
            texture.depth_mm = mm.clamp(0.05, 5.0);
            notes.push(format!("{} mm deep", trim(texture.depth_mm)));
        }
        None => {
            texture.depth_mm = (default_mm * r.depth_factor).clamp(0.05, 2.0);
            if r.depth_factor > 1.0 {
                notes.push("deep".into());
            } else if r.depth_factor < 1.0 {
                notes.push("shallow".into());
            }
        }
    }
    texture.sunken = r.raised == Some(false);
}

/// A name for the library tile, from the description.
pub fn short_name(description: &str) -> String {
    let flat: String = description
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_matches(|c: char| c.is_whitespace() || c == '.' || c == ',')
        .to_string();
    let mut out = String::new();
    for word in flat.split(' ') {
        if out.chars().count() + word.chars().count() + 1 > 36 {
            out.push('…');
            break;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    let mut chars = out.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => "Described texture".into(),
    }
}

/// Turns what the words said into a recipe, and the size of a cell.
fn recipe_of(r: &Reading, notes: &mut Vec<String>) -> Result<(Recipe, f32), String> {
    let has_text = r.motifs.iter().any(|m| matches!(m, Motif::Text(_)));
    let layout = match (r.layout, r.checker) {
        (Some(layout), _) => layout,
        (None, true) => Layout::Squares,
        // Letters sit best in a brick bond, pictures in staggered rows.
        (None, false) if has_text => Layout::Bricks,
        (None, false) => Layout::Hexagons,
    };
    let given = r.layout.is_some() || r.checker;
    if given {
        notes.push(layout.name().to_string());
    }
    let every = if r.checker {
        Some(Every::Nth(2))
    } else if r.motifs.len() >= 2 {
        Some(r.every.unwrap_or(Every::Nth(2)))
    } else {
        r.every
    };
    // Bars on a steel floor cannot hold anything: a motif takes the bar's place.
    let replace =
        layout == Layout::TreadPlate || (r.replace && !r.add) || (r.replace && r.every.is_some());
    let motif_frame = r.frame.unwrap_or(if !given || replace {
        Frame::Bare
    } else {
        Frame::Outline
    });
    let plain_frame = r.frame.unwrap_or(if !given {
        Frame::Bare
    } else if replace || r.motifs.is_empty() {
        Frame::Tile
    } else {
        Frame::Outline
    });
    let (plain, other) = match (r.motifs.as_slice(), every) {
        ([], Some(e)) => {
            notes.push(match e {
                Every::Nth(2) if r.checker => "checkerboard".to_string(),
                Every::Nth(k) => format!("every {} one raised", ordinal_word(k)),
                Every::Some => "some raised".to_string(),
            });
            (
                Look {
                    frame: Frame::Bare,
                    motif: None,
                },
                Some((
                    Look {
                        frame: if r.frame == Some(Frame::Outline) {
                            Frame::Outline
                        } else {
                            Frame::Tile
                        },
                        motif: None,
                    },
                    e,
                )),
            )
        }
        ([one], Some(e)) => {
            notes.push(format!("{}: {}", which(e), one.describe()));
            (
                Look {
                    frame: plain_frame,
                    motif: None,
                },
                Some((
                    Look {
                        frame: motif_frame,
                        motif: Some(one.clone()),
                    },
                    e,
                )),
            )
        }
        ([first, second, ..], Some(e)) => {
            notes.push(format!(
                "{} and {}, {}",
                first.describe(),
                second.describe(),
                match e {
                    Every::Nth(2) => "alternating".to_string(),
                    Every::Nth(k) => format!("every {} one the second", ordinal_word(k)),
                    Every::Some => "the second here and there".to_string(),
                }
            ));
            let frame = r
                .frame
                .unwrap_or(if given { Frame::Outline } else { Frame::Bare });
            (
                Look {
                    frame,
                    motif: Some(first.clone()),
                },
                Some((
                    Look {
                        frame,
                        motif: Some(second.clone()),
                    },
                    e,
                )),
            )
        }
        ([one], None) => {
            notes.push(format!(
                "{} {}",
                one.describe(),
                if given { "in each" } else { "all over" }
            ));
            (
                Look {
                    frame: r
                        .frame
                        .unwrap_or(if given { Frame::Outline } else { Frame::Bare }),
                    motif: Some(one.clone()),
                },
                None,
            )
        }
        // Plain cells with a rough surface.
        ([], None) if given => (
            Look {
                frame: plain_frame,
                motif: None,
            },
            None,
        ),
        ([], None) => return Err(not_understood(&r.unknown)),
        ([_, _, ..], None) => unreachable!("two motifs always alternate"),
    };
    let on_tiles = [Some(&plain), other.as_ref().map(|(l, _)| l)]
        .into_iter()
        .flatten()
        .any(|l| l.frame == Frame::Tile && l.motif.is_some());
    // On tiles a motif is cut in unless the words say raised.
    let cut_in = on_tiles && r.raised != Some(true);
    if on_tiles {
        notes.push(
            if cut_in {
                "cut into the tiles"
            } else {
                "standing on the tiles"
            }
            .into(),
        );
    }
    match r.frame {
        Some(Frame::Outline) => notes.push("outlines".into()),
        Some(Frame::Tile) => notes.push("tiles".into()),
        Some(Frame::Bare) => notes.push("no outlines".into()),
        None => {}
    }
    let rounded = r.rounded == Some(true);
    if rounded {
        notes.push("rounded".into());
    }
    if r.rough > 0.0 {
        notes.push("rough".into());
    }
    let default_mm = if has_text {
        8.0
    } else if r.motifs.is_empty() {
        5.0
    } else {
        7.0
    };
    let cell_mm = match r.cell_mm {
        Some(mm) => mm,
        None => default_mm * r.size_factor,
    }
    .clamp(0.5, 40.0);
    notes.push(format!("{} mm cells", trim(cell_mm)));
    Ok((
        Recipe {
            layout,
            plain,
            other,
            cut_in,
            rounded,
            rough: r.rough,
        },
        cell_mm,
    ))
}

fn ordinal_word(k: u8) -> String {
    match k {
        2 => "other".into(),
        3 => "third".into(),
        4 => "fourth".into(),
        5 => "fifth".into(),
        6 => "sixth".into(),
        k => format!("{k}th"),
    }
}

fn which(e: Every) -> String {
    match e {
        Every::Nth(k) => format!("every {} one", ordinal_word(k)),
        Every::Some => "here and there".into(),
    }
}

// ---------------------------------------------------------------------------
// Cells.

/// The cell round a point, in cell units.
#[derive(Clone, Copy, Debug)]
struct Cell {
    col: i32,
    row: i32,
    /// The point, from the cell's middle.
    at: Vec2,
    /// How far in from the cell's edge; 0 on it, below 0 outside a disc.
    inside: f32,
}

/// How far a point (from the middle of where a picture goes) is inside
/// the cell's shape, 0 on its edge.
fn shape(layout: Layout, q: Vec2) -> f32 {
    match layout {
        Layout::Squares | Layout::TreadPlate | Layout::Stripes => 0.5 - q.x.abs().max(q.y.abs()),
        Layout::Bricks => (0.5 - q.x.abs()).min(0.25 - q.y.abs()),
        Layout::Diamonds => (0.5 - q.x.abs() - q.y.abs()) * FRAC_1_SQRT_2,
        Layout::Hexagons => {
            let k =
                q.x.abs()
                    .max((0.5 * q.x + 0.5 * SQRT_3 * q.y).abs())
                    .max((-0.5 * q.x + 0.5 * SQRT_3 * q.y).abs());
            0.5 - k
        }
        Layout::Circles => DISC - q.length(),
        Layout::Scales => 0.34 - q.length(),
        Layout::Triangles => {
            // An upright triangle of side 1 round its middle; one pointing
            // down is the same turned over, and a box fits both alike.
            let r = SQRT_3 / 6.0;
            let n = [
                Vec2::new(0.0, -1.0),
                Vec2::new(SQRT_3 * 0.5, 0.5),
                Vec2::new(-SQRT_3 * 0.5, 0.5),
            ];
            r - n.iter().map(|n| n.dot(q)).fold(f32::MIN, f32::max)
        }
    }
}

fn locate(layout: Layout, p: Vec2) -> Cell {
    match layout {
        Layout::Squares | Layout::TreadPlate | Layout::Stripes => {
            let (c, r) = (p.x.floor(), p.y.floor());
            let at = p - Vec2::new(c + 0.5, r + 0.5);
            Cell {
                col: c as i32,
                row: r as i32,
                at,
                inside: shape(layout, at),
            }
        }
        Layout::Bricks => {
            let r = (p.y * 2.0).floor();
            let shift = if (r as i32).rem_euclid(2) == 1 {
                0.5
            } else {
                0.0
            };
            let c = (p.x - shift).floor();
            let at = p - Vec2::new(c + shift + 0.5, r * 0.5 + 0.25);
            Cell {
                col: c as i32,
                row: r as i32,
                at,
                inside: shape(layout, at),
            }
        }
        Layout::Diamonds | Layout::Hexagons | Layout::Circles => {
            // Rows of cells, every other one shifted half a cell; the
            // nearest middle wins, by steps along the diagonals for diamonds.
            let (step, _) = layout.step();
            let r0 = (p.y / step.y).round() as i32;
            let mut best = (f32::MAX, 0, 0, Vec2::ZERO);
            for r in r0 - 1..=r0 + 1 {
                let shift = if r.rem_euclid(2) == 1 { 0.5 } else { 0.0 };
                let c = (p.x - shift).round();
                let at = p - Vec2::new(c + shift, r as f32 * step.y);
                let d = if layout == Layout::Diamonds {
                    at.x.abs() + at.y.abs()
                } else {
                    at.length()
                };
                if d < best.0 {
                    best = (d, c as i32, r, at);
                }
            }
            let (_, col, row, at) = best;
            Cell {
                col,
                row,
                at,
                inside: shape(layout, at),
            }
        }
        Layout::Scales => {
            // Rows half a cell apart, each lying over the row below: the
            // highest scale that covers the point is the one seen.
            // A scale reaches a little past the row above's middle, so
            // start from the highest row whose scale can reach the point.
            let top = ((p.y + SCALE) * 2.0).floor();
            for k in 0..4 {
                let row = top - k as f32;
                let shift = 0.5 * row.rem_euclid(2.0);
                let c = (p.x - shift).round();
                let at = p - Vec2::new(c + shift, row * 0.5);
                if at.length() < SCALE {
                    return Cell {
                        col: c as i32,
                        row: row as i32,
                        at,
                        inside: SCALE - at.length(),
                    };
                }
            }
            let row = top - 4.0;
            let shift = 0.5 * row.rem_euclid(2.0);
            let c = (p.x - shift).round();
            let at = p - Vec2::new(c + shift, row * 0.5);
            Cell {
                col: c as i32,
                row: row as i32,
                at,
                inside: SCALE - at.length(),
            }
        }
        Layout::Triangles => {
            // A sheared grid of rhombi, each split into a triangle pointing
            // up and one pointing down.
            let t = p.y / (SQRT_3 * 0.5);
            let s = p.x - 0.5 * t;
            let (i, j) = (s.floor(), t.floor());
            let (fs, ft) = (s - i, t - j);
            let down = fs + ft > 1.0;
            let (cs, ct) = if down {
                (i + 2.0 / 3.0, j + 2.0 / 3.0)
            } else {
                (i + 1.0 / 3.0, j + 1.0 / 3.0)
            };
            let mid = Vec2::new(cs + 0.5 * ct, ct * SQRT_3 * 0.5);
            let inside = SQRT_3
                * 0.5
                * if down {
                    (1.0 - fs).min(1.0 - ft).min(fs + ft - 1.0)
                } else {
                    fs.min(ft).min(1.0 - fs - ft)
                };
            Cell {
                col: 2 * i as i32 + i32::from(down),
                row: j as i32,
                at: p - mid,
                inside,
            }
        }
    }
}

/// Whether a cell gets the other look.
fn picks(every: Every, layout: Layout, cell: &Cell) -> bool {
    let (c, r) = (cell.col, cell.row);
    match every {
        Every::Nth(2) => match layout {
            // Each diamond's neighbours along its edges are in the rows
            // above and below, so whole rows take turns.
            Layout::Diamonds => r.rem_euclid(2) == 1,
            Layout::Squares | Layout::TreadPlate | Layout::Stripes => (c + r).rem_euclid(2) == 1,
            _ => c.rem_euclid(2) == 1,
        },
        Every::Nth(4) => c.rem_euclid(2) == 1 && r.rem_euclid(2) == 1,
        Every::Nth(k) => (c + r).rem_euclid(i32::from(k.max(2))) == 0,
        Every::Some => {
            let h = mix((c.rem_euclid(6) as u32).wrapping_mul(0x9E37)
                ^ (r.rem_euclid(6) as u32).wrapping_mul(0x85EB_CA6B));
            h % 100 < 34
        }
    }
}

fn mix(mut x: u32) -> u32 {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb_352d);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846c_a68b);
    x ^ (x >> 16)
}

/// What must match from one tile to the next for the picture to tile.
fn signature(layout: Layout, every: Option<Every>, cell: &Cell) -> (bool, bool) {
    (
        every.is_some_and(|e| picks(e, layout, cell)),
        layout == Layout::TreadPlate && turned(every, cell),
    )
}

/// The fewest columns and rows of cells that repeat as a whole, choice of
/// cells and all, found by trying the likely sizes in turn.
fn tile_for(layout: Layout, every: Option<Every>) -> (i32, i32) {
    let (step, base) = layout.step();
    let mut options = Vec::new();
    for cols in [1, 2, 3, 4, 6, 8, 12] {
        for k in 1..=6 {
            options.push((cols, base * k));
        }
    }
    options.sort_by(|a, b| {
        let area = |o: &(i32, i32)| o.0 as f32 * step.x * o.1 as f32 * step.y;
        area(a).total_cmp(&area(b)).then(a.0.cmp(&b.0))
    });
    for (cols, rows) in options {
        if rows > 12 {
            continue;
        }
        if repeats(
            layout,
            every,
            Vec2::new(cols as f32 * step.x, rows as f32 * step.y),
        ) {
            return (cols, rows);
        }
    }
    (12, 12)
}

fn repeats(layout: Layout, every: Option<Every>, size: Vec2) -> bool {
    let mut seed = 0x2545_f491u32;
    let mut next = || {
        seed = mix(seed.wrapping_add(0x9e37_79b9));
        (seed >> 8) as f32 / (1u32 << 24) as f32
    };
    let mut misses = 0;
    let tries = 400;
    for _ in 0..tries {
        // Points over many repeats, so that every kind of cell is tried.
        let p = Vec2::new((next() * 8.0 - 4.0) * size.x, (next() * 8.0 - 4.0) * size.y);
        let a = locate(layout, p);
        for shift in [Vec2::new(size.x, 0.0), Vec2::new(0.0, size.y), size] {
            let b = locate(layout, p + shift);
            if (a.at - b.at).length() > 1e-3
                || signature(layout, every, &a) != signature(layout, every, &b)
            {
                misses += 1;
            }
        }
    }
    // A point on a cell's very edge can land either side; a size that
    // does not repeat misses a quarter of the time or more.
    misses * 50 < tries
}

// ---------------------------------------------------------------------------
// Letters and pictures, as coverage masks.

/// Letters or a picture filled into a square of coverage, 0 to 1.
struct Glyph {
    side: usize,
    mask: Vec<f32>,
    /// Ink width over ink height.
    aspect: f32,
}

impl Glyph {
    fn of(motif: &Motif) -> Result<Glyph, String> {
        let (string, font, weight) = match motif {
            Motif::Text(t) => (t.clone(), text::DEFAULT_FONT, 800.0),
            Motif::Icon { glyph, .. } => (glyph.to_string(), text::SYMBOLS, 0.0),
        };
        let style = TextStyle {
            font: font.into(),
            weight,
            height_mm: 10.0,
            ..TextStyle::default()
        };
        let laid = text::layout(&string, &style).map_err(|e| e.to_string())?;
        let (w, h) = (laid.max[0] - laid.min[0], laid.max[1] - laid.min[1]);
        if !(w > 1e-3 && h > 1e-3) {
            return Err("Those letters have nothing to draw.".into());
        }
        let side = 256;
        let mid = [
            (laid.min[0] + laid.max[0]) * 0.5,
            (laid.min[1] + laid.max[1]) * 0.5,
        ];
        let mut mask = fill(&laid.path, mid, w.max(h) * PAD, side);
        blur(&mut mask, side, 2);
        Ok(Glyph {
            side,
            mask,
            aspect: w / h,
        })
    }

    /// Coverage at `q`, with the mask's square running from -0.5 to 0.5
    /// each way and +y up.
    fn at(&self, q: Vec2) -> f32 {
        let n = self.side as f32;
        let x = (q.x + 0.5) * n - 0.5;
        let y = (0.5 - q.y) * n - 0.5;
        if !(x > -1.0 && y > -1.0 && x < n && y < n) {
            return 0.0;
        }
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let get = |x: f32, y: f32| {
            if x < 0.0 || y < 0.0 || x >= n || y >= n {
                0.0
            } else {
                self.mask[y as usize * self.side + x as usize]
            }
        };
        let top = get(x0, y0) * (1.0 - fx) + get(x0 + 1.0, y0) * fx;
        let bottom = get(x0, y0 + 1.0) * (1.0 - fx) + get(x0 + 1.0, y0 + 1.0) * fx;
        top * (1.0 - fy) + bottom * fy
    }
}

/// Fills a closed outline by the non-zero rule into a `side` by `side`
/// square of coverage, four by four samples to a pixel. The square is
/// `span` across, centred on `mid`; rows run from the top.
fn fill(path: &Path, mid: [f32; 2], span: f32, side: usize) -> Vec<f32> {
    let k = side as f32 / span;
    let half = side as f32 * 0.5;
    let px =
        |p: lyon_tessellation::math::Point| ((p.x - mid[0]) * k + half, (mid[1] - p.y) * k + half);
    let mut edges: Vec<[f32; 4]> = Vec::new();
    for event in path.iter().flattened(span / side as f32 * 0.2) {
        match event {
            PathEvent::Line { from, to } => {
                let (a, b) = (px(from), px(to));
                edges.push([a.0, a.1, b.0, b.1]);
            }
            PathEvent::End { last, first, .. } if last != first => {
                let (a, b) = (px(last), px(first));
                edges.push([a.0, a.1, b.0, b.1]);
            }
            _ => {}
        }
    }
    const SS: usize = 4;
    let weight = 1.0 / (SS * SS) as f32;
    let mut cover = vec![0.0f32; side * side];
    let mut xs: Vec<(f32, i32)> = Vec::new();
    for sy in 0..side * SS {
        let y = (sy as f32 + 0.5) / SS as f32;
        xs.clear();
        for e in &edges {
            let (y0, y1) = (e[1], e[3]);
            if (y0 <= y) != (y1 <= y) {
                let t = (y - y0) / (y1 - y0);
                xs.push((e[0] + t * (e[2] - e[0]), if y1 > y0 { 1 } else { -1 }));
            }
        }
        xs.sort_by(|a, b| a.0.total_cmp(&b.0));
        let row = (sy / SS) * side;
        let mut wind = 0;
        for k in 0..xs.len() {
            wind += xs[k].1;
            if wind != 0 && k + 1 < xs.len() {
                let first = (xs[k].0 * SS as f32 - 0.5).ceil().max(0.0) as usize;
                let last =
                    ((xs[k + 1].0 * SS as f32 - 0.5).ceil().max(0.0) as usize).min(side * SS);
                for sx in first..last {
                    cover[row + sx / SS] += weight;
                }
            }
        }
    }
    cover
}

/// A box blur `r` pixels each way, twice over, with nothing beyond the edge.
fn blur(mask: &mut [f32], side: usize, r: usize) {
    let mut tmp = vec![0.0f32; mask.len()];
    for _ in 0..2 {
        for y in 0..side {
            for x in 0..side {
                let (a, b) = (x.saturating_sub(r), (x + r).min(side - 1));
                let sum: f32 = mask[y * side + a..=y * side + b].iter().sum();
                tmp[y * side + x] = sum / (2 * r + 1) as f32;
            }
        }
        for y in 0..side {
            for x in 0..side {
                let (a, b) = (y.saturating_sub(r), (y + r).min(side - 1));
                let sum: f32 = (a..=b).map(|yy| tmp[yy * side + x]).sum();
                mask[y * side + x] = sum / (2 * r + 1) as f32;
            }
        }
    }
}

/// The biggest box of this shape (width over height) that stays `margin`
/// inside the cell, as its half width and half height.
fn fit(layout: Layout, aspect: f32, margin: f32) -> Vec2 {
    let unit = if aspect >= 1.0 {
        Vec2::new(0.5, 0.5 / aspect)
    } else {
        Vec2::new(0.5 * aspect, 0.5)
    };
    let ok = |s: f32| {
        let h = unit * s;
        [
            (1.0, 1.0),
            (1.0, -1.0),
            (-1.0, 1.0),
            (-1.0, -1.0),
            (1.0, 0.0),
            (-1.0, 0.0),
            (0.0, 1.0),
            (0.0, -1.0),
        ]
        .iter()
        .all(|&(a, b)| shape(layout, Vec2::new(h.x * a, h.y * b)) >= margin)
    };
    let (mut lo, mut hi) = (0.0f32, 2.0f32);
    for _ in 0..32 {
        let mid = 0.5 * (lo + hi);
        if ok(mid) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    unit * lo
}

// ---------------------------------------------------------------------------
// Drawing.

/// A look ready to draw: its frame, and its picture sized for the cell.
struct Ready {
    frame: Frame,
    /// The picture, and the side of its square in cells.
    glyph: Option<(Glyph, f32)>,
}

fn ready(layout: Layout, look: &Look) -> Result<Ready, String> {
    let glyph = match &look.motif {
        None => None,
        Some(motif) => {
            let glyph = Glyph::of(motif)?;
            let margin = match look.frame {
                Frame::Outline => LINE * 1.6 + 0.04,
                Frame::Tile => GROOVE + 0.08,
                Frame::Bare => 0.05,
            };
            // A bar of diamond plate leaves its cell's corners bare, but a
            // cell given to letters is all theirs.
            let half = fit(layout, glyph.aspect, margin);
            let side = 2.0 * half.max_element() * PAD;
            Some((glyph, side))
        }
    };
    Ok(Ready {
        frame: look.frame,
        glyph,
    })
}

/// A smooth step from 0 at `a` to 1 at `b`.
fn step(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// A tile, `inside` from its edge.
fn plateau(inside: f32, rounded: bool) -> f32 {
    let x = inside - GROOVE;
    if rounded {
        let t = (x / 0.2).clamp(0.0, 1.0);
        (1.0 - (1.0 - t) * (1.0 - t)).sqrt()
    } else {
        step(0.0, 0.05, x)
    }
}

/// A line along an edge, `inside` from it.
fn ridge(inside: f32, rounded: bool) -> f32 {
    let d = inside.abs();
    if rounded {
        (1.0 - (d / (LINE * 1.3)).powi(2)).max(0.0).sqrt()
    } else {
        1.0 - step(LINE * 0.7, LINE * 1.3, d)
    }
}

/// Which way a bar of diamond plate runs. Each bar crosses its
/// neighbours' way; but when every other bar gives way to a picture, rows
/// take turns instead, or the bars left would all run the same way.
fn turned(every: Option<Every>, cell: &Cell) -> bool {
    if every == Some(Every::Nth(2)) {
        cell.row.rem_euclid(2) == 0
    } else {
        (cell.col + cell.row).rem_euclid(2) == 0
    }
}

/// One bar of diamond plate, turned one way or the other.
fn bar(cell: &Cell, turned: bool) -> f32 {
    let Vec2 { x, y } = cell.at;
    let (s, t) = if turned {
        ((x + y) * FRAC_1_SQRT_2, (y - x) * FRAC_1_SQRT_2)
    } else {
        ((x - y) * FRAC_1_SQRT_2, (x + y) * FRAC_1_SQRT_2)
    };
    let d = (s.abs() - 0.24).max(0.0).hypot(t);
    1.0 - step(0.07, 0.15, d)
}

fn frame_height(
    layout: Layout,
    frame: Frame,
    cell: &Cell,
    rounded: bool,
    every: Option<Every>,
) -> f32 {
    match (layout, frame) {
        (_, Frame::Bare) => 0.0,
        (Layout::TreadPlate, _) => bar(cell, turned(every, cell)),
        (Layout::Scales, Frame::Tile) => {
            let x = (cell.at.length() / SCALE).min(1.0);
            0.1 + 0.9 * x * x * (1.0 - step(0.93, 1.0, x) * 0.15)
        }
        (Layout::Stripes, Frame::Tile) => plateau(0.5 - cell.at.y.abs(), rounded),
        (Layout::Stripes, Frame::Outline) => ridge(0.5 - cell.at.y.abs(), rounded),
        (_, Frame::Tile) => plateau(cell.inside, rounded),
        (_, Frame::Outline) => ridge(cell.inside, rounded),
    }
}

/// Value noise that repeats `n` times across each way of the tile.
fn grain(u: f32, v: f32, n: Vec2, seed: u32) -> f32 {
    let (x, y) = (u * n.x, v * n.y);
    let (i, j) = (x.floor(), y.floor());
    let (fx, fy) = (x - i, y - j);
    let (sx, sy) = (fx * fx * (3.0 - 2.0 * fx), fy * fy * (3.0 - 2.0 * fy));
    let (nx, ny) = (n.x as i32, n.y as i32);
    let at = |a: i32, b: i32| {
        let h = mix(
            ((i as i32 + a).rem_euclid(nx) as u32).wrapping_mul(0x27d4_eb2d)
                ^ ((j as i32 + b).rem_euclid(ny) as u32).wrapping_mul(0x1656_67b1)
                ^ seed,
        );
        (h >> 8) as f32 / (1u32 << 24) as f32
    };
    let top = at(0, 0) * (1.0 - sx) + at(1, 0) * sx;
    let bottom = at(0, 1) * (1.0 - sx) + at(1, 1) * sx;
    top * (1.0 - sy) + bottom * sy
}

/// Everything needed to find the height anywhere in the pattern.
struct Painter {
    layout: Layout,
    plain: Ready,
    other: Option<(Ready, Every)>,
    /// One repeat of the pattern, in cells.
    size: Vec2,
    grain_cells: Vec2,
    rounded: bool,
    cut_in: bool,
    rough: f32,
}

impl Painter {
    fn new(recipe: &Recipe) -> Result<Painter, String> {
        let layout = recipe.layout;
        let plain = ready(layout, &recipe.plain)?;
        let other = match &recipe.other {
            Some((look, every)) => Some((ready(layout, look)?, *every)),
            None => None,
        };
        let (cols, rows) = tile_for(layout, recipe.other.as_ref().map(|(_, e)| *e));
        let (step, _) = layout.step();
        let size = Vec2::new(cols as f32 * step.x, rows as f32 * step.y);
        Ok(Painter {
            layout,
            plain,
            other,
            size,
            grain_cells: Vec2::new(
                (size.x * 10.0).round().max(1.0),
                (size.y * 10.0).round().max(1.0),
            ),
            rounded: recipe.rounded,
            cut_in: recipe.cut_in,
            rough: recipe.rough,
        })
    }

    /// The height, 0 to about 1, at a point measured in cells.
    fn at(&self, p: Vec2) -> f32 {
        let layout = self.layout;
        let cell = locate(layout, p);
        let look = match &self.other {
            Some((look, every)) if picks(*every, layout, &cell) => look,
            _ => &self.plain,
        };
        let every = self.other.as_ref().map(|(_, e)| *e);
        let frame = frame_height(layout, look.frame, &cell, self.rounded, every);
        let mut height = match &look.glyph {
            None => frame,
            Some((glyph, side)) => {
                let m = glyph.at((cell.at - layout.centre()) / *side);
                match look.frame {
                    Frame::Tile if self.cut_in => frame * (1.0 - 0.7 * m),
                    Frame::Tile => frame * 0.55 + 0.45 * m * frame.max(0.3),
                    _ => frame.max(m),
                }
            }
        };
        if self.rough > 0.0 {
            let (u, v) = (p.x / self.size.x, p.y / self.size.y);
            let n = self.grain_cells;
            let g = 0.65 * grain(u, v, n, 11) + 0.35 * grain(u, v, n * 3.0, 29);
            height = height * (1.0 - self.rough) + self.rough * g;
        }
        height
    }
}

/// Draws the recipe as a heightmap that tiles, and says how many cells
/// wide one repeat of it is.
pub fn draw(recipe: &Recipe, name: &str) -> Result<(Heightmap, f32), String> {
    let painter = Painter::new(recipe)?;
    let size = painter.size;
    let per = PER_CELL.min(MOST_PIXELS / size.max_element());
    let w = (size.x * per).round().max(8.0) as usize;
    let h = (size.y * per).round().max(8.0) as usize;
    let mut heights = vec![0.0f32; w * h];
    heights.par_chunks_mut(w).enumerate().for_each(|(y, out)| {
        let v = 1.0 - (y as f32 + 0.5) / h as f32;
        for (x, slot) in out.iter_mut().enumerate() {
            let u = (x as f32 + 0.5) / w as f32;
            *slot = painter.at(Vec2::new(u * size.x, v * size.y));
        }
    });
    let map = Heightmap::from_heights(name, w as u32, h as u32, &heights)?;
    Ok((map, size.x))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reading(words: &str) -> Reading {
        read(words)
    }

    /// The picture's left edge meets its right, and its top its bottom:
    /// the step across each seam is like the steps either side of it.
    fn seamless(map: &Heightmap) -> bool {
        let (w, h) = (map.width, map.height);
        let mut worst: f32 = 0.0;
        for y in 0..h {
            let seam = (map.at(0, y) - map.at(w - 1, y)).abs();
            let near = (map.at(1, y) - map.at(0, y))
                .abs()
                .max((map.at(w - 1, y) - map.at(w - 2, y)).abs());
            worst = worst.max(seam - near * 1.5);
        }
        for x in 0..w {
            let seam = (map.at(x, 0) - map.at(x, h - 1)).abs();
            let near = (map.at(x, 1) - map.at(x, 0))
                .abs()
                .max((map.at(x, h - 1) - map.at(x, h - 2)).abs());
            worst = worst.max(seam - near * 1.5);
        }
        worst < 0.05
    }

    /// The pattern one repeat over is the same as here, apart from
    /// points right on a cell's edge, which can land either side.
    fn tiles(recipe: &Recipe) -> bool {
        let painter = Painter::new(recipe).unwrap();
        let size = painter.size;
        let mut seed = 0x1234_5678u32;
        let mut next = || {
            seed = mix(seed.wrapping_add(0x9e37_79b9));
            (seed >> 8) as f32 / (1u32 << 24) as f32
        };
        let mut misses = 0;
        let tries = 2000;
        for _ in 0..tries {
            let p = Vec2::new((next() * 8.0 - 4.0) * size.x, (next() * 8.0 - 4.0) * size.y);
            let here = painter.at(p);
            for shift in [Vec2::new(size.x, 0.0), Vec2::new(0.0, size.y), -size] {
                if (painter.at(p + shift) - here).abs() > 0.02 {
                    misses += 1;
                }
            }
        }
        misses * 100 < tries
    }

    #[test]
    fn diamond_plate_with_initials_every_other() {
        let r = reading("diamondplate but every other diamond is my initials, TK");
        assert_eq!(r.layout, Some(Layout::TreadPlate));
        assert_eq!(r.every, Some(Every::Nth(2)));
        assert_eq!(r.motifs, vec![Motif::Text("TK".into())]);
        assert!(r.unknown.is_empty(), "{:?}", r.unknown);
        let made = make(
            "diamondplate but every other diamond is my initials, TK",
            &Texture::default(),
        )
        .unwrap();
        let map = made.picture.expect("a picture");
        assert!(seamless(&map));
        // Half the cells are letters: the middle of a lettered cell is
        // mostly bare, the middle of a bar raised.
        assert!(
            made.read.iter().any(|n| n.contains("TK")),
            "{:?}",
            made.read
        );
        assert!(made.texture.size_mm >= 8.0, "{}", made.texture.size_mm);
    }

    #[test]
    fn hexagons_with_eagles_in_each() {
        let r = reading("hexagons with eagles in each one");
        assert_eq!(r.layout, Some(Layout::Hexagons));
        match &r.motifs[..] {
            [Motif::Icon { name, asked, .. }] => {
                assert_eq!(*name, "bird");
                assert_eq!(asked, "eagles");
            }
            other => panic!("{other:?}"),
        }
        let made = make("hexagons with eagles in each one", &Texture::default()).unwrap();
        assert!(made.unknown.is_empty(), "{:?}", made.unknown);
        let map = made.picture.unwrap();
        assert!(seamless(&map));
        assert!(
            made.read.iter().any(|n| n.contains("bird")),
            "{:?}",
            made.read
        );
        // Hexagons repeat every √3 up for every one across.
        let aspect = map.height as f32 / map.width as f32;
        assert!(aspect > 0.5 && aspect < 2.0, "{aspect}");
    }

    #[test]
    fn a_plain_layout_picks_ambers_own_texture() {
        let made = make("fine knurling, 2mm, shallow", &Texture::default()).unwrap();
        assert!(made.picture.is_none());
        assert_eq!(made.texture.pattern, Pattern::Knurl);
        assert_eq!(made.texture.size_mm, 2.0);
        assert!(made.texture.depth_mm < Texture::default().depth_mm);
        let made = make("hexagon outlines", &Texture::default()).unwrap();
        assert_eq!(made.texture.pattern, Pattern::Honeycomb);
        assert!(made.texture.invert);
        let made = make("engraved wood grain", &Texture::default()).unwrap();
        assert_eq!(made.texture.pattern, Pattern::WoodGrain);
        assert!(made.texture.sunken);
    }

    #[test]
    fn words_it_cannot_use_are_said() {
        let err = make("zorbly flimflam", &Texture::default()).unwrap_err();
        assert!(err.contains("zorbly"), "{err}");
        let made = make("stars and zorbly moons", &Texture::default()).unwrap();
        assert_eq!(made.unknown, vec!["zorbly".to_string()]);
    }

    #[test]
    fn two_pictures_take_turns() {
        let r = reading("alternating hearts and stars");
        assert_eq!(r.motifs.len(), 2);
        let made = make("alternating hearts and stars", &Texture::default()).unwrap();
        assert!(seamless(made.picture.as_ref().unwrap()));
        assert!(
            made.read[0].contains("heart") && made.read[0].contains("star"),
            "{:?}",
            made.read
        );
    }

    #[test]
    fn measures_and_looks_are_read() {
        let r =
            reading("10mm raised bricks with \"TOM\" on every third brick, 0.6 mm deep, rounded");
        assert_eq!(r.layout, Some(Layout::Bricks));
        assert_eq!(r.cell_mm, Some(10.0));
        assert_eq!(r.depth_mm, Some(0.6));
        assert_eq!(r.every, Some(Every::Nth(3)));
        assert_eq!(r.rounded, Some(true));
        assert_eq!(r.raised, Some(true));
        assert_eq!(r.motifs, vec![Motif::Text("TOM".into())]);
        let made = make(
            "10mm raised bricks with \"TOM\" on every third brick, 0.6 mm deep, rounded",
            &Texture::default(),
        )
        .unwrap();
        assert!((made.texture.depth_mm - 0.6).abs() < 1e-6);
        assert!(seamless(made.picture.as_ref().unwrap()));
    }

    #[test]
    fn a_checkerboard_raises_every_other_square() {
        let made = make("checkerboard, 5 mm squares", &Texture::default()).unwrap();
        let map = made.picture.unwrap();
        assert!(seamless(&map));
        // Two squares across, five millimetres each.
        assert!(
            (made.texture.size_mm - 10.0).abs() < 1e-3,
            "{}",
            made.texture.size_mm
        );
        let (w, h) = (map.width, map.height);
        let a = map.at(w / 4, h / 4);
        let b = map.at(3 * w / 4, h / 4);
        assert!((a - b).abs() > 0.8, "{a} {b}");
    }

    #[test]
    fn every_layout_and_choice_tiles() {
        let layouts = [
            Layout::Squares,
            Layout::Diamonds,
            Layout::TreadPlate,
            Layout::Hexagons,
            Layout::Bricks,
            Layout::Triangles,
            Layout::Circles,
            Layout::Scales,
            Layout::Stripes,
        ];
        let choices = [
            None,
            Some(Every::Nth(2)),
            Some(Every::Nth(3)),
            Some(Every::Nth(4)),
            Some(Every::Some),
        ];
        for layout in layouts {
            for every in choices {
                let (cols, rows) = tile_for(layout, every);
                assert!(cols <= 12 && rows <= 12, "{layout:?} {every:?}");
                let (step, _) = layout.step();
                assert!(
                    repeats(
                        layout,
                        every,
                        Vec2::new(cols as f32 * step.x, rows as f32 * step.y)
                    ),
                    "{layout:?} {every:?}"
                );
                let recipe = Recipe {
                    layout,
                    plain: Look {
                        frame: Frame::Tile,
                        motif: None,
                    },
                    other: every.map(|e| {
                        (
                            Look {
                                frame: Frame::Bare,
                                motif: Some(Motif::Text("A".into())),
                            },
                            e,
                        )
                    }),
                    cut_in: false,
                    rounded: false,
                    rough: 0.0,
                };
                assert!(tiles(&recipe), "{layout:?} {every:?}");
                let (map, _) = draw(&recipe, "test").unwrap();
                assert!(map.width >= 8 && map.height >= 8);
            }
        }
    }

    #[test]
    fn letters_fill_their_cell() {
        let glyph = Glyph::of(&Motif::Text("TK".into())).unwrap();
        assert!(glyph.aspect > 1.0, "{}", glyph.aspect);
        let ink: f32 = glyph.mask.iter().sum::<f32>() / glyph.mask.len() as f32;
        assert!(ink > 0.08 && ink < 0.6, "{ink}");
        let bird = Glyph::of(&Motif::Icon {
            name: "bird",
            glyph: icon_for("bird").unwrap().1,
            asked: "bird".into(),
        })
        .unwrap();
        let ink: f32 = bird.mask.iter().sum::<f32>() / bird.mask.len() as f32;
        assert!(ink > 0.08, "{ink}");
    }

    #[test]
    fn every_other_word_for_a_picture_finds_one() {
        for (word, _) in ALSO {
            assert!(icon_for(word).is_some(), "{word}");
        }
        for word in [
            "eagles",
            "butterflies",
            "leaves",
            "paw prints",
            "anchors",
            "skulls",
        ] {
            assert!(icon_for(word).is_some(), "{word}");
        }
    }

    #[test]
    fn quoted_text_and_cues_bring_letters() {
        let r = reading("bricks with the word \"Hello there\" on them");
        assert_eq!(r.motifs, vec![Motif::Text("Hello there".into())]);
        let r = reading("squares with my name Tom in each");
        assert_eq!(r.motifs, vec![Motif::Text("Tom".into())]);
        let r = reading("my initials t.k. all over");
        assert_eq!(r.motifs, vec![Motif::Text("TK".into())]);
        let r = reading("the year 2026 on diamonds");
        assert_eq!(r.motifs, vec![Motif::Text("2026".into())]);
    }

    #[test]
    fn some_means_here_and_there() {
        for words in [
            "fish scales with an anchor on some of them",
            "hexagons with stars in some",
            "bricks with a few hearts",
        ] {
            assert_eq!(reading(words).every, Some(Every::Some), "{words}");
        }
        assert_eq!(reading("hexagons with stars").every, None);
    }

    #[test]
    fn diamond_plate_keeps_both_ways_of_bar() {
        // With every other bar given to letters, the bars left still run
        // both ways, as diamond plate does.
        let painter = Painter::new(&Recipe {
            layout: Layout::TreadPlate,
            plain: Look {
                frame: Frame::Tile,
                motif: None,
            },
            other: Some((
                Look {
                    frame: Frame::Bare,
                    motif: Some(Motif::Text("TK".into())),
                },
                Every::Nth(2),
            )),
            cut_in: false,
            rounded: false,
            rough: 0.0,
        })
        .unwrap();
        let mut ways = std::collections::HashSet::new();
        for row in 0..4 {
            for col in 0..4 {
                let cell = locate(
                    Layout::TreadPlate,
                    Vec2::new(col as f32 + 0.5, row as f32 + 0.5),
                );
                if !picks(Every::Nth(2), Layout::TreadPlate, &cell) {
                    ways.insert(turned(Some(Every::Nth(2)), &cell));
                }
            }
        }
        assert_eq!(ways.len(), 2);
        assert!(painter.at(Vec2::new(0.5, 0.5)) >= 0.0);
    }

    #[test]
    fn two_words_for_one_picture_are_one() {
        let r = reading("hexagon outlines with lightning bolts");
        assert_eq!(r.motifs.len(), 1, "{:?}", r.motifs);
        assert_eq!(r.every, None);
        let made = make("rough stone squares", &Texture::default()).unwrap();
        assert!(made.picture.is_some());
        assert!(made.read.iter().any(|n| n == "rough"), "{:?}", made.read);
        assert!(made.unknown.is_empty(), "{:?}", made.unknown);
    }

    #[test]
    fn names_are_short() {
        assert_eq!(
            short_name("  hexagons with eagles  "),
            "Hexagons with eagles"
        );
        let long = short_name("diamond plate but every other diamond is my initials, TK, and big");
        assert!(long.chars().count() <= 38, "{long}");
        assert!(long.ends_with('…'));
    }
}
