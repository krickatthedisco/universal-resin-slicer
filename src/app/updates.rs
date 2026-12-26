//! New versions in the window: the daily look, the strip that says one is
//! ready, and Help › Updates.

use super::*;
use crate::update::{self, Memory, Mode, Newer, Progress, Version};
use std::sync::mpsc::{Receiver, TryRecvError, channel};

#[derive(Clone, Default)]
enum State {
    /// Nothing asked yet.
    #[default]
    Quiet,
    Asking,
    Newest,
    Found(Newer),
    Fetching(Version),
    /// In place, and there from the next start.
    Ready(Version),
    Trouble(String),
}

enum Told {
    Newer(Result<Option<Newer>, String>),
    Installed(Version, Result<(), String>),
    Back(Version, Result<(), String>),
}

pub(super) struct Updates {
    memory: Memory,
    state: State,
    /// The version found last, for its notes.
    newer: Option<Newer>,
    job: Option<(Receiver<Told>, Arc<Progress>)>,
    /// The look now under way is Amber's own, not a person's: trouble with
    /// it is kept quiet.
    by_itself: bool,
    /// The daily look has been thought about.
    begun: bool,
    /// The strip was sent away.
    hidden: bool,
    open: bool,
}

impl Updates {
    pub fn new() -> Self {
        Self {
            memory: Memory::load(),
            state: State::Quiet,
            newer: None,
            job: None,
            by_itself: false,
            begun: false,
            hidden: false,
            open: false,
        }
    }

    /// Closes Help › Updates; false when it was not open.
    pub fn close(&mut self) -> bool {
        std::mem::take(&mut self.open)
    }

    pub fn working(&self) -> bool {
        self.job.is_some()
    }

    fn start(
        &mut self,
        ctx: &egui::Context,
        work: impl FnOnce(&Progress) -> Told + Send + 'static,
    ) {
        let (send, receive) = channel();
        let progress = Arc::new(Progress::default());
        let (ctx, watched) = (ctx.clone(), Arc::clone(&progress));
        std::thread::spawn(move || {
            let _ = send.send(work(&watched));
            ctx.request_repaint();
        });
        self.job = Some((receive, progress));
    }

    fn look(&mut self, ctx: &egui::Context, by_itself: bool) {
        self.by_itself = by_itself;
        self.state = State::Asking;
        self.start(ctx, |_| Told::Newer(update::check()));
    }

    fn install(&mut self, ctx: &egui::Context, newer: Newer) {
        self.state = State::Fetching(newer.version);
        self.start(ctx, move |progress| {
            Told::Installed(newer.version, update::install(&newer, progress))
        });
    }

    /// The daily look, and what came of the job under way. Returns what the
    /// status bar should say, if anything.
    fn poll(&mut self, ctx: &egui::Context) -> Option<String> {
        if !self.begun {
            self.begun = true;
            #[cfg(not(target_os = "android"))]
            let driven = drive::on();
            #[cfg(target_os = "android")]
            let driven = false;
            if !driven || update::on_trial() {
                std::thread::spawn(update::tidy);
                if self.memory.due() && !cfg!(test) {
                    self.look(ctx, true);
                }
            }
        }
        let (receive, _) = self.job.as_ref()?;
        let told = match receive.try_recv() {
            Ok(told) => told,
            Err(TryRecvError::Empty) => {
                // For the bar that shows how far it is.
                if matches!(self.state, State::Fetching(_)) {
                    ctx.request_repaint_after(std::time::Duration::from_millis(200));
                }
                return None;
            }
            Err(TryRecvError::Disconnected) => {
                self.job = None;
                self.state = State::Trouble("The update stopped unexpectedly".into());
                return None;
            }
        };
        self.job = None;
        self.hidden = false;
        match told {
            Told::Newer(Ok(found)) => {
                // Another window, or the command line, may have changed it.
                let mode = self.memory.mode;
                self.memory = Memory::load();
                self.memory.mode = mode;
                self.memory.mark_checked();
                self.newer.clone_from(&found);
                let Some(newer) = found else {
                    self.state = State::Newest;
                    return None;
                };
                let skipped = self.memory.skip == newer.version.to_string();
                if self.by_itself && skipped {
                    self.state = State::Quiet;
                } else if self.by_itself && mode == Mode::Auto && newer.installs() {
                    self.install(ctx, newer);
                } else {
                    self.state = State::Found(newer);
                }
                None
            }
            Told::Newer(Err(why)) => {
                self.state = if self.by_itself {
                    State::Quiet
                } else {
                    State::Trouble(why)
                };
                None
            }
            Told::Installed(version, Ok(())) => {
                self.memory = Memory::load();
                self.state = State::Ready(version);
                Some(format!("Amber {version} is installed · it opens next time"))
            }
            Told::Installed(_, Err(why)) => {
                let mode = self.memory.mode;
                self.memory = Memory::load();
                self.memory.mode = mode;
                self.state = State::Trouble(why);
                None
            }
            Told::Back(version, Ok(())) => {
                // Not to be put straight back by the next daily look.
                self.memory = Memory::load();
                self.memory.skip = crate::VERSION.into();
                self.memory.save();
                self.state = State::Ready(version);
                Some(format!("Amber {version} is back · it opens next time"))
            }
            Told::Back(_, Err(why)) => {
                self.state = State::Trouble(why);
                None
            }
        }
    }

