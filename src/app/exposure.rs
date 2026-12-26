//! The Exposure test window: zero-suction-cup precision calibration cards
//! (kissing diamonds, open slits, open U-notches, matching pins, and micro-fins)
//! put on the plate in one go, each cured for its own time where the printer's
//! file can do it, or numbered for an Anycubic printer's own RERF.

use super::touch::Fingers as _;
use super::*;
use crate::exposure_test::{self, Plan};
use egui_phosphor::regular as icon;

/// The Exposure test window's choices.
pub(super) struct ExposureTest {
    pub(super) open: bool,
    plan: Plan,
    pub(super) start: f32,
    pub(super) step: f32,
    pub(super) customized: bool,
    count: usize,
    /// Copy the selected model onto the 4 × 2 RERF grid with stepped times
    /// instead of generating Amber's built-in test cards.
    use_selected: bool,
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
            start: 1.75,
            step: 0.25,
            customized: false,
            count: 8,
            use_selected: false,
            clear: true,
            trouble: None,
        }
    }
}

impl AmberApp {
    /// Opens the Exposure test window with times round the plate's and the
    /// way this printer prints a test.
    pub(super) fn open_exposure_test(&mut self) {
        let (start, step) = exposure_test::default_start_step(self.settings.exposure_s);
        let plan = self.fitting_plan();
        let test = &mut self.exposure_test;
        test.open = true;
        if !test.customized {
            test.start = start;
            test.step = step;
        }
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
        super::touch::window(
            ctx,
            egui::Window::new(format!("{}  Exposure test", icon::SUN))
                .open(&mut open)
                .collapsible(false)
                .resizable(true)
                .default_width(440.0)
                .default_pos(egui::pos2(360.0, 80.0)),
            false,
        )
        .show(ctx, |ui| {
            egui::ScrollArea::vertical()
                .auto_shrink([false, true])
                .show(ui, |ui| self.exposure_test_ui(ui));
        });
        self.exposure_test.open &= open;
    }

