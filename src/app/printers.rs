//! Printers on the network: the Printers window, the button in the top bar
//! that says how they are doing, and sending the slice to one of them.

mod camera;

use super::*;
use crate::remote::{self, Event, Found, Kind, Order, Printer, RemoteFile, State, Watch};
use egui_phosphor::regular as icon;
use std::time::{Duration, Instant};

/// A print file written for a printer, before it goes.
struct Writing {
    printer: String,
    start: bool,
    path: PathBuf,
    name: String,
    worker: std::thread::JoinHandle<std::io::Result<()>>,
}

/// The form that adds a printer or changes one.
struct Form {
    /// The name of the printer being changed; `None` adds one.
    editing: Option<String>,
    printer: Printer,
    reveal: bool,
    /// Working out what is at the address.
    finding: Option<std::thread::JoinHandle<Result<Found, String>>>,
    note: Option<String>,
}

impl Form {
    fn new(printer: Printer, editing: Option<String>) -> Self {
        Form {
            editing,
            printer,
            reveal: false,
            finding: None,
            note: None,
        }
    }
}

/// Something a printer's card asked for, done once the card is drawn.
enum Act {
    Order(String, Order),
    CancelSend(String),
    Send(String, bool),
    Edit(String),
    Remove(String),
    Files(String),
    AskStop(String),
    Camera(String),
}

#[derive(Default)]
pub(super) struct Printers {
    pub(super) open: bool,
    saved: Vec<Printer>,
    watches: Vec<Watch>,
    loaded: bool,
    scan: Option<std::thread::JoinHandle<Vec<Found>>>,
    found: Option<Vec<Found>>,
    form: Option<Form>,
    /// A stop waiting to be confirmed.
    stopping: Option<String>,
    /// A send waiting for the person to say the slice suits the printer.
    mismatch: Option<(String, bool)>,
    writing: Option<Writing>,
    /// Whose file list is open.
    files_for: Option<String>,
    /// What happened lately, oldest first: when, what, and whether it went wrong.
    log: Vec<(Instant, String, bool)>,
    note: Option<String>,
    /// Open camera windows.
    cameras: Vec<camera::CameraView>,
    /// A window to bring to the front.
    raise: Option<egui::Id>,
}

impl Printers {
    fn persist(&mut self) {
        self.note = remote::save_printers(&self.saved).err();
    }

    fn watch(&self, name: &str) -> Option<&Watch> {
        self.watches.iter().find(|w| w.printer.name == name)
    }

    /// One watch for each saved printer, started afresh when its settings
    /// change.
    fn sync(&mut self, ctx: &egui::Context) {
        if !self.loaded {
            self.saved = remote::load_saved();
            self.loaded = true;
        }
        self.watches.retain(|w| self.saved.contains(&w.printer));
        for printer in &self.saved {
            if !self.watches.iter().any(|w| w.printer == *printer) {
                let ctx = ctx.clone();
                self.watches
                    .push(Watch::start(printer.clone(), move || ctx.request_repaint()));
            }
        }
    }

    /// The first saved printer that files can be sent to.
    pub(super) fn can_take_files(&self) -> Option<&str> {
        self.saved
            .iter()
            .find(|p| p.kind.can().send)
            .map(|p| p.name.as_str())
    }

    fn remember(&mut self, what: String, bad: bool) {
        self.log.push((Instant::now(), what, bad));
        if self.log.len() > 40 {
            self.log.remove(0);
        }
    }

    /// The printer a printing machine is likely to be, from what it calls
    /// itself: "ELEGOO Saturn 4 Ultra 16K", or "Saturn 3 Ultra" for the one
    /// catalog printer that is that name and a resolution ("12K").
    fn guess_machine(words: &[&str]) -> Option<&'static str> {
        let plain = |s: &str| -> String {
            s.chars()
                .filter(char::is_ascii_alphanumeric)
                .collect::<String>()
                .to_ascii_lowercase()
        };
        // The catalog's name without the maker in front.
        let bare = |p: &catalog::PrinterProfile| -> String {
            let name = plain(p.name);
            match name.strip_prefix(&plain(p.vendor)) {
                Some(rest) => rest.to_string(),
                None => name,
            }
        };
        let resolution = |rest: &str| {
            rest.strip_suffix('k').is_some_and(|n| {
                !n.is_empty() && n.len() <= 2 && n.bytes().all(|b| b.is_ascii_digit())
            })
        };
        for word in words.iter().map(|w| plain(w)).filter(|w| w.len() >= 5) {
            let mine = |p: &catalog::PrinterProfile| -> String {
                match word.strip_prefix(&plain(p.vendor)) {
                    Some(rest) if !rest.is_empty() => rest.to_string(),
                    _ => word.clone(),
                }
            };
            if let Some(p) = catalog::PRINTERS.iter().find(|p| bare(p) == mine(p)) {
                return Some(p.id);
            }
            let close: Vec<&catalog::PrinterProfile> = catalog::PRINTERS
                .iter()
                .filter(|p| {
                    bare(p)
                        .strip_prefix(mine(p).as_str())
                        .is_some_and(resolution)
                })
                .collect();
            if let [only] = close.as_slice() {
                return Some(only.id);
            }
        }
        None
    }

    fn printer_from_found(found: &Found) -> Printer {
        let mut printer = found.printer();
        let about: Vec<&str> = found.about.split(" · ").collect();
        let mut words = vec![found.name.as_str()];
        words.extend(about);
        if let Some(id) = Self::guess_machine(&words) {
            printer.machine = id.to_string();
        }
        printer
    }
}

