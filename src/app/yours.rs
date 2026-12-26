//! Your own printers and your saved settings, in the window.

use super::touch::Fingers as _;
use super::*;
use crate::own::{self, FileKind, OwnPrinter, SavedSettings};
use egui_phosphor::regular as icon;

/// The form that adds one of your printers, or changes one.
pub(super) struct PrinterForm {
    printer: OwnPrinter,
    /// The id of the printer being changed; `None` adds one.
    editing: Option<String>,
    kinds: Vec<FileKind>,
}

/// Your printers and saved settings, as on disk.
#[derive(Default)]
pub(super) struct Yours {
    loaded: bool,
    printers: Vec<OwnPrinter>,
    settings: Vec<SavedSettings>,
    form: Option<PrinterForm>,
    /// The name the current settings are about to be saved under, and
    /// whether they are for this printer only.
    naming: Option<(String, bool)>,
    note: Option<String>,
}

impl Yours {
    /// The form for one of your printers is up.
    pub(super) fn is_open(&self) -> bool {
        self.form.is_some()
    }

    pub(super) fn close(&mut self) {
        self.form = None;
    }

    fn load(&mut self) {
        if !self.loaded {
            self.printers = own::load_printers();
            self.settings = own::load_settings();
            self.loaded = true;
        }
    }

    /// Settings saved for `resin` on this printer: the last saved for it
    /// alone, else the last saved for any printer.
    pub(super) fn saved_for(&mut self, resin: &str, machine_id: &str) -> Option<SavedSettings> {
        self.load();
        let mine = |s: &&SavedSettings| s.settings.resin == resin;
        self.settings
            .iter()
            .rev()
            .filter(mine)
            .find(|s| s.machine_id == machine_id)
            .or_else(|| {
                self.settings
                    .iter()
                    .rev()
                    .filter(mine)
                    .find(|s| s.machine_id.is_empty())
            })
            .cloned()
    }
}

impl AmberApp {
    /// Add a custom printer, and change or remove the one in use when it
    /// is yours. Goes under a printer list.
    pub(super) fn own_printer_buttons(&mut self, ui: &mut egui::Ui) {
        self.yours.load();
        ui.horizontal_wrapped(|ui| {
            if ui
                .button(format!("{}  Add custom printer…", icon::PLUS))
                .on_hover_text("Screen, build height and file format of a printer not in the list")
                .clicked()
            {
                let like = catalog::find(self.machine.id).unwrap_or(&catalog::PRINTERS[0]);
                let mut printer = OwnPrinter::like(like);
                printer.vendor.clear();
                self.yours.form = Some(PrinterForm {
                    printer,
                    editing: None,
                    kinds: own::file_kinds(),
                });
            }
            if catalog::is_own(self.machine.id) {
                let id = self.machine.id;
                if ui
                    .button(format!("{}  Edit…", icon::PENCIL_SIMPLE))
                    .clicked()
                    && let Some(printer) = self.yours.printers.iter().find(|p| p.id == id)
                {
                    self.yours.form = Some(PrinterForm {
                        printer: printer.clone(),
                        editing: Some(id.to_string()),
                        kinds: own::file_kinds(),
                    });
                }
                if ui
                    .button(format!("{}  Remove", icon::TRASH))
                    .on_hover_text("Delete this printer · models and plates stay")
                    .clicked()
                {
                    self.remove_own_printer(id);
                }
            }
        });
        if let Some(note) = &self.yours.note {
            ui.colored_label(egui::Color32::from_rgb(214, 154, 62), note.as_str());
        }
    }

    fn remove_own_printer(&mut self, id: &str) {
        let removed = self.yours.printers.iter().find(|p| p.id == id).cloned();
        self.yours.printers.retain(|p| p.id != id);
        self.yours.note = own::save_printers(&self.yours.printers).err();
        // Fall back to a printer from the list that reads the same file.
        let fallback = removed
            .and_then(|gone| {
                own::file_kinds()
                    .into_iter()
                    .find(|k| k.fits(&gone))
                    .map(|k| k.example.id)
            })
            .unwrap_or("anycubic-photon-m3-max");
        self.select_printer(fallback);
        self.status = "Printer removed".into();
    }

