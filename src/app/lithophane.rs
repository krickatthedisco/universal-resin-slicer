//! The Lithophane tool: pictures made into plates, lamps, cubes and globes
//! that show them when lit from behind.
//!
//! The panel takes the pictures and the shape, and shows the lithophane lit
//! from behind as the settings change. Made in the background, it lands on
//! the plate as models of its own. While those models are there and
//! unchanged, changing a setting makes them again in place, so the plate
//! shows the lithophane in the round as it is tuned.

use super::design::mm_field;
use super::*;
use crate::litho::{
    self, CordSide, Fit, Fitting, FrameStyle, Hanger, Light, Litho, Outline, Picture, ReliefCurve,
    Shape, Socket, Stand, Top,
};
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};

/// Samples along the preview's longer side, or along each side of a cube
/// or prism: about a sample every 0.15 mm on a 100 mm plate.
const PREVIEW_SAMPLES: u32 = 720;
/// The preview's height on screen at most, in points.
const PREVIEW_HEIGHT: f32 = 340.0;
/// The side of a picture's thumbnail, in points.
const THUMB: f32 = 44.0;
/// How long the settings stay put before the plate's lithophane is made
/// again.
const SETTLE: Duration = Duration::from_millis(450);
/// The kinds of picture the file picker offers.
const PICTURE_KINDS: [&str; 9] = [
    "png", "jpg", "jpeg", "bmp", "webp", "tga", "tif", "tiff", "gif",
];

/// Work done off the main thread, and its answer once there is one. The
/// window is woken when it is done, so the answer shows without waiting
/// for the mouse to move.
pub(super) struct Job<T> {
    /// What it was started for.
    pub(super) key: u64,
    done: Arc<Mutex<Option<Result<T, String>>>>,
}

impl<T: Send + 'static> Job<T> {
    pub(super) fn start(
        key: u64,
        ctx: &egui::Context,
        work: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
    ) -> Self {
        let ctx = ctx.clone();
        Self::quiet(key, work, move || ctx.request_repaint())
    }

    /// As [`Job::start`], where there is no window at hand: `wake` is
    /// called when it is done.
    pub(super) fn quiet(
        key: u64,
        work: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
        wake: impl FnOnce() + Send + 'static,
    ) -> Self {
        let done = Arc::new(Mutex::new(None));
        let slot = Arc::clone(&done);
        std::thread::spawn(move || {
            let answer = crate::in_work_pool(move || {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(work))
            })
            .unwrap_or_else(|_| Err(anyhow::anyhow!("the work stopped unexpectedly")))
            .map_err(|err| format!("{err:#}"));
            if let Ok(mut slot) = slot.lock() {
                *slot = Some(answer);
            }
            wake();
        });
        Job { key, done }
    }

    pub(super) fn take(&self) -> Option<Result<T, String>> {
        self.done.lock().ok().and_then(|mut slot| slot.take())
    }
}

/// A picture chosen for a side or for the lid.
struct Chosen {
    /// The file's name without its suffix.
    name: String,
    /// Original file path on disk, for copying into an exported folder.
    path: Option<PathBuf>,
    picture: Arc<Picture>,
    /// Tells this picture from every other, so a change of picture is a
    /// change of lithophane.
    serial: u64,
    thumb: Option<egui::TextureHandle>,
}

/// The preview on screen, and what it was made from.
struct Shown {
    key: u64,
    texture: egui::TextureHandle,
    extent: [f32; 3],
    /// Its height without a stand, base or loop.
    tall: f32,
    notes: Vec<String>,
}

/// A lithophane being made for the plate.
struct Making {
    job: Job<litho::Made>,
    started: Instant,
    /// The models it takes the place of when the plate's lithophane is made
    /// again; none to add new models.
    replace: Option<Vec<u64>>,
    /// What to call new models.
    name: String,
}

/// The lithophane on the plate that this tool made last: its models, their
/// meshes as the tool left them, and what it was made from.
struct OnPlate {
    ids: Vec<u64>,
    revs: Vec<u64>,
    key: u64,
}

/// Where a picture goes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Slot {
    Side(usize),
    Lid,
}

/// The Lithophane tool's settings, pictures and work under way.
impl Lithophane {
    pub(super) fn working(&self) -> bool {
        self.looking.is_some()
            || self.making.is_some()
            || self.exporting.is_some()
            || !self.loading.is_empty()
    }
}

pub(super) struct Lithophane {
    pub(super) settings: Litho,
    /// A picture for each side that takes one. A side without its own
    /// takes the first picture there is.
    sides: Vec<Option<Chosen>>,
    lid: Option<Chosen>,
    /// Pictures being read, and where each goes.
    loading: Vec<(Slot, PathBuf, Job<Picture>)>,
    next_serial: u64,
    shown: Option<Shown>,
    /// The preview shown large in a window of its own.
    enlarged: bool,
    looking: Option<Job<litho::Preview>>,
    /// Why the last preview could not be made.
    trouble: Option<String>,
    making: Option<Making>,
    exporting: Option<(Job<litho::ExportedFolder>, Instant)>,
    on_plate: Option<OnPlate>,
    /// Make the plate's lithophane again as the settings change.
    follow: bool,
    /// The settings and pictures as last seen, and when they changed.
    seen: u64,
    changed_at: Instant,
}

impl Default for Lithophane {
    fn default() -> Self {
        Self::with_settings(Litho::for_shape(Shape::Flat, &Litho::default()))
    }
}

/// The pictures for each side, with their serials.
type Pictures = Vec<(u64, Arc<Picture>)>;

impl Lithophane {
    pub(super) fn with_settings(settings: Litho) -> Self {
        Lithophane {
            settings,
            sides: Vec::new(),
            lid: None,
            loading: Vec::new(),
            next_serial: 1,
            shown: None,
            enlarged: false,
            looking: None,
            trouble: None,
            making: None,
            exporting: None,
            on_plate: None,
            follow: true,
            seen: 0,
            changed_at: Instant::now(),
        }
    }

    /// The picture for each side, in order round the lamp: a side without
    /// its own takes the first chosen. Empty while none is chosen.
    fn pictures(&self) -> Pictures {
        let Some(first) = self.sides.iter().flatten().next() else {
            return Vec::new();
        };
        (0..self.settings.panels())
            .map(|j| {
                let c = self.sides.get(j).and_then(Option::as_ref).unwrap_or(first);
                (c.serial, Arc::clone(&c.picture))
            })
            .collect()
    }

    /// The lid's picture, when the cube has a lid: its own, or else the
    /// first chosen, as a side without its own takes.
    fn lid_picture(&self) -> Option<(u64, Arc<Picture>)> {
        if !self.settings.has_lid() {
            return None;
        }
        self.lid
            .as_ref()
            .or_else(|| self.sides.iter().flatten().next())
            .map(|c| (c.serial, Arc::clone(&c.picture)))
    }

    /// What the lithophane is made from, as a number that changes with it.
    fn key(&self, pictures: &Pictures, lid: Option<u64>) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        serde_json::to_string(&self.settings.sanitized())
            .unwrap_or_default()
            .hash(&mut h);
        for (serial, _) in pictures {
            serial.hash(&mut h);
        }
        lid.hash(&mut h);
        h.finish()
    }

    /// The name of the first picture chosen.
    fn picture_name(&self) -> Option<&str> {
        self.sides.iter().flatten().next().map(|c| c.name.as_str())
    }

    fn slot_mut(&mut self, slot: Slot) -> &mut Option<Chosen> {
        match slot {
            Slot::Side(j) => {
                if self.sides.len() <= j {
                    self.sides.resize_with(j + 1, || None);
                }
                &mut self.sides[j]
            }
            Slot::Lid => &mut self.lid,
        }
    }

    /// Source image paths chosen for the sides and lid, in order.
    fn source_paths(&self) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        for c in self.sides.iter().flatten() {
            if let Some(p) = &c.path {
                paths.push(p.clone());
            }
        }
        if self.settings.has_lid()
            && let Some(p) = self.lid.as_ref().and_then(|c| c.path.as_ref())
        {
            paths.push(p.clone());
        }
        paths
    }

    /// Puts `picture` in `slot`.
    fn put(&mut self, slot: Slot, name: String, path: Option<PathBuf>, picture: Picture) {
        let serial = self.next_serial;
        self.next_serial += 1;
        *self.slot_mut(slot) = Some(Chosen {
            name,
            path,
            picture: Arc::new(picture),
            serial,
            thumb: None,
        });
    }
}

