//! Describe a texture: a few words become a texture in the library. Amber's
//! own pattern maker reads them at once; the image model on this computer,
//! when one is set up, draws what the pattern maker cannot.

use super::design::picture_dir;
use super::*;
use crate::ai::{self, kit};
use crate::csg::CancelToken;
use crate::describe;
use crate::texture::{Category, Heightmap, Pattern, Texture};
use std::time::{Duration, Instant};

/// Shown in the empty box, one after another, to show what can be asked.
const EXAMPLES: &[&str] = &[
    "diamond plate with TK on every other diamond",
    "hexagons with an eagle in each one",
    "10 mm bricks with \"AMBER\" on every third brick",
    "alternating hearts and stars, rounded",
    "rough stone squares, 0.6 mm deep",
    "fish scales with an anchor on some of them",
];

/// A picture the image model is drawing.
struct Drawing {
    words: String,
    progress: ai::Shared,
    cancel: CancelToken,
    done: Arc<Mutex<Option<Result<Heightmap, String>>>>,
    started: Instant,
}

/// Amber's drawing model being fetched.
struct Fetching {
    progress: kit::Shared,
    cancel: CancelToken,
    done: Arc<Mutex<Option<Result<PathBuf, String>>>>,
    speed: kit::Speed,
}

/// What the image model can use, looked up now and then rather than on
/// every frame.
#[derive(Default)]
struct Found {
    program: Option<PathBuf>,
    models: Vec<PathBuf>,
    model: Option<PathBuf>,
    /// Amber's own drawing model, when all of it is here.
    kit: Option<PathBuf>,
    looked: Option<Instant>,
    for_setup: Option<ai::Setup>,
}

/// The words, what Amber made of them, and a drawing under way.
#[derive(Default)]
pub(super) struct Describe {
    words: String,
    read: Vec<String>,
    unknown: Vec<String>,
    error: Option<String>,
    /// What the image model drew last.
    drawn: Option<String>,
    pub(super) setup: ai::Setup,
    drawing: Option<Drawing>,
    fetching: Option<Fetching>,
    /// Asking whether to delete the drawing model.
    deleting: bool,
    found: Found,
}

impl Describe {
    pub(super) fn with_setup(setup: ai::Setup) -> Self {
        Describe {
            setup,
            ..Describe::default()
        }
    }

    /// Looks for the program and the models again when the setup changed,
    /// when asked, or every few seconds.
    fn refresh(&mut self, now: bool) {
        let stale = self
            .found
            .looked
            .is_none_or(|t| t.elapsed() > Duration::from_secs(5));
        if !now && !stale && self.found.for_setup.as_ref() == Some(&self.setup) {
            return;
        }
        let folder = ai::folder();
        self.found = Found {
            program: ai::find_program(&self.setup, folder.as_deref()),
            models: folder.as_deref().map(ai::find_models).unwrap_or_default(),
            model: ai::find_model(&self.setup, folder.as_deref()),
            kit: folder.as_deref().and_then(kit::model),
            looked: Some(Instant::now()),
            for_setup: Some(self.setup.clone()),
        };
    }

    fn ready(&self) -> bool {
        self.found.program.is_some() && self.found.model.is_some()
    }
}