    fn exposure_test_ui(&mut self, ui: &mut egui::Ui) {
        ui.label(
            "Zero-suction calibration matrix (beveled base for easy lift):\n• Kissing diamonds (0.02 / 0.08 / 0.16 mm): ideal when pair 1 barely kisses and pairs 2–3 stay crisp\n• Pins vs open U-notches (0.25–1.00 mm): ideal when surviving pins match open notches\n• Thin fins & open slits (0.15–0.65 mm): underexposed loses fins; overexposed closes slits",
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
        let selected_name = match self.doc.selection {
            Selection::Object(id) => self.doc.object(id).map(|o| o.name.clone()),
            _ => None,
        };
        let test = &mut self.exposure_test;
        if selected_name.is_none() {
            test.use_selected = false;
        }
        let before = (
            test.plan,
            test.start,
            test.step,
            test.count,
            test.use_selected,
        );

        ui.horizontal_wrapped(|ui| {
            ui.add_enabled_ui(can_step, |ui| {
                ui.radio_value(&mut test.plan, Plan::Steps, "Card per time")
                    .on_hover_text("All cards in one print, each at its own time")
                    .on_disabled_hover_text(format!(
                        "{printer} reads no file with per-model times · one card per print"
                    ));
            });
            if anycubic {
                ui.radio_value(&mut test.plan, Plan::Rerf, "RERF")
                    .on_hover_text(
                        "Anycubic's test: eight cards, the printer steps the time zone by zone",
                    );
            }
            ui.radio_value(&mut test.plan, Plan::One, "One card")
                .on_hover_text("One card at the plate's time · print, change the time, repeat");
        });
        ui.add_space(4.0);

        match test.plan {
            Plan::Steps => {
                egui::Grid::new("exposure-test-times")
                    .num_columns(2)
                    .spacing([8.0, 4.0])
                    .show(ui, |ui| {
                        let by = ui.label("Start exposure").id;
                        if ui
                            .add(
                                decimal_drag(&mut test.start)
                                    .speed(0.05)
                                    .range(crate::slice::stack::OWN_EXPOSURE_S)
                                    .max_decimals(2)
                                    .suffix(" s"),
                            )
                            .labelled_by(by)
                            .changed()
                        {
                            test.customized = true;
                        }
                        ui.end_row();
                        let by = ui.label("Step increment").id;
                        if ui
                            .add(
                                decimal_drag(&mut test.step)
                                    .speed(0.05)
                                    .range(0.05..=5.0)
                                    .max_decimals(2)
                                    .suffix(" s"),
                            )
                            .labelled_by(by)
                            .changed()
                        {
                            test.customized = true;
                        }
                        ui.end_row();
                        let max_count = if test.use_selected {
                            8
                        } else {
                            exposure_test::MOST.min(room.max(2))
                        };
                        test.count = test.count.clamp(2, max_count);
                        ui.label(if test.use_selected { "Zones" } else { "Cards" });
                        ui.add(
                            decimal_drag(&mut test.count)
                                .speed(0.1)
                                .range(2..=max_count),
                        )
                        .on_hover_text(if test.use_selected {
                            String::from("Up to 8 zones on the 4 × 2 RERF grid")
                        } else {
                            format!("{room} fit this plate")
                        });
                        ui.end_row();
                    });
                if let Some(name) = &selected_name {
                    ui.checkbox(
                        &mut test.use_selected,
                        format!("Use selected model ({name}) on 4 × 2 RERF grid"),
                    )
                    .on_hover_text(
                        "Copies the selected model into stepped RERF zones instead of Amber's built-in test cards",
                    );
                }
                if ui
                    .little_button(format!("Center around {plate_s:.2} s"))
                    .on_hover_text(
                        "Sets Start exposure and 0.25 s step centered around the plate's time",
                    )
                    .clicked()
                {
                    (test.start, test.step) = exposure_test::default_start_step(plate_s);
                    test.customized = false;
                }
                let times = exposure_test::stepped_times(test.start, test.step, test.count);
                let shown: Vec<String> = times
                    .iter()
                    .map(|&t| exposure_test::label(t, &times))
                    .collect();
                ui.label(format!("Times: {}", shown.join("  ·  ")));
                ui.label(format!(
                    "Card base {base:.2} mm · clears the {shared} shared bottom and transition layers"
                ));
                if let Some(why) = &step_trouble {
                    ui.colored_label(ui.visuals().warn_fg_color, why);
                }
            }
            Plan::Rerf => {
                ui.label(format!(
                    "Eight cards numbered by zone · saves as R_E_R_F.{ext}\nZone 1 (front left) at {plate_s:.2} s, each next zone a step longer, often 0.25 s\nThe printer's screen or manual lists each zone's time"
                ));
                if exposure_test::rerf_layout([plate.x, plate.y]).is_none() {
                    ui.colored_label(
                        ui.visuals().warn_fg_color,
                        "RERF zones too small for a card on this plate",
                    );
                }
            }
            Plan::One => {
                ui.label(format!(
                    "One card at {plate_s:.2} s · change Exposure and repeat until diamond pair 1 kisses cleanly and pins match open notches"
                ));
            }
        }
        ui.add_space(6.0);
        if !(test.plan == Plan::Steps && test.use_selected) {
            ui.checkbox(&mut test.clear, "Clear the plate")
                .on_hover_text("Removes the other models");
        }
        if before
            != (
                test.plan,
                test.start,
                test.step,
                test.count,
                test.use_selected,
            )
        {
            test.trouble = None;
        }
        if let Some(why) = &test.trouble {
            ui.colored_label(ui.visuals().error_fg_color, why);
        }
        if ui.button("Place test").clicked() {
            self.place_exposure_test();
        }
    }

    fn place_exposure_test(&mut self) {
        let plate = self.plate();
        let (plan, clear, use_selected, start, step, count) = {
            let test = &self.exposure_test;
            (
                test.plan,
                test.clear,
                test.use_selected,
                test.start,
                test.step,
                test.count,
            )
        };
        if plan == Plan::Steps && use_selected {
            let Selection::Object(id) = self.doc.selection else {
                self.exposure_test.trouble = Some("Select a model on the plate first".into());
                return;
            };
            let times = exposure_test::stepped_times(start, step, count.clamp(2, 8));
            match self
                .doc
                .spread_on_rerf_with_times(id, plate.x, plate.y, plate.z, &times)
            {
                Ok(spread) => {
                    self.picked.clear();
                    self.picked.insert(id);
                    self.invalidate_slice();
                    self.view = View::Prepare;
                    self.tool = Tool::Select;
                    let ext = self.machine.format_extension(self.chosen_format());
                    self.export_name = format!("exposure test.{ext}");
                    self.status = format!(
                        "Placed {} copies on the 4 × 2 RERF grid · {} to {}",
                        spread.count,
                        exposure_test::label(times[0], &times),
                        exposure_test::label(times[times.len() - 1], &times),
                    );
                    self.exposure_test.open = false;
                }
                Err(why) => {
                    self.exposure_test.trouble = Some(why.into());
                }
            }
            return;
        }
        let times = exposure_test::stepped_times(start, step, count);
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
                "Placed {count} cards · {} to {}",
                exposure_test::label(times[0], &times),
                exposure_test::label(times[times.len() - 1], &times),
            ),
            Plan::Rerf => {
                format!("Placed {count} cards on the RERF zones · saves as R_E_R_F.{ext}")
            }
            Plan::One => format!("Placed one card at {:.2} s", self.settings.exposure_s),
        };
        if !ids.is_empty() {
            self.exposure_test.open = false;
        }
    }
}
