//! Text for the Text tool: fonts, shaping, and glyph outlines in millimetres.
//!
//! Text is shaped (kerning, ligatures, joined and right-to-left scripts) and
//! then drawn from the font's own outlines, so letters come out exactly as
//! the font designer drew them at any size. Seven open fonts ship inside
//! the app; the system's fonts and any font file can be used too.

use lyon_tessellation::math::point;
use lyon_tessellation::path::Path;
use serde::{Deserialize, Serialize};
use skrifa::instance::{Location, Size};
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::{FontRef, GlyphId, MetadataProvider};
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path as FsPath, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

/// Fonts that ship with Amber, all under the SIL Open Font License.
pub const BUNDLED: &[(&str, &[u8])] = &[
    (
        "Montserrat",
        include_bytes!("../assets/fonts/Montserrat.ttf"),
    ),
    ("Oswald", include_bytes!("../assets/fonts/Oswald.ttf")),
    (
        "Bebas Neue",
        include_bytes!("../assets/fonts/BebasNeue.ttf"),
    ),
    (
        "Black Ops One",
        include_bytes!("../assets/fonts/BlackOpsOne.ttf"),
    ),
    (
        "Allerta Stencil",
        include_bytes!("../assets/fonts/AllertaStencil.ttf"),
    ),
    (
        "Dancing Script",
        include_bytes!("../assets/fonts/DancingScript.ttf"),
    ),
    (
        "JetBrains Mono",
        include_bytes!("../assets/fonts/JetBrainsMono.ttf"),
    ),
];

pub const DEFAULT_FONT: &str = "Montserrat";

/// The Phosphor icons as solid shapes (MIT licence), drawn like letters:
/// birds, stars, anchors and the rest, for textures made from words.
pub const SYMBOLS: &str = "Phosphor Fill";

/// Where the text block sits on its anchor, left to right.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Align {
    Left,
    #[default]
    Center,
    Right,
}

/// How the letters look, independent of where they go.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TextStyle {
    /// A bundled family name, or a font file path with `#index` for one face
    /// of a collection.
    pub font: String,
    /// Weight on the font's `wght` axis, 100 to 900. Zero is the font's own.
    #[serde(default)]
    pub weight: f32,
    /// Height of a capital letter.
    pub height_mm: f32,
    /// Extra room between letters. Negative tightens.
    #[serde(default)]
    pub spacing_mm: f32,
    /// Distance between lines as a multiple of the font's own line height.
    #[serde(default = "one")]
    pub line_gap: f32,
    #[serde(default)]
    pub align: Align,
    /// Slant. Positive leans the tops to the right.
    #[serde(default)]
    pub skew_deg: f32,
}

fn one() -> f32 {
    1.0
}

impl Default for TextStyle {
    fn default() -> Self {
        Self {
            font: DEFAULT_FONT.into(),
            weight: 0.0,
            height_mm: 6.0,
            spacing_mm: 0.0,
            line_gap: 1.0,
            align: Align::Center,
            skew_deg: 0.0,
        }
    }
}

/// Text laid out as closed outlines, in millimetres, with the text block
/// centred on the origin and lines reading along +X with +Y up.
pub struct Laid {
    pub path: Path,
    /// Ink bounds of the outlines.
    pub min: [f32; 2],
    pub max: [f32; 2],
    /// Characters the font has no letter for. They are left out.
    pub missing: Vec<char>,
    /// Glyphs drawn.
    pub glyphs: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TextError {
    Empty,
    FontNotFound(String),
    BadFont(String),
    /// Every character is missing from the font.
    NoGlyphs(Vec<char>),
}

impl std::fmt::Display for TextError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TextError::Empty => write!(f, "Type some text first."),
            TextError::FontNotFound(name) => write!(f, "The font {name} is not on this computer."),
            TextError::BadFont(name) => write!(f, "The font {name} could not be read."),
            TextError::NoGlyphs(chars) => {
                let list: String = chars.iter().take(8).collect();
                write!(f, "This font has no letters for {list}. Pick another font.")
            }
        }
    }
}

