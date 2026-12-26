//! Printers on the network: the Printers window, the button in the top bar
//! that says how they are doing, and sending the slice to one of them.

mod camera;

use super::touch::Fingers as _;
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
    Cancel(String),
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
    /// Selected printer on the full Device dashboard.
    selected: Option<String>,
    /// File manager search filter on the Device dashboard.
    file_filter: String,
    /// Console command input on the Device dashboard.
    console_input: String,
    /// Duration (seconds) for Exposure Test / Vat Clean (0 defaults to 10s).
    uv_seconds: u32,
    /// Pending UV confirmation: `(printer_name, is_vat_clean)`.
    uv_confirm: Option<(String, bool)>,
    /// Pending file delete confirmation: `(printer_name, file)`.
    delete_confirm: Option<(String, RemoteFile)>,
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
    /// Before Amber closes: turns off any printer's UV light it has on.
    pub(super) fn lights_out(&self) {
        let end = Instant::now() + Duration::from_secs(10);
        for watch in &self.printers.watches {
            watch.quit();
        }
        for watch in &self.printers.watches {
            watch.wait_dark(end);
        }
    }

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
                    self.status = format!("{} no longer saved", writing.printer);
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
                    "Sending {} to {} · {:.0} % · {:.1} of {:.1} MB · {:.1} MB/s",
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
        let mut tip = String::from("Network printers · watch, send, pause, stop");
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
            .selectable_label(self.view == View::Device, label)
            .on_hover_text(tip)
            .clicked()
        {
            if self.view == View::Device {
                self.set_view(View::Prepare);
            } else {
                self.set_view(View::Device);
            }
        }
    }

    /// The top bar's Send menu: the slice to a printer, and print it.
    pub(super) fn send_menu(&mut self, ui: &mut egui::Ui) {
        let enabled = !self.doc.objects.is_empty() && self.job.is_none();
        ui.add_enabled_ui(enabled, |ui| {
            ui.menu_button(format!("{}  Send", icon::PAPER_PLANE_TILT), |ui| {
                let printers = self.printers.saved.clone();
                if printers.is_empty() {
                    ui.weak("No printers");
                }
                for p in &printers {
                    let can = p.kind.can();
                    let seen = self.printers.watch(&p.name).map(Watch::seen);
                    let sending = seen.as_ref().is_some_and(|s| s.sending.is_some());
                    let busy = seen.as_ref().is_some_and(|s| s.snapshot.state.active());
                    ui.add_enabled_ui(can.send && !sending, |ui| {
                        let why = if sending {
                            "Already sending a file"
                        } else {
                            p.kind.note()
                        };
                        let print = ui
                            .add_enabled(
                                !busy,
                                egui::Button::new(format!("Send to {} and print", p.name)),
                            )
                            .on_disabled_hover_text(if busy && !sending {
                                "Printing · send now, start later"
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
                if ui
                    .button(format!("{}  Device Dashboard…", icon::PRINTER))
                    .clicked()
                {
                    self.set_view(View::Device);
                    ui.close();
                }
            })
            .response
            .on_hover_text("Slice if needed and send to a network printer");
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
            self.status = format!("Still writing the file for {}", writing.printer);
            return;
        }
        if self
            .printers
            .watch(name)
            .is_some_and(|w| w.seen().sending.is_some())
        {
            self.status = format!("Already sending to {name}");
            return;
        }
        if !checked && !printer.machine.is_empty() && printer.machine != self.machine.id {
            self.printers.mismatch = Some((name.to_string(), start));
            self.printers.selected = Some(name.to_string());
            self.set_view(View::Device);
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
        let path = crate::temp_dir().join(format!("amber-send-{}-{file}", remote::random_hex(6)));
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
        super::touch::window(
            ctx,
            egui::Window::new(format!("{}  Printers", icon::PRINTER))
                .open(&mut open)
                .collapsible(false)
                .resizable(true)
                .default_width(520.0)
                .default_height(560.0),
            false,
        )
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
                        "{} {name} is a {theirs} · this slice is for the {}",
                        icon::WARNING_CIRCLE,
                        self.machine.name
                    ))
                    .strong(),
                );
                ui.label("Slices for another printer may print at the wrong size or fail");
                ui.horizontal(|ui| {
                    if let Some(profile) = profile
                        && ui
                            .button(format!("Switch to the {} and re-slice", profile.name))
                            .clicked()
                    {
                        self.printers.mismatch = None;
                        self.select_printer(profile.id);
                        self.send_to_printer(&name, start, true);
                    }
                    if ui.button("Send anyway").clicked() {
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
                .on_hover_text(
                    "Finds SDCP printers such as Elegoo and Chitu · add others by address",
                )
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
                ui.label(
                    "No printers found · Anycubic, Creality, Prusa and NanoDLP need an address",
                );
            } else if new.is_empty() {
                ui.label("All found printers are saved");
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
            ui.label("No saved printers");
            ui.weak("Supported: Elegoo and Chitu (SDCP), early Chitu WiFi, Anycubic WiFi, Creality HALOT, Prusa SL1 and SL1S (PrusaLink), NanoDLP");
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
            egui::CollapsingHeader::new("Activity")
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
                .unwrap_or_else(|| Err("Search stopped unexpectedly".into()));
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
                        "Found {} ({}) · {}",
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
                    "Edit printer"
                } else {
                    "Add printer"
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
                        ).named("Address");
                        let finding = form.finding.is_some();
                        if ui
                            .add_enabled(
                                !finding && !form.printer.host.trim().is_empty(),
                                egui::Button::new("Identify"),
                            )
                            .on_hover_text("Identify the printer at this address")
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
                            .hint_text("Name")
                            .desired_width(200.0),
                    ).named("Printer name");
                    ui.end_row();

                    if form.printer.kind.user() {
                        ui.label("User");
                        ui.add(egui::TextEdit::singleline(&mut form.printer.user).desired_width(200.0)).named("User name");
                        ui.end_row();
                    }
                    if let Some(hint) = form.printer.kind.password() {
                        ui.label(form.printer.kind.password_label());
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut form.printer.password)
                                    .password(!form.reveal)
                                    .desired_width(200.0),
                            ).named("Password")
                            .on_hover_text(hint);
                            let eye = if form.reveal { icon::EYE_SLASH } else { icon::EYE };
                            if ui.little_button(eye).named("Show or hide the password").on_hover_text("Show or hide it").clicked() {
                                form.reveal = !form.reveal;
                            }
                        });
                        ui.end_row();
                    }

                    ui.label("Camera");
                    ui.add(
                        egui::TextEdit::singleline(&mut form.printer.camera)
                            .hint_text(if form.printer.kind.can().camera {
                                "Printer's own camera"
                            } else {
                                "rtsp://… or http://…"
                            })
                            .desired_width(260.0),
                    ).named("Camera address")
                    .on_hover_text(
                        "RTSP (H.264) or HTTP (MJPEG or stills) address\nCredentials go in the address: rtsp://user:password@camera/stream\nEmpty: the printer's own camera, if any",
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
                                .little_button(format!("Use the {}", current.1))
                                .on_hover_text("The printer selected in Amber · sending another printer's slice warns first")
                                .clicked()
                        {
                            form.printer.machine = current.0.to_string();
                        }
                        if !form.printer.machine.is_empty() && ui.little_button("Any").clicked() {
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
                ui.colored_label(ui.visuals().warn_fg_color, "Name already in use");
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
                ui.colored_label(warn, format!("{why} · retrying"));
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
                    if seen.light && ui.button("Turn light off").clicked() {
                        acts.push(Act::Cancel(printer.name.clone()));
                    }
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
                        acts.push(Act::Cancel(printer.name.clone()));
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
                    ui.label("Writing file…");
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
                        .on_hover_text("Slice if needed, send and start printing")
                        .clicked()
                    {
                        acts.push(Act::Send(name.clone(), true));
                    }
                    if ui
                        .add_enabled(
                            !self.doc.objects.is_empty() && self.job.is_none() && !busy,
                            egui::Button::new(format!("{}  Send", icon::UPLOAD_SIMPLE)),
                        )
                        .on_hover_text("Slice if needed and send, to print later")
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
                            "Watch this printer's camera"
                        } else {
                            "Watch the printer's camera"
                        })
                        .clicked()
                    {
                        acts.push(Act::Camera(name.clone()));
                    }
                }
            });
            if self.printers.stopping.as_deref() == Some(name.as_str()) {
                ui.horizontal(|ui| {
                    ui.colored_label(warn, "Stop the print? It can't be resumed");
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
                            ui.label("Reading files…");
                        });
                    }
                    None => {
                        ui.label("Could not read the files · see Activity");
                    }
                    Some(files) if files.is_empty() => {
                        ui.weak("No print files");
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
                                                .named("Print")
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
                                                .named("Delete from the printer")
                                                .on_hover_text("Delete from the printer")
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
                        .little_button(format!("{}  Read again", icon::ARROWS_CLOCKWISE))
                        .clicked()
                    {
                        acts.push(Act::Files(name.clone()));
                    }
                    if ui.little_button("Close").clicked() {
                        self.printers.files_for = None;
                    }
                });
            }
        });
    }

    /// Full-screen Mainsail/Fluidd-style networked printer control dashboard.
    pub(super) fn device_page(&mut self, ui: &mut egui::Ui) {
        if self.printers.uv_seconds == 0 {
            self.printers.uv_seconds = 10;
        }
        // Keep selected printer valid; auto-select first saved printer.
        if self
            .printers
            .selected
            .as_ref()
            .is_none_or(|sel| !self.printers.saved.iter().any(|p| p.name == *sel))
        {
            self.printers.selected = self.printers.saved.first().map(|p| p.name.clone());
        }

        let mut acts: Vec<Act> = Vec::new();
        let total_w = ui.available_width();
        let sidebar_w = 260.0f32.min(total_w * 0.28).max(200.0);

        ui.horizontal_top(|ui| {
            // ---------------------------------------------------------------
            // Left Sidebar: Printer Fleet & LAN Discovery
            // ---------------------------------------------------------------
            egui::Frame::group(ui.style())
                .inner_margin(egui::Margin::same(10))
                .show(ui, |ui| {
                    // The frame takes the row's direction: go down, not along.
                    ui.vertical(|ui| {
                    ui.set_width(sidebar_w);
                    ui.set_min_height(ui.available_height());

                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(format!("{}  Printers", icon::PRINTER))
                                .strong()
                                .size(15.0),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .little_button(format!("{} Add", icon::PLUS))
                                .on_hover_text("Add a network printer by IP or hostname")
                                .clicked()
                            {
                                self.printers.form =
                                    Some(Form::new(Printer::new("", Kind::Sdcp3, ""), None));
                            }
                            let scanning = self.printers.scan.is_some();
                            if ui
                                .add_enabled(
                                    !scanning,
                                    egui::Button::new(format!("{} Scan", icon::MAGNIFYING_GLASS))
                                        .small(),
                                )
                                .on_hover_text("Scan the local network for resin printers")
                                .clicked()
                            {
                                self.printers.found = None;
                                self.printers.scan = Some(std::thread::spawn(|| {
                                    remote::scan(Duration::from_secs(2), &[])
                                }));
                            }
                        });
                    });

                    if self.printers.scan.is_some() {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.weak("Scanning local network…");
                        });
                    }
                    ui.separator();

                    egui::ScrollArea::vertical()
                        .id_salt("device_sidebar_scroll")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            let saved = self.printers.saved.clone();
                            if saved.is_empty() {
                                ui.weak("No printers saved yet.");
                                ui.add_space(4.0);
                                ui.weak(super::touch::words("Click Scan to find Elegoo/Chitu printers, or + Add for PrusaLink, NanoDLP, Anycubic, or HALOT."));
                            }
                            for p in &saved {
                                let selected =
                                    self.printers.selected.as_deref() == Some(p.name.as_str());
                                let seen = self.printers.watch(&p.name).map(Watch::seen);
                                let (dot, colour, sub) = match &seen {
                                    Some(s) if !s.online => (
                                        icon::WARNING_CIRCLE,
                                        ui.visuals().weak_text_color(),
                                        "Offline".to_string(),
                                    ),
                                    Some(s) if s.snapshot.state == State::Error => (
                                        icon::WARNING_CIRCLE,
                                        ui.visuals().error_fg_color,
                                        "Error".to_string(),
                                    ),
                                    Some(s) if s.snapshot.state.active() => {
                                        let pct = s
                                            .snapshot
                                            .fraction()
                                            .map(|f| format!(" · {:.0}%", f * 100.0))
                                            .unwrap_or_default();
                                        (
                                            icon::CIRCLE,
                                            egui::Color32::from_rgb(224, 122, 47),
                                            format!("{}{pct}", s.snapshot.state.label()),
                                        )
                                    }
                                    Some(s) => (
                                        icon::CHECK_CIRCLE,
                                        egui::Color32::from_rgb(90, 170, 90),
                                        s.snapshot.state.label().to_string(),
                                    ),
                                    None => (
                                        icon::CIRCLE,
                                        ui.visuals().weak_text_color(),
                                        "Connecting…".to_string(),
                                    ),
                                };

                                let fill = if selected {
                                    ui.visuals().selection.bg_fill
                                } else {
                                    ui.visuals().faint_bg_color
                                };
                                let resp = egui::Frame::new()
                                    .fill(fill)
                                    .corner_radius(6.0)
                                    .inner_margin(egui::Margin::same(8))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.horizontal(|ui| {
                                            ui.colored_label(colour, dot);
                                            ui.label(egui::RichText::new(&p.name).strong());
                                        });
                                        ui.horizontal(|ui| {
                                            ui.weak(p.kind.short());
                                            ui.weak("·");
                                            ui.weak(&sub);
                                        });
                                        if let Some(s) = &seen
                                            && s.snapshot.state.active()
                                            && let Some(frac) = s.snapshot.fraction()
                                        {
                                            ui.add_space(3.0);
                                            ui.add(
                                                egui::ProgressBar::new(frac).desired_height(5.0),
                                            );
                                        }
                                    })
                                    .response
                                    .interact(egui::Sense::click());
                                if resp.clicked() {
                                    self.printers.selected = Some(p.name.clone());
                                    self.printers.form = None;
                                    self.printers.uv_confirm = None;
                                    self.printers.delete_confirm = None;
                                    // Trigger initial file list fetch if not loaded yet.
                                    if p.kind.can().files
                                        && seen.as_ref().is_some_and(|s| s.online && s.files.is_none())
                                    {
                                        acts.push(Act::Order(p.name.clone(), Order::Files));
                                    }
                                }
                                ui.add_space(4.0);
                            }

                            // Discovered LAN printers
                            if let Some(found) = self.printers.found.clone() {
                                ui.add_space(8.0);
                                ui.separator();
                                ui.label(egui::RichText::new("Discovered on LAN").strong().size(13.0));
                                if found.is_empty() {
                                    ui.weak("No SDCP/Chitu printers answered.");
                                }
                                for f in &found {
                                    let already = self
                                        .printers
                                        .saved
                                        .iter()
                                        .any(|p| p.host == f.host && p.kind == f.kind);
                                    ui.horizontal(|ui| {
                                        ui.vertical(|ui| {
                                            ui.label(&f.name);
                                            ui.weak(format!("{} · {}", f.kind.short(), f.host));
                                        });
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                if already {
                                                    ui.weak("Saved");
                                                } else if ui.little_button("Add").clicked() {
                                                    let printer = Printers::printer_from_found(f);
                                                    let pname = printer.name.clone();
                                                    self.printers.saved.push(printer);
                                                    self.printers.persist();
                                                    self.printers.selected = Some(pname);
                                                }
                                            },
                                        );
                                    });
                                    ui.add_space(3.0);
                                }
                            }
                        });
                    });
                });

            ui.add_space(8.0);

            // ---------------------------------------------------------------
            // Right Main Dashboard Area
            // ---------------------------------------------------------------
            ui.vertical(|ui| {
                ui.set_width(ui.available_width());

                // Mismatch banner if user triggered Send with wrong machine profile
                if let Some((mname, start)) = self.printers.mismatch.clone() {
                    let machine = self
                        .printers
                        .saved
                        .iter()
                        .find(|p| p.name == mname)
                        .map(|p| p.machine.clone())
                        .unwrap_or_default();
                    let theirs = machine_name(&machine);
                    let profile = catalog::find(&machine);
                    egui::Frame::group(ui.style())
                        .fill(ui.visuals().faint_bg_color)
                        .inner_margin(egui::Margin::same(10))
                        .show(ui, |ui| {
                            ui.colored_label(
                                ui.visuals().warn_fg_color,
                                format!(
                                    "Plate is sliced for {}, but {mname} is configured as {theirs}.",
                                    self.machine.name
                                ),
                            );
                            ui.horizontal(|ui| {
                                if let Some(profile) = profile
                                    && ui
                                        .button(format!("Switch plate to {theirs} and send"))
                                        .clicked()
                                {
                                    self.printers.mismatch = None;
                                    self.select_printer(profile.id);
                                    self.send_to_printer(&mname, start, true);
                                }
                                if ui.button("Send anyway").clicked() {
                                    self.printers.mismatch = None;
                                    self.send_to_printer(&mname, start, true);
                                }
                                if ui.button("Cancel").clicked() {
                                    self.printers.mismatch = None;
                                }
                            });
                        });
                    ui.add_space(8.0);
                }

                // If Add/Edit form is active, show it here
                if self.printers.form.is_some() {
                    egui::ScrollArea::vertical()
                        .id_salt("device_form_scroll")
                        .show(ui, |ui| {
                            self.printer_form(ui);
                        });
                    return;
                }

                let selected_printer = self.printers.selected.as_ref().and_then(|sel| {
                    self.printers.saved.iter().find(|p| p.name == *sel).cloned()
                });

                let Some(printer) = selected_printer else {
                    egui::Frame::group(ui.style())
                        .inner_margin(egui::Margin::same(24))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.heading(format!("{}  Printer Control Dashboard", icon::PRINTER));
                            ui.add_space(6.0);
                            ui.label("Monitor and control your networked resin printers directly inside Amber: live telemetry, camera feed, Z-axis jog & home, UV exposure test & vat clean, on-printer file manager, and command console.");
                            ui.add_space(12.0);
                            ui.horizontal(|ui| {
                                if ui
                                    .button(format!("{}  Scan local network", icon::MAGNIFYING_GLASS))
                                    .clicked()
                                {
                                    self.printers.found = None;
                                    self.printers.scan = Some(std::thread::spawn(|| {
                                        remote::scan(Duration::from_secs(2), &[])
                                    }));
                                }
                                if ui
                                    .button(format!("{}  Add printer manually", icon::PLUS))
                                    .clicked()
                                {
                                    self.printers.form =
                                        Some(Form::new(Printer::new("", Kind::Sdcp3, ""), None));
                                }
                            });
                            ui.add_space(12.0);
                            ui.weak("Supported protocols: Elegoo/Chitu SDCP 3 (Saturn 4 Ultra, Mars 5 Ultra), SDCP 1 (Saturn 3 Ultra), Chitu UDP (Photon, Photon S, Phrozen Shuffle), Anycubic WiFi (Mono X / 6K / SE), Creality HALOT, PrusaLink (SL1/SL1S), and NanoDLP.");
                        });
                    return;
                };

                let Some(watch) = self.printers.watch(&printer.name) else {
                    return;
                };
                let seen = watch.seen();
                let s = &seen.snapshot;
                let can = printer.kind.can();
                let name = printer.name.clone();
                let busy = seen.working.is_some() || seen.sending.is_some();
                let online = seen.online && !busy;
                let warn = ui.visuals().warn_fg_color;
                let err_col = ui.visuals().error_fg_color;
                let accent = egui::Color32::from_rgb(224, 122, 47);

                // Top Header Strip for Selected Printer
                egui::Frame::group(ui.style())
                    .inner_margin(egui::Margin::same(10))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal_wrapped(|ui| {
                            let (dot, colour) = if !seen.online {
                                (icon::WARNING_CIRCLE, warn)
                            } else if s.state == State::Error {
                                (icon::WARNING_CIRCLE, err_col)
                            } else if s.state.active() {
                                (icon::CIRCLE, accent)
                            } else {
                                (icon::CHECK_CIRCLE, egui::Color32::from_rgb(90, 170, 90))
                            };
                            ui.colored_label(colour, egui::RichText::new(dot).size(18.0));
                            ui.label(egui::RichText::new(&printer.name).strong().size(18.0));
                            ui.weak(format!("{} · {}", printer.kind.short(), printer.host));
                            if !printer.machine.is_empty() {
                                ui.weak(format!("· {}", machine_name(&printer.machine)));
                            }
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui
                                    .little_button(format!("{} Forget", icon::TRASH))
                                    .clicked()
                                {
                                    acts.push(Act::Remove(name.clone()));
                                }
                                if ui
                                    .little_button(format!("{} Edit", icon::PENCIL_SIMPLE))
                                    .clicked()
                                {
                                    acts.push(Act::Edit(name.clone()));
                                }
                                if let Some(url) = printer.web_url()
                                    && ui
                                        .little_button(format!(
                                            "{} Open Web UI",
                                            icon::ARROW_SQUARE_OUT
                                        ))
                                        .on_hover_text(&url)
                                        .clicked()
                                {
                                    ui.ctx().open_url(egui::OpenUrl::new_tab(url));
                                }
                            });
                        });
                    });

                ui.add_space(8.0);

                // Main 2-Column Scrollable Dashboard Grid
                egui::ScrollArea::vertical()
                    .id_salt("device_main_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let avail = ui.available_width();
                        let two_col = avail >= 760.0;
                        let col_gap = 10.0;
                        let left_w = if two_col {
                            (avail - col_gap) * 0.52
                        } else {
                            avail
                        };
                        let right_w = if two_col {
                            (avail - col_gap) * 0.48
                        } else {
                            avail
                        };

                        let render_left = |app: &mut AmberApp, acts: &mut Vec<Act>, ui: &mut egui::Ui| {
                            // -------------------------------------------
                            // Card 1: Print Status, Controls & Telemetry
                            // -------------------------------------------
                            egui::Frame::group(ui.style())
                                .inner_margin(egui::Margin::same(12))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.label(
                                        egui::RichText::new(format!(
                                            "{}  Status & Print Control",
                                            icon::GAUGE
                                        ))
                                        .strong()
                                        .size(14.0),
                                    );
                                    ui.separator();

                                    if let Some(why) = &seen.unreachable {
                                        ui.colored_label(warn, format!("{why} · retrying…"));
                                    } else if seen.checked.is_none() {
                                        ui.horizontal(|ui| {
                                            ui.spinner();
                                            ui.label("Connecting to printer…");
                                        });
                                    } else {
                                        ui.label(
                                            egui::RichText::new(remote::headline(s))
                                                .strong()
                                                .size(15.0),
                                        );
                                        if let Some(frac) = s.fraction().filter(|_| s.state.active()) {
                                            ui.add_space(4.0);
                                            ui.add(
                                                egui::ProgressBar::new(frac)
                                                    .desired_height(18.0)
                                                    .show_percentage(),
                                            );
                                        }
                                        if let Some(words) = remote::progress_words(s) {
                                            ui.add_space(2.0);
                                            ui.label(words);
                                        }
                                        if let Some(problem) = &s.problem {
                                            ui.add_space(4.0);
                                            ui.colored_label(err_col, problem);
                                        }
                                    }

                                    if let Some(working) = &seen.working {
                                        ui.add_space(4.0);
                                        ui.horizontal(|ui| {
                                            ui.spinner();
                                            ui.label(working);
                                            if seen.light && ui.button("Turn light off").clicked() {
                                                acts.push(Act::Cancel(name.clone()));
                                            }
                                        });
                                    }
                                    if let Some(sending) = &seen.sending {
                                        let f = sending.done as f32 / sending.total.max(1) as f32;
                                        let secs = sending.started.elapsed().as_secs_f64().max(0.001);
                                        ui.add_space(4.0);
                                        ui.horizontal(|ui| {
                                            ui.add(
                                                egui::ProgressBar::new(f)
                                                    .desired_width((ui.available_width() - 80.0).max(120.0))
                                                    .text(format!(
                                                        "Uploading {}: {:.1}/{:.1} MB ({:.1} MB/s)",
                                                        sending.name,
                                                        mb(sending.done),
                                                        mb(sending.total),
                                                        mb(sending.done) / secs
                                                    )),
                                            );
                                            if ui.button("Cancel").clicked() {
                                                acts.push(Act::Cancel(name.clone()));
                                            }
                                        });
                                    }
                                    if app
                                        .printers
                                        .writing
                                        .as_ref()
                                        .is_some_and(|w| w.printer == name)
                                    {
                                        ui.horizontal(|ui| {
                                            ui.spinner();
                                            ui.label("Preparing sliced file…");
                                        });
                                    }

                                    ui.add_space(8.0);
                                    // Print Action Buttons
                                    ui.horizontal_wrapped(|ui| {
                                        let state = s.state;
                                        if can.pause
                                            && matches!(state, State::Printing)
                                            && ui
                                                .add_enabled(
                                                    online,
                                                    egui::Button::new(format!(
                                                        "{}  Pause",
                                                        icon::PAUSE
                                                    )),
                                                )
                                                .clicked()
                                        {
                                            acts.push(Act::Order(name.clone(), Order::Pause));
                                        }
                                        if can.resume
                                            && matches!(state, State::Paused | State::Pausing)
                                            && ui
                                                .add_enabled(
                                                    online,
                                                    egui::Button::new(format!(
                                                        "{}  Resume",
                                                        icon::PLAY
                                                    )),
                                                )
                                                .clicked()
                                        {
                                            acts.push(Act::Order(name.clone(), Order::Resume));
                                        }
                                        if can.stop
                                            && state.active()
                                            && ui
                                                .add_enabled(
                                                    online,
                                                    egui::Button::new(format!(
                                                        "{}  Stop Print",
                                                        icon::STOP
                                                    )),
                                                )
                                                .clicked()
                                        {
                                            acts.push(Act::AskStop(name.clone()));
                                        }
                                        if can.send {
                                            let can_start = !app.doc.objects.is_empty()
                                                && app.job.is_none()
                                                && !busy
                                                && !state.active();
                                            if ui
                                                .add_enabled(
                                                    can_start,
                                                    egui::Button::new(format!(
                                                        "{}  Send & Print Plate",
                                                        icon::PAPER_PLANE_TILT
                                                    ))
                                                    .fill(accent),
                                                )
                                                .on_hover_text("Slice current plate if needed, upload, and start printing")
                                                .clicked()
                                            {
                                                acts.push(Act::Send(name.clone(), true));
                                            }
                                            if ui
                                                .add_enabled(
                                                    !app.doc.objects.is_empty()
                                                        && app.job.is_none()
                                                        && !busy,
                                                    egui::Button::new(format!(
                                                        "{}  Upload Plate",
                                                        icon::UPLOAD_SIMPLE
                                                    )),
                                                )
                                                .on_hover_text("Slice current plate if needed and upload without starting")
                                                .clicked()
                                            {
                                                acts.push(Act::Send(name.clone(), false));
                                            }
                                        }
                                    });

                                    if app.printers.stopping.as_deref() == Some(name.as_str()) {
                                        ui.add_space(6.0);
                                        ui.horizontal(|ui| {
                                            ui.colored_label(
                                                warn,
                                                "Stop the active print? It cannot be resumed.",
                                            );
                                            if ui.button("Confirm Stop").clicked() {
                                                acts.push(Act::Order(name.clone(), Order::Stop));
                                            }
                                            if ui.button("Cancel").clicked() {
                                                app.printers.stopping = None;
                                            }
                                        });
                                    }

                                    // Live Telemetry Grid
                                    if !s.details.is_empty() {
                                        ui.add_space(8.0);
                                        ui.separator();
                                        ui.label(egui::RichText::new("Telemetry").strong().size(12.5));
                                        ui.add_space(4.0);
                                        egui::Grid::new("device_telemetry_grid")
                                            .num_columns(2)
                                            .spacing([18.0, 4.0])
                                            .striped(true)
                                            .show(ui, |ui| {
                                                for (k, v) in &s.details {
                                                    ui.weak(k);
                                                    ui.label(egui::RichText::new(v).strong());
                                                    ui.end_row();
                                                }
                                            });
                                    }
                                });

                            ui.add_space(10.0);

                            // -------------------------------------------
                            // Card 2: Z-Axis Motion & UV / LCD Maintenance
                            // -------------------------------------------
                            egui::Frame::group(ui.style())
                                .inner_margin(egui::Margin::same(12))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.label(
                                        egui::RichText::new(format!(
                                            "{}  Motion & UV Maintenance",
                                            icon::SLIDERS_HORIZONTAL
                                        ))
                                        .strong()
                                        .size(14.0),
                                    );
                                    ui.separator();

                                    let idle_ready = online && !s.state.active();

                                    // Z-Axis Jog Controls
                                    ui.label(egui::RichText::new("Z-Axis Build Plate").strong().size(12.5));
                                    if !can.jog_z && !can.home_z {
                                        ui.weak(format!(
                                            "{} does not expose network Z-axis motion commands.",
                                            printer.kind.short()
                                        ));
                                    } else {
                                        ui.add_enabled_ui(idle_ready, |ui| {
                                            ui.horizontal_wrapped(|ui| {
                                                ui.weak("Raise:");
                                                for step in [50.0f32, 10.0, 1.0, 0.1] {
                                                    let lbl = if step >= 1.0 {
                                                        format!("+{step:.0} mm")
                                                    } else {
                                                        format!("+{step:.1} mm")
                                                    };
                                                    if ui.button(lbl).clicked() {
                                                        acts.push(Act::Order(
                                                            name.clone(),
                                                            Order::JogZ(step),
                                                        ));
                                                    }
                                                }
                                            });
                                            ui.horizontal_wrapped(|ui| {
                                                ui.weak("Lower:");
                                                for step in [-0.1f32, -1.0, -10.0, -50.0] {
                                                    let lbl = if step <= -1.0 {
                                                        format!("{step:.0} mm")
                                                    } else {
                                                        format!("{step:.1} mm")
                                                    };
                                                    if ui.button(lbl).clicked() {
                                                        acts.push(Act::Order(
                                                            name.clone(),
                                                            Order::JogZ(step),
                                                        ));
                                                    }
                                                }
                                                if can.home_z
                                                    && ui
                                                        .button(format!("{}  Home Z", icon::HOUSE))
                                                        .clicked()
                                                {
                                                    acts.push(Act::Order(name.clone(), Order::HomeZ));
                                                }
                                            });
                                        });
                                        if s.state.active() {
                                            ui.weak("Motion controls locked while a print is active.");
                                        }
                                    }

                                    ui.add_space(8.0);
                                    ui.separator();

                                    // UV / LCD Tools
                                    ui.label(egui::RichText::new("LCD / UV Tools").strong().size(12.5));
                                    if !can.exposure_test && !can.vat_clean {
                                        ui.weak(format!(
                                            "{} does not expose network LCD exposure or vat clean commands.",
                                            printer.kind.short()
                                        ));
                                    } else {
                                        ui.horizontal_wrapped(|ui| {
                                            ui.weak("Duration:");
                                            for sec in [5u32, 10, 15, 30, 60] {
                                                if ui
                                                    .selectable_label(
                                                        app.printers.uv_seconds == sec,
                                                        format!("{sec} s"),
                                                    )
                                                    .clicked()
                                                {
                                                    app.printers.uv_seconds = sec;
                                                }
                                            }
                                        });
                                        ui.add_space(4.0);
                                        ui.add_enabled_ui(idle_ready, |ui| {
                                            ui.horizontal_wrapped(|ui| {
                                                if can.exposure_test
                                                    && ui
                                                        .button(format!(
                                                            "{}  Exposure Test ({} s)",
                                                            icon::SUN,
                                                            app.printers.uv_seconds
                                                        ))
                                                        .clicked()
                                                {
                                                    app.printers.uv_confirm =
                                                        Some((name.clone(), false));
                                                }
                                                if can.vat_clean
                                                    && ui
                                                        .button(format!(
                                                            "{}  Vat Clean ({} s)",
                                                            icon::SPARKLE,
                                                            app.printers.uv_seconds
                                                        ))
                                                        .clicked()
                                                {
                                                    app.printers.uv_confirm =
                                                        Some((name.clone(), true));
                                                }
                                            });
                                        });
                                        if let Some((cname, is_clean)) =
                                            app.printers.uv_confirm.clone()
                                            && cname == name
                                        {
                                            ui.add_space(4.0);
                                            let msg = if is_clean {
                                                format!(
                                                    "Run Vat Clean for {} s? Ensure the build plate is removed or raised.",
                                                    app.printers.uv_seconds
                                                )
                                            } else {
                                                format!(
                                                    "Fire UV LCD Exposure Test for {} s? Keep cover closed or wear UV protection.",
                                                    app.printers.uv_seconds
                                                )
                                            };
                                            ui.colored_label(warn, msg);
                                            ui.horizontal(|ui| {
                                                if ui.button("Confirm & Run").clicked() {
                                                    let secs = app.printers.uv_seconds;
                                                    app.printers.uv_confirm = None;
                                                    acts.push(Act::Order(
                                                        name.clone(),
                                                        if is_clean {
                                                            Order::VatClean(secs)
                                                        } else {
                                                            Order::ExposureTest(secs)
                                                        },
                                                    ));
                                                }
                                                if ui.button("Cancel").clicked() {
                                                    app.printers.uv_confirm = None;
                                                }
                                            });
                                        }
                                    }
                                });
                        };

                        let render_right = |app: &mut AmberApp, acts: &mut Vec<Act>, ui: &mut egui::Ui| {
                            // -------------------------------------------
                            // Card 3: Embedded Live Camera Feed
                            // -------------------------------------------
                            let has_custom_cam = !printer.camera.trim().is_empty();
                            if can.camera || has_custom_cam {
                                egui::Frame::group(ui.style())
                                    .inner_margin(egui::Margin::same(12))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.label(
                                            egui::RichText::new(format!(
                                                "{}  Live Camera",
                                                icon::VIDEO_CAMERA
                                            ))
                                            .strong()
                                            .size(14.0),
                                        );
                                        ui.separator();
                                        app.inline_camera_panel(ui, &name);
                                    });
                                ui.add_space(10.0);
                            }

                            // -------------------------------------------
                            // Card 4: On-Printer File Manager
                            // -------------------------------------------
                            if can.files {
                                egui::Frame::group(ui.style())
                                    .inner_margin(egui::Margin::same(12))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.horizontal(|ui| {
                                            ui.label(
                                                egui::RichText::new(format!(
                                                    "{}  Printer Files",
                                                    icon::FOLDER_OPEN
                                                ))
                                                .strong()
                                                .size(14.0),
                                            );
                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| {
                                                    if ui
                                                        .add_enabled(
                                                            online,
                                                            egui::Button::new(format!(
                                                                "{} Refresh",
                                                                icon::ARROWS_CLOCKWISE
                                                            ))
                                                            .small(),
                                                        )
                                                        .clicked()
                                                    {
                                                        acts.push(Act::Order(
                                                            name.clone(),
                                                            Order::Files,
                                                        ));
                                                    }
                                                },
                                            );
                                        });
                                        ui.separator();
                                        ui.add(
                                            egui::TextEdit::singleline(
                                                &mut app.printers.file_filter,
                                            )
                                            .hint_text("Filter files…")
                                            .desired_width(ui.available_width()),
                                        ).named("Filter files");
                                        ui.add_space(4.0);

                                        match &seen.files {
                                            None => {
                                                ui.horizontal(|ui| {
                                                    ui.weak("File list not loaded yet.");
                                                    if online
                                                        && ui.little_button("Load files").clicked()
                                                    {
                                                        acts.push(Act::Order(
                                                            name.clone(),
                                                            Order::Files,
                                                        ));
                                                    }
                                                });
                                            }
                                            Some(files) if files.is_empty() => {
                                                ui.weak("No print files stored on printer.");
                                            }
                                            Some(files) => {
                                                let q = app.printers.file_filter.to_lowercase();
                                                let filtered: Vec<&RemoteFile> = files
                                                    .iter()
                                                    .filter(|f| {
                                                        q.is_empty()
                                                            || f.name.to_lowercase().contains(&q)
                                                    })
                                                    .collect();
                                                egui::ScrollArea::vertical()
                                                    .id_salt("device_files_scroll")
                                                    .max_height(210.0)
                                                    .show(ui, |ui| {
                                                        egui::Grid::new("device_files_grid")
                                                            .num_columns(3)
                                                            .spacing([8.0, 4.0])
                                                            .striped(true)
                                                            .show(ui, |ui| {
                                                                for file in filtered {
                                                                    ui.label(&file.name);
                                                                    if let Some(sz) = file.size {
                                                                        ui.weak(format!(
                                                                            "{:.1} MB",
                                                                            mb(sz)
                                                                        ));
                                                                    } else {
                                                                        ui.weak("");
                                                                    }
                                                                    ui.horizontal(|ui| {
                                                                        if can.start
                                                                            && ui
                                                                                .add_enabled(
                                                                                    online
                                                                                        && !s
                                                                                            .state
                                                                                            .active(),
                                                                                    egui::Button::new(
                                                                                        "Print",
                                                                                    )
                                                                                    .small(),
                                                                                )
                                                                                .clicked()
                                                                        {
                                                                            acts.push(Act::Order(
                                                                                name.clone(),
                                                                                Order::Start(
                                                                                    file.id.clone(),
                                                                                ),
                                                                            ));
                                                                        }
                                                                        if can.delete
                                                                            && ui
                                                                                .add_enabled(
                                                                                    online,
                                                                                    egui::Button::new(
                                                                                        icon::TRASH,
                                                                                    )
                                                                                    .small(),
                                                                                )
                                                                                .on_hover_text(
                                                                                    "Delete file",
                                                                                )
                                                                                .clicked()
                                                                        {
                                                                            app.printers
                                                                                .delete_confirm =
                                                                                Some((
                                                                                    name.clone(),
                                                                                    (*file).clone(),
                                                                                ));
                                                                        }
                                                                    });
                                                                    ui.end_row();
                                                                }
                                                            });
                                                    });
                                            }
                                        }
                                        if let Some((dname, dfile)) =
                                            app.printers.delete_confirm.clone()
                                            && dname == name
                                        {
                                            ui.add_space(4.0);
                                            ui.horizontal(|ui| {
                                                ui.colored_label(
                                                    warn,
                                                    format!("Delete {}?", dfile.name),
                                                );
                                                if ui.little_button("Confirm Delete").clicked() {
                                                    app.printers.delete_confirm = None;
                                                    acts.push(Act::Order(
                                                        name.clone(),
                                                        Order::Delete(dfile),
                                                    ));
                                                }
                                                if ui.little_button("Cancel").clicked() {
                                                    app.printers.delete_confirm = None;
                                                }
                                            });
                                        }
                                    });
                                ui.add_space(10.0);
                            }

                            // -------------------------------------------
                            // Card 5: Command Console / Terminal
                            // -------------------------------------------
                            if can.console {
                                egui::Frame::group(ui.style())
                                    .inner_margin(egui::Margin::same(12))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.label(
                                            egui::RichText::new(format!(
                                                "{}  Command Console",
                                                icon::TERMINAL_WINDOW
                                            ))
                                            .strong()
                                            .size(14.0),
                                        );
                                        ui.separator();

                                        // Quick protocol macro buttons
                                        let macros: &[(&str, &str)] = match printer.kind {
                                            Kind::ChituUdp | Kind::NanoDlp => &[
                                                ("M114", "Position"),
                                                ("M27", "Status"),
                                                ("M4002", "Firmware"),
                                                ("M20", "Files"),
                                            ],
                                            Kind::Sdcp3 | Kind::Sdcp1 => &[
                                                ("0", "Status"),
                                                ("1", "Attributes"),
                                                ("258 {\"Url\":\"/local/\"}", "Files"),
                                            ],
                                            Kind::Anycubic => &[
                                                ("getstatus", "Status"),
                                                ("sysinfo", "SysInfo"),
                                                ("getfile", "Files"),
                                            ],
                                            _ => &[],
                                        };
                                        if !macros.is_empty() {
                                            ui.horizontal_wrapped(|ui| {
                                                ui.weak("Quick:");
                                                for &(cmd, label) in macros {
                                                    if ui
                                                        .add_enabled(
                                                            online,
                                                            egui::Button::new(label).small(),
                                                        )
                                                        .on_hover_text(cmd)
                                                        .clicked()
                                                    {
                                                        acts.push(Act::Order(
                                                            name.clone(),
                                                            Order::Command(cmd.to_string()),
                                                        ));
                                                    }
                                                }
                                            });
                                            ui.add_space(4.0);
                                        }

                                        // Terminal transcript
                                        egui::Frame::new()
                                            .fill(ui.visuals().extreme_bg_color)
                                            .corner_radius(4.0)
                                            .inner_margin(egui::Margin::same(8))
                                            .show(ui, |ui| {
                                                ui.set_width(ui.available_width());
                                                egui::ScrollArea::vertical()
                                                    .id_salt("device_console_scroll")
                                                    .max_height(170.0)
                                                    .stick_to_bottom(true)
                                                    .show(ui, |ui| {
                                                        if seen.console.is_empty() {
                                                            ui.weak("No commands sent yet.");
                                                        } else {
                                                            for (out, line) in &seen.console {
                                                                let col = if *out {
                                                                    accent
                                                                } else if line.starts_with("Error:")
                                                                {
                                                                    err_col
                                                                } else {
                                                                    ui.visuals().text_color()
                                                                };
                                                                let prefix =
                                                                    if *out { "> " } else { "" };
                                                                ui.label(
                                                                    egui::RichText::new(format!(
                                                                        "{prefix}{line}"
                                                                    ))
                                                                    .monospace()
                                                                    .size(11.5)
                                                                    .color(col),
                                                                );
                                                            }
                                                        }
                                                    });
                                            });

                                        ui.add_space(6.0);
                                        let hint = match printer.kind {
                                            Kind::Sdcp3 | Kind::Sdcp1 => {
                                                "SDCP command (e.g. 0 or 258 {\"Url\":\"/local/\"})"
                                            }
                                            Kind::Anycubic => "Anycubic command (e.g. getstatus)",
                                            _ => "G-code command (e.g. M114, G28 Z0)",
                                        };
                                        ui.horizontal(|ui| {
                                            let resp = ui.add(
                                                egui::TextEdit::singleline(
                                                    &mut app.printers.console_input,
                                                )
                                                .hint_text(hint)
                                                .desired_width((ui.available_width() - 68.0).max(120.0)),
                                            ).named("Command");
                                            let submit = (resp.lost_focus()
                                                && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                                                || ui
                                                    .add_enabled(
                                                        online
                                                            && !app
                                                                .printers
                                                                .console_input
                                                                .trim()
                                                                .is_empty(),
                                                        egui::Button::new("Send"),
                                                    )
                                                    .clicked();
                                            if submit && online {
                                                let cmd =
                                                    std::mem::take(&mut app.printers.console_input);
                                                if !cmd.trim().is_empty() {
                                                    acts.push(Act::Order(
                                                        name.clone(),
                                                        Order::Command(cmd),
                                                    ));
                                                }
                                            }
                                        });
                                    });
                                ui.add_space(10.0);
                            }

                            // -------------------------------------------
                            // Card 6: Recent Activity Log
                            // -------------------------------------------
                            if !app.printers.log.is_empty() {
                                egui::CollapsingHeader::new(format!(
                                    "{}  Activity Log ({})",
                                    icon::CLOCK_COUNTER_CLOCKWISE,
                                    app.printers.log.len()
                                ))
                                .default_open(false)
                                .show(ui, |ui| {
                                    for (_, what, bad) in app.printers.log.iter().rev().take(15) {
                                        if *bad {
                                            ui.colored_label(warn, what);
                                        } else {
                                            ui.weak(what);
                                        }
                                    }
                                });
                            }
                        };

                        if two_col {
                            ui.horizontal_top(|ui| {
                                ui.vertical(|ui| {
                                    ui.set_width(left_w);
                                    render_left(self, &mut acts, ui);
                                });
                                ui.add_space(col_gap);
                                ui.vertical(|ui| {
                                    ui.set_width(right_w);
                                    render_right(self, &mut acts, ui);
                                });
                            });
                        } else {
                            render_left(self, &mut acts, ui);
                            ui.add_space(10.0);
                            render_right(self, &mut acts, ui);
                        }
                    });
            });
        });

        for act in acts {
            self.printer_act(act);
        }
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
            Act::Cancel(name) => {
                if let Some(watch) = self.printers.watch(&name) {
                    watch.cancel();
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
