//! The Mesh tool: a check of the model that runs by itself, its marks on
//! the model, the fixes, the deeper check for overlaps and thin walls, and
//! the other mesh edits (simplify, smooth, hull, mirror).
//!
//! The checks run off the main thread and are kept per model, mesh and
//! settings, so opening the tool on a model already checked is instant,
//! and any change to the model checks it again.

use super::modeling::{Finish, MeshEdit};
use super::*;
use crate::csg::CancelToken;
use crate::repair::{self, Deep, Fix, Mark, Marks, Report, Settings};
use crate::viewport::{MarkFrame, push_mark_face, push_mark_line};
use std::hash::{Hash, Hasher};

/// Marked faces drawn at most; a model in pieces can have millions.
const MAX_FACES: usize = 120_000;
/// Marked lines drawn at most: each is a strip of two triangles.
const MAX_EDGES: usize = 60_000;
/// How wide the marked lines are, in points.
const LINE_POINTS: f32 = 2.5;

/// A check worked out in the background.
struct Running<T> {
    key: u64,
    cancel: CancelToken,
    done: Arc<Mutex<Option<T>>>,
}

impl<T: Send + 'static> Running<T> {
    fn start(key: u64, work: impl FnOnce(&CancelToken) -> T + Send + 'static) -> Self {
        let cancel = CancelToken::new();
        let token = cancel.clone();
        let done = Arc::new(Mutex::new(None));
        let slot = Arc::clone(&done);
        std::thread::spawn(move || {
            if let Ok(answer) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(&token)))
                && let Ok(mut slot) = slot.lock()
            {
                *slot = Some(answer);
            }
        });
        Running { key, cancel, done }
    }

    fn take(&self) -> Option<T> {
        self.done.lock().ok().and_then(|mut slot| slot.take())
    }
}

/// What a deep check gives: nothing when it was stopped.
type DeepAnswer = Option<(Deep, Marks)>;
/// A quick check under way.
type Checking = Running<(Report, Marks)>;

/// A finished quick check.
struct Checked {
    key: u64,
    report: Report,
    marks: Arc<Marks>,
}

/// The Mesh tool's settings, its checks and the marks they leave.
pub(super) struct MeshCheck {
    pub settings: Settings,
    /// Draw the problems on the model.
    pub show: bool,
    /// Quick checks done lately, newest first.
    done: Vec<Checked>,
    quick: Vec<Checking>,
    /// Models just opened, checked quietly to say if they need fixing.
    opened: Vec<(u64, u64, Checking)>,
    deep: Option<(u64, Deep, Arc<Marks>)>,
    deep_job: Option<Running<DeepAnswer>>,
    /// The marks as drawn, for one model, and what they were made from.
    frame: Option<(u64, u64, MarkFrame)>,
}

impl Default for MeshCheck {
    fn default() -> Self {
        MeshCheck {
            settings: Settings::default(),
            show: true,
            done: Vec::new(),
            quick: Vec::new(),
            opened: Vec::new(),
            deep: None,
            deep_job: None,
            frame: None,
        }
    }
}

fn hash_of(parts: impl Hash) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    parts.hash(&mut h);
    // Zero means "no marks" to the renderer.
    h.finish().max(1)
}

/// What a quick check depends on.
fn quick_key(id: u64, mesh_rev: u64, s: &Settings) -> u64 {
    hash_of((id, mesh_rev, s.join_mm.to_bits(), s.tiny_share.to_bits()))
}

/// What a deep check depends on: the size the model prints at, too.
fn deep_key(id: u64, mesh_rev: u64, s: &Settings, scale: Vec3) -> u64 {
    hash_of((
        id,
        mesh_rev,
        s.thin_mm.to_bits(),
        scale.to_array().map(f32::to_bits),
    ))
}

fn color32(c: [f32; 3]) -> egui::Color32 {
    let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    egui::Color32::from_rgb(byte(c[0]), byte(c[1]), byte(c[2]))
}

