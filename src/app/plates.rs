//! The plates of a project: the one in view, and the others kept with
//! their models, supports and history, to show in turn, move models
//! between, and slice and export one after another.

use super::Named as _;
use super::touch::Fingers as _;
use super::{AmberApp, View, default_export_name, plural, sanitize_filename, touch, write_print};
use crate::files::{Ask, FileDialog};
use crate::scene::{Carried, Document, VolumeKind};
use crate::slice;
use eframe::egui;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// A plate of the project. The one in view lends its document to the
/// window, so it holds none here.
pub(super) struct PlateSlot {
    pub(super) name: String,
    pub(super) doc: Option<Document>,
}

impl PlateSlot {
    /// The plate in view, called `name`.
    pub(super) fn shown(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            doc: None,
        }
    }
}

/// Every plate sliced and written in turn, away from the window.
pub(super) struct AllExport {
    folder: PathBuf,
    /// What the worker is on, for the status line.
    progress: Arc<Mutex<String>>,
    cancel: Arc<AtomicBool>,
    worker: std::thread::JoinHandle<Vec<Result<PathBuf, String>>>,
}

/// One plate's work for [`AllExport`]: its name, what to slice, and where
/// the print file goes.
type PlateJob = (String, Vec<slice::stack::Group>, Vec<slice::Drain>, PathBuf);

/// The name a new plate gets: the first "Plate n" no plate has.
fn fresh_name(plates: &[PlateSlot]) -> String {
    (1..)
        .map(|n| format!("Plate {n}"))
        .find(|name| plates.iter().all(|plate| &plate.name != name))
        .unwrap_or_default()
}

/// How many models a plate holds, a model with parts or text counting once.
fn model_count(doc: &Document) -> usize {
    let groups: std::collections::HashSet<u64> = doc
        .objects
        .iter()
        .filter(|o| o.kind != VolumeKind::Negative)
        .map(|o| o.assembly_id())
        .collect();
    groups.len()
}

impl AmberApp {
    /// Plate `i`'s document: the window's own for the plate in view.
    pub(super) fn plate_doc(&self, i: usize) -> &Document {
        if i == self.active_plate {
            &self.doc
        } else {
            self.plates[i]
                .doc
                .as_ref()
                .expect("a plate out of view keeps its document")
        }
    }

    /// Changes whenever any plate does, or a plate is added, removed or
    /// renamed: a save and the kept copy are compared with it.
    pub(super) fn project_stamp(&self) -> u64 {
        (0..self.plates.len()).fold(self.plates_rev, |stamp, i| {
            stamp
                .wrapping_mul(0x100_0000_01B3)
                .wrapping_add(self.plate_doc(i).changed)
        })
    }

    /// Whether no plate holds a model.
    pub(super) fn project_empty(&self) -> bool {
        (0..self.plates.len()).all(|i| self.plate_doc(i).objects.is_empty())
    }

    /// The name of the plate in view, when the project has several.
    pub(super) fn shown_plate_name(&self) -> Option<&str> {
        (self.plates.len() > 1).then(|| self.plates[self.active_plate].name.as_str())
    }

    /// Shows plate `i` in the window. The plate left keeps its models and
    /// history; a slice of it under way stops.
    pub(super) fn show_plate(&mut self, i: usize) {
        if i == self.active_plate || i >= self.plates.len() {
            return;
        }
        if let Some(job) = self.job.take() {
            job.cancel.store(true, Ordering::Relaxed);
        }
        self.send_after = None;
        self.close_print_file();
        let Some(mut next) = self.plates[i].doc.take() else {
            return;
        };
        // Support, raft and hole settings are the project's, not a plate's.
        next.copy_settings(&self.doc);
        let left = std::mem::replace(&mut self.doc, next);
        self.plates[self.active_plate].doc = Some(left);
        self.active_plate = i;
        self.picked.clear();
        // Tips are numbered plate by plate: these are other tips there.
        self.selected_supports.clear();
        self.hidden_models.clear();
        self.tip_field_for = None;
        self.island_marks.clear();
        self.island_gen = self.island_gen.wrapping_add(1);
        self.invalidate_slice();
        if self.view == View::Preview {
            self.view = View::Prepare;
        }
        self.export_name = default_export_name(&self.doc, self.machine.extension);
        self.status = format!(
            "{} · {}",
            self.plates[i].name,
            plural(model_count(&self.doc), "model", "models")
        );
    }

    /// Adds an empty plate after the others and returns its place.
    pub(super) fn add_plate(&mut self) -> usize {
        let doc = self.doc.empty_like();
        let name = fresh_name(&self.plates);
        self.plates.push(PlateSlot {
            name,
            doc: Some(doc),
        });
        self.plates_rev = self.plates_rev.wrapping_add(1);
        self.plates.len() - 1
    }