/// "Anycubic Photon Mono X 6K", without the maker twice when the
/// printer's own name already starts with it.
fn machine_name(id: &str) -> String {
    catalog::find(id).map_or_else(
        || id.to_string(),
        |p| {
            let named = p
                .name
                .get(..p.vendor.len())
                .is_some_and(|start| start.eq_ignore_ascii_case(p.vendor));
            if named {
                p.name.to_string()
            } else {
                format!("{} {}", p.vendor, p.name)
            }
        },
    )
}

fn mb(bytes: u64) -> f64 {
    bytes as f64 / 1_048_576.0
}

impl AmberApp {
    /// Keeps the watches going and passes on what they hear.
    pub(super) fn poll_printers(&mut self, ctx: &egui::Context) {
        self.printers.sync(ctx);
        let mut news = Vec::new();
        for watch in &self.printers.watches {
            news.extend(watch.events());
        }
        for event in news {
            let (text, bad, loud) = match event {
                Event::Done(text) => (text, false, false),
                Event::Failed(text) => (text, true, false),
                Event::Finished(text) => (text, false, true),
                Event::PrintFailed(text) => (text, true, true),
            };
            if loud {
                ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
                    egui::UserAttentionType::Informational,
                ));
            }
            self.status = text.clone();
            self.printers.remember(text, bad);
        }
        // A file written for a printer goes once it is ready.
        if self
            .printers
            .writing
            .as_ref()
            .is_some_and(|w| w.worker.is_finished())
        {
            let Some(writing) = self.printers.writing.take() else {
                return;
            };
            let written = writing
                .worker
                .join()
                .unwrap_or_else(|_| Err(std::io::Error::other("the writer stopped unexpectedly")));
            match (written, self.printers.watch(&writing.printer)) {
                (Ok(()), Some(watch)) => {
                    watch.order(Order::Send {
                        path: writing.path,
                        name: writing.name.clone(),
                        start: writing.start,
                        remove: true,
                    });
                    self.status = format!("Sending {} to {}…", writing.name, writing.printer);
                }
                (Ok(()), None) => {
                    let _ = std::fs::remove_file(&writing.path);
                    self.status = format!("{} is no longer saved.", writing.printer);
                }
                (Err(err), _) => {
                    let _ = std::fs::remove_file(&writing.path);
                    self.status =
                        format!("Could not write the file for {}: {err}", writing.printer);
                }
            }
        }
        // While a file goes up, the status line follows it.
        for watch in &self.printers.watches {
            if let Some(sending) = watch.seen().sending {
                let seconds = sending.started.elapsed().as_secs_f64().max(0.001);
                self.status = format!(
                    "Sending {} to {}: {:.0} % ({:.1} of {:.1} MB, {:.1} MB/s)",
                    sending.name,
                    watch.printer.name,
                    sending.done as f64 * 100.0 / sending.total.max(1) as f64,
                    mb(sending.done),
                    mb(sending.total),
                    mb(sending.done) / seconds
                );
            }
        }
        if let Some(scan) = &self.printers.scan
            && scan.is_finished()
        {
            let found = self.printers.scan.take().and_then(|s| s.join().ok());
            self.printers.found = Some(found.unwrap_or_default());
        }
        if self.printers.scan.is_some() || self.printers.writing.is_some() {
            ctx.request_repaint_after(Duration::from_millis(200));
        }
    }

    /// The top bar's Printers button: how the printers are doing at a glance.
    pub(super) fn printers_button(&mut self, ui: &mut egui::Ui) {
        let mut label = format!("{}  Printers", icon::PRINTER);
        let mut tip = String::from(
            "Printers on the network: watch them, send them the slice, pause or stop them.",
        );
        let mut busy = None;
        for watch in &self.printers.watches {
            let seen = watch.seen();
            if seen.sending.is_some() {
                busy = Some(format!(
                    "{}  {} · sending",
                    icon::PRINTER,
                    watch.printer.name
                ));
            } else if seen.snapshot.state.active() && busy.is_none() {
                let percent = seen
                    .snapshot
                    .fraction()
                    .map(|f| format!(" · {:.0} %", f * 100.0))
                    .unwrap_or_default();
                busy = Some(format!(
                    "{}  {}{percent}",
                    icon::PRINTER,
                    watch.printer.name
                ));
            }
        }
        if let Some(busy) = busy {
            label = busy;
            tip = self
                .printers
                .watches
                .iter()
                .map(|w| {
                    let seen = w.seen();
                    let state = if seen.online {
                        remote::headline(&seen.snapshot)
                    } else {
                        "cannot be reached".into()
                    };
                    format!("{}: {state}", w.printer.name)
                })
                .collect::<Vec<_>>()
                .join("\n");
        }
        if ui
            .selectable_label(self.printers.open, label)
            .on_hover_text(tip)
            .clicked()
        {
            self.printers.open = !self.printers.open;
        }
    }

    /// The top bar's Send menu: the slice to a printer, and print it.
    pub(super) fn send_menu(&mut self, ui: &mut egui::Ui) {
        let enabled = !self.doc.objects.is_empty() && self.job.is_none();
        ui.add_enabled_ui(enabled, |ui| {
            ui.menu_button(format!("{}  Send", icon::PAPER_PLANE_TILT), |ui| {
                let printers = self.printers.saved.clone();
                if printers.is_empty() {
                    ui.label("No printers yet.");
                }
                for p in &printers {
                    let can = p.kind.can();
                    let seen = self.printers.watch(&p.name).map(Watch::seen);
                    let sending = seen.as_ref().is_some_and(|s| s.sending.is_some());
                    let busy = seen.as_ref().is_some_and(|s| s.snapshot.state.active());
                    ui.add_enabled_ui(can.send && !sending, |ui| {
                        let why = if sending {
                            "A file is going to it already."
                        } else {
                            p.kind.note()
                        };
                        let print = ui
                            .add_enabled(
                                !busy,
                                egui::Button::new(format!("Send to {} and print", p.name)),
                            )
                            .on_disabled_hover_text(if busy && !sending {
                                "It is printing. Send the file now and start it when it is done."
                            } else {
                                why
                            });
                        if print.clicked() {
                            self.send_to_printer(&p.name, true, false);
                            ui.close();
                        }
                        let only = ui
                            .button(format!("Send to {}", p.name))
                            .on_disabled_hover_text(why);
                        if only.clicked() {
                            self.send_to_printer(&p.name, false, false);
                            ui.close();
                        }
                    });
                    ui.separator();
                }
                if ui.button(format!("{}  Printers…", icon::PRINTER)).clicked() {
                    self.printers.open = true;
                    ui.close();
                }
            })
            .response
            .on_hover_text("Slice if needed, then send the file to a printer on the network.");
        });
    }

    /// Sends the slice to a saved printer, slicing first when the slice is
    /// out of date. `checked`: the person has said the machine is right.
    pub(super) fn send_to_printer(&mut self, name: &str, start: bool, checked: bool) {
        let Some(printer) = self.printers.saved.iter().find(|p| p.name == name).cloned() else {
            return;
        };
        if !printer.kind.can().send {
            self.status = format!("{}: {}", printer.name, printer.kind.note());
            return;
        }
        if let Some(writing) = &self.printers.writing {
            self.status = format!("Still writing the file for {}.", writing.printer);
            return;
        }
        if self
            .printers
            .watch(name)
            .is_some_and(|w| w.seen().sending.is_some())
        {
            self.status = format!("A file is going to {name} already.");
            return;
        }
        if !checked && !printer.machine.is_empty() && printer.machine != self.machine.id {
            self.printers.mismatch = Some((name.to_string(), start));
            self.printers.open = true;
            return;
        }
        let fresh = self
            .slice
            .as_ref()
            .is_some_and(|_| self.slice_gen == self.doc.changed);
        if !fresh {
            self.send_after = Some((name.to_string(), start));
            self.start_slice(false);
            return;
        }
        let Some(slice) = &self.slice else {
            return;
        };
        let format = self.chosen_format();
        if let Some(why) = self.own_exposure_trouble(format) {
            self.status = why;
            return;
        }
        let ext = self.machine.format_extension(format);
        let file = remote::file_name(&sanitize_filename(&self.export_name, ext));
        let path =
            std::env::temp_dir().join(format!("amber-send-{}-{file}", remote::random_hex(6)));
        let (slice, from) = self.slice_to_write(slice);
        let (machine, settings) = (self.machine, self.settings.clone());
        let target = path.clone();
        let worker = std::thread::spawn(move || {
            super::write_print(&target, slice, from, machine, &settings, format)
        });
        self.status = format!("Writing {file} for {}…", printer.name);
        self.printers.writing = Some(Writing {
            printer: printer.name.clone(),
            start,
            path,
            name: file,
            worker,
        });
    }

    /// The Printers window.
    pub(super) fn show_printers(&mut self, ctx: &egui::Context) {
        if !self.printers.open {
            return;
        }
        let mut open = true;
        egui::Window::new(format!("{}  Printers", icon::PRINTER))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(520.0)
            .default_height(560.0)
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, true])
                    .show(ui, |ui| self.printers_ui(ui));
            });
        self.printers.open &= open;
    }

    fn printers_ui(&mut self, ui: &mut egui::Ui) {
        // A send whose slice is for another machine waits for a yes.
        if let Some((name, start)) = self.printers.mismatch.clone() {
            let machine = self
                .printers
                .saved
                .iter()
                .find(|p| p.name == name)
                .map(|p| p.machine.clone())
                .unwrap_or_default();
            let theirs = machine_name(&machine);
            let profile = catalog::find(&machine);
            ui.group(|ui| {
                ui.label(
                    egui::RichText::new(format!(
                        "{} {name} is a {theirs}, but this slice is for the {}.",
                        icon::WARNING_CIRCLE,
                        self.machine.name
                    ))
                    .strong(),
                );
                ui.label(
                    "A file sliced for another printer can print at the wrong size, or not at all.",
                );
                ui.horizontal(|ui| {
                    if let Some(profile) = profile
                        && ui
                            .button(format!("Switch to the {} and slice again", profile.name))
                            .clicked()
                    {
                        self.printers.mismatch = None;
                        self.select_printer(profile.id);
                        self.send_to_printer(&name, start, true);
                    }
                    if ui.button("Send it anyway").clicked() {
                        self.printers.mismatch = None;
                        self.send_to_printer(&name, start, true);
                    }
                    if ui.button("Cancel").clicked() {
                        self.printers.mismatch = None;
                    }
                });
            });
            ui.add_space(6.0);
        }

        ui.horizontal(|ui| {
            let scanning = self.printers.scan.is_some();
            if ui
                .add_enabled(
                    !scanning,
                    egui::Button::new(format!("{}  Find printers", icon::MAGNIFYING_GLASS)),
                )
                .on_hover_text("Elegoo, Chitu and other SDCP printers answer when asked across the network. Others are added by address.")
                .clicked()
            {
                self.printers.scan = Some(std::thread::spawn(|| {
                    remote::scan(Duration::from_secs(2), &[])
                }));
                self.printers.found = None;
            }
            if scanning {
                ui.spinner();
            }
            if ui
                .button(format!("{}  Add by address", icon::PLUS))
                .clicked()
            {
                let mut printer = Printer::new("", Kind::Sdcp3, "");
                printer.machine = self.machine.id.to_string();
                self.printers.form = Some(Form::new(printer, None));
            }
        });
        if let Some(note) = &self.printers.note {
            ui.colored_label(ui.visuals().warn_fg_color, note);
        }

        // What answered the scan, less what is saved already.
        if let Some(found) = self.printers.found.clone() {
            let new: Vec<&Found> = found
                .iter()
                .filter(|f| {
                    !self.printers.saved.iter().any(|p| {
                        (!f.id.is_empty() && p.id == f.id)
                            || remote::split_host(&p.host, 0).0 == f.host
                    })
                })
                .collect();
            if found.is_empty() {
                ui.label("Nothing answered. Printers from Anycubic, Creality, Prusa and NanoDLP do not answer the call: add them by address.");
            } else if new.is_empty() {
                ui.label("Every printer that answered is saved already.");
            }
            for f in new {
                ui.horizontal(|ui| {
                    if ui.button(format!("{}  Add", icon::PLUS)).clicked() {
                        let printer = Printers::printer_from_found(f);
                        self.printers.form = Some(Form::new(printer, None));
                    }
                    ui.label(egui::RichText::new(&f.name).strong());
                    ui.label(&f.host);
                    ui.weak(&f.about);
                });
            }
        }

        if self.printers.form.is_some() {
            ui.add_space(4.0);
            self.printer_form(ui);
        }

        ui.add_space(6.0);
        if self.printers.saved.is_empty() && self.printers.form.is_none() {
            ui.label("Save a printer here to watch its prints, and to send it the slice with Send at the top.");
            ui.weak("Amber talks to Elegoo and other Chitu boards (SDCP), early Chitu WiFi boards, Anycubic WiFi boards, Creality HALOT, Prusa SL1 and SL1S (PrusaLink) and NanoDLP.");
        }
        let mut acts = Vec::new();
        for printer in self.printers.saved.clone() {
            self.printer_card(ui, &printer, &mut acts);
            ui.add_space(4.0);
        }
        for act in acts {
            self.printer_act(act);
        }

        if !self.printers.log.is_empty() {
            ui.separator();
            egui::CollapsingHeader::new("Lately")
                .default_open(false)
                .show(ui, |ui| {
                    for (when, what, bad) in self.printers.log.iter().rev() {
                        let ago = remote::duration_words(when.elapsed());
                        let text = format!("{what}  ({ago} ago)");
                        if *bad {
                            ui.colored_label(ui.visuals().warn_fg_color, text);
                        } else {
                            ui.label(text);
                        }
                    }
                });
        }
    }

    fn printer_form(&mut self, ui: &mut egui::Ui) {
        let current = (self.machine.id, self.machine.name);
        let saved_names: Vec<String> = self.printers.saved.iter().map(|p| p.name.clone()).collect();
        let Some(form) = &mut self.printers.form else {
            return;
        };
        // What the address turned out to be.
        if form.finding.as_ref().is_some_and(|f| f.is_finished()) {
            let result = form
                .finding
                .take()
                .and_then(|f| f.join().ok())
                .unwrap_or_else(|| Err("The search stopped unexpectedly.".into()));
            match result {
                Ok(found) => {
                    let guessed = Printers::printer_from_found(&found);
                    let p = &mut form.printer;
                    p.kind = found.kind;
                    p.id = found.id.clone();
                    if p.name.trim().is_empty() {
                        p.name = found.name.clone();
                    }
                    if !guessed.machine.is_empty() {
                        p.machine = guessed.machine;
                    }
                    if found.kind == Kind::PrusaLink && p.user.is_empty() {
                        p.user = "maker".into();
                    }
                    form.note = Some(format!(
                        "Found {} ({}). {}",
                        found.name,
                        found.kind.short(),
                        found.about
                    ));
                }
                Err(err) => form.note = Some(err),
            }
        }
        let mut save = false;
        let mut cancel = false;
        ui.group(|ui| {
            ui.label(
                egui::RichText::new(if form.editing.is_some() {
                    "Change the printer"
                } else {
                    "Add a printer"
                })
                .strong(),
            );
            egui::Grid::new("printer-form")
                .num_columns(2)
                .spacing([8.0, 6.0])
                .show(ui, |ui| {
                    ui.label("Address");
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut form.printer.host)
                                .hint_text("192.168.1.40 or printer.local:8080")
                                .desired_width(200.0),
                        );
                        let finding = form.finding.is_some();
                        if ui
                            .add_enabled(
                                !finding && !form.printer.host.trim().is_empty(),
                                egui::Button::new("Find out"),
                            )
                            .on_hover_text("Ask the address what it is, trying each kind of printer Amber knows.")
                            .clicked()
                        {
                            let (host, user, password) = (
                                form.printer.host.trim().to_string(),
                                form.printer.user.clone(),
                                form.printer.password.clone(),
                            );
                            form.note = None;
                            form.finding = Some(std::thread::spawn(move || {
                                remote::identify(&host, &user, &password)
                            }));
                        }
                        if finding {
                            ui.spinner();
                        }
                    });
                    ui.end_row();

                    ui.label("Kind");
                    egui::ComboBox::from_id_salt("printer-kind")
                        .selected_text(form.printer.kind.short())
                        .width(260.0)
                        .show_ui(ui, |ui| {
                            for kind in Kind::ALL {
                                ui.selectable_value(&mut form.printer.kind, kind, kind.label());
                            }
                        });
                    ui.end_row();

                    ui.label("Name");
                    ui.add(
                        egui::TextEdit::singleline(&mut form.printer.name)
                            .hint_text("What to call it")
                            .desired_width(200.0),
                    );
                    ui.end_row();

                    if form.printer.kind.user() {
                        ui.label("User");
                        ui.add(egui::TextEdit::singleline(&mut form.printer.user).desired_width(200.0));
                        ui.end_row();
                    }
                    if let Some(hint) = form.printer.kind.password() {
                        ui.label(form.printer.kind.password_label());
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut form.printer.password)
                                    .password(!form.reveal)
                                    .desired_width(200.0),
                            )
                            .on_hover_text(hint);
                            let eye = if form.reveal { icon::EYE_SLASH } else { icon::EYE };
                            if ui.small_button(eye).on_hover_text("Show or hide it").clicked() {
                                form.reveal = !form.reveal;
                            }
                        });
                        ui.end_row();
                    }

                    ui.label("Camera");
                    ui.add(
                        egui::TextEdit::singleline(&mut form.printer.camera)
                            .hint_text(if form.printer.kind.can().camera {
                                "The printer's own"
                            } else {
                                "rtsp://… or http://…"
                            })
                            .desired_width(260.0),
                    )
                    .on_hover_text(
                        "A camera to watch this printer by: an RTSP address sending H.264 video, or an HTTP address sending Motion JPEG or pictures. Put a user name and password in the address when the camera needs them: rtsp://user:password@camera/stream. Leave it empty to watch the printer's own camera, where it has one.",
                    );
                    ui.end_row();

                    ui.label("Slices for");
                    ui.horizontal(|ui| {
                        let shown = if form.printer.machine.is_empty() {
                            "Any printer".to_string()
                        } else {
                            machine_name(&form.printer.machine)
                        };
                        ui.label(shown);
                        if form.printer.machine != current.0
                            && ui
                                .small_button(format!("Use the {}", current.1))
                                .on_hover_text("The printer picked in Amber now. Amber warns when a slice for another printer is sent to it.")
                                .clicked()
                        {
                            form.printer.machine = current.0.to_string();
                        }
                        if !form.printer.machine.is_empty() && ui.small_button("Any").clicked() {
                            form.printer.machine.clear();
                        }
                    });
                    ui.end_row();
                });
            let note = form.printer.kind.note();
            if !note.is_empty() {
                ui.weak(note);
            }
            if let Some(note) = &form.note {
                ui.label(note);
            }
            let name = form.printer.name.trim().to_string();
            let taken = saved_names
                .iter()
                .any(|n| n.eq_ignore_ascii_case(&name) && form.editing.as_deref() != Some(n.as_str()));
            let camera = form.printer.camera.trim();
            let camera_problem = (!camera.is_empty())
                .then(|| remote::camera::address_problem(camera))
                .flatten();
            let ready = !name.is_empty()
                && !form.printer.host.trim().is_empty()
                && !taken
                && camera_problem.is_none();
            if taken {
                ui.colored_label(ui.visuals().warn_fg_color, "Another printer has that name.");
            }
            if let Some(problem) = camera_problem {
                ui.colored_label(ui.visuals().warn_fg_color, problem);
            }
            ui.horizontal(|ui| {
                if ui.add_enabled(ready, egui::Button::new("Save")).clicked() {
                    save = true;
                }
                if ui.button("Cancel").clicked() {
                    cancel = true;
                }
            });
        });
        if cancel {
            self.printers.form = None;
        }
        if save && let Some(form) = self.printers.form.take() {
            let mut printer = form.printer;
            printer.name = printer.name.trim().to_string();
            printer.host = printer.host.trim().to_string();
            printer.camera = printer.camera.trim().to_string();
            match &form.editing {
                Some(old) => {
                    if let Some(slot) = self.printers.saved.iter_mut().find(|p| p.name == *old) {
                        *slot = printer;
                    }
                }
                None => self.printers.saved.push(printer),
            }
            self.printers.persist();
        }
    }

    fn printer_card(&mut self, ui: &mut egui::Ui, printer: &Printer, acts: &mut Vec<Act>) {
        let Some(watch) = self.printers.watch(&printer.name) else {
            return;
        };
        let seen = watch.seen();
        let s = &seen.snapshot;
        let can = printer.kind.can();
        let warn = ui.visuals().warn_fg_color;
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (dot, colour) = if !seen.online {
                    (icon::WARNING_CIRCLE, warn)
                } else if s.state == State::Error {
                    (icon::WARNING_CIRCLE, ui.visuals().error_fg_color)
                } else if s.state.active() {
                    (icon::CIRCLE, egui::Color32::from_rgb(224, 122, 47))
                } else {
                    (icon::CHECK_CIRCLE, egui::Color32::from_rgb(90, 170, 90))
                };
                ui.colored_label(colour, dot);
                ui.label(egui::RichText::new(&printer.name).strong().size(15.0));
                ui.weak(format!("{} · {}", printer.kind.short(), printer.host));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.menu_button(icon::DOTS_THREE, |ui| {
                        if ui
                            .button(format!("{}  Change…", icon::PENCIL_SIMPLE))
                            .clicked()
                        {
                            acts.push(Act::Edit(printer.name.clone()));
                            ui.close();
                        }
                        if ui.button(format!("{}  Forget it", icon::TRASH)).clicked() {
                            acts.push(Act::Remove(printer.name.clone()));
                            ui.close();
                        }
                    });
                });
            });
            if !printer.machine.is_empty() {
                ui.weak(format!("Slices for the {}", machine_name(&printer.machine)));
            }
            if let Some(why) = &seen.unreachable {
                ui.colored_label(warn, format!("{why} Trying again."));
            } else if seen.checked.is_none() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Looking…");
                });
            } else {
                ui.label(egui::RichText::new(remote::headline(s)).size(14.0));
                if let Some(f) = s.fraction().filter(|_| s.state.active()) {
                    ui.add(egui::ProgressBar::new(f).desired_height(14.0));
                }
                if let Some(words) = remote::progress_words(s) {
                    ui.label(words);
                }
                if let Some(problem) = &s.problem {
                    ui.colored_label(warn, problem);
                }
                if !s.details.is_empty() {
                    let details: Vec<String> =
                        s.details.iter().map(|(k, v)| format!("{k} {v}")).collect();
                    ui.weak(details.join(" · "));
                }
            }
            if let Some(working) = &seen.working {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(working);
                });
            }
            if let Some(sending) = &seen.sending {
                let f = sending.done as f32 / sending.total.max(1) as f32;
                let seconds = sending.started.elapsed().as_secs_f64().max(0.001);
                ui.horizontal(|ui| {
                    ui.add(
                        egui::ProgressBar::new(f)
                            .desired_width(ui.available_width() - 90.0)
                            .text(format!(
                                "Sending {}: {:.1} of {:.1} MB · {:.1} MB/s",
                                sending.name,
                                mb(sending.done),
                                mb(sending.total),
                                mb(sending.done) / seconds
                            )),
                    );
                    if ui.button("Stop").clicked() {
                        acts.push(Act::CancelSend(printer.name.clone()));
                    }
                });
            }
            if self
                .printers
                .writing
                .as_ref()
                .is_some_and(|w| w.printer == printer.name)
            {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Writing the file…");
                });
            }

            // What can be done.
            let name = printer.name.clone();
            let busy = seen.working.is_some() || seen.sending.is_some();
            ui.horizontal_wrapped(|ui| {
                let online = seen.online && !busy;
                let state = s.state;
                if can.pause
                    && matches!(state, State::Printing)
                    && ui
                        .add_enabled(online, egui::Button::new(format!("{}  Pause", icon::PAUSE)))
                        .clicked()
                {
                    acts.push(Act::Order(name.clone(), Order::Pause));
                }
                if can.resume
                    && matches!(state, State::Paused | State::Pausing)
                    && ui
                        .add_enabled(online, egui::Button::new(format!("{}  Resume", icon::PLAY)))
                        .clicked()
                {
                    acts.push(Act::Order(name.clone(), Order::Resume));
                }
                if can.stop
                    && state.active()
                    && ui
                        .add_enabled(online, egui::Button::new(format!("{}  Stop", icon::STOP)))
                        .clicked()
                {
                    acts.push(Act::AskStop(name.clone()));
                }
                if can.send {
                    let ready = !self.doc.objects.is_empty()
                        && self.job.is_none()
                        && !busy
                        && !state.active();
                    if ui
                        .add_enabled(
                            ready,
                            egui::Button::new(format!(
                                "{}  Send and print",
                                icon::PAPER_PLANE_TILT
                            )),
                        )
                        .on_hover_text("Slice if needed, send the file, and start printing it.")
                        .clicked()
                    {
                        acts.push(Act::Send(name.clone(), true));
                    }
                    if ui
                        .add_enabled(
                            !self.doc.objects.is_empty() && self.job.is_none() && !busy,
                            egui::Button::new(format!("{}  Send", icon::UPLOAD_SIMPLE)),
                        )
                        .on_hover_text("Slice if needed and send the file, to print later.")
                        .clicked()
                    {
                        acts.push(Act::Send(name.clone(), false));
                    }
                }
                if can.files
                    && ui
                        .add_enabled(
                            online,
                            egui::Button::new(format!("{}  Files", icon::FOLDER_OPEN)),
                        )
                        .clicked()
                {
                    acts.push(Act::Files(name.clone()));
                }
                let own = !printer.camera.trim().is_empty();
                if can.camera || own {
                    let showing = self.printers.cameras.iter().any(|v| v.printer == name);
                    if ui
                        .add_enabled(
                            own || seen.online,
                            egui::Button::new(format!("{}  Camera", icon::VIDEO_CAMERA))
                                .selected(showing),
                        )
                        .on_hover_text(if own {
                            "Watch the camera set for this printer."
                        } else {
                            "Watch the printer's camera."
                        })
                        .clicked()
                    {
                        acts.push(Act::Camera(name.clone()));
                    }
                }
            });
            if self.printers.stopping.as_deref() == Some(name.as_str()) {
                ui.horizontal(|ui| {
                    ui.colored_label(warn, "Stop the print? It cannot be resumed.");
                    if ui.button("Stop it").clicked() {
                        acts.push(Act::Order(name.clone(), Order::Stop));
                    }
                    if ui.button("Keep printing").clicked() {
                        self.printers.stopping = None;
                    }
                });
            }
            if self.printers.files_for.as_deref() == Some(name.as_str()) {
                ui.separator();
                match &seen.files {
                    None if seen.working.is_some() => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("Reading the files…");
                        });
                    }
                    None => {
                        ui.label("The files could not be read; see Lately below.");
                    }
                    Some(files) if files.is_empty() => {
                        ui.label("No print files on it.");
                    }
                    Some(files) => {
                        let can_print = can.start && !s.state.active() && seen.online && !busy;
                        egui::Grid::new(format!("files-{name}"))
                            .num_columns(3)
                            .striped(true)
                            .show(ui, |ui| {
                                for file in files {
                                    ui.label(&file.name);
                                    ui.label(
                                        file.size
                                            .map(|b| format!("{:.1} MB", mb(b)))
                                            .unwrap_or_default(),
                                    );
                                    ui.horizontal(|ui| {
                                        if can.start
                                            && ui
                                                .add_enabled(
                                                    can_print,
                                                    egui::Button::new(icon::PLAY).small(),
                                                )
                                                .on_hover_text("Print it")
                                                .clicked()
                                        {
                                            acts.push(Act::Order(
                                                name.clone(),
                                                Order::Start(file.id.clone()),
                                            ));
                                        }
                                        if can.delete
                                            && ui
                                                .add_enabled(
                                                    !busy,
                                                    egui::Button::new(icon::TRASH).small(),
                                                )
                                                .on_hover_text("Delete it from the printer")
                                                .clicked()
                                        {
                                            acts.push(Act::Order(
                                                name.clone(),
                                                Order::Delete(RemoteFile::clone(file)),
                                            ));
                                        }
                                    });
                                    ui.end_row();
                                }
                            });
                    }
                }
                ui.horizontal(|ui| {
                    if ui
                        .small_button(format!("{}  Read again", icon::ARROWS_CLOCKWISE))
                        .clicked()
                    {
                        acts.push(Act::Files(name.clone()));
                    }
                    if ui.small_button("Close").clicked() {
                        self.printers.files_for = None;
                    }
                });
            }
        });
    }

    fn printer_act(&mut self, act: Act) {
        match act {
            Act::Order(name, order) => {
                if matches!(order, Order::Stop) {
                    self.printers.stopping = None;
                }
                if let Some(watch) = self.printers.watch(&name) {
                    watch.order(order);
                }
            }
            Act::CancelSend(name) => {
                if let Some(watch) = self.printers.watch(&name) {
                    watch.cancel_send();
                }
            }
            Act::Send(name, start) => self.send_to_printer(&name, start, false),
            Act::Edit(name) => {
                if let Some(p) = self.printers.saved.iter().find(|p| p.name == name) {
                    self.printers.form = Some(Form::new(p.clone(), Some(name)));
                }
            }
            Act::Remove(name) => {
                self.printers.saved.retain(|p| p.name != name);
                self.printers.persist();
            }
            Act::Files(name) => {
                self.printers.files_for = Some(name.clone());
                if let Some(watch) = self.printers.watch(&name) {
                    watch.order(Order::Files);
                }
            }
            Act::AskStop(name) => self.printers.stopping = Some(name),
            Act::Camera(name) => self.open_camera(&name),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn machines_are_guessed_from_what_printers_call_themselves() {
        let id = |name: &str| {
            catalog::PRINTERS
                .iter()
                .find(|p| p.name == name)
                .map(|p| p.id)
        };
        let sixteen = id("Elegoo Saturn 4 Ultra 16K");
        assert!(sixteen.is_some(), "the catalog has the Saturn 4 Ultra 16K");
        assert_eq!(
            Printers::guess_machine(&["ELEGOO Saturn 4 Ultra 16K"]),
            sixteen
        );
        assert_eq!(Printers::guess_machine(&["Saturn 4 Ultra 16K"]), sixteen);
        // Two resolutions of one name: Amber does not guess.
        assert_eq!(Printers::guess_machine(&["Saturn 4 Ultra"]), None);
        assert_eq!(Printers::guess_machine(&["SDCP 3", "x"]), None);
        // Words that are not a printer, then one that is.
        let mono = id("Anycubic Photon Mono X 6K");
        assert!(mono.is_some());
        assert_eq!(
            Printers::guess_machine(&["Firmware V0.2.2", "Photon Mono X 6K"]),
            mono
        );
    }

    #[test]
    fn machine_names_carry_the_maker_once() {
        let mono = catalog::PRINTERS
            .iter()
            .find(|p| p.name == "Anycubic Photon Mono X 6K")
            .unwrap();
        assert_eq!(machine_name(mono.id), "Anycubic Photon Mono X 6K");
        assert_eq!(machine_name("not-a-printer"), "not-a-printer");
    }
}
