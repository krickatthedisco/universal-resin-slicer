//! Drawing on layers in Preview: a brush, straight strokes, boxes and
//! fills that light or darken printer pixels on the layer shown, or on the
//! layers round it too, with an undo of their own. Export saves the layers
//! as drawn.

use super::touch::Fingers as _;
use super::*;
use crate::layer_edit::{self, Brush, Edit, Mark};
use egui_phosphor::regular as icon;

/// Undo keeps this many pixel edits at most...
const UNDO_STEPS: usize = 64;
/// ...and holds on to no more memory than this, past the latest edit.
const UNDO_BYTES: usize = 512 << 20;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum PixelTool {
    Brush,
    Line,
    Box,
    Fill,
}

impl PixelTool {
    const ALL: [PixelTool; 4] = [
        PixelTool::Brush,
        PixelTool::Line,
        PixelTool::Box,
        PixelTool::Fill,
    ];

    fn label(self) -> &'static str {
        match self {
            PixelTool::Brush => "Brush",
            PixelTool::Line => "Line",
            PixelTool::Box => "Box",
            PixelTool::Fill => "Fill",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            PixelTool::Brush => icon::PAINT_BRUSH,
            PixelTool::Line => icon::LINE_SEGMENT,
            PixelTool::Box => icon::SQUARE,
            PixelTool::Fill => icon::PAINT_BUCKET,
        }
    }

    fn hint(self) -> &'static str {
        match self {
            PixelTool::Brush => "Drag: draw · click: one dab",
            PixelTool::Line => "Drag: straight stroke, brush wide",
            PixelTool::Box => "Drag corner to corner: fill the box",
            PixelTool::Fill => {
                "Click: fill the joined area · Dark on an island removes it · Light on a hole closes it"
            }
        }
    }

    /// Whether the brush's size and shape matter.
    fn sized(self) -> bool {
        matches!(self, PixelTool::Brush | PixelTool::Line)
    }
}

/// The pixel editor's choices and history.
pub(super) struct PixelEditor {
    pub(super) on: bool,
    tool: PixelTool,
    /// Light pixels, or darken them.
    light: bool,
    /// The gray a lit pixel gets.
    gray: u8,
    /// Brush width in printer pixels.
    size: u32,
    square: bool,
    /// Also draw on this many layers below the one shown, and above it.
    below: u32,
    above: u32,
    stroke: Option<Live>,
    undo: Vec<Edit>,
    redo: Vec<Edit>,
    /// Counts every change to the layers' pixels, so a search for islands
    /// knows whether what it looked at is still there.
    changes: u64,
    hunt: Option<IslandHunt>,
    drawing: Option<Drawing>,
}

/// Marks being put into the layers, away from the window.
struct Drawing {
    worker: std::thread::JoinHandle<Result<Option<layer_edit::Redrawn>, String>>,
    /// How many layers it covers.
    layers: usize,
}

/// Islands being found on a print file's layers, away from the window.
struct IslandHunt {
    /// The editor's change count when it started.
    changes: u64,
    cancel: Arc<AtomicBool>,
    worker: std::thread::JoinHandle<Result<Vec<Vec<slice::Island>>, String>>,
}

impl Default for PixelEditor {
    fn default() -> Self {
        PixelEditor {
            on: false,
            tool: PixelTool::Brush,
            light: true,
            gray: 255,
            size: 5,
            square: false,
            below: 0,
            above: 0,
            stroke: None,
            undo: Vec::new(),
            redo: Vec::new(),
            changes: 0,
            hunt: None,
            drawing: None,
        }
    }
}

/// A stroke being drawn.
struct Live {
    layer: usize,
    /// Marks laid down on the shown layer so far.
    marks: Vec<Mark>,
    /// Where the stroke started and where the pointer is, in plate pixels.
    start: [f32; 2],
    last: [f32; 2],
}

/// How Preview's picture sits over the layer, this frame.
#[derive(Clone, Copy)]
pub(super) struct LayerView {
    pub(super) rect: egui::Rect,
    pub(super) center: [f32; 2],
    pub(super) zoom: f32,
    pub(super) aspect: f32,
    pub(super) texture: [u32; 2],
    pub(super) ppp: f32,
}