/// What each side's picture is called in the panel.
fn side_names(s: &Litho) -> Vec<String> {
    match s.shape {
        Shape::Cube if !s.panorama => ["Front", "Right side", "Back", "Left side"]
            .map(String::from)
            .to_vec(),
        Shape::Prism if !s.panorama => (1..=s.sides.clamp(3, 12))
            .map(|n| {
                if n == 1 {
                    "Side 1, the front".to_string()
                } else {
                    format!("Side {n}")
                }
            })
            .collect(),
        _ => vec!["Picture".to_string()],
    }
}

fn shape_icon(shape: Shape) -> &'static str {
    use egui_phosphor::regular as icon;
    match shape {
        Shape::Flat => icon::IMAGE_SQUARE,
        Shape::Curved => icon::BEZIER_CURVE,
        Shape::Cylinder => icon::CYLINDER,
        Shape::Lampshade => icon::LAMP,
        Shape::Prism => icon::HEXAGON,
        Shape::Cube => icon::CUBE,
        Shape::Globe => icon::GLOBE,
    }
}

/// A drop-down of choices with a label before it. True when it changed.
fn choice<T: Copy + PartialEq>(
    ui: &mut egui::Ui,
    label: &str,
    value: &mut T,
    all: &[T],
    name: impl Fn(T) -> &'static str,
    tip: &str,
) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.label(label);
        egui::ComboBox::from_id_salt(("litho", label))
            .selected_text(name(*value))
            .show_ui(ui, |ui| {
                for &option in all {
                    changed |= ui.selectable_value(value, option, name(option)).changed();
                }
            })
            .response
            .on_hover_text(tip);
    });
    changed
}

/// A height that can follow the picture: 0 is "follow".
fn height_field(ui: &mut egui::Ui, height: &mut f32, now: Option<f32>, tip: &str) {
    let mut follow = *height <= 0.0;
    if ui
        .checkbox(&mut follow, "Height follows the picture")
        .on_hover_text("Height from the width and the picture's proportions")
        .changed()
    {
        *height = if follow {
            0.0
        } else {
            now.map_or(100.0, |h| h.round().max(10.0))
        };
    }
    if !follow {
        mm_field(ui, "height", height, 10.0..=800.0, tip);
    }
}

/// A slider with a hover.
fn slider(ui: &mut egui::Ui, slider: egui::Slider, tip: &str) {
    ui.add(slider.update_while_editing(false))
        .on_hover_text(tip);
}

/// Whether a box `size` big fits on `plate`, turned either way across it.
fn fits(size: [f32; 3], plate: Vec3) -> bool {
    let [x, y, z] = size;
    z <= plate.z + 0.01
        && ((x <= plate.x + 0.01 && y <= plate.y + 0.01)
            || (x <= plate.y + 0.01 && y <= plate.x + 0.01))
}

impl AmberApp {
    pub(super) fn lithophane_ui(&mut self, ui: &mut egui::Ui) {
        use egui_phosphor::regular as icon;
        ui.heading(format!("{}  Lithophane", icon::IMAGE));
        self.litho_presets(ui);
        self.litho_shapes(ui);
        ui.separator();
        self.litho_pictures(ui);
        let pictures = self.litho.pictures();
        let lid = self.litho.lid_picture();
        let key = self
            .litho
            .key(&pictures, lid.as_ref().map(|(serial, _)| *serial));
        if key != self.litho.seen {
            self.litho.seen = key;
            self.litho.changed_at = Instant::now();
        }
        if pictures.is_empty() {
            ui.separator();
            self.litho_settings(ui);
            return;
        }
        self.litho_look(ui, &pictures, lid.as_ref().map(|(_, p)| Arc::clone(p)), key);
        self.litho_action(ui, key, &pictures, lid.as_ref());
        ui.separator();
        self.litho_settings(ui);
    }

    /// Ready-made designs to start from.
    fn litho_presets(&mut self, ui: &mut egui::Ui) {
        let mut picked = None;
        ui.horizontal(|ui| {
            ui.label("Preset");
            egui::ComboBox::from_id_salt("litho-preset")
                .selected_text("Choose…")
                .show_ui(ui, |ui| {
                    for (name, label) in Litho::PRESETS {
                        if ui.selectable_label(false, label).clicked() {
                            picked = Some(name);
                        }
                    }
                })
                .response
                .on_hover_text(
                    "Sets shape, size and fitting · keeps thickness and picture settings",
                );
        });
        if let Some(name) = picked
            && let Some(preset) = Litho::preset(name)
        {
            self.litho.settings = preset.with_look_of(&self.litho.settings);
        }
    }

    /// The shapes, one button each.
    fn litho_shapes(&mut self, ui: &mut egui::Ui) {
        let s = &mut self.litho.settings;
        ui.horizontal_wrapped(|ui| {
            for &shape in Shape::ALL {
                let on = s.shape == shape;
                if ui
                    .selectable_label(on, format!("{}  {}", shape_icon(shape), shape.label()))
                    .on_hover_text(shape.about())
                    .clicked()
                    && !on
                {
                    // Each shape starts from its own design: a cube is a
                    // light box with a lid and a socket in its back.
                    *s = Litho::for_shape(shape, s);
                }
            }
        });
    }

