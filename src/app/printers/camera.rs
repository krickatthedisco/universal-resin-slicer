//! A printer's camera, in a window of its own.

use super::*;
use crate::remote::Snapshot;
use crate::remote::camera::{Frame, Seeing, Viewer};

/// A printer's own camera is started only once the print is this many
/// layers in: printers asked to stream during the first layers can stop
/// streaming until they are restarted.
const HOLD_LAYERS: u32 = 3;

/// A printer's camera window.
pub(super) struct CameraView {
    pub(super) printer: String,
    pub(super) embedded: bool,
    stage: Stage,
    texture: Option<egui::TextureHandle>,
    /// The newest picture, to save.
    picture: Option<Frame>,
    note: Option<String>,
    /// How tall the words and buttons under the picture were last time,
    /// to leave room for them.
    footer: f32,
}

enum Stage {
    /// To be started at the next look.
    Starting,
    /// Waiting for the print to get past its first layers.
    Holding,
    /// The printer was asked to turn its camera on.
    Asking,
    Showing(Viewer),
    /// No camera to watch, for this reason.
    Refused(String),
}

impl CameraView {
    pub(super) fn new(printer: &str) -> Self {
        CameraView {
            printer: printer.to_string(),
            embedded: false,
            stage: Stage::Starting,
            texture: None,
            picture: None,
            note: None,
            footer: 60.0,
        }
    }

    pub(super) fn new_embedded(printer: &str) -> Self {
        let mut v = Self::new(printer);
        v.embedded = true;
        v
    }

    /// The window's id, to bring it to the front.
    fn id(&self) -> egui::Id {
        egui::Id::unique(("amber_camera", &self.printer))
    }

    /// Can be started again: nothing is on its way.
    fn idle(&self) -> bool {
        match &self.stage {
            Stage::Refused(_) => true,
            Stage::Showing(viewer) => viewer.finished(),
            _ => false,
        }
    }

    /// Ends the stream, telling the printer when it was asked to start one.
    fn close(&mut self, printers: &Printers) {
        if matches!(self.stage, Stage::Asking)
            && let Some(watch) = printers.watch(&self.printer)
        {
            watch.order(Order::CameraOff);
        }
        if let Stage::Showing(viewer) = &self.stage {
            viewer.stop();
        }
        self.stage = Stage::Refused(String::new());
    }
}

/// The print is on its first layers, when the stream should not start.
fn first_layers(s: &Snapshot) -> bool {
    s.state.active() && s.layer.is_some_and(|(at, _)| at < HOLD_LAYERS)
}

/// Starts a view: the camera set for the printer, or the printer's own,
/// unless the print is on its first layers and not `anyway`.
fn begin(printers: &Printers, view: &mut CameraView, ctx: &egui::Context, anyway: bool) {
    view.note = None;
    let Some(printer) = printers.saved.iter().find(|p| p.name == view.printer) else {
        view.stage = Stage::Refused("Printer no longer saved".into());
        return;
    };
    let wake = {
        let ctx = ctx.clone();
        move || ctx.request_repaint()
    };
    let own = printer.camera.trim();
    if !own.is_empty() {
        view.stage = Stage::Showing(Viewer::start(own, wake, None));
        return;
    }
    let Some(watch) = printers.watch(&printer.name) else {
        view.stage = Stage::Refused("Printer not being watched".into());
        return;
    };
    if !anyway && first_layers(&watch.seen().snapshot) {
        view.stage = Stage::Holding;
        return;
    }
    // An answer to an earlier ask is out of date.
    let _ = watch.take_camera();
    watch.order(Order::Camera);
    view.stage = Stage::Asking;
}

