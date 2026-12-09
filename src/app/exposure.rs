//! The Exposure test window: cards of pins, fins, slits and holes put on
//! the plate in one go, each cured for its own time where the printer's
//! file can do it, or numbered for an Anycubic printer's own RERF.

use super::*;
use crate::exposure_test::{self, Plan};
use egui_phosphor::regular as icon;

/// The Exposure test window's choices.
pub(super) struct ExposureTest {
    pub(super) open: bool,
    plan: Plan,
    from: f32,
    to: f32,
    count: usize,
    /// Take the plate's other models off first.
    clear: bool,
    /// Why the test could not go on the plate, until a choice changes.
    trouble: Option<String>,
}

impl Default for ExposureTest {
    fn default() -> Self {
        ExposureTest {
            open: false,
            plan: Plan::Steps,
            from: 1.5,
            to: 3.5,
            count: 8,
            clear: true,
            trouble: None,
        }
    }
}

impl AmberApp {
    /// Opens the Exposure test window with times round the plate's and the
    /// way this printer prints a test.
    pub(super) fn open_exposure_test(&mut self) {
        let (from, to) = exposure_test::range_round(self.settings.exposure_s);
        let plan = self.fitting_plan();
        let test = &mut self.exposure_test;
        test.open = true;
        test.from = from;
        test.to = to;
        test.plan = plan;
        test.trouble = None;
    }

    /// In steps when a file the printer reads can cure a layer in steps;
    /// else the printer's own RERF on an Anycubic; else a card at a time.
    fn fitting_plan(&self) -> Plan {
        exposure_test::plan_for(self.machine, self.chosen_format())
    }

    fn anycubic(&self) -> bool {
        exposure_test::runs_rerf(self.machine)
    }