/// "a", "a and b", "a, b and c".
fn listed(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [only] => only.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}

impl MeshCheck {
    fn find(&self, key: u64) -> Option<&Checked> {
        self.done.iter().find(|c| c.key == key)
    }

    fn keep(&mut self, checked: Checked) {
        self.done.retain(|c| c.key != checked.key);
        self.done.insert(0, checked);
        self.done.truncate(6);
    }

    fn checking(&self, key: u64) -> bool {
        self.quick.iter().any(|job| job.key == key)
    }
}

impl AmberApp {
    /// Collects finished checks, and says when a model just opened needs
    /// fixing.
    pub(super) fn poll_mesh_check(&mut self, ctx: &egui::Context) {
        let check = &mut self.fixing;
        if check.quick.is_empty() && check.opened.is_empty() && check.deep_job.is_none() {
            return;
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(120));
        let mut finished = Vec::new();
        check.quick.retain(|job| match job.take() {
            Some((report, marks)) => {
                finished.push(Checked {
                    key: job.key,
                    report,
                    marks: Arc::new(marks),
                });
                false
            }
            None => true,
        });
        for checked in finished {
            check.keep(checked);
        }
        let mut notes = Vec::new();
        let mut opened = std::mem::take(&mut check.opened);
        opened.retain(|(id, mesh_rev, job)| match job.take() {
            Some((report, marks)) => {
                let key = quick_key(*id, *mesh_rev, &check.settings);
                if !report.sound() {
                    notes.push((*id, *mesh_rev, report.clone()));
                }
                check.keep(Checked {
                    key,
                    report,
                    marks: Arc::new(marks),
                });
                false
            }
            None => true,
        });
        check.opened = opened;
        if let Some(job) = &check.deep_job
            && let Some(answer) = job.take()
        {
            let key = job.key;
            check.deep_job = None;
            if let Some((deep, marks)) = answer {
                check.deep = Some((key, deep, Arc::new(marks)));
            }
        }
        for (id, mesh_rev, report) in notes {
            let Some(obj) = self.doc.object(id) else {
                continue;
            };
            if obj.mesh_rev != mesh_rev {
                continue;
            }
            let found: Vec<String> = report
                .rows()
                .iter()
                .filter(|row| row.fix.is_some())
                .map(repair::Row::phrase)
                .collect();
            self.status = format!(
                "{} has {}. The Mesh tool in Design shows where, and Fix all mends it; until then Amber slices it as it is.",
                obj.name,
                listed(&found)
            );
        }
    }

    /// Checks a model just opened, quietly; [`Self::poll_mesh_check`] says
    /// if it needs fixing.
    pub(super) fn check_opened(&mut self, id: u64) {
        let Some(obj) = self.doc.object(id) else {
            return;
        };
        let mesh = obj.mesh.clone();
        let settings = self.fixing.settings;
        let key = quick_key(id, obj.mesh_rev, &settings);
        let job = Running::start(key, move |_| repair::check(&mesh, &settings));
        self.fixing.opened.push((id, obj.mesh_rev, job));
    }

    /// The check of the model the Mesh tool is on, starting it if needed.
    fn current_check(&mut self, id: u64) -> Option<(Report, Arc<Marks>)> {
        let obj = self.doc.object(id)?;
        let key = quick_key(id, obj.mesh_rev, &self.fixing.settings);
        if let Some(found) = self.fixing.find(key) {
            return Some((found.report.clone(), Arc::clone(&found.marks)));
        }
        let opened = self
            .fixing
            .opened
            .iter()
            .any(|(o, rev, _)| *o == id && *rev == obj.mesh_rev);
        if !self.fixing.checking(key) && !opened {
            let mesh = obj.mesh.clone();
            let settings = self.fixing.settings;
            self.fixing.quick.push(Running::start(key, move |_| {
                repair::check(&mesh, &settings)
            }));
        }
        None
    }