/// Font bytes: bundled ones live in the binary, others are read once.
#[derive(Clone)]
enum Data {
    Static(&'static [u8]),
    Owned(Arc<Vec<u8>>),
}

impl Data {
    fn bytes(&self) -> &[u8] {
        match self {
            Data::Static(b) => b,
            Data::Owned(b) => b,
        }
    }
}

/// Splits `path#3` into the file and the face index.
fn split_key(key: &str) -> (&str, u32) {
    if let Some((file, index)) = key.rsplit_once('#')
        && let Ok(index) = index.parse::<u32>()
    {
        return (file, index);
    }
    (key, 0)
}

fn file_cache() -> &'static Mutex<HashMap<String, Arc<Vec<u8>>>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Arc<Vec<u8>>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn load(key: &str) -> Result<(Data, u32), TextError> {
    if let Some((_, bytes)) = BUNDLED.iter().find(|(name, _)| *name == key) {
        return Ok((Data::Static(bytes), 0));
    }
    if key == SYMBOLS {
        return Ok((Data::Static(egui_phosphor::Variant::Fill.font_bytes()), 0));
    }
    let (file, index) = split_key(key);
    if file.is_empty() {
        return Err(TextError::FontNotFound(key.into()));
    }
    let mut cache = file_cache().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(bytes) = cache.get(file) {
        return Ok((Data::Owned(bytes.clone()), index));
    }
    let bytes = std::fs::read(file).map_err(|_| TextError::FontNotFound(display_name(key)))?;
    // Fonts are a few megabytes at most; keep the last few that were used.
    if cache.len() >= 8 {
        cache.clear();
    }
    let bytes = Arc::new(bytes);
    cache.insert(file.to_string(), bytes.clone());
    Ok((Data::Owned(bytes), index))
}

/// Whether text in this font can be rebuilt here.
pub fn font_available(key: &str) -> bool {
    load(key).is_ok()
}

/// A short name for a font key: the family for a bundled font, the face
/// name for a scanned one, the file name otherwise.
pub fn display_name(key: &str) -> String {
    if BUNDLED.iter().any(|(name, _)| *name == key) {
        return key.to_string();
    }
    if let Some(list) = system_fonts()
        && let Some(entry) = list.iter().find(|entry| entry.key == key)
    {
        return entry.name.clone();
    }
    let (file, index) = split_key(key);
    let stem = FsPath::new(file)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| file.to_string());
    if index > 0 {
        format!("{stem} ({})", index + 1)
    } else {
        stem
    }
}

/// The weight text gets when none is asked for. A variable font's own
/// default is often its thinnest master, which is too frail to print.
pub const REGULAR: f32 = 400.0;

/// Range of the font's weight axis: minimum, the weight text gets by
/// default, maximum. `None` when the font comes in one weight.
pub fn weight_range(key: &str) -> Option<(f32, f32, f32)> {
    let (data, index) = load(key).ok()?;
    let font = FontRef::from_index(data.bytes(), index).ok()?;
    let axis = font
        .axes()
        .iter()
        .find(|axis| axis.tag() == skrifa::Tag::new(b"wght"))?;
    let (lo, hi) = axis_ends(&axis);
    Some((lo, REGULAR.clamp(lo, hi), hi))
}

/// An axis's lowest and highest value, in order even when a broken font
/// lists them the other way round.
fn axis_ends(axis: &skrifa::Axis) -> (f32, f32) {
    let (a, b) = (axis.min_value(), axis.max_value());
    (a.min(b), a.max(b))
}

/// Draws one glyph's outline into a lyon path, mapping font units to
/// millimetres through `to_mm`.
struct Pen<'a, F: Fn(f32, f32) -> [f32; 2]> {
    builder: &'a mut lyon_tessellation::path::path::Builder,
    to_mm: F,
    open: bool,
    /// Any outline drawn: a space has none.
    drew: bool,
}