    /// The window with the printer form, while it is open.
    pub(super) fn show_own_printer(&mut self, ctx: &egui::Context) {
        let Some(mut form) = self.yours.form.take() else {
            return;
        };
        let mut open = true;
        let mut done = None;
        let title = if form.editing.is_some() {
            "Edit custom printer"
        } else {
            "Add custom printer"
        };
        super::touch::window(
            ctx,
            egui::Window::new(format!("{}  {title}", icon::PRINTER))
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .default_width(460.0),
            true,
        )
        .show(ctx, |ui| {
            done = self.own_printer_form(ui, &mut form);
        });
        match done {
            Some(true) => self.save_own_printer(form),
            Some(false) => {}
            None if open => self.yours.form = Some(form),
            None => {}
        }
    }

    /// Draws the form. `Some(true)` to save, `Some(false)` to cancel.
    fn own_printer_form(&mut self, ui: &mut egui::Ui, form: &mut PrinterForm) -> Option<bool> {
        let mut done = None;
        let p = &mut form.printer;
        egui::Grid::new("own-printer")
            .num_columns(2)
            .spacing([10.0, 6.0])
            .show(ui, |ui| {
                ui.label("Name");
                ui.add(
                    egui::TextEdit::singleline(&mut p.name)
                        .hint_text("Printer name")
                        .desired_width(260.0),
                ).named("Printer name");
                ui.end_row();

                ui.label("Maker");
                ui.add(
                    egui::TextEdit::singleline(&mut p.vendor)
                        .hint_text("Brand")
                        .desired_width(260.0),
                ).named("Brand");
                ui.end_row();

                ui.label("File format");
                let current = form
                    .kinds
                    .iter()
                    .position(|k| k.fits(p))
                    .map_or_else(|| format!(".{} ({})", p.printer_extension, p.format_name), |i| {
                        form.kinds[i].label.clone()
                    });
                let mut picked = None;
                egui::ComboBox::from_id_salt("own-kind")
                    .selected_text(current)
                    .width(260.0)
                    .height(320.0)
                    .show_ui(ui, |ui| {
                        for (i, kind) in form.kinds.iter().enumerate() {
                            let chosen = kind.fits(p);
                            if ui
                                .selectable_label(chosen, &kind.label)
                                .on_hover_text(format!("As the {} reads it", kind.example.name))
                                .clicked()
                            {
                                picked = Some(i);
                            }
                        }
                    })
                    .response
                    .on_hover_text("The file its own slicer saves: .ctb, .goo, .pwmx…");
                if let Some(i) = picked {
                    p.reads_like(form.kinds[i].example);
                }
                ui.end_row();

                ui.label("Screen");
                ui.horizontal(|ui| {
                    ui.add(decimal_drag(&mut p.res_x).range(16..=65_536).speed(8.0));
                    let by = ui.label("×").id;
                    ui.add(decimal_drag(&mut p.res_y).range(16..=65_536).speed(8.0)).labelled_by(by);
                    ui.label("pixels");
                });
                ui.end_row();

                ui.label("Lit area");
                ui.horizontal(|ui| {
                    ui.add(
                        decimal_drag(&mut p.size_x)
                            .range(5.0..=2000.0)
                            .speed(0.1)
                            .max_decimals(3)
                            .suffix(" mm"),
                    );
                    let by = ui.label("×").id;
                    ui.add(
                        decimal_drag(&mut p.size_y)
                            .range(5.0..=2000.0)
                            .speed(0.1)
                            .max_decimals(3)
                            .suffix(" mm"),
                    ).labelled_by(by);
                })
                .response
                .on_hover_text("Lit part of the screen, from the maker's specs");
                ui.end_row();

                ui.label("");
                let (px, py) = p.pixel_um();
                if (px - py).abs() < 0.05 {
                    ui.weak(format!("{px:.1} µm pixels"));
                } else {
                    ui.weak(format!("{px:.1} × {py:.1} µm pixels"));
                }
                ui.end_row();

                let by = ui.label("Build height").id;
                ui.add(
                    decimal_drag(&mut p.size_z)
                        .range(5.0..=2000.0)
                        .speed(0.5)
                        .suffix(" mm"),
                ).labelled_by(by);
                ui.end_row();

                ui.label("Image");
                ui.horizontal(|ui| {
                    ui.checkbox(&mut p.mirror_x, "Mirror X");
                    ui.checkbox(&mut p.mirror_y, "Mirror Y");
                    ui.checkbox(&mut p.rotate_180, "Rotate 180°");
                })
                .response
                .on_hover_text("Set by the file format · change only if test prints come out mirrored or turned");
                ui.end_row();

                ui.label("Lift");
                ui.horizontal(|ui| {
                    ui.add(decimal_drag(&mut p.lift_mm).range(0.5..=50.0).speed(0.1).suffix(" mm"));
                    let by = ui.label("at").id;
                    ui.add(
                        decimal_drag(&mut p.lift_speed)
                            .range(0.05..=50.0)
                            .speed(0.05)
                            .suffix(" mm/s"),
                    ).labelled_by(by);
                });
                ui.end_row();

                ui.label("Back down");
                ui.horizontal(|ui| {
                    ui.add(
                        decimal_drag(&mut p.retract_speed)
                            .range(0.05..=50.0)
                            .speed(0.05)
                            .suffix(" mm/s"),
                    );
                    let by = ui.label("· light off").id;
                    ui.add(
                        decimal_drag(&mut p.light_off_s)
                            .range(0.0..=60.0)
                            .speed(0.05)
                            .suffix(" s"),
                    ).labelled_by(by);
                });
                ui.end_row();
            });
        let others: Vec<OwnPrinter> = self
            .yours
            .printers
            .iter()
            .filter(|o| Some(&o.id) != form.editing.as_ref())
            .cloned()
            .collect();
        let problem = form.printer.problem(&others);
        ui.add_space(4.0);
        if let Some(problem) = &problem {
            ui.colored_label(egui::Color32::from_rgb(214, 154, 62), problem.as_str());
        } else {
            ui.weak("No published times for custom printers · use the resin's sheet or a RERF");
        }
        ui.horizontal(|ui| {
            if ui
                .add_enabled(problem.is_none(), egui::Button::new("Save"))
                .clicked()
            {
                done = Some(true);
            }
            if ui.button("Cancel").clicked() {
                done = Some(false);
            }
        });
        done
    }

