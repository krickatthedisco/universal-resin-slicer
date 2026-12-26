//! The Carrying case tool: a soft TPU block with a pocket for each mini.
//!
//! The minis are the models on the plate, or only the picked ones, as they
//! lie there: the case opens upward, and each pocket follows its mini seen
//! from above. The case is made in the background and shown from above in
//! the panel, and made again as the settings or the minis change. It goes
//! to a file for the printer that prints TPU, or onto a plate of its own to
//! look at in the round, where it keeps up with the settings too.

use super::design::mm_field;
use super::lithophane::Job;
use super::*;
use crate::case::{
    self, BaseFit, BlockSizeMode, CaseLayer, CaseOutput, CheckLevel, GlobalParams, LabelStyle,
    LighteningGrid, MagnetPockets, MiniOverrides, MiniatureEntry, NamedPreset, RetentionLevel,
    Transform3D, VoidCache,
};
use std::collections::BTreeMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::time::{Duration, Instant};

/// How long the settings stay put before the case is made again.
const SETTLE: Duration = Duration::from_millis(450);
/// The preview's height on screen at most, in points.
const PREVIEW_HEIGHT: f32 = 320.0;
/// The longest side of the picture kept for the preview, in pixels.
const PICTURE_SIDE: u32 = 2048;
/// What the plate the case goes on is called, and the case on it.
const PLATE_NAME: &str = "Carrying case";
/// Colours for problems that stop the case being saved and for advice.
const PROBLEM: egui::Color32 = egui::Color32::from_rgb(235, 90, 80);
const ADVICE: egui::Color32 = egui::Color32::from_rgb(220, 180, 90);

/// The minis last taken off the plate, and what tells them from others.
struct Taken {
    key: u64,
    names: Vec<String>,
    meshes: BTreeMap<u64, Arc<Mesh>>,
}

/// A finished case, and what it was made from.
struct Made {
    key: u64,
    output: Arc<CaseOutput>,
    names: Vec<String>,
    picture: egui::TextureHandle,
}

/// A case being made.
struct Making {
    job: Job<(CaseOutput, VoidCache, egui::ColorImage)>,
    names: Vec<String>,
    started: Instant,
}

/// The Carrying case tool's settings and work under way.
impl CarryingCase {
    pub(super) fn working(&self) -> bool {
        self.making.is_some()
    }
}

pub(super) struct CarryingCase {
    pub(super) params: GlobalParams,
    /// Case only the picked models, not all on the plate.
    only_picked: bool,
    /// Make the case again as the settings or the minis change.
    follow: bool,
    taken: Option<Taken>,
    /// Pockets already shaped, so a change to one mini reshapes only its own.
    cache: VoidCache,
    making: Option<Making>,
    made: Option<Made>,
    /// Why the last case could not be made.
    trouble: Option<String>,
    /// What the case would be made from, as last seen, and when it changed.
    seen: u64,
    changed_at: Instant,
    /// The case put on a plate of its own: its model there, and its mesh as
    /// the tool left it. Changed by hand, it is no longer kept up to date.
    on_plate: Option<(u64, u64)>,
    /// The plate the minis are on, for when the case's own plate shows, and
    /// the models picked there.
    source: Option<String>,
    picked: std::collections::HashSet<u64>,
}

impl Default for CarryingCase {
    fn default() -> Self {
        Self::with_params(GlobalParams::default())
    }
}

impl CarryingCase {
    pub(super) fn with_params(params: GlobalParams) -> Self {
        CarryingCase {
            params: params.sanitized(),
            only_picked: false,
            follow: true,
            taken: None,
            cache: VoidCache::default(),
            making: None,
            made: None,
            trouble: None,
            seen: 0,
            changed_at: Instant::now(),
            on_plate: None,
            source: None,
            picked: std::collections::HashSet::new(),
        }
    }
}

/// A mini on the plate: a model with the parts joined to it.
struct Chosen {
    name: String,
    parts: Vec<u64>,
}