    /// Deletes plate `i` with its models. The last plate stays.
    pub(super) fn remove_plate(&mut self, i: usize) {
        if self.plates.len() < 2 || i >= self.plates.len() {
            return;
        }
        if i == self.active_plate {
            self.show_plate(if i == 0 { 1 } else { i - 1 });
        }
        let gone = self.plates.remove(i);
        if self.active_plate > i {
            self.active_plate -= 1;
        }
        self.plates_rev = self.plates_rev.wrapping_add(1);
        self.status = format!("Deleted {}", gone.name);
    }

    pub(super) fn rename_plate(&mut self, i: usize, name: &str) {
        let name = name.trim();
        if name.is_empty() || i >= self.plates.len() || self.plates[i].name == name {
            return;
        }
        self.plates[i].name = name.to_string();
        self.plates_rev = self.plates_rev.wrapping_add(1);
    }

    /// Moves the models `ids` belong to, with their supports and holes, to
    /// plate `target`, or to a new plate with `None`. Each keeps its spot
    /// when it is free there and finds free space otherwise. Undoing on
    /// either plate takes back both halves.
    pub(super) fn move_to_plate(&mut self, ids: &[u64], target: Option<usize>) {
        let target = match target {
            Some(t) if t < self.plates.len() && t != self.active_plate => t,
            Some(_) => return,
            None => self.add_plate(),
        };
        self.move_link = self.move_link.wrapping_add(1);
        let link = self.move_link;
        let carried = self.doc.lift(ids, Some(link));
        if carried.is_empty() {
            return;
        }
        let (x, y) = (self.machine.size_x, self.machine.size_y);
        let source = &self.doc;
        if let Some(doc) = self.plates[target].doc.as_mut() {
            doc.copy_settings(source);
            doc.put(&carried, x, y, Some(link));
        }
        self.picked.clear();
        self.invalidate_slice();
        self.status = format!(
            "Moved {} to {}",
            plural(carried.models(), "model", "models"),
            self.plates[target].name
        );
    }

    /// Puts copied models on the plate in view, where they stood if that
    /// spot is free and in free space otherwise.
    pub(super) fn paste_models(&mut self, carried: &Carried) {
        if carried.is_empty() {
            self.status = "Nothing copied · select models and press Ctrl+C".into();
            return;
        }
        let (x, y) = (self.machine.size_x, self.machine.size_y);
        let added = self.doc.put(carried, x, y, None);
        self.picked = added
            .iter()
            .copied()
            .filter(|&id| {
                self.doc
                    .object(id)
                    .is_some_and(|o| o.label_host().is_none())
            })
            .collect();
        self.invalidate_slice();
        self.status = format!("Pasted {}", plural(carried.models(), "model", "models"));
    }

    /// After undoing or redoing one half of a move between plates, does the
    /// same to the other half, if it is the next step on its plate.
    pub(super) fn follow_link(&mut self, link: u64, undo: bool) {
        let done = if undo { "Undone" } else { "Redone" };
        for (i, slot) in self.plates.iter_mut().enumerate() {
            if i == self.active_plate {
                continue;
            }
            let Some(doc) = slot.doc.as_mut() else {
                continue;
            };
            let next = if undo {
                doc.undo_link()
            } else {
                doc.redo_link()
            };
            if next == Some(link) {
                if undo {
                    doc.undo();
                } else {
                    doc.redo();
                }
                self.status = format!("{done} the move · on {} too", slot.name);
                return;
            }
        }
        self.status = format!("{done} on this plate only · the other plate changed since");
    }