impl<F: Fn(f32, f32) -> [f32; 2]> Pen<'_, F> {
    fn at(&self, x: f32, y: f32) -> lyon_tessellation::math::Point {
        let [x, y] = (self.to_mm)(x, y);
        point(x, y)
    }

    fn finish(&mut self) {
        if self.open {
            self.builder.end(true);
            self.open = false;
        }
    }

    fn ensure_open(&mut self, x: f32, y: f32) {
        if !self.open {
            let p = self.at(x, y);
            self.builder.begin(p);
            self.open = true;
            self.drew = true;
        }
    }
}

impl<F: Fn(f32, f32) -> [f32; 2]> OutlinePen for Pen<'_, F> {
    fn move_to(&mut self, x: f32, y: f32) {
        self.finish();
        self.ensure_open(x, y);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.ensure_open(x, y);
        let p = self.at(x, y);
        self.builder.line_to(p);
    }

    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        self.ensure_open(cx0, cy0);
        let (c, p) = (self.at(cx0, cy0), self.at(x, y));
        self.builder.quadratic_bezier_to(c, p);
    }

    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        self.ensure_open(cx0, cy0);
        let (c0, c1, p) = (self.at(cx0, cy0), self.at(cx1, cy1), self.at(x, y));
        self.builder.cubic_bezier_to(c0, c1, p);
    }

    fn close(&mut self) {
        self.finish();
    }
}

/// One shaped glyph: its id and where its origin sits, in font units.
struct Placed {
    glyph: u32,
    x: f32,
    y: f32,
}

/// Shapes `text` into glyphs, line by line. Returns each line's glyphs and
/// its advance width in font units (spacing included).
fn shape_lines(
    data: &Data,
    index: u32,
    weight: Option<f32>,
    text: &str,
    spacing_units: f32,
) -> Result<Vec<(Vec<Placed>, f32)>, ()> {
    let blob: harfrust::font::Blob = match data {
        Data::Static(bytes) => (*bytes).into(),
        Data::Owned(bytes) => {
            let shared: Arc<dyn AsRef<[u8]> + Send + Sync> = bytes.clone();
            shared.into()
        }
    };
    let font = harfrust::Font::new(blob, index).ok_or(())?;
    let font = match weight {
        Some(w) => font
            .instance_builder()
            .variations([(harfrust::Tag::new(b"wght"), w)])
            .build(),
        None => font,
    };
    let shaper = harfrust::ShaperFont::new(&font);
    let mut lines = Vec::new();
    for line in text.split('\n') {
        let line = line.trim_end_matches('\r');
        let mut buffer = harfrust::Buffer::new();
        buffer.push_str(line);
        buffer.guess_segment_properties();
        harfrust::shape(&shaper, &mut buffer, harfrust::ShapeOptions::new()).map_err(|_| ())?;
        let mut placed = Vec::with_capacity(buffer.len());
        let mut pen = 0.0f32;
        let infos = buffer.glyph_infos();
        let positions = buffer.glyph_positions();
        let count = infos.len().min(positions.len());
        for i in 0..count {
            let (info, pos) = (infos[i], positions[i]);
            placed.push(Placed {
                glyph: info.glyph_id,
                x: pen + pos.x_offset as f32,
                y: pos.y_offset as f32,
            });
            pen += pos.x_advance as f32;
            // Extra room goes between clusters, not inside a ligature or
            // between a letter and its accent.
            let next_cluster = infos.get(i + 1).map(|next| next.cluster);
            if next_cluster.is_some_and(|c| c != info.cluster) {
                pen += spacing_units;
            }
        }
        lines.push((placed, pen.max(0.0)));
    }
    Ok(lines)
}