    /// The marks to draw, while the Mesh tool is open on a model.
    pub(super) fn mesh_marks(&mut self) -> Option<MarkFrame> {
        if self.view != View::Design || self.tool != Tool::Mesh || !self.fixing.show {
            return None;
        }
        let id = self.design_target()?;
        let obj = self.doc.object(id)?;
        let model = Document::matrix(obj);
        let key = quick_key(id, obj.mesh_rev, &self.fixing.settings);
        let dkey = deep_key(id, obj.mesh_rev, &self.fixing.settings, obj.scale);
        let quick = self.fixing.find(key).map(|c| Arc::clone(&c.marks));
        let deep = self
            .fixing
            .deep
            .as_ref()
            .filter(|(k, ..)| *k == dkey)
            .map(|(_, _, marks)| Arc::clone(marks));
        if quick.is_none() && deep.is_none() {
            return None;
        }
        let made_of = hash_of((key, deep.as_ref().map(|_| dkey)));
        if let Some((for_id, of, frame)) = &mut self.fixing.frame
            && *for_id == id
            && *of == made_of
        {
            frame.model = model;
            return Some(frame.clone());
        }
        let size = obj.mesh.bounds().map_or(10.0, |(lo, hi)| {
            (Vec3::from_array(hi) - Vec3::from_array(lo)).length()
        });
        let mut tris = Vec::new();
        let mut lines = Vec::new();
        let mut faces = 0;
        let mut edges = 0;
        for marks in quick.iter().chain(deep.iter()) {
            for &(corners, mark) in &marks.faces {
                if faces < MAX_FACES {
                    push_mark_face(&mut tris, corners, mark.color());
                    faces += 1;
                }
            }
            for &([a, b], mark) in &marks.edges {
                if edges < MAX_EDGES {
                    push_mark_line(&mut lines, a, b, mark.color());
                    edges += 1;
                }
            }
            let arm = (size * 0.012).max(0.05);
            for &(p, mark) in &marks.corners {
                if edges < MAX_EDGES {
                    for axis in [Vec3::X, Vec3::Y, Vec3::Z] {
                        push_mark_line(&mut lines, p - axis * arm, p + axis * arm, mark.color());
                    }
                    edges += 3;
                }
            }
        }
        let frame = MarkFrame {
            key: made_of,
            model,
            tris: Arc::new(tris),
            lines: Arc::new(lines),
            line_px: LINE_POINTS,
        };
        self.fixing.frame = Some((id, made_of, frame.clone()));
        Some(frame)
    }

    /// Fix all, from the Prepare tab's Repair buttons too.
    pub(super) fn repair_model(&mut self, id: u64) {
        self.run_fix(id, Fix::All);
    }

    fn run_fix(&mut self, id: u64, which: Fix) {
        let Some(obj) = self.doc.object(id) else {
            return;
        };
        let mesh = obj.mesh.clone();
        let settings = self.fixing.settings;
        self.start_shape_job("Fixing the mesh", move |_| {
            let (out, done) = repair::fix(&mesh, which, &settings);
            Ok(Box::new(move |app: &mut AmberApp| {
                if !done.changed() {
                    app.status = "Nothing needed fixing.".into();
                    return;
                }
                let gone = app.doc.finish_local_edit(id, out);
                app.status = format!("{}. Undo puts the model back as it was.", done.summary());
                app.note_lost_tips(gone);
            }) as Finish)
        });
    }

    fn run_join(&mut self, id: u64) {
        let Some(obj) = self.doc.object(id) else {
            return;
        };
        let mesh = obj.mesh.clone();
        let settings = self.fixing.settings;
        self.start_shape_job("Joining the parts", move |cancel| {
            let out = repair::join_overlaps(&mesh, &settings, Some(cancel))?;
            let after = out.triangle_count();
            Ok(Box::new(move |app: &mut AmberApp| {
                let gone = app.doc.finish_local_edit(id, out);
                app.status = format!(
                    "Joined the parts into one solid: {} triangles. Undo puts them back.",
                    crate::cli::grouped(after)
                );
                app.note_lost_tips(gone);
            }) as Finish)
        });
    }