    /// The pictures: one for each side that takes one, and the lid's.
    fn litho_pictures(&mut self, ui: &mut egui::Ui) {
        use egui_phosphor::regular as icon;
        let names = side_names(&self.litho.settings);
        let several = names.len() > 1;
        let mut pick = None;
        let mut pick_many = false;
        let mut clear = None;
        let any = self.litho.sides.iter().flatten().next().is_some();
        if !any {
            ui.label("Open or drop a picture · high contrast works best");
        }
        let mut rows: Vec<(Slot, String)> = names
            .into_iter()
            .enumerate()
            .map(|(j, name)| (Slot::Side(j), name))
            .collect();
        // Lit through its back, a cube's back is plain.
        if self.litho.settings.lit_from_back() {
            rows.retain(|(slot, _)| !matches!(slot, Slot::Side(2)));
        }
        if self.litho.settings.has_lid() {
            rows.push((Slot::Lid, "Top · the lid".to_string()));
        }
        let ctx = ui.ctx().clone();
        let mut turn = None;
        let base_turn = self.litho.settings.tone.turn;
        for (slot, label) in rows {
            let first = matches!(slot, Slot::Side(0));
            let quarters = match slot {
                Slot::Side(j) => self.litho.settings.turn_of(j),
                Slot::Lid => self.litho.settings.lid_turn,
            };
            let chosen = self.litho.slot_mut(slot);
            ui.horizontal(|ui| {
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(THUMB, THUMB), egui::Sense::hover());
                ui.painter()
                    .rect_filled(rect, 3.0, ui.visuals().extreme_bg_color);
                if let Some(c) = chosen.as_mut() {
                    let thumb = c.thumb.get_or_insert_with(|| {
                        let (size, bytes) = c.picture.thumbnail(96);
                        ctx.load_texture(
                            format!("litho-thumb-{}", c.serial),
                            egui::ColorImage::from_gray(size, &bytes),
                            egui::TextureOptions::LINEAR,
                        )
                    });
                    let size = thumb.resolution_vec2();
                    let k = THUMB / size.x.max(size.y);
                    let image = egui::Rect::from_center_size(rect.center(), size * k);
                    let quarter = (base_turn + quarters) % 4;
                    egui::Image::new((thumb.id(), image.size()))
                        .corner_radius(3.0)
                        .rotate(
                            f32::from(quarter) * std::f32::consts::FRAC_PI_2,
                            egui::Vec2::splat(0.5),
                        )
                        .paint_at(ui, image);
                }
                ui.vertical(|ui| {
                    ui.strong(&label);
                    match chosen.as_ref() {
                        Some(c) => {
                            ui.label(
                                egui::RichText::new(format!(
                                    "{}, {} × {}",
                                    c.name, c.picture.width, c.picture.height
                                ))
                                .weak(),
                            );
                        }
                        None if matches!(slot, Slot::Lid) && !any => {
                            ui.label(egui::RichText::new("Plain").weak());
                        }
                        None if any && !first => {
                            ui.label(egui::RichText::new("Same as the first").weak());
                        }
                        None => {}
                    }
                    ui.horizontal(|ui| {
                        let text = if chosen.is_some() {
                            format!("{}  Another…", icon::FOLDER_OPEN)
                        } else {
                            format!("{}  Choose…", icon::FOLDER_OPEN)
                        };
                        if ui
                            .button(text)
                            .on_hover_text("PNG, JPEG, BMP, WebP, TGA, TIFF, GIF")
                            .clicked()
                        {
                            pick = Some(slot);
                        }
                        if chosen.is_some()
                            && ui
                                .button(icon::X)
                                .named("Remove picture")
                                .on_hover_text("Remove picture")
                                .clicked()
                        {
                            clear = Some(slot);
                        }
                        if any {
                            if ui
                                .button(icon::ARROW_COUNTER_CLOCKWISE)
                                .named("Turn picture left")
                                .on_hover_text("Turn this picture left 90°")
                                .clicked()
                            {
                                turn = Some((slot, (quarters + 3) % 4));
                            }
                            if ui
                                .button(icon::ARROW_CLOCKWISE)
                                .named("Turn picture right")
                                .on_hover_text("Turn this picture right 90°")
                                .clicked()
                            {
                                turn = Some((slot, (quarters + 1) % 4));
                            }
                            if quarters != 0 {
                                ui.label(
                                    egui::RichText::new(format!("{}°", u32::from(quarters) * 90))
                                        .weak(),
                                );
                            }
                        }
                    });
                });
            });
        }
        if several
            && ui
                .button(format!("{}  Pictures for each side…", icon::IMAGES))
                .on_hover_text("Pick several · placed round the sides in name order")
                .clicked()
        {
            pick_many = true;
        }
        if let Some(slot) = clear {
            *self.litho.slot_mut(slot) = None;
        }
        match turn {
            Some((Slot::Side(j), quarters)) => self.litho.settings.set_turn(j, quarters),
            Some((Slot::Lid, quarters)) => self.litho.settings.lid_turn = quarters,
            None => {}
        }
        if let Some(slot) = pick {
            self.litho_choose(match slot {
                Slot::Side(side) => Some(side),
                Slot::Lid => None,
            });
        }
        if pick_many {
            self.litho_choose_many();
        }
    }

    /// Asks for a picture for a side, or for the lid.
    pub(super) fn litho_choose(&mut self, side: Option<usize>) {
        let slot = side.map_or(Slot::Lid, Slot::Side);
        let Some(path) = FileDialog::new(Ask::LithoPicture(side))
            .add_filter("Pictures", &PICTURE_KINDS)
            .pick_file()
        else {
            return;
        };
        self.litho_take(slot, &path);
    }

    /// Asks for pictures for the sides, first to last.
    pub(super) fn litho_choose_many(&mut self) {
        let Some(mut paths) = FileDialog::new(Ask::LithoPictures)
            .add_filter("Pictures", &PICTURE_KINDS)
            .pick_files()
        else {
            return;
        };
        paths.sort();
        let panels = self.litho.settings.panels();
        for (j, path) in paths.iter().take(panels).enumerate() {
            self.litho_take(Slot::Side(j), path);
        }
        if paths.len() > panels {
            self.status = format!("Used the first {panels} pictures · one per side");
        }
    }

    /// Reads the picture at `path` into `slot`.
    fn litho_take(&mut self, slot: Slot, path: &std::path::Path) {
        let from = path.to_path_buf();
        // Away from the window: a camera's picture takes a moment.
        let job = Job::quiet(0, move || Picture::open(&from), || {});
        self.litho.loading.retain(|(other, ..)| *other != slot);
        self.litho.loading.push((slot, path.to_path_buf(), job));
        self.status = "Reading the picture…".into();
    }

    /// Puts pictures in their places as they are read.
    fn poll_pictures(&mut self, ctx: &egui::Context) {
        for (slot, path, job) in std::mem::take(&mut self.litho.loading) {
            match job.take() {
                None => self.litho.loading.push((slot, path, job)),
                Some(Ok(picture)) => {
                    let name = path.file_stem().map_or_else(
                        || "Picture".to_string(),
                        |n| n.to_string_lossy().into_owned(),
                    );
                    self.status = format!("Loaded {name}");
                    self.litho.put(slot, name, Some(path), picture);
                }
                Some(Err(err)) => self.status = format!("Could not read the picture: {err}"),
            }
        }
        if !self.litho.loading.is_empty() {
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        }
    }

    /// Takes a picture dropped on the window or opened with Amber, for the
    /// first side still without one. False when the file is not a picture.
    pub(super) fn litho_dropped(&mut self, path: &std::path::Path) -> bool {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        if !PICTURE_KINDS.contains(&ext.as_str()) {
            return false;
        }
        // The first side without a picture, or the first side.
        let panels = self.litho.settings.panels();
        let free = (0..panels)
            .find(|&j| {
                self.litho.sides.get(j).is_none_or(Option::is_none)
                    && !self.litho.loading.iter().any(|l| l.0 == Slot::Side(j))
            })
            .unwrap_or(0);
        self.litho_take(Slot::Side(free), path);
        true
    }

    /// The lithophane lit from behind, its size, and anything to watch.
    fn litho_look(
        &mut self,
        ui: &mut egui::Ui,
        pictures: &Pictures,
        lid: Option<Arc<Picture>>,
        key: u64,
    ) {
        use egui_phosphor::regular as icon;
        // A finished preview goes on screen.
        if let Some(job) = &self.litho.looking
            && let Some(answer) = job.take()
        {
            let done = job.key;
            self.litho.looking = None;
            match answer {
                Ok(look) => {
                    let image = egui::ColorImage::from_rgba_unmultiplied(look.size, &look.rgba);
                    let texture =
                        ui.ctx()
                            .load_texture("litho-preview", image, egui::TextureOptions::LINEAR);
                    self.litho.shown = Some(Shown {
                        key: done,
                        texture,
                        extent: look.extent,
                        tall: look.sheet[2],
                        notes: look.notes,
                    });
                    self.litho.trouble = None;
                }
                Err(err) => self.litho.trouble = Some(err),
            }
        }
        // One at a time, always for the latest settings.
        let stale = self.litho.shown.as_ref().is_none_or(|s| s.key != key);
        if stale && self.litho.looking.is_none() {
            let sides: Vec<Arc<Picture>> = pictures.iter().map(|(_, p)| Arc::clone(p)).collect();
            let settings = self.litho.settings.clone();
            self.litho.looking = Some(Job::start(key, ui.ctx(), move || {
                litho::preview_with_lid(&sides, lid.as_deref(), &settings, PREVIEW_SAMPLES)
            }));
        }
        if self.litho.looking.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(40));
        }
        let Some(shown) = &self.litho.shown else {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Rendering…");
            });
            return;
        };
        let size = shown.texture.resolution_vec2();
        let width = ui.available_width();
        let k = (width / size.x).min(PREVIEW_HEIGHT / size.y);
        let (rect, response) = ui.allocate_exact_size(
            egui::vec2(width, (size.y * k).max(40.0) + 12.0),
            egui::Sense::click(),
        );
        if ui.is_rect_visible(rect) {
            // A light box: dark round the lithophane, as it looks lit in a
            // dim room.
            ui.painter()
                .rect_filled(rect, 4.0, egui::Color32::from_rgb(28, 24, 20));
            let image = egui::Rect::from_center_size(rect.center(), size * k);
            egui::Image::new((shown.texture.id(), image.size())).paint_at(ui, image);
        }
        if response.clicked() {
            self.litho.enlarged = !self.litho.enlarged;
        }
        let about = match self.litho.settings.shape {
            Shape::Cube | Shape::Prism if !self.litho.settings.panorama => {
                "Backlit, each side with a picture seen from outside, then the lid · click to see it large"
            }
            shape if shape.lamp() => {
                "Backlit, unrolled flat, seen from outside · click to see it large"
            }
            _ => "Backlit preview · click to see it large",
        };
        if self.litho.enlarged {
            let texture = shown.texture.clone();
            let mut open = true;
            super::touch::window(
                ui.ctx(),
                egui::Window::new("Lithophane, lit from behind")
                    .open(&mut open)
                    .default_size(egui::vec2(900.0, 640.0))
                    .resizable(true),
                false,
            )
            .show(ui.ctx(), |ui| {
                let size = texture.resolution_vec2();
                let room = ui.available_size();
                let k = (room.x / size.x).min(room.y / size.y).min(2.0);
                let (rect, _) = ui.allocate_exact_size(room, egui::Sense::hover());
                ui.painter()
                    .rect_filled(rect, 4.0, egui::Color32::from_rgb(28, 24, 20));
                let image = egui::Rect::from_center_size(rect.center(), size * k);
                egui::Image::new((texture.id(), image.size())).paint_at(ui, image);
            });
            self.litho.enlarged = open;
        }
        response.on_hover_text(about);
        let [x, y, z] = shown.extent;
        let mut size_line = format!("{x:.0} × {y:.0} × {z:.0} mm as printed");
        if self.litho.settings.has_lid() {
            size_line.push_str(", and a lid");
        }
        ui.label(size_line)
            .on_hover_text("Width × depth × height on the plate, with stand, base or loop");
        let plate = self.plate();
        if !fits(shown.extent, plate) {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                format!(
                    "{}  Larger than the build volume ({:.0} × {:.0} × {:.0} mm) · make it smaller or lay it another way",
                    icon::WARNING,
                    plate.x,
                    plate.y,
                    plate.z
                ),
            );
        }
        for note in &shown.notes {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                format!("{}  {note}", icon::WARNING),
            );
        }
        if let Some(trouble) = &self.litho.trouble {
            ui.colored_label(ui.visuals().warn_fg_color, trouble);
        }
    }

    /// Checks the lithophane this tool put on the plate is still there as
    /// it left it, and forgets it otherwise: models changed by hand, undone
    /// or deleted are not made again over the top.
    fn litho_link(&mut self) -> Option<(Vec<u64>, u64)> {
        let on = self.litho.on_plate.as_ref()?;
        let same = on
            .ids
            .iter()
            .zip(&on.revs)
            .all(|(&id, &rev)| self.doc.object(id).is_some_and(|o| o.mesh_rev == rev));
        if !same {
            self.litho.on_plate = None;
            return None;
        }
        Some((on.ids.clone(), on.key))
    }

    /// Add to the plate, or bring the plate's lithophane up to date.
    fn litho_action(
        &mut self,
        ui: &mut egui::Ui,
        key: u64,
        pictures: &Pictures,
        lid: Option<&(u64, Arc<Picture>)>,
    ) {
        use egui_phosphor::regular as icon;
        let link = if self.litho.making.is_none() {
            self.litho_link()
        } else {
            self.litho
                .on_plate
                .as_ref()
                .map(|on| (on.ids.clone(), on.key))
        };
        if let Some(making) = &self.litho.making {
            ui.horizontal(|ui| {
                ui.spinner();
                let seconds = making.started.elapsed().as_secs();
                let what = if making.replace.is_some() {
                    "Updating lithophane"
                } else {
                    "Making lithophane"
                };
                if seconds >= 2 {
                    ui.label(format!("{what}… {seconds} s"));
                } else {
                    ui.label(format!("{what}…"));
                }
            });
        } else {
            let primary = egui::Color32::from_rgb(176, 92, 32);
            let mut add = false;
            let mut update = None;
            match &link {
                Some((ids, made)) if *made != key => {
                    if ui
                        .add(
                            egui::Button::new(format!(
                                "{}  Update lithophane",
                                icon::ARROWS_CLOCKWISE
                            ))
                            .fill(primary),
                        )
                        .on_hover_text("Rebuild in place with these settings")
                        .clicked()
                    {
                        update = Some(ids.clone());
                    }
                }
                Some(_) => {
                    ui.label(egui::RichText::new("Up to date").weak());
                }
                None => {
                    if ui
                        .add(
                            egui::Button::new(format!("{}  Add lithophane", icon::PLUS))
                                .fill(primary),
                        )
                        .clicked()
                    {
                        add = true;
                    }
                }
            }
            if link.is_some()
                && ui
                    .button(format!("{}  Add another", icon::PLUS))
                    .on_hover_text("Add a new one beside it")
                    .clicked()
            {
                add = true;
            }
            // Made again by itself once the settings settle.
            let settled = self.litho.changed_at.elapsed() >= SETTLE
                && !ui.ctx().input(|i| i.pointer.any_down());
            if update.is_none()
                && !add
                && self.litho.follow
                && let Some((ids, made)) = &link
                && *made != key
            {
                if settled {
                    update = Some(ids.clone());
                } else {
                    ui.ctx().request_repaint_after(SETTLE);
                }
            }
            if add || update.is_some() {
                self.litho_make(ui.ctx(), update.filter(|_| !add), key, pictures, lid);
            }
        }
        if let Some((_, started)) = &self.litho.exporting {
            ui.horizontal(|ui| {
                ui.spinner();
                let seconds = started.elapsed().as_secs();
                if seconds >= 2 {
                    ui.label(format!("Exporting folder… {seconds} s"));
                } else {
                    ui.label("Exporting folder…");
                }
            });
        } else if ui
            .button(format!("{}  Export folder…", icon::EXPORT))
            .on_hover_text(
                "Save STLs, settings and copies of the source pictures into a folder named after the first picture",
            )
            .clicked()
            || files::ready(&Ask::LithoFolder)
        {
            self.litho_export_folder(ui.ctx(), key, pictures, lid);
        }
        ui.checkbox(
            &mut self.litho.follow,
            "Live update on the plate",
        )
        .on_hover_text(
            "Rebuild the last lithophane in place on each change · hand-edited models are left alone",
        );
    }

    /// Picks a project folder and writes the lithophane STLs, settings and
    /// copies of the source pictures into a subfolder named after the first
    /// picture.
    fn litho_export_folder(
        &mut self,
        ctx: &egui::Context,
        key: u64,
        pictures: &Pictures,
        lid: Option<&(u64, Arc<Picture>)>,
    ) {
        let mut dialog =
            FileDialog::new(Ask::LithoFolder).set_title("Project folder for lithophane export");
        let start_dir = self
            .plate_path
            .as_deref()
            .and_then(std::path::Path::parent)
            .map(PathBuf::from)
            .or_else(|| {
                self.litho
                    .source_paths()
                    .into_iter()
                    .next()
                    .and_then(|p| p.parent().map(PathBuf::from))
            });
        if let Some(dir) = start_dir {
            dialog = dialog.set_directory(dir);
        }
        let Some(parent) = dialog.pick_folder() else {
            return;
        };
        let sides: Vec<Arc<Picture>> = pictures.iter().map(|(_, p)| Arc::clone(p)).collect();
        let lid = lid.map(|(_, p)| Arc::clone(p));
        let settings = self.litho.settings.clone();
        let name = self
            .litho
            .picture_name()
            .unwrap_or("lithophane")
            .to_string();
        let sources = self.litho.source_paths();
        let job = Job::start(key, ctx, move || {
            let made = litho::make(&sides, lid.as_deref(), &settings)?;
            litho::export_folder(
                &made,
                &sides,
                lid.as_deref(),
                &settings,
                &name,
                &parent,
                &sources,
            )
        });
        self.litho.exporting = Some((job, Instant::now()));
    }

    /// Starts making the lithophane: new models, or new meshes for `replace`.
    fn litho_make(
        &mut self,
        ctx: &egui::Context,
        replace: Option<Vec<u64>>,
        key: u64,
        pictures: &Pictures,
        lid: Option<&(u64, Arc<Picture>)>,
    ) {
        let sides: Vec<Arc<Picture>> = pictures.iter().map(|(_, p)| Arc::clone(p)).collect();
        let lid = lid.map(|(_, p)| Arc::clone(p));
        let settings = self.litho.settings.clone();
        let name = match self.litho.picture_name() {
            Some(picture) => format!("Lithophane {picture}"),
            None => "Lithophane".to_string(),
        };
        let job = Job::start(key, ctx, move || {
            litho::make(&sides, lid.as_deref(), &settings)
        });
        self.litho.making = Some(Making {
            job,
            started: Instant::now(),
            replace,
            name,
        });
    }

    /// Puts a finished lithophane on the plate, or reports a finished folder export.
    pub(super) fn poll_lithophane(&mut self, ctx: &egui::Context) {
        self.poll_pictures(ctx);
        if let Some((job, _)) = &self.litho.exporting {
            if let Some(answer) = job.take() {
                self.litho.exporting = None;
                match answer {
                    Ok(exported) => {
                        self.status = format!(
                            "Exported {} ({} files)",
                            exported.dir.display(),
                            exported.files.len()
                        );
                    }
                    Err(err) => self.status = format!("Lithophane export failed: {err}"),
                }
                ctx.request_repaint();
            } else {
                ctx.request_repaint_after(Duration::from_millis(250));
            }
        }
        let Some(making) = &self.litho.making else {
            return;
        };
        let Some(answer) = making.job.take() else {
            // For the seconds counter; the job wakes the window when done.
            ctx.request_repaint_after(Duration::from_millis(250));
            return;
        };
        let Some(making) = self.litho.making.take() else {
            return;
        };
        match answer {
            Ok(made) => self.place_lithophane(made, making),
            Err(err) => self.status = format!("Lithophane failed: {err}"),
        }
        ctx.request_repaint();
    }

    fn place_lithophane(&mut self, made: litho::Made, making: Making) {
        let plate = self.plate();
        let updating = making.replace.is_some();
        let old = making.replace.unwrap_or_default();
        let count = made.pieces.len();
        let mut ids = Vec::new();
        let mut whole = true;
        let mut triangles = 0;
        let mut first_size = [0.0; 3];
        let mut group_lo = [f32::INFINITY; 3];
        let mut group_hi = [f32::NEG_INFINITY; 3];
        let mut piece_bounds = Vec::with_capacity(count);
        for piece in &made.pieces {
            let b = piece.mesh.bounds();
            if let Some((lo, hi)) = b {
                for axis in 0..3 {
                    group_lo[axis] = group_lo[axis].min(lo[axis]);
                    group_hi[axis] = group_hi[axis].max(hi[axis]);
                }
            }
            piece_bounds.push(b);
        }
        let group_size = if group_lo[0].is_finite() {
            [
                group_hi[0] - group_lo[0],
                group_hi[1] - group_lo[1],
                group_hi[2] - group_lo[2],
            ]
        } else {
            [0.0; 3]
        };
        let group_center = if group_lo[0].is_finite() {
            [
                (group_lo[0] + group_hi[0]) * 0.5,
                (group_lo[1] + group_hi[1]) * 0.5,
            ]
        } else {
            [0.0; 2]
        };
        let mut group_origin = None;
        for (i, (mut piece, bounds)) in made.pieces.into_iter().zip(piece_bounds).enumerate() {
            triangles += piece.mesh.triangle_count();
            let (size, offset) = bounds.map_or(([0.0; 3], [0.0; 2]), |(lo, hi)| {
                let cx = (lo[0] + hi[0]) * 0.5;
                let cy = (lo[1] + hi[1]) * 0.5;
                (
                    [hi[0] - lo[0], hi[1] - lo[1], hi[2] - lo[2]],
                    [cx - group_center[0], cy - group_center[1]],
                )
            });
            // Keep each scene object's local mesh centred on XY so its pivot
            // stays centred, while preserving the side-by-side layout in `at`.
            if let Some((lo, hi)) = bounds {
                piece
                    .mesh
                    .translate([-(lo[0] + hi[0]) * 0.5, -(lo[1] + hi[1]) * 0.5, 0.0]);
            }
            if i == 0 {
                first_size = size;
            }
            match old.get(i) {
                Some(&id) if self.doc.object(id).is_some() => {
                    if i == 0
                        && let Some(obj) = self.doc.object(id)
                    {
                        group_origin = Some(Vec3::new(
                            obj.position.x - offset[0],
                            obj.position.y - offset[1],
                            0.0,
                        ));
                    }
                    self.doc.replace_mesh(id, piece.mesh);
                    ids.push(id);
                }
                // Deleted while it was being made: left deleted.
                Some(_) => whole = false,
                None => {
                    let name = if i == 0 {
                        making.name.clone()
                    } else {
                        format!("{} {}", making.name, piece.name.to_lowercase())
                    };
                    let origin = *group_origin
                        .get_or_insert_with(|| self.free_spot(Vec3::from_array(group_size), plate));
                    let at = Vec3::new(origin.x + offset[0], origin.y + offset[1], 0.0);
                    ids.push(self.doc.add_solid(name, piece.mesh, at, None));
                }
            }
        }
        // A piece no longer made, such as a lid turned off, goes.
        for &id in old.iter().skip(count) {
            if self.doc.object(id).is_some() {
                self.doc.selection = Selection::Object(id);
                self.doc.delete_selection();
                self.picked.remove(&id);
            }
        }
        if !updating && let Some(&id) = ids.first() {
            self.picked.clear();
            self.picked.insert(id);
            self.doc.selection = Selection::Object(id);
        }
        self.litho.on_plate = whole.then(|| OnPlate {
            revs: ids
                .iter()
                .filter_map(|&id| self.doc.object(id).map(|o| o.mesh_rev))
                .collect(),
            ids,
            key: making.job.key,
        });
        self.export_name = default_export_name(&self.doc, self.machine.extension);
        self.invalidate_slice();
        let [x, y, z] = first_size;
        let mut status = if updating {
            format!(
                "Lithophane updated · {x:.0} × {y:.0} × {z:.0} mm · {} triangles",
                crate::cli::grouped(triangles)
            )
        } else {
            format!(
                "Lithophane added · {x:.0} × {y:.0} × {z:.0} mm · {} triangles · no supports needed",
                crate::cli::grouped(triangles)
            )
        };
        if count > 1 && !updating {
            if self.litho.settings.boxed() {
                status.push_str(" · light box beside it");
            } else {
                status.push_str(" · lid beside it");
            }
        }
        for note in made.notes {
            status.push(' ');
            status.push_str(&note);
        }
        self.status = status;
    }

    /// Every setting, in sections for what it changes.
    fn litho_settings(&mut self, ui: &mut egui::Ui) {
        let tall = self.litho.shown.as_ref().map(|s| s.tall);
        let s = &mut self.litho.settings;
        egui::CollapsingHeader::new("Size and shape")
            .id_salt("litho-size")
            .default_open(true)
            .show(ui, |ui| litho_size(ui, s, tall));
        egui::CollapsingHeader::new("Thickness")
            .id_salt("litho-thickness")
            .default_open(true)
            .show(ui, |ui| litho_thickness(ui, s));
        egui::CollapsingHeader::new("Picture")
            .id_salt("litho-picture")
            .show(ui, |ui| litho_tone(ui, s));
        let frame = match s.shape {
            Shape::Flat | Shape::Curved => "Frame",
            Shape::Globe => "Rim",
            _ => "Rims and corners",
        };
        egui::CollapsingHeader::new(frame)
            .id_salt("litho-frame")
            .show(ui, |ui| litho_frame(ui, s));
        if s.shape.lamp() {
            egui::CollapsingHeader::new("Light fitting")
                .id_salt("litho-fitting")
                .default_open(true)
                .show(ui, |ui| litho_fitting(ui, s));
        } else {
            let title = if s.shape == Shape::Flat {
                "Stand, hanger or light box"
            } else {
                "Stand and hanger"
            };
            egui::CollapsingHeader::new(title)
                .id_salt("litho-stand")
                .show(ui, |ui| litho_stand(ui, s));
        }
        ui.label(
            egui::RichText::new("White or natural resin · prints upright without supports").weak(),
        );
    }
}