    /// Something to say above the plate.
    fn strip(&self) -> bool {
        !self.hidden
            && match &self.state {
                State::Ready(_) => true,
                State::Found(_) => !self.open,
                State::Trouble(_) => self.by_itself && self.newer.is_some() && !self.open,
                _ => false,
            }
    }
}

impl AmberApp {
    pub(super) fn poll_updates(&mut self, ctx: &egui::Context) {
        if let Some(said) = self.updates.poll(ctx) {
            self.status = said;
        }
    }

    pub(super) fn open_updates(&mut self, ctx: &egui::Context) {
        self.updates.open = true;
        if !self.updates.working()
            && matches!(
                self.updates.state,
                State::Quiet | State::Newest | State::Trouble(_)
            )
        {
            self.updates.look(ctx, false);
        }
    }

    fn restart(&mut self, ctx: &egui::Context) {
        update::start_again_later();
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    pub(super) fn updates_strip(&mut self, ui: &mut egui::Ui) {
        if !self.updates.strip() {
            return;
        }
        let ctx = ui.ctx().clone();
        egui::Panel::top("updates").show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    egui::RichText::new(egui_phosphor::regular::ARROW_CIRCLE_UP)
                        .color(ui.visuals().selection.bg_fill),
                );
                match self.updates.state.clone() {
                    State::Ready(version) => {
                        ui.label(format!("Amber {version} is ready and opens next time"));
                        if ui
                            .button("Restart now")
                            .on_hover_text("Your plate is kept and opens again")
                            .clicked()
                        {
                            self.restart(&ctx);
                        }
                    }
                    State::Found(newer) => {
                        ui.label(format!("Amber {} is out", newer.version));
                        self.get_button(ui, &newer);
                        if ui
                            .button("Skip this one")
                            .on_hover_text("Say nothing more until the version after it")
                            .clicked()
                        {
                            self.updates.memory.skip = newer.version.to_string();
                            self.updates.memory.save();
                            self.updates.state = State::Quiet;
                        }
                    }
                    State::Trouble(why) => {
                        if let Some(newer) = &self.updates.newer {
                            ui.label(format!("Amber {} is out · {why}", newer.version));
                        }
                        ui.hyperlink_to("Download page", update::PAGE);
                    }
                    _ => {}
                }
                if self.updates.newer.is_some() && ui.button("What's new").clicked() {
                    self.updates.open = true;
                }
                if ui.button("Later").clicked() {
                    self.updates.hidden = true;
                }
            });
        });
    }

    fn get_button(&mut self, ui: &mut egui::Ui, newer: &Newer) {
        if newer.installs() {
            if ui.button("Install").clicked() {
                let ctx = ui.ctx().clone();
                self.updates.by_itself = false;
                self.updates.install(&ctx, newer.clone());
            }
        } else {
            ui.hyperlink_to("Download page", update::PAGE);
        }
    }

    pub(super) fn updates_window(&mut self, ctx: &egui::Context) {
        if !self.updates.open {
            return;
        }
        let mut open = true;
        touch::window(
            ctx,
            egui::Window::new("Updates")
                .open(&mut open)
                .collapsible(false)
                .resizable(true)
                .default_pos(ctx.content_rect().center() - egui::vec2(210.0, 220.0))
                .default_size([420.0, 340.0]),
            false,
        )
        .show(ctx, |ui| {
            ui.label(format!("This is Amber {}", crate::VERSION));
            ui.separator();
            self.updates_state(ui);
            if let Some(newer) = &self.updates.newer
                && !newer.notes.is_empty()
            {
                ui.separator();
                ui.strong(format!("New in {}", newer.version));
                egui::ScrollArea::vertical()
                    .max_height(220.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| ui.label(&newer.notes));
            }
            ui.separator();
            ui.label("When there is a new version");
            let before = self.updates.memory.mode;
            for (mode, name, hint) in [
                (
                    Mode::Auto,
                    "Install it",
                    "Fetched while you work, and there the next time Amber opens",
                ),
                (Mode::Ask, "Tell me", "Nothing is fetched until you say so"),
                (
                    Mode::Off,
                    "Do nothing",
                    "Amber never looks for one by itself",
                ),
            ] {
                ui.radio_value(&mut self.updates.memory.mode, mode, name)
                    .on_hover_text(hint);
            }
            if self.updates.memory.mode != before {
                self.updates.memory.save();
            }
            ui.weak("Amber asks GitHub once a day · nothing about you or your models is sent");
        });
        self.updates.open = open;
    }

    fn updates_state(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let mut again = false;
        match self.updates.state.clone() {
            State::Quiet => again = ui.button("Look for a new version").clicked(),
            State::Asking => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Looking for a new version");
                });
            }
            State::Newest => {
                ui.label("It is the newest version");
                again = ui.button("Look again").clicked();
            }
            State::Found(newer) => {
                ui.horizontal(|ui| {
                    ui.label(format!("Amber {} is out", newer.version));
                    self.get_button(ui, &newer);
                });
            }
            State::Fetching(version) => {
                let (done, total) = self.updates.job.as_ref().map_or((0, 0), |(_, p)| {
                    use std::sync::atomic::Ordering::Relaxed;
                    (p.done.load(Relaxed), p.total.load(Relaxed))
                });
                if total > 0 && done < total {
                    ui.label(format!("Fetching Amber {version}"));
                    ui.add(
                        egui::ProgressBar::new(done as f32 / total as f32).text(format!(
                            "{} of {} MB",
                            done >> 20,
                            total >> 20
                        )),
                    );
                } else {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(format!("Trying out Amber {version}"));
                    });
                }
                if ui.button("Stop").clicked()
                    && let Some((_, progress)) = &self.updates.job
                {
                    progress
                        .stop
                        .store(true, std::sync::atomic::Ordering::Relaxed);
                }
            }
            State::Ready(version) => {
                ui.label(format!("Amber {version} is ready and opens next time"));
                if ui
                    .button("Restart now")
                    .on_hover_text("Your plate is kept and opens again")
                    .clicked()
                {
                    self.restart(&ctx);
                }
            }
            State::Trouble(why) => {
                ui.label(why);
                ui.horizontal(|ui| {
                    again = ui.button("Try again").clicked();
                    ui.hyperlink_to("Download page", update::PAGE);
                });
            }
        }
        if again {
            self.updates.look(&ctx, false);
        }
        let kept = self.updates.memory.kept();
        if let Some(version) = kept
            && !self.updates.working()
            && !matches!(self.updates.state, State::Ready(_))
            && ui
                .button(format!("Go back to {version}"))
                .on_hover_text("The version you had before this one is still here")
                .clicked()
        {
            self.updates.by_itself = false;
            self.updates.state = State::Fetching(version);
            self.updates
                .start(&ctx, move |_| Told::Back(version, update::go_back(version)));
        }
    }
}
