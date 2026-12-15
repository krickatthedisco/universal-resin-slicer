//! The Design tab's model tools: Cut, Combine, Drill and Mesh, and Lay
//! flat in Prepare. The geometry is worked out in the background by the
//! solid kernel; the panels wait for it, and the answer lands on the plate
//! as one undo step.

use super::*;
use crate::csg::{self, CancelToken, ConnectorKind, ConnectorShape, Connectors, Frame, Hole};
use crate::cutting::{self, Axis, FitCut, GridCut, RadialCut};
use crate::scene::CutKeep;
use glam::{Quat, Vec2};

/// What a finished job does to the app, on the main thread.
pub(super) type Finish = Box<dyn FnOnce(&mut AmberApp) + Send>;

/// A change to the models being worked out off the main thread.
pub(super) struct ShapeJob {
    what: String,
    started: std::time::Instant,
    /// The plate as it was when the work started. If it changes before
    /// the answer comes, the answer no longer fits and is dropped.
    changed: u64,
    cancel: CancelToken,
    done: Arc<Mutex<Option<Result<Finish, String>>>>,
}

/// How the Cut tool cuts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum CutMethod {
    /// In two, on one plane at any angle.
    #[default]
    Plane,
    /// On a grid of planes square to the axes.
    Grid,
    /// Into wedges round an axis.
    Wedges,
    /// Into pieces that each fit the printer.
    Fit,
}

impl CutMethod {
    const ALL: [(CutMethod, &'static str, &'static str); 4] = [
        (CutMethod::Plane, "In two", "One plane at any angle"),
        (
            CutMethod::Grid,
            "Grid",
            "Planes square to X, Y and Z, into even sections",
        ),
        (
            CutMethod::Wedges,
            "Wedges",
            "Planes through an axis, like slices of a cake",
        ),
        (
            CutMethod::Fit,
            "To fit the printer",
            "As few cuts as it takes for every piece to fit the build volume",
        ),
    ];
}

/// Settings of the Cut, Drill and Mesh tools, and the job they run.
pub(super) struct Cad {
    pub method: CutMethod,
    pub grid: GridCut,
    pub radial: RadialCut,
    /// Room kept clear round a piece in the printer, cutting to fit.
    pub fit_margin_mm: f32,
    /// Sink each piece's number into one of its cut faces.
    pub numbers: bool,
    /// How to put the last model cut apart back together.
    pub sequence: Vec<String>,
    pub job: Option<ShapeJob>,
    /// Tilt of the cut about the plate's X and Y axes, in degrees.
    pub tilt: [f32; 2],
    /// Where the cut is through the model, along its normal: 0 at the
    /// bottom, 1 at the top.
    pub through: f32,
    pub keep: CutKeep,
    pub lay_flat: bool,
    pub connectors: Connectors,
    pub hole: Hole,
    /// Drill straight down or up instead of square to the surface.
    pub plumb: bool,
    pub simplify_mm: f32,
    pub smooth_steps: u32,
    pub sharp_deg: f32,
    /// The cut overlay was drawn for this model and these settings.
    pub drawn: u64,
    /// The cut plane and its connectors, drawn see-through over the model.
    pub ghost: Vec<f32>,
    /// The model Combine keeps: the one clicked first, unless picked here.
    pub base: Option<u64>,
}

impl Default for Cad {
    fn default() -> Self {
        Cad {
            method: CutMethod::Plane,
            grid: GridCut::default(),
            radial: RadialCut::default(),
            fit_margin_mm: 2.0,
            numbers: true,
            sequence: Vec::new(),
            job: None,
            tilt: [0.0, 0.0],
            through: 0.5,
            keep: CutKeep::Both,
            lay_flat: false,
            connectors: Connectors::default(),
            hole: Hole::default(),
            plumb: false,
            simplify_mm: 0.05,
            smooth_steps: 3,
            sharp_deg: 60.0,
            drawn: 0,
            ghost: Vec::new(),
            base: None,
        }
    }
}

/// Holes people drill most: magnets for bases, screws and nut traps. The
/// sizes carry a little room so parts fit without sanding.
const HOLE_PRESETS: [(&str, ConnectorShape, f32, f32, bool); 10] = [
    ("Magnet 3 × 2 mm", ConnectorShape::Round, 3.2, 2.2, false),
    ("Magnet 5 × 2 mm", ConnectorShape::Round, 5.2, 2.2, false),
    ("Magnet 6 × 3 mm", ConnectorShape::Round, 6.2, 3.2, false),
    ("Magnet 8 × 3 mm", ConnectorShape::Round, 8.2, 3.2, false),
    ("Magnet 10 × 3 mm", ConnectorShape::Round, 10.2, 3.2, false),
    ("M2 screw, clear", ConnectorShape::Round, 2.4, 10.0, true),
    ("M3 screw, clear", ConnectorShape::Round, 3.4, 10.0, true),
    ("M4 screw, clear", ConnectorShape::Round, 4.5, 10.0, true),
    ("M3 nut trap", ConnectorShape::Hex, 5.7, 2.6, false),
    ("M4 nut trap", ConnectorShape::Hex, 7.2, 3.4, false),
];

impl AmberApp {
    // -----------------------------------------------------------------------
    // Jobs