/// Lays `text` out in `style` as closed outlines in millimetres.
pub fn layout(text: &str, style: &TextStyle) -> Result<Laid, TextError> {
    if text.trim().is_empty() {
        return Err(TextError::Empty);
    }
    let (data, index) = load(&style.font)?;
    let name = display_name(&style.font);
    let font =
        FontRef::from_index(data.bytes(), index).map_err(|_| TextError::BadFont(name.clone()))?;
    let weight_axis = font
        .axes()
        .iter()
        .find(|axis| axis.tag() == skrifa::Tag::new(b"wght"));
    let weight = weight_axis.map(|axis| {
        let asked = if style.weight > 0.0 && style.weight.is_finite() {
            style.weight
        } else {
            REGULAR
        };
        let (lo, hi) = axis_ends(&axis);
        asked.clamp(lo, hi)
    });
    let location: Location = match weight {
        Some(w) => font.axes().location([("wght", w)]),
        None => Location::default(),
    };
    let metrics = font.metrics(Size::unscaled(), &location);
    let upem = f32::from(metrics.units_per_em.max(1));
    let charmap = font.charmap();
    // Capital height: from the font, else measured on an H, else 70% of the em.
    let cap = metrics
        .cap_height
        .filter(|c| c.is_finite() && *c > upem * 0.2)
        .or_else(|| {
            let gid = charmap.map('H')?;
            let bounds = font
                .glyph_metrics(Size::unscaled(), &location)
                .bounds(gid)?;
            (bounds.y_max > upem * 0.2).then_some(bounds.y_max)
        })
        .unwrap_or(upem * 0.7);
    let height = if style.height_mm.is_finite() {
        style.height_mm.clamp(0.1, 1000.0)
    } else {
        6.0
    };
    let scale = height / cap;
    let spacing_units = if style.spacing_mm.is_finite() {
        style.spacing_mm.clamp(-height, height * 4.0) / scale
    } else {
        0.0
    };
    let line_gap = if style.line_gap.is_finite() {
        style.line_gap.clamp(0.3, 5.0)
    } else {
        1.0
    };
    let natural = (metrics.ascent - metrics.descent + metrics.leading.max(0.0)).max(cap * 1.2);
    let line_advance = natural * line_gap;

    let missing: Vec<char> = {
        let mut list = Vec::new();
        for ch in text.chars() {
            if ch.is_whitespace() || ch.is_control() || list.contains(&ch) {
                continue;
            }
            if charmap.map(ch).is_none() {
                list.push(ch);
            }
        }
        list
    };

    let lines = shape_lines(&data, index, weight, text, spacing_units)
        .map_err(|_| TextError::BadFont(name.clone()))?;
    let block_width = lines.iter().map(|(_, w)| *w).fold(0.0f32, f32::max);
    let rows = lines.len().max(1) as f32;
    // The block runs from the first line's capitals down to the last
    // baseline; its middle sits on the anchor.
    let mid_y = (cap - (rows - 1.0) * line_advance) * 0.5;
    let shear = if style.skew_deg.is_finite() {
        style.skew_deg.clamp(-45.0, 45.0).to_radians().tan()
    } else {
        0.0
    };

    let outlines = font.outline_glyphs();
    let mut builder = Path::builder();
    let mut glyphs = 0;
    let mut min = [f32::MAX; 2];
    let mut max = [f32::MIN; 2];
    for (row, (placed, width)) in lines.iter().enumerate() {
        let start = match style.align {
            Align::Left => -block_width * 0.5,
            Align::Center => -width * 0.5,
            Align::Right => block_width * 0.5 - width,
        };
        let baseline = -(row as f32) * line_advance - mid_y;
        for glyph in placed {
            if glyph.glyph == 0 {
                continue;
            }
            let Some(outline) = outlines.get(GlyphId::new(glyph.glyph)) else {
                continue;
            };
            let (ox, oy) = (start + glyph.x, baseline + glyph.y);
            let to_mm = |x: f32, y: f32| {
                let (x, y) = ((x + ox) * scale, (y + oy) * scale);
                [x + y * shear, y]
            };
            let mut pen = Pen {
                builder: &mut builder,
                to_mm,
                open: false,
                drew: false,
            };
            let settings = DrawSettings::unhinted(Size::unscaled(), &location);
            if outline.draw(settings, &mut pen).is_err() {
                pen.finish();
                continue;
            }
            pen.finish();
            if !pen.drew {
                continue;
            }
            glyphs += 1;
            if let Some(b) = font
                .glyph_metrics(Size::unscaled(), &location)
                .bounds(GlyphId::new(glyph.glyph))
            {
                for (x, y) in [
                    (b.x_min, b.y_min),
                    (b.x_max, b.y_min),
                    (b.x_min, b.y_max),
                    (b.x_max, b.y_max),
                ] {
                    let [x, y] = to_mm(x, y);
                    min = [min[0].min(x), min[1].min(y)];
                    max = [max[0].max(x), max[1].max(y)];
                }
            }
        }
    }
    if glyphs == 0 {
        return Err(if missing.is_empty() {
            TextError::Empty
        } else {
            TextError::NoGlyphs(missing)
        });
    }
    if min[0] > max[0] {
        min = [0.0; 2];
        max = [0.0; 2];
    }
    Ok(Laid {
        path: builder.build(),
        min,
        max,
        missing,
        glyphs,
    })
}