    /// The row of plate tabs above the view: click one to show it,
    /// double-click or right-click to rename, + to add one.
    pub(super) fn plate_tabs(&mut self, ui: &mut egui::Ui) {
        let mut show = None;
        let mut add = false;
        let mut remove = None;
        let mut rename = None;
        let mut renamed = None;
        let mut export_all = false;
        let mut stop = false;
        ui.horizontal(|ui| {
            for i in 0..self.plates.len() {
                if let Some((editing, name, focused)) = self.plate_rename.as_mut()
                    && *editing == i
                {
                    let edit = ui
                        .add(egui::TextEdit::singleline(name).desired_width(110.0))
                        .named("Plate name");
                    if !*focused {
                        edit.request_focus();
                        *focused = true;
                    } else if edit.lost_focus() {
                        renamed = Some((i, name.clone()));
                    }
                    continue;
                }
                let models = model_count(self.plate_doc(i));
                let name = &self.plates[i].name;
                let text = if models > 0 {
                    format!("{name}  ·  {models}")
                } else {
                    name.clone()
                };
                let tab = ui
                    .selectable_label(i == self.active_plate, text)
                    .on_hover_text("Click to show · double-click to rename · right-click for more");
                if tab.double_clicked() {
                    rename = Some(i);
                } else if tab.clicked() {
                    show = Some(i);
                }
                let several = self.plates.len() > 1;
                let armed = self.plate_delete == Some(i);
                let mut arm = false;
                let open = tab.context_menu(|ui| {
                    if ui.button("Rename").clicked() {
                        rename = Some(i);
                        ui.close();
                    }
                    let delete = if models == 0 {
                        "Delete plate".to_string()
                    } else if armed {
                        format!("Click again to delete {}", plural(models, "model", "models"))
                    } else {
                        format!("Delete plate and its {}…", plural(models, "model", "models"))
                    };
                    if ui
                        .add_enabled(several, egui::Button::new(delete))
                        .on_disabled_hover_text("A project keeps at least one plate")
                        .on_hover_text("A deleted plate cannot be brought back")
                        .clicked()
                    {
                        if models == 0 || armed {
                            remove = Some(i);
                            ui.close();
                        } else {
                            arm = true;
                        }
                    }
                });
                if arm {
                    self.plate_delete = Some(i);
                } else if open.is_none() && armed {
                    self.plate_delete = None;
                }
            }
            if ui
                .button("+")
                .on_hover_text(
                    "Add a plate · each slices and exports on its own · right-click a model to move it to another",
                )
                .clicked()
            {
                add = true;
            }
            if self.all_export.is_some() {
                if ui
                    .button("Stop exporting")
                    .on_hover_text("Stops after the plate being sliced")
                    .clicked()
                {
                    stop = true;
                }
            } else if self.plates.len() > 1
                && ui
                    .button("Export all plates…")
                    .on_hover_text("Slices every plate with models and writes a print file for each into one folder")
                    .clicked()
            {
                export_all = true;
            }
            if self.view != View::Preview || self.touch.compact {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if self.touch.compact {
                        let hidden = self.touch.panel_hidden;
                        let sides = egui_phosphor::regular::SIDEBAR_SIMPLE;
                        if ui.selectable_label(!hidden, sides).clicked() {
                            self.touch.panel_hidden = !hidden;
                        }
                    }
                    if self.view == View::Preview {
                        return;
                    }
                    if touch::on() {
                        if ui
                            .button(egui_phosphor::regular::ARROW_CLOCKWISE)
                            .named("Redo")
                            .clicked()
                        {
                            self.redo_here();
                        }
                        if ui
                            .button(egui_phosphor::regular::ARROW_COUNTER_CLOCKWISE)
                            .named("Undo")
                            .clicked()
                        {
                            self.undo_here();
                        }
                    }
                    if ui
                        .little_button("Fit")
                        .on_hover_text("Fit view (F)")
                        .clicked()
                    {
                        self.fit_view();
                    }
                    for (label, yaw, pitch, tip) in [
                        ("Right", 90.0, 0.0, "Right view (Alt+7)"),
                        ("Left", -90.0, 0.0, "Left view (Alt+6)"),
                        ("Back", 180.0, 0.0, "Back view (Alt+5)"),
                        ("Front", 0.0, 0.0, "Front view (Alt+4)"),
                        ("Bot", 0.0, -80.0, "Bottom view through plate (Alt+3)"),
                        ("Top", 0.0, 89.0, "Top view (Alt+2)"),
                        ("Iso", 32.0, 28.0, "Isometric view (Alt+1)"),
                    ] {
                        // A phone keeps the two a finger cannot easily reach;
                        // the rest are in the View menu.
                        if self.touch.compact && !matches!(label, "Iso" | "Bot") {
                            continue;
                        }
                        if ui.little_button(label).on_hover_text(tip).clicked() {
                            self.set_camera_view(yaw, pitch);
                        }
                    }
                });
            }
        });
        if stop {
            self.stop_all_plates();
        }
        if let Some((i, name)) = renamed {
            self.plate_rename = None;
            self.rename_plate(i, &name);
        }
        if let Some(i) = rename {
            self.plate_rename = Some((i, self.plates[i].name.clone(), false));
        }
        if let Some(i) = show {
            self.show_plate(i);
        }
        if add {
            let i = self.add_plate();
            self.show_plate(i);
        }
        if let Some(i) = remove {
            self.plate_delete = None;
            self.remove_plate(i);
        }
        if export_all {
            self.export_all_plates();
        }
    }

    /// Slices every plate that has models and writes each as a print file
    /// named for the plate into a folder the user picks, one after another
    /// away from the window.
    pub(super) fn export_all_plates(&mut self) {
        if self.all_export.is_some() {
            self.status = "Already exporting the plates".into();
            return;
        }
        let mut dialog =
            FileDialog::new(Ask::PlatesFolder).set_title("Folder for the plates' print files");
        // Beside the project, when it has been saved: the likeliest place.
        if let Some(dir) = self.plate_path.as_deref().and_then(std::path::Path::parent) {
            dialog = dialog.set_directory(dir);
        }
        let Some(folder) = dialog.pick_folder() else {
            return;
        };
        let format = self.chosen_format();
        let ext = self.machine.format_extension(format);
        let stem = sanitize_filename(&self.export_name, ext);
        let stem = stem
            .strip_suffix(&format!(".{ext}"))
            .unwrap_or(&stem)
            .to_string();
        let mut jobs: Vec<PlateJob> = Vec::new();
        let mut skipped = Vec::new();
        for i in 0..self.plates.len() {
            let doc = self.plate_doc(i);
            let name = self.plates[i].name.clone();
            let groups = doc.solid_groups();
            if groups.iter().all(|g| g.solids.is_empty()) {
                continue;
            }
            if !doc.own_exposures(self.settings.exposure_s).is_empty()
                && !self.machine.stacks_exposures(format)
            {
                skipped.push(format!(
                    "{name}: {}",
                    crate::formats::no_steps(self.machine, format)
                ));
                continue;
            }
            let file = sanitize_filename(&format!("{stem}-{name}"), ext);
            jobs.push((name, groups, doc.drain_inputs(), folder.join(file)));
        }
        if jobs.is_empty() {
            self.status = if skipped.is_empty() {
                "No plate has models to export".into()
            } else {
                skipped.join(" · ")
            };
            return;
        }
        let (machine, settings) = (self.machine, self.settings.clone());
        let progress = Arc::new(Mutex::new(String::from("Slicing the plates…")));
        let cancel = Arc::new(AtomicBool::new(false));
        let (progress_thread, cancel_thread) = (Arc::clone(&progress), Arc::clone(&cancel));
        let count = jobs.len();
        let worker = std::thread::spawn(move || {
            let mut done: Vec<Result<PathBuf, String>> = skipped.into_iter().map(Err).collect();
            for (k, (name, groups, drains, path)) in jobs.into_iter().enumerate() {
                if cancel_thread.load(Ordering::Relaxed) {
                    done.push(Err(format!("{name}: stopped")));
                    continue;
                }
                if let Ok(mut line) = progress_thread.lock() {
                    *line = format!("Slicing {name} · plate {} of {count}…", k + 1);
                }
                let written = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    slice::stack::slice_groups(
                        groups,
                        &drains,
                        machine,
                        &settings,
                        Some(Arc::clone(&cancel_thread)),
                        None,
                    )
                }))
                .unwrap_or_else(|_| Err("slicing failed".into()))
                .and_then(|sliced| {
                    write_print(&path, Arc::new(sliced), None, machine, &settings, format)
                        .map_err(|err| err.to_string())
                });
                done.push(
                    written
                        .map(|()| path)
                        .map_err(|err| format!("{name}: {err}")),
                );
            }
            done
        });
        self.status = format!("Slicing {}…", plural(count, "plate", "plates"));
        self.all_export = Some(AllExport {
            folder,
            progress,
            cancel,
            worker,
        });
    }

    /// Stops the plates' export after the plate being sliced.
    pub(super) fn stop_all_plates(&mut self) {
        if let Some(all) = &self.all_export {
            all.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Before Amber closes: the plate being written is finished, so no
    /// staging folder is left behind, and the rest are left out.
    pub(super) fn finish_all_plates(&mut self) {
        self.stop_all_plates();
        if let Some(all) = self.all_export.take() {
            let _ = all.worker.join();
        }
    }

    /// Reports on the plates' export: progress while it runs, then what was
    /// written and what was not.
    pub(super) fn poll_all_plates(&mut self, ctx: &egui::Context) {
        let Some(all) = &self.all_export else {
            return;
        };
        if !all.worker.is_finished() {
            if let Ok(line) = all.progress.lock() {
                self.status = line.clone();
            }
            ctx.request_repaint_after(std::time::Duration::from_millis(200));
            return;
        }
        let Some(all) = self.all_export.take() else {
            return;
        };
        let results = all
            .worker
            .join()
            .unwrap_or_else(|_| vec![Err("Export failed".into())]);
        let written = results.iter().filter(|r| r.is_ok()).count();
        let failed: Vec<String> = results.into_iter().filter_map(Result::err).collect();
        let wrote = format!(
            "Wrote {} to {}",
            plural(written, "print file", "print files"),
            all.folder.display()
        );
        self.status = if failed.is_empty() {
            wrote
        } else {
            format!("{wrote} · {}", failed.join(" · "))
        };
    }
}