/// The measurements that matter for the shape.
/// `tall` is how tall it comes out now, for a height that stops following
/// the picture.
fn litho_size(ui: &mut egui::Ui, s: &mut Litho, tall: Option<f32>) {
    match s.shape {
        Shape::Flat | Shape::Curved => {
            let curved = s.shape == Shape::Curved;
            mm_field(
                ui,
                "width",
                &mut s.width_mm,
                10.0..=600.0,
                if curved {
                    "Along the outside of the curve, frame included"
                } else {
                    "Frame included"
                },
            );
            height_field(ui, &mut s.height_mm, tall, "Frame included");
            choice(
                ui,
                "outline",
                &mut s.outline,
                &Outline::ALL,
                Outline::label,
                "Plate outline · the picture fills it, the frame follows it",
            );
            if s.outline == Outline::Star {
                slider(
                    ui,
                    decimal_slider(&mut s.star_points, 3..=24).text("points"),
                    "How many points the star has",
                );
                slider(
                    ui,
                    decimal_slider(&mut s.star_inner, 0.1..=0.95)
                        .text("inner corners")
                        .max_decimals(2),
                    "How far out the corners between the points are · small makes thin points",
                );
            }
            if s.outline == Outline::Rectangle {
                let most = s.width_mm * 0.5;
                mm_field(
                    ui,
                    "round corners",
                    &mut s.corner_mm,
                    0.0..=most,
                    "Corner radius",
                );
            }
            if curved {
                slider(
                    ui,
                    decimal_slider(&mut s.curve_deg, 5.0..=330.0)
                        .suffix("°")
                        .text("bend")
                        .max_decimals(0),
                    "Bend angle, picture outside · 120° stands alone, more wraps round a light",
                );
            }
        }
        Shape::Cylinder => {
            mm_field(
                ui,
                "diameter",
                &mut s.diameter_mm,
                20.0..=600.0,
                "Outside diameter",
            );
            height_field(ui, &mut s.height_mm, tall, "Rims included");
        }
        Shape::Lampshade => {
            mm_field(
                ui,
                "bottom across",
                &mut s.bottom_mm,
                20.0..=600.0,
                "Outside diameter at the bottom, as used",
            );
            mm_field(
                ui,
                "top across",
                &mut s.top_mm,
                10.0..=600.0,
                "Outside diameter at the top, as used",
            );
            height_field(ui, &mut s.height_mm, tall, "Upright, rims included");
        }
        Shape::Prism => {
            ui.add(
                decimal_slider(&mut s.sides, 3..=12)
                    .update_while_editing(false)
                    .text("sides"),
            );
            mm_field(
                ui,
                "side width",
                &mut s.side_mm,
                10.0..=400.0,
                "Each side, corner to corner, outside",
            );
            let n = s.sides.clamp(3, 12) as f32;
            let corners = s.side_mm / (std::f32::consts::PI / n).sin();
            let flats = s.side_mm / (std::f32::consts::PI / n).tan();
            ui.label(
                egui::RichText::new(format!(
                    "{corners:.0} mm across corners · {flats:.0} mm across sides"
                ))
                .weak(),
            );
            height_field(ui, &mut s.height_mm, tall, "Rims included");
            ui.checkbox(&mut s.panorama, "One picture all the way round")
                .on_hover_text("One wide picture across all sides");
        }
        Shape::Cube => {
            mm_field(
                ui,
                "width",
                &mut s.cube_mm[0],
                20.0..=400.0,
                "Front and back, outside",
            );
            mm_field(
                ui,
                "depth",
                &mut s.cube_mm[1],
                20.0..=400.0,
                "Sides, outside",
            );
            height_field(ui, &mut s.height_mm, tall, "Rims included, lid not");
            ui.checkbox(&mut s.panorama, "One picture all the way round")
                .on_hover_text("One wide picture across all four sides");
            ui.checkbox(&mut s.lid, "Make a lid")
                .on_hover_text("Separate lid for the top, with its own picture");
            if s.has_lid() {
                mm_field(
                    ui,
                    "lid fit",
                    &mut s.lid_fit_mm,
                    0.0..=3.0,
                    "Room above and below the lid in its groove · more if it is tight",
                );
                mm_field(
                    ui,
                    "lid groove",
                    &mut s.lid_groove_mm,
                    0.5..=8.0,
                    "How deep the slide-in lid groove reaches inward from the wall",
                );
            }
        }
        Shape::Globe => {
            mm_field(
                ui,
                "diameter",
                &mut s.globe_mm,
                30.0..=400.0,
                "Outside diameter",
            );
            let most = s.globe_mm * 0.95;
            mm_field(
                ui,
                "opening",
                &mut s.opening_mm,
                10.0..=most,
                "Hole underneath for the light · it stands on this",
            );
            choice(
                ui,
                "top",
                &mut s.top,
                Top::ALL,
                Top::label,
                "A top hole lets resin drain and air in while printing",
            );
            match s.top {
                Top::Vent => {
                    let most = s.globe_mm * 0.5;
                    mm_field(ui, "vent", &mut s.vent_mm, 2.0..=most, "Top hole diameter");
                }
                Top::Loop => {
                    mm_field(
                        ui,
                        "loop",
                        &mut s.hanger_mm,
                        1.0..=50.0,
                        "Inside of the loop, for a cord or hook",
                    );
                }
                Top::Closed => {}
            }
            ui.checkbox(&mut s.whole_sphere, "The picture covers the whole ball")
                .on_hover_text(
                    "For moons and world maps: a 2:1 picture stretched pole to pole · off: a band round the middle",
                );
        }
    }
}