/// A font the system has, by its face name.
#[derive(Clone, Debug, PartialEq)]
pub struct FontEntry {
    pub name: String,
    pub key: String,
}

fn system_state() -> &'static Mutex<Option<Arc<Vec<FontEntry>>>> {
    static STATE: OnceLock<Mutex<Option<Arc<Vec<FontEntry>>>>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(None))
}

/// The system's fonts, scanned once in the background. `None` until the
/// scan has finished.
pub fn system_fonts() -> Option<Arc<Vec<FontEntry>>> {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        std::thread::spawn(|| {
            let list = scan_fonts(&font_dirs());
            *system_state().lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(list));
        });
    });
    system_state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

fn font_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    if cfg!(target_os = "windows") {
        let windir =
            std::env::var_os("WINDIR").map_or_else(|| PathBuf::from("C:\\Windows"), PathBuf::from);
        dirs.push(windir.join("Fonts"));
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            dirs.push(
                PathBuf::from(local)
                    .join("Microsoft")
                    .join("Windows")
                    .join("Fonts"),
            );
        }
    } else if cfg!(target_os = "macos") {
        dirs.push("/System/Library/Fonts".into());
        dirs.push("/Library/Fonts".into());
        if let Some(home) = &home {
            dirs.push(home.join("Library/Fonts"));
        }
    } else {
        dirs.push("/usr/share/fonts".into());
        dirs.push("/usr/local/share/fonts".into());
        if let Some(home) = &home {
            dirs.push(home.join(".fonts"));
            dirs.push(home.join(".local/share/fonts"));
        }
    }
    dirs
}

/// Reads the face names of every font file under `dirs`.
pub fn scan_fonts(dirs: &[PathBuf]) -> Vec<FontEntry> {
    let mut files = Vec::new();
    for dir in dirs {
        collect_fonts(dir, 0, &mut files);
    }
    files.sort();
    files.dedup();
    let mut list: Vec<FontEntry> = Vec::new();
    for file in files {
        let Ok(faces) = face_names(&file) else {
            continue;
        };
        let many = faces.len() > 1;
        for (index, name) in faces.into_iter().enumerate() {
            let key = if many {
                format!("{}#{index}", file.display())
            } else {
                file.display().to_string()
            };
            list.push(FontEntry { name, key });
        }
    }
    list.sort_by_cached_key(|entry| entry.name.to_lowercase());
    list.dedup_by(|a, b| a.name == b.name);
    list
}

fn collect_fonts(dir: &FsPath, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > 6 || out.len() > 20_000 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            collect_fonts(&path, depth + 1, out);
        } else if path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
            matches!(
                e.to_ascii_lowercase().as_str(),
                "ttf" | "otf" | "ttc" | "otc"
            )
        }) {
            out.push(path);
        }
    }
}

fn be16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*b.get(at)?, *b.get(at + 1)?]))
}

fn be32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes([
        *b.get(at)?,
        *b.get(at + 1)?,
        *b.get(at + 2)?,
        *b.get(at + 3)?,
    ]))
}

fn read_at(file: &mut File, offset: u64, len: usize) -> std::io::Result<Vec<u8>> {
    file.seek(SeekFrom::Start(offset))?;
    let mut buf = vec![0; len];
    file.read_exact(&mut buf)?;
    Ok(buf)
}