impl LayerView {
    /// The plate pixel position under a point on the screen.
    fn source(&self, pos: egui::Pos2) -> [f32; 2] {
        slice::source_at(
            self.center,
            self.zoom,
            self.aspect,
            self.texture[0],
            self.texture[1],
            (pos.x - self.rect.left()) * self.ppp,
            (pos.y - self.rect.top()) * self.ppp,
        )
    }

    /// The point on the screen over a plate pixel position.
    fn screen(&self, src: [f32; 2]) -> egui::Pos2 {
        egui::pos2(
            self.rect.left()
                + ((src[0] - self.center[0]) * self.zoom + self.texture[0] as f32 * 0.5) / self.ppp,
            self.rect.top()
                + ((src[1] - self.center[1]) * self.zoom * self.aspect
                    + self.texture[1] as f32 * 0.5)
                    / self.ppp,
        )
    }
}

/// The pixel a plate position falls in.
fn pixel_of(at: [f32; 2]) -> [i32; 2] {
    [at[0].floor() as i32, at[1].floor() as i32]
}

/// "layer 12" or "11 layers (10–20)", counting from one.
fn layers_text(drawn: &[usize]) -> String {
    match drawn {
        [] => "no layer".into(),
        [one] => format!("layer {}", one + 1),
        [first, .., last] => format!("{} layers ({}–{})", drawn.len(), first + 1, last + 1),
    }
}

impl PixelEditor {
    fn brush(&self, aspect: f32) -> Brush {
        Brush {
            size: self.size.max(1),
            square: self.square,
            aspect,
            gray: if self.light {
                layer_edit::kept_gray(self.gray.max(17))
            } else {
                0
            },
        }
    }