/// Opens a folder in the system's file manager.
fn open_folder(dir: &std::path::Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("Could not make {}: {e}", dir.display()))?;
    let program = if cfg!(windows) {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    // A full path, so a folder whose name starts with a dash is never read
    // as an option.
    let dir = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    let mut child = std::process::Command::new(program)
        .arg(&dir)
        .spawn()
        .map_err(|e| format!("Could not open {}: {e}", dir.display()))?;
    // Waited for out of the way, so it does not linger once it is done.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// A picture size, for the person.
fn side_name(side: u32) -> String {
    match side {
        0 => "as the model likes".into(),
        side => format!("{side} px"),
    }
}

/// A path cut to its last few parts, to fit the panel.
fn short_path(path: &std::path::Path) -> String {
    let parts: Vec<String> = path
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    if parts.len() <= 3 {
        path.display().to_string()
    } else {
        format!("…/{}", parts[parts.len() - 2..].join("/"))
    }
}

impl AmberApp {
    /// The box to describe a texture in, and what came of it.
    pub(super) fn describe_ui(&mut self, ui: &mut egui::Ui, texture: &mut Texture) {
        use egui_phosphor::regular as icon;
        self.finish_drawing(ui.ctx(), texture);
        self.finish_fetching(ui.ctx());
        self.describe.refresh(false);
        ui.label(egui::RichText::new(format!("{}  Describe a texture", icon::CHAT_TEXT)).strong());
        let example = EXAMPLES[(ui.input(|i| i.time) / 5.0) as usize % EXAMPLES.len()];
        let field = ui.add(
            egui::TextEdit::singleline(&mut self.describe.words)
                .hint_text(example)
                .desired_width(f32::INFINITY),
        );
        if self.describe.words.is_empty() {
            // Keeps the examples turning over.
            ui.ctx().request_repaint_after(Duration::from_secs(1));
        }
        let entered = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let drawing = self.describe.drawing.is_some();
        let mut make = entered;
        let mut draw = false;
        ui.horizontal_wrapped(|ui| {
            make |= ui
                .add_enabled(!drawing, egui::Button::new(format!("{} Make it", icon::MAGIC_WAND)))
                .on_hover_text(
                    "Built from the words, instantly\nLayouts: hexagons, bricks, diamond plate · \"letters\" in quotes · 1,000+ pictures\nEvery other, every third, here and there · sizes in mm, depth, raised or cut in, rounded, rough",
                )
                .clicked();
            if !drawing {
                let ready = self.describe.ready();
                draw = ui
                    .add_enabled(ready, egui::Button::new(format!("{} Draw with AI", icon::SPARKLE)))
                    .on_hover_text(
                        "Any texture you can describe, drawn by an image model on this computer · a few seconds · nothing leaves it",
                    )
                    .on_disabled_hover_text(
                        "Get Amber's drawing model under AI setup first",
                    )
                    .clicked();
            }
        });
        if make && !self.describe.words.trim().is_empty() {
            self.make_from_words(texture);
        }
        if draw && !self.describe.words.trim().is_empty() {
            self.start_drawing();
        }
        if let Some(drawing) = &self.describe.drawing {
            let progress = drawing
                .progress
                .lock()
                .map(|p| p.clone())
                .unwrap_or_default();
            let seconds = drawing.started.elapsed().as_secs();
            let fraction = if progress.of > 0 {
                progress.done as f32 / progress.of as f32
            } else {
                0.0
            };
            let phase = if progress.phase.is_empty() {
                "Starting"
            } else {
                &progress.phase
            };
            let mut stop = false;
            egui::Sides::new().shrink_left().wrap().show(
                ui,
                |ui| {
                    ui.add(
                        egui::ProgressBar::new(fraction)
                            .text(format!("{phase}… {seconds} s"))
                            .animate(progress.of == 0),
                    );
                },
                |ui| {
                    stop = ui.button("Stop").clicked();
                },
            );
            if stop {
                drawing.cancel.cancel();
            }
            ui.ctx().request_repaint_after(Duration::from_millis(150));
        }
        if let Some(err) = &self.describe.error {
            ui.label(egui::RichText::new(err).color(ui.visuals().warn_fg_color));
        } else if let Some(drawn) = &self.describe.drawn {
            ui.label(egui::RichText::new(drawn).weak());
        } else if !self.describe.read.is_empty() {
            ui.label(
                egui::RichText::new(format!("Read: {}", self.describe.read.join(", "))).weak(),
            );
        }
        if !self.describe.unknown.is_empty() {
            ui.label(
                egui::RichText::new(format!(
                    "Not understood: {} · try Draw with AI",
                    self.describe.unknown.join(", ")
                ))
                .color(ui.visuals().warn_fg_color),
            );
        }
        egui::CollapsingHeader::new(format!("{}  AI setup", icon::GEAR))
            .id_salt("ai-setup")
            .show(ui, |ui| self.ai_setup_ui(ui));
    }

    /// Reads the words with Amber's own pattern maker.
    fn make_from_words(&mut self, texture: &mut Texture) {
        let words = self.describe.words.trim().to_string();
        match describe::make(&words, texture) {
            Ok(made) => {
                self.describe.error = None;
                self.describe.drawn = None;
                self.describe.read = made.read.clone();
                self.describe.unknown = made.unknown.clone();
                let mut next = made.texture;
                if let Some(map) = made.picture {
                    match self.keep_picture(map) {
                        Some(id) => next.pattern = Pattern::Custom(id),
                        None => return,
                    }
                }
                *texture = next;
                self.texture_shelf = texture.pattern.category();
                self.status = format!("Made {}", made.name);
            }
            Err(err) => {
                self.describe.read.clear();
                self.describe.unknown.clear();
                self.describe.error = Some(if self.describe.ready() {
                    format!("{err} · or Draw with AI")
                } else {
                    err
                });
            }
        }
    }

    /// Adds a picture to the library and keeps a copy for next time.
    fn keep_picture(&mut self, map: Heightmap) -> Option<u64> {
        let png = map.to_png();
        let id = texture::add_picture(map);
        let kept = picture_dir().is_some_and(|dir| {
            std::fs::create_dir_all(&dir).is_ok()
                && std::fs::write(texture::picture_file(&dir, id), &png).is_ok()
        });
        if !kept {
            self.status = "Made for this session · could not save it".into();
        }
        Some(id)
    }

    fn start_drawing(&mut self) {
        let words = self.describe.words.trim().to_string();
        let setup = self.describe.setup.clone();
        let progress: ai::Shared = Arc::default();
        let cancel = CancelToken::new();
        let done = Arc::new(Mutex::new(None));
        let (p, c, d, w) = (
            Arc::clone(&progress),
            cancel.clone(),
            Arc::clone(&done),
            words.clone(),
        );
        std::thread::spawn(move || {
            let name = describe::short_name(&w);
            let folder = ai::folder();
            let answer = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                ai::draw(&setup, folder.as_deref(), &w, &name, &p, &c)
            }))
            .unwrap_or_else(|_| Err("Drawing failed".into()));
            if let Ok(mut slot) = d.lock() {
                *slot = Some(answer);
            }
        });
        self.describe.error = None;
        self.describe.drawn = None;
        self.describe.read.clear();
        self.describe.unknown.clear();
        self.describe.drawing = Some(Drawing {
            words,
            progress,
            cancel,
            done,
            started: Instant::now(),
        });
    }

    /// Takes a finished drawing into the library and onto the texture.
    fn finish_drawing(&mut self, ctx: &egui::Context, texture: &mut Texture) {
        let Some(drawing) = &self.describe.drawing else {
            return;
        };
        let Some(answer) = drawing.done.lock().ok().and_then(|mut slot| slot.take()) else {
            return;
        };
        let words = drawing.words.clone();
        let took = drawing.started.elapsed().as_secs_f32();
        self.describe.drawing = None;
        match answer {
            Ok(map) => {
                let name = map.name.clone();
                if let Some(id) = self.keep_picture(map) {
                    texture.pattern = Pattern::Custom(id);
                    // A drawn picture is one repeat; a centimetre or so
                    // shows it well. The sliders change it.
                    if texture.size_mm < 6.0 {
                        texture.size_mm = 12.0;
                    }
                    texture.invert = false;
                    texture.once = false;
                    self.texture_shelf = Category::Mine;
                    self.describe.drawn = Some(format!("Drawn in {took:.0} s from “{words}”"));
                    self.status = format!("Drew {name} · saved under Mine");
                }
            }
            Err(err) if err == "Stopped." => {
                self.status = "Drawing stopped".into();
            }
            Err(err) => self.describe.error = Some(err),
        }
        ctx.request_repaint();
    }

    /// Amber's own drawing model: fetching it, and throwing it away again.
    fn ai_kit_ui(&mut self, ui: &mut egui::Ui) {
        use egui_phosphor::regular as icon;
        let gigabytes = |bytes: u64| format!("{:.1}", bytes as f64 / 1e9);
        if let Some(fetching) = &mut self.describe.fetching {
            let now = fetching
                .progress
                .lock()
                .map(|p| p.clone())
                .unwrap_or_default();
            let speed = fetching.speed.seen(now.done);
            let fraction = now.done as f32 / now.of.max(1) as f32;
            let mut text = format!("{} of {} GB", gigabytes(now.done), gigabytes(now.of));
            if speed > 1e4 {
                let left = now.of.saturating_sub(now.done) as f64 / speed;
                text.push_str(&format!(" · {:.0} MB/s", speed / 1e6));
                text.push_str(&if left >= 90.0 {
                    format!(" · about {:.0} min left", left / 60.0)
                } else {
                    format!(" · about {left:.0} s left")
                });
            }
            let mut stop = false;
            egui::Sides::new().shrink_left().wrap().show(
                ui,
                |ui| {
                    ui.add(egui::ProgressBar::new(fraction).text(text));
                },
                |ui| {
                    stop = ui
                        .button("Stop")
                        .on_hover_text("What came is kept, so it carries on next time")
                        .clicked();
                },
            );
            ui.weak(format!("Getting {}", now.what));
            if stop {
                fetching.cancel.cancel();
            }
            ui.ctx().request_repaint_after(Duration::from_millis(250));
            return;
        }
        if self.describe.found.kit.is_some() {
            egui::Sides::new().shrink_left().wrap().show(
                ui,
                |ui| {
                    ui.label(format!(
                        "{}  Amber's drawing model is ready",
                        icon::CHECK_CIRCLE
                    ))
                    .on_hover_text(
                        "FLUX.2 [klein] 4B by Black Forest Labs, run by stable-diffusion.cpp",
                    );
                },
                |ui| {
                    if ui
                        .small_button("Delete…")
                        .on_hover_text(format!(
                            "Frees {} GB · it can be fetched again",
                            gigabytes(kit::size())
                        ))
                        .clicked()
                    {
                        self.describe.deleting = true;
                    }
                },
            );
            if self.describe.deleting {
                ui.horizontal_wrapped(|ui| {
                    ui.label(format!("Delete {} GB of files?", gigabytes(kit::size())));
                    if ui.button("Delete").clicked() {
                        self.describe.deleting = false;
                        if let Some(folder) = ai::folder() {
                            match kit::remove(&folder) {
                                Ok(()) => self.status = "Drawing model deleted".into(),
                                Err(err) => self.status = err,
                            }
                        }
                        self.describe.refresh(true);
                    }
                    if ui.button("Keep it").clicked() {
                        self.describe.deleting = false;
                    }
                });
            }
            return;
        }
        if kit::offered() {
            let primary = egui::Color32::from_rgb(176, 92, 32);
            if ui
                .add(
                    egui::Button::new(format!(
                        "{}  Get Amber's drawing model · {} GB",
                        icon::DOWNLOAD_SIMPLE,
                        gigabytes(kit::size())
                    ))
                    .fill(primary),
                )
                .clicked()
            {
                self.start_fetching();
            }
            ui.weak(
                "FLUX.2 [klein] 4B by Black Forest Labs, free for any use · from its makers' pages on Hugging Face and GitHub, checked byte for byte · best with a graphics card of 6 GB or more",
            );
        } else {
            ui.weak("No ready-made drawing model for this system · set one up by hand below");
        }
    }

    fn start_fetching(&mut self) {
        let Some(folder) = ai::folder() else {
            self.status = "No folder for Amber's files on this system".into();
            return;
        };
        let progress = kit::Shared::default();
        let cancel = CancelToken::new();
        let done = Arc::new(Mutex::new(None));
        let (p, c, d) = (Arc::clone(&progress), cancel.clone(), Arc::clone(&done));
        std::thread::spawn(move || {
            let answer = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                kit::fetch(&folder, &p, &c)
            }))
            .unwrap_or_else(|_| Err("Fetching the drawing model failed".into()));
            if let Ok(mut slot) = d.lock() {
                *slot = Some(answer);
            }
        });
        self.describe.error = None;
        self.describe.fetching = Some(Fetching {
            progress,
            cancel,
            done,
            speed: kit::Speed::new(),
        });
    }

    /// Puts a drawing model that has just come to use.
    fn finish_fetching(&mut self, ctx: &egui::Context) {
        let Some(fetching) = &self.describe.fetching else {
            return;
        };
        let Some(answer) = fetching.done.lock().ok().and_then(|mut slot| slot.take()) else {
            return;
        };
        self.describe.fetching = None;
        match answer {
            Ok(_) => {
                // The one asked for, at its own size and steps, whatever was
                // set up before.
                self.describe.setup = ai::Setup {
                    seed: self.describe.setup.seed,
                    ..ai::Setup::default()
                };
                self.status =
                    "Drawing model ready · describe a texture and press Draw with AI".into();
            }
            Err(err) if err == "Stopped." => {
                self.status = "Stopped · what came is kept, so it carries on next time".into();
            }
            Err(err) => {
                self.status = err.clone();
                self.describe.error = Some(err);
            }
        }
        self.describe.refresh(true);
        ctx.request_repaint();
    }

    /// The model that draws from words: Amber's own, or another one.
    fn ai_setup_ui(&mut self, ui: &mut egui::Ui) {
        self.ai_kit_ui(ui);
        let own = self.describe.found.kit.is_some();
        egui::CollapsingHeader::new("Another model")
            .id_salt("ai-other")
            .default_open(!kit::offered())
            .show(ui, |ui| self.ai_other_ui(ui, own));
        self.ai_options_ui(ui);
    }

    /// Where the image model and its program are, when they are not
    /// Amber's own.
    fn ai_other_ui(&mut self, ui: &mut egui::Ui, own: bool) {
        use egui_phosphor::regular as icon;
        ui.label(
            egui::RichText::new(
                "Any model stable-diffusion.cpp runs, such as Stable Diffusion, FLUX.2 [klein] or Z-Image · put the program and the model's files in Amber's ai folder",
            )
            .weak(),
        );
        if own && self.describe.setup.model.is_some() {
            if ui
                .small_button("Go back to Amber's drawing model")
                .clicked()
            {
                self.describe.setup.model = None;
                self.describe.setup.program = None;
            }
        }
        ui.horizontal_wrapped(|ui| {
            ui.hyperlink_to(format!("{} The program", icon::DOWNLOAD_SIMPLE), ai::PROGRAM_PAGE)
                .on_hover_text("The build for this system and graphics card · unpack into the ai folder");
            ui.hyperlink_to(format!("{} Small, fast models", icon::DOWNLOAD_SIMPLE), ai::MODELS_PAGE)
                .on_hover_text("SDXS-512: one step, fast even without a GPU · SD-Turbo: four steps · any SD 1.5 model works, slower");
        });
        ui.horizontal_wrapped(|ui| {
            if ui
                .button(format!("{} Open the ai folder", icon::FOLDER_OPEN))
                .clicked()
            {
                match ai::folder() {
                    Some(dir) => {
                        if let Err(err) = open_folder(&dir) {
                            self.status = err;
                        }
                    }
                    None => self.status = "No folder for Amber's files on this system".into(),
                }
            }
            if ui
                .button(format!("{} Look again", icon::ARROWS_CLOCKWISE))
                .clicked()
            {
                self.describe.refresh(true);
            }
        });
        let found = &self.describe.found;
        let program_text = match &found.program {
            Some(path) => format!("{} {}", icon::CHECK_CIRCLE, short_path(path)),
            None => format!("{} not found", icon::WARNING),
        };
        let mut pick_program = false;
        let mut clear_program = false;
        egui::Sides::new().shrink_left().wrap().show(
            ui,
            |ui| {
                ui.label("Program");
                ui.label(program_text)
                    .on_hover_text(found.program.as_ref().map_or_else(
                        || "sd-cli: ai folder, beside Amber, or on the search path".to_string(),
                        |p| p.display().to_string(),
                    ));
            },
            |ui| {
                if self.describe.setup.program.is_some()
                    && ui
                        .small_button("Find it")
                        .on_hover_text("Search again instead of the picked one")
                        .clicked()
                {
                    clear_program = true;
                }
                pick_program = ui.small_button("Pick…").clicked();
            },
        );
        if pick_program
            && let Some(path) = rfd::FileDialog::new()
                .set_title("stable-diffusion.cpp's sd-cli")
                .pick_file()
        {
            self.describe.setup.program = Some(path);
        }
        if clear_program {
            self.describe.setup.program = None;
        }
        // The model: one of those in the folder, or one picked anywhere.
        let found = &self.describe.found;
        let current = found.model.clone();
        let mut chosen = None;
        let mut pick_model = false;
        egui::Sides::new().shrink_left().wrap().show(
            ui,
            |ui| {
                ui.label("Model");
                let text = current.as_ref().and_then(|p| p.file_name()).map_or_else(
                    || format!("{} none yet", icon::WARNING),
                    |n| n.to_string_lossy().into_owned(),
                );
                egui::ComboBox::from_id_salt("ai-model")
                    .selected_text(text)
                    .truncate()
                    .show_ui(ui, |ui| {
                        for model in &found.models {
                            let name = model
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_default();
                            if ui
                                .selectable_label(current.as_ref() == Some(model), name)
                                .clicked()
                            {
                                chosen = Some(model.clone());
                            }
                        }
                        if found.models.is_empty() {
                            ui.weak("No models in the ai folder");
                        }
                    });
            },
            |ui| {
                pick_model = ui.small_button("Pick…").clicked();
            },
        );
        if let Some(model) = &current {
            ui.label(egui::RichText::new(ai::tuning(model).kind).weak());
        }
        if let Some(model) = chosen {
            self.describe.setup.model = Some(model);
        }
        if pick_model
            && let Some(path) = rfd::FileDialog::new()
                .set_title("A Stable Diffusion model")
                .add_filter("Models", &["gguf", "safetensors", "ckpt"])
                .pick_file()
        {
            self.describe.setup.model = Some(path);
        }
    }

    /// Steps, size and seed, for any model.
    fn ai_options_ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.label("Steps");
            ui.add(
                decimal_drag(&mut self.describe.setup.steps)
                    .range(0..=60)
                    .custom_formatter(|v, _| {
                        if v == 0.0 {
                            "as the model needs".into()
                        } else {
                            format!("{v:.0}")
                        }
                    }),
            )
            .on_hover_text("0: what the model needs · more rarely helps the quick ones");
            ui.label("Size");
            egui::ComboBox::from_id_salt("ai-side")
                .selected_text(side_name(self.describe.setup.side))
                .show_ui(ui, |ui| {
                    for side in [0, 512, 768, 1024, 1536] {
                        ui.selectable_value(
                            &mut self.describe.setup.side,
                            side,
                            side_name(side),
                        );
                    }
                })
                .response
                .on_hover_text("Best left to the model · bigger is finer and slower, and small models start to repeat themselves");
        });
        let mut same = self.describe.setup.seed.is_some();
        ui.horizontal_wrapped(|ui| {
            if ui
                .checkbox(&mut same, "Same picture each time")
                .on_hover_text("Same words give the same picture · off: a new one each time")
                .changed()
            {
                self.describe.setup.seed = same.then_some(42);
            }
            if let Some(seed) = &mut self.describe.setup.seed {
                ui.label("Seed");
                ui.add(decimal_drag(seed).range(0..=999_999_999));
            }
        });
    }
}