/// Face names of a font file, reading only its table directory and name
/// table, so a scan of hundreds of fonts stays quick.
fn face_names(path: &FsPath) -> std::io::Result<Vec<String>> {
    let bad = || std::io::Error::new(std::io::ErrorKind::InvalidData, "not a font");
    let mut file = File::open(path)?;
    let head = read_at(&mut file, 0, 12)?;
    let offsets: Vec<u64> = if &head[0..4] == b"ttcf" {
        let count = be32(&head, 8).ok_or_else(bad)?.min(64) as usize;
        let table = read_at(&mut file, 12, count * 4)?;
        (0..count)
            .filter_map(|i| be32(&table, i * 4).map(u64::from))
            .collect()
    } else {
        vec![0]
    };
    let mut names = Vec::new();
    for offset in offsets {
        let dir = read_at(&mut file, offset, 12)?;
        let tables = be16(&dir, 4).ok_or_else(bad)?.min(200) as usize;
        let records = read_at(&mut file, offset + 12, tables * 16)?;
        let mut name_table = None;
        for i in 0..tables {
            if &records[i * 16..i * 16 + 4] == b"name" {
                let at = be32(&records, i * 16 + 8).ok_or_else(bad)?;
                let len = be32(&records, i * 16 + 12).ok_or_else(bad)?;
                name_table = Some((u64::from(at), len.min(1 << 20) as usize));
            }
        }
        let Some((at, len)) = name_table else {
            continue;
        };
        let table = read_at(&mut file, at, len)?;
        if let Some(name) = parse_face_name(&table) {
            names.push(name);
        }
    }
    if names.is_empty() {
        return Err(bad());
    }
    Ok(names)
}