/// Moves a view along: answers, the end of the first layers, pictures.
fn tend(printers: &Printers, view: &mut CameraView, ctx: &egui::Context) {
    match &view.stage {
        Stage::Starting => begin(printers, view, ctx, false),
        Stage::Holding => {
            let past = printers
                .watch(&view.printer)
                .is_none_or(|w| !first_layers(&w.seen().snapshot));
            if past {
                begin(printers, view, ctx, false);
            }
        }
        Stage::Asking => {
            let Some(watch) = printers.watch(&view.printer) else {
                view.stage = Stage::Refused("Printer no longer saved".into());
                return;
            };
            match watch.take_camera() {
                Some(Ok(url)) => {
                    let orders = watch.orders();
                    let ctx = ctx.clone();
                    // Once the stream is over, the printer can stop
                    // keeping the camera on.
                    let on_end: Box<dyn FnOnce() + Send> = Box::new(move || {
                        let _ = orders.send(Order::CameraOff);
                    });
                    view.stage = Stage::Showing(Viewer::start(
                        &url,
                        move || ctx.request_repaint(),
                        Some(on_end),
                    ));
                }
                Some(Err(why)) => view.stage = Stage::Refused(why),
                None => {}
            }
        }
        Stage::Showing(viewer) => {
            if let Some(frame) = viewer.take_frame() {
                let image = egui::ColorImage::from_rgba_unmultiplied(
                    [frame.width, frame.height],
                    &frame.rgba,
                );
                match &mut view.texture {
                    Some(texture) => texture.set(image, egui::TextureOptions::LINEAR),
                    None => {
                        view.texture = Some(ctx.load_texture(
                            format!("camera-{}", view.printer),
                            image,
                            egui::TextureOptions::LINEAR,
                        ));
                    }
                }
                view.picture = Some(frame);
            }
        }
        Stage::Refused(_) => {}
    }
}

/// What the window can be asked to do.
enum Ask {
    Again,
    Anyway,
    Save,
}