/// How thick the relief is, and how fine.
fn litho_thickness(ui: &mut egui::Ui, s: &mut Litho) {
    mm_field(
        ui,
        "thinnest",
        &mut s.thinnest_mm,
        0.2..=10.0,
        "At white · thinner passes more light · under 0.6 mm breaks easily",
    );
    mm_field(
        ui,
        "thickest",
        &mut s.thickest_mm,
        0.3..=20.0,
        "At black · about 3 mm for white resin, less for gray or tinted",
    );
    slider(
        ui,
        decimal_slider(&mut s.step_mm, 0.03..=1.0)
            .logarithmic(true)
            .suffix(" mm")
            .text("resolution")
            .max_decimals(3),
        "Sample spacing (mm per pixel) · smaller gives sharper 12K/16K detail and more triangles",
    );
    ui.horizontal_wrapped(|ui| {
        for (label, val) in [
            ("Draft", 0.30_f32),
            ("Std", 0.15),
            ("Fine", 0.10),
            ("Ultra", 0.06),
            ("16K", 0.04),
        ] {
            let active = (s.step_mm - val).abs() < 0.005;
            if ui.selectable_label(active, label).clicked() {
                s.step_mm = val;
            }
        }
    });
    slider(
        ui,
        decimal_slider(&mut s.max_samples_m, 0.5..=12.0)
            .suffix(" M")
            .text("max detail budget")
            .max_decimals(1),
        "Maximum mesh sample budget in millions of vertices · raise for large high-res prints",
    );
    choice(
        ui,
        "relief curve",
        &mut s.relief_curve,
        ReliefCurve::ALL,
        ReliefCurve::label,
        "How brightness maps to thickness · Beer-Lambert models real resin light attenuation",
    );
    ui.checkbox(&mut s.negative, "Negative")
        .on_hover_text("Thick where the picture is light");
    ui.checkbox(&mut s.double_sided, "Double-sided relief")
        .on_hover_text("Splits the relief 50/50 across front and back faces, halving overhangs");
    if !s.double_sided {
        ui.checkbox(&mut s.relief_outside, "Relief on the outside")
            .on_hover_text("Relief out, smooth side to the light · usually the reverse");
    }
}