/// "Family Style" from a `name` table, preferring the typographic names
/// and English Windows records.
fn parse_face_name(table: &[u8]) -> Option<String> {
    let count = be16(table, 2)? as usize;
    let storage = be16(table, 4)? as usize;
    let mut best: HashMap<u16, (u8, String)> = HashMap::new();
    for i in 0..count {
        let r = 6 + i * 12;
        let platform = be16(table, r)?;
        let encoding = be16(table, r + 2)?;
        let language = be16(table, r + 4)?;
        let id = be16(table, r + 6)?;
        if !matches!(id, 1 | 2 | 16 | 17) {
            continue;
        }
        let len = be16(table, r + 8)? as usize;
        let off = storage + be16(table, r + 10)? as usize;
        let raw = table.get(off..off + len)?;
        let (rank, text) = match (platform, encoding) {
            (3, 1) | (3, 10) | (0, _) => {
                let units: Vec<u16> = raw
                    .chunks_exact(2)
                    .map(|c| u16::from_be_bytes([c[0], c[1]]))
                    .collect();
                let rank = if platform == 3 && language == 0x0409 {
                    3
                } else {
                    2
                };
                (rank, String::from_utf16_lossy(&units))
            }
            (1, 0) => (1, raw.iter().map(|&b| char::from(b)).collect()),
            _ => continue,
        };
        let text = text.trim().to_string();
        if text.is_empty() {
            continue;
        }
        if best.get(&id).is_none_or(|(r, _)| rank > *r) {
            best.insert(id, (rank, text));
        }
    }
    let family = best.get(&16).or_else(|| best.get(&1))?.1.clone();
    let style = best
        .get(&17)
        .or_else(|| best.get(&2))
        .map(|(_, s)| s.clone())
        .unwrap_or_default();
    if style.is_empty() || style.eq_ignore_ascii_case("regular") {
        Some(family)
    } else {
        Some(format!("{family} {style}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn style(font: &str) -> TextStyle {
        TextStyle {
            font: font.into(),
            ..TextStyle::default()
        }
    }

    #[test]
    fn every_bundled_font_draws_text() {
        for (name, _) in BUNDLED {
            let laid = layout("Amber 42", &style(name)).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(laid.glyphs, 7, "{name}");
            assert!(laid.missing.is_empty(), "{name}: {:?}", laid.missing);
            assert!(
                laid.max[0] > laid.min[0] && laid.max[1] > laid.min[1],
                "{name}"
            );
        }
    }

    #[test]
    fn capitals_have_the_asked_height_and_the_block_is_centred() {
        // A script's capitals swash past its cap height, so it is left out.
        for (name, _) in BUNDLED.iter().filter(|(n, _)| *n != "Dancing Script") {
            let mut s = style(name);
            s.height_mm = 10.0;
            let laid = layout("HEH", &s).unwrap();
            let h = laid.max[1] - laid.min[1];
            assert!((h - 10.0).abs() < 0.35, "{name}: {h}");
            let cx = (laid.max[0] + laid.min[0]) * 0.5;
            let cy = (laid.max[1] + laid.min[1]) * 0.5;
            assert!(
                cx.abs() < 0.6 && cy.abs() < 0.35,
                "{name}: centre {cx} {cy}"
            );
        }
    }

    #[test]
    fn kerning_pulls_a_and_v_together() {
        let s = style("Montserrat");
        let av = layout("AV", &s).unwrap();
        let aa = layout("AA", &s).unwrap();
        // A and V lean into each other; A and A do not.
        let w_av = av.max[0] - av.min[0];
        let w_aa = aa.max[0] - aa.min[0];
        assert!(w_av < w_aa, "AV {w_av} AA {w_aa}");
    }

    #[test]
    fn weight_spacing_lines_and_slant_change_the_shape() {
        let base = style("Montserrat");
        let plain = layout("Hi", &base).unwrap();
        let mut wide = base.clone();
        wide.spacing_mm = 2.0;
        let spaced = layout("Hi", &wide).unwrap();
        let dw = (spaced.max[0] - spaced.min[0]) - (plain.max[0] - plain.min[0]);
        assert!((dw - 2.0).abs() < 0.05, "spacing grew by {dw}");

        let two = layout("Hi\nHi", &base).unwrap();
        assert!(two.max[1] - two.min[1] > (plain.max[1] - plain.min[1]) * 2.0);

        let mut slant = base.clone();
        slant.skew_deg = 20.0;
        let leaning = layout("I", &slant).unwrap();
        let upright = layout("I", &base).unwrap();
        assert!(leaning.max[0] - leaning.min[0] > upright.max[0] - upright.min[0] + 1.0);

        assert!(weight_range("Montserrat").is_some());
        assert!(weight_range("Bebas Neue").is_none());
        let mut bold = base.clone();
        bold.weight = 900.0;
        let mut thin = base;
        thin.weight = 100.0;
        let b = layout("H", &bold).unwrap();
        let t = layout("H", &thin).unwrap();
        assert!(b.max[0] - b.min[0] > t.max[0] - t.min[0]);
    }

    #[test]
    fn missing_letters_are_named_and_blank_text_is_refused() {
        let laid = layout("A\u{4e2d}", &style("Montserrat")).unwrap();
        assert_eq!(laid.missing, vec!['\u{4e2d}']);
        assert_eq!(
            layout("  \n ", &style("Montserrat")).err(),
            Some(TextError::Empty)
        );
        assert!(matches!(
            layout("\u{4e2d}", &style("Montserrat")),
            Err(TextError::NoGlyphs(_))
        ));
        assert!(matches!(
            layout("A", &style("/nowhere/at/all.ttf")),
            Err(TextError::FontNotFound(_))
        ));
    }

    #[test]
    fn font_files_are_read_by_path_and_named_from_their_name_table() {
        let dir = std::env::temp_dir().join(format!("amber-fonts-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        let file = dir.join("sub").join("Oswald-Var.ttf");
        std::fs::write(&file, BUNDLED[1].1).unwrap();
        std::fs::write(dir.join("notes.txt"), b"not a font").unwrap();
        std::fs::write(dir.join("broken.ttf"), b"nope").unwrap();
        let list = scan_fonts(std::slice::from_ref(&dir));
        assert_eq!(list.len(), 1, "{list:?}");
        assert!(list[0].name.starts_with("Oswald"), "{}", list[0].name);
        let laid = layout("Hello", &style(&list[0].key)).unwrap();
        assert_eq!(laid.glyphs, 5);
        std::fs::remove_dir_all(&dir).ok();
    }
}