impl AmberApp {
    /// Renders a printer's live camera stream directly inside the Device dashboard.
    pub(super) fn inline_camera_panel(&mut self, ui: &mut egui::Ui, name: &str) {
        let ctx = ui.ctx().clone();
        let weak = ui.visuals().weak_text_color();
        let warn = ui.visuals().warn_fg_color;
        let bad = ui.visuals().error_fg_color;

        let idx = self.printers.cameras.iter().position(|v| v.printer == name);
        let Some(idx) = idx else {
            let w = ui.available_width().max(200.0);
            let h = (w * 9.0 / 16.0).clamp(140.0, 260.0);
            let (rect, _) = ui.allocate_exact_size(egui::vec2(w, h), egui::Sense::hover());
            ui.painter()
                .rect_filled(rect, 6.0, ui.visuals().extreme_bg_color);
            ui.painter().text(
                rect.center() - egui::vec2(0.0, 12.0),
                egui::Align2::CENTER_CENTER,
                icon::VIDEO_CAMERA,
                egui::FontId::proportional(32.0),
                weak,
            );
            ui.painter().text(
                rect.center() + egui::vec2(0.0, 18.0),
                egui::Align2::CENTER_CENTER,
                "Camera disconnected",
                egui::FontId::proportional(13.0),
                weak,
            );
            ui.add_space(6.0);
            if ui
                .button(format!("{}  Connect camera", icon::VIDEO_CAMERA))
                .clicked()
            {
                self.printers.cameras.push(CameraView::new_embedded(name));
            }
            return;
        };

        let mut views = std::mem::take(&mut self.printers.cameras);
        let mut disconnect = false;
        let mut pop_out = false;
        let mut ask = None;

        if let Some(view) = views.get_mut(idx) {
            let w = ui.available_width().max(200.0);
            let size = view
                .texture
                .as_ref()
                .map_or(egui::vec2(16.0, 9.0), |t| t.resolution_vec2());
            let aspect = (size.y / size.x.max(1.0)).clamp(0.4, 0.85);
            let shown = egui::vec2(w, (w * aspect).clamp(140.0, 320.0));
            match &view.texture {
                Some(texture) => {
                    ui.add(
                        egui::Image::new((texture.id(), shown))
                            .corner_radius(6.0)
                            .sense(egui::Sense::hover()),
                    );
                }
                None => {
                    let (rect, _) = ui.allocate_exact_size(shown, egui::Sense::hover());
                    ui.painter()
                        .rect_filled(rect, 6.0, ui.visuals().extreme_bg_color);
                    ui.painter().text(
                        rect.center(),
                        egui::Align2::CENTER_CENTER,
                        icon::VIDEO_CAMERA,
                        egui::FontId::proportional(32.0),
                        weak,
                    );
                }
            }
            ui.add_space(4.0);
            match &view.stage {
                Stage::Starting => {
                    busy(ui, "Starting camera…");
                }
                Stage::Holding => {
                    ui.colored_label(warn, format!("Camera waiting until layer {HOLD_LAYERS}"));
                    if ui.small_button("Start now").clicked() {
                        ask = Some(Ask::Anyway);
                    }
                }
                Stage::Asking => {
                    busy(ui, "Requesting stream from printer…");
                }
                Stage::Refused(why) => {
                    ui.colored_label(bad, why);
                }
                Stage::Showing(viewer) => {
                    let winfo = viewer.watching();
                    match &winfo.seeing {
                        Seeing::Connecting => busy(ui, "Connecting…"),
                        Seeing::Playing => {
                            let mut words = Vec::new();
                            if let Some(way) = winfo.way {
                                words.push(way.to_string());
                            }
                            if let Some((wide, high)) = winfo.size {
                                words.push(format!("{wide} × {high}"));
                            }
                            if winfo.fps > 0.0 {
                                words.push(format!("{:.0} fps", winfo.fps));
                            }
                            ui.label(egui::RichText::new(words.join(" · ")).color(weak));
                        }
                        Seeing::Retrying(why) => busy(ui, egui::RichText::new(why).color(warn)),
                        Seeing::Failed(why) => {
                            ui.colored_label(bad, why);
                        }
                        Seeing::Stopped => {
                            ui.weak("Camera stopped");
                        }
                    }
                }
            }
            if let Some(note) = &view.note {
                ui.weak(note);
            }
            ui.horizontal_wrapped(|ui| {
                if view.picture.is_some()
                    && ui
                        .small_button(format!("{}  Snapshot", icon::CAMERA))
                        .clicked()
                {
                    ask = Some(Ask::Save);
                }
                if view.idle()
                    && ui
                        .small_button(format!("{}  Reconnect", icon::ARROWS_CLOCKWISE))
                        .clicked()
                {
                    ask = Some(Ask::Again);
                }
                if view.embedded
                    && ui
                        .small_button(format!("{}  Pop out", icon::ARROW_SQUARE_OUT))
                        .clicked()
                {
                    pop_out = true;
                }
                if ui
                    .small_button(format!("{}  Disconnect", icon::X))
                    .clicked()
                {
                    disconnect = true;
                }
            });
            if crate::files::ready(&picture_ask(view)) {
                ask = Some(Ask::Save);
            }
            match ask {
                Some(Ask::Again) => begin(&self.printers, view, &ctx, false),
                Some(Ask::Anyway) => begin(&self.printers, view, &ctx, true),
                Some(Ask::Save) => save_picture(view),
                None => {}
            }
            if pop_out {
                view.embedded = false;
                self.printers.raise = Some(view.id());
            }
            if disconnect {
                view.close(&self.printers);
            }
        }
        if disconnect && idx < views.len() {
            views.remove(idx);
        }
        self.printers.cameras = views;
    }

    /// Opens a printer's camera window, or brings it to the front.
    pub(super) fn open_camera(&mut self, name: &str) {
        if let Some(view) = self.printers.cameras.iter_mut().find(|v| v.printer == name) {
            self.printers.raise = Some(view.id());
            if view.idle() {
                view.stage = Stage::Starting;
            }
            return;
        }
        self.printers.cameras.push(CameraView::new(name));
    }