/// The picture's tone and how it sits.
fn litho_tone(ui: &mut egui::Ui, s: &mut Litho) {
    use egui_phosphor::regular as icon;
    let t = &mut s.tone;
    slider(
        ui,
        decimal_slider(&mut t.brightness, -1.0..=1.0)
            .text("brightness")
            .max_decimals(2),
        "Lighter is thinner overall",
    );
    slider(
        ui,
        decimal_slider(&mut t.contrast, -0.95..=0.95)
            .text("contrast")
            .max_decimals(2),
        "Spreads grays toward black and white",
    );
    slider(
        ui,
        decimal_slider(&mut t.gamma, 0.2..=5.0)
            .logarithmic(true)
            .text("gamma")
            .max_decimals(2),
        "Above 1 lightens mid-grays, below 1 darkens them",
    );
    slider(
        ui,
        decimal_slider(&mut t.black_point, 0.0..=0.6)
            .text("black point")
            .max_decimals(2),
        "Clip dark shadows below this level to full thickness",
    );
    slider(
        ui,
        decimal_slider(&mut t.white_point, 0.4..=1.0)
            .text("white point")
            .max_decimals(2),
        "Clip bright highlights above this level to minimum thickness",
    );
    slider(
        ui,
        decimal_slider(&mut t.blur_px, 0.0..=5.0)
            .suffix(" px")
            .text("smooth / denoise")
            .max_decimals(1),
        "Gaussian smoothing before height mapping · removes JPEG noise and fragile spikes",
    );
    slider(
        ui,
        decimal_slider(&mut t.sharpen, 0.0..=2.0)
            .text("sharpen")
            .max_decimals(2),
        "Unsharp mask to make portraits, eyes and fine edges pop when backlit",
    );
    ui.checkbox(&mut t.auto_levels, "Stretch to black and white")
        .on_hover_text("Darkest part to black, lightest to white · for dull photos");
    ui.horizontal_wrapped(|ui| {
        if ui
            .button(icon::ARROW_COUNTER_CLOCKWISE)
            .named("Turn picture left")
            .on_hover_text("Rotate left 90°")
            .clicked()
        {
            t.turn = (t.turn + 3) % 4;
        }
        if ui
            .button(icon::ARROW_CLOCKWISE)
            .named("Turn picture right")
            .on_hover_text("Rotate right 90°")
            .clicked()
        {
            t.turn = (t.turn + 1) % 4;
        }
        ui.label(format!("turned {}°", u32::from(t.turn % 4) * 90));
        ui.checkbox(&mut t.mirror, "Mirror")
            .on_hover_text("Flip horizontally");
        ui.checkbox(&mut t.flip_v, "Flip V")
            .on_hover_text("Flip vertically");
    });
    slider(
        ui,
        decimal_slider(&mut s.zoom, 0.5..=3.0)
            .suffix("×")
            .text("zoom")
            .max_decimals(2),
        "Zoom in or out on the picture inside its window",
    );
    let stretched = s.shape == Shape::Globe && s.whole_sphere;
    if !stretched {
        ui.horizontal_wrapped(|ui| {
            for fit in Fit::ALL {
                ui.radio_value(&mut s.fit, *fit, fit.label());
            }
        })
        .response
        .on_hover_text("When the picture's shape differs from its space");
    }
    if s.fit == Fit::Fill && !stretched {
        litho_crops(ui, s);
    }
    let goes_round = matches!(s.shape, Shape::Cylinder | Shape::Lampshade | Shape::Globe)
        || (matches!(s.shape, Shape::Prism | Shape::Cube) && s.panorama);
    if goes_round {
        slider(
            ui,
            decimal_slider(&mut s.repeat, 1..=12).text("times round"),
            "Repeats round the shape",
        );
    }
}

