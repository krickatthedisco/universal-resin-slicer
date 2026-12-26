//! Prepare, design and preview window.

mod aim;
mod carrying;
mod design;
#[cfg(not(target_os = "android"))]
pub mod drive;
#[cfg(not(target_os = "android"))]
pub(crate) use drive::HELP as DRIVE_HELP;
#[cfg(target_os = "android")]
pub(crate) const DRIVE_HELP: &str = "";
mod exposure;
mod fins;
mod fixing;
mod limbs;
mod lithophane;
mod modeling;
mod pixels;
mod plates;
mod printers;
mod recovery;
pub(crate) mod touch;
mod updates;
mod yours;

use crate::files::{self, Ask, FileDialog};
use touch::Fingers as _;

use crate::catalog;
use crate::cli::{grouped, plural};
use crate::formats;
use crate::label::Label;
use crate::mesh::{BooleanOp, Mesh, calibration_cube, overhang_bridge};
use crate::paint;
use crate::plate::{self, PlateData};
use crate::printer::{Machine, PrintFormat, PrintSettings};
use crate::resins::{self, Resin};
use crate::scene::{Document, Object, Selection, VolumeKind};
use crate::shapes;
use crate::slice::{self, Slice};
use crate::supports::{PRESETS, SectionShape, SupportKind, SupportMode, TipSize};
use crate::texture;
use crate::viewport::{self, Camera, MarkFrame, PlateFrame, PlateView, Renderer, ViewCache};
use eframe::egui;
use glam::Vec3;
use glow::HasContext;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// How far the widest layer's bar reaches beside the Preview layer slider.
const AREA_STRIP: f32 = 20.0;
/// What Auto orient does, on hover.
const ORIENT_HINT: &str =
    "Way up with the fewest supports at the model's overhang angle · tilts flat faces off the bed";
/// What venting suction cups does, on hover.
const DRAIN_HINT: &str = "A hole into each closed space inside, at its lowest point · up through the floor from the underside, clear of support tips · in from the side when the floor is on the bed";
const SOLID_NO_DRAIN: &str = "Solid · nothing inside to drain";
const ARRANGE_HINT: &str = "Moves the selected models into free space on the plate, as near the middle as they fit · the others stay put · a model with no room is set aside beside the plate";
const ASIDE_HINT: &str = "Parks the selected models beside the plate · they stay in the project but do not print · drag one onto the plate or arrange it to bring it back";
const PUT_BACK_HINT: &str = "Arranges every model set aside into free space on the plate · any that still have no room stay aside";
const VENT_HINT: &str = "A drain at each cup's floor · up through it from the underside, or in through the side when the floor is on the bed · resin flows in on each lift · clear of support tips";

/// Said wherever a model can be hollowed or given infill: the inside of a
/// hollow part is very hard to cure, so solid is the safer print.
const HOLLOW_RISK: &str =
    "The inside of a hollow part is very hard to cure · print solid instead · use at your own risk";
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tool {
    Select,
    Move,
    Rotate,
    Scale,
    Mirror,
    Hollow,
    Support,
    Drain,
    Measure,
    Text,
    Svg,
    /// Paints where supports must go or stay off.
    Paint,
    /// Paints a texture into the surface (Design).
    Texture,
    /// Adds boxes, cylinders and other solids (Design).
    Shapes,
    /// Cuts a model on a plane at any angle, with connectors (Design).
    Cut,
    /// Joins, subtracts and intersects models, and bakes parts (Design).
    Combine,
    /// Drills holes for magnets, screws and nuts (Design).
    Drill,
    /// Makes a soft TPU block with a pocket for each mini (Design).
    Carry,
    /// Repairs, simplifies and smooths a model's mesh (Design).
    Mesh,
    /// Makes a plate from a picture that shows it when lit from behind
    /// (Design).
    Lithophane,
    /// Turns the face you click down onto the plate (Prepare).
    LayFlat,
}

/// What a stroke paints: support marks (Paint) or texture (Texture).
#[derive(Clone, Copy, PartialEq, Eq)]
enum PaintKind {
    Supports,
    Texture,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PaintAction {
    /// Supports must go here.
    Enforce,
    /// No support may touch here.
    Block,
    Texture,
    Erase,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    Prepare,
    /// Tools that change the models themselves.
    Design,
    Preview,
    /// Full-screen Mainsail/Fluidd-style networked printer control dashboard.
    Device,
}

/// What a new shape does to the selected model.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ShapeUse {
    /// A model of its own.
    Model,
    /// Joined to the selected model as another part.
    Add,
    /// Cut out of the selected model.
    Cut,
}

/// A print file being written on its own thread.
struct Export {
    path: PathBuf,
    format: PrintFormat,
    bytes: usize,
    started: std::time::Instant,
    worker: std::thread::JoinHandle<std::io::Result<()>>,
}

/// How the Support tool places tips by hand.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SupportDraw {
    /// One tip where you click; drag a tip to slide it.
    Single,
    /// Tips along a line between two clicks, along an edge or a rim.
    Line,
    /// Tips over the undersides inside a box between two clicks.
    Area,
    /// A thin wall under an edge, click by click.
    Fin,
}

/// A print file opened to look through, change and save again.
struct OpenedPrint {
    path: PathBuf,
    /// The container and version, as "CTB v4".
    kind: String,
    /// The printer the file's layers were drawn for.
    machine: Machine,
    /// The settings the file came with, and each layer's own exposure and
    /// trip, given back when the settings return to the file's.
    settings: PrintSettings,
    stamps: Vec<(f32, crate::printer::Move)>,
    /// The printer, settings, format and file name the window had before,
    /// given back when the file is closed.
    before: (Machine, PrintSettings, Option<PrintFormat>, String),
}

/// A shape the Add menu offers, and how to make it.
type Primitive = (&'static str, fn() -> crate::mesh::Mesh);

type Opening = (
    PathBuf,
    std::thread::JoinHandle<anyhow::Result<crate::open::PrintFile>>,
);

/// What a line of the plate's checks can fix with one click.
#[derive(Clone, Copy)]
enum Fix {
    /// Drain each hollow at its lowest point.
    Drain,
    /// Vent the suction cups the last slice found.
    Vent,
    /// Arrange the models set aside back onto the plate.
    PutBack,
}

/// A model file being read and tidied away from the window. The last part is
/// true once the unit of the file has been said, so that a tiny model is not
/// asked about twice.
type Importing = (
    PathBuf,
    std::thread::JoinHandle<anyhow::Result<Vec<(String, Mesh)>>>,
    bool,
);

/// A model that came in tiny, waiting for its unit to be said.
struct UnitQuestion {
    path: PathBuf,
    size: [f32; 3],
}

struct Job {
    progress: Arc<AtomicU32>,
    /// Layers to slice: the even count at first, the planned one once the
    /// slicing thread has laid out variable layers.
    total: Arc<AtomicU32>,
    cancel: Arc<AtomicBool>,
    done: Arc<Mutex<Option<Result<Slice, String>>>>,
    generation: u64,
    export_after: bool,
    started: std::time::Instant,
}

/// Names the letters a font could not draw.
fn missing_note(missing: &[char]) -> String {
    crate::label::Notes {
        missing: missing.to_vec(),
        hanging: false,
    }
    .message()
}

/// What to tell the user after text or a drawing was built.
fn relief_note(label: &Label, notes: &crate::label::Notes) -> String {
    let mut parts = Vec::new();
    if let Some(note) = label
        .art
        .as_ref()
        .and_then(|art| crate::art::drawing(&art.svg).ok())
        .and_then(|drawing| drawing.note())
    {
        parts.push(note.to_string());
    }
    let message = notes.message();
    if !message.is_empty() {
        parts.push(message);
    }
    parts.join(" · ")
}

/// A filled silhouette of a drawing, as it will be raised.
fn art_preview(ui: &mut egui::Ui, drawing: &crate::art::Drawing, mirror: bool) {
    let width = ui.available_width().min(280.0);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 96.0), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 4.0, ui.visuals().extreme_bg_color);
    let scale =
        ((rect.width() - 12.0) / drawing.size[0]).min((rect.height() - 12.0) / drawing.size[1]);
    if !(scale.is_finite() && scale > 0.0) {
        return;
    }
    let centre = rect.center();
    let colour = egui::Color32::from_rgb(232, 168, 72);
    let mut mesh = egui::Mesh::default();
    for p in &drawing.flat.points {
        let x = if mirror { -p[0] } else { p[0] };
        mesh.colored_vertex(
            egui::pos2(centre.x + x * scale, centre.y - p[1] * scale),
            colour,
        );
    }
    for &[a, b, c] in &drawing.flat.tris {
        mesh.add_triangle(a, b, c);
    }
    painter.add(egui::Shape::mesh(mesh));
}

fn default_machine_id() -> String {
    "anycubic-photon-m3-max".into()
}

fn default_true() -> bool {
    true
}

fn default_lift() -> f32 {
    5.0
}

fn default_raft_mm() -> f32 {
    1.0
}

fn default_raft_margin() -> f32 {
    2.0
}

fn default_raft_angle() -> f32 {
    30.0
}

fn default_brace_angle() -> f32 {
    45.0
}

fn default_brace_dist() -> f32 {
    8.0
}

fn default_section_z() -> f32 {
    10.0
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
enum ThemeMode {
    #[default]
    Dark,
    Light,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
enum Scheme {
    #[default]
    Amber,
    Slate,
    Pine,
    Plum,
}

impl Scheme {
    fn label(self) -> &'static str {
        match self {
            Self::Amber => "Amber",
            Self::Slate => "Slate",
            Self::Pine => "Pine",
            Self::Plum => "Plum",
        }
    }

    fn all() -> [Scheme; 4] {
        [Self::Amber, Self::Slate, Self::Pine, Self::Plum]
    }
}

#[derive(Serialize, Deserialize)]
struct Persist {
    settings: PrintSettings,
    rotate_180: bool,
    mirror_x: bool,
    mirror_y: bool,
    preset: usize,
    /// Older saves stored this as `raft`, which defaulted on. A skate now
    /// stays off until the user asks for one.
    #[serde(default, rename = "raft_on")]
    raft: bool,
    #[serde(default)]
    raft_kind: crate::supports::RaftKind,
    #[serde(default = "default_raft_mm")]
    raft_mm: f32,
    #[serde(default = "default_raft_margin")]
    raft_margin: f32,
    #[serde(default = "default_raft_angle")]
    raft_angle: f32,
    #[serde(default = "default_true")]
    braces_on: bool,
    #[serde(default = "default_brace_dist")]
    brace_dist: f32,
    #[serde(default = "default_brace_angle")]
    brace_angle: f32,
    #[serde(default = "default_lift")]
    support_lift_mm: f32,
    #[serde(default)]
    style: Option<crate::supports::SupportStyle>,
    #[serde(default)]
    platform_only: bool,
    #[serde(default = "default_machine_id")]
    machine_id: String,
    /// Hide resins that have no published time for the selected printer.
    /// Missing on older saves, so those installs start filtered.
    #[serde(default = "default_true")]
    only_profiled: bool,
    /// Simple is the first-print view. Missing on older saves, so those open in Simple.
    #[serde(default)]
    workshop: bool,
    #[serde(default)]
    recent: Vec<String>,
    #[serde(default = "default_true")]
    show_contacts: bool,
    #[serde(default = "default_true")]
    show_necks: bool,
    #[serde(default = "default_true")]
    show_trunks: bool,
    #[serde(default = "default_true")]
    show_feet: bool,
    #[serde(default = "default_true")]
    show_branches: bool,
    #[serde(default = "default_true")]
    show_braces: bool,
    #[serde(default = "default_true")]
    show_rafts: bool,
    #[serde(default)]
    section: bool,
    #[serde(default = "default_section_z")]
    section_z: f32,
    #[serde(default)]
    section_lo: f32,
    #[serde(default)]
    theme_mode: ThemeMode,
    #[serde(default)]
    dark_scheme: Scheme,
    #[serde(default)]
    light_scheme: Scheme,
    /// The Text tool's settings for the next text.
    #[serde(default)]
    text: Option<Label>,
    #[serde(default)]
    text_engrave: bool,
}

struct PreviewPlate {
    generation: u64,
    layer: usize,
    width: u32,
    height: u32,
    gray: Vec<u8>,
    islands: Vec<slice::Island>,
}

/// Support counts for the panel, refreshed when the plate's structure changes.
/// A status line that waits for forests being routed away from the window,
/// then says how many of the new tips have no way down.
struct RouteCheck {
    /// The models whose forests it waits for.
    owners: Vec<u64>,
    /// One tip placed by hand; otherwise every tip on those models counts.
    tip: Option<u64>,
    /// The line as first shown. A newer line is left alone.
    status: String,
}

struct SupportCache {
    structure: u64,
    id: u64,
    stats: crate::scene::SupportStats,
    /// Spots that still want a tip, with the way each faces.
    spots: Vec<(Vec3, Vec3)>,
}

struct PreviewStamp {
    generation: u64,
    layer: usize,
    width: u32,
    height: u32,
    zoom: u32,
    aspect: u32,
    cx: u32,
    cy: u32,
}

pub struct AmberApp {
    machine: Machine,
    settings: PrintSettings,
    doc: Document,
    camera: Camera,
    tool: Tool,
    view: View,
    renderer: Option<viewport::SharedRenderer>,
    view_cache: ViewCache,
    frame: Option<PlateFrame>,
    draw_gen: u64,
    status: String,
    job: Option<Job>,
    export: Option<Export>,
    slice: Option<Arc<Slice>>,
    slice_gen: u64,
    /// The picture the printer lists the file with, for the last slice.
    screen_tex: Option<egui::TextureHandle>,
    /// Lowest island of each column from the last slice, while the models stay put.
    island_marks: Vec<(f32, f32, f32)>,
    island_stamp: u64,
    island_gen: u64,
    island_drawn: u64,
    picked_drawn: u64,
    /// Textures made away from the window that the view has drawn.
    textures_drawn: u64,
    /// Support forests routed away from the window that the view has drawn.
    routes_drawn: u64,
    /// A status line waiting for forests being routed away from the window.
    route_check: Option<RouteCheck>,
    preview_index: usize,
    /// 0 fits the whole plate. Otherwise, screen pixels per printer pixel.
    preview_zoom: f32,
    /// Printer-pixel point kept in the middle of the preview.
    preview_center: [f32; 2],
    preview_plate: Option<PreviewPlate>,
    preview_pixels: Vec<u8>,
    preview_stamp: Option<PreviewStamp>,
    preview_tex: Option<egui::TextureHandle>,
    gesture: bool,
    export_name: String,
    keep_original: bool,
    printer_filter: String,
    resin_filter: String,
    profile_note: String,
    only_profiled: bool,
    part_menu: Option<egui::Pos2>,
    part_menu_fresh: bool,
    show_overhangs: bool,
    copy_count: u32,
    copy_gap: f32,
    cut_z: f32,
    workshop: bool,
    recent: Vec<String>,
    /// Last `.amber` plate, so Save can overwrite it.
    plate_path: Option<PathBuf>,
    /// `doc.changed` when the plate was last opened from or saved to a file.
    plate_saved: Option<u64>,
    /// Every plate of the project, in order. The one in view is
    /// `active_plate`, whose document is `doc`.
    plates: Vec<plates::PlateSlot>,
    active_plate: usize,
    /// Bumped when a plate is added, removed or renamed.
    plates_rev: u64,
    /// Names the two halves of each move between plates.
    move_link: u64,
    /// The plate whose name is being edited, the name so far, and whether
    /// the field has had focus yet.
    plate_rename: Option<(usize, String, bool)>,
    /// The plate whose Delete was clicked once: models go only on a second
    /// click, as nothing brings a deleted plate back.
    plate_delete: Option<usize>,
    /// Every plate being sliced and written in turn.
    all_export: Option<plates::AllExport>,
    /// Models copied with Ctrl+C, to paste on any plate.
    clipboard: Option<crate::scene::Carried>,
    /// The copy of the plate kept while the window runs, and one a closed
    /// window left behind.
    recovery: recovery::Recovery,
    updates: updates::Updates,
    /// The window title last sent, so it is only sent again when it changes.
    title: String,
    /// 0 home, 1 printer, 2 resin. Only the Simple view uses it.
    simple_page: u8,
    touch: touch::Touch,
    #[cfg(not(target_os = "android"))]
    drive: Option<drive::Drive>,
    aim: aim::Aim,
    help_open: bool,
    licenses_open: bool,
    measure_a: Option<Vec3>,
    measure_b: Option<Vec3>,
    measure_gen: u64,
    /// The Cut, Drill and Mesh tools, and the job they run.
    cad: modeling::Cad,
    /// The Mesh tool's checks, their marks, and its settings.
    fixing: fixing::MeshCheck,
    measure_drawn: u64,
    /// Round a dragged move to whole millimetres.
    snap_mm: bool,
    /// Support tool: remove tips near the click instead of planting one.
    erase_supports: bool,
    /// How a click places tips by hand: one, along a line, or over an area.
    support_draw: SupportDraw,
    /// The first click of a line or area, as a share of the view's width
    /// and height.
    support_anchor: Option<[f32; 2]>,
    fin_pen: fins::FinPen,
    /// Whether a model, at a mesh revision, suits edge fins found by themselves.
    fin_suits: Option<(u64, u64, bool)>,
    /// Room between tips placed along a line or over an area.
    support_spacing_mm: f32,
    /// Spacing between continuous edge-support tips along sharp edges.
    edge_spacing_mm: f32,
    /// Minimum dihedral angle (degrees) treated as a sharp edge.
    edge_angle_deg: f32,
    /// Models whose edge fins were just turned on, until it is known whether
    /// any edge took one.
    edge_fins_sought: Vec<u64>,
    /// Use continuous thin-fin blade (true) or dense tip row (false) for edge supports.
    edge_fin_mode: bool,
    /// Step size (degrees) for the Rotate panel +/- buttons.
    rotate_step_deg: f32,
    /// A size or percentage set for one direction in the Scale panel scales
    /// the others with it.
    uniform_scale: bool,
    erase_mm: f32,
    /// True after this drag has already stored one undo snapshot.
    stroke_saved: bool,
    /// Tips the eraser has taken in this stroke.
    stroke_erased: usize,
    /// The tip whose X/Y fields already have one undo snapshot for this edit.
    tip_field_for: Option<u64>,
    plate_view: PlateView,
    /// 0 follows the printer. 1 photon, 2 ctb, 3 sl1, 4 png zip.
    /// The container picked in the export panel; `None` follows the printer.
    export_as: Option<PrintFormat>,
    /// The user has moved a cut handle, so loading a model does not reset it.
    cuts_custom: bool,
    /// Which cut handle is being dragged. 0 is the bottom, 1 is the top.
    cut_drag: Option<u8>,
    /// `doc.changed` the last time the cuts were fitted to the models.
    cuts_fit_gen: u64,
    /// Models left out of the plate view. They still slice.
    hidden_models: HashSet<u64>,
    view_rev: u64,
    view_drawn: u64,
    /// The drain whose sizes are currently shown in the hole panel.
    hole_panel_for: Option<u64>,
    theme_mode: ThemeMode,
    dark_scheme: Scheme,
    light_scheme: Scheme,
    /// Shift-clicked models. Assemble and the booleans use this set.
    picked: HashSet<u64>,
    /// Selected support tips (single click or Shift+click multi-select).
    selected_supports: HashSet<u64>,
    /// A hollowing setting is being dragged, and undo has it already.
    hollowing: bool,
    /// Support id whose base handle is being dragged.
    dragging_base: Option<u64>,
    /// Whether the active tip/base drag has already pushed its one undo step.
    drag_undo_armed: bool,
    /// Whether Shift was held when the primary button went down on the plate.
    press_shift: bool,
    /// Where a Ctrl-drag box that picks models started, in the view.
    marquee: Option<egui::Pos2>,
    /// The last plate frame moved a dragged model's old supports along.
    frame_live: bool,
    support_cache: Option<SupportCache>,
    /// Which failed tip "Show next" visits.
    failed_cursor: usize,
    /// This left-drag started off any tip, so it orbits the view.
    support_orbit: bool,
    /// Two fingers moved the view, or one was held for a menu. Nothing else
    /// happens until they lift.
    hands_off: bool,
    /// How far two fingers have turned since they came down, in degrees.
    touch_twist: f32,
    /// A finger is drawing a line or box of tips.
    touch_drawing: bool,
    /// Text tool: what the next click puts on a model.
    text_template: Label,
    /// The next text is sunken (engraved) rather than raised.
    text_engrave: bool,
    /// Letters the font could not draw, or why the text could not be built.
    text_note: String,
    /// This text edit already has its undo step.
    text_armed: bool,
    /// This drag started on the selected text, so it slides the text.
    text_dragging: bool,
    /// The text box has the keyboard.
    text_typing: bool,
    font_filter: String,
    /// SVG tool: the drawing the next click puts on a model.
    art_template: Option<Label>,
    /// The next drawing is sunken (engraved) rather than raised.
    art_engrave: bool,
    paint_action: PaintAction,
    /// Smart fill instead of the round brush.
    paint_fill: bool,
    /// Brush radius on the model.
    paint_radius: f32,
    /// Smart fill stops at edges sharper than this.
    paint_angle: f32,
    /// The model this stroke paints.
    paint_stroke: Option<u64>,
    /// Where the last dab of the stroke landed, to space the dabs.
    paint_last: Option<Vec3>,
    /// Faces a fill stroke already painted.
    paint_filled: HashSet<u32>,
    /// Where the pointer was at the last dab, to fill a fast stroke's gaps.
    paint_pointer: Option<egui::Pos2>,
    /// This texture slider drag already has its undo step.
    paint_armed: bool,
    /// The shelf the texture gallery shows.
    texture_shelf: texture::Category,
    /// The texture picked with no model selected: the next model painted takes it.
    texture_template: texture::Texture,
    /// Texture previews drawn so far, by pattern and dark theme.
    swatches: std::collections::HashMap<(texture::Pattern, bool), egui::TextureHandle>,
    /// A picture for the texture library being read, and its copy to keep.
    reading_picture: Option<lithophane::Job<(texture::Heightmap, Vec<u8>)>>,
    /// The shape the Shapes tool adds next, and what it does.
    shape: crate::solids::Shape,
    shape_use: ShapeUse,
    /// The Lithophane tool's settings and picture.
    litho: lithophane::Lithophane,
    carrying: carrying::CarryingCase,
    /// Printers on the network, and the window that shows them.
    printers: printers::Printers,
    exposure_test: exposure::ExposureTest,
    /// Drawing on layers in Preview.
    pixels: pixels::PixelEditor,
    /// Send the slice to this printer once slicing ends, and print it when true.
    send_after: Option<(String, bool)>,
    /// Your own printers and saved settings.
    yours: yours::Yours,
    /// The print file shown in Preview instead of a slice of the plate.
    opened: Option<OpenedPrint>,
    /// A print file being read.
    opening: Option<Opening>,
    /// Model files being read, in the order they were opened.
    importing: std::collections::VecDeque<Importing>,
    /// Tiny models that are waiting for the person to say their unit.
    unit_questions: std::collections::VecDeque<UnitQuestion>,
    /// Models on the plate before several files were opened together: once
    /// they are all in, the plate is arranged if more than one was added.
    arrange_after: Option<usize>,
    /// The plate being written as a mesh, and what to say when it is done.
    mesh_export: Option<(PathBuf, std::thread::JoinHandle<Result<String, String>>)>,
}

impl AmberApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        if let Some(dir) = design::picture_dir() {
            texture::load_pictures(&dir);
        }
        let mut fonts = egui::FontDefinitions::default();
        egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Regular);
        // The menu font has no arrows or mathematical signs; the font of
        // numbers and code has, so it fills in for what is missing.
        if let Some(menus) = fonts.families.get_mut(&egui::FontFamily::Proportional)
            && !menus.iter().any(|name| name == "Hack")
        {
            menus.push("Hack".into());
        }
        cc.egui_ctx.set_fonts(fonts);
        // For working on the panels: marks any widget that pushes its
        // panel wider than it was given. egui has this in debug builds only.
        #[cfg(debug_assertions)]
        if std::env::var_os("AMBER_DEBUG_LAYOUT").is_some() {
            cc.egui_ctx
                .all_styles_mut(|s| s.debug.show_expand_width = true);
        }
        let mut machine = Machine::photon_m3_max();
        let mut settings = PrintSettings::default();
        let mut preset = 1usize;
        let mut raft = false;
        let mut raft_kind = crate::supports::RaftKind::Skate;
        let mut raft_mm = 1.0;
        let mut raft_margin = 2.0;
        let mut raft_angle = 30.0;
        let mut braces_on = true;
        let mut brace_dist = 8.0;
        let mut brace_angle = 45.0;
        let mut support_lift_mm = 5.0;
        let mut saved_style = None;
        let mut platform_only = false;
        let mut only_profiled = true;
        let mut workshop = false;
        let mut recent = Vec::new();
        let mut plate_view = PlateView::default();
        let mut theme_mode = ThemeMode::Dark;
        let mut dark_scheme = Scheme::Amber;
        let mut light_scheme = Scheme::Amber;
        let mut text_template = Label::default();
        let mut text_engrave = false;
        if let Some(storage) = cc.storage
            && let Some(raw) = storage.get_string("amber.print")
            && let Ok(saved) = serde_json::from_str::<Persist>(&raw)
        {
            settings = saved.settings;
            if let Some(profile) = catalog::find(&saved.machine_id) {
                machine = Machine::from_profile(profile);
            }
            machine.rotate_180 = saved.rotate_180;
            machine.mirror_x = saved.mirror_x;
            machine.mirror_y = saved.mirror_y;
            preset = saved.preset;
            raft = saved.raft;
            raft_kind = saved.raft_kind;
            raft_mm = saved.raft_mm;
            raft_margin = saved.raft_margin;
            raft_angle = saved.raft_angle;
            braces_on = saved.braces_on;
            brace_dist = saved.brace_dist;
            brace_angle = saved.brace_angle;
            support_lift_mm = saved.support_lift_mm;
            saved_style = saved.style;
            platform_only = saved.platform_only;
            only_profiled = saved.only_profiled;
            workshop = saved.workshop;
            recent = saved.recent;
            plate_view.contacts = saved.show_contacts;
            plate_view.necks = saved.show_necks;
            plate_view.trunks = saved.show_trunks;
            plate_view.feet = saved.show_feet;
            plate_view.branches = saved.show_branches;
            plate_view.braces = saved.show_braces;
            plate_view.rafts = saved.show_rafts;
            plate_view.section = saved.section;
            plate_view.section_z = saved.section_z;
            plate_view.section_lo = saved.section_lo;
            theme_mode = saved.theme_mode;
            dark_scheme = saved.dark_scheme;
            light_scheme = saved.light_scheme;
            if let Some(text) = saved.text {
                text_template = Label {
                    host: 0,
                    art: None,
                    ..text
                };
            }
            text_engrave = saved.text_engrave;
        }
        let shown = if theme_mode == ThemeMode::Light {
            light_scheme
        } else {
            dark_scheme
        };
        apply_theme(&cc.egui_ctx, theme_mode, shown);
        let mut doc = Document::new();
        doc.set_preset(preset);
        if let Some(style) = saved_style {
            doc.style = style.sanitized();
        }
        doc.raft = raft;
        doc.raft_kind = raft_kind;
        doc.raft_mm = raft_mm;
        doc.raft_margin = raft_margin;
        doc.raft_angle = raft_angle;
        doc.braces_on = braces_on;
        doc.brace_dist = brace_dist;
        doc.brace_angle = brace_angle;
        doc.support_lift_mm = support_lift_mm;
        doc.platform_only = platform_only;
        let plate = Vec3::new(machine.size_x, machine.size_y, machine.size_z);
        let mut gpu_note = None;
        let startup = format!("Ready · {}", machine.name);
        let renderer = cc
            .gl
            .as_ref()
            .and_then(|gl| match Renderer::new(gl.as_ref()) {
                Ok(renderer) => Some(Arc::new(Mutex::new(renderer))),
                Err(err) => {
                    let note = format!("OpenGL plate view failed to start: {err}");
                    // Also on the terminal, where a bug report can copy it.
                    eprintln!("Amber: {note}");
                    gpu_note = Some(note);
                    None
                }
            });
        Self {
            machine,
            settings,
            doc,
            camera: Camera::looking_at_plate(plate),
            tool: Tool::Select,
            view: View::Prepare,
            renderer,
            view_cache: ViewCache::new(),
            frame: None,
            draw_gen: 0,
            status: gpu_note.unwrap_or(startup),
            job: None,
            export: None,
            slice: None,
            slice_gen: 0,
            screen_tex: None,
            island_marks: Vec::new(),
            island_stamp: 0,
            island_gen: 0,
            island_drawn: 0,
            picked_drawn: u64::MAX,
            textures_drawn: 0,
            routes_drawn: 0,
            route_check: None,
            preview_index: 0,
            preview_zoom: 0.0,
            preview_center: [0.0, 0.0],
            preview_plate: None,
            preview_pixels: Vec::new(),
            preview_stamp: None,
            preview_tex: None,
            gesture: false,
            export_name: format!("print.{}", machine.extension),
            keep_original: false,
            printer_filter: String::new(),
            resin_filter: String::new(),
            profile_note: String::new(),
            only_profiled,
            part_menu: None,
            part_menu_fresh: false,
            show_overhangs: false,
            copy_count: 2,
            copy_gap: 3.0,
            cut_z: 10.0,
            workshop,
            recent,
            plate_path: None,
            plate_saved: None,
            plates: vec![plates::PlateSlot::shown("Plate 1")],
            active_plate: 0,
            plates_rev: 0,
            move_link: 0,
            plate_rename: None,
            plate_delete: None,
            all_export: None,
            clipboard: None,
            recovery: recovery::Recovery::start(),
            updates: updates::Updates::new(),
            title: String::new(),
            simple_page: 0,
            help_open: false,
            licenses_open: false,
            measure_a: None,
            measure_b: None,
            measure_gen: 0,
            cad: modeling::Cad::default(),
            fixing: fixing::MeshCheck::default(),
            measure_drawn: 0,
            snap_mm: false,
            touch: touch::Touch::default(),
            #[cfg(not(target_os = "android"))]
            drive: drive::Drive::start(&cc.egui_ctx),
            aim: aim::Aim::default(),
            erase_supports: false,
            support_draw: SupportDraw::Single,
            support_anchor: None,
            fin_pen: Default::default(),
            fin_suits: None,
            support_spacing_mm: 2.5,
            edge_spacing_mm: 0.8,
            edge_angle_deg: crate::supports::EdgeFin::default().min_angle_deg,
            edge_fins_sought: Vec::new(),
            edge_fin_mode: true,
            rotate_step_deg: 45.0,
            uniform_scale: true,
            erase_mm: 3.0,
            stroke_saved: false,
            stroke_erased: 0,
            tip_field_for: None,
            plate_view,
            export_as: None,
            cuts_custom: false,
            cut_drag: None,
            cuts_fit_gen: 0,
            hidden_models: HashSet::new(),
            view_rev: 0,
            view_drawn: 0,
            hole_panel_for: None,
            theme_mode,
            dark_scheme,
            light_scheme,
            picked: HashSet::new(),
            selected_supports: HashSet::new(),
            hollowing: false,
            dragging_base: None,
            drag_undo_armed: false,
            press_shift: false,
            marquee: None,
            frame_live: false,
            support_cache: None,
            failed_cursor: 0,
            support_orbit: false,
            hands_off: false,
            touch_twist: 0.0,
            touch_drawing: false,
            text_template,
            text_engrave,
            text_note: String::new(),
            text_armed: false,
            text_dragging: false,
            text_typing: false,
            font_filter: String::new(),
            art_template: None,
            art_engrave: false,
            paint_action: PaintAction::Enforce,
            paint_fill: false,
            paint_radius: 2.0,
            paint_angle: 20.0,
            paint_stroke: None,
            paint_last: None,
            paint_filled: HashSet::new(),
            paint_pointer: None,
            paint_armed: false,
            texture_shelf: texture::Category::Grip,
            texture_template: texture::Texture::default(),
            swatches: std::collections::HashMap::new(),
            reading_picture: None,
            shape: crate::solids::Shape::default(),
            shape_use: ShapeUse::Model,
            // Settings from an older Amber come up to date once: a cube
            // saved without a floor or a lid becomes a light box.
            litho: lithophane::Lithophane::with_settings(
                cc.storage
                    .and_then(|storage| storage.get_string("amber.litho"))
                    .and_then(|raw| serde_json::from_str::<crate::litho::Litho>(&raw).ok())
                    .map(crate::litho::Litho::upgraded)
                    .unwrap_or_else(|| {
                        crate::litho::Litho::for_shape(
                            crate::litho::Shape::Flat,
                            &crate::litho::Litho::default(),
                        )
                    }),
            ),
            carrying: carrying::CarryingCase::with_params(
                cc.storage
                    .and_then(|storage| storage.get_string("amber.carrying"))
                    .and_then(|raw| serde_json::from_str(&raw).ok())
                    .unwrap_or_default(),
            ),
            printers: printers::Printers::default(),
            exposure_test: exposure::ExposureTest::default(),
            pixels: pixels::PixelEditor::default(),
            send_after: None,
            yours: yours::Yours::default(),
            opened: None,
            opening: None,
            importing: std::collections::VecDeque::new(),
            unit_questions: std::collections::VecDeque::new(),
            arrange_after: None,
            mesh_export: None,
        }
    }

    fn plate(&self) -> Vec3 {
        Vec3::new(
            self.machine.size_x,
            self.machine.size_y,
            self.machine.size_z,
        )
    }

    fn invalidate_slice(&mut self) {
        if self.opened.is_some() {
            if self.slice.is_some() && self.slice_gen == self.doc.changed {
                // The settings changed: the opened file's layers take them.
                self.restamp_print_file();
                return;
            }
            // The plate changed: a slice of it takes the file's place.
            self.close_print_file();
        }
        self.pixels.forget();
        self.slice = None;
        self.screen_tex = None;
        self.preview_tex = None;
        self.preview_plate = None;
        self.preview_stamp = None;
    }

    /// The printer the shown layers were drawn for: an opened file's, else
    /// the chosen one.
    fn layer_machine(&self) -> Machine {
        self.opened.as_ref().map_or(self.machine, |o| o.machine)
    }

    /// The slice to write, and the printer its layers were drawn for when
    /// they do not fit the chosen one, so the writer redraws them first.
    fn slice_to_write(&self, slice: &Arc<Slice>) -> (Arc<Slice>, Option<Machine>) {
        let from = self.opened.as_ref().map(|o| o.machine).filter(|&from| {
            !crate::open::same_screen(from, self.machine)
                || slice.width != self.machine.res_x
                || slice.height != self.machine.res_y
        });
        (Arc::clone(slice), from)
    }

    /// Write the models and their supports as a mesh, in the background:
    /// cutting engraving into a model can take a while.
    fn export_plate_mesh(&mut self) {
        if self.mesh_export.is_some() {
            self.status = "Plate mesh export in progress".into();
            return;
        }
        if self.doc.objects.is_empty() {
            self.status = "No models on the plate".into();
            return;
        }
        let stem = self
            .export_name
            .rsplit_once('.')
            .map_or(self.export_name.as_str(), |(stem, _)| stem)
            .to_string();
        let Some(path) = FileDialog::new(Ask::MeshExport)
            .set_file_name(format!("{stem}-supported.3mf"))
            .add_filter("3MF, each model and the supports apart", &["3mf"])
            .add_filter("STL, one mesh", &["stl"])
            .add_filter("OBJ, one mesh", &["obj"])
            .add_filter("DragonFruit scene", &["voxl"])
            .save_file()
        else {
            return;
        };
        let pieces = self.doc.plate_pieces();
        let machine = self.machine;
        let target = path.clone();
        let worker = std::thread::spawn(move || {
            let (parts, notes) = crate::scene::bake_plate(pieces);
            if crate::voxl::is_scene(&target) {
                crate::voxl::write(&target, &parts, "Supports", machine)
                    .map_err(|err| format!("{err:#}"))?;
            } else {
                crate::mesh::save_parts(&parts, &target).map_err(|err| err.to_string())?;
            }
            let triangles: usize = parts.iter().map(|(_, m)| m.triangle_count()).sum();
            let mut line = format!(
                "Wrote {} · {} · {triangles} triangles",
                target.display(),
                plural(parts.len(), "part", "parts")
            );
            for note in notes {
                line = format!("{line} · {note}");
            }
            Ok(line)
        });
        self.status = format!("Writing {}…", path.display());
        self.mesh_export = Some((path, worker));
    }

    fn poll_mesh_export(&mut self, ctx: &egui::Context) {
        let Some((_, worker)) = &self.mesh_export else {
            return;
        };
        if !worker.is_finished() {
            ctx.request_repaint_after(std::time::Duration::from_millis(150));
            return;
        }
        let Some((path, worker)) = self.mesh_export.take() else {
            return;
        };
        self.status = match worker.join() {
            Ok(Ok(line)) => line,
            Ok(Err(err)) => format!("Could not write {}: {err}", path.display()),
            Err(_) => "Plate mesh export failed".into(),
        };
    }

    /// Does again what asked for a file, now that the answer is waiting.
    fn answered(&mut self, ask: Ask) {
        match ask {
            Ask::CaseSave => self.case_save(),
            Ask::ExportModel(id) => self.export_model(id),
            Ask::ExportPrint(force) => self.export_print(force),
            Ask::LayerPicture => self.export_layer_png(),
            Ask::LithoPicture(side) => self.litho_choose(side),
            Ask::LithoPictures => self.litho_choose_many(),
            Ask::MeshExport => self.export_plate_mesh(),
            Ask::OpenModels => self.open_dialog(),
            Ask::OpenPlate => self.open_plate_dialog(),
            Ask::OpenPrint => self.open_print_dialog(),
            Ask::PlatesFolder => self.export_all_plates(),
            Ask::SavePlate => self.save_plate(true),
            // These go on where their button is drawn.
            Ask::CameraPicture(_)
            | Ask::Font
            | Ask::LithoFolder
            | Ask::SvgNew
            | Ask::SvgReplace
            | Ask::TexturePicture => {}
        }
    }

    fn open_print_dialog(&mut self) {
        let extensions = crate::open::extensions();
        if let Some(path) = FileDialog::new(Ask::OpenPrint)
            .add_filter("Print files", &extensions)
            .pick_file()
        {
            self.open_print_file(path);
        }
    }

    /// Read a print file in the background; Preview shows it when read.
    fn open_print_file(&mut self, path: PathBuf) {
        if let Some((reading, _)) = &self.opening {
            self.status = format!("Opening {}…", reading.display());
            return;
        }
        let target = path.clone();
        let worker = std::thread::spawn(move || crate::open::open(&target));
        self.status = format!("Opening {}…", path.display());
        self.opening = Some((path, worker));
    }

    fn poll_opening(&mut self, ctx: &egui::Context) {
        let Some((_, worker)) = &self.opening else {
            return;
        };
        if !worker.is_finished() {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
            return;
        }
        let Some((path, worker)) = self.opening.take() else {
            return;
        };
        match worker.join() {
            Ok(Ok(file)) => self.show_print_file(path, file),
            Ok(Err(err)) => self.status = format!("{err:#}"),
            Err(_) => self.status = "Reading the file failed".into(),
        }
    }

    /// Put an opened print file in Preview, with its printer and settings.
    fn show_print_file(&mut self, path: PathBuf, file: crate::open::PrintFile) {
        if let Some(job) = self.job.take() {
            job.cancel.store(true, Ordering::Relaxed);
        }
        self.send_after = None;
        let before = match self.opened.take() {
            Some(opened) => opened.before,
            None => (
                self.machine,
                self.settings.clone(),
                self.export_as,
                self.export_name.clone(),
            ),
        };
        let machine = crate::open::machine_for(&file);
        let mut settings = file.settings.clone();
        settings.price_per_liter = before.1.price_per_liter;
        self.machine = machine;
        self.export_as = (machine.default_format() != file.format).then_some(file.format);
        self.settings = settings.clone();
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("print")
            .to_string();
        let ext = if self.export_as.is_some() || machine.id == "opened-print-file" {
            file.extension.clone()
        } else {
            machine.format_extension(self.chosen_format()).to_string()
        };
        self.export_name = format!("{stem}.{ext}");
        let slice = file.slice;
        let layers = slice.layers.len();
        let named = if machine.id == "opened-print-file" {
            "an unlisted printer".to_string()
        } else {
            machine.name.to_string()
        };
        self.status = format!(
            "Opened {} · {} for {named} · {layers} layers · {:.2} ml · {} min",
            path.display(),
            file.kind,
            slice.cured_ml,
            slice.seconds / 60
        );
        for warning in &slice.warnings {
            self.status = format!("{} · {warning}", self.status);
        }
        self.remember_recent(&path);
        self.opened = Some(OpenedPrint {
            path,
            kind: file.kind,
            machine,
            stamps: slice
                .layers
                .iter()
                .map(|l| (l.exposure_s, l.motion))
                .collect(),
            settings,
            before,
        });
        self.pixels.forget();
        self.slice = Some(Arc::new(slice));
        self.slice_gen = self.doc.changed;
        self.screen_tex = None;
        self.preview_tex = None;
        self.preview_plate = None;
        self.preview_stamp = None;
        self.island_marks.clear();
        self.island_gen = self.island_gen.wrapping_add(1);
        self.preview_index = layers.saturating_sub(1);
        self.preview_zoom = 0.0;
        self.view = View::Preview;
        // Print files keep no islands: find them.
        self.hunt_islands();
    }

    /// Close the opened print file and give the window back the printer,
    /// settings and file name it had before.
    fn close_print_file(&mut self) {
        let Some(opened) = self.opened.take() else {
            return;
        };
        let (machine, settings, export_as, export_name) = opened.before;
        self.machine = machine;
        self.settings = settings;
        self.export_as = export_as;
        self.export_name = export_name;
        self.pixels.forget();
        self.slice = None;
        self.screen_tex = None;
        self.preview_tex = None;
        self.preview_plate = None;
        self.preview_stamp = None;
        self.status = format!(
            "Closed {} · back to {}",
            opened.path.display(),
            self.machine.name
        );
    }

    /// The settings changed while a print file is open: its layers take the
    /// new times and trips, or their own again where the settings went back
    /// to the file's. Their height and anti-aliasing are drawn in and stay.
    fn restamp_print_file(&mut self) {
        let Some(opened) = &self.opened else {
            return;
        };
        self.settings.layer_mm = opened.settings.layer_mm;
        self.settings.anti_alias = opened.settings.anti_alias;
        let Some(shared) = self.slice.as_mut() else {
            return;
        };
        let slice = Arc::make_mut(shared);
        let n = slice.layers.len();
        let new_times = crate::open::times_differ(&opened.settings, &self.settings, n);
        let new_trips = crate::open::trips_differ(&opened.settings, &self.settings, n);
        for (layer, &(exposure, motion)) in slice.layers.iter_mut().zip(&opened.stamps) {
            layer.exposure_s = exposure;
            layer.motion = motion;
        }
        if new_times {
            slice.apply_exposures(&self.settings);
        }
        if new_trips {
            slice.apply_moves(&self.settings);
        }
        slice.seconds = crate::open::estimate_seconds(slice, &self.settings);
        slice.weight_g = slice.cured_ml * self.settings.density_g_ml;
        self.status = format!(
            "{} · {} layers · {:.2} ml · {} min",
            opened.path.display(),
            n,
            slice.cured_ml,
            slice.seconds / 60
        );
    }

    /// What the Slice panel says while a print file is open.
    fn print_file_note(&mut self, ui: &mut egui::Ui) {
        let Some(opened) = &self.opened else {
            return;
        };
        let name = opened
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("the file")
            .to_string();
        let drawn = if opened.machine.id == "opened-print-file" {
            format!("{}×{} pixels", opened.machine.res_x, opened.machine.res_y)
        } else {
            opened.machine.name.to_string()
        };
        let refit = !crate::open::same_screen(opened.machine, self.machine);
        let mut close = false;
        ui.group(|ui| {
            ui.strong(format!("{name} · {}", opened.kind));
            ui.label(format!(
                "Drawn for {drawn} · layer height and anti-aliasing fixed"
            ));
            if refit {
                ui.colored_label(
                    ui.visuals().warn_fg_color,
                    format!("Redrawn for {} on export", self.machine.name),
                );
            }
            close = ui
                .button("Close print file")
                .on_hover_text("Return to the plate with the previous printer and settings")
                .clicked();
        });
        if close {
            self.close_print_file();
            self.view = View::Prepare;
        }
    }

    fn poll_job(&mut self, ctx: &egui::Context) {
        let Some(job) = &self.job else {
            return;
        };
        ctx.request_repaint();
        let finished = job.done.lock().ok().and_then(|mut guard| guard.take());
        let Some(result) = finished else {
            let done = job.progress.load(Ordering::Relaxed);
            let total = job.total.load(Ordering::Relaxed).max(1);
            let eta = slice_eta(job.started, done, total);
            self.status = format!("Slicing layer {done} of {total}…{eta}");
            return;
        };
        let generation = job.generation;
        let export_after = job.export_after;
        self.job = None;
        match result {
            Ok(slice) if generation == self.doc.changed => {
                let layers = slice.layers.len();
                let islands: usize = slice.layers.iter().map(|l| l.islands.len()).sum();
                let minutes = slice.seconds / 60;
                let mut line = format!(
                    "Sliced {layers} layers · {:.2} ml · {minutes} min · {}",
                    slice.cured_ml,
                    plural(islands, "island", "islands")
                );
                if self.settings.price_per_liter > 0.0 {
                    let cost = slice.cured_ml / 1000.0 * self.settings.price_per_liter;
                    line = format!(
                        "{line} · {cost:.2} at {:.2}/L",
                        self.settings.price_per_liter
                    );
                }
                self.status = line;
                if !slice.warnings.is_empty() {
                    self.status = format!("{} · {}", self.status, slice.warnings.join(" · "));
                }
                self.island_marks = slice::island_contacts(
                    slice.layers.iter().flat_map(|layer| {
                        layer
                            .islands
                            .iter()
                            .map(|island| (island.x_mm, island.y_mm, island.z_mm))
                    }),
                    0.8,
                );
                self.island_stamp = self.model_stamp();
                self.island_gen = self.island_gen.wrapping_add(1);
                if !self.island_marks.is_empty() {
                    self.status = format!(
                        "{} · {} on the plate",
                        self.status,
                        plural(
                            self.island_marks.len(),
                            "red island mark",
                            "red island marks"
                        )
                    );
                }
                if !slice.cups.is_empty() {
                    self.status = format!(
                        "{} · {} on the plate",
                        self.status,
                        plural(slice.cups.len(), "blue cup ring", "blue cup rings")
                    );
                }
                self.pixels.forget();
                self.slice = Some(Arc::new(slice));
                self.screen_tex = None;
                self.slice_gen = generation;
                self.preview_index = layers.saturating_sub(1);
                self.preview_plate = None;
                self.view = View::Preview;
                if export_after {
                    self.export_print(None);
                }
                if let Some((printer, start)) = self.send_after.take() {
                    self.send_to_printer(&printer, start, true);
                }
            }
            Ok(_) => {
                self.send_after = None;
                self.status = "Plate changed while slicing · slice again".into();
            }
            Err(err) => {
                self.send_after = None;
                self.status = err;
            }
        }
    }

    fn start_slice(&mut self, export_after: bool) {
        if self.job.is_some() {
            return;
        }
        if self.doc.objects.is_empty() && self.doc.supports.is_empty() {
            self.status = if self.opened.is_some() {
                "Showing a print file · add a model to slice".into()
            } else {
                "No models on the plate".into()
            };
            return;
        }
        // Slicing the plate puts its layers where the opened file's were.
        self.close_print_file();
        let groups = self.doc.solid_groups();
        let drains = self.doc.drain_inputs();
        let machine = self.machine;
        let settings = self.settings.clone();
        let progress = Arc::new(AtomicU32::new(0));
        let cancel = Arc::new(AtomicBool::new(false));
        let done = Arc::new(Mutex::new(None));
        let generation = self.doc.changed;
        let max_z = groups
            .iter()
            .flat_map(|g| &g.solids)
            .flat_map(|s| s.vertices.iter().map(|v| v[2]))
            .fold(0.0f32, f32::max);
        // Models with their own exposure slice once per time.
        let passes = slice::stack::times(&groups, &settings).len().max(1) as u32;
        let total = Arc::new(AtomicU32::new(
            ((max_z / settings.layer_mm.max(0.01)).ceil() as u32).max(1) * passes,
        ));
        let progress_thread = Arc::clone(&progress);
        let cancel_thread = Arc::clone(&cancel);
        let done_thread = Arc::clone(&done);
        let total_thread = Arc::clone(&total);
        std::thread::spawn(move || {
            // A fault inside the slicer still ends the job, so the window
            // does not wait on it for ever.
            let result = crate::in_work_pool(move || {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    if settings.variable_layers && passes == 1 {
                        let solids: Vec<slice::Solid> =
                            groups.iter().flat_map(|g| g.solids.clone()).collect();
                        let planned = slice::heights::plan(&solids, &settings.sanitized(), max_z);
                        total_thread.store(planned.len().max(1) as u32, Ordering::Relaxed);
                    }
                    slice::stack::slice_groups(
                        groups,
                        &drains,
                        machine,
                        &settings,
                        Some(cancel_thread),
                        Some(progress_thread),
                    )
                }))
            })
            .unwrap_or_else(|_| Err("Slicing failed · plate unchanged · try again".into()));
            if let Ok(mut guard) = done_thread.lock() {
                *guard = Some(result);
            }
        });
        self.job = Some(Job {
            progress,
            total,
            cancel,
            done,
            generation,
            export_after,
            started: std::time::Instant::now(),
        });
        self.status = "Slicing…".into();
    }

    /// Why the plate's models with their own exposure cannot go in a
    /// `format` file, if they cannot.
    pub(super) fn own_exposure_trouble(&self, format: PrintFormat) -> Option<String> {
        if self.opened.is_some()
            || self.doc.own_exposures(self.settings.exposure_s).is_empty()
            || self.machine.stacks_exposures(format)
        {
            return None;
        }
        Some(formats::no_steps(self.machine, format))
    }

    fn chosen_format(&self) -> PrintFormat {
        self.export_as
            .unwrap_or_else(|| self.machine.default_format())
    }

    fn set_export_ext(&mut self, ext: &str) {
        let stem = self
            .export_name
            .rsplit_once('.')
            .map(|(stem, _)| stem)
            .unwrap_or(self.export_name.as_str());
        self.export_name = format!("{stem}.{ext}");
    }

    fn format_combo(&mut self, ui: &mut egui::Ui) {
        let auto = self.machine.default_format();
        let mut pick = self.export_as;
        let selected = match self.export_as {
            None => format!("{} (this printer)", auto.label()),
            Some(format) => format.label().to_string(),
        };
        ui.label("File format");
        egui::ComboBox::from_id_salt("file-format")
            .selected_text(selected)
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut pick, None, format!("{} (this printer)", auto.label()));
                for format in PrintFormat::ALL {
                    ui.selectable_value(&mut pick, Some(format), format.label());
                }
            });
        if pick != self.export_as {
            self.export_as = pick;
            let ext = self.machine.format_extension(self.chosen_format());
            self.set_export_ext(ext);
        }
        self.ctb_version_combo(ui);
        self.photon_version_combo(ui);
        self.cxdlp_version_combo(ui);
    }

    /// HALOT firmware from 2022 on reads version 3; the first HALOT One
    /// firmware only version 2.
    fn cxdlp_version_combo(&mut self, ui: &mut egui::Ui) {
        if self.chosen_format() != PrintFormat::Cxdlp {
            return;
        }
        let current = self.machine.cxdlp_version.clamp(2, 3);
        let mut pick = current;
        egui::ComboBox::from_label("CXDLP version")
            .selected_text(format!("v{current}"))
            .show_ui(ui, |ui| {
                for v in [2, 3] {
                    ui.selectable_value(&mut pick, v, format!("v{v}"));
                }
            })
            .response
            .on_hover_text("Older firmware may need v2");
        if pick != current {
            self.machine.cxdlp_version = pick;
        }
    }

    /// Photon Workshop suffixes accept one to four container versions.
    /// Older firmware lists only the older ones.
    fn photon_version_combo(&mut self, ui: &mut egui::Ui) {
        if self.chosen_format() != PrintFormat::Photon || !self.machine.native_photon {
            return;
        }
        let ext = self.machine.format_extension(PrintFormat::Photon);
        let versions = crate::photon::versions_for_extension(ext);
        if versions.len() < 2 {
            return;
        }
        let current = self.machine.photon_file_version();
        let mut pick = current;
        egui::ComboBox::from_label("Photon file version")
            .selected_text(format!("v{current}"))
            .show_ui(ui, |ui| {
                for &v in versions {
                    ui.selectable_value(&mut pick, v, format!("v{v}"));
                }
            })
            .response
            .on_hover_text("Older firmware may need an older version");
        if pick != current {
            self.machine.photon_version = pick;
        }
    }

    /// Chitu boards differ in which CTB version they list. The catalog picks
    /// one per printer; this lets a user follow their firmware instead.
    fn ctb_version_combo(&mut self, ui: &mut egui::Ui) {
        let format = self.chosen_format();
        if !matches!(format, PrintFormat::Ctb | PrintFormat::CtbEncrypted)
            || self.machine.format_name == "GKTWO"
        {
            return;
        }
        let versions: &[u32] = if format == PrintFormat::CtbEncrypted {
            &[4, 5]
        } else {
            &[2, 3, 4, 5]
        };
        let current = self.machine.ctb_kind(format);
        let mut pick = current.version();
        egui::ComboBox::from_label("CTB version")
            .selected_text(current.label())
            .show_ui(ui, |ui| {
                for &v in versions {
                    let label = if format == PrintFormat::CtbEncrypted {
                        format!("Encrypted v{v}")
                    } else {
                        format!("v{v}")
                    };
                    ui.selectable_value(&mut pick, v, label);
                }
            })
            .response
            .on_hover_text("Match the version the printer's own slicer writes");
        if pick != current.version() {
            self.machine.ctb_version = pick;
        }
    }

    fn export_print(&mut self, force: Option<PrintFormat>) {
        if let Some(export) = &self.export {
            self.status = format!("Already exporting {}", export.path.display());
            return;
        }
        let Some(slice) = &self.slice else {
            self.start_slice(true);
            return;
        };
        if self.slice_gen != self.doc.changed {
            self.start_slice(true);
            return;
        }
        let chosen = force.unwrap_or_else(|| self.chosen_format());
        let ext = self.machine.format_extension(chosen);
        let mut name = sanitize_filename(&self.export_name, ext);
        if chosen == PrintFormat::Photon {
            name = short_name(&name, PHOTON_NAME);
        }
        let mut dialog = FileDialog::new(Ask::ExportPrint(force)).set_file_name(&name);
        let mut seen: Vec<&str> = Vec::new();
        for format in std::iter::once(chosen).chain(PrintFormat::ALL) {
            let filter_ext = self.machine.format_extension(format);
            if seen.contains(&filter_ext) {
                continue;
            }
            seen.push(filter_ext);
            dialog =
                dialog.add_filter(format!("{} (.{filter_ext})", format.label()), &[filter_ext]);
        }
        let Some(path) = dialog.save_file() else {
            return;
        };
        let format = formats::format_for_path(&path, chosen);
        if let Some(why) = self.own_exposure_trouble(format) {
            self.status = why;
            return;
        }
        let bytes = slice_bytes(slice);
        let (slice, from) = self.slice_to_write(slice);
        let (machine, settings) = (self.machine, self.settings.clone());
        let target = path.clone();
        let worker = std::thread::spawn(move || {
            crate::in_work_pool(move || {
                write_print(&target, slice, from, machine, &settings, format)
            })
        });
        self.status = format!("Writing {}…", path.display());
        self.export = Some(Export {
            path,
            format,
            bytes,
            started: std::time::Instant::now(),
            worker,
        });
    }

    /// Report a finished export. While it runs, keep the status ticking.
    fn poll_export(&mut self, ctx: &egui::Context) {
        let Some(export) = &self.export else {
            return;
        };
        if !export.worker.is_finished() {
            let seconds = export.started.elapsed().as_secs();
            self.status = format!("Writing {}… {seconds} s", export.path.display());
            ctx.request_repaint_after(std::time::Duration::from_millis(200));
            return;
        }
        let Some(export) = self.export.take() else {
            return;
        };
        let result = export
            .worker
            .join()
            .unwrap_or_else(|_| Err(std::io::Error::other("the writer stopped unexpectedly")));
        let long = export.format == PrintFormat::Photon
            && export
                .path
                .file_name()
                .is_some_and(|n| n.to_string_lossy().chars().count() > PHOTON_NAME);
        self.status = match result {
            Ok(()) if long => format!(
                "Wrote {} · {} reads names of up to {PHOTON_NAME} characters, so give the file a shorter one",
                export.path.display(),
                self.machine.name
            ),
            Ok(()) => format!(
                "Wrote {} · {:.1} MB in {:.1} s · {}",
                export.path.display(),
                export.bytes as f64 / 1_048_576.0,
                export.started.elapsed().as_secs_f32(),
                formats::describe(self.machine, export.format)
            ),
            Err(err) => format!("Could not write {}: {err}", export.path.display()),
        };
    }

    /// The picture the printer lists the file with, once there is a slice.
    fn screen_preview(&mut self, ui: &mut egui::Ui) {
        let Some(slice) = &self.slice else {
            return;
        };
        if slice.thumbnail.width == 0 {
            return;
        }
        let (w, h) = (320usize, 240usize);
        let tex = self.screen_tex.get_or_insert_with(|| {
            let rgb: Vec<u8> = slice
                .thumbnail
                .fit(w as u32, h as u32)
                .into_iter()
                .flatten()
                .collect();
            ui.ctx().load_texture(
                "screen-preview",
                egui::ColorImage::from_rgb([w, h], &rgb),
                egui::TextureOptions::LINEAR,
            )
        });
        ui.label("The printer lists the file with this picture:");
        let width = ui.available_width().min(w as f32);
        ui.add(
            egui::Image::new(&*tex)
                .fit_to_exact_size(egui::vec2(width, width * h as f32 / w as f32))
                .corner_radius(4.0),
        );
    }

    fn export_layer_png(&mut self) {
        let Some(slice) = &self.slice else {
            self.status = "Slice before exporting a layer".into();
            return;
        };
        let layer = &slice.layers[self.preview_index.min(slice.layers.len().saturating_sub(1))];
        let Ok((w, h, mut rgba)) =
            slice::preview_rgba(&layer.rle, slice.width, slice.height, 1600, &layer.islands)
        else {
            self.status = "Could not decode the layer".into();
            return;
        };
        let (flip_x, flip_y) = slice::plate_axis_flips(self.layer_machine());
        slice::flip_rgba(&mut rgba, w, h, flip_x, flip_y);
        let Some(path) = FileDialog::new(Ask::LayerPicture)
            .set_file_name(format!("layer_{:04}.png", layer.index))
            .add_filter("PNG", &["png"])
            .save_file()
        else {
            return;
        };
        match write_png(&path, w, h, &rgba) {
            Ok(()) => self.status = format!("Wrote {}", path.display()),
            Err(err) => self.status = err,
        }
    }

    fn import_path(&mut self, path: PathBuf) {
        let ext = path
            .extension()
            .and_then(|ext| ext.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        if ext == "amber" {
            self.open_plate_file(path);
            return;
        }
        if crate::voxl::is_scene(&path) {
            self.open_scene_file(&path);
            return;
        }
        if crate::open::can_open(&path) {
            self.open_print_file(path);
            return;
        }
        // A picture becomes a lithophane.
        if self.litho_dropped(&path) {
            self.tool = Tool::Lithophane;
            self.view = View::Design;
            return;
        }
        if ext == "svg" || ext == "svgz" {
            let keep = self.art_template.as_ref().and_then(|t| t.art.clone());
            if let Some(art) = self.load_svg(&path, keep.as_ref()) {
                self.set_art_template(art);
                self.tool = Tool::Svg;
                self.view = View::Design;
            }
            return;
        }
        self.close_print_file();
        let target = path.clone();
        let worker = std::thread::spawn(move || crate::mesh::load_meshes(&target));
        self.status = format!("Opening {}…", path.display());
        self.importing.push_back((path, worker, false));
    }

    /// Puts each model file on the plate once it has been read, in the
    /// order the files were opened. A model that came in tiny and has not
    /// had its unit said yet waits for an answer instead.
    fn poll_importing(&mut self, ctx: &egui::Context) {
        while self
            .importing
            .front()
            .is_some_and(|(_, worker, _)| worker.is_finished())
        {
            let Some((path, worker, unit_said)) = self.importing.pop_front() else {
                break;
            };
            match worker.join() {
                Ok(Ok(parts)) if !unit_said => {
                    if let Some(size) = crate::mesh::looks_too_small(&path, &parts) {
                        self.status = format!("Waiting for the unit of {}", path.display());
                        self.unit_questions.push_back(UnitQuestion { path, size });
                    } else {
                        self.add_imported(&path, Ok(parts));
                    }
                }
                Ok(read) => self.add_imported(&path, read),
                Err(_) => {
                    self.status = format!("Could not import {}: reading it failed", path.display())
                }
            }
        }
        if !self.importing.is_empty() {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
            return;
        }
        if !self.unit_questions.is_empty() {
            return;
        }
        if let Some(before) = self.arrange_after.take()
            && self.doc.objects.len() > before + 1
        {
            self.doc
                .auto_layout(self.machine.size_x, self.machine.size_y);
            self.invalidate_slice();
        }
    }

    fn add_imported(&mut self, path: &Path, read: anyhow::Result<Vec<(String, Mesh)>>) {
        if read.is_ok() {
            // A print file opened while this one was read gives way to the
            // plate again.
            self.close_print_file();
        }
        match read.map(|parts| self.doc.add_imported(parts)) {
            Ok(ids) => {
                let (x, y) = (self.machine.size_x, self.machine.size_y);
                // A 3MF file's objects keep their places around each other
                // when they fit the plate.
                let fits = self.doc.center_group_on_plate(&ids, x, y);
                if fits {
                    // Models that touch are set down as one stack: a part
                    // the file stands on its supports stays on them.
                    self.doc.drop_stacks(&ids);
                } else {
                    self.doc.auto_layout(x, y);
                    for &id in &ids {
                        self.doc.drop_object(id);
                    }
                }
                self.export_name = default_export_name(&self.doc, self.machine.extension);
                self.invalidate_slice();
                self.remember_recent(path);
                self.status = match ids.len() {
                    1 => format!("Imported {}", path.display()),
                    n if fits => format!("Imported {} · {n} models", path.display()),
                    n => format!(
                        "Imported {} · {n} models, spread out to fit the plate",
                        path.display()
                    ),
                };
                self.view = View::Prepare;
                for &id in &ids {
                    self.check_opened(id);
                }
            }
            Err(err) => self.status = format!("Could not import {}: {err:#}", path.display()),
        }
    }

    /// Files picked together, dropped together, named on the command line
    /// or handed over by a file manager. Models from several files are
    /// arranged on the plate once the last is in.
    fn open_files(&mut self, files: Vec<PathBuf>) {
        if files.len() > 1 {
            self.arrange_after = Some(self.doc.objects.len());
        }
        for path in files {
            self.import_path(path);
        }
    }

    fn plate_data(&self) -> PlateData {
        // A print file shown in Preview brings its own printer and
        // settings. The plate keeps the window's.
        let (machine, settings) = match &self.opened {
            Some(opened) => (&opened.before.0, &opened.before.1),
            None => (&self.machine, &self.settings),
        };
        let first = self.plate_doc(0);
        let more = (1..self.plates.len())
            .map(|i| {
                let doc = self.plate_doc(i);
                plate::PlateBody {
                    objects: doc.objects.clone(),
                    supports: doc.supports.clone(),
                    drains: doc.drains.clone(),
                }
            })
            .collect();
        // One plate keeps the file as before, unless it was renamed.
        let names = if self.plates.len() > 1 || self.plates[0].name != "Plate 1" {
            self.plates.iter().map(|p| p.name.clone()).collect()
        } else {
            Vec::new()
        };
        PlateData {
            machine_id: machine.id.to_string(),
            rotate_180: machine.rotate_180,
            mirror_x: machine.mirror_x,
            mirror_y: machine.mirror_y,
            settings: settings.clone(),
            objects: first.objects.clone(),
            supports: first.supports.clone(),
            drains: first.drains.clone(),
            more,
            names,
            shown: self.active_plate,
        }
    }

    fn save_plate(&mut self, ask: bool) {
        let path = if ask || self.plate_path.is_none() {
            let name = self
                .plate_path
                .as_ref()
                .and_then(|path| path.file_name())
                .and_then(|name| name.to_str())
                .unwrap_or("plate.amber")
                .to_string();
            let Some(path) = FileDialog::new(Ask::SavePlate)
                .set_file_name(name)
                .add_filter("Amber plate", &["amber"])
                .save_file()
            else {
                return;
            };
            with_amber_extension(path)
        } else {
            self.plate_path
                .clone()
                .unwrap_or_else(|| PathBuf::from("plate.amber"))
        };
        match plate::write_plate(&path, &self.plate_data()) {
            Ok(()) => {
                self.plate_path = Some(path.clone());
                self.plate_saved = Some(self.project_stamp());
                self.remember_recent(&path);
                self.status = format!("Saved plate to {}", path.display());
            }
            Err(err) => self.status = err.to_string(),
        }
    }

    fn open_plate_dialog(&mut self) {
        if let Some(path) = FileDialog::new(Ask::OpenPlate)
            .add_filter("Amber plate", &["amber"])
            .pick_file()
        {
            self.open_plate_file(path);
        }
    }

    fn open_plate_file(&mut self, path: PathBuf) {
        let data = match plate::read_plate(&path) {
            Ok(data) => data,
            Err(err) => {
                self.status = format!("Could not open {}: {err:#}", path.display());
                return;
            }
        };
        let what = plate_contents(&data);
        let machine_id = data.machine_id.clone();
        self.status = if self.apply_plate(data) {
            format!("Opened {} · {what}", path.display())
        } else {
            format!(
                "Opened {} · printer {machine_id} not found, kept {}",
                path.display(),
                self.machine.name
            )
        };
        self.plate_path = Some(path.clone());
        self.plate_saved = Some(self.project_stamp());
        self.remember_recent(&path);
    }

    /// Opens a DragonFruit scene in place of the plates there. It is saved
    /// as an Amber project from then on, under a name of its own.
    fn open_scene_file(&mut self, path: &std::path::Path) {
        let opened = match crate::voxl::read(path, self.machine) {
            Ok(opened) => opened,
            Err(err) => {
                self.status = format!("Could not open {}: {err:#}", path.display());
                return;
            }
        };
        let mut plate = opened.plate;
        let what = plate_contents(&plate);
        plate.settings = self.settings.clone();
        let printer = catalog::find(&plate.machine_id).filter(|p| p.id != self.machine.id);
        if let Some(profile) = printer {
            plate.settings.follow_printer(profile);
        }
        self.apply_plate(plate);
        self.status = format!("Opened {} · {what}", path.display());
        if let (Some(name), false) = (&opened.printer, opened.known) {
            self.status += &format!(" · made for {name}, kept {}", self.machine.name);
        }
        for note in &opened.notes {
            self.status += &format!(" · {note}");
        }
        self.plate_path = None;
        self.plate_saved = None;
        self.remember_recent(path);
    }

    /// Puts a plate on the bed in place of the one there, with its printer
    /// and settings. False when its printer is not in the catalog, and the
    /// window's printer was kept.
    fn apply_plate(&mut self, data: PlateData) -> bool {
        self.close_print_file();
        let found = catalog::find(&data.machine_id);
        if let Some(profile) = found {
            self.machine = Machine::from_profile(profile);
            self.export_as = None;
            self.machine.rotate_180 = data.rotate_180;
            self.machine.mirror_x = data.mirror_x;
            self.machine.mirror_y = data.mirror_y;
        }
        self.settings = data.settings;
        if let Some(job) = self.job.take() {
            job.cancel.store(true, Ordering::Relaxed);
        }
        self.doc
            .load_plate(data.objects, data.supports, data.drains);
        // The project's other plates come with it, in their order.
        let name = |i: usize| {
            data.names
                .get(i)
                .cloned()
                .unwrap_or_else(|| format!("Plate {}", i + 1))
        };
        self.plates = vec![plates::PlateSlot::shown(name(0))];
        self.active_plate = 0;
        self.plate_rename = None;
        self.picked.clear();
        self.selected_supports.clear();
        self.hidden_models.clear();
        for (k, body) in data.more.into_iter().enumerate() {
            let mut doc = self.doc.empty_like();
            doc.load_plate(body.objects, body.supports, body.drains);
            self.plates.push(plates::PlateSlot {
                name: name(k + 1),
                doc: Some(doc),
            });
        }
        self.plates_rev = self.plates_rev.wrapping_add(1);
        if data.shown > 0 {
            self.show_plate(data.shown);
        }
        self.export_name = default_export_name(&self.doc, self.machine.extension);
        self.camera = Camera::looking_at_plate(self.plate());
        self.invalidate_slice();
        self.view = View::Prepare;
        self.simple_page = 0;
        found.is_some()
    }

    /// The change count the plate's copy should hold, or `None` when
    /// nothing is worth keeping: an empty plate, or one saved and unchanged
    /// since.
    fn recovery_wanted(&self) -> Option<u64> {
        let stamp = self.project_stamp();
        let saved = self.plate_saved == Some(stamp);
        (!self.project_empty() && !saved).then_some(stamp)
    }

    /// Keeps the plate's copy up to date a moment after each change.
    /// The plate's file and whether it changed since it was saved, or the
    /// print file open, before Amber's own name.
    fn window_title(&self) -> String {
        let amber = format!("Amber {}", crate::VERSION);
        let file_name = |path: &std::path::Path| {
            path.file_name().map_or_else(
                || path.display().to_string(),
                |n| n.to_string_lossy().into_owned(),
            )
        };
        if let Some(opened) = &self.opened {
            return format!("{} · {amber}", file_name(&opened.path));
        }
        let plate = self
            .shown_plate_name()
            .map(|name| format!(" · {name}"))
            .unwrap_or_default();
        if let Some(path) = &self.plate_path {
            let edited = if self.plate_saved == Some(self.project_stamp()) {
                ""
            } else {
                " · edited"
            };
            return format!("{}{edited}{plate} · {amber}", file_name(path));
        }
        if self.doc.objects.is_empty() {
            return match self.shown_plate_name() {
                Some(name) => format!("{name} · {amber}"),
                None => amber,
            };
        }
        let names: Vec<String> = self
            .doc
            .objects
            .iter()
            .map(|obj| obj.name.clone())
            .collect();
        format!("{}{plate} · {amber}", recovery::models(&names))
    }

    fn poll_recovery(&mut self, ctx: &egui::Context) {
        let wanted = self.recovery_wanted();
        match self.recovery.due(wanted, std::time::Instant::now()) {
            recovery::Due::Nothing => {}
            recovery::Due::Later(wait) => ctx.request_repaint_after(wait),
            recovery::Due::Write(generation) => {
                let data = self.plate_data();
                self.recovery
                    .write(generation, data, self.plate_path.clone());
                ctx.request_repaint_after(std::time::Duration::from_millis(200));
            }
            recovery::Due::Remove => self.recovery.remove(),
        }
    }

    /// Puts back the plate a closed window left.
    fn restore_plate(&mut self) {
        let Some(offer) = &self.recovery.offer else {
            return;
        };
        let from = offer.summary.from.clone();
        let Some(copy) = self.recovery.offered_copy() else {
            return;
        };
        let data = match plate::read_plate(&copy) {
            Ok(data) => data,
            Err(err) => {
                // Left where it is rather than deleted.
                self.recovery.offer = None;
                self.status = format!("Last plate could not be read · {err}");
                return;
            }
        };
        let what = plate_contents(&data);
        let machine_id = data.machine_id.clone();
        self.status = if self.apply_plate(data) {
            format!("Restored the last plate · {what}")
        } else {
            format!(
                "Restored the last plate · printer {machine_id} not found, kept {}",
                self.machine.name
            )
        };
        // Save goes back to the file the plate came from, if it had one.
        self.plate_path = from;
        self.plate_saved = None;
        self.recovery.adopt(self.project_stamp());
    }

    /// Started in place of a window that closed for an update: what it had
    /// open is opened without asking.
    fn take_over(&mut self) {
        self.restore_plate();
        self.status = format!(
            "This is Amber {} · what's new: Help › Updates",
            crate::VERSION
        );
    }

    /// The plate's copy offered at the top of the window while the bed is empty.
    fn recovery_banner(&mut self, ui: &mut egui::Ui) {
        let Some(offer) = &self.recovery.offer else {
            return;
        };
        let text = offer.describe();
        let (mut restore, mut discard) = (false, false);
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new(egui_phosphor::regular::CLOCK_COUNTER_CLOCKWISE)
                    .color(ui.visuals().selection.bg_fill),
            );
            ui.label(format!("Last plate · {text}"));
            restore = ui
                .button("Restore")
                .on_hover_text("Put it back on the bed")
                .clicked();
            discard = ui
                .button("Discard")
                .on_hover_text("Delete the copy")
                .clicked();
        });
        if restore {
            self.restore_plate();
        } else if discard {
            self.recovery.discard();
            self.status = "Last plate discarded".into();
        }
    }

    fn open_dialog(&mut self) {
        if let Some(paths) = FileDialog::new(Ask::OpenModels)
            .add_filter("Meshes", &["stl", "obj", "3mf", "ply"])
            .add_filter("SVG drawings", &["svg", "svgz"])
            .pick_files()
        {
            self.open_files(paths);
        }
    }

    /// Models, plates and print files together, as when dropped on the window.
    fn open_anything(&mut self) {
        let mut kinds: Vec<String> = ["stl", "obj", "3mf", "ply", "svg", "svgz", "amber", "voxl"]
            .map(String::from)
            .into();
        kinds.extend(crate::open::extensions().iter().map(|e| e.to_string()));
        if let Some(paths) = FileDialog::new(Ask::OpenModels)
            .add_filter("Models, plates and print files", &kinds)
            .pick_files()
        {
            self.open_files(paths);
        }
    }

    fn add_builtin(&mut self, kind: &str) {
        self.close_print_file();
        let plate = self.plate();
        let (name, mesh) = if kind == "cube" {
            ("20 mm cube".to_string(), calibration_cube(plate.x, plate.y))
        } else {
            (
                "Overhang bridge".to_string(),
                overhang_bridge(plate.x, plate.y),
            )
        };
        self.status = format!("Added {name}");
        let id = self.doc.add_mesh(name, mesh);
        self.doc.centre_pivot(id);
        self.picked.clear();
        self.picked.insert(id);
        self.note_added();
    }

    fn add_shape(&mut self, name: &str, mesh: crate::mesh::Mesh) {
        self.close_print_file();
        let mut mesh = mesh;
        let plate = self.plate();
        fit_on_plate(&mut mesh, plate);
        for v in &mut mesh.vertices {
            v[0] += plate.x * 0.5;
            v[1] += plate.y * 0.5;
        }
        let id = self.doc.add_mesh(name.to_string(), mesh);
        self.doc.centre_pivot(id);
        self.picked.clear();
        self.picked.insert(id);
        self.status = format!("Added {name}");
        self.note_added();
    }

    fn note_added(&mut self) {
        self.export_name = default_export_name(&self.doc, self.machine.extension);
        self.invalidate_slice();
        self.view = View::Prepare;
    }

    fn shown_scheme(&self) -> Scheme {
        if self.theme_mode == ThemeMode::Light {
            self.light_scheme
        } else {
            self.dark_scheme
        }
    }

    fn theme_menu(&mut self, ui: &mut egui::Ui) {
        ui.label("Theme");
        ui.horizontal(|ui| {
            if ui
                .selectable_label(self.theme_mode == ThemeMode::Dark, "Dark")
                .clicked()
            {
                self.theme_mode = ThemeMode::Dark;
            }
            if ui
                .selectable_label(self.theme_mode == ThemeMode::Light, "Light")
                .clicked()
            {
                self.theme_mode = ThemeMode::Light;
            }
        });
        ui.label("Dark scheme");
        self.scheme_row(ui, true);
        ui.label("Light scheme");
        self.scheme_row(ui, false);
    }

    fn scheme_row(&mut self, ui: &mut egui::Ui, dark: bool) {
        ui.horizontal_wrapped(|ui| {
            for scheme in Scheme::all() {
                let on = if dark {
                    self.dark_scheme == scheme
                } else {
                    self.light_scheme == scheme
                };
                if ui.selectable_label(on, scheme.label()).clicked() {
                    if dark {
                        self.dark_scheme = scheme;
                    } else {
                        self.light_scheme = scheme;
                    }
                }
            }
        });
    }

    fn pick_model(&mut self, id: u64, multi: bool) {
        if multi {
            if self.picked.contains(&id) {
                self.picked.remove(&id);
                self.doc.selection = self
                    .picked
                    .iter()
                    .min()
                    .copied()
                    .map_or(Selection::None, Selection::Object);
                self.touch_view();
                return;
            }
            self.picked.insert(id);
            if self.cad.base.is_none() {
                self.cad.base = Some(id);
            }
        } else {
            self.picked.clear();
            self.picked.insert(id);
            // The model clicked first is the one Combine keeps.
            self.cad.base = Some(id);
        }
        self.doc.selection = Selection::Object(id);
        self.touch_view();
    }

    /// Selects every visible top-level model on the active plate.
    fn select_all_models(&mut self) {
        let mut ids: Vec<u64> = Vec::new();
        for obj in &self.doc.objects {
            if self.hidden_models.contains(&obj.id) {
                continue;
            }
            let owner = self.doc.owner(obj.id);
            if !self.hidden_models.contains(&owner) && !ids.contains(&owner) {
                ids.push(owner);
            }
        }
        self.picked.clear();
        self.picked.extend(ids.iter().copied());
        self.cad.base = ids.first().copied();
        self.doc.selection = ids
            .first()
            .copied()
            .map_or(Selection::None, Selection::Object);
        self.touch_view();
        self.status = if ids.is_empty() {
            "No visible models to select".into()
        } else {
            format!("Selected {}", plural(ids.len(), "model", "models"))
        };
    }

    /// Clears the current model or support selection.
    fn clear_selection(&mut self) {
        self.picked.clear();
        self.doc.selection = Selection::None;
        self.touch_view();
    }

    /// Picks the models whose middle shows inside `area` of the view, with
    /// those picked already when `add`. Text goes with its model.
    fn pick_in_box(&mut self, response: &egui::Response, area: egui::Rect, add: bool) {
        let rect = response.rect;
        let aspect = (rect.width() / rect.height().max(1.0)).clamp(0.2, 5.0);
        let view_proj = self.camera.view_proj(aspect);
        let mut ids: Vec<u64> = Vec::new();
        for obj in &self.doc.objects {
            if self.hidden_models.contains(&obj.id) {
                continue;
            }
            let Some((lo, hi)) = Document::world_bounds(obj) else {
                continue;
            };
            let clip = view_proj * ((lo + hi) * 0.5).extend(1.0);
            if clip.w <= 1e-6 {
                continue;
            }
            let ndc = clip.truncate() / clip.w;
            let at = egui::pos2(
                rect.left() + (ndc.x + 1.0) * 0.5 * rect.width(),
                rect.top() + (1.0 - ndc.y) * 0.5 * rect.height(),
            );
            let id = self.doc.owner(obj.id);
            if area.contains(at) && !ids.contains(&id) {
                ids.push(id);
            }
        }
        if !add {
            self.picked.clear();
            self.cad.base = ids.first().copied();
        }
        self.picked.extend(ids.iter().copied());
        match ids.first() {
            Some(&id) => self.doc.selection = Selection::Object(id),
            None if !add => self.doc.selection = Selection::None,
            None => {}
        }
        self.touch_view();
        self.part_menu = None;
        let n = self.picked_ids().len();
        self.status = if n == 0 {
            "No models in the box".into()
        } else {
            format!("{} picked", plural(n, "model", "models"))
        };
    }

    /// Keeps the point the view turns round on the build plate, so
    /// zooming or panning cannot push the orbit pivot off into empty space.
    fn keep_target_near_plate(&mut self) {
        let (x, y, z) = (
            self.machine.size_x,
            self.machine.size_y,
            self.machine.size_z,
        );
        let t = &mut self.camera.target;
        t.x = t.x.clamp(0.0, x);
        t.y = t.y.clamp(0.0, y);
        t.z = t.z.clamp(0.0, z);
    }

    fn picked_ids(&self) -> Vec<u64> {
        let mut ids: Vec<u64> = self
            .picked
            .iter()
            .copied()
            .filter(|id| self.doc.object(*id).is_some())
            .collect();
        if let Selection::Object(id) = self.doc.selection
            && self.doc.object(id).is_some()
            && !ids.contains(&id)
        {
            ids.push(id);
        }
        ids.sort_unstable();
        ids
    }

    fn picked_stamp(&self) -> u64 {
        let mut h = self.picked.len() as u64;
        for &id in &self.picked {
            h ^= id.wrapping_add(17).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        }
        for &id in &self.selected_supports {
            h ^= id.wrapping_add(53).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        }
        h
    }

    fn selected_support_set(&self) -> HashSet<u64> {
        let mut set: HashSet<u64> = self
            .selected_supports
            .iter()
            .copied()
            .filter(|id| self.doc.supports.iter().any(|s| s.id == *id))
            .collect();
        if let Selection::Support(id) = self.doc.selection
            && self.doc.supports.iter().any(|s| s.id == id)
        {
            set.insert(id);
        }
        set
    }

    fn selected_support_ids(&self) -> Vec<u64> {
        let mut ids: Vec<u64> = self.selected_support_set().into_iter().collect();
        ids.sort_unstable();
        ids
    }

    /// All top-level target model IDs for the current selection (all picked
    /// models when multi-selecting, or the single active edit target).
    fn selected_targets(&self) -> Vec<u64> {
        let picked = self.picked_ids();
        if !picked.is_empty() {
            let mut out = Vec::with_capacity(picked.len());
            for id in picked {
                let owner = self.doc.owner(id);
                if !out.contains(&owner) {
                    out.push(owner);
                }
            }
            return out;
        }
        self.doc
            .edit_target()
            .map(|id| vec![self.doc.owner(id)])
            .unwrap_or_default()
    }

    fn delete_selected(&mut self) {
        let sup_ids = self.selected_support_ids();
        if !sup_ids.is_empty()
            && (matches!(self.doc.selection, Selection::Support(_))
                || !self.selected_supports.is_empty())
        {
            self.tip_field_for = None;
            self.delete_tips(&sup_ids);
            return;
        }
        let picked = self.picked_ids();
        if picked.len() > 1 && matches!(self.doc.selection, Selection::Object(_)) {
            let carried = self.doc.lift(&picked, None);
            self.picked.clear();
            self.invalidate_slice();
            self.status = format!("Deleted {}", plural(carried.models(), "model", "models"));
        } else {
            self.doc.delete_selection();
            self.picked.retain(|id| self.doc.object(*id).is_some());
            self.invalidate_slice();
        }
    }

    /// Deletes supports, a fin with any point among them whole. The eraser
    /// is there to take away part of one.
    fn delete_tips(&mut self, ids: &[u64]) {
        let all = self.doc.whole_fins(ids);
        let before = self.doc.support_count();
        self.doc.delete_supports(&all);
        self.selected_supports.retain(|id| !all.contains(id));
        let gone = before - self.doc.support_count();
        if gone == 0 {
            return;
        }
        self.invalidate_slice();
        let fins = all.len() > ids.len();
        self.status = match (gone, fins) {
            (1, true) => "Fin deleted".into(),
            (1, false) => "Tip deleted".into(),
            (n, true) => format!("Deleted {}", plural(n, "support", "supports")),
            (n, false) => format!("Deleted {}", plural(n, "tip", "tips")),
        };
    }

    fn duplicate_selected(&mut self) {
        let picked = self.picked_ids();
        if picked.len() > 1 {
            let carried = self.doc.carry(&picked);
            if !carried.is_empty() {
                let (x, y) = (self.machine.size_x, self.machine.size_y);
                let added = self.doc.put(&carried, x, y, None);
                self.picked = added
                    .iter()
                    .copied()
                    .filter(|&id| {
                        self.doc
                            .object(id)
                            .is_some_and(|o| o.label_host().is_none())
                    })
                    .collect();
                if let Some(&first) = self.picked.iter().min() {
                    self.doc.selection = Selection::Object(first);
                }
                self.doc.touch_xform();
                self.invalidate_slice();
                self.status = format!("Duplicated {}", plural(carried.models(), "model", "models"));
            }
        } else if let Selection::Object(id) = self.doc.selection {
            if let Some(copy_id) = self.doc.duplicate(id) {
                self.picked.clear();
                self.picked.insert(copy_id);
                self.doc.touch_xform();
            }
            self.invalidate_slice();
        }
    }

    fn clear_selected_supports(&mut self, auto_only: bool) {
        let targets = self.selected_targets();
        if targets.is_empty() {
            self.status = "No model selected".into();
            return;
        }
        let changed = if auto_only {
            self.doc.clear_auto_supports_for(&targets)
        } else {
            self.doc.clear_supports_for(&targets)
        };
        if changed {
            self.invalidate_slice();
            self.status = if auto_only {
                if targets.len() > 1 {
                    format!("Automatic tips removed on {} models", targets.len())
                } else {
                    "Automatic tips removed".into()
                }
            } else if targets.len() > 1 {
                format!("All supports removed on {} models", targets.len())
            } else {
                "All supports removed".into()
            };
        } else {
            self.status = if auto_only {
                "No automatic tips to remove".into()
            } else {
                "No supports to remove".into()
            };
        }
    }

    fn clear_all_plate_supports(&mut self) {
        if self.doc.clear_all_plate_supports() {
            self.invalidate_slice();
            self.status = "Removed all supports on the plate".into();
        } else {
            self.status = "No supports on the plate".into();
        }
    }

    fn arrange_rerf(&mut self, id: u64) {
        let plate = self.plate();
        let format = self.chosen_format();
        let anycubic = crate::exposure_test::runs_rerf(self.machine);
        let stepped = !anycubic && self.machine.stacks_exposures(format);
        let times = if stepped {
            let (start, step) = if self.exposure_test.customized {
                (self.exposure_test.start, self.exposure_test.step)
            } else {
                crate::exposure_test::default_start_step(self.settings.exposure_s)
            };
            crate::exposure_test::stepped_times(start, step, 8)
        } else {
            Vec::new()
        };
        match self
            .doc
            .spread_on_rerf_with_times(id, plate.x, plate.y, plate.z, &times)
        {
            Ok(spread) => {
                self.picked.clear();
                self.picked.insert(id);
                self.invalidate_slice();
                let ext = self.machine.format_extension(format);
                if anycubic {
                    self.export_name = format!("R_E_R_F.{ext}");
                } else if stepped {
                    self.export_name = format!("exposure test.{ext}");
                }
                let scale = if spread.scale < 0.99 {
                    format!(" · scaled to {:.0}% to fit", spread.scale * 100.0)
                } else {
                    String::new()
                };
                let exposure = self.settings.exposure_s;
                self.status = if anycubic {
                    format!(
                        "Placed {} copies on the 4 × 2 RERF grid · zone 1 front left at {exposure:.2} s · saves as R_E_R_F{scale}",
                        spread.count
                    )
                } else if stepped {
                    format!(
                        "Placed {} copies on the 4 × 2 RERF grid · stepped {} to {} (zone 1 front left){scale}",
                        spread.count,
                        crate::exposure_test::label(times[0], &times),
                        crate::exposure_test::label(times[times.len() - 1], &times),
                    )
                } else {
                    format!(
                        "Placed {} copies on the 4 × 2 RERF grid · {} exposes every zone at {exposure:.2} s{scale}",
                        spread.count, self.machine.name
                    )
                };
            }
            Err(err) => self.status = err.into(),
        }
    }

    fn handle_keys(&mut self, ctx: &egui::Context) {
        if ctx.egui_wants_keyboard_input() {
            return;
        }
        use egui::{Key, Modifiers};
        // Each shortcut is matched with the keys held when it was pressed,
        // so a quick Ctrl+Z counts even if Ctrl is up by the next frame.
        // Shift versions go first: Ctrl+Z also matches Ctrl+Shift+Z.
        let shortcut = |mods: Modifiers, key: Key| {
            ctx.input_mut(|i| i.consume_shortcut(&egui::KeyboardShortcut::new(mods, key)))
        };
        let save_plate = shortcut(Modifiers::COMMAND | Modifiers::SHIFT, Key::S);
        let save = shortcut(Modifiers::COMMAND, Key::S);
        let redo = shortcut(Modifiers::COMMAND | Modifiers::SHIFT, Key::Z)
            | shortcut(Modifiers::COMMAND, Key::Y);
        let undo = shortcut(Modifiers::COMMAND, Key::Z);
        let deselect_all = shortcut(Modifiers::COMMAND | Modifiers::SHIFT, Key::A);
        let select_all = shortcut(Modifiers::COMMAND, Key::A);
        let duplicate = shortcut(Modifiers::COMMAND, Key::D);
        let open = shortcut(Modifiers::COMMAND, Key::O);
        let slice_now = shortcut(Modifiers::COMMAND, Key::Enter);
        let delete = ctx.input(|i| i.key_pressed(Key::Delete) || i.key_pressed(Key::Backspace));
        let help = ctx.input(|i| i.key_pressed(Key::F1));
        let fit = ctx.input(|i| i.key_pressed(Key::F) && !i.modifiers.command && !i.modifiers.alt);
        let escape = ctx.input(|i| i.key_pressed(Key::Escape));
        let mut escape_handled = false;
        if help {
            self.help_open = true;
        } else if escape && self.help_open {
            self.help_open = false;
            escape_handled = true;
        } else if escape && touch::on() && self.close_window() {
            escape_handled = true;
        } else if escape && touch::on() && self.simple_page != 0 {
            // Back, from the pages that pick a printer or a resin.
            self.simple_page = 0;
            escape_handled = true;
        }
        if fit {
            self.fit_view();
        }
        if self.view != View::Preview && ctx.input(|i| i.modifiers.alt && !i.modifiers.command) {
            for (key, yaw, pitch) in [
                (Key::Num1, 32.0, 28.0),
                (Key::Num2, 0.0, 89.0),
                (Key::Num3, 0.0, -80.0),
                (Key::Num4, 0.0, 0.0),
                (Key::Num5, 180.0, 0.0),
                (Key::Num6, -90.0, 0.0),
                (Key::Num7, 90.0, 0.0),
            ] {
                if ctx.input(|i| i.key_pressed(key)) {
                    self.set_camera_view(yaw, pitch);
                }
            }
        }
        if open {
            self.open_dialog();
        }
        if slice_now && self.job.is_none() {
            self.start_slice(false);
        }
        if save_plate && self.job.is_none() {
            self.save_plate(false);
        }
        if save && self.job.is_none() {
            self.export_print(None);
        }
        // In Preview, undo takes back pixel edits first.
        let in_preview = self.view == View::Preview;
        if !in_preview && select_all {
            self.select_all_models();
        }
        if !in_preview && deselect_all {
            self.clear_selection();
            self.status = "Selection cleared".into();
        }
        let ringing = self.ringing();
        if undo {
            self.undo_here();
        }
        if redo {
            self.redo_here();
        }
        if in_preview && self.pixels.on {
            let (smaller, bigger) = ctx.input(|i| {
                (
                    i.key_pressed(Key::OpenBracket),
                    i.key_pressed(Key::CloseBracket),
                )
            });
            if smaller || bigger {
                self.pixels.resize(bigger);
            }
            if escape && !escape_handled && self.pixels.cancel() {
                self.preview_plate = None;
                self.preview_stamp = None;
                self.status = "Stroke cancelled".into();
                escape_handled = true;
            }
        }
        // Ctrl+C, Ctrl+X and Ctrl+V reach egui as clipboard events.
        let (copy, cut, paste) = ctx.input(|i| {
            i.events
                .iter()
                .fold((false, false, false), |(c, x, v), event| match event {
                    egui::Event::Copy => (true, x, v),
                    egui::Event::Cut => (c, true, v),
                    egui::Event::Paste(_) => (c, x, true),
                    _ => (c, x, v),
                })
        });
        if (copy || cut) && !self.picked_ids().is_empty() {
            self.copy_models(ctx, cut);
        }
        if paste && let Some(copied) = self.clipboard.clone() {
            self.paste_models(&copied);
        }
        if ringing && !slice_now && ctx.input(|i| i.key_pressed(Key::Enter)) {
            self.preview_nodes();
        }
        if delete && !(ringing && self.delete_node()) {
            self.delete_selected();
        }
        if duplicate {
            self.duplicate_selected();
        }
        if !in_preview {
            let plain = ctx.input(|i| !i.modifiers.command && !i.modifiers.alt);
            let shift = ctx.input(|i| i.modifiers.shift);
            if plain && ctx.input(|i| i.key_pressed(Key::H)) {
                if shift {
                    if !self.hidden_models.is_empty() {
                        self.hidden_models.clear();
                        self.touch_view();
                        self.status = "All models shown".into();
                    }
                } else {
                    let picked = self.picked_ids();
                    if !picked.is_empty() {
                        let n = picked.len();
                        for id in picked {
                            self.hidden_models.insert(id);
                        }
                        self.clear_selection();
                        self.touch_view();
                        self.status = format!(
                            "Hidden {} · Shift+H to show all",
                            plural(n, "model", "models")
                        );
                    }
                }
            }
            if plain && self.tool != Tool::Support && ctx.input(|i| i.key_pressed(Key::R)) {
                let picked = self.picked_ids();
                if !picked.is_empty() {
                    let delta = if shift { -90.0 } else { 90.0 };
                    if picked.len() > 1 {
                        self.doc.remember_plate();
                    } else {
                        self.doc.push_xform_undo(picked[0]);
                    }
                    for &id in &picked {
                        let id = self.doc.owner(id);
                        self.doc.keep_floor(id, |obj| {
                            obj.rotation_deg.z = (obj.rotation_deg.z + delta) % 360.0;
                        });
                    }
                    self.doc.touch_xform();
                    self.invalidate_slice();
                    self.status = format!(
                        "Rotated {} {:+.0}°",
                        plural(picked.len(), "model", "models"),
                        delta
                    );
                }
            }
            if escape
                && !escape_handled
                && !(self.view == View::Prepare && self.tool == Tool::Support)
            {
                if self.tool != Tool::Select {
                    self.tool = Tool::Select;
                    self.status = "Select tool".into();
                } else if !self.picked_ids().is_empty() {
                    self.clear_selection();
                    self.status = "Selection cleared".into();
                }
            }
            let step = if shift { 0.1 } else { 1.0 };
            let dx = if ctx.input(|i| i.key_pressed(egui::Key::ArrowLeft)) {
                -step
            } else if ctx.input(|i| i.key_pressed(egui::Key::ArrowRight)) {
                step
            } else {
                0.0
            };
            let dy = if ctx.input(|i| i.key_pressed(egui::Key::ArrowDown)) {
                -step
            } else if ctx.input(|i| i.key_pressed(egui::Key::ArrowUp)) {
                step
            } else {
                0.0
            };
            if dx != 0.0 || dy != 0.0 {
                match self.doc.selection {
                    Selection::Object(id) => {
                        self.tip_field_for = None;
                        let picked = self.picked_ids();
                        if picked.len() > 1 {
                            self.doc.remember_plate();
                            for pid in picked {
                                if let Some(obj) = self.doc.object_mut(pid) {
                                    obj.position.x += dx;
                                    obj.position.y += dy;
                                }
                            }
                        } else {
                            self.doc.push_xform_undo(id);
                            if let Some(obj) = self.doc.object_mut(id) {
                                obj.position.x += dx;
                                obj.position.y += dy;
                            }
                        }
                        self.doc.touch_xform();
                        self.invalidate_slice();
                    }
                    Selection::Support(id) => {
                        let tip = self.doc.supports.iter().find(|s| s.id == id).copied();
                        if let Some(tip) = tip {
                            let (at, _) = self.doc.support_world(&tip);
                            let x = at.x + dx;
                            let y = at.y + dy;
                            if self.doc.tip_can_land(id, x, y) {
                                self.doc.remember_supports();
                                self.tip_field_for = None;
                                let _ = self.doc.reseat_support(id, x, y);
                                self.invalidate_slice();
                                self.status = "Tip moved".into();
                            } else {
                                self.status = "Tip not moved · off the model".into();
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        if self.view == View::Preview
            && let Some(slice) = &self.slice
        {
            let count = slice.layers.len();
            if count > 0 {
                let shift = ctx.input(|i| i.modifiers.shift);
                let step = if shift { 10 } else { 1 };
                let up = ctx.input(|i| {
                    i.key_pressed(egui::Key::ArrowUp) || i.key_pressed(egui::Key::ArrowRight)
                });
                let down = ctx.input(|i| {
                    i.key_pressed(egui::Key::ArrowDown) || i.key_pressed(egui::Key::ArrowLeft)
                });
                let page_up = ctx.input(|i| i.key_pressed(egui::Key::PageUp));
                let page_down = ctx.input(|i| i.key_pressed(egui::Key::PageDown));
                let home = ctx.input(|i| i.key_pressed(egui::Key::Home));
                let end = ctx.input(|i| i.key_pressed(egui::Key::End));
                if up {
                    self.preview_index = (self.preview_index + step).min(count - 1);
                } else if page_up {
                    self.preview_index = (self.preview_index + 10).min(count - 1);
                }
                if down {
                    self.preview_index = self.preview_index.saturating_sub(step);
                } else if page_down {
                    self.preview_index = self.preview_index.saturating_sub(10);
                }
                if home {
                    self.preview_index = 0;
                }
                if end {
                    self.preview_index = count - 1;
                }
            }
        }
        if self.view == View::Prepare && self.tool == Tool::Support {
            self.support_keys(ctx);
        }
        if self.view != View::Preview && matches!(self.tool, Tool::Paint | Tool::Texture) {
            let (smaller, bigger) = ctx.input(|i| {
                (
                    i.key_pressed(egui::Key::OpenBracket),
                    i.key_pressed(egui::Key::CloseBracket),
                )
            });
            if smaller {
                self.paint_radius = (self.paint_radius / 1.25).max(0.2);
            }
            if bigger {
                self.paint_radius = (self.paint_radius * 1.25).min(20.0);
            }
        }
    }

    /// 1, 2 and 3 pick the tip size, E the eraser, N the next problem tip.
    fn support_keys(&mut self, ctx: &egui::Context) {
        let plain = ctx.input(|i| !i.modifiers.command && !i.modifiers.alt);
        if !plain {
            return;
        }
        let pressed = |key: egui::Key| ctx.input(|i| i.key_pressed(key));
        for (key, size) in [
            (egui::Key::Num1, TipSize::Fine),
            (egui::Key::Num2, TipSize::Normal),
            (egui::Key::Num3, TipSize::Strong),
        ] {
            if pressed(key) {
                self.pick_tip_size(size);
            }
        }
        if pressed(egui::Key::E) {
            self.erase_supports = !self.erase_supports;
            self.status = if self.erase_supports {
                "Eraser on · click or drag across tips · E to turn off".into()
            } else {
                "Eraser off".into()
            };
        }
        if pressed(egui::Key::N)
            && let Some(id) = self.doc.edit_target()
        {
            self.focus_next_failed(id);
        }
        if pressed(egui::Key::Escape) {
            if self.aim_put_back() {
                // Nothing else to let go of.
            } else if self.finish_fin() {
                self.status = "Fin finished".into();
            } else if self.support_anchor.take().is_some() {
                self.status = "Start point cleared".into();
            } else if self.erase_supports {
                self.erase_supports = false;
            } else if matches!(self.doc.selection, Selection::Support(_))
                || !self.selected_supports.is_empty()
            {
                let owner = match self.doc.selection {
                    Selection::Support(sid) => self
                        .doc
                        .supports
                        .iter()
                        .find(|s| s.id == sid)
                        .map(|s| s.object_id),
                    _ => self.selected_support_ids().first().and_then(|&sid| {
                        self.doc
                            .supports
                            .iter()
                            .find(|s| s.id == sid)
                            .map(|s| s.object_id)
                    }),
                };
                self.selected_supports.clear();
                self.doc.selection = owner.map_or(Selection::None, Selection::Object);
                self.touch_view();
            }
        }
    }

    /// Size for new tips, and for the selected tips if there are any.
    fn pick_tip_size(&mut self, size: TipSize) {
        self.doc.tip_size = size;
        let ids = self.selected_support_ids();
        if !ids.is_empty() && self.doc.set_supports_tip_size(&ids, size) {
            self.invalidate_slice();
            self.status = if ids.len() == 1 {
                format!("Tip set to {}", size.label())
            } else {
                format!(
                    "{} set to {}",
                    plural(ids.len(), "tip", "tips"),
                    size.label()
                )
            };
            return;
        }
        self.status = format!("New tips: {}", size.label());
    }

    /// Routing kind for new manual supports, and for the selected tips if any.
    fn pick_support_kind(&mut self, kind: SupportKind) {
        self.doc.support_kind = kind;
        let ids = self.selected_support_ids();
        if !ids.is_empty() && self.doc.set_supports_kind(&ids, kind) {
            self.invalidate_slice();
            self.status = if ids.len() == 1 {
                format!("Support kind set to {}", kind.label())
            } else {
                format!(
                    "{} set to {}",
                    plural(ids.len(), "support", "supports"),
                    kind.label()
                )
            };
            return;
        }
        self.status = format!("New supports: {}", kind.label());
    }

    /// Aim the camera at a point on the model from outside it, along the
    /// surface normal there. An underside is seen from below the bed, which
    /// turns clear for it.
    fn look_along(&mut self, at: Vec3, normal: Vec3) {
        self.camera.target = at;
        self.camera.distance = self.camera.distance.min(70.0);
        let flat = Vec3::new(normal.x, normal.y, 0.0);
        if flat.length() > 0.15 {
            self.camera.yaw = normal.x.atan2(-normal.y).to_degrees();
        }
        let pitch = normal.z.clamp(-1.0, 1.0).asin().to_degrees();
        self.camera.pitch = pitch.clamp(-70.0, 60.0);
        if normal.z < -0.1 {
            self.camera.pitch = self.camera.pitch.min(-25.0);
        }
    }

    /// Select the next tip of this model that has no way down and look at it.
    fn focus_next_failed(&mut self, id: u64) {
        if !self.doc.routes_ready(id) {
            self.status = "Still routing the supports · try again in a moment".into();
            return;
        }
        let failed = self.doc.failed_tips_of(id);
        if failed.is_empty() {
            self.status = if self.doc.supports.iter().any(|s| s.object_id == id) {
                "No problem tips on this model".into()
            } else {
                "No tips on this model".into()
            };
            return;
        }
        let pick = failed[self.failed_cursor % failed.len()];
        self.failed_cursor = (self.failed_cursor + 1) % failed.len();
        if let Some(support) = self.doc.supports.iter().find(|s| s.id == pick).copied() {
            let (at, normal) = self.doc.support_world(&support);
            self.look_along(at, normal);
            self.doc.selection = Selection::Support(pick);
            self.touch_view();
            self.status = format!(
                "Problem tip {} of {} · move it or press Delete",
                (self.failed_cursor + failed.len() - 1) % failed.len() + 1,
                failed.len()
            );
        }
    }
}

impl eframe::App for AmberApp {
    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        // An opened print file's printer and settings are the file's: keep
        // the ones the window had before it.
        let (machine, settings) = match &self.opened {
            Some(opened) => (opened.before.0, opened.before.1.clone()),
            None => (self.machine, self.settings.clone()),
        };
        let saved = Persist {
            settings,
            rotate_180: machine.rotate_180,
            mirror_x: machine.mirror_x,
            mirror_y: machine.mirror_y,
            preset: self.doc.preset,
            raft: self.doc.raft,
            raft_kind: self.doc.raft_kind,
            raft_mm: self.doc.raft_mm,
            raft_margin: self.doc.raft_margin,
            raft_angle: self.doc.raft_angle,
            braces_on: self.doc.braces_on,
            brace_dist: self.doc.brace_dist,
            brace_angle: self.doc.brace_angle,
            support_lift_mm: self.doc.support_lift_mm,
            style: Some(self.doc.style),
            platform_only: self.doc.platform_only,
            machine_id: machine.id.to_string(),
            only_profiled: self.only_profiled,
            workshop: self.workshop,
            recent: self.recent.clone(),
            show_contacts: self.plate_view.contacts,
            show_necks: self.plate_view.necks,
            show_trunks: self.plate_view.trunks,
            show_feet: self.plate_view.feet,
            show_branches: self.plate_view.branches,
            show_braces: self.plate_view.braces,
            show_rafts: self.plate_view.rafts,
            section: self.plate_view.section,
            section_z: self.plate_view.section_z,
            section_lo: self.plate_view.section_lo,
            theme_mode: self.theme_mode,
            dark_scheme: self.dark_scheme,
            light_scheme: self.light_scheme,
            text: Some(self.text_template.clone()),
            text_engrave: self.text_engrave,
        };
        if let Ok(raw) = serde_json::to_string(&saved) {
            storage.set_string("amber.print", raw);
        }
        if let Ok(raw) = serde_json::to_string(&self.carrying.params) {
            storage.set_string("amber.carrying", raw);
        }
        if let Ok(raw) = serde_json::to_string(&self.litho.settings) {
            storage.set_string("amber.litho", raw);
        }
    }

    fn on_exit(&mut self, gl: Option<&glow::Context>) {
        // The plate is kept for the next start unless it is empty or saved.
        let wanted = self.recovery_wanted();
        let plate = wanted
            .filter(|&generation| !self.recovery.holds(generation))
            .map(|_| (self.plate_data(), self.plate_path.clone()));
        self.recovery.finish(wanted, plate);
        // Let a file that is being written finish, so the stick is not left
        // with a staging folder instead of the print.
        if let Some(export) = self.export.take() {
            let _ = export.worker.join();
        }
        self.finish_all_plates();
        // A printer keeps its UV light on until it is told otherwise.
        self.lights_out();
        // Say goodbye to cameras: printers keep a viewer's place until told.
        self.close_cameras(std::time::Duration::from_secs(2));
        if let (Some(gl), Some(renderer)) = (gl, &self.renderer)
            && let Ok(gpu) = renderer.lock()
        {
            gpu.destroy(gl);
        }
    }

    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        #[cfg(target_os = "android")]
        crate::android::fit_input(ctx, raw);
        #[cfg(not(target_os = "android"))]
        if let Some(mut drive) = self.drive.take() {
            drive.step(self, ctx, raw);
            self.drive = Some(drive);
        }
        self.touch.read_finger(ctx, raw);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        apply_theme(&ctx, self.theme_mode, self.shown_scheme());
        // Plugs and other new pieces go where they fit on this plate.
        self.doc.plate_mm = Some(self.plate());
        // Islands start where this print's layers cut the model, and
        // automatic supports check them on this printer's own pixels.
        self.doc.layer_mm = self.settings.finest_layer_mm();
        self.doc.print = Some((self.machine, self.settings.clone()));
        self.poll_job(&ctx);
        self.poll_export(&ctx);
        self.poll_all_plates(&ctx);
        self.poll_opening(&ctx);
        self.poll_importing(&ctx);
        self.poll_drawing(&ctx);
        self.poll_islands(&ctx);
        self.poll_mesh_export(&ctx);
        self.poll_printers(&ctx);
        self.poll_shape_job(&ctx);
        self.poll_limbs(&ctx);
        self.poll_mesh_check(&ctx);
        self.poll_lithophane(&ctx);
        self.poll_carrying(&ctx);
        self.poll_recovery(&ctx);
        self.poll_updates(&ctx);
        self.touch.fit_screen(&ctx);
        if let Some(ask) = files::show(&ctx) {
            self.answered(ask);
        }
        let title = self.window_title();
        if title != self.title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.title = title;
        }
        self.handle_keys(&ctx);
        self.fit_paint_action();
        if !ctx.input(|i| i.pointer.primary_down() || i.pointer.secondary_down()) {
            self.gesture = false;
            self.stroke_saved = false;
            self.support_orbit = false;
            self.dragging_base = None;
            self.drag_undo_armed = false;
            self.text_dragging = false;
            if self.paint_stroke.take().is_some() {
                self.doc.end_paint();
                self.paint_last = None;
                self.paint_filled.clear();
                self.paint_pointer = None;
            }
            if !self.text_typing {
                self.text_armed = false;
            }
        }
        self.doc.sync_labels();
        self.sync_islands();
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|file| file.path().to_path_buf())
                .filter(|path| !path.as_os_str().is_empty())
                .collect()
        });
        if !dropped.is_empty() {
            self.open_files(dropped);
        }
        if !self.cuts_custom && self.cuts_fit_gen != self.doc.changed {
            if self.model_z_span().is_some() {
                self.fit_cuts_to_models();
            }
            self.cuts_fit_gen = self.doc.changed;
        }
        let shown = match self.tool {
            Tool::Paint | Tool::Support => paint::SUPPORTS,
            Tool::Texture => paint::TEXTURE,
            _ => 0,
        };
        if shown != self.plate_view.paint_shown {
            self.plate_view.paint_shown = shown;
            self.view_rev = self.view_rev.wrapping_add(1);
        }
        // While a model is dragged its supports ride along instead of being
        // routed again every frame. They are routed once the drag ends.
        let live = self.gesture && matches!(self.doc.selection, Selection::Object(_));
        let cut_key = if self.view == View::Design && self.tool == Tool::Cut {
            self.doc
                .edit_target()
                .map_or(1, |id| id.wrapping_mul(2) + 2)
        } else {
            0
        };
        // Textures made away from the window come into the view as they
        // are done.
        let textures_in = self.doc.collect_textures();
        if self.doc.texturing() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(120));
        }
        // So do support forests too big to route between two frames.
        let routes_in = self.doc.collect_routes();
        if self.doc.routing() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(60));
        }
        self.finish_route_check();
        self.finish_edge_fins();
        let picked_now = self.picked_stamp();
        if self.draw_gen != self.doc.changed
            || self.textures_drawn != textures_in
            || self.routes_drawn != routes_in
            || self.frame.is_none()
            || self.cad.drawn != cut_key
            || self.measure_drawn != self.measure_gen
            || self.view_drawn != self.view_rev
            || self.island_drawn != self.island_gen
            || self.picked_drawn != picked_now
            || self.frame_live != live
        {
            self.selected_supports
                .retain(|id| self.doc.supports.iter().any(|s| s.id == *id));
            let mut frame = self.view_cache.frame(
                &self.doc,
                self.plate(),
                self.doc.selection,
                &self.picked,
                &self.selected_supports,
                &self.plate_view,
                &self.hidden_models,
                live,
            );
            self.picked_drawn = picked_now;
            self.frame_live = live;
            self.paint_measure(&mut frame);
            self.paint_cut(&mut frame);
            self.paint_islands(&mut frame);
            frame.line_gen = frame
                .line_gen
                .wrapping_mul(31)
                .wrapping_add(self.measure_gen)
                .wrapping_mul(31)
                .wrapping_add(self.view_rev)
                .wrapping_mul(31)
                .wrapping_add(self.island_gen)
                .wrapping_mul(31)
                .wrapping_add(cut_key);
            self.frame = Some(frame);
            self.cad.drawn = cut_key;
            self.draw_gen = self.doc.changed;
            self.measure_drawn = self.measure_gen;
            self.view_drawn = self.view_rev;
            self.island_drawn = self.island_gen;
            self.textures_drawn = textures_in;
            self.routes_drawn = routes_in;
        }

        egui::Panel::top("menu").show(ui, |ui| self.menu(ui));
        self.updates_strip(ui);
        if self.recovery.offer.is_some() && self.project_empty() && self.opened.is_none() {
            egui::Panel::top("recovery").show(ui, |ui| self.recovery_banner(ui));
        }
        egui::Panel::bottom("status").show(ui, |ui| self.status_bar(ui));
        if self.view == View::Device {
            egui::CentralPanel::default().show(ui, |ui| self.device_page(ui));
        } else {
            if self.touch.compact {
                // The layers need the room more than tools that leave them.
                if self.view != View::Preview {
                    egui::Panel::left("tools-compact")
                        .resizable(false)
                        .exact_size(76.0)
                        .show(ui, |ui| self.compact_rail(ui));
                }
                if !self.touch.panel_hidden {
                    egui::Panel::right("props-compact")
                        .resizable(false)
                        .exact_size(286.0)
                        .show(ui, |ui| self.props_panel(ui));
                }
            } else {
                egui::Panel::left("tools")
                    .resizable(false)
                    .exact_size(104.0)
                    .show(ui, |ui| self.tool_rail(ui));
                egui::Panel::right("props")
                    .resizable(true)
                    .default_size(332.0)
                    .show(ui, |ui| self.props_panel(ui));
            }
            // A panel of its own: the view below clears all of its panel when it
            // draws.
            egui::Panel::top("plates").show(ui, |ui| self.plate_tabs(ui));
            egui::CentralPanel::default().show(ui, |ui| self.center(ui));
        }
        self.show_part_menu(&ctx);
        self.show_help(&ctx);
        self.show_licenses(&ctx);
        self.updates_window(&ctx);
        self.show_unit_question(&ctx);
        self.show_printers(&ctx);
        self.show_cameras(&ctx);
        self.show_exposure_test(&ctx);
        self.show_own_printer(&ctx);
    }
}

impl AmberApp {
    fn menu(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if self.touch.compact {
                // One button for them all: a phone has no room for the row.
                ui.menu_button(egui_phosphor::regular::LIST, |ui| {
                    touch::tall(ui, |ui| {
                        self.menus(ui);
                        ui.separator();
                        self.layout_choice(ui);
                    });
                });
            } else {
                self.menus(ui);
                ui.separator();
                self.layout_choice(ui);
            }
            ui.separator();
            for (view, label, tip) in [
                (
                    View::Design,
                    "Design",
                    "Edit models: shapes, text, drawings, textures, cuts, booleans",
                ),
                (
                    View::Prepare,
                    "Prepare",
                    "Arrange and support models on the plate",
                ),
                (View::Preview, "Preview", "Sliced layers"),
                (
                    View::Device,
                    "Device",
                    "Full printer control dashboard: live telemetry, camera, motion, UV tools, files, console",
                ),
            ] {
                if ui
                    .selectable_label(self.view == view, label)
                    .on_hover_text(tip)
                    .clicked()
                {
                    self.set_view(view);
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let slicing = self.job.is_some();
                let writing = self.export.is_some();
                let export = format!("{}  Export", egui_phosphor::regular::EXPORT);
                if ui
                    .add_enabled(!slicing && !writing, egui::Button::new(export))
                    .clicked()
                {
                    self.export_print(None);
                }
                self.send_menu(ui);
                if writing || slicing {
                    ui.spinner();
                }
                let label = format!("{}  Slice", egui_phosphor::regular::STACK);
                let slice = egui::Button::new(label).fill(egui::Color32::from_rgb(224, 122, 47));
                if ui.add_enabled(!slicing, slice).clicked() {
                    self.start_slice(false);
                }
                ui.separator();
                self.printers_button(ui);
            });
        });
    }

    /// The menus, in a row or one under the other.
    fn menus(&mut self, ui: &mut egui::Ui) {
        ui.menu_button("File", |ui| touch::tall(ui, |ui| self.file_menu(ui)));
        ui.menu_button("Edit", |ui| touch::tall(ui, |ui| self.edit_menu(ui)));
        ui.menu_button("View", |ui| touch::tall(ui, |ui| self.view_menu(ui)));
        ui.menu_button("Settings", |ui| {
            touch::tall(ui, |ui| self.settings_menu(ui))
        });
        ui.menu_button("Slice", |ui| touch::tall(ui, |ui| self.slice_menu(ui)));
        ui.menu_button("Help", |ui| touch::tall(ui, |ui| self.help_menu(ui)));
    }

    /// Simple or Workshop.
    fn layout_choice(&mut self, ui: &mut egui::Ui) {
        if ui.selectable_label(!self.workshop, "Simple").clicked() {
            self.workshop = false;
            self.simple_page = 0;
        }
        if ui.selectable_label(self.workshop, "Workshop").clicked() {
            self.workshop = true;
        }
    }

    fn file_menu(&mut self, ui: &mut egui::Ui) {
        if ui.button("Open model…").clicked() {
            self.open_dialog();
            ui.close();
        }
        if ui.button("Open plate…").clicked() {
            self.open_plate_dialog();
            ui.close();
        }
        if let Some(offer) = &self.recovery.offer {
            let about = offer.describe();
            let empty = self.project_empty();
            if ui
                .add_enabled(empty, egui::Button::new("Restore last plate"))
                .on_hover_text(about)
                .on_disabled_hover_text("Clear the plate first · restoring replaces it")
                .clicked()
            {
                self.restore_plate();
                ui.close();
            }
        }
        if ui
            .button("Open print file…")
            .on_hover_text("Sliced file from any slicer · view layers, edit times and lifts, re-export for any printer")
            .clicked()
        {
            self.open_print_dialog();
            ui.close();
        }
        if ui.button("Save plate…").clicked() {
            self.save_plate(true);
            ui.close();
        }
        if ui
            .button("New plate")
            .on_hover_text("Another plate in this project · each slices and exports on its own")
            .clicked()
        {
            let i = self.add_plate();
            self.show_plate(i);
            ui.close();
        }
        if self.plates.len() > 1
            && ui
                .button("Export all plates…")
                .on_hover_text("Slices every plate with models and writes a print file for each into one folder")
                .clicked()
        {
            self.export_all_plates();
            ui.close();
        }
        if ui
            .button("Export plate as 3MF or STL…")
            .on_hover_text("Models and supports as a mesh · 3MF keeps each part separate")
            .clicked()
        {
            self.export_plate_mesh();
            ui.close();
        }
        if !self.recent.is_empty() {
            ui.separator();
            ui.label("Recent");
            let recent = self.recent.clone();
            for path in recent {
                let label = std::path::Path::new(&path)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or(&path)
                    .to_string();
                if ui.button(label).clicked() {
                    self.import_path(PathBuf::from(path));
                    ui.close();
                }
            }
            ui.separator();
        }
        ui.menu_button("Add test object", |ui| {
            if ui
                .button("#3DBenchy")
                .on_hover_text("Public-domain test boat from 3dbenchy.com (CC0)")
                .clicked()
            {
                self.add_shape("3DBenchy", shapes::benchy());
                ui.close();
            }
            if ui.button("20 mm cube").clicked() {
                self.add_builtin("cube");
                ui.close();
            }
            if ui.button("Overhang bridge").clicked() {
                self.add_builtin("bridge");
                ui.close();
            }
            if ui
                .button("Drain cup")
                .on_hover_text("Cup with a floor, for hollowing and drain hole tests")
                .clicked()
            {
                self.add_shape("Drain cup", shapes::drain_cup());
                ui.close();
            }
        });
        ui.menu_button("Add primitive", |ui| {
            let shapes: [Primitive; 12] = [
                ("Cube", || shapes::cube(20.0)),
                ("Sphere", || shapes::sphere(10.0)),
                ("Hemisphere", || shapes::hemisphere(10.0)),
                ("Cylinder", || shapes::cylinder(8.0, 20.0)),
                ("Cone", || shapes::cone(10.0, 20.0)),
                ("Pyramid", || shapes::pyramid(16.0, 16.0)),
                ("Torus", || shapes::torus(10.0, 3.0)),
                ("Tube", || shapes::tube(10.0, 7.0, 20.0, 180)),
                ("Capsule", || shapes::capsule(6.0, 16.0)),
                ("Wedge", || shapes::wedge(16.0, 12.0, 10.0)),
                ("Hex prism", || shapes::hex_prism(12.0, 16.0)),
                ("Slab", || shapes::slab(30.0, 20.0, 2.0)),
            ];
            for (name, make) in shapes {
                if ui.button(name).clicked() {
                    self.add_shape(name, make());
                    ui.close();
                }
            }
        });
        ui.menu_button("Calibration models", |ui| {
            if ui
                .button("Exposure test…")
                .on_hover_text("Pins, fins, slits and holes at several exposure times in one print")
                .clicked()
            {
                self.open_exposure_test();
                ui.close();
            }
            ui.separator();
            ui.label("Web downloads");
            if ui
                .button("AmeraLabs Town…")
                .on_hover_text(
                    "Download page · then right-click the model → Arrange on the RERF grid",
                )
                .clicked()
            {
                ui.ctx().open_url(egui::OpenUrl::new_tab(
                    "https://ameralabs.com/blog/town-calibration-part/",
                ));
                ui.close();
            }
            if ui
                .button("Cones of Calibration…")
                .on_hover_text("Tableflip Foundry download page")
                .clicked()
            {
                ui.ctx().open_url(egui::OpenUrl::new_tab(
                    "https://www.tableflipfoundry.com/3d-printing/the-cones-of-calibration-v3/",
                ));
                ui.close();
            }
            if ui
                .button("Photonsters XP2 matrix…")
                .on_hover_text("Validation Matrix STL on the GitHub releases page")
                .clicked()
            {
                ui.ctx().open_url(egui::OpenUrl::new_tab(
                    "https://github.com/Photonsters/Resin-exposure-finder-v2/releases",
                ));
                ui.close();
            }
        });
        if ui.button("Quit").clicked() {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    /// Takes back the last edit of whatever is being worked on: a layer's
    /// pixels, a limb cut's nodes, or the plate.
    fn undo_here(&mut self) {
        let in_preview = self.view == View::Preview;
        if !(in_preview && self.undo_pixels()) && !(self.ringing() && self.undo_nodes()) {
            self.undo_edit();
        }
    }

    fn redo_here(&mut self) {
        let in_preview = self.view == View::Preview;
        if !(in_preview && self.redo_pixels()) && !(self.ringing() && self.redo_nodes()) {
            self.redo_edit();
        }
    }

    fn edit_menu(&mut self, ui: &mut egui::Ui) {
        if ui.button("Undo").clicked() {
            self.undo_here();
            ui.close();
        }
        if ui.button("Redo").clicked() {
            self.redo_here();
            ui.close();
        }
        ui.separator();
        if ui.button("Select all  (Ctrl+A)").clicked() {
            self.select_all_models();
            ui.close();
        }
        if ui.button("Deselect all  (Ctrl+Shift+A)").clicked() {
            self.clear_selection();
            ui.close();
        }
        ui.separator();
        if ui.button("Duplicate  (Ctrl+D)").clicked() {
            self.duplicate_selected();
            ui.close();
        }
        let picked = !self.picked_ids().is_empty();
        if ui
            .add_enabled(picked, egui::Button::new("Copy"))
            .on_hover_text(
                "Ctrl+C · the selected models with their supports, to paste on any plate",
            )
            .clicked()
        {
            self.copy_models(ui.ctx(), false);
            ui.close();
        }
        if ui
            .add_enabled(picked, egui::Button::new("Cut"))
            .on_hover_text("Ctrl+X")
            .clicked()
        {
            self.copy_models(ui.ctx(), true);
            ui.close();
        }
        if ui
            .add_enabled(self.clipboard.is_some(), egui::Button::new("Paste"))
            .on_hover_text("Ctrl+V · onto the plate in view, in free space")
            .clicked()
        {
            if let Some(copied) = self.clipboard.clone() {
                self.paste_models(&copied);
            }
            ui.close();
        }
        if ui.button("Delete").clicked() {
            self.delete_selected();
            ui.close();
        }
    }

    fn view_menu(&mut self, ui: &mut egui::Ui) {
        if ui.button("Home").clicked() {
            let ortho = self.camera.ortho;
            self.camera = Camera::looking_at_plate(self.plate());
            self.camera.ortho = ortho;
            ui.close();
        }
        if ui.button("Top").clicked() {
            self.camera.pitch = 89.0;
            self.camera.yaw = 0.0;
            ui.close();
        }
        if ui.button("Front").clicked() {
            self.camera.pitch = 8.0;
            self.camera.yaw = 0.0;
            ui.close();
        }
        if ui.button("Right").clicked() {
            self.camera.pitch = 8.0;
            self.camera.yaw = 90.0;
            ui.close();
        }
        if ui.button("Below the bed").clicked() {
            self.camera.pitch = -55.0;
            ui.close();
        }
        if ui.button("Fit to selection").clicked() {
            self.fit_view();
            ui.close();
        }
        ui.checkbox(&mut self.camera.ortho, "Orthographic");
        ui.checkbox(&mut self.show_overhangs, "Show overhangs");
        ui.separator();
        self.section_controls(ui);
        ui.separator();
        self.support_visibility(ui);
        ui.separator();
        self.theme_menu(ui);
    }

    fn settings_menu(&mut self, ui: &mut egui::Ui) {
        let mut changed = false;
        changed |= ui
            .checkbox(&mut self.machine.rotate_180, "Rotate exposure 180°")
            .changed();
        changed |= ui
            .checkbox(&mut self.machine.mirror_x, "Mirror X")
            .changed();
        changed |= ui
            .checkbox(&mut self.machine.mirror_y, "Mirror Y")
            .changed();
        if changed {
            self.invalidate_slice();
        }
    }

    fn slice_menu(&mut self, ui: &mut egui::Ui) {
        if ui.button("Slice").clicked() {
            self.start_slice(false);
            ui.close();
        }
        if ui.button("Slice and save…").clicked() {
            self.start_slice(true);
            ui.close();
        }
        let export_label = format!(
            "Export .{}…",
            self.machine.format_extension(self.chosen_format())
        );
        if ui.button(export_label).clicked() {
            self.export_print(None);
            ui.close();
        }
        if self.chosen_format() != PrintFormat::Sl1 && ui.button("Export .sl1…").clicked() {
            self.export_print(Some(PrintFormat::Sl1));
            ui.close();
        }
        if ui.button("Export preview PNG…").clicked() {
            self.export_layer_png();
            ui.close();
        }
        ui.separator();
        if ui
            .add_enabled(
                self.cups_to_vent() > 0,
                egui::Button::new("Vent suction cups"),
            )
            .on_hover_text(VENT_HINT)
            .on_disabled_hover_text("No suction cups in the last slice")
            .clicked()
        {
            self.vent_cups();
            ui.close();
        }
        ui.separator();
        if ui.button("Printers on the network…").clicked() {
            self.printers.open = true;
            ui.close();
        }
    }

    fn help_menu(&mut self, ui: &mut egui::Ui) {
        if ui.button("How to print").clicked() {
            self.help_open = true;
            ui.close();
        }
        if ui.button("Updates…").clicked() {
            let ctx = ui.ctx().clone();
            self.open_updates(&ctx);
            ui.close();
        }
        if ui.button("Licenses").clicked() {
            self.licenses_open = true;
            ui.close();
        }
        if ui.button("Buy me a coffee").clicked() {
            ui.ctx().open_url(egui::OpenUrl::new_tab(
                "https://buymeacoffee.com/krickatthedisco",
            ));
            ui.close();
        }
    }

    /// The tools on the left for a view.
    fn rail(view: View) -> Vec<(Tool, &'static str, &'static str, &'static str)> {
        use egui_phosphor::regular as icon;
        let select = (
            Tool::Select,
            icon::CURSOR,
            "Select",
            "Click: select\nDrag: move in X and Y\nRight-drag: orbit, also under the bed\nShift-drag or middle-drag: pan\nRight-click: model menu",
        );
        let moving = (
            Tool::Move,
            icon::ARROWS_OUT_CARDINAL,
            "Move",
            "Drag: move on the plate\nShift-drag: lift",
        );
        let rotate = (
            Tool::Rotate,
            icon::ARROW_CLOCKWISE,
            "Rotate",
            "Drag: rotate the selection",
        );
        let scale = (
            Tool::Scale,
            icon::CORNERS_OUT,
            "Scale",
            "Drag: scale the selection",
        );
        let measure = (
            Tool::Measure,
            icon::RULER,
            "Measure",
            "Click two points: distance in mm",
        );
        match view {
            View::Design => vec![
                select,
                moving,
                rotate,
                scale,
                (
                    Tool::Shapes,
                    icon::SHAPES,
                    "Shapes",
                    "Boxes, cylinders, spheres and more · as models, joined parts or cut-outs",
                ),
                (
                    Tool::Text,
                    icon::TEXT_T,
                    "Text",
                    "Raised or sunken lettering\nClick a model: add text\nClick text: edit\nDrag text: slide over the model",
                ),
                (
                    Tool::Svg,
                    icon::FILE_SVG,
                    "SVG",
                    "Raised or sunken SVG logos, symbols and signatures\nClick a model: place the drawing",
                ),
                (
                    Tool::Texture,
                    icon::PAINT_ROLLER,
                    "Texture",
                    "Paint library textures or pictures onto a model",
                ),
                (
                    Tool::Lithophane,
                    icon::IMAGE,
                    "Lithophane",
                    "Flat and curved photos, lamps, lampshades, picture boxes and moon globes · stands, hangers and light fittings",
                ),
                (
                    Tool::Cut,
                    icon::KNIFE,
                    "Cut",
                    "Cut on a plane at any angle · pegs or pins to realign the pieces",
                ),
                (
                    Tool::Combine,
                    icon::UNITE,
                    "Combine",
                    "Join, subtract, intersect, or bake parts into one mesh",
                ),
                (
                    Tool::Drill,
                    icon::CROSSHAIR,
                    "Drill",
                    "Click a model: drill a hole for a magnet, screw or nut",
                ),
                (
                    Tool::Carry,
                    icon::PACKAGE,
                    "Case",
                    "A soft TPU carrying case with a pocket shaped to each mini on the plate",
                ),
                (
                    Tool::Mesh,
                    icon::WRENCH,
                    "Mesh",
                    "Repair, simplify, smooth, hull or mirror a mesh",
                ),
                measure,
            ],
            _ => vec![
                select,
                moving,
                rotate,
                scale,
                (
                    Tool::LayFlat,
                    icon::ALIGN_BOTTOM,
                    "Lay flat",
                    "Click a flat face: lay it on the plate",
                ),
                (
                    Tool::Mirror,
                    icon::FLIP_HORIZONTAL,
                    "Mirror",
                    "Mirror the selection · Keep original leaves a copy",
                ),
                (
                    Tool::Hollow,
                    icon::CUBE_TRANSPARENT,
                    "Hollow",
                    "Hollow the selection · not recommended",
                ),
                (
                    Tool::Drain,
                    icon::DROP,
                    "Hole",
                    "Click a hollow model: punch a drain hole",
                ),
                (
                    Tool::Support,
                    icon::TREE_STRUCTURE,
                    "Support",
                    "Generate or place supports\nClick an underside: add a tip\nDrag a tip: slide it\nRight-click a tip: remove it\n1 2 3: tip size · E: eraser\nPlate turns clear when seen from below",
                ),
                (
                    Tool::Paint,
                    icon::PAINT_BRUSH,
                    "Paint",
                    "Paint where supports must or must not go\nDrag: paint\nShift-drag: erase",
                ),
                measure,
            ],
        }
    }

    /// Opens a view, keeping the tool if that view has it.
    fn set_view(&mut self, view: View) {
        self.view = view;
        if !matches!(view, View::Preview | View::Device)
            && !Self::rail(view).iter().any(|t| t.0 == self.tool)
        {
            self.tool = Tool::Select;
        }
    }

    fn tool_rail(&mut self, ui: &mut egui::Ui) {
        ui.spacing_mut().button_padding = egui::vec2(4.0, 8.0);
        let view = if self.view == View::Preview {
            View::Prepare
        } else {
            self.view
        };
        for (tool, glyph, label, tip) in Self::rail(view) {
            let on = self.tool == tool;
            let text = egui::RichText::new(format!("{glyph}  {label}"));
            let button = egui::Button::new(text)
                .min_size(egui::vec2(88.0, 32.0))
                .wrap_mode(egui::TextWrapMode::Extend);
            let response = ui.add(if on {
                button.fill(egui::Color32::from_rgb(176, 92, 32))
            } else {
                button
            });
            if response.on_hover_text(tip).clicked() {
                self.pick_tool(tool, view);
            }
        }
    }

    /// The tools as icons over their names, in a strip that scrolls.
    fn compact_rail(&mut self, ui: &mut egui::Ui) {
        let view = if self.view == View::Preview {
            View::Prepare
        } else {
            self.view
        };
        egui::ScrollArea::vertical()
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 4.0;
                for (tool, glyph, label, _) in Self::rail(view) {
                    if touch::icon_button(ui, glyph, label, 46.0, self.tool == tool).clicked() {
                        self.pick_tool(tool, view);
                    }
                }
            });
    }

    fn pick_tool(&mut self, tool: Tool, view: View) {
        self.tool = tool;
        self.support_anchor = None;
        self.finish_fin();
        if self.view == View::Preview {
            self.view = view;
        }
    }

    fn next_step(&self) -> String {
        if self.job.is_some() {
            return "Slicing…".into();
        }
        if self.opened.is_some() {
            return format!("Print file · exports for {}", self.machine.name);
        }
        if self.doc.objects.is_empty() {
            return if touch::on() {
                "Empty plate".into()
            } else {
                "Empty plate · open or drop a model".into()
            };
        }
        if self.doc.outside_plate(self.plate()) {
            return "Model outside the plate".into();
        }
        if let Some(name) = self.doc.hollow_without_drain() {
            return format!("{name} is hollow with no drain hole");
        }
        // An assembly (a model with its parts and text) floats when its
        // lowest point is off the bed and none of it has supports.
        let aside = self.doc.aside_groups();
        let floating = self.doc.objects.iter().any(|obj| {
            let group = obj.assembly_id();
            if aside.contains(&group) {
                return false;
            }
            let members = || {
                self.doc
                    .objects
                    .iter()
                    .filter(move |o| o.assembly_id() == group)
            };
            let lowest = members()
                .filter_map(|obj| self.doc.placed_bounds(obj))
                .map(|(min, _)| min.z)
                .fold(f32::MAX, f32::min);
            lowest > 0.4
                && lowest < f32::MAX
                && !members().any(|member| {
                    self.doc
                        .supports
                        .iter()
                        .any(|support| support.object_id == member.id)
                })
        });
        if floating {
            return "Model floating · add supports or drop it to the bed".into();
        }
        if self.slice.is_none() {
            return "Not sliced".into();
        }
        if self.slice_gen != self.doc.changed {
            return "Plate changed since the last slice".into();
        }
        if !self.island_marks.is_empty() && self.model_stamp() == self.island_stamp {
            return "Islands marked in red · support them and slice again".into();
        }
        if let Some(name) = self.printers.can_take_files() {
            return format!("Sliced · ready to send to {name} or export");
        }
        "Sliced · ready to export".into()
    }

    fn undo_edit(&mut self) {
        self.tip_field_for = None;
        let link = self.doc.undo_link();
        if self.doc.undo() {
            self.invalidate_slice();
            self.status = "Undone".into();
            if let Some(link) = link {
                self.follow_link(link, true);
            }
        } else {
            self.status = "Nothing to undo".into();
        }
    }

    fn redo_edit(&mut self) {
        self.tip_field_for = None;
        let link = self.doc.redo_link();
        if self.doc.redo() {
            self.invalidate_slice();
            self.status = "Redone".into();
            if let Some(link) = link {
                self.follow_link(link, false);
            }
        } else {
            self.status = "Nothing to redo".into();
        }
    }

    fn status_bar(&self, ui: &mut egui::Ui) {
        if self.touch.compact {
            ui.horizontal(|ui| {
                ui.strong(self.next_step());
                ui.separator();
                if self.opening.is_some() || !self.importing.is_empty() {
                    ui.spinner();
                }
                ui.add(egui::Label::new(&self.status).truncate());
            });
            return;
        }
        ui.label(egui::RichText::new(self.next_step()).strong());
        ui.horizontal(|ui| {
            let tris: usize = self
                .doc
                .objects
                .iter()
                .map(|o| o.mesh.triangle_count())
                .sum();
            let (mut texts, mut drawings) = (0, 0);
            for label in self.doc.objects.iter().filter_map(|o| o.label.as_deref()) {
                if label.art.is_some() {
                    drawings += 1;
                } else {
                    texts += 1;
                }
            }
            // A model is an assembly: shapes joined to it or cut out of it
            // are its parts, not models of their own.
            let solids = || self.doc.objects.iter().filter(|o| o.label.is_none());
            let models = solids()
                .map(Object::assembly_id)
                .collect::<std::collections::BTreeSet<_>>()
                .len();
            let cutouts = solids().filter(|o| o.kind == VolumeKind::Negative).count();
            let mut extra = String::new();
            for (n, one, many) in [
                (cutouts, "cut-out", "cut-outs"),
                (texts, "text", "texts"),
                (drawings, "drawing", "drawings"),
            ] {
                if n > 0 {
                    extra.push_str(" · ");
                    extra.push_str(&plural(n, one, many));
                }
            }
            ui.label(format!(
                "{}{extra} · {tris} triangles · {} · {}",
                plural(models, "model", "models"),
                plural(self.doc.support_count(), "support", "supports"),
                plural(self.doc.drains.len(), "drain", "drains"),
            ));
            if self.doc.outside_plate(self.plate()) {
                ui.colored_label(egui::Color32::from_rgb(220, 120, 90), "Outside the plate");
            }
            if let Some(overlap) = self.doc.overlap_warning() {
                ui.colored_label(egui::Color32::from_rgb(220, 120, 90), overlap);
            }
            ui.separator();
            // The version keeps its corner; a long message is cut short with
            // an ellipsis and shown whole under the pointer.
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(format!("Amber {}", crate::VERSION));
                ui.add_space(8.0);
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    if self.opening.is_some() || !self.importing.is_empty() {
                        ui.spinner();
                    }
                    ui.add(egui::Label::new(&self.status).truncate());
                });
            });
        });
    }

    fn simple_panel(&mut self, ui: &mut egui::Ui) {
        ui.heading("Print");
        ui.label(egui::RichText::new(self.next_step()).strong());
        if self.simple_page == 1 {
            if ui.button("Back").clicked() {
                self.simple_page = 0;
            }
            ui.strong("Printer");
            ui.add(
                egui::TextEdit::singleline(&mut self.printer_filter)
                    .hint_text("Search printers")
                    .desired_width(f32::INFINITY),
            )
            .named("Search printers");
            let filter = self.printer_filter.to_ascii_lowercase();
            let current = self.machine.id;
            let mut pick = None;
            egui::ScrollArea::vertical()
                .id_salt("simple-printers")
                .max_height(touch::list_height(360.0))
                .show(ui, |ui| {
                    for printer in catalog::all() {
                        if !filter.is_empty()
                            && !printer.name.to_ascii_lowercase().contains(&filter)
                            && !printer.vendor.to_ascii_lowercase().contains(&filter)
                        {
                            continue;
                        }
                        let label = if catalog::is_own(printer.id) {
                            format!("{} (custom)", printer.name)
                        } else {
                            printer.name.to_string()
                        };
                        if ui.selectable_label(printer.id == current, label).clicked() {
                            pick = Some(printer.id);
                        }
                    }
                });
            self.own_printer_buttons(ui);
            if let Some(id) = pick {
                self.select_printer(id);
                self.simple_page = 0;
            }
            return;
        }
        if self.simple_page == 2 {
            if ui.button("Back").clicked() {
                self.simple_page = 0;
            }
            ui.strong("Resin");
            // No maker publishes times for a printer of your own, so the
            // filter would hide every bottle.
            let yours = catalog::is_own(self.machine.id);
            if yours {
                ui.label("No published times for custom printers");
            } else {
                ui.checkbox(
                    &mut self.only_profiled,
                    "Only resins with settings for this printer",
                );
            }
            let only_profiled = self.only_profiled && !yours;
            ui.add(
                egui::TextEdit::singleline(&mut self.resin_filter)
                    .hint_text("Search resins")
                    .desired_width(f32::INFINITY),
            )
            .named("Search resins");
            let filter = self.resin_filter.to_ascii_lowercase();
            let machine_id = self.machine.id;
            let mut with_profile = std::collections::HashSet::new();
            for profile in resins::all_profiles() {
                if profile.machine_id == machine_id {
                    with_profile.insert(profile.resin_id);
                }
            }
            let mut pick = None;
            egui::ScrollArea::vertical()
                .id_salt("simple-resins")
                .max_height(touch::list_height(360.0))
                .show(ui, |ui| {
                    for resin in resin_catalog() {
                        if only_profiled && !with_profile.contains(resin.id) {
                            continue;
                        }
                        let blob = format!("{} {}", resin.vendor, resin.name);
                        if !filter.is_empty() && !blob.to_ascii_lowercase().contains(&filter) {
                            continue;
                        }
                        if ui
                            .selectable_label(resin.name == self.settings.resin, blob)
                            .clicked()
                        {
                            pick = Some(resin.name);
                        }
                    }
                });
            if let Some(name) = pick {
                self.apply_resin(name);
                self.simple_page = 0;
            }
            ui.separator();
            self.saved_settings_ui(ui);
            return;
        }
        self.printer_and_resin(ui);
        ui.separator();
        if self.opened.is_some() {
            self.print_file_note(ui);
            let s = &mut self.settings;
            let mut changed = false;
            changed |= drag_f32(ui, "Exposure", &mut s.exposure_s, 0.05, 0.5, 20.0, "s");
            changed |= drag_f32(
                ui,
                "Bottom exposure",
                &mut s.bottom_exposure_s,
                0.5,
                5.0,
                80.0,
                "s",
            );
            changed |= drag_int(ui, "Bottom layers", &mut s.bottom_layers, 0.1, 1, 20, "");
            changed |= drag_f32(ui, "Light-off", &mut s.light_off_s, 0.05, 0.0, 20.0, "s");
            if changed {
                self.invalidate_slice();
            }
            ui.weak("Lifts and other settings: Workshop");
            let ext = self.machine.format_extension(self.chosen_format());
            if ui
                .add_enabled(
                    self.export.is_none(),
                    egui::Button::new(format!("Export .{ext}")),
                )
                .clicked()
            {
                self.export_print(None);
            }
            return;
        }
        if self.doc.objects.is_empty() {
            if ui.button("Open model…").clicked() {
                self.open_dialog();
            }
            if ui.button("Add 20 mm test cube").clicked() {
                self.add_builtin("cube");
            }
            if ui
                .button("Open print file…")
                .on_hover_text("Sliced file from any slicer · view, edit and re-export")
                .clicked()
            {
                self.open_print_dialog();
            }
            return;
        }
        self.model_list(ui);
        ui.separator();
        self.section_controls(ui);
        ui.horizontal_wrapped(|ui| {
            if ui.button("Tips only").clicked() {
                self.plate_view.tips_only();
                self.touch_view();
            }
            if ui.button("Show all pieces").clicked() {
                self.plate_view.show_all_pieces();
                self.touch_view();
            }
        });
        ui.separator();
        ui.strong("Checks");
        let warn = ui.visuals().warn_fg_color;
        for (line, fix) in self.readiness() {
            if line.starts_with(egui_phosphor::regular::WARNING) {
                ui.colored_label(warn, line);
            } else {
                ui.label(line);
            }
            // The fix goes under the line it answers.
            let (label, hint) = match fix {
                Some(Fix::Drain) => ("Drain at the lowest point", DRAIN_HINT),
                Some(Fix::Vent) => ("Vent suction cups", VENT_HINT),
                Some(Fix::PutBack) => ("Put them on the plate", PUT_BACK_HINT),
                None => continue,
            };
            let clicked = ui
                .horizontal(|ui| {
                    ui.add_space(18.0);
                    ui.button(label).on_hover_text(hint).clicked()
                })
                .inner;
            if clicked {
                match fix {
                    Some(Fix::Drain) => self.drain_models(&self.doc.undrained_hollows()),
                    Some(Fix::Vent) => self.vent_cups(),
                    Some(Fix::PutBack) => {
                        let aside = self.doc.aside_groups();
                        let ids: Vec<u64> = self
                            .doc
                            .objects
                            .iter()
                            .filter(|o| aside.contains(&o.assembly_id()))
                            .map(|o| o.id)
                            .collect();
                        self.arrange_models(&ids);
                    }
                    None => {}
                }
            }
        }
        ui.separator();
        let id = self.doc.edit_target();
        if let Some(id) = id {
            self.simple_supports(ui, id);
            ui.separator();
            if ui.button("Drop to bed").clicked() {
                self.doc.push_xform_undo(id);
                self.doc.drop_object(id);
                self.invalidate_slice();
            }
            let hollow = self.doc.object(id).is_some_and(|obj| obj.hollow);
            if hollow {
                ui.colored_label(
                    ui.visuals().warn_fg_color,
                    format!(
                        "{}  Hollow at your own risk · solid is safer",
                        egui_phosphor::regular::WARNING
                    ),
                )
                .on_hover_text(HOLLOW_RISK);
                let mut wall = self.doc.object(id).map(|obj| obj.wall_mm).unwrap_or(2.0);
                if drag_f32(ui, "Wall thickness", &mut wall, 0.05, 0.4, 8.0, "mm") {
                    if let Some(obj) = self.doc.object_mut(id) {
                        obj.wall_mm = wall;
                    }
                    self.doc.touch_xform();
                    self.invalidate_slice();
                }
            }
        }
        ui.add_space(8.0);
        self.format_combo(ui);
        ui.label("File name");
        ui.text_edit_singleline(&mut self.export_name)
            .named("File name")
            .on_hover_text("Some printers skip files with long names");
        if ui
            .button("Save plate…")
            .on_hover_text("Models and supports as an Amber plate · not a print file")
            .clicked()
        {
            self.save_plate(true);
        }
        let busy = self.job.is_some() || self.export.is_some();
        let save = egui::Button::new("Slice and save…").fill(egui::Color32::from_rgb(224, 122, 47));
        ui.horizontal(|ui| {
            if ui.add_enabled(!busy, save).clicked() {
                self.start_slice(true);
            }
            if busy {
                ui.spinner();
            }
        });
        if let Some(job) = &self.job {
            let frac = job.progress.load(Ordering::Relaxed) as f32
                / job.total.load(Ordering::Relaxed).max(1) as f32;
            ui.add(egui::ProgressBar::new(frac).show_percentage());
        }
        if self.slice.is_some() && self.slice_gen == self.doc.changed {
            self.screen_preview(ui);
        }
        ui.collapsing("Layer and exposure", |ui| {
            let mut changed = false;
            changed |= drag_f32(
                ui,
                "Layer height",
                &mut self.settings.layer_mm,
                0.005,
                0.01,
                0.2,
                "mm",
            );
            let format = self.chosen_format();
            changed |= variable_layers_ui(ui, &mut self.settings, self.machine, format);
            changed |= drag_f32(
                ui,
                "Exposure",
                &mut self.settings.exposure_s,
                0.05,
                0.5,
                20.0,
                "s",
            );
            changed |= drag_f32(
                ui,
                "Bottom exposure",
                &mut self.settings.bottom_exposure_s,
                0.5,
                5.0,
                80.0,
                "s",
            );
            if changed {
                self.invalidate_slice();
            }
            ui.label("From the resin profile");
        });
    }

    /// The plate's checks for the Simple view. Warnings start with the
    /// warning sign, and are drawn in the warning colour.
    /// The plate's checks, each line with the one-click fix it has, if any.
    fn readiness(&self) -> Vec<(String, Option<Fix>)> {
        let warning = |text: String| format!("{}  {text}", egui_phosphor::regular::WARNING);
        let mut lines = Vec::new();
        let aside = self.doc.aside_groups();
        let tall = self
            .doc
            .objects
            .iter()
            .filter(|obj| !aside.contains(&obj.assembly_id()))
            .filter_map(|obj| self.doc.placed_bounds(obj))
            .map(|(_, max)| max.z)
            .fold(0.0f32, f32::max);
        let current = self
            .slice
            .as_ref()
            .filter(|_| self.slice_gen == self.doc.changed);
        if let Some(slice) = current.filter(|s| tall > 0.0 && s.heights_vary()) {
            let (thin, thick) = slice.thickness_range();
            let even = (tall / self.settings.layer_mm.max(0.01)).ceil() as u32;
            let text = format!(
                "{} layers of {thin:.3}–{thick:.3} mm · {tall:.0} mm tall on {} · {even} at a fixed {:.3} mm",
                slice.layers.len(),
                self.machine.name,
                self.settings.layer_mm
            );
            lines.push((text, None));
        } else if tall > 0.0 && self.settings.variable_layers {
            lines.push((
                format!(
                    "{tall:.0} mm tall on {} · layers of {:.3}–{:.3} mm",
                    self.machine.name, self.settings.min_layer_mm, self.settings.max_layer_mm
                ),
                None,
            ));
        } else if tall > 0.0 {
            let layers = ((tall / self.settings.layer_mm.max(0.01)).ceil() as u32).max(1);
            lines.push((
                format!(
                    "About {layers} layers · {tall:.0} mm tall on {}",
                    self.machine.name
                ),
                None,
            ));
        }
        if self.doc.outside_plate(self.plate()) {
            lines.push((warning("Model outside the plate".into()), None));
        } else if aside.is_empty() {
            lines.push(("All models on the plate".into(), None));
        }
        if !aside.is_empty() {
            let waiting = if aside.len() == 1 {
                "1 model waits beside the plate · not printed".to_string()
            } else {
                format!("{} models wait beside the plate · not printed", aside.len())
            };
            lines.push((waiting, Some(Fix::PutBack)));
        }
        if let Some(overlap) = self.doc.overlap_warning() {
            lines.push((warning(overlap), None));
        }
        let hollow: Vec<&str> = self
            .doc
            .objects
            .iter()
            .filter(|obj| obj.hollow)
            .map(|obj| obj.name.as_str())
            .collect();
        match hollow.as_slice() {
            [] => {}
            [name] => lines.push((
                warning(format!(
                    "{name} is hollow · the inside is very hard to cure · solid is safer"
                )),
                None,
            )),
            many => lines.push((
                warning(format!(
                    "{} models are hollow · the inside is very hard to cure · solid is safer",
                    many.len()
                )),
                None,
            )),
        }
        if let Some(name) = self.doc.hollow_without_drain() {
            lines.push((
                warning(format!("{name} is hollow with no drain hole")),
                Some(Fix::Drain),
            ));
        }
        let cups = match current.map(|slice| slice.cups.as_slice()) {
            None | Some([]) => None,
            Some([cup]) => Some(format!(
                "Suction cup from {:.1} to {:.1} mm · vent its floor at the blue ring",
                cup.z_mm, cup.top_mm
            )),
            Some(many) => Some(format!(
                "{} suction cups · vent each floor at its blue ring",
                many.len()
            )),
        };
        if let Some(text) = cups {
            let fix = (self.cups_to_vent() > 0).then_some(Fix::Vent);
            lines.push((warning(text), fix));
        }
        if self.slice.is_none() {
            lines.push(("Not sliced".into(), None));
        } else if self.slice_gen != self.doc.changed {
            lines.push(("Plate changed since the last slice".into(), None));
        } else if let Some(slice) = &self.slice {
            let minutes = slice.seconds / 60;
            let then = match self.printers.can_take_files() {
                Some(name) => format!("ready to send to {name}"),
                None => "ready to export".into(),
            };
            lines.push((
                format!("Sliced · {minutes} min · {:.1} ml · {then}", slice.cured_ml),
                None,
            ));
        }
        lines
    }

    fn text_ui(&mut self, ui: &mut egui::Ui) {
        use egui_phosphor::regular as icon;
        ui.heading("Text");
        let editing = match self.doc.selection {
            Selection::Object(id) => self.doc.object(id).and_then(|obj| {
                let label = obj.label.as_deref()?.clone();
                label.art.is_none().then_some((
                    id,
                    label,
                    obj.kind == VolumeKind::Negative,
                    obj.label_host(),
                ))
            }),
            _ => None,
        };
        match editing {
            Some((id, mut label, mut engrave, host)) => {
                ui.label(if host.is_some() {
                    "Text on a model · drag to slide it"
                } else {
                    "Text model"
                });
                if self.label_fields(ui, &mut label, &mut engrave, host.is_some()) {
                    let undo = !self.text_armed;
                    let depth = label.depth_mm;
                    match self.doc.edit_label(id, label, engrave, undo) {
                        Ok(notes) => {
                            self.text_armed = true;
                            self.text_note = notes.message();
                            self.invalidate_slice();
                        }
                        Err(err) => self.text_note = err,
                    }
                    if let Some(host) = host.and_then(|h| self.doc.object(h))
                        && engrave
                        && host.hollow
                        && depth >= host.wall_mm
                    {
                        self.text_note = format!(
                            "Cuts {depth:.1} mm into a {:.1} mm hollow wall · breaks through",
                            host.wall_mm
                        );
                    }
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui
                        .button("Use for new text")
                        .on_hover_text("Make these the settings for new text")
                        .clicked()
                        && let Some(obj) = self.doc.object(id)
                        && let Some(label) = obj.label.as_deref()
                    {
                        self.text_template = Label {
                            host: 0,
                            ..label.clone()
                        };
                        self.text_engrave = obj.kind == VolumeKind::Negative;
                        self.status = "Settings kept for new text".into();
                    }
                    if ui.button(format!("{}  Delete", icon::TRASH)).clicked() {
                        self.doc.selection = Selection::Object(id);
                        self.doc.delete_selection();
                        self.invalidate_slice();
                        self.text_note.clear();
                        self.status = "Text deleted".into();
                    }
                    if ui.button("Done").on_hover_text("Deselect").clicked() {
                        self.doc.selection = Selection::None;
                        self.doc.touch_xform();
                    }
                });
            }
            None => {
                ui.label(touch::words("Click a model to place · click text to edit"));
                let mut label = self.text_template.clone();
                let mut engrave = self.text_engrave;
                if self.label_fields(ui, &mut label, &mut engrave, true) {
                    self.text_template = label;
                    self.text_engrave = engrave;
                    self.text_note = match crate::text::layout(
                        &self.text_template.text,
                        &self.text_template.style,
                    ) {
                        Ok(laid) => missing_note(&laid.missing),
                        Err(err) => err.to_string(),
                    };
                }
                ui.add_space(6.0);
                if ui
                    .button(format!("{}  Add as its own model", icon::PLUS))
                    .on_hover_text("Flat text plaque on the plate")
                    .clicked()
                {
                    let template = self.text_template.clone();
                    match self.doc.add_text_model(&template, self.text_engrave) {
                        Ok(id) => {
                            self.doc.drop_object(id);
                            self.doc
                                .center_on_plate(id, self.machine.size_x, self.machine.size_y);
                            self.invalidate_slice();
                            self.text_note.clear();
                            self.status = "Text added as a model".into();
                        }
                        Err(err) => self.text_note = err,
                    }
                }
            }
        }
        if !self.text_note.is_empty() {
            ui.add_space(4.0);
            ui.colored_label(egui::Color32::from_rgb(232, 168, 72), &self.text_note);
        }
    }

    /// The text settings. Returns true when anything changed.
    fn label_fields(
        &mut self,
        ui: &mut egui::Ui,
        label: &mut Label,
        engrave: &mut bool,
        on_model: bool,
    ) -> bool {
        let mut changed = false;
        let edit = ui
            .add(
                egui::TextEdit::multiline(&mut label.text)
                    .desired_rows(2)
                    .desired_width(f32::INFINITY)
                    .hint_text("Text · Enter for a new line"),
            )
            .named("Text");
        self.text_typing = edit.has_focus();
        changed |= edit.changed();
        ui.horizontal(|ui| {
            ui.label("Font");
            changed |= self.font_picker(ui, &mut label.style);
        });
        ui.horizontal(|ui| {
            changed |= ui
                .selectable_value(engrave, false, "Raised")
                .on_hover_text("Letters stand out of the surface")
                .changed();
            changed |= ui
                .selectable_value(engrave, true, "Sunken")
                .on_hover_text("Letters cut into the surface")
                .changed();
        });
        egui::Grid::new("text-fields")
            .num_columns(2)
            .spacing([10.0, 4.0])
            .show(ui, |ui| {
                let by = ui.label("Letter height").id;
                changed |= ui
                    .add(
                        decimal_drag(&mut label.style.height_mm)
                            .update_while_editing(false)
                            .range(0.5..=300.0)
                            .speed(0.05)
                            .suffix(" mm"),
                    )
                    .labelled_by(by)
                    .on_hover_text("Capital letter height")
                    .changed();
                ui.end_row();
                ui.label(if *engrave { "Depth" } else { "Raised by" });
                changed |= ui
                    .add(
                        decimal_drag(&mut label.depth_mm)
                            .update_while_editing(false)
                            .range(0.1..=30.0)
                            .speed(0.02)
                            .suffix(" mm"),
                    )
                    .on_hover_text("Raise or cut depth · 0.6 mm or more reads well")
                    .changed();
                ui.end_row();
                if let Some((lo, default, hi)) = crate::text::weight_range(&label.style.font) {
                    ui.label("Weight");
                    let mut weight = if label.style.weight > 0.0 {
                        label.style.weight.clamp(lo, hi)
                    } else {
                        default
                    };
                    if ui
                        .add(
                            decimal_slider(&mut weight, lo..=hi)
                                .update_while_editing(false)
                                .step_by(10.0),
                        )
                        .on_hover_text("Variable font · any weight from thin to heavy")
                        .changed()
                    {
                        label.style.weight = weight;
                        changed = true;
                    }
                    ui.end_row();
                }
                let by = ui.label("Letter spacing").id;
                changed |= ui
                    .add(
                        decimal_drag(&mut label.style.spacing_mm)
                            .update_while_editing(false)
                            .range(-5.0..=20.0)
                            .speed(0.02)
                            .suffix(" mm"),
                    )
                    .labelled_by(by)
                    .changed();
                ui.end_row();
                if label.text.contains('\n') {
                    let by = ui.label("Line spacing").id;
                    changed |= ui
                        .add(
                            decimal_drag(&mut label.style.line_gap)
                                .update_while_editing(false)
                                .range(0.5..=3.0)
                                .speed(0.01)
                                .suffix(" ×"),
                        )
                        .labelled_by(by)
                        .changed();
                    ui.end_row();
                }
                let by = ui.label("Slant").id;
                changed |= ui
                    .add(
                        decimal_drag(&mut label.style.skew_deg)
                            .update_while_editing(false)
                            .range(-30.0..=30.0)
                            .speed(0.2)
                            .suffix("°"),
                    )
                    .labelled_by(by)
                    .on_hover_text("Lean the letters")
                    .changed();
                ui.end_row();
                if on_model {
                    let by = ui.label("Turn").id;
                    changed |= ui
                        .add(
                            decimal_slider(&mut label.angle_deg, -180.0..=180.0)
                                .update_while_editing(false)
                                .step_by(1.0)
                                .suffix("°"),
                        )
                        .labelled_by(by)
                        .on_hover_text("Turn the text on the surface")
                        .changed();
                    ui.end_row();
                }
            });
        ui.horizontal(|ui| {
            ui.label("Align");
            for (align, name) in [
                (crate::text::Align::Left, "Left"),
                (crate::text::Align::Center, "Centre"),
                (crate::text::Align::Right, "Right"),
            ] {
                changed |= ui
                    .selectable_value(&mut label.style.align, align, name)
                    .changed();
            }
        });
        if on_model {
            changed |= ui
                .checkbox(&mut label.follow_surface, "Follow the surface")
                .on_hover_text("Bend the letters over curves · off keeps tops flat")
                .changed();
        }
        changed
    }

    /// Bundled fonts, the system's fonts, or a font file.
    fn font_picker(&mut self, ui: &mut egui::Ui, style: &mut crate::text::TextStyle) -> bool {
        use egui_phosphor::regular as icon;
        let mut picked: Option<String> = None;
        egui::ComboBox::from_id_salt("text-font")
            .selected_text(crate::text::display_name(&style.font))
            .width(190.0)
            .show_ui(ui, |ui| {
                for (name, _) in crate::text::BUNDLED {
                    if ui.selectable_label(style.font == *name, *name).clicked() {
                        picked = Some((*name).to_string());
                    }
                }
                ui.separator();
                match crate::text::system_fonts() {
                    None => {
                        ui.label("Finding system fonts…");
                        ui.ctx()
                            .request_repaint_after(std::time::Duration::from_millis(200));
                    }
                    Some(list) if list.is_empty() => {
                        ui.label("No system fonts found");
                    }
                    Some(list) => {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.font_filter)
                                .hint_text(format!("Search {} fonts", list.len())),
                        )
                        .named("Search fonts");
                        let filter = self.font_filter.to_lowercase();
                        egui::ScrollArea::vertical()
                            .max_height(260.0)
                            .show(ui, |ui| {
                                for entry in list
                                    .iter()
                                    .filter(|e| {
                                        filter.is_empty() || e.name.to_lowercase().contains(&filter)
                                    })
                                    .take(500)
                                {
                                    if ui
                                        .selectable_label(style.font == entry.key, &entry.name)
                                        .clicked()
                                    {
                                        picked = Some(entry.key.clone());
                                    }
                                }
                            });
                    }
                }
            });
        if (ui
            .button(icon::FOLDER_OPEN)
            .named("Font from a file")
            .on_hover_text("Font file (TTF, OTF, TTC)")
            .clicked()
            || files::ready(&Ask::Font))
            && let Some(path) = FileDialog::new(Ask::Font)
                .add_filter("Fonts", &["ttf", "otf", "ttc", "otc"])
                .pick_file()
        {
            picked = Some(path.display().to_string());
        }
        match picked {
            Some(font) if font != style.font => {
                style.font = font;
                // Another font's weight axis has its own range and default.
                style.weight = 0.0;
                true
            }
            _ => false,
        }
    }

    fn svg_ui(&mut self, ui: &mut egui::Ui) {
        use egui_phosphor::regular as icon;
        ui.heading("SVG");
        let editing = match self.doc.selection {
            Selection::Object(id) => self.doc.object(id).and_then(|obj| {
                let label = obj.label.as_deref()?.clone();
                label.art.is_some().then_some((
                    id,
                    label,
                    obj.kind == VolumeKind::Negative,
                    obj.label_host(),
                ))
            }),
            _ => None,
        };
        match editing {
            Some((id, mut label, mut engrave, host)) => {
                ui.label(if host.is_some() {
                    "Drawing on a model · drag to slide it"
                } else {
                    "Drawing model"
                });
                let mut changed = self.art_fields(ui, &mut label, &mut engrave, host.is_some());
                ui.add_space(6.0);
                let mut gone = false;
                ui.horizontal_wrapped(|ui| {
                    if (ui
                        .button(format!("{}  Replace…", icon::FOLDER_OPEN))
                        .on_hover_text("Swap in another SVG at the same place and width")
                        .clicked()
                        || files::ready(&Ask::SvgReplace))
                        && let Some(art) = self.pick_svg(Ask::SvgReplace, label.art.as_ref())
                    {
                        label.art = Some(art);
                        changed = true;
                        // A new drawing is its own undo step.
                        self.text_armed = false;
                    }
                    if ui
                        .button("Use for new drawings")
                        .on_hover_text("Make these the settings for new drawings")
                        .clicked()
                    {
                        self.art_template = Some(Label {
                            host: 0,
                            ..label.clone()
                        });
                        self.art_engrave = engrave;
                        self.status = "Settings kept for new drawings".into();
                    }
                    if ui.button(format!("{}  Delete", icon::TRASH)).clicked() {
                        self.doc.selection = Selection::Object(id);
                        self.doc.delete_selection();
                        self.invalidate_slice();
                        self.text_note.clear();
                        self.status = "Drawing deleted".into();
                        gone = true;
                    }
                    if ui.button("Done").on_hover_text("Deselect").clicked() {
                        self.doc.selection = Selection::None;
                        self.doc.touch_xform();
                        gone = true;
                    }
                });
                if changed && !gone {
                    let undo = !self.text_armed;
                    let depth = label.depth_mm;
                    match self.doc.edit_label(id, label.clone(), engrave, undo) {
                        Ok(notes) => {
                            self.text_armed = true;
                            self.text_note = relief_note(&label, &notes);
                            self.invalidate_slice();
                        }
                        Err(err) => self.text_note = err,
                    }
                    if let Some(host) = host.and_then(|h| self.doc.object(h))
                        && engrave
                        && host.hollow
                        && depth >= host.wall_mm
                    {
                        self.text_note = format!(
                            "Cuts {depth:.1} mm into a {:.1} mm hollow wall · breaks through",
                            host.wall_mm
                        );
                    }
                }
            }
            None => {
                ui.label("Open an SVG, then click a model to place it · click a drawing to edit");
                if ui
                    .button(format!("{}  Open SVG…", icon::FOLDER_OPEN))
                    .on_hover_text("Uses filled shapes and lines, ignores colours · SVGs can also be dropped on the window")
                    .clicked()
                    || files::ready(&Ask::SvgNew)
                {
                    let keep = self.art_template.as_ref().and_then(|t| t.art.clone());
                    if let Some(art) = self.pick_svg(Ask::SvgNew, keep.as_ref()) {
                        self.set_art_template(art);
                    }
                }
                if let Some(mut template) = self.art_template.clone() {
                    let mut engrave = self.art_engrave;
                    if self.art_fields(ui, &mut template, &mut engrave, true) {
                        self.art_template = Some(template.clone());
                        self.art_engrave = engrave;
                    }
                    ui.add_space(6.0);
                    if ui
                        .button(format!("{}  Add as its own model", icon::PLUS))
                        .on_hover_text("Flat drawing plaque on the plate")
                        .clicked()
                    {
                        match self.doc.add_text_model(&template, engrave) {
                            Ok(id) => {
                                self.doc.drop_object(id);
                                self.doc.center_on_plate(
                                    id,
                                    self.machine.size_x,
                                    self.machine.size_y,
                                );
                                self.invalidate_slice();
                                self.status = "Drawing added as a model".into();
                            }
                            Err(err) => self.text_note = err,
                        }
                    }
                }
            }
        }
        if !self.text_note.is_empty() {
            ui.add_space(4.0);
            ui.colored_label(egui::Color32::from_rgb(232, 168, 72), &self.text_note);
        }
    }

    /// Makes `art` what the next click with the SVG tool puts on a model.
    fn set_art_template(&mut self, art: crate::art::Art) {
        let mut template = self.art_template.clone().unwrap_or_default();
        template.host = 0;
        template.art = Some(art);
        self.art_template = Some(template);
        self.status = "Drawing ready · click a model to place it".into();
    }

    /// Asks for an SVG file. `keep` is the drawing it replaces, whose width
    /// and mirroring carry over.
    fn pick_svg(&mut self, ask: Ask, keep: Option<&crate::art::Art>) -> Option<crate::art::Art> {
        let path = FileDialog::new(ask)
            .add_filter("SVG drawings", &["svg", "svgz"])
            .pick_file()?;
        self.load_svg(&path, keep)
    }

    fn load_svg(
        &mut self,
        path: &std::path::Path,
        keep: Option<&crate::art::Art>,
    ) -> Option<crate::art::Art> {
        let read = std::fs::read(path)
            .map_err(|e| format!("Could not read {}: {e}", path.display()))
            .and_then(|bytes| crate::art::svg_text(&bytes))
            .and_then(|svg| crate::art::drawing(&svg).map(|drawing| (svg, drawing)));
        match read {
            Ok((svg, drawing)) => {
                self.text_note = drawing.note().unwrap_or_default().to_string();
                let name = path.file_name().map_or_else(
                    || "drawing.svg".to_string(),
                    |n| n.to_string_lossy().into_owned(),
                );
                Some(crate::art::Art {
                    name,
                    svg: svg.into(),
                    width_mm: keep.map_or(25.0, |a| a.width_mm),
                    mirror: keep.is_some_and(|a| a.mirror),
                })
            }
            Err(err) => {
                self.text_note = err.clone();
                self.status = err;
                None
            }
        }
    }

    /// The drawing's settings. Returns true when anything changed.
    fn art_fields(
        &mut self,
        ui: &mut egui::Ui,
        label: &mut Label,
        engrave: &mut bool,
        on_model: bool,
    ) -> bool {
        let mut changed = false;
        let Label {
            art: Some(art),
            depth_mm,
            angle_deg,
            follow_surface,
            ..
        } = label
        else {
            return false;
        };
        let drawing = crate::art::drawing(&art.svg).ok();
        if let Some(drawing) = &drawing {
            art_preview(ui, drawing, art.mirror);
        }
        ui.label(egui::RichText::new(&art.name).strong());
        ui.horizontal(|ui| {
            changed |= ui
                .selectable_value(engrave, false, "Raised")
                .on_hover_text("Drawing stands out of the surface")
                .changed();
            changed |= ui
                .selectable_value(engrave, true, "Sunken")
                .on_hover_text("Drawing cut into the surface")
                .changed();
        });
        let aspect = drawing.as_ref().map_or(1.0, |d| d.size[1] / d.size[0]);
        egui::Grid::new("svg-fields")
            .num_columns(2)
            .spacing([10.0, 4.0])
            .show(ui, |ui| {
                let by = ui.label("Width").id;
                changed |= ui
                    .add(
                        decimal_drag(&mut art.width_mm)
                            .update_while_editing(false)
                            .range(1.0..=500.0)
                            .speed(0.1)
                            .max_decimals(2)
                            .suffix(" mm"),
                    )
                    .labelled_by(by)
                    .changed();
                ui.end_row();
                ui.label("Height");
                let mut height = art.width_mm * aspect;
                if ui
                    .add(
                        decimal_drag(&mut height)
                            .update_while_editing(false)
                            .range(0.5..=500.0)
                            .speed(0.1)
                            .max_decimals(2)
                            .suffix(" mm"),
                    )
                    .on_hover_text("Width follows to keep the shape")
                    .changed()
                    && aspect > 0.0
                {
                    art.width_mm = (height / aspect).clamp(1.0, 500.0);
                    changed = true;
                }
                ui.end_row();
                ui.label(if *engrave { "Depth" } else { "Raised by" });
                changed |= ui
                    .add(
                        decimal_drag(depth_mm)
                            .update_while_editing(false)
                            .range(0.1..=30.0)
                            .speed(0.02)
                            .suffix(" mm"),
                    )
                    .on_hover_text("Raise or cut depth · 0.6 mm or more reads well")
                    .changed();
                ui.end_row();
                if on_model {
                    let by = ui.label("Turn").id;
                    changed |= ui
                        .add(
                            decimal_slider(angle_deg, -180.0..=180.0)
                                .update_while_editing(false)
                                .step_by(1.0)
                                .suffix("°"),
                        )
                        .labelled_by(by)
                        .on_hover_text("Turn the drawing on the surface")
                        .changed();
                    ui.end_row();
                }
            });
        changed |= ui
            .checkbox(&mut art.mirror, "Mirror")
            .on_hover_text("Flip left to right, for stamps and moulds")
            .changed();
        if on_model {
            changed |= ui
                .checkbox(follow_surface, "Follow the surface")
                .on_hover_text("Bend the drawing over curves · off keeps the top flat")
                .changed();
        }
        changed
    }

    fn measure_ui(&mut self, ui: &mut egui::Ui) {
        ui.heading("Measure");
        match (self.measure_a, self.measure_b) {
            (Some(a), Some(b)) => {
                let d = b - a;
                ui.label(
                    egui::RichText::new(format!("{:.2} mm", d.length()))
                        .size(28.0)
                        .strong(),
                );
                ui.label(format!(
                    "X {:.2}   Y {:.2}   Z {:.2} mm",
                    d.x.abs(),
                    d.y.abs(),
                    d.z.abs()
                ));
                ui.label(format!("From {:.1}, {:.1}, {:.1}", a.x, a.y, a.z));
                ui.label(format!("To {:.1}, {:.1}, {:.1}", b.x, b.y, b.z));
            }
            (Some(_), None) => {
                ui.label(touch::words("Click the second point"));
            }
            _ => {
                ui.label(touch::words("Click a point on a model or the bed"));
            }
        }
        if ui.button("Clear").clicked() {
            self.measure_a = None;
            self.measure_b = None;
            self.measure_gen = self.measure_gen.wrapping_add(1);
        }
    }

    fn paint_measure(&self, frame: &mut PlateFrame) {
        let Some(a) = self.measure_a else {
            return;
        };
        let color = [0.96, 0.84, 0.28];
        let cross = |frame: &mut PlateFrame, p: Vec3| {
            let n = 1.2;
            frame.add_line(p - Vec3::X * n, p + Vec3::X * n, color);
            frame.add_line(p - Vec3::Y * n, p + Vec3::Y * n, color);
            frame.add_line(p - Vec3::Z * n, p + Vec3::Z * n, color);
        };
        cross(frame, a);
        if let Some(b) = self.measure_b {
            cross(frame, b);
            frame.add_line(a, b, color);
        }
    }

    fn remember_recent(&mut self, path: &std::path::Path) {
        let text = path.display().to_string();
        self.recent.retain(|p| p != &text);
        self.recent.insert(0, text);
        self.recent.truncate(8);
    }

    fn touch_view(&mut self) {
        self.view_rev = self.view_rev.wrapping_add(1);
    }

    fn toggle_view(&mut self, ui: &mut egui::Ui, label: &str, value: bool) -> bool {
        let mut value = value;
        if ui.checkbox(&mut value, label).changed() {
            self.touch_view();
        }
        value
    }

    fn toggle_hidden(&mut self, id: u64) {
        if !self.hidden_models.remove(&id) {
            self.hidden_models.insert(id);
        }
        self.touch_view();
    }

    fn section_controls(&mut self, ui: &mut egui::Ui) {
        let mut on = self.plate_view.section;
        if ui.checkbox(&mut on, "Cut the view").changed() {
            self.plate_view.section = on;
            self.cuts_custom = true;
            self.touch_view();
        }
        let (min_z, max_z) = self.cut_limits();
        let mut z = self.plate_view.section_z;
        if drag_f32(ui, "Top cut", &mut z, 0.1, min_z, max_z, "mm") {
            self.plate_view.section_z = z.max(self.plate_view.section_lo + 0.15);
            self.plate_view.section = true;
            self.cuts_custom = true;
            self.touch_view();
        }
        let mut lo = self.plate_view.section_lo;
        if drag_f32(ui, "Bottom cut", &mut lo, 0.1, min_z, max_z, "mm") {
            self.plate_view.section_lo = lo.min(self.plate_view.section_z - 0.15);
            self.plate_view.section = true;
            self.cuts_custom = true;
            self.touch_view();
        }
        ui.weak("View only · supports stay drawn");
    }

    fn model_z_span(&self) -> Option<(f32, f32)> {
        let mut lo = f32::MAX;
        let mut hi = f32::MIN;
        let mut any = false;
        for obj in &self.doc.objects {
            if self.hidden_models.contains(&obj.id) || obj.kind == VolumeKind::Negative {
                continue;
            }
            if let Some((min, max)) = Document::display_bounds(obj) {
                lo = lo.min(min.z);
                hi = hi.max(max.z);
                any = true;
            }
        }
        if any && hi > lo + 0.05 {
            Some((lo, hi))
        } else {
            None
        }
    }

    fn cut_limits(&self) -> (f32, f32) {
        if let Some((lo, hi)) = self.model_z_span() {
            (lo, hi.max(lo + 0.5))
        } else {
            (0.0, self.machine.size_z.max(1.0))
        }
    }

    /// Park the handles on the top and bottom of the part until the user drags.
    fn fit_cuts_to_models(&mut self) {
        let Some((lo, hi)) = self.model_z_span() else {
            return;
        };
        self.plate_view.section_lo = lo;
        self.plate_view.section_z = hi;
        self.plate_view.section = true;
        self.touch_view();
    }

    fn nudge_top_cut(&mut self, dy: f32) {
        let (_, max_z) = self.cut_limits();
        let gap = 0.15;
        // The bottom cut can sit above a model that has since shrunk, so the
        // floor never rises past the top: min and max, not clamp, which
        // panics when its ends cross.
        self.plate_view.section_z = (self.plate_view.section_z + dy)
            .min(max_z)
            .max((self.plate_view.section_lo + gap).min(max_z));
        self.plate_view.section = true;
        self.cuts_custom = true;
        self.touch_view();
        self.sync_preview_to_cut();
    }

    fn sync_preview_to_cut(&mut self) {
        let Some(slice) = &self.slice else {
            return;
        };
        if slice.layers.is_empty() {
            return;
        }
        let z = self.plate_view.section_z;
        let mut best = 0usize;
        let mut best_d = f32::MAX;
        for (i, layer) in slice.layers.iter().enumerate() {
            let d = (layer.z_top_mm - z).abs();
            if d < best_d {
                best_d = d;
                best = i;
            }
        }
        self.preview_index = best;
    }

    fn support_visibility(&mut self, ui: &mut egui::Ui) {
        ui.label("Support pieces");
        self.plate_view.contacts = self.toggle_view(ui, "Contact points", self.plate_view.contacts);
        self.plate_view.necks = self.toggle_view(ui, "Necks", self.plate_view.necks);
        self.plate_view.trunks = self.toggle_view(ui, "Trunks", self.plate_view.trunks);
        self.plate_view.feet = self.toggle_view(ui, "Feet", self.plate_view.feet);
        self.plate_view.branches = self.toggle_view(ui, "Branches", self.plate_view.branches);
        self.plate_view.braces = self.toggle_view(ui, "Braces", self.plate_view.braces);
        self.plate_view.rafts = self.toggle_view(ui, "Rafts", self.plate_view.rafts);
        ui.horizontal_wrapped(|ui| {
            if ui.button("Tips only").clicked() {
                self.plate_view.tips_only();
                self.touch_view();
            }
            if ui.button("Show all pieces").clicked() {
                self.plate_view.show_all_pieces();
                self.touch_view();
            }
        });
        ui.weak("Hidden pieces still print");
    }

    fn model_list(&mut self, ui: &mut egui::Ui) {
        ui.heading("Models");
        ui.label(format!(
            "{}  ·  {:.0} × {:.0} × {:.0} mm",
            self.machine.name, self.machine.size_x, self.machine.size_y, self.machine.size_z
        ));
        if self.doc.objects.is_empty() {
            ui.weak("No models");
        }
        // Each model, then the text on it, indented.
        let mut order: Vec<&crate::scene::Object> = Vec::with_capacity(self.doc.objects.len());
        let mut parts: HashMap<u64, usize> = HashMap::new();
        let mut texts: HashMap<u64, Vec<&crate::scene::Object>> = HashMap::new();
        for obj in &self.doc.objects {
            *parts.entry(obj.assembly_id()).or_default() += 1;
            if let Some(host) = obj.label_host() {
                texts.entry(host).or_default().push(obj);
            }
        }
        let mut tips: HashMap<u64, usize> = HashMap::new();
        for support in &self.doc.supports {
            *tips.entry(support.object_id).or_default() += 1;
        }
        let ids: HashSet<u64> = self.doc.objects.iter().map(|o| o.id).collect();
        for obj in &self.doc.objects {
            if obj.label_host().is_some_and(|host| ids.contains(&host)) {
                continue;
            }
            order.push(obj);
            order.extend(texts.remove(&obj.id).unwrap_or_default());
        }
        let aside = self.doc.aside_groups();
        let rows: Vec<(u64, String, usize, bool)> = order
            .into_iter()
            .map(|obj| {
                let n = tips.get(&obj.id).copied().unwrap_or(0);
                let grouped = parts.get(&obj.assembly_id()).is_some_and(|&n| n > 1);
                let negative = obj.kind == VolumeKind::Negative;
                let mut name = obj.name.clone();
                if obj.label_host().is_some() {
                    let how = if negative { "sunken" } else { "raised" };
                    name = format!("    ↳ {name}  ·  {how}");
                } else if negative {
                    name = format!("{name}  ·  negative");
                } else if grouped {
                    name = format!("{name}  ·  part");
                }
                if obj.label_host().is_none() && aside.contains(&obj.assembly_id()) {
                    name = format!("{name}  ·  set aside");
                }
                (obj.id, name, n, negative)
            })
            .collect();
        let mut select = None;
        let mut toggle = None;
        let multi = ui.input(|i| i.modifiers.shift || i.modifiers.command);
        for (id, name, n, _) in rows {
            let selected = self.doc.selection == Selection::Object(id) || self.picked.contains(&id);
            let label = if n > 0 {
                format!("{name}  ·  {n}")
            } else {
                name
            };
            ui.horizontal(|ui| {
                let mut shown = !self.hidden_models.contains(&id);
                if ui
                    .checkbox(&mut shown, "")
                    .named(&format!("Show {}", label.trim()))
                    .on_hover_text("Show in view · hidden models still print")
                    .changed()
                {
                    toggle = Some((id, shown));
                }
                if ui
                    .selectable_label(selected, label)
                    .on_hover_text("Ctrl-click or Shift-click to multi-select")
                    .clicked()
                {
                    select = Some((id, multi));
                }
            });
        }
        if !self.hidden_models.is_empty() && ui.button("Show all models").clicked() {
            self.hidden_models.clear();
            self.touch_view();
        }
        if let Some((id, shown)) = toggle {
            if shown {
                self.hidden_models.remove(&id);
            } else {
                self.hidden_models.insert(id);
            }
            self.touch_view();
        }
        if let Some((id, shift)) = select {
            self.pick_model(id, shift);
            // Text and drawings are edited with their own tools.
            if let Some(label) = self.doc.object(id).and_then(|o| o.label.as_deref()) {
                self.tool = if label.art.is_some() {
                    Tool::Svg
                } else {
                    Tool::Text
                };
                self.view = View::Design;
            }
        }
        let picked_n = self.picked_ids().len();
        if picked_n > 1 {
            ui.label(format!(
                "{picked_n} models selected · right-click one: assemble, boolean, RERF grid"
            ));
        }
        if let Selection::Object(id) = self.doc.selection
            && let Some(obj) = self.doc.object_mut(id)
        {
            ui.horizontal(|ui| {
                ui.label("Name");
                ui.text_edit_singleline(&mut obj.name).named("Model name");
            });
            if let Some(line) = self.size_line(id) {
                ui.weak(line);
            }
            self.own_exposure_row(ui, id);
        }
        ui.add_space(6.0);
        self.model_actions(ui);
    }

    /// Model `id`'s size on the plate and the resin it takes solid.
    fn size_line(&self, id: u64) -> Option<String> {
        let obj = self.doc.object(id)?;
        let (lo, hi) = self.doc.placed_bounds(obj)?;
        let size = hi - lo;
        let mut line = format!("{:.1} × {:.1} × {:.1} mm", size.x, size.y, size.z);
        if obj.kind != VolumeKind::Negative {
            let ml = self.doc.solid_ml(obj);
            line.push_str(&format!(" · {ml:.1} ml"));
            if obj.hollow {
                line.push_str(" before hollowing");
            }
        }
        Some(line)
    }

    /// The selected model's own exposure: off cures it for the plate's
    /// time, on for its own.
    fn own_exposure_row(&mut self, ui: &mut egui::Ui, id: u64) {
        let id = self.doc.owner(id);
        if self
            .doc
            .object(id)
            .is_none_or(|o| o.kind == VolumeKind::Negative)
        {
            return;
        }
        let now = self.doc.own_time(id);
        let mut own = now.is_some();
        let mut time = now.unwrap_or(self.settings.exposure_s);
        let mut changed = false;
        let mut started = false;
        ui.horizontal(|ui| {
            let check = ui.checkbox(&mut own, "Own exposure").on_hover_text(
                "Cure time for this model only · layers cure in steps, shortest time first · its text and parts share it",
            );
            changed |= check.changed();
            started |= check.changed();
            let field = ui.add_enabled(
                own,
                decimal_drag(&mut time)
                    .update_while_editing(false)
                    .speed(0.05)
                    .range(crate::slice::stack::OWN_EXPOSURE_S)
                    .max_decimals(2)
                    .suffix(" s"),
            );
            changed |= field.changed();
            started |= field.drag_started() || (field.changed() && !field.dragged());
        });
        if started && !self.gesture {
            self.doc.remember_time(id);
            // A drag is one step however far it goes.
            self.gesture = ui.input(|i| i.pointer.primary_down());
        }
        if changed {
            self.doc.set_own_time(id, own.then_some(time));
            self.invalidate_slice();
        }
        if own && let Some(why) = self.own_exposure_trouble(self.chosen_format()) {
            ui.colored_label(ui.visuals().warn_fg_color, why);
        }
    }

    fn model_actions(&mut self, ui: &mut egui::Ui) {
        let Some(id) = self.doc.edit_target() else {
            ui.weak(if cfg!(target_os = "android") {
                "No model selected · press and hold a model for its menu"
            } else {
                "No model selected · right-click a model for its menu"
            });
            return;
        };
        let hollow = self.doc.object(id).is_some_and(|obj| obj.hollow);
        ui.horizontal_wrapped(|ui| {
            let button = ui.button(if hollow { "Make solid" } else { "Hollow" });
            let button = if hollow {
                button
            } else {
                button.on_hover_text(format!("Not recommended · {HOLLOW_RISK}"))
            };
            if button.clicked() {
                self.toggle_hollow(id);
            }
            let drain = ui.add_enabled(hollow, egui::Button::new("Drain"));
            if drain
                .on_hover_text(DRAIN_HINT)
                .on_disabled_hover_text(SOLID_NO_DRAIN)
                .clicked()
            {
                self.drain_models(&[id]);
            }
            if ui.button("Add supports").clicked() {
                self.grow_supports(false);
            }
        });
    }

    fn toggle_hollow(&mut self, id: u64) {
        let Some(obj) = self.doc.object_mut(id) else {
            return;
        };
        obj.hollow = !obj.hollow;
        let on = obj.hollow;
        self.doc.touch_xform();
        self.invalidate_slice();
        self.status = if on {
            "Hollowed at your own risk · the inside is very hard to cure · drain it at the lowest point"
                .into()
        } else {
            "Set to solid".into()
        };
    }

    /// Drains each of `ids` that is hollow at the lowest point of every
    /// closed space inside that no hole reaches yet, and says what it did.
    pub(super) fn drain_models(&mut self, ids: &[u64]) {
        let mut done = crate::scene::Drained::default();
        let mut hollow = 0;
        for &id in ids {
            if let Some(drained) = self.doc.drain_lowest(id) {
                hollow += 1;
                done.spaces += drained.spaces;
                done.drained += drained.drained;
                done.holes += drained.holes;
                done.plugs += drained.plugs;
            }
        }
        if done.holes > 0 {
            self.invalidate_slice();
        }
        let mut status = match (hollow, done.spaces, done.holes) {
            (0, ..) => SOLID_NO_DRAIN.to_string(),
            (_, 0, _) if done.drained > 0 => {
                "Already drained · each space inside has a hole".into()
            }
            (_, 0, _) => "No closed space inside · nothing to drain".into(),
            (_, _, 0) => "No way in from outside · click the shell to place a hole".into(),
            (_, spaces, holes) if holes == spaces => format!(
                "Drained at the lowest point · {}",
                plural(holes, "hole", "holes")
            ),
            (_, spaces, holes) => {
                format!("Drained {holes} of {spaces} spaces · click the shell for the rest")
            }
        };
        if done.plugs > 0 {
            status += &format!(
                " · {} beside the model",
                plural(done.plugs, "plug", "plugs")
            );
        }
        self.status = status;
    }

    fn grow_supports(&mut self, platform_only: bool) {
        let targets = self.selected_targets();
        if targets.is_empty() {
            self.status = "No model selected".into();
            return;
        }
        for &tid in &targets {
            if let Some(obj) = self.doc.object_mut(tid) {
                obj.support.platform_only = platform_only;
            }
            self.doc.sync_defaults_from(tid);
        }
        let many = targets.len();
        self.start_support_job(
            "Adding supports",
            targets,
            false,
            crate::scene::Prepare::default(),
            move |app, added, _, _| {
                app.status = if added == 0 {
                    "No overhangs need supports".into()
                } else if many > 1 {
                    format!("Supports added on {many} models")
                } else {
                    "Supports added".into()
                };
            },
        );
    }

    fn props_panel(&mut self, ui: &mut egui::Ui) {
        let mut scroll = egui::ScrollArea::vertical();
        // On a phone's short panel, another tool's settings start at the top,
        // not where the last one's were left.
        let empty = self.doc.selection == Selection::None;
        let page = Some((self.view, self.tool, self.simple_page, empty));
        if self.touch.compact && self.touch.page != page {
            self.touch.page = page;
            scroll = scroll.vertical_scroll_offset(0.0);
        }
        scroll.show(ui, |ui| {
            // As wide as the panel, whatever it holds.
            ui.set_min_width(ui.available_width());
            // A model change being worked out shows on every tab, with Stop.
            let busy = self.shape_job_banner(ui);
            if self.view == View::Design {
                if self.tool == Tool::Select {
                    self.design_intro(ui);
                    ui.separator();
                }
                ui.add_enabled_ui(!busy, |ui| self.tool_panel(ui));
                ui.separator();
                egui::CollapsingHeader::new("Models")
                    .default_open(self.workshop)
                    .show(ui, |ui| self.model_list(ui));
                return;
            }
            if self.simple_page != 0 && touch::on() {
                self.simple_panel(ui);
                return;
            }
            if !self.workshop {
                if self.tool == Tool::Select {
                    self.simple_panel(ui);
                    return;
                }
                // A tool picked on the left shows its own controls, even in Simple.
                if ui.button("Back").clicked() {
                    self.tool = Tool::Select;
                }
                ui.separator();
                self.tool_panel(ui);
                return;
            }
            if self.touch.compact && self.view == View::Preview {
                self.slice_ui(ui);
                return;
            }
            // A phone shows a few lines at a time: a tool's own come first.
            let tool_first = self.touch.compact && self.tool != Tool::Select;
            if tool_first {
                self.tool_panel(ui);
            } else {
                self.model_list(ui);
            }
            ui.separator();
            if tool_first {
                self.model_list(ui);
            } else {
                self.tool_panel(ui);
            }
            ui.separator();
            egui::CollapsingHeader::new("Print settings")
                .id_salt(("print-settings", touch::on()))
                .default_open(!touch::on())
                .show(ui, |ui| self.slice_ui(ui));
        });
    }

    fn tool_panel(&mut self, ui: &mut egui::Ui) {
        if let Selection::Object(id) = self.doc.selection {
            let art = self
                .doc
                .object(id)
                .and_then(|o| o.label.as_deref())
                .map(|l| l.art.is_some());
            match (self.tool, art) {
                // Text and drawings each have their own panel.
                (Tool::Text, Some(true)) => self.tool = Tool::Svg,
                (Tool::Svg, Some(false)) => self.tool = Tool::Text,
                (Tool::Text | Tool::Svg, _) => {}
                // Other tools work on the model under the text, not the
                // text itself.
                _ => {
                    let owner = self.doc.owner(id);
                    if owner != id {
                        self.doc.selection = Selection::Object(owner);
                        self.picked.remove(&id);
                        self.picked.insert(owner);
                    }
                }
            }
        }
        match self.tool {
            Tool::Select => self.select_ui(ui),
            Tool::Move => self.move_ui(ui),
            Tool::Rotate => self.rotate_ui(ui),
            Tool::Scale => self.scale_ui(ui),
            Tool::Mirror => self.mirror_ui(ui),
            Tool::Hollow => self.hollow_ui(ui),
            Tool::Drain => self.drain_ui(ui),
            Tool::Support => self.support_ui(ui),
            Tool::Measure => self.measure_ui(ui),
            Tool::Text => self.text_ui(ui),
            Tool::Svg => self.svg_ui(ui),
            Tool::Paint => self.paint_ui(ui),
            Tool::Texture => self.texture_ui(ui),
            Tool::Shapes => self.shapes_ui(ui),
            Tool::Cut => self.cut_ui(ui),
            Tool::Combine => self.combine_ui(ui),
            Tool::Drill => self.drill_ui(ui),
            Tool::Carry => self.carrying_ui(ui),
            Tool::Mesh => self.mesh_ui(ui),
            Tool::Lithophane => self.lithophane_ui(ui),
            Tool::LayFlat => self.lay_flat_ui(ui),
        }
    }

    /// The short support block on the Simple page.
    fn simple_supports(&mut self, ui: &mut egui::Ui, id: u64) {
        ui.strong("Supports");
        let Some(mut profile) = self.doc.object(id).map(|obj| obj.support) else {
            return;
        };
        let current = profile.preset.min(PRESETS.len() - 1);
        let mut chosen = None;
        ui.horizontal_wrapped(|ui| {
            for (i, preset) in PRESETS.iter().enumerate() {
                if ui
                    .selectable_label(i == current, preset.name)
                    .on_hover_text(preset.blurb)
                    .clicked()
                    && i != current
                {
                    chosen = Some(i);
                }
            }
        });
        if let Some(i) = chosen {
            profile.preset = i;
            profile.style = PRESETS[i].style;
            self.write_support(id, profile);
            if self
                .doc
                .supports
                .iter()
                .any(|s| s.object_id == id && !s.manual)
            {
                self.respace_supports(id, PRESETS[i].name);
            }
            self.invalidate_slice();
        }
        let (stats, gaps) = self.support_numbers(id);
        ui.horizontal_wrapped(|ui| {
            let label = if stats.tips == 0 {
                "Add supports"
            } else {
                "Generate again"
            };
            if ui.button(label).clicked() {
                self.generate_supports();
            }
            if ui
                .button("Edit by hand")
                .on_hover_text("Support tool\nClick an underside: add a tip\nDrag a tip: slide it\nRight-click a tip: remove it")
                .clicked()
            {
                self.tool = Tool::Support;
            }
            let targets = self.selected_targets();
            let any_supports = targets.iter().any(|&tid| {
                self.doc.supports.iter().any(|s| self.doc.owner(s.object_id) == tid)
                    || self.doc.object(tid).is_some_and(|o| o.support.edge_fin.enabled)
            });
            if any_supports && ui.button("Remove").clicked() {
                self.clear_selected_supports(false);
            }
        });
        if stats.tips > 0 || stats.fins > 0 {
            let mut line = stats.words();
            if stats.failed > 0 {
                line += &format!(" · {} with no way down (red)", stats.failed);
            }
            if gaps > 0 {
                line += &format!(" · {} unsupported", plural(gaps, "spot", "spots"));
            }
            ui.label(line);
        }
    }

    fn edit_vec(
        &mut self,
        ui: &mut egui::Ui,
        id: u64,
        kind: &'static str,
        speed: f32,
        suffix: &str,
    ) {
        let Some(obj) = self.doc.object(id) else {
            return;
        };
        let before_pos = obj.position;
        let before_rot = obj.rotation_deg;
        let before_scale = obj.scale;
        let mut value = match kind {
            "pos" => obj.position,
            _ => obj.rotation_deg,
        };
        let mut started = false;
        let mut changed = false;
        grid_drag(ui, &mut value, speed, suffix, &mut started, &mut changed);
        if (started || changed) && !self.gesture {
            self.doc
                .remember_xform(id, before_pos, before_rot, before_scale);
            // A typed number is a step of its own.
            self.gesture = started;
        }
        if changed {
            match kind {
                "pos" => {
                    if let Some(obj) = self.doc.object_mut(id) {
                        obj.position = value;
                    }
                }
                _ => self.doc.keep_floor(id, |obj| obj.rotation_deg = value),
            }
            self.doc.touch_xform();
            self.invalidate_slice();
        }
    }

    fn tip_fields(&mut self, ui: &mut egui::Ui) {
        let Selection::Support(id) = self.doc.selection else {
            self.tip_field_for = None;
            return;
        };
        let Some(support) = self.doc.supports.iter().find(|s| s.id == id).copied() else {
            self.tip_field_for = None;
            return;
        };
        let (at, normal) = self.doc.support_world(&support);
        let failed = self.doc.routes_ready(support.object_id)
            && self.doc.failed_tips_of(support.object_id).contains(&id);
        ui.group(|ui| {
            let count = self.selected_support_ids().len();
            ui.horizontal(|ui| {
                if count > 1 {
                    ui.strong(format!("{count} tips selected"));
                } else if support.fin > 0 {
                    ui.strong("Selected point of a fin");
                } else {
                    ui.strong("Selected tip");
                }
                ui.label(if support.fin > 0 {
                    "manual".into()
                } else if support.manual {
                    format!("manual · {}", support.kind.label())
                } else {
                    "automatic".into()
                });
                if support.base.is_some() {
                    ui.weak("· pinned base");
                }
            });
            if failed {
                ui.colored_label(
                    egui::Color32::from_rgb(232, 96, 80),
                    "No way down · move or delete it",
                );
            }
            let mut x = at.x;
            let mut y = at.y;
            let mut started = false;
            let mut changed = false;
            ui.horizontal(|ui| {
                let by = ui.label("X").id;
                let rx = ui
                    .add(
                        decimal_drag(&mut x)
                            .update_while_editing(false)
                            .speed(0.05)
                            .suffix(" mm"),
                    )
                    .labelled_by(by);
                let by = ui.label("Y").id;
                let ry = ui
                    .add(
                        decimal_drag(&mut y)
                            .update_while_editing(false)
                            .speed(0.05)
                            .suffix(" mm"),
                    )
                    .labelled_by(by);
                started = rx.drag_started() || ry.drag_started();
                changed = rx.changed() || ry.changed();
            });
            let lean = normal.dot(-Vec3::Z).clamp(-1.0, 1.0).acos().to_degrees();
            ui.label(format!(
                "Contact at {:.2} mm · surface {lean:.0}° from facing down",
                at.z
            ));
            let moved = (x - at.x).abs() > 1e-4 || (y - at.y).abs() > 1e-4;
            if (started || changed) && moved {
                if self.doc.tip_can_land(id, x, y) {
                    if self.tip_field_for != Some(id) {
                        self.doc.remember_supports();
                        self.tip_field_for = Some(id);
                    }
                    let _ = self.doc.reseat_support(id, x, y);
                    self.invalidate_slice();
                } else {
                    self.status = "Tip not moved · off the model".into();
                }
            }
            ui.weak("Arrow keys: 1 mm · Shift: 0.1 mm");
            let del_label = if count > 1 {
                format!("Delete {count} tips")
            } else if support.fin > 0 {
                "Delete fin".into()
            } else {
                "Delete tip".into()
            };
            if ui.button(del_label).clicked() {
                let ids = self.selected_support_ids();
                self.tip_field_for = None;
                self.delete_tips(&ids);
            }
        });
    }

    fn select_ui(&mut self, ui: &mut egui::Ui) {
        ui.heading("Select");
        ui.checkbox(&mut self.snap_mm, "Snap moves to 1 mm");
        if let Selection::Support(_) = self.doc.selection {
            self.tip_fields(ui);
            return;
        }
        if let Selection::Drain(id) = self.doc.selection {
            if let Some(drain) = self.doc.drains.iter().find(|d| d.id == id).copied() {
                ui.label(format!(
                    "Hole {:.1} mm across · {:.1} mm deep",
                    drain.radius_mm * 2.0,
                    drain.depth_mm
                ));
                ui.weak("Size: Hole tool · Delete to remove");
            }
            return;
        }
        let Selection::Object(id) = self.doc.selection else {
            ui.weak("No model selected");
            self.arrange_ui(ui);
            return;
        };
        self.size_label(ui, id);
        ui.add_space(6.0);
        self.arrange_ui(ui);
        ui.horizontal_wrapped(|ui| {
            if ui.button("Drop to bed").clicked() {
                self.doc.push_xform_undo(id);
                self.doc.drop_object(id);
                self.invalidate_slice();
            }
            if ui.button("Center").clicked() {
                self.doc.push_xform_undo(id);
                self.doc
                    .center_on_plate(id, self.machine.size_x, self.machine.size_y);
                self.invalidate_slice();
            }
            if ui.button("Flip normals").clicked() {
                self.doc.flip_normals(id);
                self.invalidate_slice();
            }
            if ui.button("Repair").clicked() {
                self.repair_model(id);
            }
        });
    }

    fn move_ui(&mut self, ui: &mut egui::Ui) {
        ui.heading("Move");
        ui.checkbox(&mut self.snap_mm, "Snap moves to 1 mm");
        let Selection::Object(id) = self.doc.selection else {
            ui.weak("No model selected");
            return;
        };
        self.edit_vec(ui, id, "pos", 0.1, "mm");
        let picked = self.picked_ids();
        let targets: Vec<u64> = if picked.len() > 1 { picked } else { vec![id] };
        ui.horizontal_wrapped(|ui| {
            if ui.button("Drop to bed").clicked() {
                if targets.len() > 1 {
                    self.doc.remember_plate();
                } else {
                    self.doc.push_xform_undo(id);
                }
                for &tid in &targets {
                    self.doc.drop_object(tid);
                }
                self.invalidate_slice();
            }
            if ui.button("Center").clicked() {
                if targets.len() > 1 {
                    self.doc.remember_plate();
                } else {
                    self.doc.push_xform_undo(id);
                }
                for &tid in &targets {
                    self.doc
                        .center_on_plate(tid, self.machine.size_x, self.machine.size_y);
                }
                self.invalidate_slice();
            }
        });
        if targets.len() > 1 {
            ui.horizontal_wrapped(|ui| {
                ui.label("Align");
                if ui
                    .little_button("X")
                    .on_hover_text("Align selected models to the same X center")
                    .clicked()
                {
                    let xs: Vec<f32> = targets
                        .iter()
                        .filter_map(|&tid| self.doc.object(tid).map(|o| o.position.x))
                        .collect();
                    if !xs.is_empty() {
                        let mean = xs.iter().sum::<f32>() / xs.len() as f32;
                        self.doc.remember_plate();
                        for &tid in &targets {
                            if let Some(obj) = self.doc.object_mut(tid) {
                                obj.position.x = mean;
                            }
                        }
                        self.doc.touch_xform();
                        self.invalidate_slice();
                        self.status =
                            format!("Aligned {} on X", plural(targets.len(), "model", "models"));
                    }
                }
                if ui
                    .little_button("Y")
                    .on_hover_text("Align selected models to the same Y center")
                    .clicked()
                {
                    let ys: Vec<f32> = targets
                        .iter()
                        .filter_map(|&tid| self.doc.object(tid).map(|o| o.position.y))
                        .collect();
                    if !ys.is_empty() {
                        let mean = ys.iter().sum::<f32>() / ys.len() as f32;
                        self.doc.remember_plate();
                        for &tid in &targets {
                            if let Some(obj) = self.doc.object_mut(tid) {
                                obj.position.y = mean;
                            }
                        }
                        self.doc.touch_xform();
                        self.invalidate_slice();
                        self.status =
                            format!("Aligned {} on Y", plural(targets.len(), "model", "models"));
                    }
                }
            });
        }
    }

    /// Turns a model the way up with the fewest supports, and says what
    /// that saved.
    fn orient_for_supports(&mut self, id: u64) {
        let Some(found) = self.doc.auto_orient(id) else {
            return;
        };
        self.invalidate_slice();
        let (before, after) = (found.before, found.after);
        self.status = if found.turned {
            format!(
                "Turned for fewer supports · overhang {} → {} mm² · low points {} → {}",
                grouped(before.overhang_mm2.round() as usize),
                grouped(after.overhang_mm2.round() as usize),
                before.low_points,
                after.low_points
            )
        } else {
            "Already the way up with the fewest supports · dropped to the bed".into()
        };
    }

    /// The suction cups the last slice of this plate found, while it
    /// still matches the plate.
    pub(super) fn cups_to_vent(&self) -> usize {
        if self.opened.is_some() || self.slice_gen != self.doc.changed {
            return 0;
        }
        self.slice.as_ref().map_or(0, |slice| slice.cups.len())
    }

    /// Drills a vent up through the floor of each suction cup the last
    /// slice found, and says how many.
    pub(super) fn vent_cups(&mut self) {
        if self.cups_to_vent() == 0 {
            return;
        }
        let Some(slice) = &self.slice else {
            return;
        };
        let floors: Vec<(Vec3, f32)> = slice
            .cups
            .iter()
            .map(|cup| (Vec3::new(cup.x_mm, cup.y_mm, cup.z_mm), cup.top_mm))
            .collect();
        let vented = self.doc.vent_floors(&floors);
        if vented > 0 {
            self.invalidate_slice();
        }
        self.status = match (vented, floors.len()) {
            (0, 1) => {
                "No way in to vent the suction cup · place a hole by clicking the shell".into()
            }
            (0, _) => {
                "No way in to vent the suction cups · place holes by clicking the shell".into()
            }
            (n, all) if n == all => format!(
                "Vented {} · slice again to check",
                plural(n, "suction cup", "suction cups")
            ),
            (n, all) => format!(
                "Vented {n} of {all} suction cups · place the rest by clicking the shell · slice again to check"
            ),
        };
    }

    fn rotate_ui(&mut self, ui: &mut egui::Ui) {
        ui.heading("Rotate");
        ui.label(keys("Ctrl-drag: snap to 15°"));
        let Selection::Object(id) = self.doc.selection else {
            ui.weak("No model selected");
            return;
        };
        let picked = self.picked_ids();
        let targets: Vec<u64> = if picked.len() > 1 { picked } else { vec![id] };
        self.edit_vec(ui, id, "rot", 0.5, "°");
        ui.horizontal_wrapped(|ui| {
            if ui
                .button("Auto orient")
                .on_hover_text(ORIENT_HINT)
                .clicked()
            {
                if targets.len() > 1 {
                    self.doc.remember_plate();
                    let mut turned = 0usize;
                    for &tid in &targets {
                        if self.doc.auto_orient(tid).is_some_and(|f| f.turned) {
                            turned += 1;
                        }
                    }
                    self.invalidate_slice();
                    self.status = format!(
                        "Oriented {} ({turned} turned)",
                        plural(targets.len(), "model", "models")
                    );
                } else {
                    self.orient_for_supports(id);
                }
            }
            if ui.button("Largest face down").clicked() {
                if targets.len() > 1 {
                    self.doc.remember_plate();
                }
                for &tid in &targets {
                    self.doc.place_on_largest_face(tid);
                }
                self.invalidate_slice();
            }
            if ui
                .button("Reset 0°")
                .on_hover_text("Reset rotation to 0° on X, Y and Z")
                .clicked()
            {
                if targets.len() > 1 {
                    self.doc.remember_plate();
                } else {
                    self.doc.push_xform_undo(id);
                }
                for &tid in &targets {
                    self.doc
                        .keep_floor(tid, |obj| obj.rotation_deg = Vec3::ZERO);
                }
                self.doc.touch_xform();
                self.invalidate_slice();
            }
        });
        ui.separator();
        ui.label("Step size");
        ui.horizontal_wrapped(|ui| {
            for (deg, label) in [(5.0f32, "5°"), (15.0, "15°"), (45.0, "45°"), (90.0, "90°")] {
                let on = (self.rotate_step_deg - deg).abs() < 0.01;
                if ui.selectable_label(on, label).clicked() {
                    self.rotate_step_deg = deg;
                }
            }
        });
        let step = self.rotate_step_deg;
        let step_label = if (step - step.round()).abs() < 0.01 {
            format!("{:.0}°", step)
        } else {
            format!("{:.1}°", step)
        };
        ui.horizontal_wrapped(|ui| {
            for (axis, name) in [(0, "X"), (1, "Y"), (2, "Z")] {
                if ui.button(format!("−{step_label} {name}")).clicked() {
                    self.turn_many(&targets, axis, -step);
                }
                if ui.button(format!("+{step_label} {name}")).clicked() {
                    self.turn_many(&targets, axis, step);
                }
            }
        });
        // Optimal arctan tilt for flat surfaces based on layer height and pixel pitch.
        let pixel_mm = self.machine.pixel_mm().max(0.001);
        let optimal_deg = (self.settings.layer_mm / pixel_mm).atan().to_degrees();
        ui.horizontal_wrapped(|ui| {
            ui.label(format!("Optimal tilt ({optimal_deg:.1}°)"))
                .on_hover_text(format!(
                    "arctan({:.3} mm layer / {:.1} µm pixel) minimizes layer stepping on flat faces",
                    self.settings.layer_mm,
                    self.machine.pixel_um
                ));
            if ui.little_button("Tilt X").clicked() {
                self.turn_many(&targets, 0, optimal_deg);
            }
            if ui.little_button("Tilt Y").clicked() {
                self.turn_many(&targets, 1, optimal_deg);
            }
        });
        ui.separator();
        ui.label("Cut on Z");
        drag_f32(ui, "Cut height", &mut self.cut_z, 0.1, 0.0, 400.0, "mm");
        if ui.button("Cut").clicked() {
            match self.doc.cut_at_z(id, self.cut_z, Some(self.plate())) {
                Ok(_) => {
                    self.invalidate_slice();
                    self.status = "Cut in two".into();
                }
                Err(err) => self.status = err.into(),
            }
        }
    }

    fn turn_many(&mut self, ids: &[u64], axis: usize, deg: f32) {
        if ids.is_empty() {
            return;
        }
        if ids.len() > 1 {
            self.doc.remember_plate();
        } else {
            self.doc.push_xform_undo(ids[0]);
        }
        for &id in ids {
            let id = self.doc.owner(id);
            self.doc.keep_floor(id, |obj| match axis {
                0 => obj.rotation_deg.x += deg,
                1 => obj.rotation_deg.y += deg,
                _ => obj.rotation_deg.z += deg,
            });
        }
        self.doc.touch_xform();
        self.invalidate_slice();
    }

    fn scale_ui(&mut self, ui: &mut egui::Ui) {
        ui.heading("Scale");
        let Selection::Object(id) = self.doc.selection else {
            ui.weak("No model selected");
            return;
        };
        let Some(obj) = self.doc.object(id) else {
            return;
        };
        let scale = obj.scale.abs();
        let own = (Vec3::from(obj.bounds_max) - Vec3::from(obj.bounds_min))
            .abs()
            .max(Vec3::splat(1e-4));
        let picked = self.picked_ids();
        let targets: Vec<u64> = if picked.len() > 1 { picked } else { vec![id] };
        if targets.len() > 1 {
            ui.weak(format!("{} models", targets.len()));
        }

        // One number for the whole model. A stretched one shows its average,
        // and a new number here takes the stretch out.
        let mut percent = 100.0 * scale.element_sum() / 3.0;
        ui.horizontal(|ui| {
            let height = ui.spacing().interact_size.y.max(30.0);
            let field = ui.scope(|ui| {
                ui.style_mut()
                    .text_styles
                    .insert(egui::TextStyle::Button, egui::FontId::proportional(18.0));
                ui.add_sized([110.0, height], percent_drag(&mut percent))
            });
            let field = field
                .inner
                .on_hover_text("Click and type a percentage, or drag sideways");
            if self.scale_field(&field, &targets) {
                let to = percent / 100.0;
                self.rescale(&targets, |_| Vec3::splat(to));
            }
            let reset = egui::Button::new("Reset").min_size(egui::vec2(0.0, height));
            if ui
                .add_enabled((scale - Vec3::ONE).abs().max_element() > 1e-5, reset)
                .on_hover_text("Back to 100%")
                .clicked()
            {
                self.remember_scale(&targets);
                self.rescale(&targets, |_| Vec3::ONE);
            }
        });

        ui.add_space(4.0);
        ui.checkbox(&mut self.uniform_scale, "Uniform")
            .on_hover_text(
                "On: X, Y and Z keep their ratio when you change any of them\nOff: each changes by itself",
            );
        // A new number scales every model picked by as much as it changed.
        let mut by = None;
        egui::Grid::new("scale-axes").num_columns(3).show(ui, |ui| {
            for (axis, name) in ["X", "Y", "Z"].into_iter().enumerate() {
                ui.label(name);
                let mut part = scale[axis] * 100.0;
                let response = ui.add(percent_drag(&mut part));
                if self.scale_field(&response, &targets) {
                    by = Some((axis, part / (scale[axis] * 100.0).max(1e-6)));
                }
                let whole = own[axis] * scale[axis];
                let mut size = whole;
                let response = ui.add(
                    decimal_drag(&mut size)
                        .update_while_editing(false)
                        .speed(0.1)
                        .range(0.001..=2000.0)
                        .custom_formatter(|v, _| short_number(v))
                        .suffix(" mm"),
                );
                if self.scale_field(&response, &targets) {
                    by = Some((axis, size / whole.max(1e-6)));
                }
                ui.end_row();
            }
        });
        if let Some((axis, k)) = by {
            let mut all = Vec3::splat(if self.uniform_scale { k } else { 1.0 });
            all[axis] = k;
            self.rescale(&targets, |s| s * all);
        }

        ui.add_space(4.0);
        if ui
            .button("Fill the plate")
            .on_hover_text("As big as fits the printer, with 2 mm to spare all round")
            .clicked()
        {
            self.remember_scale(&targets);
            let room = Vec3::new(
                self.machine.size_x,
                self.machine.size_y,
                self.machine.size_z,
            ) - Vec3::splat(4.0);
            let room = room.max(Vec3::splat(5.0));
            for &tid in &targets {
                if let Some((lo, hi)) = self.doc.object(tid).and_then(Document::world_bounds) {
                    let k = (room / (hi - lo).max(Vec3::splat(1e-3))).min_element();
                    self.rescale(&[tid], |s| s * k);
                    self.doc
                        .center_on_plate(tid, self.machine.size_x, self.machine.size_y);
                }
            }
            self.status = "Scaled to fill the plate".into();
        }
    }

    /// Whether a scale field holds a new number. Keeps one step to undo for
    /// each drag, and one for each number typed.
    fn scale_field(&mut self, response: &egui::Response, targets: &[u64]) -> bool {
        if (response.drag_started() || response.changed()) && !self.gesture {
            self.remember_scale(targets);
            self.gesture = response.dragged();
        }
        response.changed()
    }

    fn remember_scale(&mut self, targets: &[u64]) {
        match targets {
            [id] => self.doc.push_xform_undo(*id),
            _ => self.doc.remember_plate(),
        }
    }

    fn rescale(&mut self, targets: &[u64], to: impl Fn(Vec3) -> Vec3) {
        self.doc.rescale(targets, to);
        self.invalidate_slice();
    }

    fn mirror_ui(&mut self, ui: &mut egui::Ui) {
        ui.heading("Mirror");
        ui.checkbox(&mut self.keep_original, "Keep original");
        let Selection::Object(id) = self.doc.selection else {
            ui.weak("No model selected");
            return;
        };
        ui.horizontal(|ui| {
            if ui.button("Mirror X").clicked() {
                self.apply_mirror(id, 0);
            }
            if ui.button("Mirror Y").clicked() {
                self.apply_mirror(id, 1);
            }
            if ui.button("Mirror Z").clicked() {
                self.apply_mirror(id, 2);
            }
        });
    }

    fn apply_mirror(&mut self, id: u64, axis: usize) {
        if self.keep_original {
            if let Some(copy) = self.doc.duplicate_mesh_only(id) {
                self.doc.mirror(copy, axis);
            }
        } else {
            self.doc.mirror(id, axis);
        }
        self.invalidate_slice();
    }

    fn drain_ui(&mut self, ui: &mut egui::Ui) {
        self.sync_hole_panel();
        ui.heading("Hole");
        ui.weak("One near the lowest point of each cup prevents suction");
        ui.add_space(4.0);
        let along = self.doc.hole_along_view;
        ui.radio_value(
            &mut self.doc.hole_along_view,
            false,
            "Perpendicular to the model",
        );
        ui.radio_value(
            &mut self.doc.hole_along_view,
            true,
            "Perpendicular to the screen",
        );
        if self.doc.hole_along_view != along {
            self.doc.touch_xform();
        }
        ui.add_space(6.0);
        let mut edited = false;
        edited |= hole_field(
            ui,
            "Outer diameter D1 (mm)",
            &mut self.doc.drain_diameter_mm,
            0.4,
            16.0,
        );
        edited |= hole_field(
            ui,
            "Inner diameter D2 (mm)",
            &mut self.doc.drain_inner_mm,
            0.4,
            16.0,
        );
        edited |= hole_field(
            ui,
            "Extension L1 (mm)",
            &mut self.doc.drain_extend_mm,
            0.0,
            40.0,
        );
        edited |= hole_field(ui, "Depth L2 (mm)", &mut self.doc.drain_depth_mm, 0.2, 80.0);
        ui.add_space(4.0);
        ui.checkbox(&mut self.doc.hole_keep, "Keep plug").on_hover_text(
            "Keep the piece each hole cuts out as a plug beside the model · once the inside is clean, set it back in with a drop of resin and cure",
        );
        ui.add_enabled_ui(self.doc.hole_keep, |ui| {
            let by = ui.label("Plug fit (mm)").id;
            ui.add(
                decimal_drag(&mut self.doc.plug_fit_mm)
                    .update_while_editing(false)
                    .speed(0.01)
                    .range(0.0..=1.0)
                    .fixed_decimals(2),
            )
            .labelled_by(by)
            .on_hover_text("Gap all round so the plug slides back in");
        });
        if edited {
            self.write_selected_hole();
        }
        ui.add_space(6.0);
        let target = self.doc.edit_target();
        let hollow = target
            .and_then(|id| self.doc.object(id))
            .is_some_and(|obj| obj.hollow);
        let button = ui.add_enabled(hollow, egui::Button::new("Drain at the lowest point"));
        let why = if target.is_some() {
            SOLID_NO_DRAIN
        } else {
            "No model selected"
        };
        if button
            .on_hover_text(DRAIN_HINT)
            .on_disabled_hover_text(why)
            .clicked()
            && let Some(id) = target
        {
            self.drain_models(&[id]);
        }
    }

    fn sync_hole_panel(&mut self) {
        let Selection::Drain(id) = self.doc.selection else {
            self.hole_panel_for = None;
            return;
        };
        if self.hole_panel_for == Some(id) {
            return;
        }
        let Some(drain) = self.doc.drains.iter().find(|d| d.id == id).copied() else {
            self.hole_panel_for = None;
            return;
        };
        self.doc.drain_diameter_mm = drain.radius_mm * 2.0;
        self.doc.drain_inner_mm = drain.inner_radius() * 2.0;
        self.doc.drain_extend_mm = drain.extend_mm;
        self.doc.drain_depth_mm = drain.depth_mm;
        self.hole_panel_for = Some(id);
    }

    fn write_selected_hole(&mut self) {
        let Selection::Drain(id) = self.doc.selection else {
            return;
        };
        let (outer, inner, extend, depth) = self.doc.hole_dims();
        if let Some(slot) = self.doc.drains.iter_mut().find(|d| d.id == id) {
            slot.radius_mm = outer;
            slot.inner_radius_mm = inner;
            slot.extend_mm = extend;
            slot.depth_mm = depth;
        } else {
            return;
        }
        self.doc.touch();
        self.invalidate_slice();
    }

    fn size_label(&self, ui: &mut egui::Ui, id: u64) {
        if let Some(obj) = self.doc.object(id) {
            if let Some((min, max)) = crate::scene::Document::world_bounds(obj) {
                ui.label(format!(
                    "Size {:.1} × {:.1} × {:.1} mm",
                    max.x - min.x,
                    max.y - min.y,
                    max.z - min.z
                ));
            }
            let ml = crate::scene::Document::world_mesh(obj).volume_mm3() / 1000.0;
            ui.label(format!("Volume {ml:.2} ml before hollowing"));
        }
    }

    fn arrange_ui(&mut self, ui: &mut egui::Ui) {
        ui.label("Layout");
        ui.horizontal_wrapped(|ui| {
            if ui
                .button("Layout all")
                .on_hover_text("Lays out every model on the plate · models set aside stay aside")
                .clicked()
            {
                self.doc
                    .auto_layout(self.machine.size_x, self.machine.size_y);
                self.invalidate_slice();
            }
            let picked = self.picked_ids();
            if ui
                .add_enabled(!picked.is_empty(), egui::Button::new("Arrange selected"))
                .on_hover_text(ARRANGE_HINT)
                .on_disabled_hover_text("Select models first · shift-click for several")
                .clicked()
            {
                self.arrange_models(&picked);
            }
            if ui
                .add_enabled(!picked.is_empty(), egui::Button::new("Set aside"))
                .on_hover_text(ASIDE_HINT)
                .on_disabled_hover_text("Select models first · shift-click for several")
                .clicked()
            {
                self.set_models_aside(&picked);
            }
            if ui.button("Fill bed").clicked() {
                let Selection::Object(id) = self.doc.selection else {
                    self.status = "No model selected".into();
                    return;
                };
                match self
                    .doc
                    .fill_bed(id, self.machine.size_x, self.machine.size_y)
                {
                    Ok(n) => {
                        self.invalidate_slice();
                        self.status = format!(
                            "Placed {} · {} on the bed",
                            plural(n, "copy", "copies"),
                            n + 1
                        );
                    }
                    Err(err) => self.status = err.into(),
                }
            }
        });
        ui.separator();
        drag_int(ui, "Copies", &mut self.copy_count, 0.05, 1, 40, "");
        drag_f32(ui, "Gap", &mut self.copy_gap, 0.1, 0.0, 30.0, "mm");
        if ui.button("Make copies").clicked() {
            let Selection::Object(id) = self.doc.selection else {
                self.status = "No model selected".into();
                return;
            };
            match self.doc.duplicate_copies(
                id,
                self.copy_count,
                self.copy_gap,
                self.machine.size_x,
                self.machine.size_y,
            ) {
                Ok(n) => {
                    self.invalidate_slice();
                    self.status = format!("Added {}", plural(n, "copy", "copies"));
                }
                Err(err) => self.status = err.into(),
            }
        }
    }

    /// Puts models `ids` where there is room on the plate around the others,
    /// setting aside any with no room, and says what happened.
    fn arrange_models(&mut self, ids: &[u64]) {
        if ids.is_empty() {
            self.status = "No model selected".into();
            return;
        }
        let (x, y) = (self.machine.size_x, self.machine.size_y);
        let models = |n| plural(n, "model", "models");
        self.status = match self.doc.arrange(ids, x, y) {
            (on, 0) => format!("Arranged {} on the plate", models(on)),
            (0, off) => format!("No room on the plate · {} set aside beside it", models(off)),
            (on, off) => format!(
                "Arranged {} · no room for {}, set aside beside the plate",
                models(on),
                models(off)
            ),
        };
        self.invalidate_slice();
    }

    /// Keeps the selected models with their supports and holes to paste on
    /// any plate, and takes them off this one when `cut`.
    fn copy_models(&mut self, ctx: &egui::Context, cut: bool) {
        let ids = self.picked_ids();
        let carried = if cut {
            self.picked.clear();
            self.invalidate_slice();
            self.doc.lift(&ids, None)
        } else {
            self.doc.carry(&ids)
        };
        if carried.is_empty() {
            return;
        }
        let n = carried.models();
        // A paste only reaches the window while the system clipboard holds
        // text, so it holds a note of what was copied.
        ctx.copy_text(format!("Amber: {}", plural(n, "model", "models")));
        self.status = format!(
            "{} {} · Ctrl+V pastes on any plate",
            if cut { "Cut" } else { "Copied" },
            plural(n, "model", "models")
        );
        self.clipboard = Some(carried);
    }

    /// Moves models `ids` to the strip beside the plate, where they wait
    /// unprinted.
    fn set_models_aside(&mut self, ids: &[u64]) {
        let (x, y) = (self.machine.size_x, self.machine.size_y);
        let n = self.doc.set_aside(ids, x, y);
        self.status = format!(
            "Set {} aside beside the plate · not printed",
            plural(n, "model", "models")
        );
        self.invalidate_slice();
    }

    fn hollow_ui(&mut self, ui: &mut egui::Ui) {
        ui.heading("Hollow");
        let warn = ui.visuals().warn_fg_color;
        egui::Frame::group(ui.style())
            .stroke(egui::Stroke::new(1.0, warn))
            .show(ui, |ui| {
                ui.colored_label(
                    warn,
                    egui::RichText::new(format!(
                        "{}  Hollowing and infill not recommended",
                        egui_phosphor::regular::WARNING
                    ))
                    .strong(),
                );
                ui.label(HOLLOW_RISK);
            });
        ui.add_space(4.0);
        let Some(id) = self.doc.edit_target() else {
            ui.weak("No model selected");
            return;
        };
        let Some(obj) = self.doc.object_mut(id) else {
            return;
        };
        let before = obj.clone();
        let mut changed = false;
        changed |= ui.checkbox(&mut obj.hollow, "Hollow").changed();
        ui.add_enabled_ui(obj.hollow, |ui| {
            changed |= drag_f32(ui, "Wall", &mut obj.wall_mm, 0.05, 0.4, 8.0, "mm");
            changed |= drag_f32(
                ui,
                "Bottom cap",
                &mut obj.bottom_cap_mm,
                0.05,
                0.0,
                20.0,
                "mm",
            );
            changed |= drag_f32(ui, "Top cap", &mut obj.top_cap_mm, 0.05, 0.0, 20.0, "mm");
            ui.small("0 leaves a flat bottom or top open");
            ui.horizontal(|ui| {
                ui.label("Inside");
                for pattern in crate::scene::InfillPattern::ALL {
                    changed |= ui
                        .selectable_value(&mut obj.infill, pattern, pattern.label())
                        .on_hover_text(match pattern {
                            crate::scene::InfillPattern::None => "Empty inside",
                            crate::scene::InfillPattern::Pillars => {
                                "Upright columns under the top cap"
                            }
                            crate::scene::InfillPattern::Lattice => {
                                "Columns tied by level rods · stiffer for big flat walls"
                            }
                        })
                        .changed();
                }
            });
            if obj.infill != crate::scene::InfillPattern::None {
                changed |= drag_f32(
                    ui,
                    "Rod spacing",
                    &mut obj.infill_spacing_mm,
                    0.1,
                    3.0,
                    30.0,
                    "mm",
                );
                changed |= drag_f32(
                    ui,
                    "Rod width",
                    &mut obj.infill_thickness_mm,
                    0.05,
                    0.4,
                    4.0,
                    "mm",
                );
                ui.small("Rods keep the hollow one open space that drains");
            }
        });
        if changed {
            // A drag is one step back, however far it went.
            let held = ui.input(|i| i.pointer.any_down());
            if !self.hollowing {
                self.doc.remember_model(before);
            }
            self.hollowing = held;
            // A thicker wall or cap must not leave a hole short of the hollow.
            self.doc.deepen_drains(id);
            self.doc.touch_xform();
            self.invalidate_slice();
        }
        if !ui.input(|i| i.pointer.any_down()) {
            self.hollowing = false;
        }
        ui.add_space(4.0);
        let hollow = self.doc.object(id).is_some_and(|obj| obj.hollow);
        if ui
            .add_enabled(hollow, egui::Button::new("Drain at the lowest point"))
            .on_hover_text(DRAIN_HINT)
            .on_disabled_hover_text(SOLID_NO_DRAIN)
            .clicked()
        {
            self.drain_models(&[id]);
        }
    }

    fn auto_prepare_selected(&mut self, fallback_id: u64) {
        let picked = self.picked_ids();
        let targets: Vec<u64> = if picked.len() > 1 {
            picked
        } else {
            vec![fallback_id]
        };
        let count = targets.len();
        self.doc.selection = Selection::Object(fallback_id);
        let prepare = crate::scene::Prepare {
            repair: true,
            orient: true,
            raft: true,
        };
        self.start_support_job("Preparing", targets, false, prepare, move |app, _, mended, turned| {
            app.status = format!(
                "Auto-Prepared {count} model(s) ({mended} repaired, {turned} oriented, supported with raft)"
            );
        });
    }

    fn write_support(&mut self, id: u64, profile: crate::scene::ModelSupport) {
        let picked = self.picked_ids();
        let targets: Vec<u64> = if picked.len() > 1 && picked.contains(&id) {
            picked
        } else {
            vec![id]
        };
        for &tid in &targets {
            if let Some(obj) = self.doc.object_mut(tid) {
                let keep_edge_fin = obj.support.edge_fin;
                obj.support = profile;
                if tid != id {
                    obj.support.edge_fin = keep_edge_fin;
                }
            }
        }
        self.doc.sync_defaults_from(id);
        self.doc.touch();
    }

    /// Tip counts and open spots for one model, kept until the plate changes.
    fn support_numbers(&mut self, id: u64) -> (crate::scene::SupportStats, usize) {
        let fresh = self
            .support_cache
            .as_ref()
            .is_some_and(|c| c.id == id && c.structure == self.doc.structure);
        // A drag changes the plate every frame. Keep the last numbers until
        // it ends, and while the forest they count is routed.
        if !fresh
            && (!self.gesture || self.support_cache.as_ref().is_none_or(|c| c.id != id))
            && self.doc.routes_ready(id)
        {
            let stats = self.doc.support_stats(id);
            let spots = self.doc.unsupported_spots(id);
            let spots = spots.iter().map(|s| (s.pos, s.normal)).collect();
            self.support_cache = Some(SupportCache {
                structure: self.doc.structure,
                id,
                stats,
                spots,
            });
        }
        self.support_cache
            .as_ref()
            .map(|c| (c.stats, c.spots.len()))
            .unwrap_or_default()
    }

    /// The Paint tool's panel: support paint or texture, the brush, and the
    /// selected model's texture.
    fn paint_ui(&mut self, ui: &mut egui::Ui) {
        use egui_phosphor::regular as icon;
        ui.heading(format!("{}  Paint supports", icon::PAINT_BRUSH));
        ui.label(egui::RichText::new("Textures: Design → Texture").weak());
        ui.separator();
        self.brush_ui(ui);
        ui.separator();
        let Some(id) = self.doc.edit_target().map(|id| self.doc.owner(id)) else {
            ui.weak("No model selected");
            return;
        };
        self.paint_supports_ui(ui, id);
    }

    /// The paint buttons, brush or smart fill, and their size, for both
    /// support paint and texture paint.
    fn brush_ui(&mut self, ui: &mut egui::Ui) {
        use egui_phosphor::regular as icon;
        let actions: &[(PaintAction, &str, [u8; 3], &str)] = match self.paint_kind() {
            PaintKind::Supports => &[
                (
                    PaintAction::Enforce,
                    "Needs support",
                    [56, 133, 245],
                    "Blue · always gets tips when generating",
                ),
                (
                    PaintAction::Block,
                    "No support",
                    [240, 77, 61],
                    "Red · no automatic tips, for faces that must stay smooth",
                ),
                (
                    PaintAction::Erase,
                    "Erase",
                    [150, 150, 150],
                    "Remove support paint",
                ),
            ],
            PaintKind::Texture => &[
                (
                    PaintAction::Texture,
                    "Texture",
                    [77, 204, 163],
                    "Green · texture pressed in here",
                ),
                (
                    PaintAction::Erase,
                    "Erase",
                    [150, 150, 150],
                    "Remove texture paint",
                ),
            ],
        };
        ui.horizontal_wrapped(|ui| {
            for &(action, label, [r, g, b], tip) in actions {
                let on = self.paint_action == action;
                // Room on the left for a swatch of the paint's colour.
                let response = ui
                    .selectable_label(on, format!("      {label}"))
                    .on_hover_text(tip);
                let swatch = egui::Rect::from_center_size(
                    response.rect.left_center() + egui::vec2(12.0, 0.0),
                    egui::vec2(10.0, 10.0),
                );
                ui.painter()
                    .rect_filled(swatch, 2.0, egui::Color32::from_rgb(r, g, b));
                if response.clicked() {
                    self.paint_action = action;
                }
            }
        });
        ui.horizontal(|ui| {
            if ui
                .selectable_label(!self.paint_fill, format!("{}  Brush", icon::PAINT_BRUSH))
                .on_hover_text("Round brush")
                .clicked()
            {
                self.paint_fill = false;
            }
            if ui
                .selectable_label(
                    self.paint_fill,
                    format!("{}  Smart fill", icon::PAINT_BUCKET),
                )
                .on_hover_text("Fill the clicked face up to sharp edges")
                .clicked()
            {
                self.paint_fill = true;
            }
        });
        if self.paint_fill {
            ui.add(
                decimal_slider(&mut self.paint_angle, 1.0..=60.0)
                    .update_while_editing(false)
                    .text("edge angle")
                    .suffix("°")
                    .max_decimals(0),
            )
            .on_hover_text("Low: one flat face · high: also gentle curves");
        } else {
            let mut size = self.paint_radius * 2.0;
            if ui
                .add(
                    decimal_slider(&mut size, 0.4..=40.0)
                        .update_while_editing(false)
                        .logarithmic(true)
                        .text("brush size")
                        .suffix(" mm")
                        .max_decimals(1),
                )
                .on_hover_text("Brush diameter · [ and ] to resize")
                .changed()
            {
                self.paint_radius = (size * 0.5).clamp(0.2, 20.0);
            }
        }
        ui.label(
            egui::RichText::new("Drag: paint · Shift-drag: erase · drag off the model: orbit")
                .weak(),
        );
    }

    fn paint_supports_ui(&mut self, ui: &mut egui::Ui, id: u64) {
        use egui_phosphor::regular as icon;
        let (enforced, blocked) = self
            .doc
            .object(id)
            .map(|obj| {
                (
                    obj.painted(paint::ENFORCE).is_some(),
                    obj.painted(paint::BLOCK).is_some(),
                )
            })
            .unwrap_or((false, false));
        ui.label(match (enforced, blocked) {
            (false, false) => "No paint on this model",
            (true, false) => "Blue: tips",
            (false, true) => "Red: no tips",
            (true, true) => "Blue: tips · red: no tips",
        });
        ui.label(
            egui::RichText::new("Blue works on faces that look down · manual tips go anywhere")
                .weak(),
        );
        ui.horizontal_wrapped(|ui| {
            if ui
                .button(format!("{}  Generate supports", icon::TREE_STRUCTURE))
                .on_hover_text("Regenerate this model's tips from the paint · manual tips stay")
                .clicked()
            {
                self.generate_supports();
            }
            if ui
                .add_enabled(
                    enforced || blocked,
                    egui::Button::new("Clear support paint"),
                )
                .clicked()
                && self.doc.clear_paint(id, paint::SUPPORTS)
            {
                self.status = "Support paint cleared".into();
            }
        });
    }

    /// Support paint with the Paint tool, texture with the Texture tool.
    fn paint_kind(&self) -> PaintKind {
        if self.tool == Tool::Texture {
            PaintKind::Texture
        } else {
            PaintKind::Supports
        }
    }

    /// Keeps the paint button on one that belongs to the tool.
    fn fit_paint_action(&mut self) {
        self.paint_action = match (self.paint_kind(), self.paint_action) {
            (_, PaintAction::Erase) => PaintAction::Erase,
            (PaintKind::Supports, PaintAction::Texture) => PaintAction::Enforce,
            (PaintKind::Texture, _) => PaintAction::Texture,
            (PaintKind::Supports, action) => action,
        };
    }

    /// The paint bits a stroke sets, and what it sets them to.
    fn paint_bits(&self, erase: bool) -> (u8, u8) {
        let mask = match self.paint_kind() {
            PaintKind::Supports => paint::SUPPORTS,
            PaintKind::Texture => paint::TEXTURE,
        };
        if erase {
            return (mask, 0);
        }
        let value = match self.paint_action {
            PaintAction::Enforce => paint::ENFORCE,
            PaintAction::Block => paint::BLOCK,
            PaintAction::Texture => paint::TEXTURE,
            PaintAction::Erase => 0,
        };
        (mask, value & mask)
    }

    /// The model surface under a ray, if paint may go there.
    fn paint_target(&mut self, origin: Vec3, dir: Vec3) -> Option<(u64, Vec3, u32)> {
        let (id, point, _, face) =
            self.doc
                .raycast_face(origin, dir, &self.hidden_models, self.view_clip())?;
        if self.doc.object(id).is_some_and(|obj| obj.label.is_some()) {
            self.status = "Text and drawings take no paint".into();
            return None;
        }
        Some((id, point, face))
    }

    /// One dab, or one fill, where the stroke is now.
    fn paint_here(&mut self, id: u64, point: Vec3, face: u32, erase: bool) -> bool {
        let (mask, value) = self.paint_bits(erase);
        let changed = if self.paint_fill {
            if self.paint_filled.contains(&face) {
                return false;
            }
            let patch = self.doc.fill_patch(id, face, self.paint_angle);
            self.paint_filled.extend(patch.iter().copied());
            self.doc.paint_faces(id, &patch, mask, value)
        } else {
            if let Some(last) = self.paint_last
                && last.distance(point) < self.paint_radius * 0.3
            {
                return false;
            }
            self.paint_last = Some(point);
            self.doc
                .paint_dab(id, point, self.paint_radius, mask, value)
        };
        if changed {
            self.invalidate_slice();
        }
        changed
    }

    /// Paint tool input: a drag that starts on a model paints it, a drag
    /// that starts off the models turns the view, a click paints one dab.
    fn paint_input(&mut self, response: &egui::Response) {
        let erase =
            response.ctx.input(|i| i.modifiers.shift) || self.paint_action == PaintAction::Erase;
        if response.drag_started_by(egui::PointerButton::Primary)
            && self.paint_stroke.is_none()
            && !self.support_orbit
        {
            let press = response.ctx.input(|i| i.pointer.press_origin());
            let ray = self
                .press_ray(response)
                .or_else(|| self.pointer_ray(response));
            match ray.and_then(|(o, d)| self.paint_target(o, d)) {
                Some((id, point, face)) => {
                    self.doc.begin_paint(id);
                    self.adopt_texture(id);
                    self.paint_stroke = Some(id);
                    self.paint_last = None;
                    self.paint_filled.clear();
                    self.paint_pointer = press;
                    if self.doc.selection != Selection::Object(id) {
                        self.doc.selection = Selection::Object(id);
                        self.picked.clear();
                        self.touch_view();
                    }
                    self.paint_here(id, point, face, erase);
                }
                None => self.support_orbit = true,
            }
        }
        if response.dragged_by(egui::PointerButton::Primary) {
            if self.support_orbit {
                self.orbit(response.drag_delta());
            } else if let Some(id) = self.paint_stroke
                && let Some(now) = response.interact_pointer_pos()
            {
                // Fill the gap a fast stroke leaves between two frames.
                let from = self.paint_pointer.unwrap_or(now);
                let steps = ((now - from).length() / 3.0).ceil().clamp(1.0, 48.0) as usize;
                for k in 1..=steps {
                    let at = from + (now - from) * (k as f32 / steps as f32);
                    let (o, d) = self.screen_ray(response.rect, at);
                    if let Some((hit, point, face)) = self.paint_target(o, d)
                        && hit == id
                    {
                        self.paint_here(id, point, face, erase);
                    }
                }
                self.paint_pointer = Some(now);
            }
        }
        if response.clicked_by(egui::PointerButton::Primary) {
            self.part_menu = None;
            match self
                .pointer_ray(response)
                .and_then(|(o, d)| self.paint_target(o, d))
            {
                Some((id, point, face)) => {
                    self.doc.begin_paint(id);
                    self.adopt_texture(id);
                    self.paint_last = None;
                    self.paint_filled.clear();
                    if self.doc.selection != Selection::Object(id) {
                        self.doc.selection = Selection::Object(id);
                        self.picked.clear();
                        self.touch_view();
                    }
                    self.paint_here(id, point, face, erase);
                    self.doc.end_paint();
                }
                None => {
                    self.doc.selection = Selection::None;
                    self.picked.clear();
                    self.touch_view();
                }
            }
        }
    }

    /// The camera ray through a point on the screen.
    fn screen_ray(&self, rect: egui::Rect, at: egui::Pos2) -> (Vec3, Vec3) {
        let rel_x = (at.x - rect.left()) / rect.width().max(1.0);
        let rel_y = (at.y - rect.top()) / rect.height().max(1.0);
        let aspect = (rect.width() / rect.height().max(1.0)).clamp(0.2, 5.0);
        self.camera.ray(rel_x, rel_y, aspect)
    }

    /// Where a plate point lands on the screen.
    fn to_screen(&self, rect: egui::Rect, p: Vec3) -> Option<egui::Pos2> {
        let aspect = (rect.width() / rect.height().max(1.0)).clamp(0.2, 5.0);
        let clip = self.camera.view_proj(aspect) * p.extend(1.0);
        if clip.w <= 1e-6 {
            return None;
        }
        let ndc = clip.truncate() / clip.w;
        Some(egui::pos2(
            rect.left() + (ndc.x * 0.5 + 0.5) * rect.width(),
            rect.top() + (0.5 - ndc.y * 0.5) * rect.height(),
        ))
    }

    /// The brush outline under the pointer, on the model.
    fn paint_cursor(&self, ui: &egui::Ui, response: &egui::Response) {
        let Some(at) = response.hover_pos() else {
            return;
        };
        let (o, d) = self.screen_ray(response.rect, at);
        let Some((_, point, normal)) = self.visible_hit(o, d) else {
            return;
        };
        let erase = ui.input(|i| i.modifiers.shift) || self.paint_action == PaintAction::Erase;
        let color = if erase {
            egui::Color32::from_gray(220)
        } else {
            match self.paint_action {
                PaintAction::Enforce => egui::Color32::from_rgb(90, 160, 255),
                PaintAction::Block => egui::Color32::from_rgb(255, 110, 90),
                _ => egui::Color32::from_rgb(110, 225, 180),
            }
        };
        let painter = ui.painter_at(response.rect);
        let Some(centre) = self.to_screen(response.rect, point) else {
            return;
        };
        if self.paint_fill {
            painter.circle_stroke(centre, 6.0, egui::Stroke::new(2.0, color));
            painter.circle_filled(centre, 2.0, color);
            return;
        }
        // The rim of the brush, in the plane of the surface.
        let n = normal.normalize_or(Vec3::Z);
        let u = n.any_orthonormal_vector();
        let v = n.cross(u);
        let mut rim = Vec::with_capacity(49);
        for k in 0..=48 {
            let a = k as f32 / 48.0 * std::f32::consts::TAU;
            let p = point + (u * a.cos() + v * a.sin()) * self.paint_radius + n * 0.02;
            if let Some(s) = self.to_screen(response.rect, p) {
                rim.push(s);
            }
        }
        painter.add(egui::Shape::line(rim, egui::Stroke::new(1.6, color)));
        painter.circle_filled(centre, 1.6, color);
    }

    /// Generate supports for the selected model with its own settings.
    /// Automatic supports for `targets`, worked out away from the window so
    /// it keeps answering on a huge model. `then` says what was made: tips,
    /// models mended and models turned.
    fn start_support_job(
        &mut self,
        what: &str,
        targets: Vec<u64>,
        keep_auto: bool,
        prepare: crate::scene::Prepare,
        then: impl FnOnce(&mut AmberApp, usize, usize, usize) + Send + 'static,
    ) {
        let job = self.doc.support_job(&targets, keep_auto, prepare);
        self.start_shape_job(what, move |_| {
            let made = job.run();
            Ok(Box::new(move |app: &mut AmberApp| {
                let (added, mended, turned) = (made.added, made.mended, made.turned);
                if app.doc.take_supports(made) {
                    app.invalidate_slice();
                    then(app, added, mended, turned);
                } else {
                    app.status = "Plate changed meanwhile · not applied".into();
                }
            }) as modeling::Finish)
        });
    }

    /// Places a model's automatic tips again for its new support preset.
    /// Tips placed or moved by hand stay.
    fn respace_supports(&mut self, id: u64, preset: &'static str) {
        self.start_support_job(
            "Placing supports",
            vec![id],
            false,
            crate::scene::Prepare::default(),
            move |app, _, _, _| app.status = format!("{preset} supports"),
        );
    }

    /// Generate supports for the selected model with its own settings.
    fn generate_supports(&mut self) {
        let targets = self.selected_targets();
        if targets.is_empty() {
            self.status = "No model selected".into();
            return;
        }
        for &tid in &targets {
            self.doc.sync_defaults_from(tid);
        }
        let many = targets.len();
        let id = targets[0];
        self.start_support_job(
            "Placing supports",
            targets,
            false,
            crate::scene::Prepare::default(),
            move |app, added, _, _| {
                if added == 0 {
                    app.status = "No supports needed".into();
                    return;
                }
                if many > 1 {
                    app.status =
                        format!("Generated supports on {}", plural(many, "model", "models"));
                    return;
                }
                let (stats, gaps) = app.support_numbers(id);
                app.status = if stats.failed > 0 {
                    format!(
                        "Placed {} · {} with no way down (red) · N to visit",
                        plural(stats.tips, "tip", "tips"),
                        stats.failed
                    )
                } else if gaps > 0 {
                    format!(
                        "Placed {} · {} unsupported",
                        plural(stats.tips, "tip", "tips"),
                        plural(gaps, "spot", "spots")
                    )
                } else if app
                    .doc
                    .object(id)
                    .is_some_and(|obj| obj.painted(paint::BLOCK).is_some())
                {
                    format!(
                        "Placed {} · none on red paint",
                        plural(stats.tips, "tip", "tips")
                    )
                } else {
                    format!(
                        "Placed {} · all overhangs supported",
                        plural(stats.tips, "tip", "tips")
                    )
                };
            },
        );
    }

    fn fill_gaps(&mut self) {
        let targets = self.selected_targets();
        if targets.is_empty() {
            self.status = "No model selected".into();
            return;
        }
        let before: usize = self.doc.supports.len();
        self.start_support_job(
            "Adding missing tips",
            targets,
            true,
            crate::scene::Prepare::default(),
            move |app, _, _, _| {
                let total = app.doc.supports.len().saturating_sub(before);
                app.status = if total > 0 {
                    format!("Added {}", plural(total, "tip", "tips"))
                } else {
                    "No gaps".into()
                };
            },
        );
    }

    fn support_ui(&mut self, ui: &mut egui::Ui) {
        ui.heading("Supports");
        let Some(id) = self.doc.edit_target() else {
            ui.weak("No model selected · settings are per model");
            let plate_has_supports = !self.doc.supports.is_empty()
                || self.doc.objects.iter().any(|o| o.support.edge_fin.enabled);
            if plate_has_supports && ui.button("Remove all supports on plate").clicked() {
                self.clear_all_plate_supports();
            }
            self.support_view_ui(ui);
            return;
        };
        let Some((mut profile, kind, name)) = self
            .doc
            .object(id)
            .map(|obj| (obj.support, obj.kind, obj.name.clone()))
        else {
            return;
        };
        ui.label(egui::RichText::new(name).strong());
        if kind == VolumeKind::Negative {
            ui.weak("Cut-out · takes no supports");
            return;
        }
        let accent = egui::Color32::from_rgb(224, 122, 47);
        let warn = egui::Color32::from_rgb(232, 120, 80);
        let good = egui::Color32::from_rgb(120, 190, 120);

        // Preset chips.
        let current = profile.preset.min(PRESETS.len() - 1);
        let mut chosen = None;
        ui.horizontal_wrapped(|ui| {
            for (i, preset) in PRESETS.iter().enumerate() {
                if ui
                    .selectable_label(i == current, preset.name)
                    .on_hover_text(preset.blurb)
                    .clicked()
                {
                    chosen = Some(i);
                }
            }
        });
        let custom = profile.style.sanitized() != PRESETS[current].style.sanitized();
        if custom {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    egui::RichText::new(format!("{} · modified", PRESETS[current].name)).weak(),
                );
                if ui.little_button("Reset").clicked() {
                    chosen = Some(current);
                }
            });
        } else {
            ui.label(egui::RichText::new(PRESETS[current].blurb).weak());
        }
        if let Some(i) = chosen {
            profile.preset = i;
            profile.style = PRESETS[i].style;
            self.write_support(id, profile);
            let has_auto = self
                .doc
                .supports
                .iter()
                .any(|s| s.object_id == id && !s.manual);
            self.status = format!("{} supports", PRESETS[i].name);
            if has_auto {
                // Respace the automatic tips. Tips placed or moved by hand stay.
                self.respace_supports(id, PRESETS[i].name);
            }
            self.invalidate_slice();
        }

        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            let generate = egui::Button::new(
                egui::RichText::new("Generate supports")
                    .strong()
                    .color(egui::Color32::BLACK),
            )
            .fill(accent);
            if ui
                .add(generate)
                .on_hover_text("Tips on every island, downward edge and overhang, grown into trees · manual tips stay")
                .clicked()
            {
                self.generate_supports();
            }
            if ui
                .button("Auto-Prepare")
                .on_hover_text("One-click prepare: repair non-manifold mesh, auto-orient, add auto-supports, and enable skate raft")
                .clicked()
            {
                self.auto_prepare_selected(id);
            }
            if ui
                .button("Add missing tips")
                .on_hover_text("Add tips only where still needed")
                .clicked()
            {
                self.fill_gaps();
            }
            if ui
                .button("Edge supports")
                .on_hover_text(if self.edge_fin_mode {
                    "Stand a continuous thin fin under every sharp downward edge (customize features below)\nFor dice and other polyhedral shapes · to place one fin, use Edit by hand › Fin"
                } else {
                    "Place dense fine tips along every sharp downward edge to prevent warping"
                })
                .clicked()
            {
                let picked = self.picked_ids();
                let targets: Vec<u64> = if picked.len() > 1 { picked } else { vec![id] };
                if self.edge_fin_mode {
                    let mut on = Vec::new();
                    for &tid in &targets {
                        if let Some(obj) = self.doc.object(tid) {
                            let mut fin = obj.support.edge_fin;
                            fin.enabled = true;
                            fin.min_angle_deg = self.edge_angle_deg;
                            if self.doc.set_edge_fin(tid, fin) {
                                on.push(tid);
                            }
                        }
                    }
                    self.invalidate_slice();
                    self.status = self.edge_fins_note(&on);
                } else {
                    let mut added = 0usize;
                    for &tid in &targets {
                        self.doc.selection = Selection::Object(tid);
                        added += self.doc.add_edge_supports(
                            self.edge_spacing_mm,
                            self.edge_angle_deg,
                            TipSize::Fine,
                        );
                    }
                    self.doc.selection = Selection::Object(id);
                    if added > 0 {
                        self.invalidate_slice();
                        self.status = format!(
                            "Added {} edge {} ({:.1} mm spacing)",
                            added,
                            if added == 1 { "tip" } else { "tips" },
                            self.edge_spacing_mm
                        );
                    } else {
                        self.status = "No new sharp downward edges found to support".into();
                    }
                }
            }
            ui.menu_button("Remove", |ui| {
                if ui.button("Automatic tips").on_hover_text("Removes auto tips on selected model(s), keeping manual tips").clicked() {
                    self.clear_selected_supports(true);
                    ui.close();
                }
                if ui.button("All supports (selected)").on_hover_text("Removes every tip and continuous edge fin on selected model(s)").clicked() {
                    self.clear_selected_supports(false);
                    ui.close();
                }
                ui.separator();
                if ui.button("All supports (entire plate)").on_hover_text("Removes every tip and continuous edge fin on every model").clicked() {
                    self.clear_all_plate_supports();
                    ui.close();
                }
            });
        });
        ui.weak("Edge supports are for dice and other polyhedral shapes · for one edge of a wing or a blade, use Fin below");
        let mut lift = profile.lift_mm;
        let mut platform_only = profile.platform_only;
        let mut placement = false;
        placement |= drag_f32(ui, "Lift above the bed", &mut lift, 0.05, 0.0, 40.0, "mm");
        placement |= ui
            .checkbox(&mut platform_only, "Build plate only (no supports on model)")
            .on_hover_text("Trunks that can't reach the bed are left off, not stood on the model · their tips show red")
            .changed();
        if placement {
            profile.lift_mm = lift;
            profile.platform_only = platform_only;
            self.write_support(id, profile);
            self.invalidate_slice();
        }
        egui::CollapsingHeader::new("Continuous edge supports")
            .default_open(profile.edge_fin.enabled)
            .show(ui, |ui| {
                if self.suits_edge_fins(id) {
                    ui.weak("Holds every sharp lower edge of dice and other polyhedral shapes");
                } else {
                    ui.colored_label(
                        warn,
                        "Made for dice and other polyhedral shapes. On a detailed model like this one they rarely fit and take long to work out.",
                    );
                    if ui
                        .button("Draw a fin by hand")
                        .on_hover_text("A fin just where you want it, such as under a wing")
                        .clicked()
                    {
                        self.pick_fin_tool();
                    }
                }
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.edge_fin_mode, true, "Thin fin");
                    ui.selectable_value(&mut self.edge_fin_mode, false, "Dense tips");
                });
                if self.edge_fin_mode {
                    let mut fin = profile.edge_fin;
                    let mut changed = false;
                    changed |= ui
                        .checkbox(&mut fin.enabled, "Enable continuous thin fin")
                        .on_hover_text("Live thin-blade support along sharp convex downward edges")
                        .changed();
                    if self.doc.has_edge_fins(id) == Some(false) {
                        ui.colored_label(
                            warn,
                            "No lower edge here is this sharp, so there are no fins · lower the angle",
                        );
                    }
                    changed |= drag_f32(
                        ui,
                        "Sharpness angle",
                        &mut fin.min_angle_deg,
                        1.0,
                        15.0,
                        120.0,
                        "°",
                    );
                    changed |= Self::fin_shape_ui(ui, &mut fin);
                    if changed {
                        self.edge_angle_deg = fin.min_angle_deg;
                        let picked = self.picked_ids();
                        let targets: Vec<u64> = if picked.len() > 1 { picked } else { vec![id] };
                        for &tid in &targets {
                            self.doc.set_edge_fin(tid, fin);
                        }
                        self.invalidate_slice();
                    }
                } else {
                    let _ = drag_f32(
                        ui,
                        "Edge spacing",
                        &mut self.edge_spacing_mm,
                        0.05,
                        0.35,
                        3.0,
                        "mm",
                    );
                    let _ = drag_f32(
                        ui,
                        "Sharpness angle",
                        &mut self.edge_angle_deg,
                        1.0,
                        15.0,
                        120.0,
                        "°",
                    );
                    ui.weak("Places a dense row of fine tips along sharp convex downward edges");
                }
            });

        // What the supports look like now.
        let (stats, gaps) = self.support_numbers(id);
        ui.add_space(2.0);
        if stats.tips == 0 && stats.fins == 0 {
            ui.label("No tips");
        } else {
            let mut line = stats.words();
            if stats.manual > 0 {
                line += &format!(" · {} by hand", stats.manual);
            }
            if stats.on_model > 0 {
                line += &format!(" · {} on the model", stats.on_model);
            }
            ui.label(line);
        }
        if stats.failed > 0 {
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(
                    warn,
                    format!(
                        "{} {} no way down",
                        stats.failed,
                        if stats.failed == 1 {
                            "tip has"
                        } else {
                            "tips have"
                        }
                    ),
                );
                if ui
                    .little_button("Focus next failed")
                    .on_hover_text("Zoom camera to the next unreachable red tip (N)")
                    .clicked()
                {
                    self.focus_next_failed(id);
                }
                if ui
                    .little_button("Delete failed tips")
                    .on_hover_text(
                        "Remove only the red tips that could not reach the build plate or model",
                    )
                    .clicked()
                {
                    let n = self.doc.remove_failed_supports(id);
                    if n > 0 {
                        self.invalidate_slice();
                        self.status = format!("Removed {} unreachable", plural(n, "tip", "tips"));
                    }
                }
                if profile.platform_only
                    && ui
                        .little_button("Allow on-model supports")
                        .on_hover_text("Let trapped overhangs land supports on the model below")
                        .clicked()
                {
                    profile.platform_only = false;
                    self.write_support(id, profile);
                    self.invalidate_slice();
                    self.status = "Enabled on-model supports".into();
                }
            });
            ui.label(
                egui::RichText::new(
                    "Red tips could not find a clear path to the build plate or model.",
                )
                .weak(),
            );
        }
        if gaps > 0 {
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(
                    warn,
                    format!(
                        "{gaps} unsupported {}",
                        if gaps == 1 { "spot" } else { "spots" }
                    ),
                );
                if ui
                    .little_button("Add missing tips")
                    .on_hover_text(
                        "Keep existing supports and add tips where overhangs are still unsupported",
                    )
                    .clicked()
                {
                    self.fill_gaps();
                }
            });
        } else if stats.tips + stats.fins > 0 && stats.failed == 0 {
            ui.colored_label(good, "All islands and overhangs supported");
        }

        ui.separator();
        ui.strong("Edit by hand");
        ui.horizontal_wrapped(|ui| {
            let single = !self.erase_supports && self.support_draw == SupportDraw::Single;
            if ui
                .selectable_label(single && self.aim.on, "Crosshair")
                .on_hover_text(
                    "Move the model under a crosshair and use the buttons below the view · made for touch screens",
                )
                .clicked()
            {
                self.aim.on = true;
                self.erase_supports = false;
                self.support_draw = SupportDraw::Single;
                self.support_anchor = None;
            }
            for (draw, name, hint) in [
                (
                    SupportDraw::Single,
                    "Place and slide",
                    "Click: place a tip · drag a tip: slide it",
                ),
                (
                    SupportDraw::Line,
                    "Line",
                    "Tips along a line, for edges, rims and ridges · click the start, then the end",
                ),
                (
                    SupportDraw::Area,
                    "Area",
                    "Tips on every underside in a box · click two corners",
                ),
                (
                    SupportDraw::Fin,
                    "Fin",
                    "A thin wall under one edge, such as a wing's · click along the edge",
                ),
            ] {
                let lit = !self.erase_supports
                    && self.support_draw == draw
                    && !(draw == SupportDraw::Single && self.aim.on);
                if ui.selectable_label(lit, name).on_hover_text(hint).clicked() {
                    if draw == SupportDraw::Single {
                        self.aim.on = false;
                    }
                    self.erase_supports = false;
                    self.support_draw = draw;
                    self.support_anchor = None;
                    self.finish_fin();
                }
            }
            if ui
                .selectable_label(self.erase_supports, "Eraser")
                .on_hover_text("E")
                .clicked()
            {
                self.erase_supports = true;
                self.support_anchor = None;
                self.finish_fin();
            }
        });
        if self.drawing_fins() {
            self.fin_tool_ui(ui, id);
        } else if !self.erase_supports && self.support_draw != SupportDraw::Single {
            let _ = drag_f32(
                ui,
                "Spacing",
                &mut self.support_spacing_mm,
                0.05,
                0.35,
                15.0,
                "mm",
            );
            if self.support_draw == SupportDraw::Line {
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .little_button("Continuous (0.6 mm, Fine)")
                        .on_hover_text("Dense line of fine tips for sharp edges")
                        .clicked()
                    {
                        self.support_spacing_mm = 0.6;
                        self.pick_tip_size(TipSize::Fine);
                    }
                });
            }
            ui.label(if touch::on() {
                if self.support_draw == SupportDraw::Line {
                    "Draw a line across an underside with one finger · two fingers move the view"
                } else {
                    "Draw a box over undersides with one finger · two fingers move the view"
                }
            } else if self.support_draw == SupportDraw::Line {
                "Click the start, then the end · Esc to restart"
            } else {
                "Click two corners · undersides only · Esc to restart"
            });
        }
        if self.erase_supports {
            let _ = drag_f32(ui, "Eraser size", &mut self.erase_mm, 0.05, 0.4, 20.0, "mm");
            ui.label(if touch::on() {
                "Rub over tips to remove them · drag beside the model to turn it"
            } else {
                "Click or drag across tips · the red ball shows the reach"
            });
        } else if !self.drawing_fins() {
            ui.horizontal(|ui| {
                ui.label("Tip size");
                for (n, size) in TipSize::ALL.iter().enumerate() {
                    if ui
                        .selectable_label(self.doc.tip_size == *size, size.label())
                        .on_hover_text(format!("{}", n + 1))
                        .clicked()
                    {
                        self.pick_tip_size(*size);
                    }
                }
            });
            ui.horizontal_wrapped(|ui| {
                ui.label("Kind");
                for kind in SupportKind::ALL {
                    if ui
                        .selectable_label(self.doc.support_kind == kind, kind.label())
                        .clicked()
                    {
                        self.pick_support_kind(kind);
                    }
                }
            });
            let drawing = touch::on() && self.support_draw != SupportDraw::Single;
            if !drawing {
                ui.label(if self.aiming() {
                "Tap the model to aim there · one finger turns it, two slide and zoom · then use the buttons below the view"
            } else if touch::on() {
                "Tap an underside: add a tip · drag a tip or its base: move it · press and hold a tip: remove it"
            } else {
                "Click: place or select · Shift+click: multi-select · drag tip or base · right-click: remove"
            });
            }
        }
        if !touch::on() && !self.drawing_fins() {
            ui.label(
                egui::RichText::new(
                    "1 2 3 tip size · E eraser · N next problem tip · Delete remove · Esc deselect",
                )
                .weak(),
            );
        }
        if let Selection::Support(_) = self.doc.selection {
            self.tip_fields(ui);
        }
        let marks = !self.island_marks.is_empty() && self.model_stamp() == self.island_stamp;
        if marks {
            ui.label(format!(
                "{} islands from the last slice (red crosses) · click one to add a tip",
                self.island_marks.len()
            ));
        }
        if self.slice.is_some()
            && ui
                .button("Support sliced islands")
                .on_hover_text("A tip under every island the last slice found on this model")
                .clicked()
        {
            self.support_slice_islands();
        }

        ui.separator();
        egui::CollapsingHeader::new("Tips and trunks")
            .id_salt("support-shape")
            .show(ui, |ui| self.support_shape_ui(ui, id, profile));
        egui::CollapsingHeader::new("Raft and braces")
            .id_salt("support-raft")
            .show(ui, |ui| self.support_raft_ui(ui, id, profile));
        egui::CollapsingHeader::new("View")
            .id_salt("support-view")
            .show(ui, |ui| self.support_view_ui(ui));
    }

    fn support_view_ui(&mut self, ui: &mut egui::Ui) {
        self.section_controls(ui);
        ui.add_space(4.0);
        self.support_visibility(ui);
    }

    fn support_slice_islands(&mut self) {
        let Some(slice) = &self.slice else {
            self.status = "Slice first to find islands".into();
            return;
        };
        let points: Vec<(f32, f32, f32)> = slice
            .layers
            .iter()
            .flat_map(|layer| {
                layer
                    .islands
                    .iter()
                    .map(|island| (island.x_mm, island.y_mm, island.z_mm))
            })
            .collect();
        let n = self.doc.add_island_supports(&points);
        self.invalidate_slice();
        self.status = if n == 0 {
            "No islands under this model".into()
        } else {
            format!(
                "Added {} under islands · slice again to check",
                plural(n, "tip", "tips")
            )
        };
        self.view = View::Prepare;
    }

    fn support_shape_ui(
        &mut self,
        ui: &mut egui::Ui,
        id: u64,
        mut profile: crate::scene::ModelSupport,
    ) {
        let mut style = profile.style;
        let mut changed = false;
        ui.label(egui::RichText::new("Regenerate after changes").weak());
        changed |= drag_f32(
            ui,
            "Overhang angle",
            &mut style.overhang_deg,
            0.5,
            5.0,
            85.0,
            "°",
        );
        changed |= drag_f32(
            ui,
            "Tip distance",
            &mut style.spacing_mm,
            0.05,
            0.6,
            12.0,
            "mm",
        );
        ui.label(egui::RichText::new("Steep walls get up to 60 % wider spacing").weak());
        ui.strong("Tip");
        changed |= ui
            .checkbox(&mut style.ball, "Ball contact")
            .on_hover_text(
                "A ball wider than the tip, sitting just outside the face: the tip snaps \
                 above it and leaves a nub to sand flush · off, a cone that snaps at the \
                 face and can pull a small crater out of it",
            )
            .changed();
        if style.ball {
            let ball = style.tip_upper_mm.max(style.contact_mm) * 1.5;
            ui.label(
                egui::RichText::new(format!(
                    "Ball up to {ball:.2} mm, half again the upper diameter; smaller where room is tight"
                ))
                    .weak(),
            );
        }
        changed |= drag_f32(
            ui,
            "Contact diameter",
            &mut style.contact_mm,
            0.01,
            0.08,
            2.0,
            "mm",
        );
        changed |= drag_f32(
            ui,
            "Contact depth",
            &mut style.contact_depth,
            0.01,
            0.05,
            1.5,
            "mm",
        );
        changed |= drag_f32(
            ui,
            "Upper diameter",
            &mut style.tip_upper_mm,
            0.01,
            0.1,
            3.0,
            "mm",
        );
        changed |= drag_f32(
            ui,
            "Lower diameter",
            &mut style.tip_lower_mm,
            0.01,
            0.15,
            4.0,
            "mm",
        );
        changed |= drag_f32(
            ui,
            "Tip length",
            &mut style.tip_len_mm,
            0.05,
            0.4,
            8.0,
            "mm",
        );
        changed |= drag_f32(
            ui,
            "Tip lean limit",
            &mut style.tip_tilt_deg,
            0.5,
            0.0,
            75.0,
            "°",
        );
        ui.label(
            egui::RichText::new(
                "Max lean from vertical along the surface normal · 0 keeps tips vertical",
            )
            .weak(),
        );
        ui.strong("Trunks and branches");
        let before_mode = style.mode;
        ui.horizontal(|ui| {
            for mode in [SupportMode::Tree, SupportMode::Pillars] {
                ui.selectable_value(&mut style.mode, mode, mode.label());
            }
        });
        changed |= style.mode != before_mode;
        ui.label(
            egui::RichText::new(match style.mode {
                SupportMode::Tree => "Nearby tips share trunks · less resin, fewer marks",
                SupportMode::Pillars => "One trunk per tip · stiffer, more resin",
            })
            .weak(),
        );
        changed |= drag_f32(
            ui,
            "Trunk diameter",
            &mut style.trunk_mm,
            0.02,
            0.3,
            5.0,
            "mm",
        );
        let before_shape = style.section;
        egui::ComboBox::from_label("Cross section")
            .selected_text(style.section.label())
            .show_ui(ui, |ui| {
                for shape in [
                    SectionShape::Hexagon,
                    SectionShape::Round,
                    SectionShape::Square,
                ] {
                    ui.selectable_value(&mut style.section, shape, shape.label());
                }
            });
        changed |= style.section != before_shape;
        changed |= drag_f32(
            ui,
            "Branch angle",
            &mut style.branch_deg,
            0.5,
            10.0,
            50.0,
            "°",
        );
        changed |= drag_f32(
            ui,
            "Merge reach",
            &mut style.cluster_mm,
            0.1,
            1.5,
            20.0,
            "mm",
        );
        let tree = style.mode == SupportMode::Tree;
        let mut max_tips = style.max_tips_per_trunk;
        // Low numbers change the most, so they get most of the slider.
        if ui
            .add_enabled(
                tree,
                decimal_slider(&mut max_tips, 1..=32)
                    .logarithmic(true)
                    .update_while_editing(false)
                    .text("Tips per trunk")
                    .clamping(egui::SliderClamping::Always),
            )
            .changed()
        {
            style.max_tips_per_trunk = max_tips;
            changed = true;
        }
        let (stats, _) = self.support_numbers(id);
        ui.weak(if !tree {
            "Pillars carry one tip each · pick Tree to share trunks".to_string()
        } else if stats.trunks == 0 {
            "The most tips one trunk may carry".to_string()
        } else if stats.fullest < style.max_tips_per_trunk as usize {
            format!(
                "{} now · the fullest carries {} · only tips close together can share, \
                 so a higher limit may change little here",
                plural(stats.trunks, "trunk", "trunks"),
                stats.fullest
            )
        } else {
            format!(
                "{} now · the fullest carries {}",
                plural(stats.trunks, "trunk", "trunks"),
                stats.fullest
            )
        });
        changed |= drag_f32(
            ui,
            "Clearance",
            &mut style.clearance_mm,
            0.02,
            0.1,
            5.0,
            "mm",
        );
        ui.label(egui::RichText::new("Branch angle: max lean · merge reach: sideways join distance · clearance: gap to the model").weak());
        ui.strong("Tall pillars");
        if style.lone_pillar_mm <= 0.0 {
            style.lone_pillar_mm = style.sanitized().lone_pillar_mm;
        }
        changed |= drag_f32(
            ui,
            "Longest lone pillar",
            &mut style.lone_pillar_mm,
            0.5,
            2.0,
            300.0,
            "mm",
        );
        let mut group = style.pillar_group;
        if ui
            .add(
                decimal_slider(&mut group, 1..=6)
                    .update_while_editing(false)
                    .text("Pillars per group")
                    .clamping(egui::SliderClamping::Always),
            )
            .changed()
        {
            style.pillar_group = group;
            changed = true;
        }
        ui.label(
            egui::RichText::new(
                "A pillar taller than this is braced into a group, with posts added beside it where none stand near · 3 make a triangular tower · 1 lets it stand alone",
            )
            .weak(),
        );
        ui.strong("Foot");
        changed |= drag_f32(ui, "Foot height", &mut style.foot_mm, 0.02, 0.2, 3.0, "mm");
        let mut foot_diam = if style.foot_diam_mm > 0.05 {
            style.foot_diam_mm
        } else {
            style.trunk_mm * 2.1
        };
        if drag_f32(ui, "Foot diameter", &mut foot_diam, 0.02, 0.4, 8.0, "mm") {
            style.foot_diam_mm = foot_diam;
            changed = true;
        }
        if changed {
            profile.style = style.sanitized();
            self.write_support(id, profile);
            self.invalidate_slice();
        }
    }

    fn support_raft_ui(
        &mut self,
        ui: &mut egui::Ui,
        id: u64,
        mut profile: crate::scene::ModelSupport,
    ) {
        let mut changed = false;
        changed |= ui.checkbox(&mut profile.raft, "Raft").changed();
        ui.add_enabled_ui(profile.raft, |ui| {
            ui.horizontal(|ui| {
                ui.label("Kind");
                for kind in crate::supports::RaftKind::ALL {
                    changed |= ui
                        .selectable_value(&mut profile.raft_kind, kind, kind.label())
                        .on_hover_text(kind.hint())
                        .changed();
                }
            });
            changed |= drag_f32(
                ui,
                "Raft thickness",
                &mut profile.raft_mm,
                0.05,
                0.2,
                5.0,
                "mm",
            );
            changed |= drag_f32(
                ui,
                "Raft oversize",
                &mut profile.raft_margin,
                0.05,
                0.0,
                20.0,
                "mm",
            );
            changed |= drag_f32(
                ui,
                "Raft wall angle",
                &mut profile.raft_angle,
                0.5,
                0.0,
                70.0,
                "°",
            );
        });
        ui.label(
            egui::RichText::new(format!(
                "{} · the wall angle lets a scraper under the edge",
                profile.raft_kind.hint()
            ))
            .weak(),
        );
        changed |= ui
            .checkbox(&mut profile.braces_on, "Diagonal braces")
            .changed();
        let mut brace = profile.style.brace_mm;
        if drag_f32(ui, "Brace diameter", &mut brace, 0.01, 0.1, 2.0, "mm") {
            profile.style.brace_mm = brace;
            profile.style = profile.style.sanitized();
            changed = true;
        }
        changed |= drag_f32(
            ui,
            "Brace angle",
            &mut profile.brace_angle,
            0.5,
            15.0,
            75.0,
            "°",
        );
        changed |= drag_f32(
            ui,
            "Brace spacing",
            &mut profile.brace_dist,
            0.1,
            2.0,
            20.0,
            "mm",
        );
        ui.label(
            egui::RichText::new(
                "45° is typical · spacing: gap between brace levels and max trunk distance",
            )
            .weak(),
        );
        if changed {
            self.write_support(id, profile);
            self.invalidate_slice();
        }
    }

    fn select_printer(&mut self, id: &str) {
        if self.machine.id == id {
            return;
        }
        let Some(profile) = catalog::find(id) else {
            return;
        };
        self.machine = Machine::from_profile(profile);
        self.export_as = None;
        self.settings.follow_printer(profile);
        self.camera = Camera::looking_at_plate(self.plate());
        self.doc.touch();
        self.export_name = default_export_name(&self.doc, self.machine.extension);
        let name = self.settings.resin.clone();
        self.apply_resin(&name);
    }

    fn apply_resin(&mut self, name: &str) {
        // Settings you saved for this resin on this printer come first.
        if let Some(saved) = self.yours.saved_for(name, self.machine.id) {
            self.settings = saved.settings;
            self.settings.resin = name.to_string();
            self.profile_note = format!("Saved settings: {}", saved.name);
            self.status = format!(
                "{name} on {} · saved settings · {:.2} s · {:.0} s bottom",
                self.machine.name, self.settings.exposure_s, self.settings.bottom_exposure_s
            );
            self.invalidate_slice();
            return;
        }
        let Some(resin) = find_resin(name) else {
            self.settings.resin = name.to_string();
            self.profile_note.clear();
            self.invalidate_slice();
            return;
        };
        if let Some(profile) = self.settings.follow_resin(resin, self.machine.id) {
            self.profile_note = profile.source.to_string();
            self.status = format!(
                "{} on {} · {:.2} s · {:.0} s bottom",
                resin.name, self.machine.name, profile.exposure_s, profile.bottom_exposure_s
            );
        } else {
            self.profile_note = format!(
                "No published times for {} on {} · times unchanged · run a RERF first",
                resin.name, self.machine.name
            );
            self.status = self.profile_note.clone();
        }
        self.invalidate_slice();
    }

    /// The printer and resin in use, each with a way to its page.
    fn printer_and_resin(&mut self, ui: &mut egui::Ui) {
        egui::Grid::new("simple-setup")
            .num_columns(3)
            .show(ui, |ui| {
                ui.label("Printer");
                ui.strong(self.machine.name);
                if ui.little_button("Change").clicked() {
                    self.simple_page = 1;
                }
                ui.end_row();
                ui.label("Resin");
                ui.strong(&self.settings.resin);
                if ui.little_button("Change").clicked() {
                    self.simple_page = 2;
                }
                ui.end_row();
            });
    }

    fn printer_and_resin_lists(&mut self, ui: &mut egui::Ui) {
        ui.strong("Printer");
        ui.add(
            egui::TextEdit::singleline(&mut self.printer_filter)
                .hint_text("Search printers")
                .desired_width(f32::INFINITY),
        )
        .named("Search printers");
        let machine_id = self.machine.id;
        let filter = self.printer_filter.to_ascii_lowercase();
        let mut pick_printer: Option<&'static str> = None;
        egui::ScrollArea::vertical()
            .id_salt("printers")
            .max_height(130.0)
            .show(ui, |ui| {
                for printer in catalog::all() {
                    if !filter.is_empty()
                        && !printer.name.to_ascii_lowercase().contains(&filter)
                        && !printer.vendor.to_ascii_lowercase().contains(&filter)
                    {
                        continue;
                    }
                    let mine = if catalog::is_own(printer.id) {
                        " (custom)"
                    } else {
                        ""
                    };
                    let label = format!(
                        "{}{mine}  {}×{}",
                        printer.name, printer.res_x, printer.res_y
                    );
                    if ui
                        .selectable_label(printer.id == machine_id, label)
                        .clicked()
                    {
                        pick_printer = Some(printer.id);
                    }
                }
            });
        self.own_printer_buttons(ui);
        ui.strong("Resin");
        // No maker publishes times for a printer of your own, so the filter
        // would hide every bottle.
        let yours = catalog::is_own(machine_id);
        if !yours {
            ui.checkbox(
                &mut self.only_profiled,
                "Only resins with settings for this printer",
            )
            .on_hover_text("Hide resins with no published times for this printer");
        }
        ui.add(
            egui::TextEdit::singleline(&mut self.resin_filter)
                .hint_text("Search resins")
                .desired_width(f32::INFINITY),
        )
        .named("Search resins");
        let resin_filter = self.resin_filter.to_ascii_lowercase();
        let only_profiled = self.only_profiled && !yours;
        let mut with_profile = std::collections::HashSet::new();
        for profile in resins::all_profiles() {
            if profile.machine_id == machine_id {
                with_profile.insert(profile.resin_id);
            }
        }
        let current_resin = self.settings.resin.clone();
        let mut listed: Vec<&Resin> = resin_catalog()
            .filter(|resin| {
                if only_profiled && !with_profile.contains(resin.id) {
                    return false;
                }
                if resin_filter.is_empty() {
                    return true;
                }
                let blob = format!("{} {} {}", resin.vendor, resin.name, resin.family);
                blob.to_ascii_lowercase().contains(&resin_filter)
            })
            .collect();
        listed.sort_by(|a, b| {
            let ha = with_profile.contains(a.id);
            let hb = with_profile.contains(b.id);
            hb.cmp(&ha)
                .then_with(|| a.vendor.cmp(b.vendor))
                .then_with(|| a.name.cmp(b.name))
        });
        let shown = listed.len();
        let matched = listed
            .iter()
            .filter(|r| with_profile.contains(r.id))
            .count();
        if yours {
            ui.label(format!(
                "{shown} resins · no published times for custom printers"
            ));
        } else if only_profiled {
            ui.label(format!("{shown} with a published profile on this printer"));
        } else {
            ui.label(format!(
                "{shown} resins · {matched} with a published profile on this printer"
            ));
        }
        if shown == 0 {
            ui.colored_label(
                egui::Color32::from_rgb(214, 154, 62),
                "No published resins for this printer",
            );
        } else if only_profiled
            && !current_resin.is_empty()
            && !listed.iter().any(|r| r.name == current_resin)
        {
            ui.label(format!(
                "“{current_resin}” hidden · no profile for this printer"
            ));
        }
        let mut pick_resin: Option<&'static str> = None;
        egui::ScrollArea::vertical()
            .id_salt("resins")
            .max_height(170.0)
            .show(ui, |ui| {
                for resin in listed {
                    // The font has no "●": the icon font's check stands in.
                    let mark = if with_profile.contains(resin.id) {
                        format!("{} ", egui_phosphor::regular::CHECK)
                    } else {
                        String::new()
                    };
                    let label = format!("{mark}{} · {}", resin.vendor, resin.name);
                    if ui
                        .selectable_label(resin.name == current_resin, label)
                        .clicked()
                    {
                        pick_resin = Some(resin.name);
                    }
                }
            });
        if let Some(id) = pick_printer {
            self.select_printer(id);
        }
        if let Some(name) = pick_resin {
            self.apply_resin(name);
        }
    }

    fn slice_ui(&mut self, ui: &mut egui::Ui) {
        ui.heading("Slice");
        self.print_file_note(ui);
        let px = if (self.machine.pixel_um - self.machine.pixel_um_y).abs() < 0.05 {
            format!("{:.0} µm", self.machine.pixel_um)
        } else {
            format!(
                "{:.0}×{:.0} µm",
                self.machine.pixel_um, self.machine.pixel_um_y
            )
        };
        ui.label(format!(
            "{} · {}×{} · {:.2} × {:.2} × {:.0} mm · {px}",
            self.machine.name,
            self.machine.res_x,
            self.machine.res_y,
            self.machine.size_x,
            self.machine.size_y,
            self.machine.size_z
        ));
        self.format_combo(ui);
        let format = self.chosen_format();
        let ext = self.machine.format_extension(format);
        if self.machine.reads_format(format) {
            ui.label(format!("Writes .{ext} for {}", self.machine.name));
        } else if let Some(native) = self.machine.native_format() {
            ui.label(format!(
                "Writes .{ext} · {} expects .{} ({})",
                self.machine.name,
                self.machine.format_extension(native),
                native.label()
            ));
        } else {
            ui.label(format!(
                "Writes .{ext} · {} expects .{} ({}), not supported",
                self.machine.name, self.machine.printer_extension, self.machine.format_name
            ));
        }
        if touch::on() {
            // Lists with a scroll of their own catch a finger, so each has a
            // page to itself.
            self.printer_and_resin(ui);
        } else {
            self.printer_and_resin_lists(ui);
        }
        if self.profile_note.starts_with("No published") {
            ui.colored_label(
                egui::Color32::from_rgb(214, 154, 62),
                self.profile_note.as_str(),
            );
        } else if !self.profile_note.is_empty() {
            egui::CollapsingHeader::new("Source of these times")
                .default_open(false)
                .id_salt("profile-source")
                .show(ui, |ui| {
                    ui.add(egui::Label::new(self.profile_note.as_str()).wrap());
                });
        }
        self.saved_settings_ui(ui);
        let format = self.chosen_format();
        let support = self.machine.lift_support(format);
        let ext = self.machine.format_extension(format);
        let keeps_first_rest = self.machine.keeps_first_rest(format);
        let s = &mut self.settings;
        let mut changed = false;
        changed |= drag_f32(ui, "Layer height", &mut s.layer_mm, 0.005, 0.01, 0.2, "mm");
        changed |= variable_layers_ui(ui, s, self.machine, format);
        changed |= drag_f32(ui, "Exposure", &mut s.exposure_s, 0.05, 0.5, 20.0, "s");
        let find_time = ui
            .little_button("Exposure test…")
            .on_hover_text("Pins, fins, slits and holes at several exposure times in one print")
            .clicked();
        changed |= drag_f32(
            ui,
            "Bottom exposure",
            &mut s.bottom_exposure_s,
            0.5,
            5.0,
            80.0,
            "s",
        );
        changed |= drag_int(ui, "Bottom layers", &mut s.bottom_layers, 0.1, 1, 20, "");
        changed |= drag_int(
            ui,
            "Transition layers",
            &mut s.transition_layers,
            0.1,
            0,
            20,
            "",
        );
        changed |= drag_f32(ui, "Light-off", &mut s.light_off_s, 0.05, 0.0, 20.0, "s");
        changed |= drag_f32(
            ui,
            "Rest before cure",
            &mut s.rest_before_s,
            0.05,
            0.0,
            20.0,
            "s",
        );
        changed |= drag_f32(
            ui,
            "First layers rest",
            &mut s.bottom_rest_before_s,
            0.5,
            0.0,
            60.0,
            "s",
        );
        if s.bottom_rest_before_s > s.rest_before_s {
            changed |= drag_f32(
                ui,
                "Easing out by",
                &mut s.bottom_rest_height_mm,
                0.01,
                0.0,
                3.0,
                "mm",
            );
            ui.weak(if keeps_first_rest {
                "A longer rest before the cure while pressed-out resin flows away, \
                 against a lip at the base"
                    .to_string()
            } else {
                format!(
                    "A longer rest before the cure while pressed-out resin flows away · \
                     .{ext} files keep one rest for every layer, so this one is left out"
                )
            });
        }
        changed |= drag_int(ui, "Light power", &mut s.light_pwm_pct, 0.2, 20, 100, "%");
        changed |= drag_int(
            ui,
            "Bottom light power",
            &mut s.bottom_light_pwm_pct,
            0.2,
            20,
            100,
            "%",
        );
        if !format.keeps_light_power() {
            ui.weak(format!(
                ".{ext} files have no light power setting; the printer uses its own"
            ));
        }
        changed |= drag_f32(
            ui,
            "Rest after lift",
            &mut s.rest_after_lift_s,
            0.05,
            0.0,
            20.0,
            "s",
        );
        ui.weak("Rest before cure is added to light-off");
        changed |= drag_f32(ui, "Lift distance", &mut s.lift_mm, 0.1, 2.0, 15.0, "mm");
        let two = s.two_stage();
        changed |= drag_f32(
            ui,
            if two {
                "Lift speed, fast part"
            } else {
                "Lift speed"
            },
            &mut s.lift_speed,
            0.05,
            0.5,
            8.0,
            "mm/s",
        );
        changed |= drag_f32(
            ui,
            if two {
                "Retract speed, fast part"
            } else {
                "Retract speed"
            },
            &mut s.retract_speed,
            0.05,
            0.5,
            8.0,
            "mm/s",
        );
        let mut two_stage = two;
        if ui
            .checkbox(&mut two_stage, "Two-stage lift")
            .on_hover_text("Slow peel, fast travel, slow approach · TSMC on Chitu printers")
            .changed()
        {
            s.set_two_stage(two_stage);
            changed = true;
        }
        if s.two_stage() {
            ui.indent("two_stage", |ui| {
                let lift = s.lift_mm;
                changed |= drag_f32(ui, "Slow peel", &mut s.peel_mm, 0.1, 0.0, lift, "mm");
                changed |= drag_f32(ui, "Peel speed", &mut s.peel_speed, 0.05, 0.2, 8.0, "mm/s");
                changed |= drag_f32(
                    ui,
                    "Slow approach",
                    &mut s.approach_mm,
                    0.1,
                    0.0,
                    lift,
                    "mm",
                );
                changed |= drag_f32(
                    ui,
                    "Approach speed",
                    &mut s.approach_speed,
                    0.05,
                    0.2,
                    8.0,
                    "mm/s",
                );
                ui.weak("Bottom layers: Bottom lift and image");
            });
        }
        if ui
            .checkbox(&mut s.dynamic_lift, "Dynamic lift")
            .on_hover_text("Lift by each layer's cured area")
            .changed()
        {
            if s.dynamic_lift && s.small_lift_mm <= 0.0 {
                s.small_lift_mm = (s.lift_mm * 0.5).max(1.0);
                s.small_lift_speed = (s.lift_speed * 2.0).min(crate::printer::FAST_MM_S);
            }
            changed = true;
        }
        if s.dynamic_lift {
            ui.indent("dynamic_lift", |ui| {
                let lift = s.lift_mm;
                changed |= drag_f32(
                    ui,
                    "Smallest layer lift",
                    &mut s.small_lift_mm,
                    0.1,
                    0.5,
                    lift,
                    "mm",
                );
                changed |= drag_f32(
                    ui,
                    "Smallest layer speed",
                    &mut s.small_lift_speed,
                    0.05,
                    0.2,
                    10.0,
                    "mm/s",
                );
                ui.weak("Scaled by layer area · the largest layer gets the full lift");
            });
        }
        if s.two_stage() && !support.two_stage {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                format!(".{ext} stores one lift speed · the slower one is used"),
            );
        }
        if s.dynamic_lift && !support.per_layer {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                format!(".{ext} stores one lift for all layers · dynamic lift not saved"),
            );
        } else if s.dynamic_lift
            && s.two_stage()
            && support.two_stage
            && !support.per_layer_two_stage
        {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                format!(".{ext} stores one two-stage lift per print · dynamic lift not saved"),
            );
        }
        ui.horizontal(|ui| {
            ui.label("Anti-alias");
            for (level, name) in [(1u8, "Off"), (2, "2×"), (4, "4×"), (8, "8×")] {
                changed |= ui
                    .selectable_value(&mut s.anti_alias, level, name)
                    .on_hover_text(if level == 1 {
                        "Pixels fully on or off"
                    } else {
                        "Gray edge pixels for smoother surfaces"
                    })
                    .changed();
            }
        });
        changed |= drag_int(ui, "Image blur", &mut s.image_blur, 0.05, 0, 4, "px");
        ui.weak("Blur softens edges and slows slicing");
        if s.image_blur > 0 {
            changed |= ui
                .checkbox(&mut s.blur_smooth, "Smooth blur")
                .on_hover_text(
                    "A Gaussian blur, softer than the box blur and without its square halo",
                )
                .changed();
        }
        changed |= ui
            .checkbox(&mut s.aa_exclude_bottom, "Hard edges on bottom layers")
            .on_hover_text(
                "No anti-aliasing or blur on the burn-in layers: their long exposure cures \
                 grey edge pixels into a soft rim",
            )
            .changed();
        if s.anti_alias > 1 || s.image_blur > 0 {
            ui.collapsing("Edge grey", |ui| {
                changed |= drag_int(ui, "Grey floor", &mut s.aa_gray_floor, 0.5, 0, 240, "");
                changed |= drag_f32(ui, "Grey curve", &mut s.aa_gamma, 0.01, 0.25, 3.0, "");
                changed |= drag_int(ui, "Cutoff", &mut s.aa_heal_cutoff, 0.5, 0, 220, "");
                changed |= drag_int(
                    ui,
                    "Model brightness",
                    &mut s.image_gray_pct,
                    0.2,
                    50,
                    100,
                    "%",
                );
                ui.weak(
                    "Floor: the dimmest an edge pixel is lit, so it still cures · curve under 1 \
                     lifts faint edges · cutoff: greys at or below go dark · brightness dims the \
                     model, not its supports",
                );
            });
        }
        changed |= ui
            .checkbox(&mut s.aa_exclude_supports, "Keep supports sharp (exclude AA & blur)")
            .on_hover_text("Renders support tips, trunks, rafts, and edge fins at full crisp 1-bit strength while keeping anti-aliasing on models")
            .changed();
        changed |= ui
            .checkbox(&mut s.fill_voids, "Heal hairline gaps")
            .changed();
        ui.weak("Closes one-pixel cracks and specks · real holes stay open");
        ui.collapsing("Compensation and cost", |ui| {
            changed |= drag_f32(ui, "XY offset", &mut s.xy_offset_mm, 0.01, -0.5, 0.5, "mm");
            changed |= drag_f32(
                ui,
                "Elephant foot",
                &mut s.elephant_foot_mm,
                0.01,
                0.0,
                0.5,
                "mm",
            );
            if s.elephant_foot_mm > 0.0 {
                ui.horizontal(|ui| {
                    ui.label("Edge");
                    for mode in crate::printer::FootMode::ALL {
                        changed |= ui
                            .selectable_value(&mut s.elephant_foot_mode, mode, mode.label())
                            .changed();
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("Fade");
                    for taper in crate::printer::FootTaper::ALL {
                        changed |= ui
                            .selectable_value(&mut s.elephant_foot_taper, taper, taper.label())
                            .changed();
                    }
                });
                let mut holes_apart = s.elephant_foot_inner_mm >= 0.0;
                if ui
                    .checkbox(&mut holes_apart, "Holes their own amount")
                    .changed()
                {
                    s.elephant_foot_inner_mm = if holes_apart { s.elephant_foot_mm } else { -1.0 };
                    changed = true;
                }
                if holes_apart {
                    changed |= drag_f32(
                        ui,
                        "Holes",
                        &mut s.elephant_foot_inner_mm,
                        0.01,
                        0.0,
                        0.5,
                        "mm",
                    );
                }
                if s.elephant_foot_mode != crate::printer::FootMode::Dim {
                    changed |= drag_f32(
                        ui,
                        "Keep walls at least",
                        &mut s.elephant_foot_min_wall_mm,
                        0.01,
                        0.0,
                        1.0,
                        "mm",
                    );
                }
                if s.elephant_foot_mode != crate::printer::FootMode::Erode {
                    changed |= drag_f32(
                        ui,
                        "Dim edge to",
                        &mut s.elephant_foot_dim_pct,
                        0.5,
                        0.0,
                        90.0,
                        "%",
                    );
                    ui.weak("0 follows the normal exposure over the layer's own");
                }
                changed |= drag_int(
                    ui,
                    "Up to layer",
                    &mut s.elephant_foot_layers,
                    0.1,
                    0,
                    60,
                    "",
                );
                ui.weak("0: the bottom and transition layers");
                changed |= ui
                    .checkbox(&mut s.elephant_foot_exclude_supports, "Leave supports and rafts full size")
                    .changed();
            }
            changed |= drag_f32(ui, "Shrink XY", &mut s.shrink_xy_pct, 0.01, 0.0, 5.0, "%");
            changed |= drag_f32(ui, "Shrink Z", &mut s.shrink_z_pct, 0.01, 0.0, 5.0, "%");
            changed |= drag_f32(ui, "Price", &mut s.price_per_liter, 1.0, 0.0, 200.0, "/L");
            ui.weak("XY offset: + grows the part · elephant foot pulls in or dims the first layers' edge · shrink scales up for cure shrinkage");
        });
        ui.collapsing("Bottom lift and image", |ui| {
            changed |= drag_f32(
                ui,
                "Bottom lift",
                &mut s.bottom_lift_mm,
                0.1,
                2.0,
                15.0,
                "mm",
            );
            changed |= drag_f32(
                ui,
                "Bottom lift speed",
                &mut s.bottom_lift_speed,
                0.05,
                0.5,
                8.0,
                "mm/s",
            );
            changed |= drag_f32(
                ui,
                "Bottom retract",
                &mut s.bottom_retract_speed,
                0.05,
                0.5,
                8.0,
                "mm/s",
            );
            if s.two_stage() {
                let lift = s.bottom_lift_mm;
                changed |= drag_f32(
                    ui,
                    "Bottom slow peel",
                    &mut s.bottom_peel_mm,
                    0.1,
                    0.0,
                    lift,
                    "mm",
                );
                changed |= drag_f32(
                    ui,
                    "Bottom peel speed",
                    &mut s.bottom_peel_speed,
                    0.05,
                    0.2,
                    8.0,
                    "mm/s",
                );
                changed |= drag_f32(
                    ui,
                    "Bottom slow approach",
                    &mut s.bottom_approach_mm,
                    0.1,
                    0.0,
                    lift,
                    "mm",
                );
                changed |= drag_f32(
                    ui,
                    "Bottom approach speed",
                    &mut s.bottom_approach_speed,
                    0.05,
                    0.2,
                    8.0,
                    "mm/s",
                );
            }
            changed |= ui
                .checkbox(&mut self.machine.rotate_180, "Rotate exposure 180°")
                .changed();
            changed |= ui
                .checkbox(&mut self.machine.mirror_x, "Mirror X")
                .changed();
            changed |= ui
                .checkbox(&mut self.machine.mirror_y, "Mirror Y")
                .changed();
            ui.weak("Print file only · the preview matches the plate");
        });
        if changed {
            self.invalidate_slice();
        }
        if find_time {
            self.open_exposure_test();
        }
        ui.add_space(6.0);
        ui.label("File name");
        ui.text_edit_singleline(&mut self.export_name)
            .named("File name");
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let slicing = self.job.is_some();
            let writing = self.export.is_some();
            if ui
                .add_enabled(!slicing, egui::Button::new("Slice"))
                .clicked()
            {
                self.start_slice(false);
            }
            let export_label = format!(
                "Export .{}",
                self.machine.format_extension(self.chosen_format())
            );
            if ui
                .add_enabled(!slicing && !writing, egui::Button::new(export_label))
                .clicked()
            {
                self.export_print(None);
            }
            if writing {
                ui.spinner();
            }
            if slicing
                && ui.button("Cancel").clicked()
                && let Some(job) = &self.job
            {
                job.cancel.store(true, Ordering::Relaxed);
            }
        });
        if let Some(job) = &self.job {
            let frac = job.progress.load(Ordering::Relaxed) as f32
                / job.total.load(Ordering::Relaxed).max(1) as f32;
            ui.add(egui::ProgressBar::new(frac).show_percentage());
        }
        if self.slice.is_some() && self.slice_gen == self.doc.changed {
            ui.add_space(6.0);
            self.screen_preview(ui);
        }
    }

    fn center(&mut self, ui: &mut egui::Ui) {
        if self.view == View::Preview {
            self.preview(ui);
        } else {
            self.viewport(ui);
        }
    }

    fn viewport(&mut self, ui: &mut egui::Ui) {
        let avail = ui.available_size();
        let bar = if self.touch.compact { 72.0 } else { 96.0 };
        ui.horizontal(|ui| {
            ui.allocate_ui_with_layout(
                egui::vec2((avail.x - bar - 8.0).max(1.0), avail.y),
                egui::Layout::top_down(egui::Align::Min),
                |ui| self.viewport_scene(ui),
            );
            ui.allocate_ui_with_layout(
                egui::vec2(bar, avail.y),
                egui::Layout::top_down(egui::Align::Center),
                |ui| self.cut_bar(ui),
            );
        });
    }

    /// Two cut handles. The top one starts at the top of the part.
    fn cut_bar(&mut self, ui: &mut egui::Ui) {
        let step = self.settings.layer_mm.max(0.01);
        let compact = self.touch.compact;
        if !compact {
            ui.label("Top");
        }
        if ui
            .add(arrow_button(
                true,
                "Raise the top cut by one layer",
                egui::vec2(64.0, 26.0),
            ))
            .clicked()
        {
            self.nudge_top_cut(step);
        }
        let footer = if compact { 108.0 } else { 118.0 };
        let slider_h = (ui.available_height() - footer).max(72.0);
        let (min_z, max_z) = self.cut_limits();
        self.dual_cut_slider(ui, min_z, max_z, slider_h);
        if ui
            .add(arrow_button(
                false,
                "Lower the top cut by one layer",
                egui::vec2(64.0, 26.0),
            ))
            .clicked()
        {
            self.nudge_top_cut(-step);
        }
        ui.label(format!("{:.2} mm", self.plate_view.section_z));
        if !compact {
            ui.label(format!("bottom {:.2}", self.plate_view.section_lo));
        }
        let mut cut = self.plate_view.section;
        if ui
            .checkbox(&mut cut, "Cut")
            .on_hover_text("Hide the model outside the handles · cuts are capped solid")
            .changed()
        {
            self.plate_view.section = cut;
            self.cuts_custom = true;
            self.touch_view();
        }
    }

    /// Vertical range slider. The upper handle cuts down from the top.
    /// The lower handle cuts up from the bottom.
    fn dual_cut_slider(&mut self, ui: &mut egui::Ui, min_z: f32, max_z: f32, height: f32) -> bool {
        let (rect, response) =
            ui.allocate_exact_size(egui::vec2(36.0, height), egui::Sense::click_and_drag());
        touch::direct(ui, rect);
        let max_z = max_z.max(min_z);
        let span = (max_z - min_z).max(0.2);
        let y_of = |v: f32| {
            let t = ((v - min_z) / span).clamp(0.0, 1.0);
            rect.bottom() - t * rect.height()
        };
        let v_of = |y: f32| {
            let t = ((rect.bottom() - y) / rect.height().max(1.0)).clamp(0.0, 1.0);
            min_z + t * span
        };
        let hi = self.plate_view.section_z.clamp(min_z, max_z);
        let lo = self.plate_view.section_lo.clamp(min_z, hi);
        let y_hi = y_of(hi);
        let y_lo = y_of(lo);
        let painter = ui.painter();
        let track = egui::Rect::from_center_size(rect.center(), egui::vec2(6.0, rect.height()));
        painter.rect_filled(track, 3.0, egui::Color32::from_rgb(48, 52, 58));
        let band = egui::Rect::from_min_max(
            egui::pos2(track.left(), y_hi.min(y_lo)),
            egui::pos2(track.right(), y_hi.max(y_lo)),
        );
        painter.rect_filled(band, 3.0, egui::Color32::from_rgb(176, 112, 42));
        painter.circle_filled(
            egui::pos2(rect.center().x, y_hi),
            7.0,
            egui::Color32::from_rgb(232, 168, 72),
        );
        painter.circle_filled(
            egui::pos2(rect.center().x, y_lo),
            7.0,
            egui::Color32::from_rgb(120, 156, 196),
        );
        let mut which = self.cut_drag;
        if (response.drag_started() || response.clicked())
            && let Some(pos) = response.interact_pointer_pos()
        {
            let d_hi = (pos.y - y_hi).abs();
            let d_lo = (pos.y - y_lo).abs();
            which = Some(if d_hi <= d_lo { 1 } else { 0 });
            self.cut_drag = which;
        }
        if !response.dragged() && !response.drag_started() {
            return false;
        }
        let Some(pos) = response.interact_pointer_pos() else {
            return false;
        };
        let v = v_of(pos.y);
        let gap = 0.15;
        let (next_lo, next_hi) = if which == Some(1) {
            (lo, v.min(max_z).max((lo + gap).min(max_z)))
        } else if which == Some(0) {
            (v.max(min_z).min((hi - gap).max(min_z)), hi)
        } else {
            return false;
        };
        if (next_lo - self.plate_view.section_lo).abs() < 1e-4
            && (next_hi - self.plate_view.section_z).abs() < 1e-4
        {
            return false;
        }
        self.plate_view.section_lo = next_lo;
        self.plate_view.section_z = next_hi;
        self.plate_view.section = true;
        self.cuts_custom = true;
        self.touch_view();
        self.sync_preview_to_cut();
        true
    }

    fn viewport_scene(&mut self, ui: &mut egui::Ui) {
        let response = ui.allocate_response(ui.available_size(), egui::Sense::click_and_drag());
        touch::direct(ui, response.rect);
        let rect = response.rect;
        let pinching = self.pinch_view(&response);
        if response.long_touched() {
            // Pressing and holding is a finger's right-click. With the
            // crosshair up it has buttons for tips, and only opens the menu.
            self.hands_off = true;
            if self.aiming() {
                self.open_part_menu(&response);
            } else {
                self.right_click(&response);
            }
        } else if !pinching {
            self.viewport_input(ui, &response);
        }
        self.step_aim(ui.ctx(), rect);
        let Some(renderer) = self.renderer.clone() else {
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "OpenGL unavailable · plate view off",
                egui::FontId::proportional(16.0),
                egui::Color32::LIGHT_GRAY,
            );
            return;
        };
        let frame = self.frame.clone();
        let camera = self.camera.clone();
        let aspect = (rect.width() / rect.height().max(1.0)).clamp(0.2, 5.0);
        let overhang = self.show_overhangs;
        let clip = self.view_clip();
        let ghost = match self.tool {
            Tool::Drain => self.hole_ghost(&response),
            Tool::Support if self.aiming() => self.aim_ghost(rect),
            Tool::Support => self.support_ghost(&response),
            Tool::Drill => self.drill_ghost(&response),
            Tool::LayFlat => self.lay_flat_ghost(&response),
            Tool::Cut if self.view == View::Design && !self.shaping() => self.cad.ghost.clone(),
            _ => Vec::new(),
        };
        let marks = self.mesh_marks();
        let callback = egui::PaintCallback {
            rect,
            callback: Arc::new(egui_glow::CallbackFn::new(move |info, painter| {
                let gl = painter.gl().as_ref();
                let vp = info.viewport_in_pixels();
                // SAFETY: egui's paint callback, with egui's context current
                // (rule 1 at the top of viewport.rs).
                unsafe {
                    gl.viewport(
                        vp.left_px,
                        vp.from_bottom_px,
                        vp.width_px.max(1),
                        vp.height_px.max(1),
                    );
                }
                let Ok(mut gpu) = renderer.lock() else {
                    return;
                };
                if let Some(frame) = &frame {
                    gpu.sync(gl, frame);
                }
                gpu.pin_px = 2.5 * info.pixels_per_point;
                // Mark lines are set in points; the renderer works in pixels.
                let marks = marks.as_ref().map(|m| MarkFrame {
                    line_px: m.line_px * info.pixels_per_point,
                    ..m.clone()
                });
                gpu.paint(
                    gl,
                    &camera,
                    aspect,
                    overhang,
                    clip,
                    ghost.as_slice(),
                    marks.as_ref(),
                );
            })),
        };
        ui.painter().add(callback);
        if matches!(self.tool, Tool::Paint | Tool::Texture) && !self.support_orbit {
            self.paint_cursor(ui, &response);
        }
        if self.tool == Tool::Support
            && let Some(anchor) = self.support_anchor
            && let Some(pointer) = response.hover_pos()
        {
            let start = rect.min + egui::vec2(anchor[0] * rect.width(), anchor[1] * rect.height());
            let stroke = egui::Stroke::new(2.0, egui::Color32::from_rgb(255, 196, 96));
            if self.support_draw == SupportDraw::Line {
                ui.painter().line_segment([start, pointer], stroke);
            } else {
                ui.painter().rect_stroke(
                    egui::Rect::from_two_pos(start, pointer),
                    0.0,
                    stroke,
                    egui::StrokeKind::Middle,
                );
            }
            ui.painter().circle_filled(start, 4.0, stroke.color);
        }
        if self.tool == Tool::Support
            && self.drawing_fins()
            && let Some(pointer) = response.hover_pos()
        {
            self.paint_fin_pen(ui, rect, pointer);
        }
        if let (Some(start), Some(pointer)) = (self.marquee, response.hover_pos()) {
            let area = egui::Rect::from_two_pos(start, pointer);
            let tint = egui::Color32::from_rgb(255, 196, 96);
            ui.painter()
                .rect_filled(area, 0.0, tint.gamma_multiply(0.12));
            ui.painter().rect_stroke(
                area,
                0.0,
                egui::Stroke::new(1.5, tint),
                egui::StrokeKind::Middle,
            );
        }
        if self.ringing() && !self.shaping() {
            self.paint_nodes(ui, &response);
        }
        if self.aiming() {
            self.aim_overlay(ui, rect);
        }
        if self.doc.objects.is_empty() {
            if touch::on() {
                let label = egui::RichText::new("Open a model or print file").size(18.0);
                let size = egui::vec2(260.0, 52.0);
                let at = egui::Rect::from_center_size(rect.center(), size);
                if ui.put(at, egui::Button::new(label)).clicked() {
                    self.open_anything();
                }
            } else {
                ui.painter().text(
                    rect.center(),
                    egui::Align2::CENTER_CENTER,
                    "Drop a model or a print file here",
                    egui::FontId::proportional(22.0),
                    egui::Color32::from_rgb(180, 164, 140),
                );
            }
        }
    }

    /// Two fingers slide the view and spread to zoom. True while they do,
    /// and until every finger is up: the one left behind is not a drag.
    fn pinch_view(&mut self, response: &egui::Response) -> bool {
        let (two, resting) = response.ctx.input(|i| {
            let p = &i.pointer;
            (i.multi_touch(), !p.any_down() && !p.any_released())
        });
        if resting {
            self.hands_off = false;
            self.touch_twist = 0.0;
        }
        if let Some(two) = two
            && (self.hands_off || response.rect.contains(two.start_pos))
        {
            if !self.hands_off && self.aiming() {
                // Zoom toward what the crosshair is on.
                self.pivot_on_aim(response.rect);
            }
            self.hands_off = true;
            // Turning the two fingers turns the plate, once they have turned
            // further than a pinch does by accident.
            let turn = two.rotation_delta.to_degrees();
            self.touch_twist += turn;
            if self.touch_twist.abs() > 12.0 {
                self.camera.yaw += turn;
            }
            let slid = two.translation_delta;
            self.camera.pan(slid.x, slid.y);
            let distance = self.camera.distance / two.zoom_delta.max(0.01);
            let nearest = if self.aiming() { 12.0 } else { 30.0 };
            self.camera.distance = distance.clamp(nearest, 2500.0);
            self.keep_target_near_plate();
        }
        self.hands_off
    }

    /// Takes away the support tip there, or opens the model's menu.
    fn right_click(&mut self, response: &egui::Response) {
        if self.ringing() && self.limb_right_click(response) {
            return;
        }
        // It ends the fin rather than deleting it: its end is right there.
        if self.tool == Tool::Support && self.finish_fin() {
            self.status = "Fin finished".into();
            return;
        }
        let tip = if self.tool == Tool::Support {
            self.pointer_ray(response).and_then(|(o, d)| {
                let hit = self.visible_hit(o, d);
                let (pick_r, max_t) = self.tip_pick_bounds(response.rect, o, d, hit);
                self.support_under(o, d, pick_r, max_t)
            })
        } else {
            None
        };
        if let Some(id) = tip {
            self.tip_field_for = None;
            self.delete_tips(&[id]);
        } else {
            self.open_part_menu(response);
        }
    }

    fn viewport_input(&mut self, ui: &mut egui::Ui, response: &egui::Response) {
        if response.hovered() {
            let scroll = ui.input(|i| i.smooth_scroll_delta.y);
            if scroll != 0.0 {
                let before = self.camera.distance;
                let after = (before * (-scroll * 0.0015).exp()).clamp(30.0, 2500.0);
                // Zooming in pulls the pivot gently toward what is under the pointer
                // (only when inside the plate). Zooming out pulls the pivot back toward
                // the plate center so orbiting stays centered on the build plate.
                if after < before {
                    if let Some(pos) = response.hover_pos() {
                        let (origin, dir) = self.ray_at(response, pos);
                        let under = self
                            .visible_hit(origin, dir)
                            .map(|(_, p, _)| p)
                            .or_else(|| hit_z(origin, dir, 0.0));
                        if let Some(p) = under
                            && p.x >= 0.0
                            && p.x <= self.machine.size_x
                            && p.y >= 0.0
                            && p.y <= self.machine.size_y
                            && p.z >= -10.0
                            && p.z <= self.machine.size_z + 20.0
                        {
                            self.camera.target = p + (self.camera.target - p) * (after / before);
                            self.keep_target_near_plate();
                        }
                    }
                } else if after > before {
                    let plate_center = Vec3::new(
                        self.machine.size_x * 0.5,
                        self.machine.size_y * 0.5,
                        self.camera.target.z.clamp(0.0, self.machine.size_z * 0.5),
                    );
                    let pull = ((after / before) - 1.0).clamp(0.0, 0.35);
                    self.camera.target = self.camera.target.lerp(plate_center, pull);
                    self.keep_target_near_plate();
                }
                self.camera.distance = after;
            }
        }
        let shift = ui.input(|i| i.modifiers.shift);
        if ui.input(|i| i.pointer.primary_pressed()) {
            self.press_shift = shift
                || ui.input(|i| {
                    i.events.iter().any(|e| {
                        matches!(
                            e,
                            egui::Event::PointerButton {
                                button: egui::PointerButton::Primary,
                                modifiers,
                                ..
                            } if modifiers.shift
                        )
                    })
                });
        }
        // Combine moves models the way Select does, to set them into each other.
        let selecting = matches!(self.tool, Tool::Select | Tool::Combine);
        // Ctrl-drag draws a box: the models whose middle is in it are picked,
        // with Shift as well as those picked already.
        if selecting
            && response.drag_started_by(egui::PointerButton::Primary)
            && ui.input(|i| i.modifiers.command)
        {
            self.marquee = ui.input(|i| i.pointer.press_origin());
        }
        if let Some(start) = self.marquee
            && !response.dragged_by(egui::PointerButton::Primary)
        {
            if let Some(end) = response.interact_pointer_pos().or(response.hover_pos()) {
                self.pick_in_box(response, egui::Rect::from_two_pos(start, end), shift);
            }
            self.marquee = None;
        }
        let boxing = self.marquee.is_some();
        // A finger has no other button to turn the plate with, so one put
        // down beside the models turns it, whatever the tool.
        // Tools that only take taps turn it from anywhere.
        let tapping = matches!(
            self.tool,
            Tool::Mirror
                | Tool::Hollow
                | Tool::Drain
                | Tool::Measure
                | Tool::LayFlat
                | Tool::Shapes
                | Tool::Drill
                | Tool::Mesh
                | Tool::Carry
                | Tool::Lithophane
        );
        let handling = selecting
            || tapping
            || matches!(
                self.tool,
                Tool::Move | Tool::Rotate | Tool::Scale | Tool::Cut
            )
            || (self.tool == Tool::Support && self.erase_supports);
        let touched = ui.input(|i| i.any_touches());
        if handling
            && response.drag_started_by(egui::PointerButton::Primary)
            && touched
            && (tapping
                || self
                    .press_ray(response)
                    .is_some_and(|(origin, dir)| self.visible_hit(origin, dir).is_none()))
        {
            self.support_orbit = true;
        }
        if self.ringing() {
            self.limb_drag(response);
        }
        let turning = handling && self.support_orbit;
        let select_move = selecting
            && !turning
            && matches!(self.doc.selection, Selection::Object(_))
            && response.dragged_by(egui::PointerButton::Primary)
            && !shift
            && !boxing;
        if response.dragged_by(egui::PointerButton::Secondary)
            || (response.dragged_by(egui::PointerButton::Primary)
                && (selecting || turning)
                && !select_move
                && !shift
                && !boxing)
        {
            self.orbit(response.drag_delta());
        }
        if response.dragged_by(egui::PointerButton::Middle)
            || (response.dragged_by(egui::PointerButton::Primary) && shift && selecting && !boxing)
        {
            let d = response.drag_delta();
            self.camera.pan(d.x, d.y);
            self.keep_target_near_plate();
        }
        // While a model change is worked out the plate only turns and zooms.
        let busy = self.shaping();
        if response.dragged_by(egui::PointerButton::Primary)
            && (matches!(self.tool, Tool::Move | Tool::Rotate | Tool::Scale) || select_move)
            && !turning
            && !busy
        {
            self.drag_transform(response);
        }
        let drawing = self.tool == Tool::Support
            && !self.erase_supports
            && self.support_draw != SupportDraw::Single;
        if self.aiming() {
            if response.dragged_by(egui::PointerButton::Primary) {
                self.aim_drag(response);
            }
        } else if drawing && (touched || self.touch_drawing) && !busy {
            // A finger draws the line or box in one go, from where it goes
            // down to where it lifts.
            self.draw_by_finger(ui, response);
        } else if response.dragged_by(egui::PointerButton::Primary)
            && self.tool == Tool::Support
            && !turning
            && !busy
        {
            self.drag_support(response);
        }
        if response.dragged_by(egui::PointerButton::Primary)
            && matches!(self.tool, Tool::Text | Tool::Svg)
            && !busy
        {
            self.drag_label(response);
        }
        if matches!(self.tool, Tool::Paint | Tool::Texture) && !busy {
            self.paint_input(response);
        }
        if response.clicked_by(egui::PointerButton::Secondary) {
            self.right_click(response);
        }
        if response.clicked_by(egui::PointerButton::Primary)
            && matches!(
                self.tool,
                Tool::Support
                    | Tool::Drain
                    | Tool::Select
                    | Tool::Move
                    | Tool::Rotate
                    | Tool::Scale
                    | Tool::Mirror
                    | Tool::Hollow
                    | Tool::Measure
                    | Tool::Text
                    | Tool::Svg
                    | Tool::Shapes
                    | Tool::Cut
                    | Tool::Combine
                    | Tool::Drill
                    | Tool::Mesh
                    | Tool::LayFlat
            )
            && !self.shaping()
        {
            self.part_menu = None;
            self.click_plate(response);
        }
    }

    fn draw_by_finger(&mut self, ui: &egui::Ui, response: &egui::Response) {
        let rect = response.rect;
        let share = |p: egui::Pos2| {
            [
                (p.x - rect.left()) / rect.width().max(1.0),
                (p.y - rect.top()) / rect.height().max(1.0),
            ]
        };
        if response.drag_started_by(egui::PointerButton::Primary)
            && let Some(start) = ui.input(|i| i.pointer.press_origin())
        {
            self.touch_drawing = if self.drawing_fins() {
                self.start_fin_by_finger(rect, start)
            } else {
                self.support_anchor = Some(share(start));
                true
            };
        }
        if response.drag_stopped() && self.touch_drawing {
            self.touch_drawing = false;
            if let Some(end) = response.interact_pointer_pos() {
                let aspect = (rect.width() / rect.height().max(1.0)).clamp(0.2, 5.0);
                self.draw_supports(share(end), aspect);
            }
        }
    }

    pub(super) fn set_camera_view(&mut self, yaw: f32, pitch: f32) {
        self.camera.yaw = yaw;
        self.camera.pitch = pitch;
    }

    pub(super) fn fit_view(&mut self) {
        let bounds = if let Selection::Object(id) = self.doc.selection {
            self.doc.object(id).and_then(Document::display_bounds)
        } else {
            let mut lo = Vec3::splat(f32::MAX);
            let mut hi = Vec3::splat(f32::MIN);
            let mut any = false;
            for obj in &self.doc.objects {
                if let Some((min, max)) = Document::display_bounds(obj) {
                    lo = lo.min(min);
                    hi = hi.max(max);
                    any = true;
                }
            }
            any.then_some((lo, hi))
        };
        let Some((min, max)) = bounds else {
            self.camera = Camera::looking_at_plate(self.plate());
            return;
        };
        let span = (max - min).max_element().max(8.0);
        self.camera.target = (min + max) * 0.5;
        self.camera.distance = (span * 2.4).clamp(30.0, 2500.0);
    }

    fn drag_transform(&mut self, response: &egui::Response) {
        let Selection::Object(id) = self.doc.selection else {
            return;
        };
        // Text rides on its model: dragging it moves the model.
        let id = self.doc.owner(id);
        let picked = self.picked_ids();
        let move_group = matches!(self.tool, Tool::Move | Tool::Select | Tool::Combine)
            && picked.len() > 1
            && picked.contains(&id);
        let delta = response.drag_delta();
        if response.drag_started() && !self.gesture {
            if move_group {
                self.doc.remember_plate();
            } else {
                self.doc.push_xform_undo(id);
            }
            self.gesture = true;
        }
        let aspect = (response.rect.width() / response.rect.height().max(1.0)).clamp(0.2, 5.0);
        match self.tool {
            Tool::Move | Tool::Select | Tool::Combine => {
                let shift = response.ctx.input(|i| i.modifiers.shift);
                if shift {
                    // Lifts by the floor, which never goes below the plate.
                    let targets: Vec<u64> = if move_group { picked } else { vec![id] };
                    for tid in targets {
                        let floor = self.doc.object(tid).and_then(Document::floor_z);
                        if let (Some(floor), Some(obj)) = (floor, self.doc.object_mut(tid)) {
                            obj.position.z += (floor - delta.y * 0.05).max(0.0) - floor;
                        }
                    }
                } else if let Some(pointer) = response.interact_pointer_pos() {
                    let rel_x = (pointer.x - response.rect.left()) / response.rect.width().max(1.0);
                    let rel_y = (pointer.y - response.rect.top()) / response.rect.height().max(1.0);
                    let prev = egui::pos2(pointer.x - delta.x, pointer.y - delta.y);
                    let prev_rel_x =
                        (prev.x - response.rect.left()) / response.rect.width().max(1.0);
                    let prev_rel_y =
                        (prev.y - response.rect.top()) / response.rect.height().max(1.0);
                    let z = self.doc.object(id).map(|o| o.position.z).unwrap_or(0.0);
                    let (o0, d0) = self.camera.ray(prev_rel_x, prev_rel_y, aspect);
                    let (o1, d1) = self.camera.ray(rel_x, rel_y, aspect);
                    if let (Some(a), Some(b)) = (hit_z(o0, d0, z), hit_z(o1, d1, z)) {
                        let dx = b.x - a.x;
                        let dy = b.y - a.y;
                        let targets: Vec<u64> = if move_group { picked } else { vec![id] };
                        for tid in targets {
                            if let Some(obj) = self.doc.object_mut(tid) {
                                obj.position.x += dx;
                                obj.position.y += dy;
                                if self.snap_mm && !move_group {
                                    obj.position.x = obj.position.x.round();
                                    obj.position.y = obj.position.y.round();
                                }
                            }
                        }
                    }
                }
            }
            Tool::Rotate => {
                let snap = response.ctx.input(|i| i.modifiers.command);
                self.doc.keep_floor(id, |obj| {
                    obj.rotation_deg.z += delta.x * 0.4;
                    obj.rotation_deg.x += delta.y * 0.4;
                    if snap {
                        obj.rotation_deg.x = (obj.rotation_deg.x / 15.0).round() * 15.0;
                        obj.rotation_deg.z = (obj.rotation_deg.z / 15.0).round() * 15.0;
                    }
                });
            }
            Tool::Scale => {
                // However fast the pointer moves, never through nothing, nor
                // past what the size fields take.
                let factor = (1.0 - delta.y * 0.005).max(0.1);
                self.doc.rescale(&[id], |size| size * factor);
            }
            _ => {}
        }
        self.doc.touch_xform();
        self.invalidate_slice();
    }

    fn open_part_menu(&mut self, response: &egui::Response) {
        let Some(pointer) = response.interact_pointer_pos() else {
            return;
        };
        let rel_x = (pointer.x - response.rect.left()) / response.rect.width().max(1.0);
        let rel_y = (pointer.y - response.rect.top()) / response.rect.height().max(1.0);
        let aspect = (response.rect.width() / response.rect.height().max(1.0)).clamp(0.2, 5.0);
        let (origin, dir) = self.camera.ray(rel_x, rel_y, aspect);
        if let Some((id, _, _)) = self.visible_hit(origin, dir) {
            if !self.picked.contains(&id) {
                self.picked.clear();
                self.picked.insert(id);
            }
            self.doc.selection = Selection::Object(id);
            self.touch_view();
            self.part_menu = Some(pointer);
            self.part_menu_fresh = true;
        }
    }

    fn model_stamp(&self) -> u64 {
        let mut hash = self.doc.objects.len() as u64;
        for obj in &self.doc.objects {
            let nums = [
                obj.id,
                obj.mesh_rev,
                obj.position.x.to_bits() as u64,
                obj.position.y.to_bits() as u64,
                obj.position.z.to_bits() as u64,
                obj.rotation_deg.x.to_bits() as u64,
                obj.rotation_deg.y.to_bits() as u64,
                obj.rotation_deg.z.to_bits() as u64,
                obj.scale.x.to_bits() as u64,
                obj.scale.y.to_bits() as u64,
                obj.scale.z.to_bits() as u64,
            ];
            for n in nums {
                hash = hash.wrapping_mul(0x9E37_79B1).wrapping_add(n);
            }
        }
        hash
    }

    fn sync_islands(&mut self) {
        if self.island_marks.is_empty() {
            return;
        }
        if self.model_stamp() != self.island_stamp {
            self.island_marks.clear();
            self.island_gen = self.island_gen.wrapping_add(1);
        }
    }

    fn paint_islands(&self, frame: &mut PlateFrame) {
        if self.model_stamp() == self.island_stamp {
            let color = [0.90, 0.22, 0.18];
            for &(x, y, z) in &self.island_marks {
                let arm = 0.7;
                frame.add_pin(Vec3::new(x - arm, y, z), Vec3::new(x + arm, y, z), color);
                frame.add_pin(Vec3::new(x, y - arm, z), Vec3::new(x, y + arm, z), color);
                frame.add_pin(Vec3::new(x, y, z), Vec3::new(x, y, z + 1.4), color);
            }
        }
        // A blue ring on the floor of each suction cup, where a vent goes,
        // with a stem down through the floor. Cups go stale with the slice.
        if self.slice_gen != self.doc.changed {
            return;
        }
        let blue = [0.30, 0.62, 0.98];
        for cup in self.slice.iter().flat_map(|slice| &slice.cups) {
            let centre = Vec3::new(cup.x_mm, cup.y_mm, cup.z_mm);
            let radius = 2.0;
            let point = |k: usize| {
                let turn = k as f32 / 16.0 * std::f32::consts::TAU;
                centre + Vec3::new(turn.cos(), turn.sin(), 0.0) * radius
            };
            for k in 0..16 {
                frame.add_pin(point(k), point(k + 1), blue);
            }
            frame.add_pin(centre + Vec3::Z * 0.5, centre - Vec3::Z * 2.5, blue);
        }
    }

    fn island_near(&self, origin: Vec3, dir: Vec3, radius: f32, max_t: f32) -> Option<Vec3> {
        if self.model_stamp() != self.island_stamp {
            return None;
        }
        let limit = radius.max(0.0);
        let mut best: Option<(f32, Vec3)> = None;
        for &(x, y, z) in &self.island_marks {
            let tip = Vec3::new(x, y, z);
            let along = (tip - origin).dot(dir);
            if along < 0.0 || along > max_t {
                continue;
            }
            let dist = (tip - (origin + dir * along)).length();
            if dist <= limit && best.map(|(old, _)| dist < old).unwrap_or(true) {
                best = Some((dist, tip));
            }
        }
        best.map(|(_, point)| point)
    }

    fn model_under(&self, point: Vec3) -> Option<u64> {
        let contains = |id: u64| {
            self.doc
                .object(id)
                .and_then(Document::display_bounds)
                .is_some_and(|(min, max)| {
                    point.x >= min.x - 1.5
                        && point.x <= max.x + 1.5
                        && point.y >= min.y - 1.5
                        && point.y <= max.y + 1.5
                        && point.z >= min.z - 1.0
                        && point.z <= max.z + 1.5
                })
        };
        if let Some(id) = self.doc.edit_target()
            && contains(id)
        {
            return Some(id);
        }
        self.doc
            .objects
            .iter()
            .find(|obj| contains(obj.id))
            .map(|obj| obj.id)
    }

    fn plant_mark(&mut self, point: Vec3) {
        let Some(id) = self.model_under(point) else {
            self.status = "Island mark not on a model".into();
            return;
        };
        let result = self.doc.add_support_at(point, id);
        self.report_tip(result);
        if matches!(result, crate::scene::AddTip::Added(_)) {
            self.status = "Tip added on the island".into();
        }
    }

    /// A click of the Line or Area tool: the first sets the start, the
    /// second places the tips.
    fn draw_supports(&mut self, at: [f32; 2], aspect: f32) {
        if self.drawing_fins() {
            self.draw_fin(at, aspect);
            return;
        }
        let Some(anchor) = self.support_anchor.take() else {
            self.support_anchor = Some(at);
            self.status = if self.support_draw == SupportDraw::Line {
                touch::words("Click the line's end · Esc to restart")
            } else {
                touch::words("Click the opposite corner · Esc to restart")
            };
            return;
        };
        let spacing = self.support_spacing_mm.max(0.5);
        // Rays through the view a few pixels apart, each to the surface it
        // shows; the frame is about a thousand pixels across.
        let hit = |p: [f32; 2]| {
            let (origin, dir) = self.camera.ray(p[0], p[1], aspect);
            self.visible_hit(origin, dir)
        };
        let mut chosen: Vec<(Vec3, u64)> = Vec::new();
        let mut skipped_walls = 0usize;
        if self.support_draw == SupportDraw::Line {
            let span =
                ((at[0] - anchor[0]).hypot(at[1] - anchor[1]) * 400.0).clamp(2.0, 600.0) as usize;
            let mut last: Option<Vec3> = None;
            let mut run = 0.0f32;
            for k in 0..=span {
                let t = k as f32 / span as f32;
                let p = [
                    anchor[0] + (at[0] - anchor[0]) * t,
                    anchor[1] + (at[1] - anchor[1]) * t,
                ];
                let Some((id, point, normal)) = hit(p) else {
                    last = None;
                    continue;
                };
                if normal.z >= crate::scene::UP_FACING {
                    last = None;
                    continue;
                }
                match last {
                    Some(prev) => run += point.distance(prev),
                    None => run = spacing,
                }
                last = Some(point);
                if run >= spacing {
                    chosen.push((point, id));
                    run = 0.0;
                }
            }
        } else {
            let (x0, x1) = (anchor[0].min(at[0]), anchor[0].max(at[0]));
            let (y0, y1) = (anchor[1].min(at[1]), anchor[1].max(at[1]));
            let nx = (((x1 - x0) * 250.0) as usize).clamp(1, 160);
            let ny = (((y1 - y0) * 250.0) as usize).clamp(1, 160);
            for j in 0..=ny {
                for i in 0..=nx {
                    let p = [
                        x0 + (x1 - x0) * i as f32 / nx as f32,
                        y0 + (y1 - y0) * j as f32 / ny as f32,
                    ];
                    let Some((id, point, normal)) = hit(p) else {
                        continue;
                    };
                    // Undersides only: an area of tips on a wall would scar it.
                    if normal.z > -0.25 {
                        skipped_walls += 1;
                        continue;
                    }
                    if chosen.iter().all(|(q, _)| q.distance(point) >= spacing) {
                        chosen.push((point, id));
                    }
                }
            }
        }
        if chosen.is_empty() {
            self.status = if self.support_draw == SupportDraw::Line {
                "No underside under that line".into()
            } else if skipped_walls > 0 {
                "Only walls and tops in that box · orbit underneath".into()
            } else {
                "No model in that box".into()
            };
            return;
        }
        let (placed, skipped) = self.doc.add_supports_at(&chosen);
        self.invalidate_slice();
        let mut owners: Vec<u64> = chosen.iter().map(|c| c.1).collect();
        owners.sort_unstable();
        owners.dedup();
        self.status = format!(
            "Placed {} {:.1} mm apart{}",
            plural(placed, "tip", "tips"),
            spacing,
            if skipped > 0 {
                format!(" · {skipped} skipped on upward faces")
            } else {
                String::new()
            },
        );
        // Big forests are routed away from the window; the count of tips
        // with no way down follows when they are.
        self.route_check = Some(RouteCheck {
            owners,
            tip: None,
            status: self.status.clone(),
        });
        self.finish_route_check();
    }

    /// Finishes a status line waiting for routed forests, once they are in.
    fn finish_route_check(&mut self) {
        let Some(check) = &self.route_check else {
            return;
        };
        if self.status != check.status {
            self.route_check = None;
            return;
        }
        if !check.owners.iter().all(|&id| self.doc.routes_ready(id)) {
            return;
        }
        let Some(check) = self.route_check.take() else {
            return;
        };
        match check.tip {
            Some(tip) => {
                let failed = check
                    .owners
                    .iter()
                    .any(|&id| self.doc.failed_tips_of(id).contains(&tip));
                if failed {
                    self.status = "Tip placed · no way down (red) · move it or press Delete".into();
                }
            }
            None => {
                let failed: usize = check
                    .owners
                    .iter()
                    .map(|&id| self.doc.failed_tips_of(id).len())
                    .sum();
                if failed > 0 {
                    self.status = format!("{} · {failed} with no way down (red)", check.status);
                }
            }
        }
    }

    fn report_tip(&mut self, result: crate::scene::AddTip) {
        use crate::scene::AddTip;
        match result {
            AddTip::Added(id) => {
                self.invalidate_slice();
                self.status = format!("Placed a {} tip", self.doc.tip_size.label().to_lowercase());
                // Whether it has a way down shows once its forest is routed.
                if let Some(owner) = self
                    .doc
                    .supports
                    .iter()
                    .find(|s| s.id == id)
                    .map(|s| s.object_id)
                {
                    self.route_check = Some(RouteCheck {
                        owners: vec![owner],
                        tip: Some(id),
                        status: self.status.clone(),
                    });
                    self.finish_route_check();
                }
            }
            AddTip::FacesUp => {
                self.status = "Surface faces up · tips need an underside".into();
            }
            AddTip::Missed => {
                self.status = "No model surface there".into();
            }
        }
    }

    /// About 10 screen pixels converted to millimetres at `depth`.
    fn pick_radius_mm(&self, rect: egui::Rect, depth: f32) -> f32 {
        let d = if self.camera.ortho {
            self.camera.distance
        } else {
            depth.max(1.0)
        };
        let world_h = 2.0 * d * 20.0_f32.to_radians().tan();
        let mm_per_px = world_h / rect.height().max(1.0);
        (10.0 * mm_per_px).clamp(0.5, 2.5)
    }

    /// Pick radius and depth ceiling for a ray through `rect`: anything
    /// behind the front model surface is ignored.
    fn tip_pick_bounds(
        &self,
        rect: egui::Rect,
        origin: Vec3,
        dir: Vec3,
        hit: Option<(u64, Vec3, Vec3)>,
    ) -> (f32, f32) {
        match hit {
            Some((_, point, _)) => {
                let hit_t = (point - origin).dot(dir).max(0.0);
                (self.pick_radius_mm(rect, hit_t), hit_t + 0.5)
            }
            None => (self.pick_radius_mm(rect, self.camera.distance), f32::MAX),
        }
    }

    fn pointer_ray(&self, response: &egui::Response) -> Option<(Vec3, Vec3)> {
        let pointer = response.interact_pointer_pos()?;
        let rel_x = (pointer.x - response.rect.left()) / response.rect.width().max(1.0);
        let rel_y = (pointer.y - response.rect.top()) / response.rect.height().max(1.0);
        let aspect = (response.rect.width() / response.rect.height().max(1.0)).clamp(0.2, 5.0);
        Some(self.camera.ray(rel_x, rel_y, aspect))
    }

    fn drag_support(&mut self, response: &egui::Response) {
        let Some((origin, dir)) = self.pointer_ray(response) else {
            return;
        };
        if self.erase_supports {
            if response.drag_started() {
                self.gesture = true;
            }
            self.erase_at(response.rect, origin, dir, !self.stroke_saved);
            return;
        }
        if response.drag_started() && !self.gesture && !self.support_orbit {
            self.press_shift = false;
            // Pick with the point where the button went down, not where the
            // drag threshold was crossed.
            let (o, d) = self.press_ray(response).unwrap_or((origin, dir));
            let hit = self.visible_hit(o, d);
            let (pick_r, max_t) = self.tip_pick_bounds(response.rect, o, d, hit);
            let base_pick_r = (pick_r * 1.4).max(1.8);
            let base_max_t = if max_t.is_finite() {
                max_t + 1.8
            } else {
                f32::MAX
            };
            let sel_set = self.selected_support_set();
            if let Some(id) =
                self.doc
                    .support_base_near_ray(&sel_set, o, d, base_pick_r, base_max_t)
            {
                self.doc.selection = Selection::Support(id);
                self.selected_supports.insert(id);
                self.dragging_base = Some(id);
                self.drag_undo_armed = false;
                self.gesture = true;
                self.status = "Moving base".into();
            } else if let Some(id) = self.doc.support_near_ray(o, d, pick_r, max_t) {
                if !self.selected_supports.contains(&id) {
                    self.selected_supports.clear();
                    self.selected_supports.insert(id);
                }
                self.doc.selection = Selection::Support(id);
                self.dragging_base = None;
                self.drag_undo_armed = false;
                self.gesture = true;
                self.status = "Sliding tip".into();
            } else {
                self.support_orbit = true;
            }
        }
        if self.support_orbit {
            self.orbit(response.drag_delta());
            return;
        }
        if !self.gesture {
            return;
        }
        if let Some(id) = self.dragging_base {
            let Some(target) = self.base_target(id, origin, dir) else {
                return;
            };
            if !self.drag_undo_armed {
                self.doc.remember_supports();
                self.drag_undo_armed = true;
            }
            if self.doc.relocate_support_base(id, target) {
                self.invalidate_slice();
            }
            return;
        }
        let Selection::Support(id) = self.doc.selection else {
            return;
        };
        let Some((hit_id, point, normal)) = self.visible_hit(origin, dir) else {
            return;
        };
        let owner = self
            .doc
            .supports
            .iter()
            .find(|s| s.id == id)
            .map(|s| s.object_id);
        if owner == Some(hit_id) && normal.z < crate::scene::UP_FACING {
            if !self.drag_undo_armed {
                self.doc.remember_supports();
                self.drag_undo_armed = true;
            }
            if self.doc.relocate_support_hit(id, point, normal) {
                self.invalidate_slice();
            }
        }
    }

    /// A click with the Text or SVG tool: on text or a drawing, pick it to
    /// edit; on a model, put new text (or the open drawing) there; on
    /// nothing, let go of the selection.
    fn click_text(&mut self, origin: Vec3, dir: Vec3) {
        let Some((id, point, normal)) = self.visible_hit(origin, dir) else {
            self.doc.selection = Selection::None;
            self.picked.clear();
            self.touch_view();
            return;
        };
        if let Some(label) = self.doc.object(id).and_then(|o| o.label.as_deref()) {
            let art = label.art.is_some();
            self.doc.selection = Selection::Object(id);
            self.tool = if art { Tool::Svg } else { Tool::Text };
            self.view = View::Design;
            self.picked.clear();
            self.touch_view();
            self.status = if art {
                "Drawing selected".into()
            } else {
                "Text selected".into()
            };
            return;
        }
        let (template, engrave) = if self.tool == Tool::Svg {
            match &self.art_template {
                Some(template) => (template.clone(), self.art_engrave),
                None => {
                    self.status = "No SVG open".into();
                    return;
                }
            }
        } else {
            (self.text_template.clone(), self.text_engrave)
        };
        match self
            .doc
            .add_label(id, point, normal, self.camera.up(), &template, engrave)
        {
            Ok((_, notes)) => {
                self.picked.clear();
                self.invalidate_slice();
                self.text_note = relief_note(&template, &notes);
                let what = if template.art.is_some() {
                    "drawing"
                } else {
                    "text"
                };
                self.status = if engrave {
                    format!("Sunk {what} into the model")
                } else {
                    format!("Raised {what} on the model")
                };
            }
            Err(err) => self.status = err,
        }
    }

    /// Drags the selected text over its model. A drag that starts anywhere
    /// else turns the view.
    fn drag_label(&mut self, response: &egui::Response) {
        let Some((origin, dir)) = self.pointer_ray(response) else {
            return;
        };
        let Selection::Object(selected) = self.doc.selection else {
            self.orbit(response.drag_delta());
            return;
        };
        if response.drag_started() && !self.text_dragging && !self.support_orbit {
            let (o, d) = self.press_ray(response).unwrap_or((origin, dir));
            // A press between the strokes of a letter still grabs the text.
            let host = self.doc.object(selected).and_then(|obj| obj.label_host());
            let near = self
                .doc
                .object(selected)
                .and_then(Document::display_bounds)
                .map(|(min, max)| (min - Vec3::splat(1.0), max + Vec3::splat(1.0)));
            let on_text = host.is_some()
                && self.visible_hit(o, d).is_some_and(|(id, point, _)| {
                    id == selected
                        || (Some(id) == host
                            && near.is_some_and(|(lo, hi)| {
                                point.cmpge(lo).all() && point.cmple(hi).all()
                            }))
                });
            if on_text {
                self.text_dragging = true;
                self.text_armed = false;
                self.status = "Sliding text".into();
            } else {
                self.support_orbit = true;
            }
        }
        if !self.text_dragging {
            self.orbit(response.drag_delta());
            return;
        }
        let Some(host) = self.doc.object(selected).and_then(|o| o.label_host()) else {
            return;
        };
        let Some(host_obj) = self.doc.object(host) else {
            return;
        };
        let (_, surface) = self.doc.shape(host_obj);
        let Some(hit) = surface.raycast(origin, dir, f32::MAX) else {
            return;
        };
        let normal = if hit.normal.dot(dir) > 0.0 {
            -hit.normal
        } else {
            hit.normal
        };
        let undo = !self.text_armed;
        match self.doc.slide_label(selected, hit.point, normal, undo) {
            Ok(notes) => {
                self.text_armed = true;
                self.text_note = notes.message();
                self.invalidate_slice();
            }
            Err(err) => self.status = err,
        }
    }

    fn orbit(&mut self, d: egui::Vec2) {
        // Dragging right turns the plate to the right, the same way a
        // grabbed model moves in Chitubox.
        self.camera.yaw -= d.x * 0.4;
        self.camera.pitch = (self.camera.pitch + d.y * 0.3).clamp(-80.0, 89.0);
        self.part_menu = None;
    }

    fn press_ray(&self, response: &egui::Response) -> Option<(Vec3, Vec3)> {
        let pointer = response.ctx.input(|i| i.pointer.press_origin())?;
        Some(self.ray_at(response, pointer))
    }

    fn ray_at(&self, response: &egui::Response, pointer: egui::Pos2) -> (Vec3, Vec3) {
        let rel_x = (pointer.x - response.rect.left()) / response.rect.width().max(1.0);
        let rel_y = (pointer.y - response.rect.top()) / response.rect.height().max(1.0);
        let aspect = (response.rect.width() / response.rect.height().max(1.0)).clamp(0.2, 5.0);
        self.camera.ray(rel_x, rel_y, aspect)
    }

    fn erase_at(&mut self, rect: egui::Rect, origin: Vec3, dir: Vec3, record_undo: bool) {
        let hit = self.visible_hit(origin, dir);
        let (pick_r, max_t) = self.tip_pick_bounds(rect, origin, dir, hit);
        let object_id = self.doc.edit_target().or_else(|| hit.map(|(id, _, _)| id));
        let Some(object_id) = object_id else {
            self.status = "No model selected".into();
            return;
        };
        let Some(point) = self.erase_point(origin, dir, hit, pick_r, max_t) else {
            return;
        };
        let limit = self.erase_mm.max(0.0);
        let pending = self
            .doc
            .supports
            .iter()
            .filter(|support| {
                support.object_id == object_id
                    && (self.doc.support_world(support).0 - point).length() <= limit
            })
            .count();
        if pending == 0 {
            return;
        }
        if record_undo {
            self.doc.remember_supports();
            self.stroke_saved = true;
            self.stroke_erased = 0;
        }
        let tips = |doc: &Document| doc.supports.iter().filter(|s| s.fin == 0).count();
        let before = tips(&self.doc);
        let removed = self
            .doc
            .erase_supports_near(object_id, point, self.erase_mm);
        if removed > 0 {
            self.invalidate_slice();
            // One stroke is one count, however many steps it came in.
            let gone = before - tips(&self.doc);
            self.stroke_erased += gone;
            self.status = if self.stroke_erased == 0 {
                "Trimmed a fin".into()
            } else {
                format!("Removed {}", plural(self.stroke_erased, "tip", "tips"))
            };
        }
    }

    /// The tip a ray passes close to, or else the drawn fin whose wall it
    /// meets.
    fn support_under(&self, origin: Vec3, dir: Vec3, pick_r: f32, max_t: f32) -> Option<u64> {
        self.doc
            .support_near_ray(origin, dir, pick_r, max_t)
            .or_else(|| self.doc.fin_near_ray(origin, dir, max_t))
    }

    /// Where the eraser rubs: along the top of a fin whose wall it is on,
    /// else on the model, else at the tip it is near.
    fn erase_point(
        &self,
        origin: Vec3,
        dir: Vec3,
        hit: Option<(u64, Vec3, Vec3)>,
        pick_r: f32,
        max_t: f32,
    ) -> Option<Vec3> {
        let at = |id: u64| {
            let s = self.doc.supports.iter().find(|s| s.id == id)?;
            Some(self.doc.support_world(s).0)
        };
        let fin = self.doc.fin_near_ray(origin, dir, max_t);
        fin.and_then(at)
            .or_else(|| hit.map(|(_, point, _)| point))
            .or_else(|| {
                let reach = self.erase_mm.max(pick_r);
                at(self.doc.support_near_ray(origin, dir, reach, max_t)?)
            })
    }

    fn view_clip(&self) -> Option<(f32, f32)> {
        if !self.plate_view.section {
            return None;
        }
        let mut lo = self.plate_view.section_lo;
        let mut hi = self.plate_view.section_z;
        if lo > hi {
            std::mem::swap(&mut lo, &mut hi);
        }
        // A cut at the very top or bottom of the models hides nothing, but
        // clipping exactly at a flat face would eat holes into it.
        if let Some((min_z, max_z)) = self.model_z_span() {
            if hi >= max_z - 0.01 {
                hi = f32::MAX;
            }
            if lo <= min_z + 0.01 {
                lo = f32::MIN;
            }
        }
        Some((lo, hi))
    }

    fn hole_ghost(&self, response: &egui::Response) -> Vec<f32> {
        if self.tool != Tool::Drain {
            return Vec::new();
        }
        let Some(pos) = response.hover_pos() else {
            return Vec::new();
        };
        let rect = response.rect;
        let rel_x = (pos.x - rect.left()) / rect.width().max(1.0);
        let rel_y = (pos.y - rect.top()) / rect.height().max(1.0);
        let aspect = (rect.width() / rect.height().max(1.0)).clamp(0.2, 5.0);
        let (origin, dir) = self.camera.ray(rel_x, rel_y, aspect);
        let Some((_, point, normal)) = self.visible_hit(origin, dir) else {
            return Vec::new();
        };
        let axis = self.doc.hole_axis(normal, dir);
        let (outer, inner, extend, depth) = self.doc.hole_dims();
        let mesh = crate::supports::hole_mesh(point, axis, outer, inner, extend, depth);
        viewport::colored_tris(&mesh, [0.95, 0.72, 0.20])
    }

    /// What a click would do, drawn under the pointer: the tip it would
    /// place, the tip it would pick, or the eraser.
    fn support_ghost(&self, response: &egui::Response) -> Vec<f32> {
        if self.gesture || self.support_orbit || self.view != View::Prepare {
            return Vec::new();
        }
        let Some(pos) = response.hover_pos() else {
            return Vec::new();
        };
        let (origin, dir) = self.ray_at(response, pos);
        let hit = self.visible_hit(origin, dir);
        let (pick_r, max_t) = self.tip_pick_bounds(response.rect, origin, dir, hit);
        let style_of = |id: u64| {
            self.doc
                .object(id)
                .map(|obj| obj.support.style)
                .unwrap_or(self.doc.style)
        };
        if self.erase_supports {
            let Some(point) = self.erase_point(origin, dir, hit, pick_r, max_t) else {
                return Vec::new();
            };
            let ball = crate::shapes::uv_sphere(point.to_array(), self.erase_mm.max(0.2), 10, 20);
            return viewport::colored_tris(&ball, [0.95, 0.30, 0.25]);
        }
        if self.drawing_fins() {
            return self.fin_dot(response, pick_r);
        }
        let sel_set = self.selected_support_set();
        if let Some(id) = self
            .doc
            .support_base_near_ray(&sel_set, origin, dir, pick_r * 1.4, max_t)
            && let Some(support) = self.doc.supports.iter().find(|s| s.id == id)
            && let Some(base) = self.doc.support_base_world(support)
        {
            let r = (style_of(support.object_id).trunk_mm * 1.1).clamp(0.9, 2.0);
            let ball = crate::shapes::uv_sphere(base.to_array(), r, 10, 20);
            return viewport::colored_tris(&ball, [0.40, 0.96, 1.0]);
        }
        if let Some(id) = self.support_under(origin, dir, pick_r, max_t)
            && let Some(support) = self.doc.supports.iter().find(|s| s.id == id)
        {
            if support.fin > 0 {
                return self.fin_lit(id);
            }
            let (at, normal) = self.doc.support_world(support);
            let mut big = style_of(support.object_id);
            big.contact_mm *= 1.5;
            big.tip_upper_mm *= 1.3;
            big.tip_lower_mm *= 1.3;
            let mesh = crate::supports::tip_preview(at, normal, support.tip, &big);
            return viewport::colored_tris(&mesh, [1.0, 0.92, 0.62]);
        }
        if let Some(point) = self.island_near(origin, dir, pick_r, max_t) {
            let style = self
                .model_under(point)
                .map(style_of)
                .unwrap_or(self.doc.style);
            let mesh = crate::supports::tip_preview(point, -Vec3::Z, self.doc.tip_size, &style);
            return viewport::colored_tris(&mesh, [0.98, 0.55, 0.30]);
        }
        let Some((id, point, normal)) = hit else {
            return Vec::new();
        };
        if normal.z >= crate::scene::UP_FACING {
            let r = (pick_r * 0.35).clamp(0.3, 1.0);
            let dot = crate::shapes::uv_sphere(point.to_array(), r, 6, 12);
            return viewport::colored_tris(&dot, [0.85, 0.25, 0.22]);
        }
        let mesh = crate::supports::tip_preview(point, normal, self.doc.tip_size, &style_of(id));
        viewport::colored_tris(&mesh, [0.98, 0.72, 0.32])
    }

    fn visible_hit(&self, origin: Vec3, dir: Vec3) -> Option<(u64, Vec3, Vec3)> {
        self.doc
            .raycast_visible(origin, dir, &self.hidden_models, self.view_clip())
    }

    fn show_help(&mut self, ctx: &egui::Context) {
        if !self.help_open {
            return;
        }
        let mut open = true;
        touch::window(ctx, egui::Window::new("How to print")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(460.0), true)
.show(ctx, |ui| {
                ui.strong("Steps");
                for step in [
                    if touch::on() {
                        "1. Open a model"
                    } else {
                        "1. Open or drop a model"
                    },
                    "2. Pick the printer and resin · times come from published tables",
                    "3. Print models solid · hollowing is at your own risk and needs a drain hole near the bottom",
                    "4. Floating parts and steep undersides: add supports",
                    "5. Slice and save, or send to a networked printer",
                ] {
                    ui.label(step);
                }
                ui.weak("Plates (.amber) keep models, supports and holes · not a print file");
                ui.separator();
                if touch::on() {
                    ui.strong("Touch");
                    help_rows(
                        ui,
                        "help-touch",
                        &[
                            ("Drag beside the models", "Turn the view"),
                            ("Two fingers", "Slide, spread to zoom, twist to turn"),
                            ("Drag a model", "Move it"),
                            ("Press and hold a model", "Model menu"),
                            ("Drag a setting sideways", "Change it · up and down scrolls"),
                        ],
                    );
                    ui.strong("Supports by hand");
                    help_rows(
                        ui,
                        "help-aim",
                        &[
                            ("Turn, slide or tap the model", "Put a place under the crosshair"),
                            ("Add tip", "Place a tip there"),
                            ("Move, Move base", "Slide the view and it follows · Set down"),
                            ("Next", "Go to the next place that needs a tip"),
                            ("Pick", "Choose several, to delete or resize together"),
                            ("Trunks", "Hide the trunks to see the model"),
                        ],
                    );
                }
                // A phone has neither a mouse nor keys.
                if !self.touch.compact {
                ui.strong("Plate");
                help_rows(
                    ui,
                    "help-plate",
                    &[
                        ("Right-drag", "Orbit, also under the bed"),
                        ("Shift-drag, middle-drag", "Pan"),
                        ("Scroll", "Zoom toward the pointer"),
                        ("Ctrl-click, Shift-click", "Add or remove a model from selection"),
                        ("Ctrl-drag", "Pick the models in a box · Shift adds"),
                        ("Right-click a model", "Model menu"),
                        ("Arrows", "Nudge selected 1 mm · Shift: 0.1 mm"),
                        ("F", "Fit the view"),
                        ("Alt+1 .. Alt+7", "Camera views: Iso, Top, Bottom, Front, Back, Left, Right"),
                        ("Section bar", "Top and bottom cuts of the view (Prepare)"),
                        (
                            "Red marks",
                            "Islands from the last slice · click with Support",
                        ),
                    ],
                );
                ui.strong("Support tool");
                help_rows(
                    ui,
                    "help-support",
                    &[
                        ("Click an underside", "Place a tip"),
                        ("Drag a tip", "Slide it"),
                        ("Right-click a tip", "Remove it"),
                        ("1  2  3", "Fine, normal, strong tips"),
                        ("E", "Eraser"),
                        ("N", "Next tip with no way down"),
                        ("Esc", "Deselect"),
                    ],
                );
                ui.strong("Keys");
                help_rows(
                    ui,
                    "help-keys",
                    &[
                        ("Ctrl+O", "Open"),
                        ("Ctrl+S", "Save print file"),
                        ("Ctrl+Shift+S", "Save plate"),
                        ("Ctrl+Enter", "Slice"),
                        ("Ctrl+Z", "Undo"),
                        ("Ctrl+Shift+Z, Ctrl+Y", "Redo"),
                        ("Ctrl+A", "Select all models"),
                        ("Ctrl+Shift+A, Esc", "Deselect / Select tool"),
                        ("Ctrl+D", "Duplicate selected"),
                        ("R / Shift+R", "Rotate selected ±90° around Z"),
                        ("H / Shift+H", "Hide selected / Show all"),
                        ("Delete", "Remove selected"),
                        ("Arrows, PgUp/PgDn", "Step 1 or 10 layers (layer view)"),
                        ("Home / End", "First / last layer (layer view)"),
                        ("F1", "This page"),
                    ],
                );
                }
                ui.separator();
                ui.label("Amber is free. If it saves you a print, you can buy Tyler a coffee.");
                let coffee = egui::Button::new(
                    egui::RichText::new("Buy me a coffee")
                        .color(egui::Color32::BLACK)
                        .strong(),
                )
                .fill(egui::Color32::from_rgb(255, 221, 0));
                if ui.add(coffee).clicked() {
                    ui.ctx().open_url(egui::OpenUrl::new_tab(
                        "https://buymeacoffee.com/krickatthedisco",
                    ));
                }
                ui.separator();
                let makers: HashSet<&str> = catalog::PRINTERS.iter().map(|p| p.vendor).collect();
                ui.label(format!(
                    "Amber {}  ·  {} printers from {} makers  ·  {} resins",
                    crate::VERSION,
                    catalog::all().len(),
                    makers.len(),
                    resins::all_resins().count()
                ));
            });
        self.help_open = open;
    }

    /// Android's Back closes the window on top, if one is open.
    fn close_window(&mut self) -> bool {
        let open = self.licenses_open
            || self.exposure_test.open
            || self.printers.open
            || self.yours.is_open()
            || self.updates.close();
        self.licenses_open = false;
        self.exposure_test.open = false;
        self.printers.open = false;
        self.yours.close();
        open
    }

    /// Writes a size in millimetres the way a person would read it: whole
    /// numbers from ten up, one decimal from one up, and two significant
    /// digits below that.
    fn fmt_mm(size: f32) -> String {
        if size >= 10.0 {
            format!("{size:.0}")
        } else if size >= 1.0 {
            format!("{size:.1}")
        } else if size.abs() < f32::EPSILON {
            format!("{size:.2}")
        } else {
            let shift = size.abs().log10().floor() as i32;
            let decimals = (1 - shift).max(0) as usize;
            format!("{size:.decimals$}")
        }
    }

    /// Asks which unit a tiny model is in, and reads it again at that scale.
    fn show_unit_question(&mut self, ctx: &egui::Context) {
        let Some(front) = self.unit_questions.front() else {
            return;
        };
        let path = front.path.clone();
        let size = front.size;
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| path.display().to_string());
        let choices: [(&str, f32); 4] = [
            ("Metres", 1000.0),
            ("Inches", 25.4),
            ("Centimetres", 10.0),
            ("Keep as millimetres", 1.0),
        ];
        let longest = size[0].max(size[1]).max(size[2]);
        let likeliest = [25.4f32, 10.0, 1000.0]
            .into_iter()
            .find(|factor| longest * factor >= 10.0)
            .unwrap_or(1000.0);
        let mut ordered: Vec<(&str, f32)> = choices
            .iter()
            .filter(|(_, factor)| *factor == likeliest)
            .map(|(name, factor)| (*name, *factor))
            .collect();
        ordered.extend(
            choices
                .iter()
                .filter(|(_, factor)| *factor != likeliest)
                .map(|(name, factor)| (*name, *factor)),
        );
        let mut chosen: Option<f32> = None;
        touch::window(
            ctx,
            egui::Window::new("Very small model")
                .collapsible(false)
                .resizable(false)
                .default_width(360.0)
                .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO),
            true,
        )
        .show(ctx, |ui| {
            ui.label(format!(
                "{name} is only {} × {} × {} mm · it may be in another unit",
                Self::fmt_mm(size[0]),
                Self::fmt_mm(size[1]),
                Self::fmt_mm(size[2])
            ));
            for (label, factor) in &ordered {
                let mut button = egui::Button::new(format!(
                    "{label} · {} × {} × {} mm",
                    Self::fmt_mm(size[0] * factor),
                    Self::fmt_mm(size[1] * factor),
                    Self::fmt_mm(size[2] * factor)
                ));
                if *factor == likeliest {
                    button = button.fill(egui::Color32::from_rgb(224, 122, 47));
                }
                if ui.add_sized([ui.available_width(), 30.0], button).clicked() {
                    chosen = Some(*factor);
                }
            }
        });
        if let Some(factor) = chosen
            && let Some(question) = self.unit_questions.pop_front()
        {
            let UnitQuestion { path, .. } = question;
            let target = path.clone();
            let worker =
                std::thread::spawn(move || crate::mesh::load_meshes_scaled(&target, factor));
            self.status = format!("Opening {}…", path.display());
            self.importing.push_back((path, worker, true));
        }
    }

    /// Amber's license and those of the libraries and fonts built into it.
    fn show_licenses(&mut self, ctx: &egui::Context) {
        if !self.licenses_open {
            return;
        }
        static LINES: std::sync::OnceLock<Vec<&'static str>> = std::sync::OnceLock::new();
        let lines = LINES.get_or_init(|| crate::LICENSES.lines().collect());
        let mut open = true;
        touch::window(
            ctx,
            egui::Window::new("Licenses")
                .open(&mut open)
                .collapsible(false)
                .resizable(true)
                .default_size([640.0, 540.0]),
            false,
        )
        .show(ctx, |ui| {
            ui.label("Amber: MIT License · notices for the bundled libraries and fonts");
            if ui.button("Copy all").clicked() {
                ui.ctx().copy_text(crate::LICENSES.to_string());
            }
            ui.separator();
            let row = ui.text_style_height(&egui::TextStyle::Monospace);
            egui::ScrollArea::both().auto_shrink(false).show_rows(
                ui,
                row,
                lines.len(),
                |ui, range| {
                    for line in &lines[range] {
                        ui.add(egui::Label::new(egui::RichText::new(*line).monospace()).extend());
                    }
                },
            );
        });
        self.licenses_open = open;
    }

    fn show_part_menu(&mut self, ctx: &egui::Context) {
        let Some(pos) = self.part_menu else {
            return;
        };
        let Some(id) = self.doc.edit_target() else {
            self.part_menu = None;
            return;
        };
        let name = self
            .doc
            .object(id)
            .map(|obj| obj.name.clone())
            .unwrap_or_else(|| "Model".into());
        let mut close = false;
        let mut menu_rect = egui::Rect::NOTHING;
        egui::Area::new(egui::Id::unique("amber_part_menu"))
            .order(egui::Order::Foreground)
            .fixed_pos(pos)
            .show(ctx, |ui| {
                let frame = egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_min_width(220.0);
                    ui.label(egui::RichText::new(name).strong());
                    ui.separator();
                    // A small screen is shorter than the whole menu.
                    let tall = ctx.content_rect().height() - 60.0;
                    egui::ScrollArea::vertical()
                        .max_height(tall)
                        .show(ui, |ui| close |= self.part_menu_buttons(ui, id));
                });
                menu_rect = frame.response.rect;
            });
        let outside = ctx.input(|i| {
            i.key_pressed(egui::Key::Escape)
                || (i.pointer.any_click()
                    && i.pointer
                        .interact_pos()
                        .is_some_and(|p| !menu_rect.contains(p)))
        });
        if outside && !self.part_menu_fresh {
            close = true;
        }
        self.part_menu_fresh = false;
        if close {
            self.part_menu = None;
        }
    }

    fn part_menu_buttons(&mut self, ui: &mut egui::Ui, id: u64) -> bool {
        let mut close = false;
        let click = |ui: &mut egui::Ui, label: &str| ui.button(label).clicked();
        if let Some(art) = self
            .doc
            .object(id)
            .and_then(|o| o.label.as_deref())
            .map(|l| l.art.is_some())
        {
            if click(ui, if art { "Edit drawing" } else { "Edit text" }) {
                self.tool = if art { Tool::Svg } else { Tool::Text };
                self.view = View::Design;
                self.doc.selection = Selection::Object(id);
                close = true;
            }
            let host = self.doc.owner(id);
            if host != id && click(ui, "Select host model") {
                self.doc.selection = Selection::Object(host);
                self.picked.clear();
                self.picked.insert(host);
                close = true;
            }
            if click(ui, if art { "Delete drawing" } else { "Delete text" }) {
                self.doc.selection = Selection::Object(id);
                self.doc.delete_selection();
                self.invalidate_slice();
                self.status = if art {
                    "Drawing deleted".into()
                } else {
                    "Text deleted".into()
                };
                close = true;
            }
            return close;
        }
        if click(ui, "Drop to bed") {
            self.doc.push_xform_undo(id);
            self.doc.drop_object(id);
            self.invalidate_slice();
            close = true;
        }
        if click(ui, "Center on plate") {
            self.doc.push_xform_undo(id);
            self.doc
                .center_on_plate(id, self.machine.size_x, self.machine.size_y);
            self.invalidate_slice();
            close = true;
        }
        // The models picked with this one, or just this one.
        let mut picked = self.picked_ids();
        if !picked.contains(&id) {
            picked = vec![id];
        }
        let arrange = if picked.len() > 1 {
            "Arrange selected"
        } else if self.doc.is_aside(id) {
            "Put on the plate"
        } else {
            "Move to free space"
        };
        if ui.button(arrange).on_hover_text(ARRANGE_HINT).clicked() {
            self.arrange_models(&picked);
            close = true;
        }
        if !picked.iter().all(|&p| self.doc.is_aside(p))
            && ui.button("Set aside").on_hover_text(ASIDE_HINT).clicked()
        {
            self.set_models_aside(&picked);
            close = true;
        }
        // Each other plate by name: a submenu would close with this popup.
        let mut target = None;
        for j in 0..self.plates.len() {
            if j != self.active_plate
                && ui
                    .button(format!("Move to {}", self.plates[j].name))
                    .clicked()
            {
                target = Some(Some(j));
            }
        }
        if ui
            .button("Move to a new plate")
            .on_hover_text("Starts another plate in this project with the selected models · each plate slices and exports on its own")
            .clicked()
        {
            target = Some(None);
        }
        if let Some(target) = target {
            self.move_to_plate(&picked, target);
            close = true;
        }
        if ui
            .button("Auto orient")
            .on_hover_text(ORIENT_HINT)
            .clicked()
        {
            self.orient_for_supports(id);
            close = true;
        }
        if click(ui, "Largest face down") {
            self.doc.place_on_largest_face(id);
            self.invalidate_slice();
            close = true;
        }
        if click(ui, "Drop to bed") {
            for &pid in &picked {
                self.doc.drop_object(pid);
            }
            self.invalidate_slice();
            close = true;
        }
        if click(ui, "+45° Z") {
            self.turn_many(&picked, 2, 45.0);
            close = true;
        }
        if click(ui, "+90° Z") {
            self.turn_many(&picked, 2, 90.0);
            close = true;
        }
        if click(ui, "−90° Z") {
            self.turn_many(&picked, 2, -90.0);
            close = true;
        }
        if click(ui, "Continuous edge supports") {
            if self.edge_fin_mode {
                let (mut on, mut off) = (Vec::new(), 0);
                for &pid in &picked {
                    if let Some(obj) = self.doc.object(pid) {
                        let mut fin = obj.support.edge_fin;
                        fin.enabled = !fin.enabled;
                        fin.min_angle_deg = self.edge_angle_deg;
                        if !self.doc.set_edge_fin(pid, fin) {
                            continue;
                        }
                        if fin.enabled {
                            on.push(pid);
                        } else {
                            off += 1;
                        }
                    }
                }
                self.invalidate_slice();
                self.status = if on.is_empty() {
                    format!("Edge fins off on {}", plural(off, "model", "models"))
                } else {
                    self.edge_fins_note(&on)
                };
            } else {
                let mut added = 0usize;
                for &pid in &picked {
                    self.doc.selection = Selection::Object(pid);
                    added += self.doc.add_edge_supports(
                        self.edge_spacing_mm,
                        self.edge_angle_deg,
                        TipSize::Fine,
                    );
                }
                self.doc.selection = Selection::Object(id);
                if added > 0 {
                    self.invalidate_slice();
                    self.status = format!("Added {} edge {}", added, plural(added, "tip", "tips"));
                } else {
                    self.status = "No new sharp downward edges found to support".into();
                }
            }
            close = true;
        }
        if click(ui, "Cut in half on Z") {
            let z = self
                .doc
                .object(id)
                .and_then(Document::world_bounds)
                .map(|(min, max)| (min.z + max.z) * 0.5)
                .unwrap_or(self.cut_z);
            self.cut_z = z;
            match self.doc.cut_at_z(id, z, Some(self.plate())) {
                Ok(_) => {
                    self.invalidate_slice();
                    self.status = "Cut in two".into();
                }
                Err(err) => self.status = err.into(),
            }
            close = true;
        }
        if click(ui, "Cut at an angle, with pegs…") {
            self.view = View::Design;
            self.tool = Tool::Cut;
            self.doc.selection = Selection::Object(id);
            close = true;
        }
        if click(ui, "Reset scale to 100%") {
            self.doc.push_xform_undo(id);
            self.doc.keep_floor(id, |obj| obj.scale = Vec3::ONE);
            self.doc.touch_xform();
            self.invalidate_slice();
            close = true;
        }
        ui.separator();
        if click(ui, "Mirror X") {
            self.apply_mirror(id, 0);
            close = true;
        }
        if click(ui, "Mirror Y") {
            self.apply_mirror(id, 1);
            close = true;
        }
        if click(ui, "Mirror Z") {
            self.apply_mirror(id, 2);
            close = true;
        }
        ui.separator();
        let hollow = self.doc.object(id).is_some_and(|obj| obj.hollow);
        let item = ui.button(if hollow { "Make solid" } else { "Hollow" });
        let item = if hollow {
            item
        } else {
            item.on_hover_text(format!("Not recommended · {HOLLOW_RISK}"))
        };
        if item.clicked() {
            self.toggle_hollow(id);
            close = true;
        }
        if ui
            .add_enabled(hollow, egui::Button::new("Drain at the lowest point"))
            .on_hover_text(DRAIN_HINT)
            .on_disabled_hover_text(SOLID_NO_DRAIN)
            .clicked()
        {
            self.drain_models(&[id]);
            close = true;
        }
        if click(ui, "Place holes by clicking") {
            self.tool = Tool::Drain;
            self.view = View::Prepare;
            self.status = touch::words("Click the shell to punch a drain");
            close = true;
        }
        ui.separator();
        if click(ui, "Add supports") {
            self.grow_supports(false);
            close = true;
        }
        if click(ui, "Supports to the bed") {
            self.grow_supports(true);
            close = true;
        }
        let hidden = self.hidden_models.contains(&id);
        if click(
            ui,
            if hidden {
                "Show this model"
            } else {
                "Hide this model"
            },
        ) {
            self.toggle_hidden(id);
            close = true;
        }
        if click(ui, "Cut the view through this model") {
            if let Some((min, max)) = self.doc.object(id).and_then(Document::display_bounds) {
                self.plate_view.section = true;
                self.plate_view.section_lo = min.z;
                self.plate_view.section_z = ((min.z + max.z) * 0.5).clamp(0.0, self.machine.size_z);
                self.cuts_custom = true;
                self.touch_view();
                self.status = "View cut through the model".into();
            }
            close = true;
        }
        if click(ui, "Tips only") {
            self.plate_view.tips_only();
            self.touch_view();
            close = true;
        }
        if click(ui, "Show all pieces") {
            self.plate_view.show_all_pieces();
            self.touch_view();
            close = true;
        }
        if click(ui, "Clear supports") {
            self.clear_selected_supports(false);
            close = true;
        }
        let raft = self.doc.object(id).is_some_and(|obj| obj.support.raft);
        if click(
            ui,
            if raft {
                "Turn raft off"
            } else {
                "Turn raft on"
            },
        ) {
            let targets = self.selected_targets();
            for &tid in &targets {
                if let Some(obj) = self.doc.object_mut(tid) {
                    obj.support.raft = !raft;
                }
            }
            self.doc.sync_defaults_from(id);
            self.doc.touch();
            self.invalidate_slice();
            close = true;
        }
        ui.separator();
        if click(ui, "Split into objects") {
            match self.doc.split_shells(id, false) {
                Ok(n) => {
                    self.picked.clear();
                    self.picked.insert(id);
                    self.invalidate_slice();
                    self.status = format!("Split into {n} objects");
                }
                Err(err) => self.status = err.into(),
            }
            close = true;
        }
        if click(ui, "Split into parts") {
            match self.doc.split_shells(id, true) {
                Ok(n) => {
                    self.picked.clear();
                    self.picked.insert(id);
                    self.invalidate_slice();
                    self.status = format!("Split into {n} parts");
                }
                Err(err) => self.status = err.into(),
            }
            close = true;
        }
        if click(ui, "Assemble selected") {
            let ids = self.picked_ids();
            match self.doc.assemble(&ids) {
                Ok(()) => {
                    self.invalidate_slice();
                    self.status = "Assembled into one object".into();
                }
                Err(err) => self.status = err.into(),
            }
            close = true;
        }
        let negative = self
            .doc
            .object(id)
            .is_some_and(|obj| obj.kind == VolumeKind::Negative);
        if click(
            ui,
            if negative {
                "Use as a part"
            } else {
                "Use as a negative volume"
            },
        ) {
            let kind = if negative {
                VolumeKind::Part
            } else {
                VolumeKind::Negative
            };
            self.doc.set_volume_kind(id, kind);
            self.invalidate_slice();
            self.status = if kind == VolumeKind::Negative {
                "Set as a negative volume".into()
            } else {
                "Set as a part".into()
            };
            close = true;
        }
        let others: Vec<u64> = self
            .picked_ids()
            .into_iter()
            .filter(|other| *other != id)
            .collect();
        let tool = if others.len() == 1 {
            Some(others[0])
        } else {
            None
        };
        let boolean = |app: &mut Self, ui: &mut egui::Ui, label: &str, op: BooleanOp| -> bool {
            if !ui.button(label).clicked() {
                return false;
            }
            let Some(tool_id) = tool else {
                app.status = "Shift-click a second model first".into();
                return true;
            };
            app.run_boolean(id, vec![tool_id], op);
            true
        };
        if boolean(self, ui, "Union with the other selection", BooleanOp::Union) {
            close = true;
        }
        if boolean(
            self,
            ui,
            "Subtract the other selection",
            BooleanOp::Difference,
        ) {
            close = true;
        }
        if boolean(
            self,
            ui,
            "Intersect with the other selection",
            BooleanOp::Intersection,
        ) {
            close = true;
        }
        ui.separator();
        if click(ui, "Arrange on the RERF grid") {
            self.arrange_rerf(id);
            close = true;
        }
        if click(ui, "Duplicate") {
            self.duplicate_selected();
            close = true;
        }
        if click(ui, "Repair") {
            self.repair_model(id);
            close = true;
        }
        if click(ui, "Flip normals") {
            self.doc.flip_normals(id);
            self.invalidate_slice();
            close = true;
        }
        if click(ui, "Delete") {
            self.delete_selected();
            close = true;
        }
        close
    }

    fn click_shift(&mut self, response: &egui::Response) -> bool {
        let shift = self.press_shift
            || response.ctx.input(|i| {
                i.modifiers.shift
                    || i.events.iter().any(|e| {
                        matches!(
                            e,
                            egui::Event::PointerButton {
                                button: egui::PointerButton::Primary,
                                modifiers,
                                ..
                            } if modifiers.shift
                        )
                    })
            });
        self.press_shift = false;
        shift
    }

    fn click_plate(&mut self, response: &egui::Response) {
        let Some(pointer) = response.interact_pointer_pos() else {
            return;
        };
        let rel_x = (pointer.x - response.rect.left()) / response.rect.width().max(1.0);
        let rel_y = (pointer.y - response.rect.top()) / response.rect.height().max(1.0);
        let aspect = (response.rect.width() / response.rect.height().max(1.0)).clamp(0.2, 5.0);
        let (origin, dir) = self.camera.ray(rel_x, rel_y, aspect);
        match self.tool {
            Tool::Support if self.aiming() => self.aim_tap(response),
            Tool::Support => {
                if self.erase_supports {
                    self.erase_at(response.rect, origin, dir, true);
                } else if self.support_draw != SupportDraw::Single {
                    self.draw_supports([rel_x, rel_y], aspect);
                } else {
                    let hit = self.visible_hit(origin, dir);
                    let (pick_r, max_t) = self.tip_pick_bounds(response.rect, origin, dir, hit);
                    let base_pick_r = (pick_r * 1.4).max(1.8);
                    let base_max_t = if max_t.is_finite() {
                        max_t + 1.8
                    } else {
                        f32::MAX
                    };
                    let shift = self.click_shift(response);
                    let sel_set = self.selected_support_set();
                    let picked_tip = self
                        .doc
                        .support_near_ray(origin, dir, pick_r, max_t)
                        .or_else(|| {
                            self.doc.support_base_near_ray(
                                &sel_set,
                                origin,
                                dir,
                                base_pick_r,
                                base_max_t,
                            )
                        })
                        .or_else(|| self.doc.fin_near_ray(origin, dir, max_t));
                    if let Some(id) = picked_tip {
                        let owner = self
                            .doc
                            .supports
                            .iter()
                            .find(|s| s.id == id)
                            .map(|s| s.object_id);
                        self.doc.selection = toggle_support_selection(
                            &mut self.selected_supports,
                            self.doc.selection,
                            id,
                            owner,
                            shift,
                        );
                        if shift {
                            let n = self.selected_supports.len();
                            self.status = if n == 0 {
                                "Selection cleared".into()
                            } else {
                                format!("{} selected", plural(n, "tip", "tips"))
                            };
                        } else if self.doc.supports.iter().any(|s| s.id == id && s.fin > 0) {
                            self.status = "Fin selected · Delete or right-click removes it".into();
                        } else {
                            self.status = "Tip selected".into();
                        }
                        self.touch_view();
                    } else if let Some(point) = self.island_near(origin, dir, pick_r, max_t) {
                        self.plant_mark(point);
                        if let Selection::Support(new_id) = self.doc.selection {
                            self.selected_supports.clear();
                            self.selected_supports.insert(new_id);
                        }
                    } else if let Some((id, point, normal)) = hit {
                        let result = self.doc.add_support_at_hit(id, point, normal);
                        if let crate::scene::AddTip::Added(new_id) = result {
                            self.selected_supports.clear();
                            self.selected_supports.insert(new_id);
                        }
                        self.report_tip(result);
                    } else if !shift
                        && (matches!(self.doc.selection, Selection::Support(_))
                            || !self.selected_supports.is_empty())
                    {
                        let owner = match self.doc.selection {
                            Selection::Support(sid) => self
                                .doc
                                .supports
                                .iter()
                                .find(|s| s.id == sid)
                                .map(|s| s.object_id),
                            _ => self.selected_support_ids().first().and_then(|&sid| {
                                self.doc
                                    .supports
                                    .iter()
                                    .find(|s| s.id == sid)
                                    .map(|s| s.object_id)
                            }),
                        };
                        self.selected_supports.clear();
                        self.doc.selection = owner.map_or(Selection::None, Selection::Object);
                        self.touch_view();
                    }
                }
            }
            Tool::Drain => {
                if let Some((id, point, normal)) = self.visible_hit(origin, dir) {
                    let kept = self.doc.add_hole(point, normal, dir, id);
                    self.invalidate_slice();
                    self.status = if kept {
                        "Hole punched · plug placed beside the model".into()
                    } else {
                        "Hole punched".into()
                    };
                }
            }
            Tool::Measure => {
                let point = self
                    .visible_hit(origin, dir)
                    .map(|(_, p, _)| p)
                    .or_else(|| {
                        hit_z(origin, dir, 0.0).filter(|p| {
                            p.x >= -1.0
                                && p.y >= -1.0
                                && p.x <= self.machine.size_x + 1.0
                                && p.y <= self.machine.size_y + 1.0
                        })
                    });
                if let Some(point) = point {
                    if self.measure_a.is_none() || self.measure_b.is_some() {
                        self.measure_a = Some(point);
                        self.measure_b = None;
                    } else {
                        self.measure_b = Some(point);
                    }
                    self.measure_gen = self.measure_gen.wrapping_add(1);
                }
            }
            Tool::Text | Tool::Svg => self.click_text(origin, dir),
            Tool::Cut if self.ringing() => self.limb_click(response),
            Tool::Cut => self.cut_click(origin, dir),
            Tool::Drill => self.drill_click(origin, dir),
            Tool::LayFlat => self.lay_flat_click(origin, dir),
            _ => {
                let multi = response
                    .ctx
                    .input(|i| i.modifiers.shift || i.modifiers.command);
                if let Some((id, _, _)) = self.visible_hit(origin, dir) {
                    self.pick_model(self.doc.owner(id), multi);
                } else if !multi {
                    self.picked.clear();
                    self.doc.selection = Selection::None;
                    self.touch_view();
                }
            }
        }
    }

    fn preview(&mut self, ui: &mut egui::Ui) {
        let mark_note = !self.island_marks.is_empty() && self.model_stamp() == self.island_stamp;
        let Some(slice) = &self.slice else {
            ui.weak("Not sliced");
            return;
        };
        let count = slice.layers.len();
        if count == 0 {
            return;
        }
        self.preview_index = self.preview_index.min(count - 1);
        let clock = slice_clock(slice);
        if !self.touch.compact {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(&clock).strong());
                if ui.button("Copy").clicked() {
                    ui.ctx().copy_text(clock.clone());
                    self.status = "Print summary copied".into();
                }
            });
        }
        if mark_note {
            ui.label("Islands are marked in red on the plate (Prepare)");
        }
        let varies = slice.heights_vary();
        let (caption, seals, cup) = {
            let layer = &slice.layers[self.preview_index];
            let height = if varies {
                format!(
                    "z {:.3} mm · {:.3} thick",
                    layer.z_top_mm, layer.thickness_mm
                )
            } else {
                format!("z {:.2} mm", layer.z_top_mm)
            };
            // A layer cured in steps for models with their own exposure:
            // which step this is, and the light it adds.
            let time = match slice.step_of(self.preview_index) {
                (_, 1) => format!("{:.2} s", layer.exposure_s),
                (1, steps) => format!("step 1 of {steps} · {:.2} s", layer.exposure_s),
                (step, steps) => {
                    format!("step {step} of {steps} · +{:.2} s", layer.exposure_s)
                }
            };
            // The widest suction cup open toward the film at this layer.
            let middle = layer.z_top_mm - layer.thickness_mm * 0.5;
            let cup = slice
                .cups
                .iter()
                .filter(|cup| (cup.z_mm..=cup.top_mm).contains(&middle))
                .map(|cup| cup.area_mm2)
                .fold(0.0f32, f32::max);
            (
                format!(
                    "Layer {} / {}    {height}    {time}    {} px    {}",
                    layer.index + 1,
                    count,
                    layer.nonzero,
                    plural(layer.islands.len(), "island", "islands")
                ),
                layer.seals_cavity_px,
                cup,
            )
        };
        let avail = ui.available_size();
        let bar_w = 92.0;
        ui.horizontal(|ui| {
            ui.allocate_ui_with_layout(
                egui::vec2((avail.x - bar_w - 8.0).max(1.0), avail.y),
                egui::Layout::top_down(egui::Align::Center),
                |ui| {
                    ui.label(caption);
                    if seals > 0 {
                        ui.colored_label(
                            egui::Color32::from_rgb(90, 160, 220),
                            format!("seals a cavity ({seals} px)"),
                        );
                    }
                    if cup > 0.0 {
                        ui.colored_label(
                            egui::Color32::from_rgb(77, 158, 250),
                            format!("suction cup · {cup:.0} mm² open toward the film"),
                        )
                        .on_hover_text(
                            "Closed below and open toward the film · each lift pulls on it · a vent near its floor (blue ring on the plate) lets resin in",
                        );
                    }
                    self.pixel_toolbar(ui, count);
                    self.preview_image(ui);
                },
            );
            ui.allocate_ui_with_layout(
                egui::vec2(bar_w, avail.y),
                egui::Layout::top_down(egui::Align::Center),
                |ui| self.layer_bar(ui, count),
            );
        });
    }

    fn layer_bar(&mut self, ui: &mut egui::Ui, count: usize) {
        let compact = self.touch.compact;
        if !compact {
            ui.label("Layer");
        }
        if ui
            .add(arrow_button(true, "Up one layer", egui::vec2(64.0, 28.0)))
            .clicked()
        {
            self.preview_index = (self.preview_index + 1).min(count - 1);
        }
        // egui's vertical slider uses Spacing::slider_width for its length,
        // not the rectangle passed to add_sized. Stretch it to the gap
        // between the step buttons.
        let footer = if compact { 84.0 } else { 128.0 };
        let slider_h = (ui.available_height() - footer).max(64.0);
        ui.spacing_mut().slider_width = slider_h;
        let mut layer = self.preview_index;
        let slider = ui.add(
            decimal_slider(&mut layer, 0..=count - 1)
                .update_while_editing(false)
                .vertical()
                .show_value(false),
        );
        self.preview_index = layer;
        touch::direct(ui, slider.rect.expand2(egui::vec2(8.0, 4.0)));
        self.area_strip(ui, slider.rect, count);
        self.thickness_strip(ui, slider.rect, count);
        if ui
            .add(arrow_button(
                false,
                "Down one layer",
                egui::vec2(64.0, 28.0),
            ))
            .clicked()
        {
            self.preview_index = self.preview_index.saturating_sub(1);
        }
        ui.add_space(4.0);
        if !compact {
            ui.label("Go to");
        }
        let mut text = format!("{}", self.preview_index + 1);
        let response = ui
            .add(egui::TextEdit::singleline(&mut text).desired_width(64.0))
            .named("Layer number");
        if response.changed()
            && let Ok(n) = text.trim().parse::<usize>()
            && n >= 1
        {
            self.preview_index = (n - 1).min(count - 1);
        }
        if !compact {
            ui.label(format!("/ {count}"));
        }
    }

    /// Beside the layer slider, each layer's cured area as a bar that
    /// reaches further right the larger it is: where each lift pulls
    /// hardest. The shown layer's bar is drawn in the accent colour; a click
    /// picks a layer.
    fn area_strip(&mut self, ui: &mut egui::Ui, rail: egui::Rect, count: usize) {
        let Some(slice) = &self.slice else {
            return;
        };
        if count < 2 || slice.layers.len() != count {
            return;
        }
        let pixel_mm2 = (self.machine.pixel_mm() * self.machine.pixel_mm_y()) as f64;
        let (widest, at) = slice
            .layers
            .iter()
            .enumerate()
            .map(|(i, layer)| (layer.coverage, i))
            .fold(
                (0.0f64, 0usize),
                |best, next| if next.0 > best.0 { next } else { best },
            );
        if widest <= 0.0 {
            return;
        }
        let width = AREA_STRIP;
        let left = rail.right() + 6.0;
        let rows = rail.height().max(1.0) as usize;
        let painter = ui.painter();
        let color = ui
            .visuals()
            .widgets
            .inactive
            .fg_stroke
            .color
            .gamma_multiply(0.7);
        let accent = ui.visuals().selection.bg_fill;
        let shown = self.preview_index.min(count - 1);
        for row in 0..rows {
            let y = rail.bottom() - row as f32 - 0.5;
            let first = row * count / rows;
            let last = ((row + 1) * count / rows).max(first + 1).min(count);
            let area = slice.layers[first..last]
                .iter()
                .map(|layer| layer.coverage)
                .fold(0.0f64, f64::max);
            let t = (area / widest) as f32;
            let here = (first..last).contains(&shown);
            painter.line_segment(
                [egui::pos2(left, y), egui::pos2(left + 1.0 + t * width, y)],
                egui::Stroke::new(1.0, if here { accent } else { color }),
            );
        }
        let strip = egui::Rect::from_min_max(
            egui::pos2(left, rail.top()),
            egui::pos2(left + width + 1.0, rail.bottom()),
        );
        touch::direct(ui, strip);
        let response = ui
            .interact(
                strip,
                egui::Id::unique("amber_area_strip"),
                egui::Sense::click_and_drag(),
            )
            .on_hover_text(format!(
                "Cured area by layer, bottom to top · the widest is layer {} at {:.0} mm² · click to show a layer",
                at + 1,
                widest * pixel_mm2
            ));
        if (response.clicked() || response.dragged())
            && let Some(pos) = response.interact_pointer_pos()
        {
            let up = ((rail.bottom() - pos.y) / rail.height().max(1.0)).clamp(0.0, 1.0);
            self.preview_index = ((up * count as f32) as usize).min(count - 1);
        }
    }

    /// Beside the layer slider, each layer's thickness as a bar that
    /// reaches further right the thicker it is, when they are not all one.
    fn thickness_strip(&self, ui: &mut egui::Ui, rail: egui::Rect, count: usize) {
        let Some(slice) = &self.slice else {
            return;
        };
        if count < 2 || slice.layers.len() != count || !slice.heights_vary() {
            return;
        }
        let (thin, thick) = slice.thickness_range();
        let span = (thick - thin).max(1e-6);
        // After the area strip.
        let left = rail.right() + 6.0 + AREA_STRIP + 6.0;
        let width = 16.0;
        let rows = rail.height().max(1.0) as usize;
        let painter = ui.painter();
        let color = ui
            .visuals()
            .widgets
            .inactive
            .fg_stroke
            .color
            .gamma_multiply(0.7);
        for row in 0..rows {
            let y = rail.bottom() - row as f32 - 0.5;
            let i = ((row as f32 + 0.5) / rows as f32 * count as f32) as usize;
            let t = (slice.layers[i.min(count - 1)].thickness_mm - thin) / span;
            painter.line_segment(
                [egui::pos2(left, y), egui::pos2(left + 2.0 + t * width, y)],
                egui::Stroke::new(1.0, color),
            );
        }
        let strip = egui::Rect::from_min_max(
            egui::pos2(left, rail.top()),
            egui::pos2(left + width + 2.0, rail.bottom()),
        );
        ui.interact(
            strip,
            egui::Id::unique("amber_thickness_strip"),
            egui::Sense::hover(),
        )
        .on_hover_text(format!(
            "Layer heights, bottom to top · {thin:.3} mm left to {thick:.3} mm right"
        ));
    }

    fn preview_image(&mut self, ui: &mut egui::Ui) {
        if !self.ensure_preview_plate() {
            ui.label("Could not decode the layer");
            return;
        }
        let (src_w, src_h) = {
            let plate = self.preview_plate.as_ref().expect("plate");
            (plate.width, plate.height)
        };
        let avail = ui.available_size();
        // Fingers pinch to zoom and tap twice to fit, and need no buttons.
        let buttons = !self.touch.compact;
        let toolbar_h = if buttons {
            ui.spacing().interact_size.y + 8.0
        } else {
            0.0
        };
        let image_h = (avail.y - toolbar_h).max(32.0);
        let ppp = ui.ctx().pixels_per_point();
        let tw = ((avail.x * ppp).round() as u32).clamp(1, 4096);
        let th = ((image_h * ppp).round() as u32).clamp(1, 4096);
        // Many 12K and 16K screens have pixels taller than they are wide:
        // draw them that shape, so the preview keeps round things round.
        let aspect = slice::pixel_aspect(self.layer_machine());
        let fit = slice::preview_fit_zoom(src_w, src_h, tw, th, aspect);
        let mut zoom = if self.preview_zoom > 0.0 {
            self.preview_zoom
        } else {
            fit
        };
        let mut center = if self.preview_zoom > 0.0 {
            self.preview_center
        } else {
            [src_w as f32 * 0.5, src_h as f32 * 0.5]
        };
        if buttons {
            ui.horizontal(|ui| {
                if ui
                    .button("Fit")
                    .on_hover_text("Show the whole plate")
                    .clicked()
                {
                    self.preview_zoom = 0.0;
                    zoom = fit;
                    center = [src_w as f32 * 0.5, src_h as f32 * 0.5];
                }
                if ui
                    .button("1:1")
                    .on_hover_text("One printer pixel per screen pixel")
                    .clicked()
                {
                    if self.preview_zoom <= 0.0 {
                        center = [src_w as f32 * 0.5, src_h as f32 * 0.5];
                    }
                    zoom = 1.0;
                    self.preview_zoom = 1.0;
                }
                if ui.button("+").on_hover_text("Zoom in").clicked() {
                    zoom *= 1.25;
                    self.preview_zoom = zoom;
                }
                if ui.button("−").on_hover_text("Zoom out").clicked() {
                    zoom /= 1.25;
                    self.preview_zoom = zoom;
                }
                ui.label(format!("{:.0}%", zoom * 100.0))
                    .on_hover_text("100% is one printer pixel per screen pixel");
                ui.label(
                    egui::RichText::new("Top-view orientation · scroll: zoom · drag: pan")
                        .weak()
                        .small(),
                );
            });
        }
        zoom = slice::clamp_preview_zoom(zoom, fit);
        center = slice::clamp_preview_center(center, zoom, aspect, src_w, src_h, tw, th);
        let size = egui::vec2(avail.x.max(1.0), image_h);
        let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click_and_drag());
        touch::direct(ui, rect);
        // While drawing on the layer, the left button draws and the others pan.
        let editing = self.pixels.on;
        let panning = if editing {
            response.dragged_by(egui::PointerButton::Secondary)
                || response.dragged_by(egui::PointerButton::Middle)
        } else {
            response.dragged()
        };
        if response.double_clicked() && !editing {
            self.preview_zoom = 0.0;
            zoom = fit;
            center = [src_w as f32 * 0.5, src_h as f32 * 0.5];
            center = slice::clamp_preview_center(center, zoom, aspect, src_w, src_h, tw, th);
        }
        let two = ui
            .input(|i| i.multi_touch())
            .filter(|two| rect.contains(two.start_pos));
        if panning || two.is_some() {
            let delta = two.map_or(response.drag_delta(), |two| two.translation_delta);
            center[0] -= delta.x * ppp / zoom;
            center[1] -= delta.y * ppp / (zoom * aspect);
            self.preview_zoom = zoom;
        }
        if response.hovered() || two.is_some() {
            let (scroll, pinch) = ui.input(|i| (i.smooth_scroll_delta.y, i.zoom_delta()));
            let mut factor = pinch;
            if scroll.abs() > 0.0 {
                factor *= (scroll * 0.0016).exp();
            }
            if (factor - 1.0).abs() > 0.001
                && let Some(pos) = two
                    .map(|two| two.center_pos)
                    .or(response.hover_pos())
                    .or(ui.input(|i| i.pointer.hover_pos()))
            {
                let tx = (pos.x - rect.left()) * ppp;
                let ty = (pos.y - rect.top()) * ppp;
                let src = slice::source_at(center, zoom, aspect, tw, th, tx, ty);
                zoom = slice::clamp_preview_zoom(zoom * factor, fit);
                center = slice::center_keeping(src, zoom, aspect, tw, th, tx, ty);
                self.preview_zoom = zoom;
            }
        }
        if panning {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        } else if !editing {
            response.clone().on_hover_cursor(egui::CursorIcon::Grab);
        }
        center = slice::clamp_preview_center(center, zoom, aspect, src_w, src_h, tw, th);
        if self.preview_zoom > 0.0 {
            if fit <= 1.0 && zoom <= fit * 1.02 {
                self.preview_zoom = 0.0;
            } else {
                self.preview_zoom = zoom;
                self.preview_center = center;
            }
        }
        let view = editing.then_some(pixels::LayerView {
            rect,
            center,
            zoom,
            aspect,
            texture: [tw, th],
            ppp,
        });
        if let Some(view) = view
            && two.is_none()
            && self.pixel_input(ui, &response, view)
        {
            self.preview_stamp = None;
            if !self.ensure_preview_plate() {
                return;
            }
        }
        let stamp = PreviewStamp {
            generation: self.slice_gen,
            layer: self.preview_index,
            width: tw,
            height: th,
            zoom: zoom.to_bits(),
            aspect: aspect.to_bits(),
            cx: center[0].to_bits(),
            cy: center[1].to_bits(),
        };
        let stale = self.preview_stamp.as_ref().is_none_or(|old| {
            old.generation != stamp.generation
                || old.layer != stamp.layer
                || old.width != stamp.width
                || old.height != stamp.height
                || old.zoom != stamp.zoom
                || old.aspect != stamp.aspect
                || old.cx != stamp.cx
                || old.cy != stamp.cy
        });
        if stale && let Some(plate) = self.preview_plate.take() {
            slice::preview_window(
                &plate.gray,
                plate.width,
                plate.height,
                tw,
                th,
                center,
                zoom,
                aspect,
                &plate.islands,
                &mut self.preview_pixels,
            );
            let image = egui::ColorImage::from_rgba_unmultiplied(
                [tw as usize, th as usize],
                &self.preview_pixels,
            );
            self.preview_tex = Some(ui.ctx().load_texture(
                "layer-preview",
                image,
                egui::TextureOptions::NEAREST,
            ));
            self.preview_stamp = Some(stamp);
            self.preview_plate = Some(plate);
        }
        if let Some(tex) = &self.preview_tex {
            ui.painter().image(
                tex.id(),
                rect,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
        }
        if let Some(view) = view {
            self.pixel_overlay(ui, &response, view);
        }
    }

    fn ensure_preview_plate(&mut self) -> bool {
        let index = self.preview_index;
        let generation = self.slice_gen;
        if self
            .preview_plate
            .as_ref()
            .is_some_and(|plate| plate.generation == generation && plate.layer == index)
        {
            return true;
        }
        let Some(slice) = &self.slice else {
            self.preview_plate = None;
            return false;
        };
        let Some(layer) = slice.layers.get(index) else {
            return false;
        };
        let Ok(gray) = slice::decode_rle(&layer.rle, slice.width, slice.height) else {
            return false;
        };
        // The file may be rotated or mirrored for the printer. Show the
        // layer the way the part sits on the bed, so the preview matches
        // the top view instead of the raw exposure.
        let machine = self.layer_machine();
        let gray = slice::orient_gray_to_plate(&gray, slice.width, slice.height, machine);
        let islands = layer
            .islands
            .iter()
            .map(|island| {
                let mut island = island.clone();
                island.bbox = slice::orient_bbox_to_plate(
                    island.bbox,
                    slice.width as i32,
                    slice.height as i32,
                    machine,
                );
                island
            })
            .collect();
        let plate = PreviewPlate {
            generation,
            layer: index,
            width: slice.width,
            height: slice.height,
            gray,
            islands,
        };
        self.preview_plate = Some(plate);
        self.preview_stamp = None;
        true
    }
}

/// Write a print file, redrawing its layers first when they were drawn for
/// another printer's screen.
fn write_print(
    path: &std::path::Path,
    slice: Arc<Slice>,
    from: Option<Machine>,
    machine: Machine,
    settings: &PrintSettings,
    format: PrintFormat,
) -> std::io::Result<()> {
    let slice = match from {
        Some(from) => Arc::new(crate::open::refit(&slice, from, machine)),
        None => slice,
    };
    formats::save_print(path, &slice, machine, settings, format)
}

/// Names a control that shows no words of its own, for screen readers and
/// for `amber --drive`.
pub(crate) trait Named {
    fn named(self, name: &str) -> Self;
}

impl Named for egui::Response {
    fn named(self, name: &str) -> Self {
        self.ctx
            .accesskit_node_builder(self.id, |node| node.set_label(name));
        self
    }
}

/// A step button with a drawn arrow, so it does not depend on the font
/// having a triangle.
fn arrow_button(up: bool, name: &'static str, size: egui::Vec2) -> impl egui::Widget {
    move |ui: &mut egui::Ui| {
        let response = ui
            .add(egui::Button::new("").min_size(size))
            .named(name)
            .on_hover_text(name);
        let c = response.rect.center();
        let (w, h) = (7.0, 4.5);
        let points = if up {
            vec![
                c + egui::vec2(0.0, -h),
                c + egui::vec2(w, h),
                c + egui::vec2(-w, h),
            ]
        } else {
            vec![
                c + egui::vec2(-w, -h),
                c + egui::vec2(w, -h),
                c + egui::vec2(0.0, h),
            ]
        };
        let color = ui.style().interact(&response).fg_stroke.color;
        ui.painter().add(egui::Shape::convex_polygon(
            points,
            color,
            egui::Stroke::NONE,
        ));
        response
    }
}

/// A unit after a number: a space before words and symbols ("3.0 mm",
/// "2 px"), none before degrees or a rate ("45°", "25/L").
fn unit(suffix: &str) -> String {
    if suffix.is_empty() || suffix.starts_with(['°', '/']) {
        suffix.to_string()
    } else {
        format!(" {suffix}")
    }
}

fn grid_drag(
    ui: &mut egui::Ui,
    value: &mut Vec3,
    speed: f32,
    suffix: &str,
    started: &mut bool,
    changed: &mut bool,
) {
    ui.horizontal(|ui| {
        for (label, slot) in [
            ("X", &mut value.x),
            ("Y", &mut value.y),
            ("Z", &mut value.z),
        ] {
            ui.label(label);
            let response = ui.add(
                decimal_drag(slot)
                    .update_while_editing(false)
                    .speed(speed)
                    .suffix(unit(suffix)),
            );
            *started |= response.drag_started();
            *changed |= response.changed();
        }
    });
}

/// A two-column table for the help page: a key or gesture, and what it does.
fn help_rows(ui: &mut egui::Ui, id: &str, rows: &[(&str, &str)]) {
    // One first-column width for every table, so they line up.
    egui::Grid::new(id)
        .num_columns(2)
        .spacing([16.0, 2.0])
        .min_col_width(180.0)
        .show(ui, |ui| {
            for (key, what) in rows {
                ui.label(egui::RichText::new(keys(key)).monospace());
                ui.label(*what);
                ui.end_row();
            }
        });
}

fn hole_field(ui: &mut egui::Ui, label: &str, value: &mut f32, min: f32, max: f32) -> bool {
    ui.label(label);
    ui.add(
        decimal_drag(value)
            .update_while_editing(false)
            .speed(0.01)
            .range(min..=max)
            .fixed_decimals(3)
            .min_decimals(3),
    )
    .changed()
}

fn drag_f32(
    ui: &mut egui::Ui,
    label: &str,
    value: &mut f32,
    speed: f32,
    min: f32,
    max: f32,
    suffix: &str,
) -> bool {
    ui.horizontal(|ui| {
        let name = ui.label(label).id;
        ui.add(
            decimal_drag(value)
                .update_while_editing(false)
                .speed(speed)
                .range(min..=max)
                .suffix(unit(suffix)),
        )
        .labelled_by(name)
        .changed()
    })
    .inner
}

/// Variable layer height: the switch, the range and detail, and the
/// exposure the thickest layers get. True when a setting changed.
fn variable_layers_ui(
    ui: &mut egui::Ui,
    s: &mut PrintSettings,
    machine: Machine,
    format: PrintFormat,
) -> bool {
    let mut changed = ui
        .checkbox(&mut s.variable_layers, "Variable layer height")
        .on_hover_text(
            "Thin layers on shallow slopes, thick layers on upright walls · exposure follows thickness · bottom and transition layers keep the base height",
        )
        .changed();
    if !s.variable_layers {
        return changed;
    }
    ui.indent("variable_layers", |ui| {
        changed |= drag_f32(ui, "Thinnest", &mut s.min_layer_mm, 0.001, 0.01, 0.2, "mm");
        changed |= drag_f32(ui, "Thickest", &mut s.max_layer_mm, 0.001, 0.01, 0.2, "mm");
        if s.max_layer_mm < s.min_layer_mm {
            s.max_layer_mm = s.min_layer_mm;
        }
        ui.horizontal(|ui| {
            let by = ui.label("Detail").id;
            changed |= ui
                .add(
                    decimal_slider(&mut s.layer_detail, 0.0..=1.0)
                        .show_value(false)
                        .update_while_editing(false),
                ).labelled_by(by)
                .on_hover_text(format!(
                    "Max step on slopes: {:.3} mm · left: faster · right: finer",
                    s.cusp_mm()
                ))
                .changed();
            ui.label(match s.layer_detail {
                d if d < 0.2 => "fastest",
                d if d < 0.4 => "faster",
                d if d < 0.6 => "balanced",
                d if d < 0.8 => "finer",
                _ => "finest",
            });
        });
        let (thin, thick, base) = (s.min_layer_mm, s.max_layer_mm, s.layer_mm);
        if thick > base + 1e-4 {
            let mut at_thick = (s.exposure_s * s.thickness_factor(thick) * 100.0).round() / 100.0;
            let lo = s.exposure_s * 1.01;
            let hi = s.exposure_s * ((thick - base) / 0.03).min(8.0).exp();
            if drag_f32(
                ui,
                &format!("Exposure at {thick:.3} mm"),
                &mut at_thick,
                0.05,
                lo,
                hi.max(lo),
                "s",
            ) {
                let ratio = (at_thick / s.exposure_s).max(1.0001);
                s.cure_depth_mm = ((thick - base) / ratio.ln()).clamp(0.03, 1.0);
                changed = true;
            }
        }
        ui.label(format!(
            "Exposure by thickness · {:.2} s at {thin:.3} mm · {:.2} s at {base:.3} mm · {:.2} s at {thick:.3} mm",
            s.exposure_s * s.thickness_factor(thin),
            s.exposure_s,
            s.exposure_s * s.thickness_factor(thick),
        ));
        let own = machine.default_format();
        if !own.keeps_layer_heights() {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                format!(
                    "{} reads .{} files, which store one layer height · not supported",
                    machine.name,
                    machine.format_extension(own)
                ),
            );
        } else if !format.keeps_layer_heights() {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                format!(
                    ".{} stores one layer height · use .{} or turn this off",
                    machine.format_extension(format),
                    machine.format_extension(own)
                ),
            );
        }
    });
    changed
}

/// A whole-number setting: shown and edited without decimals.
fn drag_int<T: egui::emath::Numeric>(
    ui: &mut egui::Ui,
    label: &str,
    value: &mut T,
    speed: f32,
    min: T,
    max: T,
    suffix: &str,
) -> bool {
    ui.horizontal(|ui| {
        let name = ui.label(label).id;
        ui.add(
            decimal_drag(value)
                .update_while_editing(false)
                .speed(speed)
                .range(min..=max)
                .suffix(unit(suffix)),
        )
        .labelled_by(name)
        .changed()
    })
    .inner
}

/// A number field that also reads a decimal comma, so "0,05" is 0.05.
fn decimal_drag<N: egui::emath::Numeric>(value: &mut N) -> egui::DragValue<'_> {
    egui::DragValue::new(value).custom_parser(read_number)
}

/// A scale as a percentage.
fn percent_drag(value: &mut f32) -> egui::DragValue<'_> {
    decimal_drag(value)
        .update_while_editing(false)
        .speed(0.5)
        .range(0.1..=1_000_000.0)
        .custom_formatter(|v, _| short_number(v))
        .suffix("%")
}

/// A number to two decimals, without the zeros at its end.
fn short_number(v: f64) -> String {
    let text = format!("{v:.2}");
    text.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// A slider whose number also reads a decimal comma.
fn decimal_slider<N: egui::emath::Numeric>(
    value: &mut N,
    range: std::ops::RangeInclusive<N>,
) -> egui::Slider<'_> {
    egui::Slider::new(value, range).custom_parser(read_number)
}

/// A typed number, with a decimal point or a decimal comma. A comma beside
/// a point, or more than one comma, separates thousands. Spaces are
/// ignored, and so is a leading plus; the minus sign may be typographic.
fn read_number(text: &str) -> Option<f64> {
    let text: String = text
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '+')
        .map(|c| if c == '\u{2212}' { '-' } else { c })
        .collect();
    let text = if text.contains('.') || text.matches(',').count() > 1 {
        text.replace(',', "")
    } else {
        text.replace(',', ".")
    };
    text.parse().ok()
}

fn hit_z(origin: Vec3, dir: Vec3, z: f32) -> Option<Vec3> {
    if dir.z.abs() < 1e-5 {
        return None;
    }
    let t = (z - origin.z) / dir.z;
    if t < 0.0 {
        None
    } else {
        Some(origin + dir * t)
    }
}

/// The longest file name, suffix and all, older Anycubic printers read.
const PHOTON_NAME: usize = 24;

/// A file name cut to `most` characters, its suffix kept.
fn short_name(name: &str, most: usize) -> String {
    let (stem, ext) = name.rsplit_once('.').unwrap_or((name, ""));
    let room = most.saturating_sub(ext.len() + 1).max(1);
    let stem: String = stem.chars().take(room).collect();
    format!("{}.{ext}", stem.trim_end_matches(['_', '-']))
}

fn sanitize_filename(name: &str, ext: &str) -> String {
    let mut stem = name.trim().to_string();
    for suffix in [".pm3m", ".pm3", ".sl1", ".ctb", ".goo", ".stl", ".obj"] {
        if stem.len() > suffix.len() && stem.to_ascii_lowercase().ends_with(suffix) {
            stem.truncate(stem.len() - suffix.len());
        }
    }
    if let Some((left, _)) = stem.rsplit_once('.')
        && left.len() >= 3
    {
        stem = left.to_string();
    }
    // Printers' screens and file systems show plain ASCII: accents and
    // other alphabets are spelt in Latin letters, and spaces become
    // underscores.
    let mut clean = String::new();
    for c in stem.chars() {
        if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
            clean.push(c);
        } else if c.is_whitespace() {
            if !clean.is_empty() && !clean.ends_with('_') {
                clean.push('_');
            }
        } else if let Some(spelt) = latin(c) {
            clean.push_str(&spelt);
        }
    }
    let mut stem = clean.trim_matches('_').to_string();
    if stem.is_empty() {
        stem = "print".into();
    }
    format!("{stem}.{ext}")
}

/// A letter spelt in plain Latin letters: accents dropped, umlauts and
/// ligatures written out, Cyrillic and Greek transliterated. `None` for
/// anything else.
fn latin(c: char) -> Option<String> {
    if c == 'ß' {
        return Some("ss".into());
    }
    let mut upper = c.to_uppercase();
    let capital = upper.next()?;
    if upper.next().is_some() {
        return None;
    }
    let spelt = latin_capital(capital)?;
    Some(if c.is_lowercase() {
        spelt.to_lowercase()
    } else {
        spelt.to_string()
    })
}

/// [`latin`] for capital letters.
fn latin_capital(c: char) -> Option<&'static str> {
    Some(match c {
        'À' | 'Á' | 'Â' | 'Ã' | 'Å' | 'Ā' | 'Ă' | 'Ą' => "A",
        'Ä' => "Ae",
        'Æ' => "AE",
        'Ç' | 'Ć' | 'Ĉ' | 'Ċ' | 'Č' => "C",
        'Ď' | 'Đ' | 'Ð' => "D",
        'È' | 'É' | 'Ê' | 'Ë' | 'Ē' | 'Ĕ' | 'Ė' | 'Ę' | 'Ě' => "E",
        'Ĝ' | 'Ğ' | 'Ġ' | 'Ģ' => "G",
        'Ĥ' | 'Ħ' => "H",
        'Ì' | 'Í' | 'Î' | 'Ï' | 'Ĩ' | 'Ī' | 'Ĭ' | 'Į' | 'İ' => "I",
        'Ĵ' => "J",
        'Ķ' => "K",
        'Ĺ' | 'Ļ' | 'Ľ' | 'Ŀ' | 'Ł' => "L",
        'Ñ' | 'Ń' | 'Ņ' | 'Ň' => "N",
        'Ò' | 'Ó' | 'Ô' | 'Õ' | 'Ō' | 'Ŏ' | 'Ő' | 'Ø' => "O",
        'Ö' => "Oe",
        'Œ' => "OE",
        'Ŕ' | 'Ŗ' | 'Ř' => "R",
        'Ś' | 'Ŝ' | 'Ş' | 'Š' | 'Ș' => "S",
        'Ţ' | 'Ť' | 'Ŧ' | 'Ț' => "T",
        'Þ' => "Th",
        'Ù' | 'Ú' | 'Û' | 'Ũ' | 'Ū' | 'Ŭ' | 'Ů' | 'Ű' | 'Ų' => "U",
        'Ü' => "Ue",
        'Ŵ' => "W",
        'Ý' | 'Ÿ' | 'Ŷ' => "Y",
        'Ź' | 'Ż' | 'Ž' => "Z",
        // Cyrillic, Russian and Ukrainian.
        'А' => "A",
        'Б' => "B",
        'В' => "V",
        'Г' | 'Ґ' => "G",
        'Д' => "D",
        'Е' | 'Э' => "E",
        'Ё' => "Yo",
        'Є' => "Ye",
        'Ж' => "Zh",
        'З' => "Z",
        'И' | 'І' => "I",
        'Ї' => "Yi",
        'Й' | 'Ы' => "Y",
        'К' => "K",
        'Л' => "L",
        'М' => "M",
        'Н' => "N",
        'О' => "O",
        'П' => "P",
        'Р' => "R",
        'С' => "S",
        'Т' => "T",
        'У' => "U",
        'Ф' => "F",
        'Х' => "Kh",
        'Ц' => "Ts",
        'Ч' => "Ch",
        'Ш' => "Sh",
        'Щ' => "Shch",
        'Ъ' | 'Ь' => "",
        'Ю' => "Yu",
        'Я' => "Ya",
        // Greek.
        'Α' | 'Ά' => "A",
        'Β' => "V",
        'Γ' => "G",
        'Δ' => "D",
        'Ε' | 'Έ' => "E",
        'Ζ' => "Z",
        'Η' | 'Ή' | 'Ι' | 'Ί' | 'Ϊ' => "I",
        'Θ' => "Th",
        'Κ' => "K",
        'Λ' => "L",
        'Μ' => "M",
        'Ν' => "N",
        'Ξ' => "X",
        'Ο' | 'Ό' | 'Ω' | 'Ώ' => "O",
        'Π' => "P",
        'Ρ' => "R",
        'Σ' => "S",
        'Τ' => "T",
        'Υ' | 'Ύ' | 'Ϋ' => "Y",
        'Φ' => "F",
        'Χ' => "Ch",
        'Ψ' => "Ps",
        _ => return None,
    })
}

fn with_amber_extension(path: PathBuf) -> PathBuf {
    if path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("amber"))
    {
        path
    } else {
        path.with_extension("amber")
    }
}

/// "2 models · 139 supports"
fn plate_contents(data: &PlateData) -> String {
    format!(
        "{} · {}",
        plural(data.objects.len(), "model", "models"),
        plural(
            crate::supports::count(&data.supports),
            "support",
            "supports"
        )
    )
}

fn default_export_name(doc: &Document, ext: &str) -> String {
    let stem = doc
        .objects
        .first()
        .map(|o| o.name.as_str())
        .unwrap_or("print");
    sanitize_filename(stem, ext)
}

fn resin_catalog() -> impl Iterator<Item = &'static Resin> {
    resins::all_resins()
}

fn find_resin(name: &str) -> Option<&'static Resin> {
    resins::find_name(name)
}

fn slice_eta(started: std::time::Instant, done: u32, total: u32) -> String {
    if done < 3 || done >= total {
        return String::new();
    }
    let elapsed = started.elapsed().as_secs_f32();
    let remain = elapsed / done as f32 * (total - done) as f32;
    if remain < 90.0 {
        format!("  about {:.0} s left", remain.max(1.0))
    } else {
        format!("  about {:.0} min left", remain / 60.0)
    }
}

fn slice_clock(slice: &Slice) -> String {
    let expose: f32 = slice.layers.iter().map(|layer| layer.exposure_s).sum();
    let motion = (slice.seconds as f32 - expose).max(0.0);
    let minutes = slice.seconds / 60;
    let extra = slice.seconds % 60;
    format!(
        "{minutes} min {extra} s on the printer  ·  {:.0} min of light, {:.0} min of lifting  ·  {:.2} ml  ·  {:.1} g",
        expose / 60.0,
        motion / 60.0,
        slice.cured_ml,
        slice.weight_g
    )
}

fn slice_bytes(slice: &Slice) -> usize {
    80_000 + slice.layers.iter().map(|l| l.rle.len()).sum::<usize>()
}

fn write_png(path: &std::path::Path, w: u32, h: u32, rgba: &[u8]) -> Result<(), String> {
    let file = std::fs::File::create(path).map_err(|e| e.to_string())?;
    let mut encoder = png::Encoder::new(file, w, h);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
    writer.write_image_data(rgba).map_err(|e| e.to_string())
}

fn fit_on_plate(mesh: &mut crate::mesh::Mesh, plate: Vec3) {
    let Some((min, max)) = mesh.bounds() else {
        return;
    };
    let w = (max[0] - min[0]).max(0.2);
    let d = (max[1] - min[1]).max(0.2);
    let h = (max[2] - min[2]).max(0.2);
    let margin = 8.0_f32;
    let fit = ((plate.x - margin) / w)
        .min((plate.y - margin) / d)
        .min((plate.z - margin) / h)
        .min(1.0);
    if fit >= 0.999 {
        return;
    }
    let cx = (min[0] + max[0]) * 0.5;
    let cy = (min[1] + max[1]) * 0.5;
    for v in &mut mesh.vertices {
        v[0] = cx + (v[0] - cx) * fit;
        v[1] = cy + (v[1] - cy) * fit;
        v[2] = min[2] + (v[2] - min[2]) * fit;
    }
}

struct Palette {
    bg: [u8; 3],
    panel: [u8; 3],
    extreme: [u8; 3],
    faint: [u8; 3],
    select: [u8; 3],
    accent: [u8; 3],
    widget: [u8; 3],
    hover: [u8; 3],
    text: [u8; 3],
    muted: [u8; 3],
}

fn palette(mode: ThemeMode, scheme: Scheme) -> Palette {
    let dark = mode == ThemeMode::Dark;
    match (dark, scheme) {
        (true, Scheme::Amber) => Palette {
            bg: [22, 24, 27],
            panel: [30, 33, 37],
            extreme: [16, 17, 19],
            faint: [38, 41, 46],
            select: [176, 92, 32],
            accent: [214, 154, 62],
            widget: [42, 46, 51],
            hover: [58, 52, 40],
            text: [232, 224, 210],
            muted: [228, 220, 206],
        },
        (false, Scheme::Amber) => Palette {
            bg: [244, 236, 224],
            panel: [252, 247, 238],
            extreme: [230, 218, 200],
            faint: [236, 226, 210],
            select: [214, 148, 52],
            accent: [140, 78, 16],
            widget: [236, 226, 208],
            hover: [248, 214, 168],
            text: [42, 32, 22],
            muted: [72, 56, 40],
        },
        (true, Scheme::Slate) => Palette {
            bg: [18, 22, 28],
            panel: [26, 32, 40],
            extreme: [12, 16, 20],
            faint: [36, 44, 54],
            select: [46, 110, 168],
            accent: [126, 178, 220],
            widget: [36, 44, 54],
            hover: [40, 58, 76],
            text: [220, 228, 236],
            muted: [196, 208, 220],
        },
        (false, Scheme::Slate) => Palette {
            bg: [236, 240, 244],
            panel: [248, 250, 252],
            extreme: [218, 224, 230],
            faint: [226, 232, 238],
            select: [46, 110, 168],
            accent: [18, 70, 118],
            widget: [226, 232, 238],
            hover: [196, 216, 232],
            text: [22, 28, 36],
            muted: [52, 64, 78],
        },
        (true, Scheme::Pine) => Palette {
            bg: [18, 26, 22],
            panel: [26, 36, 31],
            extreme: [12, 18, 16],
            faint: [34, 46, 40],
            select: [36, 120, 78],
            accent: [122, 196, 150],
            widget: [34, 46, 40],
            hover: [40, 62, 50],
            text: [220, 232, 224],
            muted: [190, 210, 198],
        },
        (false, Scheme::Pine) => Palette {
            bg: [236, 244, 238],
            panel: [246, 252, 248],
            extreme: [214, 228, 220],
            faint: [224, 236, 228],
            select: [36, 120, 78],
            accent: [16, 84, 48],
            widget: [224, 236, 228],
            hover: [190, 224, 200],
            text: [22, 36, 28],
            muted: [48, 70, 56],
        },
        (true, Scheme::Plum) => Palette {
            bg: [26, 20, 28],
            panel: [36, 28, 38],
            extreme: [18, 14, 20],
            faint: [46, 36, 50],
            select: [140, 64, 120],
            accent: [214, 150, 196],
            widget: [46, 36, 50],
            hover: [64, 44, 68],
            text: [236, 224, 232],
            muted: [214, 196, 210],
        },
        (false, Scheme::Plum) => Palette {
            bg: [246, 238, 244],
            panel: [252, 246, 250],
            extreme: [230, 216, 226],
            faint: [240, 226, 234],
            select: [150, 64, 122],
            accent: [102, 28, 82],
            widget: [240, 226, 234],
            hover: [236, 200, 220],
            text: [42, 24, 36],
            muted: [78, 52, 68],
        },
    }
}

fn rgb(c: [u8; 3]) -> egui::Color32 {
    egui::Color32::from_rgb(c[0], c[1], c[2])
}

/// Shortcut keys as this system names them: the Command key on a Mac,
/// where Amber's shortcuts use it, and Ctrl elsewhere.
pub(crate) fn keys(text: &str) -> String {
    if cfg!(target_os = "macos") {
        mac_keys(text)
    } else {
        text.to_string()
    }
}

fn mac_keys(text: &str) -> String {
    text.replace("Ctrl+Shift+", "Shift+⌘")
        .replace("Ctrl+", "⌘")
        .replace("Ctrl-", "⌘-")
}

fn apply_theme(ctx: &egui::Context, mode: ThemeMode, scheme: Scheme) {
    let mut visuals = if mode == ThemeMode::Light {
        egui::Visuals::light()
    } else {
        egui::Visuals::dark()
    };
    let p = palette(mode, scheme);
    let accent = rgb(p.accent);
    visuals.panel_fill = rgb(p.panel);
    visuals.window_fill = rgb(p.bg);
    visuals.extreme_bg_color = rgb(p.extreme);
    visuals.faint_bg_color = rgb(p.faint);
    visuals.selection.bg_fill = rgb(p.select);
    visuals.selection.stroke.color = accent;
    visuals.hyperlink_color = accent;
    visuals.window_stroke.color = rgb(p.faint);
    visuals.widgets.inactive.bg_fill = rgb(p.widget);
    visuals.widgets.hovered.bg_fill = rgb(p.hover);
    visuals.widgets.active.bg_fill = rgb(p.select);
    visuals.widgets.inactive.fg_stroke.color = rgb(p.muted);
    visuals.widgets.hovered.fg_stroke.color = rgb(p.text);
    visuals.widgets.active.fg_stroke.color = rgb(p.text);
    visuals.widgets.noninteractive.fg_stroke.color = rgb(p.text);
    visuals.override_text_color = Some(rgb(p.text));
    ctx.set_visuals(visuals);
}

pub fn run(files: Vec<PathBuf>) -> eframe::Result {
    let window = egui::ViewportBuilder::default()
        .with_inner_size([1440.0, 900.0])
        .with_min_inner_size([1100.0, 700.0])
        .with_title(format!("Amber {}", crate::VERSION))
        .with_icon(
            eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon/amber-256.png"))
                .unwrap_or_default(),
        );
    #[cfg(not(target_os = "android"))]
    let window = drive::aside(window);
    let options = eframe::NativeOptions {
        viewport: window,
        #[cfg(target_os = "android")]
        android_app: crate::android::app(),
        renderer: eframe::Renderer::Glow,
        // egui leaves this at 0, which draws every triangle on top of the
        // last one, so you can see through the shell. 24 bits is what the
        // glow 3D sample and the slicer viewports use.
        depth_buffer: 24,
        // The cut cap uses the stencil buffer, the same way a model viewer
        // fills a clip plane. egui does not read it.
        stencil_buffer: 8,
        // Left at 0 so a machine without multisample still opens the window.
        multisampling: 0,
        persistence_path: (cfg!(target_os = "android")
            || std::env::var_os("AMBER_DATA").is_some_and(|dir| !dir.is_empty()))
        .then(crate::data_dir)
        .flatten()
        .inspect(|dir| {
            let _ = std::fs::create_dir_all(dir);
        })
        .map(|dir| dir.join("app.ron")),
        ..Default::default()
    };
    eframe::run_native(
        "Amber",
        options,
        Box::new(move |cc| {
            let mut app = AmberApp::new(cc);
            if crate::update::takes_over() {
                app.take_over();
            }
            app.open_files(files);
            Ok(Box::new(app))
        }),
    )
}

/// Applies a plain click or Shift+click on support `id` to the multi-selection
/// set and active `Selection`, returning the updated `Selection`.
fn toggle_support_selection(
    selected: &mut HashSet<u64>,
    current: Selection,
    id: u64,
    owner: Option<u64>,
    shift: bool,
) -> Selection {
    if shift {
        if let Selection::Support(prev) = current {
            selected.insert(prev);
        }
        if !selected.remove(&id) {
            selected.insert(id);
            Selection::Support(id)
        } else if let Some(&other) = selected.iter().min() {
            Selection::Support(other)
        } else {
            owner.map_or(Selection::None, Selection::Object)
        }
    } else {
        selected.clear();
        selected.insert(id);
        Selection::Support(id)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        HashSet, Selection, keys, mac_keys, read_number, sanitize_filename,
        toggle_support_selection,
    };

    #[test]
    fn shift_click_toggles_support_selection() {
        let mut set = HashSet::new();
        // Plain click selects one tip.
        let sel = toggle_support_selection(&mut set, Selection::None, 10, Some(1), false);
        assert_eq!(sel, Selection::Support(10));
        assert_eq!(set, HashSet::from([10]));

        // Shift+click adds a second tip (even if the first lived only in `current`).
        set.clear();
        let sel = toggle_support_selection(&mut set, Selection::Support(10), 20, Some(1), true);
        assert_eq!(sel, Selection::Support(20));
        assert_eq!(set, HashSet::from([10, 20]));

        // Shift+click on an already selected tip removes it and falls back to the remaining tip.
        let sel = toggle_support_selection(&mut set, sel, 20, Some(1), true);
        assert_eq!(sel, Selection::Support(10));
        assert_eq!(set, HashSet::from([10]));

        // Shift+click on the last tip clears the selection and returns to its owner model.
        let sel = toggle_support_selection(&mut set, sel, 10, Some(1), true);
        assert_eq!(sel, Selection::Object(1));
        assert!(set.is_empty());

        // Plain click replaces an existing multi-selection with just the clicked tip.
        set.insert(10);
        set.insert(20);
        let sel = toggle_support_selection(&mut set, Selection::Support(20), 30, Some(1), false);
        assert_eq!(sel, Selection::Support(30));
        assert_eq!(set, HashSet::from([30]));
    }

    #[test]
    fn print_file_names_are_plain_ascii() {
        assert_eq!(
            sanitize_filename("Drachenkönig", "ctb"),
            "Drachenkoenig.ctb"
        );
        assert_eq!(sanitize_filename("Straße.stl", "goo"), "Strasse.goo");
        assert_eq!(sanitize_filename("Чайка", "ctb"), "Chayka.ctb");
        assert_eq!(sanitize_filename("Ωμέγα", "ctb"), "Omega.ctb");
        assert_eq!(
            sanitize_filename("  my  model (2)  ", "sl1"),
            "my_model_2.sl1"
        );
        assert_eq!(sanitize_filename("Æsir Łódź", "pm3m"), "AEsir_Lodz.pm3m");
        assert_eq!(sanitize_filename("🐉", "ctb"), "print.ctb");
    }

    #[test]
    fn numbers_read_with_a_decimal_comma_or_point() {
        assert_eq!(read_number("0,05"), Some(0.05));
        assert_eq!(read_number("0.05"), Some(0.05));
        assert_eq!(read_number(" 12,5 "), Some(12.5));
        assert_eq!(read_number("\u{2212}3,5"), Some(-3.5));
        assert_eq!(read_number("+7"), Some(7.0));
        assert_eq!(read_number("1,234.5"), Some(1234.5));
        assert_eq!(read_number("1,234,567"), Some(1234567.0));
        assert_eq!(read_number("1 234,5"), Some(1234.5));
        assert_eq!(read_number("abc"), None);
        assert_eq!(read_number(""), None);
    }

    #[test]
    fn shortcuts_name_the_command_key_on_a_mac() {
        assert_eq!(
            mac_keys("Ctrl+O open    Ctrl+Shift+S save the plate    Delete remove"),
            "⌘O open    Shift+⌘S save the plate    Delete remove"
        );
        assert_eq!(mac_keys("Ctrl-drag: snap to 15°"), "⌘-drag: snap to 15°");
        let undo = keys("Undo pixel edit (Ctrl+Z)");
        if cfg!(target_os = "macos") {
            assert_eq!(undo, "Undo pixel edit (⌘Z)");
        } else {
            assert_eq!(undo, "Undo pixel edit (Ctrl+Z)");
        }
    }
}