    /// The camera windows.
    pub(in crate::app) fn show_cameras(&mut self, ctx: &egui::Context) {
        if let Some(id) = self.printers.raise.take() {
            ctx.move_to_top(egui::LayerId::new(egui::Order::Middle, id));
        }
        if self.printers.cameras.is_empty() {
            return;
        }
        let mut views = std::mem::take(&mut self.printers.cameras);
        // A printer that is forgotten takes its camera with it.
        views.retain_mut(|view| {
            let saved = self.printers.saved.iter().any(|p| p.name == view.printer);
            if !saved {
                view.close(&self.printers);
            }
            saved
        });
        for view in &mut views {
            tend(&self.printers, view, ctx);
        }
        views.retain_mut(|view| {
            if view.embedded {
                return true;
            }
            let (open, mut ask) = camera_window(&self.printers, view, ctx);
            if crate::files::ready(&picture_ask(view)) {
                ask = Some(Ask::Save);
            }
            match ask {
                Some(Ask::Again) => begin(&self.printers, view, ctx, false),
                Some(Ask::Anyway) => begin(&self.printers, view, ctx, true),
                Some(Ask::Save) => save_picture(view),
                None => {}
            }
            if !open {
                view.close(&self.printers);
            }
            open
        });
        self.printers.cameras = views;
    }

    /// Ends every stream, waiting up to `wait` for the cameras to be told.
    pub(in crate::app) fn close_cameras(&mut self, wait: Duration) {
        let end = Instant::now() + wait;
        let mut views = std::mem::take(&mut self.printers.cameras);
        for view in &mut views {
            view.close(&self.printers);
        }
        for view in &mut views {
            if let Stage::Showing(viewer) = &mut view.stage {
                viewer.stop_and_wait(end.saturating_duration_since(Instant::now()));
            }
        }
    }
}

/// Draws a camera window; says whether it is still open and what was
/// asked of it.
fn camera_window(
    printers: &Printers,
    view: &mut CameraView,
    ctx: &egui::Context,
) -> (bool, Option<Ask>) {
    let mut open = true;
    let mut ask = None;
    egui::Window::new(format!("{}  {}", icon::VIDEO_CAMERA, view.printer))
        .id(view.id())
        .open(&mut open)
        .collapsible(true)
        .resizable(true)
        .default_width(520.0)
        .default_height(420.0)
        .show(ctx, |ui| {
            let weak = ui.visuals().weak_text_color();
            let warn = ui.visuals().warn_fg_color;
            let bad = ui.visuals().error_fg_color;
            // The picture, as big as the window lets it be.
            let gap = ui.spacing().item_spacing.y + 4.0;
            let room = (ui.available_size() - egui::vec2(0.0, view.footer + gap))
                .max(egui::vec2(64.0, 48.0));
            let size = view
                .texture
                .as_ref()
                .map_or(egui::vec2(16.0, 9.0), |t| t.resolution_vec2());
            let k = (room.x / size.x).min(room.y / size.y);
            let shown = size * k;
            ui.vertical_centered(|ui| match &view.texture {
                Some(texture) => {
                    ui.add(
                        egui::Image::new((texture.id(), shown))
                            .corner_radius(4.0)
                            .sense(egui::Sense::hover()),
                    );
                }
                None => {
                    let (rect, _) = ui.allocate_exact_size(shown, egui::Sense::hover());
                    ui.painter().rect_filled(rect, 4.0, ui.visuals().extreme_bg_color);
                    ui.painter().text(
                        rect.center(),
                        egui::Align2::CENTER_CENTER,
                        icon::VIDEO_CAMERA,
                        egui::FontId::proportional(36.0),
                        weak,
                    );
                }
            });
            ui.add_space(4.0);
            let footer = ui.vertical(|ui| {
            // How it is going.
            let name = &view.printer;
            match &view.stage {
                Stage::Starting => {
                    ui.spinner();
                }
                Stage::Holding => {
                    let layer = printers
                        .watch(name)
                        .and_then(|w| w.seen().snapshot.layer)
                        .map_or(0, |(at, _)| at);
                    ui.colored_label(
                        warn,
                        format!(
                            "{name} on layer {layer} · camera starts at layer {HOLD_LAYERS}\nStreaming during the first layers can stall the camera until a restart"
                        ),
                    );
                    if ui.button("Start now").clicked() {
                        ask = Some(Ask::Anyway);
                    }
                }
                Stage::Asking => {
                    let working = printers.watch(name).and_then(|w| w.seen().working);
                    busy(
                        ui,
                        match working {
                            Some(w) if !w.starts_with("Turning the camera") => {
                                format!("Waiting for {name}: {w}")
                            }
                            _ => format!("Turning on the camera of {name}…"),
                        },
                    );
                }
                Stage::Refused(why) => {
                    ui.colored_label(bad, why);
                    if ui.button(format!("{}  Try again", icon::ARROWS_CLOCKWISE)).clicked() {
                        ask = Some(Ask::Again);
                    }
                }
                Stage::Showing(viewer) => {
                    let w = viewer.watching();
                    let tally = format!(
                        "{} frames shown · {} skipped",
                        w.shown, w.skipped
                    );
                    match &w.seeing {
                        Seeing::Connecting => busy(ui, "Connecting…"),
                        Seeing::Playing => {
                            let mut words = Vec::new();
                            if let Some(way) = w.way {
                                words.push(way.to_string());
                            }
                            if let Some((wide, high)) = w.size {
                                words.push(format!("{wide} × {high}"));
                            }
                            if w.fps > 0.0 {
                                words.push(format!("{:.0} fps", w.fps));
                            }
                            ui.label(egui::RichText::new(words.join(" · ")).color(weak))
                                .on_hover_text(tally);
                        }
                        Seeing::Retrying(why) => busy(ui, egui::RichText::new(why).color(warn)),
                        Seeing::Failed(why) => {
                            ui.colored_label(bad, why);
                        }
                        Seeing::Stopped => {
                            ui.label("Camera stopped");
                        }
                    }
                    if matches!(w.seeing, Seeing::Failed(_) | Seeing::Stopped)
                        && ui
                            .add_enabled(
                                viewer.finished(),
                                egui::Button::new(format!("{}  Try again", icon::ARROWS_CLOCKWISE)),
                            )
                            .clicked()
                    {
                        ask = Some(Ask::Again);
                    }
                }
            }
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(
                        view.picture.is_some(),
                        egui::Button::new(format!("{}  Save picture", icon::IMAGE)),
                    )
                    .on_hover_text("Current frame as PNG")
                    .clicked()
                {
                    ask = Some(Ask::Save);
                }
                if let Stage::Showing(viewer) = &view.stage
                    && ui
                        .button(format!("{}  Copy address", icon::COPY))
                        .on_hover_text("Stream address, for a video player")
                        .clicked()
                {
                    ui.ctx().copy_text(viewer.url.clone());
                    view.note = Some("Address copied".into());
                }
            });
            if let Some(note) = &view.note {
                ui.add(egui::Label::new(egui::RichText::new(note).color(weak)).wrap());
            }
            });
            view.footer = footer.response.rect.height();
        });
    (open, ask)
}