/// The minis on a plate, `case` left out, and only the models in `picked`
/// when it is given, with a number that changes when any of them does. A
/// model with its parts and raised lettering is one mini; cut-outs only
/// take away from it, so a pocket that ignores them fits all the same.
fn minis_on(
    doc: &Document,
    case: Option<u64>,
    picked: Option<&std::collections::HashSet<u64>>,
) -> (Vec<Chosen>, u64) {
    let mut groups: Vec<(u64, Vec<&crate::scene::Object>)> = Vec::new();
    for obj in &doc.objects {
        let group = obj.assembly_id();
        if Some(obj.id) == case || picked.is_some_and(|p| !p.contains(&group)) {
            continue;
        }
        match groups.iter_mut().find(|(g, _)| *g == group) {
            Some((_, members)) => members.push(obj),
            None => groups.push((group, vec![obj])),
        }
    }
    let mut hasher = DefaultHasher::new();
    let mut chosen = Vec::new();
    for (group, members) in groups {
        let parts: Vec<&crate::scene::Object> = members
            .iter()
            .copied()
            .filter(|o| o.kind == VolumeKind::Part)
            .collect();
        // Lettering or cut-outs alone are nothing to case.
        if parts.iter().all(|o| o.label.is_some()) {
            continue;
        }
        for obj in &parts {
            (obj.id, obj.mesh_rev, obj.paint_rev).hash(&mut hasher);
            doc.textured_view(obj)
                .map(|(stamp, _)| stamp)
                .hash(&mut hasher);
            for v in Document::matrix(obj).to_cols_array() {
                v.to_bits().hash(&mut hasher);
            }
        }
        let name = parts
            .iter()
            .find(|o| o.id == group)
            .or_else(|| parts.iter().find(|o| o.label.is_none()))
            .map_or_else(String::new, |o| o.name.clone());
        chosen.push(Chosen {
            name,
            parts: parts.iter().map(|o| o.id).collect(),
        });
    }
    (chosen, hasher.finish())
}

/// A percentage slider with a hover.
fn percent(ui: &mut egui::Ui, label: &str, value: &mut f32, tip: &str) {
    ui.add(
        egui::Slider::new(value, 0.0..=100.0)
            .suffix("%")
            .max_decimals(0)
            .update_while_editing(false)
            .text(label),
    )
    .on_hover_text(tip);
}

/// A choice of named values in a row of buttons.
fn choose<T: Copy + PartialEq>(
    ui: &mut egui::Ui,
    label: &str,
    value: &mut T,
    options: &[(T, &str)],
    tip: &str,
) {
    ui.horizontal_wrapped(|ui| {
        ui.label(label).on_hover_text(tip);
        for &(option, name) in options {
            ui.selectable_value(value, option, name);
        }
    });
}

impl AmberApp {
    /// The model documents, the one in view first.
    fn all_docs(&self) -> impl Iterator<Item = (Option<usize>, &Document)> {
        std::iter::once((None, &self.doc)).chain(
            self.plates
                .iter()
                .enumerate()
                .filter_map(|(i, plate)| plate.doc.as_ref().map(|doc| (Some(i), doc))),
        )
    }

    /// Where the tool's case is on a plate, if it is still there as the
    /// tool left it: the plate (`None` for the one in view) and its model.
    fn case_model(&self) -> Option<(Option<usize>, u64)> {
        let (id, rev) = self.carrying.on_plate?;
        self.all_docs()
            .find(|(_, doc)| doc.object(id).is_some_and(|o| o.mesh_rev == rev))
            .map(|(slot, _)| (slot, id))
    }

    /// The document the minis are taken from: the plate in view, or while
    /// the case's own plate shows, the plate the case was made from.
    fn case_source(&self) -> &Document {
        if matches!(self.case_model(), Some((None, _)))
            && let Some(name) = &self.carrying.source
            && let Some(doc) = self
                .plates
                .iter()
                .find(|p| &p.name == name)
                .and_then(|p| p.doc.as_ref())
        {
            return doc;
        }
        &self.doc
    }

    /// The models to case, in the order they are on the plate, and a number
    /// that changes when any of them does.
    fn case_chosen(&self, only_picked: bool) -> (Vec<Chosen>, u64) {
        let doc = self.case_source();
        let here = std::ptr::eq(doc, &self.doc);
        // Ids are a plate's own, so the case is only left out on the plate
        // it is on: elsewhere its id can be one of the minis'.
        let case = match self.case_model() {
            Some((None, id)) if here => Some(id),
            _ => None,
        };
        let picked = only_picked.then(|| {
            if here {
                self.picked_groups()
            } else {
                self.carrying.picked.clone()
            }
        });
        minis_on(doc, case, picked.as_ref())
    }

    /// The models picked on the plate in view, parts going with their model.
    fn picked_groups(&self) -> std::collections::HashSet<u64> {
        self.picked_ids()
            .into_iter()
            .filter_map(|id| self.doc.object(self.doc.owner(id)))
            .map(|o| o.assembly_id())
            .collect()
    }

    pub(super) fn carrying_ui(&mut self, ui: &mut egui::Ui) {
        use egui_phosphor::regular as icon;
        ui.heading(format!("{}  Carrying case", icon::PACKAGE));
        ui.weak(
            "A soft TPU block with a pocket for each mini, open at the top, for a filament printer · lay the minis on the plate the way they should sit in it, best side up",
        );
        self.case_models_row(ui);
        self.case_presets(ui);
        let (chosen, models) = self.case_chosen(self.carrying.only_picked);
        let mut hasher = DefaultHasher::new();
        models.hash(&mut hasher);
        serde_json::to_string(&self.carrying.params)
            .unwrap_or_default()
            .hash(&mut hasher);
        let key = hasher.finish();
        if key != self.carrying.seen {
            self.carrying.seen = key;
            self.carrying.changed_at = Instant::now();
        }
        if chosen.is_empty() {
            ui.label("Nothing to case yet · open some minis first");
        } else {
            self.case_action(ui, &chosen, models, key);
        }
        self.case_preview(ui);
        ui.separator();
        self.case_settings(ui);
    }