    fn save_own_printer(&mut self, form: PrinterForm) {
        let mut printer = form.printer;
        printer.name = printer.name.trim().to_string();
        printer.vendor = printer.vendor.trim().to_string();
        match &form.editing {
            Some(id) => {
                printer.id = id.clone();
                if let Some(slot) = self.yours.printers.iter_mut().find(|p| p.id == *id) {
                    *slot = printer.clone();
                }
            }
            None => {
                let mine = &self.yours.printers;
                printer.id = own::id_for(&printer.name, |id| {
                    catalog::find(id).is_some() || mine.iter().any(|p| p.id == id)
                });
                self.yours.printers.push(printer.clone());
            }
        }
        self.yours.note = own::save_printers(&self.yours.printers).err();
        // Pick it up afresh, even when it is the printer in use.
        self.machine.id = "";
        self.select_printer(&printer.id);
        self.status = format!(
            "Saved {} · {}×{} pixels · {:.0} mm high",
            printer.name, printer.res_x, printer.res_y, printer.size_z
        );
    }

    /// Settings you saved under a name: pick one, or save the ones in use.
    pub(super) fn saved_settings_ui(&mut self, ui: &mut egui::Ui) {
        self.yours.load();
        let machine_id = self.machine.id;
        let mut apply = None;
        let mut delete = None;
        let suits: Vec<usize> = (0..self.yours.settings.len())
            .filter(|&i| self.yours.settings[i].suits(machine_id))
            .collect();
        if !suits.is_empty() {
            ui.strong("Saved settings");
            for i in suits {
                let saved = &self.yours.settings[i];
                ui.horizontal(|ui| {
                    let same = saved.settings.exposure_s == self.settings.exposure_s
                        && saved.settings.layer_mm == self.settings.layer_mm
                        && saved.settings.bottom_exposure_s == self.settings.bottom_exposure_s
                        && saved.settings.resin == self.settings.resin;
                    let label = format!(
                        "{} · {:.3} mm · {:.2} s",
                        saved.name, saved.settings.layer_mm, saved.settings.exposure_s
                    );
                    if ui
                        .selectable_label(same, label)
                        .on_hover_text(if saved.machine_id.is_empty() {
                            "Any printer".to_string()
                        } else {
                            "This printer only".to_string()
                        })
                        .clicked()
                    {
                        apply = Some(i);
                    }
                    if ui
                        .little_button(icon::TRASH)
                        .named("Delete")
                        .on_hover_text("Delete")
                        .clicked()
                    {
                        delete = Some(i);
                    }
                });
            }
        }
        match &mut self.yours.naming {
            None => {
                if ui
                    .button(format!("{}  Save settings…", icon::PLUS))
                    .on_hover_text("Times, lift and the rest under a name")
                    .clicked()
                {
                    let name = format!("{} (mine)", self.settings.resin);
                    self.yours.naming = Some((name, true));
                }
            }
            Some((name, this_printer)) => {
                let mut finish = None;
                ui.horizontal_wrapped(|ui| {
                    let edit = ui
                        .add(egui::TextEdit::singleline(name).desired_width(180.0))
                        .named("Name");
                    let entered =
                        edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    let ok = !name.trim().is_empty();
                    if (ui.add_enabled(ok, egui::Button::new("Save")).clicked() || entered) && ok {
                        finish = Some(true);
                    }
                    if ui.button("Cancel").clicked() {
                        finish = Some(false);
                    }
                });
                ui.checkbox(this_printer, format!("Only for the {}", self.machine.name));
                match finish {
                    Some(true) => {
                        let (name, this_printer) = self.yours.naming.take().unwrap_or_default();
                        let name = name.trim().to_string();
                        let machine_id = if this_printer {
                            machine_id.to_string()
                        } else {
                            String::new()
                        };
                        let saved = SavedSettings {
                            name: name.clone(),
                            machine_id: machine_id.clone(),
                            settings: self.settings.clone(),
                        };
                        // The same name on the same printer replaces the old one.
                        match self.yours.settings.iter_mut().find(|s| {
                            s.name.eq_ignore_ascii_case(&name) && s.machine_id == machine_id
                        }) {
                            Some(slot) => *slot = saved,
                            None => self.yours.settings.push(saved),
                        }
                        self.yours.note = own::save_settings(&self.yours.settings).err();
                        self.status = format!("Saved as {name}");
                    }
                    Some(false) => self.yours.naming = None,
                    None => {}
                }
            }
        }
        if let Some(i) = apply {
            let saved = self.yours.settings[i].clone();
            self.settings = saved.settings;
            self.profile_note = format!("Saved settings: {}", saved.name);
            self.status = format!(
                "{} · {:.2} s · {:.0} s bottom · {:.3} mm layers",
                saved.name,
                self.settings.exposure_s,
                self.settings.bottom_exposure_s,
                self.settings.layer_mm
            );
            self.invalidate_slice();
        }
        if let Some(i) = delete {
            let gone = self.yours.settings.remove(i);
            self.yours.note = own::save_settings(&self.yours.settings).err();
            self.status = format!("Deleted {}", gone.name);
        }
    }
}