    fn run_rebuild(&mut self, id: u64) {
        let Some(obj) = self.doc.object(id) else {
            return;
        };
        let mesh = obj.mesh.clone();
        let detail = self.fixing.settings.detail;
        self.start_shape_job("Rebuilding as one solid", move |cancel| {
            let out = repair::rebuild_solid(&mesh, detail, Some(cancel))?;
            let after = out.triangle_count();
            Ok(Box::new(move |app: &mut AmberApp| {
                let gone = app.doc.finish_local_edit(id, out);
                app.status = format!(
                    "Rebuilt as one closed solid: {} triangles. Undo puts the old mesh back.",
                    crate::cli::grouped(after)
                );
                app.note_lost_tips(gone);
            }) as Finish)
        });
    }

    fn start_deep_check(&mut self, id: u64) {
        let Some(obj) = self.doc.object(id) else {
            return;
        };
        let key = deep_key(id, obj.mesh_rev, &self.fixing.settings, obj.scale);
        if let Some(job) = &self.fixing.deep_job {
            job.cancel.cancel();
        }
        let mesh = obj.mesh.clone();
        let scale = obj.scale;
        let settings = self.fixing.settings;
        self.fixing.deep_job = Some(Running::start(key, move |cancel| {
            repair::deep_check(&mesh, scale, &settings, Some(cancel))
        }));
    }

    fn export_model(&mut self, id: u64) {
        let Some(obj) = self.doc.object(id) else {
            return;
        };
        let name = format!("{}.stl", obj.name);
        let Some(path) = rfd::FileDialog::new()
            .set_file_name(&name)
            .add_filter("STL", &["stl"])
            .add_filter("OBJ", &["obj"])
            .save_file()
        else {
            return;
        };
        let mesh = Document::world_mesh(obj);
        self.status = match crate::mesh::save_mesh(&mesh, &path) {
            Ok(()) => format!(
                "Saved {} as it sits on the plate: {} triangles.",
                path.display(),
                mesh.triangle_count()
            ),
            Err(err) => err.to_string(),
        };
    }

    /// One row of the report: its colour, what and how many, and its fix.
    /// A long row wraps its words rather than widen the panel.
    fn report_row(&mut self, ui: &mut egui::Ui, id: u64, row: &repair::Row, busy: bool) {
        let mut chosen = None;
        egui::Sides::new().shrink_left().wrap().show(
            ui,
            |ui| {
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
                match row.mark {
                    Some(mark) => ui.painter().rect_filled(rect, 2.0, color32(mark.color())),
                    None => ui.painter().rect_stroke(
                        rect,
                        2.0,
                        egui::Stroke::new(1.0, ui.visuals().weak_text_color()),
                        egui::StrokeKind::Inside,
                    ),
                };
                ui.label(format!("{}  {}", row.label, crate::cli::grouped(row.count)))
                    .on_hover_text(row.help);
            },
            |ui| {
                if let Some(fix) = row.fix
                    && ui
                        .add_enabled(!busy, egui::Button::new(fix.label()).small())
                        .on_hover_text(match fix {
                            Fix::Tidy => "Joins loose corners, mends or removes broken faces and untangles doubled edges and pinched corners. The shape does not change.",
                            Fix::Turn => "Turns every face to agree with its neighbours and every part to face out. Hollows stay hollow.",
                            Fix::Holes => "Closes every hole with faces that follow its rim.",
                            Fix::Tiny => "Removes the tiny loose parts. The biggest part is never removed.",
                            Fix::Hidden => "Removes the parts hidden inside others.",
                            Fix::Cavities => "Fills every hollow sealed inside the model, so it prints solid: the hollow's walls go, and anything inside it. Holes are closed first. Amber's own Hollow, with drain holes, can hollow it again.",
                            Fix::All => "",
                        })
                        .clicked()
                {
                    chosen = Some(fix);
                }
            },
        );
        if let Some(fix) = chosen {
            self.run_fix(id, fix);
        }
        if let Some(detail) = &row.detail {
            ui.indent(row.label, |ui| {
                ui.label(egui::RichText::new(detail).weak());
            });
        }
    }