/// A spinner and what is being waited for, wrapped to the window rather
/// than widening it.
fn busy(ui: &mut egui::Ui, text: impl Into<egui::WidgetText>) {
    ui.horizontal_top(|ui| {
        ui.spinner();
        ui.add(egui::Label::new(text).wrap());
    });
}

fn picture_ask(view: &CameraView) -> crate::files::Ask {
    crate::files::Ask::CameraPicture(view.printer.clone())
}

fn save_picture(view: &mut CameraView) {
    let Some(frame) = &view.picture else {
        return;
    };
    let Some(path) = crate::files::FileDialog::new(picture_ask(view))
        .set_file_name(format!("{} camera.png", view.printer))
        .add_filter("PNG", &["png"])
        .save_file()
    else {
        return;
    };
    view.note = Some(
        match write_png(&path, frame.width as u32, frame.height as u32, &frame.rgba) {
            Ok(()) => format!("Saved {}", path.display()),
            Err(err) => format!("Could not save the picture: {err}"),
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::tests::{here, sdcp3_printer};

    fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
        let end = Instant::now() + Duration::from_secs(20);
        while !done() {
            assert!(Instant::now() < end, "gave up waiting for {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The Printers window's state, watching one stand-in SDCP 3 printer.
    fn printers(port: u16) -> Printers {
        let mut printer = Printer::new("Saturn", Kind::Sdcp3, &here(port));
        printer.id = "BOARD3".into();
        let mut printers = Printers {
            loaded: true,
            saved: vec![printer],
            ..Printers::default()
        };
        printers.sync(&egui::Context::default());
        printers
    }

    fn layer(printers: &Printers) -> Option<u32> {
        printers
            .watch("Saturn")?
            .seen()
            .snapshot
            .layer
            .map(|(at, _)| at)
    }

    #[test]
    fn the_printers_camera_is_asked_for_shown_and_turned_off() {
        let (port, _, board) = sdcp3_printer();
        let printers = printers(port);
        let ctx = egui::Context::default();
        let mut view = CameraView::new("Saturn");
        tend(&printers, &mut view, &ctx);
        assert!(matches!(view.stage, Stage::Asking));
        wait_for("the camera's address", || {
            tend(&printers, &mut view, &ctx);
            matches!(view.stage, Stage::Showing(_))
        });
        let Stage::Showing(viewer) = &view.stage else {
            unreachable!()
        };
        assert_eq!(viewer.url, "rtsp://127.0.0.1:554/video");
        // Closing the window ends the stream, and the printer is told.
        view.close(&printers);
        wait_for("the camera off", || board.lock().unwrap().camera == [1, 0]);
        assert!(view.idle());
    }

    #[test]
    fn a_window_closed_while_asking_still_turns_the_camera_off() {
        let (port, _, board) = sdcp3_printer();
        let printers = printers(port);
        let mut view = CameraView::new("Saturn");
        tend(&printers, &mut view, &egui::Context::default());
        assert!(matches!(view.stage, Stage::Asking));
        view.close(&printers);
        wait_for("on, then off", || board.lock().unwrap().camera == [1, 0]);
    }

    #[test]
    fn the_camera_waits_for_the_first_layers() {
        let (port, _, board) = sdcp3_printer();
        {
            let mut b = board.lock().unwrap();
            b.status = 3;
            b.layer = 1;
            b.file = "ring.goo".into();
        }
        let printers = printers(port);
        let ctx = egui::Context::default();
        wait_for("printing", || layer(&printers) == Some(1));
        let mut view = CameraView::new("Saturn");
        tend(&printers, &mut view, &ctx);
        assert!(matches!(view.stage, Stage::Holding));
        tend(&printers, &mut view, &ctx);
        assert!(matches!(view.stage, Stage::Holding));
        assert!(board.lock().unwrap().camera.is_empty());
        // Asked to start now, it does.
        let mut now = CameraView::new("Saturn");
        begin(&printers, &mut now, &ctx, true);
        assert!(matches!(now.stage, Stage::Asking));
        now.close(&printers);
        wait_for("on, then off", || board.lock().unwrap().camera == [1, 0]);
        // Past the first layers, the waiting one starts by itself.
        board.lock().unwrap().layer = 5;
        wait_for("layer 5", || layer(&printers) == Some(5));
        tend(&printers, &mut view, &ctx);
        assert!(matches!(view.stage, Stage::Asking));
        view.close(&printers);
    }

    #[test]
    fn a_camera_set_for_the_printer_is_watched_without_asking_it() {
        let (port, _, board) = sdcp3_printer();
        let mut printers = printers(port);
        printers.saved[0].camera = "rtsp://127.0.0.1:9/live".into();
        let mut view = CameraView::new("Saturn");
        tend(&printers, &mut view, &egui::Context::default());
        let Stage::Showing(viewer) = &view.stage else {
            panic!("not showing");
        };
        assert_eq!(viewer.url, "rtsp://127.0.0.1:9/live");
        view.close(&printers);
        std::thread::sleep(Duration::from_millis(300));
        assert!(board.lock().unwrap().camera.is_empty());
    }

    #[test]
    fn a_forgotten_printer_has_no_camera() {
        let printers = Printers {
            loaded: true,
            ..Printers::default()
        };
        let mut view = CameraView::new("Gone");
        tend(&printers, &mut view, &egui::Context::default());
        assert!(matches!(&view.stage, Stage::Refused(why) if why.contains("no longer saved")));
        assert!(view.idle());
    }
}