    /// Works something out in the background. `work` gets a token that
    /// stops the kernel early, and returns what to do with the answer.
    pub(super) fn start_shape_job(
        &mut self,
        what: &str,
        work: impl FnOnce(&CancelToken) -> Result<Finish, String> + Send + 'static,
    ) {
        if self.cad.job.is_some() {
            self.status = "Busy with the last change · wait or press Stop".into();
            return;
        }
        let cancel = CancelToken::new();
        let token = cancel.clone();
        let done = Arc::new(Mutex::new(None));
        let slot = Arc::clone(&done);
        std::thread::spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(&token)))
                .unwrap_or_else(|_| Err("Geometry failed · nothing changed".into()));
            if let Ok(mut slot) = slot.lock() {
                *slot = Some(result);
            }
        });
        self.cad.job = Some(ShapeJob {
            what: what.to_string(),
            started: std::time::Instant::now(),
            changed: self.doc.changed,
            cancel,
            done,
        });
        self.status = format!("{what}…");
    }

    pub(super) fn poll_shape_job(&mut self, ctx: &egui::Context) {
        let Some(job) = &self.cad.job else {
            return;
        };
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
        let finished = job.done.lock().ok().and_then(|mut slot| slot.take());
        let Some(result) = finished else {
            let seconds = job.started.elapsed().as_secs();
            self.status = if seconds >= 2 {
                format!("{}… {seconds} s", job.what)
            } else {
                format!("{}…", job.what)
            };
            return;
        };
        let changed = job.changed;
        let stopped = job.cancel.is_cancelled();
        self.cad.job = None;
        match result {
            _ if stopped => self.status = "Stopped · nothing changed".into(),
            Ok(finish) if changed == self.doc.changed => {
                finish(self);
                self.invalidate_slice();
                self.cad.drawn = 0;
            }
            Ok(_) => {
                self.status = "Plate changed meanwhile · not applied".into();
            }
            Err(err) => self.status = err,
        }
    }

    /// The running job, with a way to stop it. True while one runs.
    pub(super) fn shape_job_banner(&mut self, ui: &mut egui::Ui) -> bool {
        let Some(job) = &self.cad.job else {
            return false;
        };
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(format!("{}…", job.what));
            if ui.button("Stop").clicked() {
                job.cancel.cancel();
            }
        });
        ui.separator();
        true
    }

    pub(super) fn shaping(&self) -> bool {
        self.cad.job.is_some()
    }

    /// Adds what happened to tips to the status line.
    pub(super) fn note_lost_tips(&mut self, gone: usize) {
        if gone > 0 {
            self.status = format!(
                "{} · removed {} whose surface changed",
                self.status,
                super::plural(gone, "tip", "tips")
            );
        }
    }

    /// The model the Design tools work on: the selection, or the model
    /// under selected lettering.
    pub(super) fn design_target(&self) -> Option<u64> {
        self.doc.edit_target().map(|id| self.doc.owner(id))
    }

    // -----------------------------------------------------------------------
    // Cut

    /// The cut's normal from the two tilts.
    fn cut_normal(&self) -> Vec3 {
        let [x, y] = self.cad.tilt;
        (Quat::from_rotation_x(x.to_radians()) * Quat::from_rotation_y(y.to_radians())) * Vec3::Z
    }

    /// How far the model reaches along the cut's normal, lowest and highest.
    fn cut_span(&self, id: u64, normal: Vec3) -> Option<(f32, f32)> {
        let obj = self.doc.object(id)?;
        let matrix = Document::matrix(obj);
        let mut lo = f32::MAX;
        let mut hi = f32::MIN;
        for v in &obj.mesh.vertices {
            let d = matrix.transform_point3(Vec3::from_array(*v)).dot(normal);
            lo = lo.min(d);
            hi = hi.max(d);
        }
        (hi > lo).then_some((lo, hi))
    }

    /// The cut plane through model `id` as the panel has it.
    fn cut_frame(&self, id: u64) -> Option<(Frame, f32, f32)> {
        let normal = self.cut_normal();
        let (lo, hi) = self.cut_span(id, normal)?;
        let (min, max) = Document::display_bounds(self.doc.object(id)?)?;
        let center = (min + max) * 0.5;
        let at = lo + self.cad.through.clamp(0.0, 1.0) * (hi - lo);
        Some((
            Frame::new(center + normal * (at - center.dot(normal)), normal),
            lo,
            hi,
        ))
    }

    /// Names for the two sides of the cut as it stands.
    fn cut_sides(&self) -> (&'static str, &'static str) {
        let n = self.cut_normal();
        if n.z.abs() >= 0.5 {
            if n.z > 0.0 {
                ("upper", "lower")
            } else {
                ("lower", "upper")
            }
        } else {
            ("far", "near")
        }
    }

    pub(super) fn cut_ui(&mut self, ui: &mut egui::Ui) {
        use egui_phosphor::regular as icon;
        ui.heading(format!("{}  Cut", icon::KNIFE));
        let Some(id) = self.design_target() else {
            ui.weak("No model selected");
            return;
        };
        let method = self.cad.method;
        ui.horizontal_wrapped(|ui| {
            for (m, label, tip) in CutMethod::ALL {
                ui.selectable_value(&mut self.cad.method, m, label)
                    .on_hover_text(tip);
            }
        });
        if self.cad.method != method {
            self.view_rev = self.view_rev.wrapping_add(1);
        }
        if self.cad.method != CutMethod::Plane {
            self.split_ui(ui, id);
            return;
        }
        let before = (self.cad.tilt, self.cad.through, self.cad.connectors);
        let Some((frame, lo, hi)) = self.cut_frame(id) else {
            ui.weak("Nothing to cut");
            return;
        };
        let span = hi - lo;
        let at = self.cad.through * span;
        ui.weak("Drag the slider or click the model");
        ui.scope(|ui| {
            ui.spacing_mut().slider_width = (ui.available_width() - 120.0).clamp(100.0, 400.0);
            ui.add(
                decimal_slider(&mut self.cad.through, 0.0..=1.0)
                    .update_while_editing(false)
                    .show_value(false)
                    .text(format!("{at:.1} of {span:.1} mm")),
            )
            .on_hover_text("Plane position through the model");
        });
        ui.horizontal(|ui| {
            ui.label("Tilt");
            ui.add(
                decimal_drag(&mut self.cad.tilt[0])
                    .update_while_editing(false)
                    .range(-90.0..=90.0)
                    .speed(0.5)
                    .suffix("° X"),
            )
            .on_hover_text("Tilt about the X axis");
            ui.add(
                decimal_drag(&mut self.cad.tilt[1])
                    .update_while_editing(false)
                    .range(-90.0..=90.0)
                    .speed(0.5)
                    .suffix("° Y"),
            )
            .on_hover_text("Tilt about the Y axis");
        });
        ui.horizontal_wrapped(|ui| {
            if ui.button("Level").on_hover_text("Horizontal cut").clicked() {
                self.cad.tilt = [0.0, 0.0];
            }
            if ui.button("Upright, across X").clicked() {
                self.cad.tilt = [0.0, 90.0];
            }
            if ui.button("Upright, across Y").clicked() {
                self.cad.tilt = [90.0, 0.0];
            }
        });
        ui.separator();
        let (ahead, behind) = self.cut_sides();
        ui.horizontal_wrapped(|ui| {
            ui.label("Keep");
            ui.radio_value(&mut self.cad.keep, CutKeep::Both, "both pieces")
                .on_hover_text("New piece placed 5 mm beside the other");
            ui.radio_value(
                &mut self.cad.keep,
                CutKeep::Ahead,
                format!("the {ahead} piece"),
            );
            ui.radio_value(
                &mut self.cad.keep,
                CutKeep::Behind,
                format!("the {behind} piece"),
            );
        });
        ui.checkbox(&mut self.cad.lay_flat, "Lay pieces on their cut faces")
            .on_hover_text("Cut faces down, side by side · pieces with pegs stay as they are");
        ui.separator();
        self.connector_ui(ui);
        ui.separator();
        let label = format!("{}  Cut the model", icon::KNIFE);
        if ui
            .add(egui::Button::new(label).fill(egui::Color32::from_rgb(176, 92, 32)))
            .clicked()
        {
            self.run_cut(id, frame);
        }
        if (self.cad.tilt, self.cad.through, self.cad.connectors) != before {
            self.view_rev = self.view_rev.wrapping_add(1);
        }
    }

    fn connector_ui(&mut self, ui: &mut egui::Ui) {
        let c = &mut self.cad.connectors;
        ui.horizontal(|ui| {
            ui.label("Connectors");
            for kind in ConnectorKind::ALL {
                ui.radio_value(&mut c.kind, kind, kind.label());
            }
        });
        match c.kind {
            ConnectorKind::None => {
                ui.label(egui::RichText::new("Pegs or pins align the pieces for gluing").weak());
                return;
            }
            ConnectorKind::Plug => {
                ui.label(egui::RichText::new("Pegs on one piece, sockets in the other").weak());
            }
            ConnectorKind::Dowel => {
                ui.label(
                    egui::RichText::new("Sockets in both pieces · pins print as separate models")
                        .weak(),
                );
            }
        }
        ui.horizontal(|ui| {
            for shape in ConnectorShape::ALL {
                ui.radio_value(&mut c.shape, shape, shape.label());
            }
        });
        let mut count = c.count as u32;
        ui.add(
            decimal_slider(&mut count, 1..=6)
                .update_while_editing(false)
                .text("how many"),
        );
        c.count = count as usize;
        ui.add(
            decimal_slider(&mut c.size_mm, 1.0..=20.0)
                .update_while_editing(false)
                .text("across")
                .suffix(" mm")
                .max_decimals(1),
        );
        ui.add(
            decimal_slider(&mut c.depth_mm, 1.0..=30.0)
                .update_while_editing(false)
                .text("long")
                .suffix(" mm")
                .max_decimals(1),
        );
        ui.add(
            decimal_slider(&mut c.clearance_mm, 0.0..=0.6)
                .update_while_editing(false)
                .text("room to fit")
                .suffix(" mm")
                .max_decimals(2),
        )
        .on_hover_text("Clearance round each socket · 0.1 to 0.2 mm suits most resins");
    }

    /// The Cut tool's grid, wedge and fit-the-printer cuts.
    fn split_ui(&mut self, ui: &mut egui::Ui, id: u64) {
        use egui_phosphor::regular as icon;
        let before = (
            self.cad.grid,
            self.cad.radial,
            self.cad.connectors,
            self.cad.fit_margin_mm,
        );
        match self.cad.method {
            CutMethod::Grid => {
                let g = &mut self.cad.grid;
                for (axis, label) in [(0, "across X"), (1, "across Y"), (2, "up Z")] {
                    ui.add(
                        decimal_slider(&mut g.sections[axis], 1..=12)
                            .update_while_editing(false)
                            .text(format!("pieces {label}")),
                    );
                }
                ui.checkbox(&mut g.stagger, "Stagger like bricks").on_hover_text(
                    "Each layer up Z has its other cuts moved half a piece along, so no seam runs straight through · stronger glued",
                );
                let n: u32 = g.sections.iter().product();
                ui.weak(format!("{n} pieces, about"));
            }
            CutMethod::Wedges => {
                let r = &mut self.cad.radial;
                ui.add(
                    decimal_slider(&mut r.pieces, 2..=24)
                        .update_while_editing(false)
                        .text("wedges"),
                );
                ui.horizontal(|ui| {
                    ui.label("Round");
                    for axis in Axis::ALL {
                        ui.radio_value(&mut r.axis, axis, axis.label());
                    }
                });
                ui.add(
                    decimal_slider(&mut r.start_deg, -180.0..=180.0)
                        .update_while_editing(false)
                        .text("turned")
                        .suffix("°"),
                );
                ui.add(
                    decimal_slider(&mut r.centre[0], -0.5..=0.5)
                        .update_while_editing(false)
                        .text("axis across")
                        .max_decimals(2),
                )
                .on_hover_text("Moves the axis across the model, as a share of its size");
                ui.add(
                    decimal_slider(&mut r.centre[1], -0.5..=0.5)
                        .update_while_editing(false)
                        .text("axis along")
                        .max_decimals(2),
                );
                if r.pieces % 2 == 1 {
                    ui.weak("An odd number of wedges takes no connectors");
                }
            }
            CutMethod::Fit => {
                let m = &self.machine;
                ui.label(format!(
                    "Pieces up to {:.0} × {:.0} × {:.0} mm, the {}",
                    m.size_x, m.size_y, m.size_z, m.name
                ));
                ui.add(
                    decimal_slider(&mut self.cad.fit_margin_mm, 0.0..=15.0)
                        .update_while_editing(false)
                        .text("room round each")
                        .suffix(" mm")
                        .max_decimals(1),
                )
                .on_hover_text("Kept clear on every side, for supports and the plate's edge");
                ui.weak("Pieces may be turned to fit · ones that do not fit on this plate go on new plates");
            }
            CutMethod::Plane => {}
        }
        ui.checkbox(&mut self.cad.numbers, "Number the pieces")
            .on_hover_text(
                "Sinks each piece's number 0.6 mm into one of its cut faces, clear of connectors",
            );
        ui.separator();
        self.connector_ui(ui);
        ui.separator();
        let label = format!("{}  Cut into pieces", icon::KNIFE);
        if ui
            .add(egui::Button::new(label).fill(egui::Color32::from_rgb(176, 92, 32)))
            .clicked()
        {
            self.run_split(id);
        }
        if !self.cad.sequence.is_empty() {
            egui::CollapsingHeader::new(format!(
                "Putting it together · {} steps",
                self.cad.sequence.len()
            ))
            .default_open(self.cad.sequence.len() <= 12)
            .show(ui, |ui| {
                for (i, step) in self.cad.sequence.iter().enumerate() {
                    ui.label(format!("{}. {step}", i + 1));
                }
            });
        }
        let after = (
            self.cad.grid,
            self.cad.radial,
            self.cad.connectors,
            self.cad.fit_margin_mm,
        );
        if after != before {
            self.view_rev = self.view_rev.wrapping_add(1);
        }
    }

    fn run_split(&mut self, id: u64) {
        let world = match self.doc.solid_input(id) {
            Ok(mesh) => mesh,
            Err(err) => {
                self.status = err.into();
                return;
            }
        };
        let (method, grid, radial) = (self.cad.method, self.cad.grid, self.cad.radial);
        let connectors = self.cad.connectors;
        let fit = FitCut {
            volume: [
                self.machine.size_x,
                self.machine.size_y,
                self.machine.size_z,
            ],
            margin_mm: self.cad.fit_margin_mm,
        };
        let numbers = self.cad.numbers;
        self.start_shape_job("Cutting into pieces", move |cancel| {
            let split = match method {
                CutMethod::Grid => cutting::grid(&world, &grid, &connectors, Some(cancel)),
                CutMethod::Wedges => cutting::radial(&world, &radial, &connectors, Some(cancel)),
                CutMethod::Fit => cutting::fit(&world, &fit, &connectors, Some(cancel)),
                CutMethod::Plane => return Err("Pick a way to cut".into()),
            }
            .map_err(|err| err.to_string())?;
            Ok(Box::new(move |app: &mut AmberApp| app.land_split(id, split, numbers)) as Finish)
        });
    }

    /// Puts a model cut into pieces on the plate, numbered, with any that
    /// do not fit going onto new plates.
    fn land_split(&mut self, id: u64, split: cutting::Split, numbers: bool) {
        let count = split.parts.len();
        if count < 2 {
            self.status = "The cuts miss the model · nothing to cut".into();
            return;
        }
        let base = self
            .doc
            .object(id)
            .map(|o| o.name.clone())
            .unwrap_or_else(|| "Model".into());
        let parts: Vec<(String, crate::mesh::Mesh)> = split
            .parts
            .iter()
            .map(|p| (format!("{base} part {}", p.number), p.mesh.clone()))
            .collect();
        let (ids, pins) = self.doc.finish_split(id, parts, split.pins.clone());
        let mut numbered = 0;
        if numbers {
            for (&piece, part) in ids.iter().zip(&split.parts) {
                let Some((at, outward, height)) = part.face else {
                    continue;
                };
                let template = crate::label::Label {
                    text: part.number.to_string(),
                    style: crate::text::TextStyle {
                        height_mm: height,
                        ..crate::text::TextStyle::default()
                    },
                    depth_mm: 0.6,
                    follow_surface: false,
                    ..crate::label::Label::default()
                };
                let up = if outward.z.abs() > 0.9 {
                    Vec3::Y
                } else {
                    Vec3::Z
                };
                if self
                    .doc
                    .add_label(piece, at, outward, up, &template, true)
                    .is_ok()
                {
                    numbered += 1;
                }
            }
        }
        let mut all = ids.clone();
        all.extend(&pins);
        let new_plates = self.spread_over_plates(&all);
        self.cad.sequence = split.sequence;
        self.picked.clear();
        self.tool = Tool::Select;
        self.invalidate_slice();
        let mut status = format!("Cut into {count} pieces");
        if split.wanted > 0 {
            status.push_str(&format!(
                " · {} of {} connectors fit",
                split.made, split.wanted
            ));
        }
        if numbered > 0 {
            status.push_str(&format!(" · {numbered} numbered"));
        }
        if new_plates > 0 {
            status.push_str(&format!(
                " · {} on new plates",
                plural(new_plates, "plate", "plates")
            ));
        }
        self.status = status;
    }

    /// Lays models out on the plate in view, and moves those with no room
    /// left onto new plates, as many as it takes. Returns how many plates
    /// were added.
    pub(super) fn spread_over_plates(&mut self, ids: &[u64]) -> usize {
        let (x, y) = (self.machine.size_x, self.machine.size_y);
        let (_, aside) = self.doc.arrange(ids, x, y);
        if aside == 0 {
            return 0;
        }
        let off_plate = |doc: &Document, ids: &[u64]| -> Vec<u64> {
            ids.iter()
                .copied()
                .filter(|&id| {
                    doc.object(id)
                        .and_then(Document::world_bounds)
                        .is_some_and(|(lo, hi)| {
                            lo.x < -0.5 || lo.y < -0.5 || hi.x > x + 0.5 || hi.y > y + 0.5
                        })
                })
                .collect()
        };
        let mut pending = off_plate(&self.doc, ids);
        let mut added = 0;
        let mut source: Option<usize> = None;
        while !pending.is_empty() && added < 64 {
            self.move_link = self.move_link.wrapping_add(1);
            let link = self.move_link;
            let carried = match source {
                None => self.doc.lift(&pending, Some(link)),
                Some(i) => match self.plates[i].doc.as_mut() {
                    Some(doc) => doc.lift(&pending, Some(link)),
                    None => break,
                },
            };
            if carried.is_empty() {
                break;
            }
            let target = self.add_plate();
            added += 1;
            let settings = &self.doc;
            let Some(doc) = self.plates[target].doc.as_mut() else {
                break;
            };
            doc.copy_settings(settings);
            let put = doc.put(&carried, x, y, Some(link));
            doc.arrange(&put, x, y);
            pending = off_plate(doc, &put);
            source = Some(target);
        }
        added
    }

    fn run_cut(&mut self, id: u64, frame: Frame) {
        let world = match self.doc.solid_input(id) {
            Ok(mesh) => mesh,
            Err(err) => {
                self.status = err.into();
                return;
            }
        };
        let connectors = self.cad.connectors;
        let keep = self.cad.keep;
        let lay_flat = self.cad.lay_flat;
        self.start_shape_job("Cutting", move |cancel| {
            let pieces =
                csg::cut(&world, &frame, &connectors, Some(cancel)).map_err(|err| match err {
                    csg::CsgError::Empty => "The plane misses the model".to_string(),
                    other => other.to_string(),
                })?;
            Ok(Box::new(move |app: &mut AmberApp| {
                let (made, wanted) = (pieces.made, pieces.wanted);
                let plate = app.plate();
                let out = app
                    .doc
                    .finish_cut(id, &frame, pieces, keep, lay_flat, Some(plate));
                app.picked.clear();
                // Like closing the cut: the pieces show as they are.
                app.tool = Tool::Select;
                app.status = match (out.len(), wanted) {
                    (2, 0) => "Cut in two".into(),
                    (2, _) if made == wanted => format!("Cut in two with {made} connectors"),
                    (2, _) => format!(
                        "Cut in two · {made} of {wanted} connectors fit · smaller ones fit more"
                    ),
                    _ => "Cut · one piece kept".into(),
                };
            }) as Finish)
        });
    }

    /// The plane, the cut's outline and the connectors, drawn in the view.
    pub(super) fn paint_cut(&mut self, frame: &mut PlateFrame) {
        self.cad.ghost.clear();
        if self.view != View::Design || self.tool != Tool::Cut {
            return;
        }
        let Some(id) = self.design_target() else {
            return;
        };
        if self.cad.method != CutMethod::Plane {
            self.paint_split(frame, id);
            return;
        }
        let Some((plane, _, _)) = self.cut_frame(id) else {
            return;
        };
        let Some(obj) = self.doc.object(id) else {
            return;
        };
        let world = self.doc.printed_mesh(obj);
        let segments = csg::section(&world, &plane);
        let lift = |p: Vec2| plane.to_world(Vec3::new(p.x, p.y, 0.0));
        // The plane: a square a little larger than the model.
        let reach = Document::display_bounds(obj)
            .map(|(lo, hi)| (hi - lo).length() * 0.6)
            .unwrap_or(20.0)
            .max(5.0);
        let edge = [0.95, 0.55, 0.18];
        let corners = [
            Vec2::new(-reach, -reach),
            Vec2::new(reach, -reach),
            Vec2::new(reach, reach),
            Vec2::new(-reach, reach),
        ];
        for k in 0..4 {
            frame.add_line(lift(corners[k]), lift(corners[(k + 1) % 4]), edge);
        }
        let cut = [1.0, 0.86, 0.32];
        for [a, b] in &segments {
            frame.add_line(lift(*a), lift(*b), cut);
        }
        // The plane itself and the pegs or pins, see-through, so the part
        // inside the model shows too.
        let sheet = crate::mesh::Mesh {
            vertices: corners.iter().map(|c| lift(*c).to_array()).collect(),
            indices: vec![0, 1, 2, 0, 2, 3],
        };
        let mut ghost = viewport::colored_tris(&sheet, [0.95, 0.55, 0.18]);
        ghost.extend(viewport::colored_tris(
            &self.cad.connectors.preview(&segments, &plane),
            [0.35, 0.78, 1.0],
        ));
        self.cad.ghost = ghost;
    }

    /// Where a grid or wedge cut's planes cross the model.
    fn paint_split(&mut self, frame: &mut PlateFrame, id: u64) {
        let Some(obj) = self.doc.object(id) else {
            return;
        };
        let world = self.doc.printed_mesh(obj);
        let Some((lo, hi)) = world.bounds() else {
            return;
        };
        let (lo, hi) = (Vec3::from_array(lo), Vec3::from_array(hi));
        let planes: Vec<(Frame, Option<(f32, f32)>)> = match self.cad.method {
            CutMethod::Grid => cutting::grid_planes(lo, hi, &self.cad.grid),
            CutMethod::Wedges => cutting::radial_planes(lo, hi, &self.cad.radial)
                .into_iter()
                .map(|f| (f, None))
                .collect(),
            _ => Vec::new(),
        };
        let cut = [1.0, 0.86, 0.32];
        for (plane, range) in planes {
            let lift = |p: Vec2| plane.to_world(Vec3::new(p.x, p.y, 0.0));
            for [a, b] in csg::section(&world, &plane) {
                let (a, b) = (lift(a), lift(b));
                if let Some((z0, z1)) = range {
                    let mid = (a.z + b.z) * 0.5;
                    if mid < z0 || mid > z1 {
                        continue;
                    }
                }
                frame.add_line(a, b, cut);
            }
        }
    }

    /// A click with the Cut tool moves the cut to that spot.
    pub(super) fn cut_click(&mut self, origin: Vec3, dir: Vec3) {
        let Some((id, point, _)) = self.visible_hit(origin, dir) else {
            return;
        };
        let id = self.doc.owner(id);
        if self.design_target() != Some(id) {
            self.doc.selection = Selection::Object(id);
            self.picked.clear();
            self.picked.insert(id);
        }
        let normal = self.cut_normal();
        if let Some((lo, hi)) = self.cut_span(id, normal) {
            self.cad.through = ((point.dot(normal) - lo) / (hi - lo)).clamp(0.0, 1.0);
        }
        self.view_rev = self.view_rev.wrapping_add(1);
    }

    // -----------------------------------------------------------------------
    // Combine

    pub(super) fn combine_ui(&mut self, ui: &mut egui::Ui) {
        use egui_phosphor::regular as icon;
        ui.heading(format!("{}  Combine", icon::UNITE));
        let picked: Vec<u64> = self
            .picked_ids()
            .into_iter()
            .map(|id| self.doc.owner(id))
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        let selected = match self.doc.selection {
            Selection::Object(id) => Some(self.doc.owner(id)),
            _ => None,
        };
        // The model kept: the one clicked first, or the one picked below.
        let first = self.cad.base.filter(|id| picked.contains(id)).or(selected);
        let others: Vec<u64> = picked
            .iter()
            .copied()
            .filter(|&id| Some(id) != first)
            .collect();
        ui.strong("Two or more models");
        match (first, others.len()) {
            (Some(first), n) if n > 0 => {
                let name = self
                    .doc
                    .object(first)
                    .map_or("the model", |o| o.name.as_str())
                    .to_string();
                ui.label("Keep name, settings and supports of");
                for &id in &picked {
                    let label = self
                        .doc
                        .object(id)
                        .map_or(String::new(), |o| o.name.clone());
                    if ui.radio(id == first, label).clicked() {
                        self.cad.base = Some(id);
                    }
                }
                ui.label(egui::RichText::new("Drag a model to position it").weak());
                let op = if ui
                    .button(format!("{}  Join into one", icon::UNITE))
                    .on_hover_text("One model, no inner walls")
                    .clicked()
                {
                    Some(BooleanOp::Union)
                } else if ui
                    .button(format!("{}  Subtract from {name}", icon::SUBTRACT))
                    .clicked()
                {
                    Some(BooleanOp::Difference)
                } else if ui
                    .button(format!("{}  Keep overlap", icon::INTERSECT))
                    .clicked()
                {
                    Some(BooleanOp::Intersection)
                } else {
                    None
                };
                if let Some(op) = op {
                    self.run_boolean(first, others, op);
                }
            }
            _ => {
                ui.weak("Ctrl-click or Shift-click to pick two or more models");
            }
        }
        ui.separator();
        ui.strong("Parts of one model");
        if let Some(id) = first {
            let group = self.doc.object(id).map(|o| o.assembly_id());
            let members: Vec<(String, &'static str)> = self
                .doc
                .objects
                .iter()
                .filter(|o| Some(o.assembly_id()) == group)
                .map(|o| {
                    let role = match (o.kind, o.label.is_some()) {
                        (VolumeKind::Part, false) => "part",
                        (VolumeKind::Part, true) => "raised lettering",
                        (VolumeKind::Negative, false) => "cut-out",
                        (VolumeKind::Negative, true) => "sunken lettering",
                    };
                    (o.name.clone(), role)
                })
                .collect();
            if members.len() > 1 {
                for (name, role) in &members {
                    ui.label(format!("• {name}: {role}"));
                }
                if ui
                    .button(format!("{}  Bake into one mesh", icon::STACK))
                    .on_hover_text("Merge parts, cut-outs and lettering into one mesh")
                    .clicked()
                {
                    self.run_combine(id);
                }
            } else {
                ui.label(egui::RichText::new("Single piece · nothing to bake").weak());
            }
        } else {
            ui.label(egui::RichText::new("No model selected").weak());
        }
        ui.separator();
        ui.strong("Pieces");
        ui.horizontal_wrapped(|ui| {
            if let Some(id) = first {
                if ui
                    .button("Split into models")
                    .on_hover_text("Each loose piece becomes a model")
                    .clicked()
                {
                    match self.doc.split_shells(id, false) {
                        Ok(n) => {
                            self.invalidate_slice();
                            self.status = format!("Split into {n} models");
                        }
                        Err(err) => self.status = err.into(),
                    }
                }
                if ui
                    .button("Split into parts")
                    .on_hover_text("Each loose piece becomes a part")
                    .clicked()
                {
                    match self.doc.split_shells(id, true) {
                        Ok(n) => {
                            self.invalidate_slice();
                            self.status = format!("Split into {n} parts");
                        }
                        Err(err) => self.status = err.into(),
                    }
                }
            }
            if self.picked_ids().len() >= 2
                && ui
                    .button("Assemble picked models")
                    .on_hover_text("Move and print together · cut-outs cut the rest")
                    .clicked()
            {
                let ids = self.picked_ids();
                match self.doc.assemble(&ids) {
                    Ok(()) => {
                        self.invalidate_slice();
                        self.status = "Assembled into one model".into();
                    }
                    Err(err) => self.status = err.into(),
                }
            }
        });
    }

    pub(super) fn run_boolean(&mut self, keep: u64, tools: Vec<u64>, op: BooleanOp) {
        let base = match self.doc.solid_input(keep) {
            Ok(mesh) => mesh,
            Err(err) => {
                self.status = err.into();
                return;
            }
        };
        let mut meshes = Vec::new();
        for &tool in &tools {
            match self.doc.solid_input(tool) {
                Ok(mesh) => meshes.push(mesh),
                Err(err) => {
                    self.status = err.into();
                    return;
                }
            }
        }
        let what = match op {
            BooleanOp::Union => "Joining",
            BooleanOp::Difference => "Cutting out",
            BooleanOp::Intersection => "Overlapping",
        };
        self.start_shape_job(what, move |cancel| {
            let mut result = base;
            let mut rough = false;
            for mesh in &meshes {
                let (next, voxel) = csg::boolean_or_voxel(&result, mesh, op, Some(cancel))
                    .map_err(|err| match err {
                        csg::CsgError::Empty => match op {
                            BooleanOp::Intersection => {
                                "No overlap · nothing would be left".to_string()
                            }
                            _ => "Nothing would be left".to_string(),
                        },
                        other => other.to_string(),
                    })?;
                result = next;
                rough |= voxel;
            }
            Ok(Box::new(move |app: &mut AmberApp| {
                let gone = app.doc.finish_boolean(keep, &tools, result);
                app.picked.clear();
                app.picked.insert(keep);
                let name = app
                    .doc
                    .object(keep)
                    .map_or(String::new(), |o| o.name.clone());
                app.status = match op {
                    _ if rough => "Done on a fine grid · a model has holes".into(),
                    BooleanOp::Union => format!("Joined into {name}"),
                    BooleanOp::Difference => format!("Subtracted from {name}"),
                    BooleanOp::Intersection => format!("Overlap kept as {name}"),
                };
                app.note_lost_tips(gone);
            }) as Finish)
        });
    }

    fn run_combine(&mut self, id: u64) {
        let shapes = match self.doc.assembly_shapes(id) {
            Ok(shapes) => shapes,
            Err(err) => {
                self.status = err.into();
                return;
            }
        };
        self.start_shape_job("Baking the parts", move |cancel| {
            let mesh = csg::combine(&shapes.parts, &shapes.cuts, Some(cancel))
                .map_err(|err| err.to_string())?;
            Ok(Box::new(move |app: &mut AmberApp| {
                let gone = app.doc.finish_combine(&shapes, mesh);
                app.picked.clear();
                app.status = "Baked into one mesh".into();
                app.note_lost_tips(gone);
            }) as Finish)
        });
    }

    // -----------------------------------------------------------------------
    // Drill

    pub(super) fn drill_ui(&mut self, ui: &mut egui::Ui) {
        use egui_phosphor::regular as icon;
        ui.heading(format!("{}  Drill", icon::CROSSHAIR));
        ui.weak("Click a model to drill");
        let hole = &mut self.cad.hole;
        let preset = HOLE_PRESETS
            .iter()
            .find(|p| {
                p.1 == hole.shape
                    && (p.2 - hole.size_mm).abs() < 1e-3
                    && (p.3 - hole.depth_mm).abs() < 1e-3
                    && p.4 == hole.through
            })
            .map_or("Custom", |p| p.0);
        egui::ComboBox::from_label("hole")
            .selected_text(preset)
            .height(400.0)
            .show_ui(ui, |ui| {
                for (name, shape, size, depth, through) in HOLE_PRESETS {
                    if ui.selectable_label(preset == name, name).clicked() {
                        *hole = Hole {
                            shape,
                            size_mm: size,
                            depth_mm: depth,
                            through,
                        };
                    }
                }
            });
        ui.horizontal(|ui| {
            for shape in ConnectorShape::ALL {
                ui.radio_value(&mut hole.shape, shape, shape.label());
            }
        });
        ui.add(
            decimal_slider(&mut hole.size_mm, 0.5..=40.0)
                .update_while_editing(false)
                .logarithmic(true)
                .text("across")
                .suffix(" mm")
                .max_decimals(2),
        )
        .on_hover_text(
            "Diameter, or across flats for square and hex · magnet holes include 0.2 mm clearance",
        );
        ui.add_enabled(
            !hole.through,
            decimal_slider(&mut hole.depth_mm, 0.2..=60.0)
                .update_while_editing(false)
                .logarithmic(true)
                .text("deep")
                .suffix(" mm")
                .max_decimals(2),
        );
        ui.checkbox(&mut hole.through, "Right through");
        ui.checkbox(&mut self.cad.plumb, "Vertical")
            .on_hover_text("On: vertical, as for a magnet in a base · off: square to the surface");
    }

    /// The way a hole goes into the model at a surface with this normal.
    fn drill_axis(&self, normal: Vec3) -> Vec3 {
        if self.cad.plumb && normal.z.abs() > 1e-3 {
            -Vec3::Z * normal.z.signum()
        } else {
            -normal
        }
    }

    pub(super) fn drill_ghost(&self, response: &egui::Response) -> Vec<f32> {
        if self.tool != Tool::Drill || self.shaping() {
            return Vec::new();
        }
        let Some(pos) = response.hover_pos() else {
            return Vec::new();
        };
        let (origin, dir) = self.ray_at(response, pos);
        let Some((id, point, normal)) = self.visible_hit(origin, dir) else {
            return Vec::new();
        };
        let reach = self
            .doc
            .object(self.doc.owner(id))
            .and_then(Document::display_bounds)
            .map_or(50.0, |(lo, hi)| (hi - lo).length() + 2.0);
        let mesh = self.cad.hole.preview(point, self.drill_axis(normal), reach);
        viewport::colored_tris(&mesh, [0.35, 0.78, 1.0])
    }

    pub(super) fn drill_click(&mut self, origin: Vec3, dir: Vec3) {
        let Some((id, point, normal)) = self.visible_hit(origin, dir) else {
            return;
        };
        let id = self.doc.owner(id);
        let world = match self.doc.solid_input(id) {
            Ok(mesh) => mesh,
            Err(err) => {
                self.status = err.into();
                return;
            }
        };
        let hole = self.cad.hole;
        let axis = self.drill_axis(normal);
        self.doc.selection = Selection::Object(id);
        self.start_shape_job("Drilling", move |cancel| {
            let mesh = csg::drill(&world, point, axis, &hole, Some(cancel))
                .map_err(|err| err.to_string())?;
            Ok(Box::new(move |app: &mut AmberApp| {
                let gone = app.doc.finish_reshape(id, mesh);
                app.status = format!(
                    "Drilled a {:.1} mm hole{}",
                    hole.size_mm,
                    if hole.through { " · through" } else { "" }
                );
                app.note_lost_tips(gone);
            }) as Finish)
        });
    }

    // -----------------------------------------------------------------------
    // Mesh

    pub(super) fn run_local_edit(&mut self, id: u64, edit: MeshEdit) {
        let Some(obj) = self.doc.object(id) else {
            return;
        };
        let mesh = obj.mesh.clone();
        let scale = obj.scale.abs().max_element().max(1e-3);
        let before = mesh.triangle_count();
        let what = match edit {
            MeshEdit::Simplify(_) => "Simplifying",
            MeshEdit::Smooth(..) => "Smoothing",
            MeshEdit::Hull => "Wrapping",
        };
        self.start_shape_job(what, move |_| {
            let out = match edit {
                MeshEdit::Simplify(mm) => csg::Solid::from_mesh(&mesh)
                    .and_then(|s| s.simplify(mm / scale))
                    .map(|s| s.to_mesh()),
                MeshEdit::Smooth(steps, sharp) => csg::Solid::from_mesh(&mesh)
                    .and_then(|s| s.smooth(steps, sharp))
                    .map(|s| s.to_mesh()),
                MeshEdit::Hull => csg::hull(&mesh),
            }
            .map_err(|err| err.to_string())?;
            let after = out.triangle_count();
            Ok(Box::new(move |app: &mut AmberApp| {
                let gone = app.doc.finish_local_edit(id, out);
                app.status = match edit {
                    MeshEdit::Simplify(mm) => {
                        format!("Simplified {before} → {after} triangles within {mm} mm")
                    }
                    MeshEdit::Smooth(..) => format!("Smoothed · {after} triangles"),
                    MeshEdit::Hull => "Wrapped in a hull".into(),
                };
                app.note_lost_tips(gone);
            }) as Finish)
        });
    }

    // -----------------------------------------------------------------------
    // Lay flat

    pub(super) fn lay_flat_ui(&mut self, ui: &mut egui::Ui) {
        use egui_phosphor::regular as icon;
        ui.heading(format!("{}  Lay flat", icon::ALIGN_BOTTOM));
        ui.weak("Click a flat face to lay it on the plate");
        if let Some(id) = self.design_target()
            && ui.button("Largest face down").clicked()
        {
            self.doc.place_on_largest_face(id);
            self.invalidate_slice();
        }
    }

    /// The face a click would turn down, lit under the pointer: all of the
    /// model that lies in that face's plane, since all of it meets the plate.
    pub(super) fn lay_flat_ghost(&self, response: &egui::Response) -> Vec<f32> {
        if self.tool != Tool::LayFlat || self.shaping() {
            return Vec::new();
        }
        let Some(pos) = response.hover_pos() else {
            return Vec::new();
        };
        let (origin, dir) = self.ray_at(response, pos);
        let Some((id, _, _, face)) =
            self.doc
                .raycast_face(origin, dir, &self.hidden_models, self.view_clip())
        else {
            return Vec::new();
        };
        let Some(obj) = self.doc.object(id) else {
            return Vec::new();
        };
        let (mesh, _) = self.doc.shape(obj);
        let corners = |t: usize| {
            let i = &mesh.indices[t * 3..t * 3 + 3];
            [i[0], i[1], i[2]].map(|k| Vec3::from_array(mesh.vertices[k as usize]))
        };
        let face = face as usize;
        if face * 3 + 2 >= mesh.indices.len() {
            return Vec::new();
        }
        let [a, b, c] = corners(face);
        let normal = (b - a).cross(c - a).normalize_or_zero();
        if normal == Vec3::ZERO {
            return Vec::new();
        }
        let plane = normal.dot(a);
        // Lifted off the face a little, so it does not flicker with it.
        let lift = normal * 0.05;
        let mut flat = crate::mesh::Mesh::default();
        for t in 0..mesh.indices.len() / 3 {
            let [p, q, r] = corners(t);
            let n = (q - p).cross(r - p);
            let area2 = n.length();
            // Within about a degree of the face, and in its plane.
            if area2 < 1e-12
                || n.dot(normal) < 0.9998 * area2
                || (normal.dot(p) - plane).abs() > 0.02
            {
                continue;
            }
            let base = flat.vertices.len() as u32;
            flat.vertices
                .extend([p + lift, q + lift, r + lift].map(|v| v.to_array()));
            flat.indices.extend([base, base + 1, base + 2]);
        }
        viewport::colored_tris(&flat, [0.35, 0.78, 1.0])
    }

    pub(super) fn lay_flat_click(&mut self, origin: Vec3, dir: Vec3) {
        let Some((id, _, normal)) = self.visible_hit(origin, dir) else {
            return;
        };
        let id = self.doc.owner(id);
        self.doc.selection = Selection::Object(id);
        self.doc.lay_on_face(id, normal);
        self.invalidate_slice();
        self.status = "Face laid on the plate".into();
    }
}

/// A change to one model's own mesh.
#[derive(Clone, Copy)]
pub(super) enum MeshEdit {
    Simplify(f32),
    Smooth(u32, f32),
    Hull,
}