/// Which part of each picture shows when filling cuts some of it off.
fn litho_crops(ui: &mut egui::Ui, s: &mut Litho) {
    egui::CollapsingHeader::new("Which part shows")
        .id_salt("litho-crops")
        .show(ui, |ui| {
            ui.label(egui::RichText::new("When the picture is cut to fill its space").weak());
            let mut rows: Vec<(Option<usize>, String)> = side_names(s)
                .into_iter()
                .enumerate()
                .map(|(j, name)| (Some(j), name))
                .collect();
            if s.has_lid() {
                rows.push((None, "Lid".to_string()));
            }
            let several = rows.len() > 1;
            for (side, name) in rows {
                let mut crop = match side {
                    Some(j) => s.crop_of(j),
                    None => s.lid_crop,
                };
                if several {
                    ui.label(&name);
                }
                let mut changed = false;
                ui.horizontal(|ui| {
                    changed |= ui
                        .add(
                            decimal_slider(&mut crop[0], -1.0..=1.0)
                                .update_while_editing(false)
                                .max_decimals(2)
                                .text("left · right"),
                        )
                        .on_hover_text("Which part shows across: -1 the left edge, 1 the right")
                        .changed();
                });
                ui.horizontal(|ui| {
                    changed |= ui
                        .add(
                            decimal_slider(&mut crop[1], -1.0..=1.0)
                                .update_while_editing(false)
                                .max_decimals(2)
                                .text("bottom · top"),
                        )
                        .on_hover_text("Which part shows up and down: -1 the bottom, 1 the top")
                        .changed();
                });
                if changed {
                    match side {
                        Some(j) => s.set_crop(j, crop),
                        None => s.lid_crop = crop,
                    }
                }
            }
        });
}

/// The frame of a plate, or the rims of a lamp.
fn litho_frame(ui: &mut egui::Ui, s: &mut Litho) {
    let plate = matches!(s.shape, Shape::Flat | Shape::Curved);
    mm_field(
        ui,
        "width",
        &mut s.frame_mm,
        0.0..=60.0,
        if plate {
            "Border round the picture · 0 for none"
        } else {
            "Plain band at each end and between sides · 0 for none"
        },
    );
    mm_field(
        ui,
        "thickness",
        &mut s.frame_thick_mm,
        0.5..=30.0,
        "Thicker than the picture stiffens it and frames it in shadow",
    );
    choice(
        ui,
        "style",
        &mut s.frame_style,
        FrameStyle::ALL,
        FrameStyle::label,
        "Outer frame profile: flat (default, flush for light boxes), raised, rounded or sloped",
    );
    if s.frame_style == FrameStyle::Raised {
        mm_field(
            ui,
            "stands out",
            &mut s.raise_mm,
            0.1..=10.0,
            "Height in front of the picture",
        );
    }
    ui.checkbox(&mut s.bevel, "Bevel the inner edge").on_hover_text(
        "Slopes the step from the frame down to the picture so the frame never hangs over the picture as it prints",
    );
    if s.bevel && s.frame_mm > 0.0 {
        slider(
            ui,
            decimal_slider(&mut s.bevel_angle_deg, 15.0..=80.0)
                .suffix("°")
                .text("bevel angle")
                .max_decimals(0),
            "Inner bevel angle from vertical · 45° is self-supporting in resin",
        );
    }
}