    /// Forget the strokes, and stop looking for islands: the layers are
    /// gone.
    pub(super) fn forget(&mut self) {
        self.stroke = None;
        self.undo.clear();
        self.redo.clear();
        self.drawing = None;
        if let Some(hunt) = self.hunt.take() {
            hunt.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Make the brush bigger or smaller by a step.
    pub(super) fn resize(&mut self, bigger: bool) {
        self.size = if bigger {
            (self.size + (self.size / 4).max(1)).min(999)
        } else {
            self.size.saturating_sub((self.size / 5).max(1)).max(1)
        };
    }

    /// Drop the stroke being drawn without keeping it.
    pub(super) fn cancel(&mut self) -> bool {
        self.stroke.take().is_some()
    }

    fn remember(&mut self, edit: Edit) {
        self.changes += 1;
        self.redo.clear();
        self.undo.push(edit);
        let mut bytes: usize = self.undo.iter().map(Edit::bytes).sum();
        while self.undo.len() > UNDO_STEPS || (bytes > UNDO_BYTES && self.undo.len() > 1) {
            bytes -= self.undo.remove(0).bytes();
        }
    }
}

impl AmberApp {
    /// The Edit pixels switch above the layer and, while it is on, the
    /// tools.
    pub(super) fn pixel_toolbar(&mut self, ui: &mut egui::Ui, count: usize) {
        let pixel_mm = self.layer_machine().pixel_mm();
        let (mut undo, mut redo) = (false, false);
        // Layers with islands: how many, and the nearest below and above.
        let at = self.preview_index;
        let (mut islands, mut down, mut up) = (0usize, None, None);
        if let Some(slice) = &self.slice {
            for (i, layer) in slice.layers.iter().enumerate() {
                if layer.islands.is_empty() {
                    continue;
                }
                islands += 1;
                if i < at {
                    down = Some(i);
                } else if i > at && up.is_none() {
                    up = Some(i);
                }
            }
        }
        // Suction cups: the nearest below and above, by where each starts.
        let cups = self.cups_to_vent();
        let (mut cup_down, mut cup_up) = (None, None);
        if let Some(slice) = self.slice.as_ref().filter(|_| cups > 0) {
            for cup in &slice.cups {
                let first = cup.first_layer as usize;
                if first < at {
                    cup_down = cup_down.max(Some(first));
                } else if first > at {
                    cup_up = Some(cup_up.map_or(first, |up: usize| up.min(first)));
                }
            }
        }
        let mut vent = false;
        let mut go = None;
        let mut clean_islands: Option<Option<u32>> = None;
        let p = &mut self.pixels;
        ui.horizontal_wrapped(|ui| {
            let was = p.on;
            ui.toggle_value(&mut p.on, format!("{}  Edit pixels", icon::PENCIL_SIMPLE))
                .on_hover_text(
                    "Light or darken pixels on this layer and the ones around it · export saves them as drawn",
                );
            if was && !p.on {
                p.stroke = None;
            }
            ui.separator();
            if let Some(drawing) = &p.drawing {
                ui.spinner();
                let layers = match drawing.layers {
                    1 => "the layer".to_string(),
                    n => format!("{n} layers"),
                };
                ui.label(egui::RichText::new(format!("Drawing on {layers}…")).weak());
            } else if p.hunt.is_some() {
                ui.spinner();
                ui.label(egui::RichText::new("Looking for islands…").weak());
            } else if islands > 0 {
                ui.label(format!(
                    "{} Islands on {}",
                    icon::ISLAND,
                    super::plural(islands, "layer", "layers")
                ))
                    .on_hover_text(
                        "Lit areas with nothing lit below them, in red · support them or remove them with Fill and Dark",
                    );
                if ui
                    .add_enabled(down.is_some(), egui::Button::new(icon::CARET_DOWN)).named("Previous island")
                    .on_hover_text("The next layer down with islands")
                    .clicked()
                {
                    go = down;
                }
                if ui
                    .add_enabled(up.is_some(), egui::Button::new(icon::CARET_UP)).named("Next island")
                    .on_hover_text("The next layer up with islands")
                    .clicked()
                {
                    go = up;
                }
                if ui
                    .little_button("Clean tiny")
                    .on_hover_text("Remove unsupported islands up to 16 pixels across all layers (Ctrl+Z undoes)")
                    .clicked()
                {
                    clean_islands = Some(Some(16));
                }
                if ui
                    .little_button("Remove all")
                    .on_hover_text("Remove all unsupported islands across every layer (Ctrl+Z undoes)")
                    .clicked()
                {
                    clean_islands = Some(None);
                }
            } else {
                ui.label(egui::RichText::new(format!("{} No islands", icon::ISLAND)).weak());
            }
            if cups > 0 {
                ui.separator();
                ui.colored_label(
                    egui::Color32::from_rgb(77, 158, 250),
                    format!(
                        "{} {}",
                        icon::CIRCLE_DASHED,
                        super::plural(cups, "suction cup", "suction cups")
                    ),
                )
                .on_hover_text(
                    "Closed below and open toward the film · each lift pulls on it · blue rings on the plate",
                );
                if ui
                    .add_enabled(cup_down.is_some(), egui::Button::new(icon::CARET_DOWN)).named("Previous suction cup")
                    .on_hover_text("The next suction cup down")
                    .clicked()
                {
                    go = cup_down;
                }
                if ui
                    .add_enabled(cup_up.is_some(), egui::Button::new(icon::CARET_UP)).named("Next suction cup")
                    .on_hover_text("The next suction cup up")
                    .clicked()
                {
                    go = cup_up;
                }
                vent = ui.button("Vent").on_hover_text(super::VENT_HINT).clicked();
            }
            if !p.on {
                return;
            }
            ui.separator();
            for tool in PixelTool::ALL {
                ui.selectable_value(&mut p.tool, tool, format!("{} {}", tool.icon(), tool.label()))
                    .on_hover_text(tool.hint());
            }
            ui.separator();
            ui.selectable_value(&mut p.light, true, format!("{} Light", icon::SUN))
                .on_hover_text("Cure");
            ui.selectable_value(&mut p.light, false, format!("{} Dark", icon::MOON))
                .on_hover_text("Leave uncured");
            ui.separator();
            undo = ui
                .add_enabled(
                    !p.undo.is_empty(),
                    egui::Button::new(icon::ARROW_COUNTER_CLOCKWISE),
                ).named("Undo pixels")
                .on_hover_text(super::keys("Undo pixel edit (Ctrl+Z)"))
                .clicked();
            redo = ui
                .add_enabled(!p.redo.is_empty(), egui::Button::new(icon::ARROW_CLOCKWISE)).named("Redo pixels")
                .on_hover_text(super::keys("Redo pixel edit (Ctrl+Y)"))
                .clicked();
        });
        if p.on {
            ui.horizontal_wrapped(|ui| {
                if p.tool.sized() {
                    let by = ui.label("Size").id;
                    ui.add(
                        decimal_drag(&mut p.size)
                            .range(1..=999)
                            .speed(0.25)
                            .suffix(" px"),
                    )
                    .labelled_by(by)
                    .on_hover_text(format!(
                        "{:.3} mm across · [ and ] to resize",
                        p.size as f32 * pixel_mm
                    ));
                    ui.selectable_value(&mut p.square, false, icon::CIRCLE)
                        .on_hover_text("Round brush");
                    ui.selectable_value(&mut p.square, true, icon::SQUARE)
                        .on_hover_text("Square brush");
                    ui.separator();
                }
                if p.light {
                    let by = ui.label("Gray").id;
                    ui.add(decimal_slider(&mut p.gray, 17..=255).step_by(17.0))
                        .labelled_by(by)
                        .on_hover_text("Cure strength · 255 is full light · layers keep 16 levels");
                    ui.separator();
                }
                ui.label(format!("{} Also", icon::STACK))
                    .on_hover_text("Draw the same on this many layers below and above");
                let most = count.saturating_sub(1) as u32;
                ui.add(decimal_drag(&mut p.below).range(0..=most).suffix(" below"));
                ui.add(decimal_drag(&mut p.above).range(0..=most).suffix(" above"));
            });
            ui.label(
                egui::RichText::new(format!(
                    "{} · right-drag: pan · scroll: zoom · Esc: cancel stroke",
                    p.tool.hint()
                ))
                .weak()
                .small(),
            );
        }
        if undo {
            self.undo_pixels();
        }
        if redo {
            self.redo_pixels();
        }
        if let Some(layer) = go {
            self.preview_index = layer;
        }
        if vent {
            self.vent_cups();
        }
        if let Some(max_px) = clean_islands {
            self.erase_islands_job(max_px);
        }
    }

    /// Removes unsupported islands across all layers in the background.
    fn erase_islands_job(&mut self, max_area_px: Option<u32>) {
        if self.pixels.drawing.is_some() {
            return;
        }
        let Some(slice) = self.slice.clone() else {
            return;
        };
        let layers = slice
            .layers
            .iter()
            .filter(|l| {
                l.islands
                    .iter()
                    .any(|isl| max_area_px.is_none_or(|m| isl.area_px <= m))
            })
            .count();
        if layers == 0 {
            self.status = "No matching islands to remove".into();
            return;
        }
        let machine = self.layer_machine();
        self.pixels.changes += 1;
        let worker =
            std::thread::spawn(move || layer_edit::erase_islands(&slice, machine, max_area_px));
        self.pixels.drawing = Some(Drawing { worker, layers });
    }

    /// Look for islands on the layers, away from the window: layers from a
    /// print file come without them.
    pub(super) fn hunt_islands(&mut self) {
        if let Some(old) = self.pixels.hunt.take() {
            old.cancel.store(true, Ordering::Relaxed);
        }
        let Some(slice) = self.slice.clone() else {
            return;
        };
        let machine = self.layer_machine();
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&cancel);
        let worker = std::thread::spawn(move || layer_edit::find_islands(&slice, machine, &stop));
        self.pixels.hunt = Some(IslandHunt {
            changes: self.pixels.changes,
            cancel,
            worker,
        });
    }

    /// Give the layers the islands found, once the search is done; look
    /// again if the pixels changed meanwhile.
    pub(super) fn poll_islands(&mut self, ctx: &egui::Context) {
        let Some(hunt) = &self.pixels.hunt else {
            return;
        };
        if !hunt.worker.is_finished() {
            ctx.request_repaint_after(std::time::Duration::from_millis(200));
            return;
        }
        let Some(hunt) = self.pixels.hunt.take() else {
            return;
        };
        let Ok(Ok(found)) = hunt.worker.join() else {
            return;
        };
        if hunt.changes != self.pixels.changes {
            self.hunt_islands();
            return;
        }
        let Some(shared) = self.slice.as_mut() else {
            return;
        };
        let slice = Arc::make_mut(shared);
        if found.len() != slice.layers.len() {
            return;
        }
        for (layer, islands) in slice.layers.iter_mut().zip(found) {
            layer.islands = islands;
        }
        self.preview_plate = None;
        self.preview_stamp = None;
        ctx.request_repaint();
    }

    /// Draw with the pointer on the layer shown. True when the picture
    /// changed and wants drawing again.
    pub(super) fn pixel_input(
        &mut self,
        ui: &egui::Ui,
        response: &egui::Response,
        view: LayerView,
    ) -> bool {
        use egui::PointerButton::Primary;
        if self.pixels.drawing.is_some() {
            if response.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Progress);
            }
            return false;
        }
        let brush = self.pixels.brush(view.aspect);
        let tool = self.pixels.tool;
        let layer = self.preview_index;
        let mut repaint = false;
        // The layer changed under a stroke: it ends on its own layer.
        if self
            .pixels
            .stroke
            .as_ref()
            .is_some_and(|s| s.layer != layer)
        {
            self.end_stroke(brush);
            repaint = true;
        }
        if response.drag_started_by(Primary)
            && let Some(origin) = ui
                .input(|i| i.pointer.press_origin())
                .or(response.interact_pointer_pos())
        {
            let at = view.source(origin);
            let mut live = Live {
                layer,
                marks: Vec::new(),
                start: at,
                last: at,
            };
            if tool == PixelTool::Brush {
                let mark = Mark::Dab(at);
                repaint |= self.paint_shown(brush, mark);
                live.marks.push(mark);
            }
            self.pixels.stroke = Some(live);
        }
        if response.dragged_by(Primary)
            && let Some(pos) = response.interact_pointer_pos()
            && let Some(mut live) = self.pixels.stroke.take()
        {
            let at = view.source(pos);
            if tool == PixelTool::Brush && at != live.last {
                let mark = Mark::Line(live.last, at);
                repaint |= self.paint_shown(brush, mark);
                live.marks.push(mark);
            }
            live.last = at;
            self.pixels.stroke = Some(live);
        }
        let released = response.drag_stopped_by(Primary)
            || (self.pixels.stroke.is_some() && !ui.input(|i| i.pointer.primary_down()));
        if released && self.pixels.stroke.is_some() {
            self.end_stroke(brush);
            repaint = true;
        }
        if response.clicked_by(Primary)
            && let Some(pos) = response.interact_pointer_pos()
        {
            let at = view.source(pos);
            let mark = match tool {
                PixelTool::Brush | PixelTool::Line => Mark::Dab(at),
                PixelTool::Box => Mark::Box(pixel_of(at), pixel_of(at)),
                PixelTool::Fill => Mark::Fill(pixel_of(at)),
            };
            // A fill can cover the whole screen: the layer shows it once
            // it is done.
            if tool != PixelTool::Fill {
                self.paint_shown(brush, mark);
            }
            self.commit_marks(layer, brush, vec![mark]);
            repaint = true;
        }
        if repaint {
            ui.ctx().request_repaint();
        }
        repaint
    }

    /// Lay a mark on the layer shown, for the eye; the stroke's end puts
    /// it in the layer itself.
    fn paint_shown(&mut self, brush: Brush, mark: Mark) -> bool {
        let Some(plate) = self.preview_plate.as_mut() else {
            return false;
        };
        layer_edit::Canvas::plate(&mut plate.gray, plate.width, plate.height).draw(brush, mark)
    }

    /// Finish the stroke being drawn and keep it.
    fn end_stroke(&mut self, brush: Brush) {
        let Some(mut live) = self.pixels.stroke.take() else {
            return;
        };
        let last = match self.pixels.tool {
            PixelTool::Brush => None,
            PixelTool::Line => Some(Mark::Line(live.start, live.last)),
            PixelTool::Box => Some(Mark::Box(pixel_of(live.start), pixel_of(live.last))),
            PixelTool::Fill => Some(Mark::Fill(pixel_of(live.start))),
        };
        live.marks.extend(last);
        self.commit_marks(live.layer, brush, live.marks);
    }

    /// Put `marks` in the layers round `layer` that the editor covers,
    /// away from the window; the layer shows them drawn meanwhile.
    fn commit_marks(&mut self, layer: usize, brush: Brush, marks: Vec<Mark>) {
        let Some(slice) = self.slice.clone() else {
            return;
        };
        let count = slice.layers.len();
        if marks.is_empty() || count == 0 || layer >= count {
            self.preview_plate = None;
            self.preview_stamp = None;
            return;
        }
        let machine = self.layer_machine();
        let (below, above) = (self.pixels.below as usize, self.pixels.above as usize);
        let range = layer.saturating_sub(below)..=(layer + above).min(count - 1);
        let layers = range.end() - range.start() + 1;
        // A search for islands under way looks again afterwards.
        self.pixels.changes += 1;
        let worker =
            std::thread::spawn(move || layer_edit::redraw(&slice, machine, range, brush, &marks));
        self.pixels.drawing = Some(Drawing { worker, layers });
    }

    /// Put the marks into the layers once they are worked out.
    pub(super) fn poll_drawing(&mut self, ctx: &egui::Context) {
        let Some(drawing) = &self.pixels.drawing else {
            return;
        };
        if !drawing.worker.is_finished() {
            ctx.request_repaint_after(std::time::Duration::from_millis(30));
            return;
        }
        let Some(drawing) = self.pixels.drawing.take() else {
            return;
        };
        let result = drawing
            .worker
            .join()
            .unwrap_or_else(|_| Err("drawing stopped unexpectedly".into()));
        // The layer shows what it keeps.
        self.preview_plate = None;
        self.preview_stamp = None;
        ctx.request_repaint();
        let redrawn = match result {
            Ok(Some(redrawn)) => redrawn,
            Ok(None) => {
                self.status = "No pixels changed".into();
                return;
            }
            Err(err) => {
                self.status = format!("Could not draw on the layers: {err}");
                return;
            }
        };
        let machine = self.layer_machine();
        let Some(shared) = self.slice.as_mut() else {
            return;
        };
        let edit = layer_edit::apply(Arc::make_mut(shared), machine, redrawn);
        let lit = edit.lit.unsigned_abs() as usize;
        let count = crate::cli::grouped(lit);
        let noun = if lit == 1 { "pixel" } else { "pixels" };
        let what = match edit.lit.signum() {
            1 => format!("Lit {count} {noun}"),
            -1 => format!("Darkened {count} {noun}"),
            _ => "Changed pixels".to_string(),
        };
        self.status = format!("{what} on {}", layers_text(&edit.drawn));
        self.pixels.remember(edit);
        self.after_pixel_change();
    }

    /// The print's weight and lifts follow the layers' new lit area.
    fn after_pixel_change(&mut self) {
        if let Some(shared) = self.slice.as_mut() {
            let slice = Arc::make_mut(shared);
            if self.settings.dynamic_lift {
                slice::apply_dynamic_lift(&mut slice.layers, &self.settings);
                slice.seconds = crate::open::estimate_seconds(slice, &self.settings);
            }
            slice.weight_g = slice.cured_ml * self.settings.density_g_ml;
        }
        self.preview_plate = None;
        self.preview_stamp = None;
    }

    /// Put back the last pixel edit. False when there is none to put back.
    pub(super) fn undo_pixels(&mut self) -> bool {
        self.swap_pixels(true)
    }

    /// Do the last pixel edit put back again. False when there is none.
    pub(super) fn redo_pixels(&mut self) -> bool {
        self.swap_pixels(false)
    }

    fn swap_pixels(&mut self, undo: bool) -> bool {
        if self.pixels.drawing.is_some() {
            self.status = "Still drawing · try again in a moment".into();
            return true;
        }
        self.pixels.stroke = None;
        let from = if undo {
            &mut self.pixels.undo
        } else {
            &mut self.pixels.redo
        };
        let Some(mut edit) = from.pop() else {
            return false;
        };
        let Some(shared) = self.slice.as_mut() else {
            self.pixels.forget();
            return false;
        };
        edit.swap(Arc::make_mut(shared));
        self.pixels.changes += 1;
        self.status = format!(
            "{} pixel edit on {}",
            if undo { "Undid" } else { "Redid" },
            layers_text(&edit.drawn)
        );
        if undo {
            self.pixels.redo.push(edit);
        } else {
            self.pixels.undo.push(edit);
        }
        self.after_pixel_change();
        true
    }

    /// The brush under the pointer, and the line or box being dragged,
    /// over the layer.
    pub(super) fn pixel_overlay(&self, ui: &egui::Ui, response: &egui::Response, view: LayerView) {
        let brush = self.pixels.brush(view.aspect);
        let painter = ui.painter_at(view.rect);
        let color = egui::Color32::from_rgb(255, 170, 40);
        let stroke = egui::Stroke::new(1.5, color);
        // Points across one printer pixel.
        let px = view.zoom / view.ppp.max(1e-3);
        let pixel_box = |a: [i32; 2], b: [i32; 2]| {
            egui::Rect::from_min_max(
                view.screen([a[0].min(b[0]) as f32, a[1].min(b[1]) as f32]),
                view.screen([a[0].max(b[0]) as f32 + 1.0, a[1].max(b[1]) as f32 + 1.0]),
            )
        };
        if let Some(live) = &self.pixels.stroke {
            match self.pixels.tool {
                PixelTool::Line => {
                    let width = (brush.size as f32 * px).max(1.5);
                    painter.line_segment(
                        [
                            view.screen(brush.snap(live.start)),
                            view.screen(brush.snap(live.last)),
                        ],
                        egui::Stroke::new(width, color.gamma_multiply(0.5)),
                    );
                }
                PixelTool::Box => {
                    let rect = pixel_box(pixel_of(live.start), pixel_of(live.last));
                    painter.rect_filled(rect, 0.0, color.gamma_multiply(0.2));
                    painter.rect_stroke(rect, 0.0, stroke, egui::StrokeKind::Middle);
                }
                _ => {}
            }
        }
        let Some(pos) = response.hover_pos() else {
            return;
        };
        let panning = ui.input(|i| i.pointer.secondary_down() || i.pointer.middle_down());
        if !panning {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
        }
        let at = view.source(pos);
        match self.pixels.tool {
            PixelTool::Brush | PixelTool::Line => {
                let c = brush.snap(at);
                let (rx, ry) = (brush.size as f32 * 0.5, brush.rows() as f32 * 0.5);
                let rect = egui::Rect::from_min_max(
                    view.screen([c[0] - rx, c[1] - ry]),
                    view.screen([c[0] + rx, c[1] + ry]),
                );
                if brush.square {
                    painter.rect_stroke(rect, 0.0, stroke, egui::StrokeKind::Middle);
                } else {
                    painter.add(egui::Shape::ellipse_stroke(
                        rect.center(),
                        rect.size() * 0.5,
                        stroke,
                    ));
                }
            }
            PixelTool::Box | PixelTool::Fill => {
                // The pixel the click lands on, once pixels are big enough
                // to tell apart.
                if px >= 4.0 {
                    let p = pixel_of(at);
                    painter.rect_stroke(pixel_box(p, p), 0.0, stroke, egui::StrokeKind::Middle);
                }
            }
        }
    }
}