    pub(super) fn mesh_ui(&mut self, ui: &mut egui::Ui) {
        use egui_phosphor::regular as icon;
        ui.heading(format!("{}  Mesh", icon::WRENCH));
        let Some(id) = self.design_target() else {
            ui.label("Click a model to check it for holes and other problems, fix them, or simplify and smooth its mesh.");
            return;
        };
        let check = self.current_check(id);
        let Some(obj) = self.doc.object(id) else {
            return;
        };
        let triangles = obj.mesh.triangle_count();
        let scale = obj.scale;
        let mesh_rev = obj.mesh_rev;
        let busy = self.shaping();
        let ml = check
            .as_ref()
            .map_or_else(|| obj.mesh.volume_mm3(), |(report, _)| report.volume_mm3)
            * (scale.x * scale.y * scale.z).abs()
            / 1000.0;
        let parts = check
            .as_ref()
            .map(|(report, _)| format!(" · {}", plural(report.parts, "part", "parts")))
            .unwrap_or_default();
        ui.label(format!(
            "{} triangles · {ml:.2} ml{parts}",
            crate::cli::grouped(triangles)
        ));
        ui.add_space(4.0);
        match &check {
            None => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Checking the mesh…");
                });
            }
            Some((report, _)) if report.sound() => {
                ui.colored_label(
                    egui::Color32::from_rgb(110, 190, 120),
                    format!(
                        "{}  Nothing needs fixing: closed all round, every face out.",
                        icon::CHECK_CIRCLE
                    ),
                );
                for row in report.rows() {
                    self.report_row(ui, id, &row, busy);
                }
            }
            Some((report, _)) => {
                let rows = report.rows();
                for row in &rows {
                    self.report_row(ui, id, row, busy);
                }
                ui.add_space(4.0);
                if ui
                    .add_enabled(
                        !busy,
                        egui::Button::new(
                            egui::RichText::new(format!("{}  Fix all", icon::FIRST_AID_KIT)).strong(),
                        )
                        .min_size(egui::vec2(ui.available_width(), 26.0)),
                    )
                    .on_hover_text("Fixes everything above in order: joins and cleans, untangles, turns faces outward, closes holes, then removes tiny and hidden parts. One undo step.")
                    .clicked()
                {
                    self.run_fix(id, Fix::All);
                }
            }
        }
        if ui
            .checkbox(&mut self.fixing.show, "Show problems on the model")
            .on_hover_text("Colours each problem where it is, in the colour of its row. Marks on the far side show through faintly.")
            .changed()
        {
            self.fixing.frame = None;
        }
        ui.separator();
        ui.strong("Overlaps and thin walls");
        let dkey = deep_key(id, mesh_rev, &self.fixing.settings, scale);
        let running = self.fixing.deep_job.as_ref().map(|job| job.key == dkey);
        let deep = self
            .fixing
            .deep
            .as_ref()
            .filter(|(k, ..)| *k == dkey)
            .map(|(_, deep, _)| deep.clone());
        match (running, deep) {
            (Some(true), _) => {
                let mut stop = false;
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Checking…");
                    stop = ui.button("Stop").clicked();
                });
                if stop && let Some(job) = self.fixing.deep_job.take() {
                    job.cancel.cancel();
                }
            }
            (_, Some(deep)) => {
                let crossing = repair::Row {
                    label: "Faces passing through others",
                    one: "face passing through another",
                    count: deep.crossing,
                    detail: Some("prints as it is; exact tools need one solid".into()),
                    help: "Where parts overlap, or the surface folds through itself. The slicer fills layers by winding, so it prints; cut, combine and hollow need the parts joined.",
                    fix: None,
                    mark: Some(Mark::Crossing),
                };
                let thin = repair::Row {
                    label: "Faces on thin walls",
                    one: "face on a thin wall",
                    count: deep.thin,
                    detail: deep
                        .thinnest_mm
                        .map(|t| format!("under {} mm; thinnest {t:.2} mm", deep.thin_mm)),
                    help: "Walls thinner than the limit, measured straight in from each face at the size the model prints. They may break or not form. Thickening them changes the design, so that is left to you.",
                    fix: None,
                    mark: Some(Mark::Thin),
                };
                if deep.crossing == 0 && deep.thin == 0 {
                    ui.label(
                        egui::RichText::new(format!(
                            "No faces pass through others, and no wall is under {} mm.",
                            deep.thin_mm
                        ))
                        .weak(),
                    );
                }
                for row in [crossing, thin] {
                    if row.count > 0 {
                        self.report_row(ui, id, &row, busy);
                    }
                }
                if deep.crossing > 0 {
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .add_enabled(!busy, egui::Button::new(format!("{}  Join parts", icon::UNITE)))
                            .on_hover_text("Joins the parts that pass through each other into one exact solid. Each part must be closed: Fix all first.")
                            .clicked()
                        {
                            self.run_join(id);
                        }
                        if ui
                            .add_enabled(!busy, egui::Button::new(format!("{}  Rebuild as one solid", icon::CUBE)))
                            .on_hover_text("Rebuilds the whole model as one closed solid through a grid: mends anything, at the cost of rounding edges to about one grid step.")
                            .clicked()
                        {
                            self.run_rebuild(id);
                        }
                    });
                }
            }
            _ => {
                if ui
                    .add_enabled(!busy, egui::Button::new(format!("{}  Find overlaps and thin walls", icon::MAGNIFYING_GLASS)))
                    .on_hover_text("Tests faces against each other and measures every wall. Takes a few seconds on a big model.")
                    .clicked()
                {
                    self.start_deep_check(id);
                }
            }
        }
        egui::CollapsingHeader::new("Rebuild and check settings")
            .id_salt("mesh-check-settings")
            .show(ui, |ui| {
                let s = &mut self.fixing.settings;
                let longest = self
                    .doc
                    .object(id)
                    .and_then(|obj| obj.mesh.bounds())
                    .map_or(0.0, |(lo, hi)| {
                        (0..3).map(|a| (hi[a] - lo[a]) * scale[a].abs()).fold(0.0, f32::max)
                    });
                ui.add(
                    egui::Slider::new(&mut s.detail, 32..=512)
                        .update_while_editing(false)
                        .logarithmic(true)
                        .text("rebuild steps"),
                )
                .on_hover_text("Grid steps along the longest side for Rebuild as one solid. More keeps finer detail and takes longer.");
                ui.label(
                    egui::RichText::new(format!(
                        "One step is {:.3} mm on this model.",
                        longest / s.detail as f32
                    ))
                    .weak(),
                );
                ui.horizontal(|ui| {
                    ui.label("Join corners closer than");
                    ui.add(
                        egui::DragValue::new(&mut s.join_mm)
                            .range(0.0..=0.5)
                            .speed(0.0005)
                            .max_decimals(4)
                            .suffix(" mm")
                            .update_while_editing(false),
                    );
                })
                .response
                .on_hover_text("Only corners on open edges are joined, so fine detail is never pinched.");
                ui.horizontal(|ui| {
                    ui.label("Tiny parts: under");
                    let mut percent = s.tiny_share * 100.0;
                    if ui
                        .add(
                            egui::DragValue::new(&mut percent)
                                .range(0.0..=50.0)
                                .speed(0.1)
                                .max_decimals(1)
                                .suffix(" %")
                                .update_while_editing(false),
                        )
                        .changed()
                    {
                        s.tiny_share = percent / 100.0;
                    }
                    ui.label("of the biggest");
                });
                ui.horizontal(|ui| {
                    ui.label("Thin walls: under");
                    ui.add(
                        egui::DragValue::new(&mut s.thin_mm)
                            .range(0.05..=10.0)
                            .speed(0.01)
                            .max_decimals(2)
                            .suffix(" mm")
                            .update_while_editing(false),
                    );
                })
                .response
                .on_hover_text("0.4 mm suits most resin printers; walls under about 0.2 mm rarely form.");
                ui.checkbox(&mut s.smooth_fill, "Patch holes smoothly")
                    .on_hover_text("Fills each hole with a surface that carries on the curve round it, for scans and sculpts. Holes in flat faces close best without it.");
            });
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(!busy, egui::Button::new("Turn inside out"))
                .on_hover_text("Flips every face: for a model that reads as a hole.")
                .clicked()
            {
                self.doc.flip_normals(id);
                self.invalidate_slice();
            }
            if ui
                .button(format!("{}  Export STL…", icon::EXPORT))
                .on_hover_text(
                    "Saves the model as it sits on the plate, as STL or OBJ, without supports.",
                )
                .clicked()
            {
                self.export_model(id);
            }
        });
        ui.separator();
        ui.strong("Simplify");
        ui.add(
            egui::Slider::new(&mut self.cad.simplify_mm, 0.005..=1.0)
                .update_while_editing(false)
                .logarithmic(true)
                .text("stay within")
                .suffix(" mm")
                .max_decimals(3),
        )
        .on_hover_text("Every point of the surface stays this close to where it was. 0.02 mm is finer than a layer; 0.2 mm loses small detail.");
        if ui
            .add_enabled(
                !busy,
                egui::Button::new(format!("{}  Simplify", icon::ARROWS_IN)),
            )
            .on_hover_text(
                "Fewer triangles where they add nothing: a lighter file and a quicker slice.",
            )
            .clicked()
        {
            self.run_local_edit(id, MeshEdit::Simplify(self.cad.simplify_mm));
        }
        ui.separator();
        ui.strong("Smooth");
        let mut steps = self.cad.smooth_steps;
        ui.add(
            egui::Slider::new(&mut steps, 2..=6)
                .update_while_editing(false)
                .text("finer by"),
        );
        self.cad.smooth_steps = steps;
        ui.add(
            egui::Slider::new(&mut self.cad.sharp_deg, 0.0..=180.0)
                .update_while_editing(false)
                .text("keep edges sharper than")
                .suffix("°")
                .max_decimals(0),
        );
        if ui
            .add_enabled(!busy, egui::Button::new(format!("{}  Smooth", icon::WAVE_SINE)))
            .on_hover_text("Rounds a faceted model into smooth curves. The surface still passes through every corner.")
            .clicked()
        {
            self.run_local_edit(id, MeshEdit::Smooth(self.cad.smooth_steps, self.cad.sharp_deg));
        }
        ui.separator();
        if ui
            .add_enabled(!busy, egui::Button::new(format!("{}  Wrap in a hull", icon::CUBE_TRANSPARENT)))
            .on_hover_text("The tightest convex shape round the model: a quick solid stand-in, or a base to cut from.")
            .clicked()
        {
            self.run_local_edit(id, MeshEdit::Hull);
        }
        ui.separator();
        ui.horizontal(|ui| {
            ui.label("Mirror");
            for (axis, name) in ["X", "Y", "Z"].into_iter().enumerate() {
                if ui.button(name).clicked() {
                    self.apply_mirror(id, axis);
                }
            }
        });
    }
}