/// What a plate stands on or hangs from.
fn litho_stand(ui: &mut egui::Ui, s: &mut Litho) {
    if s.shape == Shape::Flat {
        ui.checkbox(&mut s.light_box, "Light box behind it")
            .on_hover_text(
                "A box that holds a light, printed beside the plate · the plate presses into its front",
            );
    }
    if s.boxed() {
        mm_field(
            ui,
            "box depth",
            &mut s.box_depth_mm,
            5.0..=300.0,
            "Room for the light between the box's back and the plate",
        );
        mm_field(
            ui,
            "side wall",
            &mut s.box_wall_mm,
            1.0..=15.0,
            "Thickness of the box's side walls",
        );
        mm_field(
            ui,
            "back wall",
            &mut s.box_back_mm,
            0.0..=20.0,
            "Independent back wall thickness · 0 matches side wall",
        );
        mm_field(
            ui,
            "bottom floor",
            &mut s.box_floor_mm,
            0.0..=20.0,
            "Independent standing bottom wall thickness · 0 matches side wall",
        );
        mm_field(
            ui,
            "plate fit",
            &mut s.box_fit_mm,
            0.0..=3.0,
            "Room round the plate where it presses in · more if it is tight",
        );
        mm_field(
            ui,
            "ledge depth",
            &mut s.box_ledge_mm,
            0.5..=10.0,
            "Thickness of the internal shelf that the plate rests against",
        );
        mm_field(
            ui,
            "ledge width",
            &mut s.box_ledge_width_mm,
            0.0..=20.0,
            "How far the internal shelf reaches inward · 0 follows frame width",
        );
        mm_field(
            ui,
            "cord hole",
            &mut s.cord_mm,
            0.0..=30.0,
            "Opening for the light's cord by the back · 0 for none",
        );
        if s.cord_mm > 0.5 {
            choice(
                ui,
                "cord side",
                &mut s.cord_side,
                CordSide::ALL,
                CordSide::label,
                "Which wall holds the cord opening",
            );
        }
        ui.checkbox(&mut s.keyhole, "Keyhole to hang it")
            .on_hover_text(
                "A slot high in the back that hangs on a screw head · the back prints on the bed",
            );
        if s.keyhole {
            mm_field(
                ui,
                "keyhole head",
                &mut s.keyhole_head_mm,
                4.0..=20.0,
                "Screw-head diameter (slot scales to half)",
            );
            mm_field(
                ui,
                "keyhole drop",
                &mut s.keyhole_drop_mm,
                6.0..=80.0,
                "Distance from the top edge down to the keyhole",
            );
        }
        ui.checkbox(&mut s.box_foot, "Flat foot")
            .on_hover_text("For outlines without a flat bottom, so the box stands up");
        ui.checkbox(&mut s.vents, "Vents at the bed")
            .on_hover_text(VENTS_HINT);
        if s.vents {
            mm_field(
                ui,
                "vent width",
                &mut s.vent_size_mm[0],
                1.0..=20.0,
                "Width of each resin drainage / anti-suction vent",
            );
            mm_field(
                ui,
                "vent height",
                &mut s.vent_size_mm[1],
                1.0..=15.0,
                "Height of each resin drainage / anti-suction vent",
            );
        }
        ui.label(
            egui::RichText::new("LED strip, puck or tea light inside · the plate needs no stand")
                .weak(),
        );
        return;
    }
    ui.horizontal(|ui| {
        ui.label("stand");
        for stand in Stand::ALL {
            ui.radio_value(&mut s.stand, *stand, stand.label());
        }
    });
    if s.stand == Stand::Foot {
        mm_field(
            ui,
            "foot depth",
            &mut s.stand_mm[0],
            5.0..=200.0,
            "Front to back · a third of the height stands steady",
        );
        mm_field(
            ui,
            "foot height",
            &mut s.stand_mm[1],
            1.0..=50.0,
            "Foot height",
        );
    }
    ui.horizontal(|ui| {
        ui.label("hanger");
        for hanger in Hanger::ALL {
            ui.radio_value(&mut s.hanger, *hanger, hanger.label());
        }
    });
    if s.hanger != Hanger::None {
        let what = if s.hanger == Hanger::Hole {
            "hole"
        } else {
            "loop"
        };
        mm_field(
            ui,
            what,
            &mut s.hanger_mm,
            1.0..=50.0,
            "Inside diameter, for a cord, ribbon or hook",
        );
    }
}

/// The light a lamp holds, or the socket it hangs on.
/// What the vents are for, on hover.
const VENTS_HINT: &str = "Small gaps where it meets the bed, so resin flows into the inside as each layer lifts · without them the inside pulls on the film like a suction cup";

fn litho_fitting(ui: &mut egui::Ui, s: &mut Litho) {
    ui.horizontal_wrapped(|ui| {
        for fitting in Fitting::ALL {
            ui.radio_value(&mut s.fitting, *fitting, fitting.label());
        }
    })
    .response
    .on_hover_text(
        "Open: stands over a light · light base: holds a tea or puck light · socket ring: fits a lamp holder",
    );
    match s.fitting {
        Fitting::Open => {}
        Fitting::Light => {
            choice(
                ui,
                "light",
                &mut s.light,
                Light::ALL,
                Light::label,
                "Tea light: 38 × 16 mm · puck light: about 70 × 20 mm",
            );
            if s.light == Light::Custom {
                mm_field(
                    ui,
                    "light across",
                    &mut s.light_mm[0],
                    5.0..=400.0,
                    "Measured light diameter",
                );
                mm_field(
                    ui,
                    "light tall",
                    &mut s.light_mm[1],
                    1.0..=200.0,
                    "Measured light height",
                );
            }
            mm_field(
                ui,
                "room round it",
                &mut s.clearance_mm,
                0.0..=10.0,
                "Clearance added to the light's width",
            );
            mm_field(
                ui,
                "base height",
                &mut s.base_mm,
                0.0..=200.0,
                "0: as tall as the light, hiding it",
            );
            mm_field(
                ui,
                "base rim",
                &mut s.rim_mm,
                0.0..=50.0,
                "Base overhang past the lamp",
            );
        }
        Fitting::Socket => {
            choice(
                ui,
                "socket",
                &mut s.socket,
                Socket::ALL,
                Socket::label,
                "Lamp holder size · its shade ring holds the lamp on",
            );
            match s.socket.hole_mm() {
                Some(hole) => {
                    ui.label(egui::RichText::new(format!("{hole:.1} mm hole")).weak());
                }
                None => {
                    mm_field(
                        ui,
                        "hole",
                        &mut s.hole_mm,
                        2.0..=300.0,
                        "Holder thread diameter plus a little",
                    );
                }
            }
            if !s.lit_from_back() {
                ui.checkbox(&mut s.at_top, "Hangs from the socket")
                    .on_hover_text(
                        "Pendant with the socket at the top · prints upside down, pictures turned to match",
                    );
            }
            mm_field(
                ui,
                "ring width",
                &mut s.ring_mm,
                1.0..=100.0,
                "Ring round the hole",
            );
            mm_field(
                ui,
                "ring thickness",
                &mut s.ring_thick_mm,
                0.8..=30.0,
                "Thick enough to carry the lamp",
            );
            ui.add(
                decimal_slider(&mut s.spokes, 0..=12)
                    .update_while_editing(false)
                    .text("spokes"),
            )
            .on_hover_text("Spokes to the wall let heat out · 0 for a solid plate");
            if s.spokes > 0 {
                mm_field(
                    ui,
                    "spoke width",
                    &mut s.spoke_mm,
                    1.0..=50.0,
                    "Spoke width",
                );
            }
        }
    }
    if s.shape == Shape::Cube {
        ui.checkbox(&mut s.light_back, "Light through the back wall")
            .on_hover_text(
                "The back is plain with a hole for the socket, a doorway for the light, or open · the floor is closed and the lid carries the top picture",
            );
        if s.light_back {
            mm_field(
                ui,
                "bottom floor",
                &mut s.cube_floor_mm,
                0.0..=20.0,
                "Independent bottom floor slab thickness · 0 matches frame/relief",
            );
            mm_field(
                ui,
                "back wall",
                &mut s.cube_back_mm,
                0.0..=20.0,
                "Independent plain back wall thickness · 0 matches frame",
            );
        }
        if s.light_back && s.fitting == Fitting::Socket {
            mm_field(
                ui,
                "bulb across",
                &mut s.bulb_mm[0],
                5.0..=300.0,
                "The bulb's widest part",
            );
            mm_field(
                ui,
                "bulb reaches in",
                &mut s.bulb_mm[1],
                5.0..=400.0,
                "From the back wall to the bulb's tip, socket included",
            );
        }
    }
    ui.checkbox(&mut s.vents, "Vents at the bed")
        .on_hover_text(VENTS_HINT);
    if s.vents {
        mm_field(
            ui,
            "vent width",
            &mut s.vent_size_mm[0],
            1.0..=20.0,
            "Width of each resin drainage / anti-suction vent",
        );
        mm_field(
            ui,
            "vent height",
            &mut s.vent_size_mm[1],
            1.0..=15.0,
            "Height of each resin drainage / anti-suction vent",
        );
    }
    if s.lit_from_back() {
        return;
    }
    ui.checkbox(&mut s.notch, "Notch for a cord")
        .on_hover_text("Notch at the back of the fitting end, for a cable or switch");
    if s.notch {
        mm_field(ui, "notch width", &mut s.notch_mm[0], 2.0..=100.0, "Width");
        mm_field(
            ui,
            "notch height",
            &mut s.notch_mm[1],
            2.0..=200.0,
            "Height from the end",
        );
    }
}