    /// Which models the case goes round.
    fn case_models_row(&mut self, ui: &mut egui::Ui) {
        let all = self.case_chosen(false).0.len();
        let picked = self.case_chosen(true).0.len();
        ui.horizontal_wrapped(|ui| {
            ui.label("Case round");
            let every = match all {
                1 => "the model here".to_string(),
                _ => format!("all {all} models here"),
            };
            ui.radio_value(&mut self.carrying.only_picked, false, every);
            ui.add_enabled_ui(picked > 0 || self.carrying.only_picked, |ui| {
                ui.radio_value(
                    &mut self.carrying.only_picked,
                    true,
                    format!("the {picked} picked"),
                )
                .on_hover_text("Ctrl-click, Shift-click, or Ctrl-drag a box to pick models");
            });
        });
    }

    /// Ready-made settings to start from. The label keeps its words.
    fn case_presets(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label("Preset");
            egui::ComboBox::from_id_salt("case-preset")
                .selected_text("Choose…")
                .show_ui(ui, |ui| {
                    for preset in NamedPreset::built_ins() {
                        if ui
                            .selectable_label(false, &preset.name)
                            .on_hover_text(&preset.description)
                            .clicked()
                        {
                            let labels = self.carrying.params.addons.labels.clone();
                            self.carrying.params = preset.params;
                            self.carrying.params.addons.labels = labels;
                        }
                    }
                });
        });
    }

    /// Make the case, or bring it up to date, and say when it is under way.
    fn case_action(&mut self, ui: &mut egui::Ui, chosen: &[Chosen], models: u64, key: u64) {
        use egui_phosphor::regular as icon;
        if let Some(making) = &self.carrying.making {
            ui.horizontal(|ui| {
                ui.spinner();
                let seconds = making.started.elapsed().as_secs();
                if seconds >= 2 {
                    ui.label(format!("Making the case… {seconds} s"));
                } else {
                    ui.label("Making the case…");
                }
            });
        } else {
            let primary = egui::Color32::from_rgb(176, 92, 32);
            let current = self.carrying.made.as_ref().is_some_and(|m| m.key == key);
            let mut go = false;
            if current {
                ui.weak("Up to date");
            } else {
                let (symbol, text) = if self.carrying.made.is_some() {
                    (icon::ARROWS_CLOCKWISE, "Update case")
                } else {
                    (icon::PACKAGE, "Make case")
                };
                go = ui
                    .add(egui::Button::new(format!("{symbol}  {text}")).fill(primary))
                    .clicked();
            }
            // Made again by itself once the settings settle.
            if !go && !current && self.carrying.follow && self.carrying.made.is_some() {
                let settled = self.carrying.changed_at.elapsed() >= SETTLE
                    && !ui.ctx().input(|i| i.pointer.any_down());
                if settled {
                    go = true;
                } else {
                    ui.ctx().request_repaint_after(SETTLE);
                }
            }
            if go {
                self.case_make(ui.ctx(), chosen, models, key);
            }
        }
        ui.checkbox(&mut self.carrying.follow, "Live update")
            .on_hover_text("Make the case again as the settings or the minis change");
        if let Some(trouble) = &self.carrying.trouble {
            ui.colored_label(PROBLEM, trouble);
        }
    }

    /// Takes the minis off the plate if they changed, and starts making the
    /// case round them.
    fn case_make(&mut self, ctx: &egui::Context, chosen: &[Chosen], models: u64, key: u64) {
        let doc = self.case_source();
        let here = std::ptr::eq(doc, &self.doc);
        if self.carrying.taken.as_ref().is_none_or(|t| t.key != models) {
            let mut names = Vec::new();
            let mut meshes = BTreeMap::new();
            for (i, mini) in chosen.iter().enumerate() {
                let mut mesh = Mesh::empty();
                for obj in mini.parts.iter().filter_map(|&id| doc.object(id)) {
                    mesh.append(&match doc.textured_view(obj) {
                        Some((_, textured)) => Document::placed(obj, &textured.mesh),
                        None => Document::world_mesh(obj),
                    });
                }
                names.push(mini.name.clone());
                meshes.insert(i as u64 + 1, Arc::new(mesh));
            }
            self.carrying.taken = Some(Taken {
                key: models,
                names,
                meshes,
            });
        }
        if here {
            self.carrying.source = self
                .plates
                .get(self.active_plate)
                .map(|plate| plate.name.clone());
            self.carrying.picked = self.picked_groups();
        }
        let Some(taken) = &self.carrying.taken else {
            return;
        };
        let names = taken.names.clone();
        let meshes = taken.meshes.clone();
        let layer = CaseLayer {
            name: PLATE_NAME.into(),
            params: self.carrying.params.clone(),
            miniatures: names
                .iter()
                .enumerate()
                .map(|(i, name)| MiniatureEntry {
                    id: i as u64 + 1,
                    name: name.clone(),
                    source_path: None,
                    transform: Transform3D::default(),
                    overrides: MiniOverrides::default(),
                    paint_zones: Vec::new(),
                    custom_notches: Vec::new(),
                    detected_base: None,
                })
                .collect(),
        };
        let mut cache = std::mem::take(&mut self.carrying.cache);
        let job = Job::start(key, ctx, move || {
            let output = case::generate_layer(&layer, &meshes, None, None, Some(&mut cache), None)?;
            let mut view = case::top_view(&output);
            let longest = view.width().max(view.height());
            if longest > PICTURE_SIDE {
                let shrink = PICTURE_SIDE as f32 / longest as f32;
                let size = |n: u32| ((n as f32 * shrink).round() as u32).max(1);
                view = image::imageops::resize(
                    &view,
                    size(view.width()),
                    size(view.height()),
                    image::imageops::FilterType::Triangle,
                );
            }
            let size = [view.width() as usize, view.height() as usize];
            let picture = egui::ColorImage::from_rgba_unmultiplied(size, view.as_raw());
            Ok((output, cache, picture))
        });
        self.carrying.making = Some(Making {
            job,
            names,
            started: Instant::now(),
        });
    }

    /// Shows a finished case, and brings the one on its own plate up to date.
    pub(super) fn poll_carrying(&mut self, ctx: &egui::Context) {
        let Some(making) = &self.carrying.making else {
            return;
        };
        let Some(answer) = making.job.take() else {
            // For the seconds counter; the job wakes the window when done.
            ctx.request_repaint_after(Duration::from_millis(250));
            return;
        };
        let Some(making) = self.carrying.making.take() else {
            return;
        };
        match answer {
            Ok((output, cache, picture)) => {
                self.carrying.cache = cache;
                self.carrying.trouble = None;
                let [x, y, z] = output.block_dims_mm;
                let errors = output.report.errors().count();
                self.status = if errors > 0 {
                    format!(
                        "Carrying case has {} to fix",
                        crate::cli::plural(errors, "problem", "problems")
                    )
                } else {
                    format!("Carrying case ready · {x:.0} × {y:.0} × {z:.0} mm")
                };
                let output = Arc::new(output);
                self.carrying.made = Some(Made {
                    key: making.job.key,
                    output: Arc::clone(&output),
                    names: making.names,
                    picture: ctx.load_texture(
                        "carrying-case",
                        picture,
                        egui::TextureOptions::LINEAR,
                    ),
                });
                if let Some((slot, id)) = self.case_model() {
                    self.put_case(slot, id, &output);
                }
            }
            Err(err) => {
                self.status = format!("Carrying case failed: {err}");
                self.carrying.trouble = Some(err);
            }
        }
        ctx.request_repaint();
    }

    /// The case with its middle at the origin, standing on the plate.
    fn centred_case(output: &CaseOutput) -> Mesh {
        let [x, y, _] = output.block_dims_mm;
        let mut mesh = output.mesh.clone();
        mesh.translate([-x * 0.5, -y * 0.5, 0.0]);
        mesh
    }

    /// Gives the case on a plate its new shape.
    fn put_case(&mut self, slot: Option<usize>, id: u64, output: &CaseOutput) {
        let mesh = Self::centred_case(output);
        let doc = match slot {
            None => Some(&mut self.doc),
            Some(i) => self.plates.get_mut(i).and_then(|plate| plate.doc.as_mut()),
        };
        let Some(doc) = doc else {
            return;
        };
        doc.replace_mesh(id, mesh);
        self.carrying.on_plate = doc.object(id).map(|o| (id, o.mesh_rev));
        if slot.is_none() {
            self.invalidate_slice();
        }
    }

    /// Puts the case on a plate of its own and shows it there, or shows the
    /// one already there.
    fn case_to_plate(&mut self) {
        let Some(output) = self.carrying.made.as_ref().map(|m| Arc::clone(&m.output)) else {
            return;
        };
        let (slot, id) = match self.case_model() {
            Some(found) => found,
            None => {
                let index = self.add_plate();
                let taken = |name: &str| self.plates.iter().any(|p| p.name == name);
                let name = if taken(PLATE_NAME) {
                    (2..)
                        .map(|n| format!("{PLATE_NAME} {n}"))
                        .find(|name| !taken(name))
                        .unwrap_or_default()
                } else {
                    PLATE_NAME.to_string()
                };
                self.plates[index].name = name;
                let at = Vec3::new(self.machine.size_x * 0.5, self.machine.size_y * 0.5, 0.0);
                let Some(doc) = self.plates[index].doc.as_mut() else {
                    return;
                };
                let id = doc.add_solid(PLATE_NAME.into(), Self::centred_case(&output), at, None);
                self.carrying.on_plate = doc.object(id).map(|o| (id, o.mesh_rev));
                (Some(index), id)
            }
        };
        if let Some(i) = slot {
            self.show_plate(i);
        }
        self.picked.clear();
        self.picked.insert(id);
        self.doc.selection = Selection::Object(id);
        self.status = "The case on its own plate · settings keep changing it here".into();
    }

    /// Saves the case for the printer that prints TPU.
    pub(super) fn case_save(&mut self) {
        let Some(output) = self.carrying.made.as_ref().map(|m| Arc::clone(&m.output)) else {
            return;
        };
        let Some(mut path) = FileDialog::new(Ask::CaseSave)
            .add_filter("3MF", &["3mf"])
            .add_filter("STL", &["stl"])
            .set_file_name(format!("{PLATE_NAME}.3mf"))
            .save_file()
        else {
            return;
        };
        if path.extension().is_none() {
            path.set_extension("3mf");
        }
        self.status = match case::export_case_mesh(&output, PLATE_NAME, &path) {
            Ok(()) => format!(
                "Saved {} · print it in soft TPU, open side up",
                path.display()
            ),
            Err(err) => format!("Not saved: {err:#}"),
        };
    }

    /// The case from above, its size and weight, what to look out for, and
    /// where to send it.
    fn case_preview(&mut self, ui: &mut egui::Ui) {
        use egui_phosphor::regular as icon;
        let Some(made) = &self.carrying.made else {
            return;
        };
        let [bx, by, bz] = made.output.block_dims_mm;
        let width = ui.available_width();
        let height = (width * by / bx.max(1.0)).min(PREVIEW_HEIGHT);
        let size = egui::vec2(height * bx / by.max(1.0), height);
        let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
        let painter = ui.painter_at(rect);
        painter.image(
            made.picture.id(),
            rect,
            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            egui::Color32::WHITE,
        );
        let font = egui::FontId::proportional(15.0);
        for (i, pocket) in made.output.pockets.iter().enumerate() {
            let [x0, y0] = pocket.footprint_min_xy_mm;
            let [x1, y1] = pocket.footprint_max_xy_mm;
            let at = egui::pos2(
                rect.left() + (x0 + x1) * 0.5 / bx * rect.width(),
                rect.bottom() - (y0 + y1) * 0.5 / by * rect.height(),
            );
            let number = (i + 1).to_string();
            for off in [(-1.0, 0.0), (1.0, 0.0), (0.0, -1.0), (0.0, 1.0)] {
                painter.text(
                    at + egui::vec2(off.0, off.1),
                    egui::Align2::CENTER_CENTER,
                    &number,
                    font.clone(),
                    egui::Color32::BLACK,
                );
            }
            painter.text(
                at,
                egui::Align2::CENTER_CENTER,
                &number,
                font.clone(),
                egui::Color32::WHITE,
            );
        }
        if made.names.len() > 1 {
            let names: Vec<String> = made
                .names
                .iter()
                .enumerate()
                .map(|(i, name)| format!("{} {name}", i + 1))
                .collect();
            ui.weak(names.join(" · "));
        }
        ui.label(format!(
            "{bx:.0} × {by:.0} × {bz:.0} mm · {:.0} g of TPU if printed solid",
            made.output.material.mass_g
        ))
        .on_hover_text("Far less with the usual 10 to 20% infill, which also keeps the case soft");
        let issues: Vec<(CheckLevel, String)> = made
            .output
            .report
            .issues
            .iter()
            .map(|issue| (issue.level, issue.message.clone()))
            .collect();
        for (level, message) in issues.iter().take(6) {
            let (symbol, colour) = match level {
                CheckLevel::Error => (icon::WARNING_OCTAGON, PROBLEM),
                CheckLevel::Warning => (icon::INFO, ADVICE),
            };
            ui.colored_label(colour, format!("{symbol}  {message}"));
        }
        if issues.len() > 6 {
            ui.weak(format!("and {} more", issues.len() - 6));
        }
        let fine = made.output.report.can_export();
        let on_case_plate = matches!(self.case_model(), Some((None, _)));
        let source_plate = on_case_plate
            .then(|| {
                self.carrying
                    .source
                    .as_ref()
                    .and_then(|name| self.plates.iter().position(|p| &p.name == name))
            })
            .flatten();
        let (mut save, mut view, mut back, mut space) = (false, false, false, false);
        ui.horizontal_wrapped(|ui| {
            save = ui
                .add_enabled(
                    fine,
                    egui::Button::new(format!("{}  Save case…", icon::FLOPPY_DISK)),
                )
                .on_hover_text("3MF or STL, to print in soft TPU with the open side up")
                .on_disabled_hover_text("Fix the problems in red first")
                .clicked();
            if on_case_plate {
                if source_plate.is_some() {
                    back = ui
                        .button(format!("{}  Back to minis", icon::ARROW_LEFT))
                        .on_hover_text("Return to the plate with your minis")
                        .clicked();
                }
            } else {
                view = ui
                    .button(format!("{}  View in 3D", icon::CUBE))
                    .on_hover_text(
                        "Puts it on a plate of its own, where the settings keep changing it",
                    )
                    .clicked();
                if made.names.len() > 1 {
                    space = ui
                        .button(format!("{}  Space minis", icon::SQUARES_FOUR))
                        .on_hover_text(
                            "Arranges the minis with enough gap for pocket walls and clearance",
                        )
                        .clicked();
                }
            }
        });
        if save {
            self.case_save();
        }
        if view {
            self.case_to_plate();
        }
        if back && let Some(i) = source_plate {
            self.show_plate(i);
        }
        if space {
            let (chosen, _) = self.case_chosen(self.carrying.only_picked);
            let ids: Vec<u64> = chosen
                .iter()
                .filter_map(|m| m.parts.first().copied())
                .collect();
            if ids.len() > 1 {
                let p = &self.carrying.params;
                let gap = (p.wall_between_voids_mm + 2.0 * p.clearance_mm + 0.5).max(4.0);
                let (placed, aside) =
                    self.doc
                        .arrange_with_gap(&ids, self.machine.size_x, self.machine.size_y, gap);
                self.invalidate_slice();
                self.status = if aside > 0 {
                    format!("Spaced {placed} minis with {gap:.1} mm gaps · {aside} set aside")
                } else {
                    format!("Spaced {placed} minis with {gap:.1} mm gaps for the case")
                };
            }
        }
    }

    /// Every setting, in sections for what it changes.
    fn case_settings(&mut self, ui: &mut egui::Ui) {
        let made_size = self.carrying.made.as_ref().map(|m| m.output.block_dims_mm);
        let p = &mut self.carrying.params;
        egui::CollapsingHeader::new("Pockets")
            .default_open(true)
            .show(ui, |ui| {
                percent(
                    ui,
                    "fit",
                    &mut p.conformity_pct,
                    "How closely each pocket follows its mini\n0%: a plain, rounded pocket\n100%: a tight shrink-wrap of every detail",
                );
                mm_field(ui, "Clearance", &mut p.clearance_mm, 0.0..=3.0, "Gap all round each mini");
                mm_field(ui, "Wall smoothing", &mut p.wall_smoothing_mm, 0.0..=5.0, "Turns the pockets' side walls into flowing curves, which print cleaner in TPU\n0: follow every fold of the mini\nThe clearance is kept whatever it is set to");
                mm_field(ui, "Floor smoothing", &mut p.smoothing_radius_mm, 0.0..=5.0, "Rounds the floors and shelves inside the pockets");
                ui.horizontal(|ui| {
                    let by = ui.label("Flare").id;
                    ui.add(
                        egui::DragValue::new(&mut p.draft_angle_deg)
                            .range(0.0..=5.0)
                            .speed(0.05)
                            .suffix("°")
                            .max_decimals(1),
                    ).labelled_by(by)
                    .on_hover_text("Widens the pockets toward the opening, so minis go in and out more easily");
                });
                mm_field(ui, "Below the top", &mut p.front_face_margin_mm, 0.0..=20.0, "How far each mini's highest point sits below the case's top face");
            });
        egui::CollapsingHeader::new("Holding the minis")
            .default_open(true)
            .show(ui, |ui| {
                choose(
                    ui,
                    "Bumps",
                    &mut p.retention_level,
                    &[
                        (RetentionLevel::Off, "Off"),
                        (RetentionLevel::Light, "Light"),
                        (RetentionLevel::Normal, "Normal"),
                        (RetentionLevel::Firm, "Firm"),
                    ],
                    "Small bumps on the pocket walls that the mini clicks past going in, and that hold it in until it is pulled out",
                );
                if p.retention_level != RetentionLevel::Off {
                    mm_field(ui, "Click", &mut p.retention_interference_mm, 0.0..=2.0, "How far the soft TPU gives as the mini clicks past a bump");
                    mm_field(ui, "Keep off parts under", &mut p.fragile_part_threshold_mm, 1.0..=10.0, "No bump touches a part of the mini thinner than this");
                }
                choose(
                    ui,
                    "Round bases",
                    &mut p.base_fit,
                    &[
                        (BaseFit::Loose, "Loose"),
                        (BaseFit::Snug, "Snug"),
                        (BaseFit::Friction, "Tight"),
                    ],
                    "How closely the pocket grips a round or square base, if the mini has one",
                );
            });
        egui::CollapsingHeader::new("Finger scoops").show(ui, |ui| {
            let mut count = p.finger_notches;
            ui.add(egui::Slider::new(&mut count, 0..=4).text("per mini"))
                .on_hover_text(
                    "Scoops beside each pocket to push a finger in and lift the mini out",
                );
            p.finger_notches = count;
            if count > 0 {
                mm_field(
                    ui,
                    "Width",
                    &mut p.notch_width_mm,
                    8.0..=40.0,
                    "Across each scoop",
                );
                percent(
                    ui,
                    "deep",
                    &mut p.notch_depth_pct,
                    "How deep each scoop goes, of the pocket's depth",
                );
                p.notch_depth_pct = p.notch_depth_pct.max(20.0);
            }
        });
        egui::CollapsingHeader::new("Block").show(ui, |ui| {
            let mut mode = match p.block_size_mode {
                BlockSizeMode::AutoFit => 0,
                BlockSizeMode::Fixed { .. } => 1,
                BlockSizeMode::MatchContainer { .. } => 2,
            };
            let before = mode;
            choose(
                ui,
                "Size",
                &mut mode,
                &[(0, "Fit the minis"), (1, "Exact"), (2, "Fit a box")],
                "Fit a box: measure the inside of a box or drawer, and the case slides into it",
            );
            if mode != before {
                let [x, y, z] = made_size.unwrap_or([100.0, 80.0, 40.0]);
                p.block_size_mode = match mode {
                    1 => BlockSizeMode::Fixed {
                        length_mm: x.ceil(),
                        width_mm: y.ceil(),
                        height_mm: z.ceil(),
                    },
                    2 => BlockSizeMode::MatchContainer {
                        inside_length_mm: x.ceil() + 1.0,
                        inside_width_mm: y.ceil() + 1.0,
                        inside_height_mm: z.ceil(),
                        fit_tolerance_mm: -0.5,
                    },
                    _ => BlockSizeMode::AutoFit,
                };
            }
            match &mut p.block_size_mode {
                BlockSizeMode::AutoFit => {}
                BlockSizeMode::Fixed {
                    length_mm,
                    width_mm,
                    height_mm,
                } => {
                    mm_field(ui, "Length", length_mm, 20.0..=400.0, "Along X");
                    mm_field(ui, "Width", width_mm, 20.0..=400.0, "Along Y");
                    mm_field(ui, "Height", height_mm, 20.0..=400.0, "Along Z");
                }
                BlockSizeMode::MatchContainer {
                    inside_length_mm,
                    inside_width_mm,
                    inside_height_mm,
                    fit_tolerance_mm,
                } => {
                    mm_field(ui, "Inside length", inside_length_mm, 20.0..=400.0, "Measured inside the box");
                    mm_field(ui, "Inside width", inside_width_mm, 20.0..=400.0, "Measured inside the box");
                    mm_field(ui, "Inside height", inside_height_mm, 20.0..=400.0, "Measured inside the box");
                    let mut gap = -*fit_tolerance_mm;
                    mm_field(ui, "Gap to the box", &mut gap, 0.0..=5.0, "All round, so the case slides in and out");
                    *fit_tolerance_mm = -gap;
                }
            }
            mm_field(ui, "Side walls", &mut p.side_margin_mm, 1.5..=30.0, "TPU between the pockets and the outside");
            mm_field(ui, "Between pockets", &mut p.wall_between_voids_mm, 1.2..=20.0, "The least TPU between two pockets · spread the minis further apart on the plate for more");
            mm_field(ui, "Floor", &mut p.floor_thickness_mm, 1.2..=20.0, "TPU under the deepest pocket");
            mm_field(ui, "Corner radius", &mut p.block_corner_radius_mm, 0.0..=20.0, "Rounds the upright corners");
            mm_field(ui, "Pocket rims", &mut p.front_edge_chamfer_mm, 0.0..=3.0, "Chamfer round each pocket's opening, to guide the mini in");
            mm_field(ui, "Top edge", &mut p.block_top_chamfer_mm, 0.0..=5.0, "Chamfer round the top of the block");
            mm_field(ui, "Bottom edge", &mut p.block_edge_chamfer_mm, 0.0..=5.0, "Chamfer round the bottom of the block");
        });
        egui::CollapsingHeader::new("Labels, magnets and holes").show(ui, |ui| {
            let labels = &mut p.addons.labels;
            let mut words = labels.side_label.clone().unwrap_or_default();
            ui.horizontal(|ui| {
                ui.label("On the side");
                ui.add(
                    egui::TextEdit::singleline(&mut words)
                        .hint_text("No label")
                        .desired_width(160.0),
                )
                .named("Label on the front");
            });
            let wanted = (!words.trim().is_empty()).then_some(words);
            if wanted.is_some() && labels.side_label.is_none() && labels.style == LabelStyle::None {
                labels.style = LabelStyle::Debossed;
            }
            labels.side_label = wanted;
            let mut names = labels.per_pocket;
            if ui
                .checkbox(&mut names, "Name each pocket")
                .on_hover_text("In front of it, as big as the rim there allows")
                .changed()
                && names
                && labels.style == LabelStyle::None
            {
                labels.style = LabelStyle::Debossed;
            }
            labels.per_pocket = names;
            if labels.side_label.is_some() || labels.per_pocket {
                choose(
                    ui,
                    "Letters",
                    &mut labels.style,
                    &[
                        (LabelStyle::Debossed, "Sunken"),
                        (LabelStyle::Embossed, "Raised"),
                    ],
                    "Sunken letters stay readable when the case rubs against others",
                );
                mm_field(
                    ui,
                    "Letter height",
                    &mut labels.font_size_mm,
                    2.5..=16.0,
                    "Pocket names shrink to fit their rim",
                );
                mm_field(
                    ui,
                    "Letter depth",
                    &mut labels.depth_mm,
                    0.3..=2.0,
                    "How deep the letters sink in, or stand out",
                );
            }
            ui.separator();
            let mut magnets = p.addons.magnet_pockets.is_some();
            if ui
                .checkbox(&mut magnets, "Corner magnets")
                .on_hover_text("Holes in the top corners for magnets that hold a lid")
                .changed()
            {
                p.addons.magnet_pockets = magnets.then(MagnetPockets::default);
            }
            if let Some(m) = &mut p.addons.magnet_pockets {
                mm_field(
                    ui,
                    "Magnet width",
                    &mut m.diameter_mm,
                    2.0..=20.0,
                    "Across the magnet · add 0.1 to 0.3 mm for a push fit in TPU",
                );
                mm_field(
                    ui,
                    "Magnet height",
                    &mut m.depth_mm,
                    0.5..=20.0,
                    "How deep the holes go",
                );
                mm_field(
                    ui,
                    "From the corner",
                    &mut m.inset_from_edge_mm,
                    2.0..=40.0,
                    "From each side to the middle of the magnet",
                );
            }
            let mut holes = p.addons.lightening_grid.is_some();
            if ui
                .checkbox(&mut holes, "Save TPU with holes from below")
                .on_hover_text(
                    "Round holes up into the solid parts between pockets, leaving the top closed",
                )
                .changed()
            {
                p.addons.lightening_grid = holes.then(LighteningGrid::default);
            }
            if let Some(g) = &mut p.addons.lightening_grid {
                mm_field(
                    ui,
                    "Hole width",
                    &mut g.hole_diameter_mm,
                    3.0..=30.0,
                    "Across each hole",
                );
                mm_field(
                    ui,
                    "Hole spacing",
                    &mut g.spacing_mm,
                    4.0..=60.0,
                    "From middle to middle",
                );
                mm_field(
                    ui,
                    "Wall round holes",
                    &mut g.min_wall_mm,
                    1.0..=10.0,
                    "The least TPU left between holes and pockets",
                );
            }
        });
        egui::CollapsingHeader::new("For the printer").show(ui, |ui| {
            mm_field(ui, "Thinnest part", &mut p.min_feature_size_mm, 0.8..=3.0, "TPU thinner than this is left out · about three nozzle widths");
            mm_field(ui, "Detail", &mut p.mesh_resolution_mm, 0.1..=1.0, "How finely the pockets follow the minis · smaller is slower and makes a bigger file");
        });
        *p = p.sanitized();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::box_mesh;

    /// A plate with a model, a raised word and a cut-out on it, and a
    /// second model.
    fn plate() -> Document {
        let mut doc = Document::new();
        let cube = || box_mesh([0.0; 3], [10.0; 3]);
        let knight = doc.add_solid("Knight".into(), cube(), Vec3::ZERO, None);
        doc.add_solid(
            "Shield".into(),
            cube(),
            Vec3::new(5.0, 0.0, 0.0),
            Some((knight, VolumeKind::Part)),
        );
        doc.add_solid(
            "Drain".into(),
            cube(),
            Vec3::new(2.0, 0.0, 0.0),
            Some((knight, VolumeKind::Negative)),
        );
        doc.add_solid("Orc".into(), cube(), Vec3::new(40.0, 0.0, 0.0), None);
        doc
    }

    #[test]
    fn a_model_and_its_parts_are_one_mini_without_its_cut_outs() {
        let doc = plate();
        let (minis, _) = minis_on(&doc, None, None);
        let names: Vec<&str> = minis.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["Knight", "Orc"]);
        assert_eq!(minis[0].parts.len(), 2);
    }

    #[test]
    fn only_the_case_itself_and_unpicked_models_are_left_out() {
        let doc = plate();
        let orc = doc.objects.last().unwrap().id;
        assert_eq!(minis_on(&doc, Some(orc), None).0.len(), 1);
        let picked = std::collections::HashSet::from([orc]);
        let (minis, _) = minis_on(&doc, None, Some(&picked));
        assert_eq!(minis.len(), 1);
        assert_eq!(minis[0].name, "Orc");
    }

    #[test]
    fn moving_a_mini_is_a_change() {
        let mut doc = plate();
        let before = minis_on(&doc, None, None).1;
        assert_eq!(before, minis_on(&doc, None, None).1);
        doc.objects[0].position.x += 1.0;
        assert_ne!(before, minis_on(&doc, None, None).1);
    }
}