    /// The Exposure test window.
    pub(super) fn show_exposure_test(&mut self, ctx: &egui::Context) {
        if !self.exposure_test.open {
            return;
        }
        let mut open = true;
        egui::Window::new(format!("{}  Exposure test", icon::SUN))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(440.0)
            .default_pos(egui::pos2(360.0, 80.0))
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, true])
                    .show(ui, |ui| self.exposure_test_ui(ui));
            });
        self.exposure_test.open &= open;
    }

    fn exposure_test_ui(&mut self, ui: &mut egui::Ui) {
        ui.label(
            "Each card has pins, fins, slits and holes. With too little light the thinnest pins and fins are missing or bent; with too much the narrowest slits and smallest holes close up. The card that keeps the most of both has the time to use.",
        );
        ui.add_space(6.0);
        let plate = self.plate();
        let plate_s = self.settings.exposure_s;
        let format = self.chosen_format();
        let can_step = self.machine.stacks_exposures(format)
            || !formats::stacking_formats(self.machine).is_empty();
        let anycubic = self.anycubic();
        let base = exposure_test::base_mm(&self.settings);
        let shared = self.settings.bottom_layers + self.settings.transition_layers;
        let room = exposure_test::room_for([plate.x, plate.y]);
        let ext = self.machine.format_extension(format);
        let step_trouble = (!self.machine.stacks_exposures(format))
            .then(|| formats::no_steps(self.machine, format));
        let printer = self.machine.name;
        let test = &mut self.exposure_test;
        let before = (test.plan, test.from, test.to, test.count);

        ui.horizontal_wrapped(|ui| {
            ui.add_enabled_ui(can_step, |ui| {
                ui.radio_value(&mut test.plan, Plan::Steps, "A card per time")
                    .on_hover_text("Every card in one print, each cured for its own time.")
                    .on_disabled_hover_text(format!(
                        "{printer} reads no file that cures a layer in steps, so each card needs a print of its own."
                    ));
            });
            if anycubic {
                ui.radio_value(&mut test.plan, Plan::Rerf, "RERF")
                    .on_hover_text("Anycubic's own test: eight cards, and the printer steps the time from zone to zone.");
            }
            ui.radio_value(&mut test.plan, Plan::One, "One card")
                .on_hover_text("A card cured for the plate's time: print it, change the time, and print another.");
        });
        ui.add_space(4.0);

        match test.plan {
            Plan::Steps => {
                egui::Grid::new("exposure-test-times")
                    .num_columns(2)
                    .spacing([8.0, 4.0])
                    .show(ui, |ui| {
                        ui.label("From");
                        ui.add(
                            egui::DragValue::new(&mut test.from)
                                .speed(0.05)
                                .range(crate::slice::stack::OWN_EXPOSURE_S)
                                .max_decimals(2)
                                .suffix(" s"),
                        );
                        ui.end_row();
                        ui.label("To");
                        ui.add(
                            egui::DragValue::new(&mut test.to)
                                .speed(0.05)
                                .range(crate::slice::stack::OWN_EXPOSURE_S)
                                .max_decimals(2)
                                .suffix(" s"),
                        );
                        ui.end_row();
                        ui.label("Cards");
                        ui.add(
                            egui::DragValue::new(&mut test.count)
                                .speed(0.1)
                                .range(2..=exposure_test::MOST.min(room.max(2))),
                        )
                        .on_hover_text(format!("{room} cards fit this plate."));
                        ui.end_row();
                    });
                if ui
                    .small_button(format!("Round the plate's {plate_s:.2} s"))
                    .on_hover_text("From half the plate's time to half again.")
                    .clicked()
                {
                    (test.from, test.to) = exposure_test::range_round(plate_s);
                }
                let times = exposure_test::times(test.from, test.to, test.count);
                let shown: Vec<String> = times
                    .iter()
                    .map(|&t| exposure_test::label(t, &times))
                    .collect();
                ui.label(format!("Times: {}", shown.join("  ·  ")));
                ui.label(format!(
                    "Each card's base is {base:.2} mm thick, past the {shared} bottom and transition layers every card shares, so the pins and fins print on normal layers at the card's time."
                ));
                if let Some(why) = &step_trouble {
                    ui.colored_label(ui.visuals().warn_fg_color, why);
                }
            }
            Plan::Rerf => {
                ui.label(format!(
                    "Eight cards, numbered by zone. Save the file as R_E_R_F.{ext} and the printer cures each zone a little longer than the last, from the plate's {plate_s:.2} s in zone 1, the front-left box, often in 0.25 s steps. Its screen or manual gives each zone's time: the best card's zone has the time to use."
                ));
                if exposure_test::rerf_layout([plate.x, plate.y]).is_none() {
                    ui.colored_label(
                        ui.visuals().warn_fg_color,
                        "This plate's zones are too small for a card.",
                    );
                }
            }
            Plan::One => {
                ui.label(format!(
                    "One card, cured for the plate's {plate_s:.2} s. Print it, change Exposure, and print another, until a card keeps the thin pins and the narrow slits."
                ));
            }
        }
        ui.add_space(6.0);
        ui.checkbox(&mut test.clear, "Take the other models off the plate")
            .on_hover_text("Undo puts them back.");
        if before != (test.plan, test.from, test.to, test.count) {
            test.trouble = None;
        }
        if let Some(why) = &test.trouble {
            ui.colored_label(ui.visuals().error_fg_color, why);
        }
        if ui.button("Put the test on the plate").clicked() {
            self.place_exposure_test();
        }
    }

    fn place_exposure_test(&mut self) {
        let plate = self.plate();
        let test = &self.exposure_test;
        let (plan, clear) = (test.plan, test.clear);
        let times = exposure_test::times(test.from, test.to, test.count);
        let models = match exposure_test::models(plan, &times, &self.settings, [plate.x, plate.y]) {
            Ok(models) => models,
            Err(why) => {
                self.exposure_test.trouble = Some(why);
                return;
            }
        };
        let count = models.len();
        let ids = self.doc.add_models(models, clear);
        if clear {
            self.hidden_models.clear();
        }
        self.picked.clear();
        self.invalidate_slice();
        self.view = View::Prepare;
        self.tool = Tool::Select;
        let ext = self.machine.format_extension(self.chosen_format());
        self.export_name = match plan {
            Plan::Rerf => format!("R_E_R_F.{ext}"),
            _ => format!("exposure test.{ext}"),
        };
        self.status = match plan {
            Plan::Steps => format!(
                "Put {count} cards on the plate, from {} to {}. Slice and print them together.",
                exposure_test::label(times[0], &times),
                exposure_test::label(times[times.len() - 1], &times),
            ),
            Plan::Rerf => format!(
                "Put {count} cards on the RERF zones. The file is named R_E_R_F.{ext} so the printer steps the time."
            ),
            Plan::One => "Put a card on the plate at the plate's time.".to_string(),
        };
        if !ids.is_empty() {
            self.exposure_test.open = false;
        }
    }
}
