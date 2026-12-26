//! Amber worked by a program instead of a person: `amber --drive`.
//!
//! The real window opens off the edge of the screen and reads commands from
//! standard input, one a line: `click Scale`, `fill 100% = 150`, `shot a.png`.
//! They become the same clicks and keys a person's would, and each is
//! answered with a line of JSON once Amber has finished what it set off.
//! Buttons and fields are found by the names egui gives screen readers.
//! `amber mcp` offers the same to AI agents. See `docs/testing.md`.

use super::*;
use egui::accesskit::{Role, Toggled};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::io::{BufRead as _, Write as _};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const HELP: &str = "\
click T | doubleclick T | rightclick T | hover T
drag T to T | drag T by DX DY | scroll T DY      scroll down with a DY above 0
fill T = TEXT       click a field, replace what it holds, press Enter
type TEXT | key ctrl+Z | key Escape
list [WORDS]        what is on the screen, or the part of it with WORDS in it
open PATH           open a model, plate or print file
answer PATH         the file or folder the next dialog is to be given
wait SECONDS        let time pass; every command already waits for Amber's work
shot PATH [X Y W H] a picture of the window, or of a part of it
quit
T is a name on the screen (click Scale), a place (click 400 300), or a widget
beside a name (click X > 2 is the second one to the right of X). `Name #2` is
the second of that name. shift+, ctrl+ or alt+ before a command holds that key.
Places are in points from the window's top left corner, as are pictures.";

/// Longer than this and a command is answered with Amber still at work.
const PATIENCE: Duration = Duration::from_secs(300);
/// Set for the window's own process by [`launch`].
const FLAG: &str = "AMBER_DRIVEN";

pub(super) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os(FLAG).is_some())
}

/// Runs `amber --drive`: a second Amber that keeps to itself. Its settings
/// are in a folder of their own, unless `AMBER_DATA` names one, and it asks
/// for files in its own window.
pub fn launch(args: &[String]) -> anyhow::Result<()> {
    let mut own = None;
    let mut command = std::process::Command::new(std::env::current_exe()?);
    command
        .args(args)
        .env(FLAG, "1")
        .env("AMBER_FILE_BROWSER", "1");
    if std::env::var_os("AMBER_DATA").is_none_or(|dir| dir.is_empty()) {
        let dir = std::env::temp_dir().join(format!("amber-drive-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        command.env("AMBER_DATA", &dir);
        own = Some(dir);
    }
    let ended = command.status();
    if let Some(dir) = own {
        let _ = std::fs::remove_dir_all(dir);
    }
    anyhow::ensure!(ended?.success(), "Amber stopped with an error");
    Ok(())
}

/// The window of a driven Amber: off the screen, and never in front.
pub(super) fn aside(window: egui::ViewportBuilder) -> egui::ViewportBuilder {
    if !on() {
        return window;
    }
    window
        .with_position([-20_000.0, 0.0])
        .with_active(false)
        .with_taskbar(false)
}

/// Something on the screen with a name.
#[derive(Clone, Debug)]
struct Seen {
    name: String,
    /// What is in a field that has a name as well.
    holds: Option<String>,
    role: Role,
    rect: egui::Rect,
    off: bool,
    ticked: Option<bool>,
}

impl Seen {
    fn takes_input(&self) -> bool {
        !matches!(
            self.role,
            Role::Label | Role::Unknown | Role::GenericContainer | Role::Window | Role::Image
        )
    }

    fn line(&self) -> String {
        let r = self.rect;
        let mut line = format!(
            "{:?} \"{}\" at {:.0} {:.0} size {:.0} {:.0}",
            self.role,
            self.name,
            r.center().x,
            r.center().y,
            r.width(),
            r.height()
        );
        match self.ticked {
            Some(true) => line += " (on)",
            Some(false) => line += " (off)",
            None => {}
        }
        if let Some(holds) = &self.holds {
            line += &format!(" = \"{holds}\"");
        }
        if self.off {
            line += " (greyed out)";
        }
        line
    }
}

/// Reads off what each frame shows, and keeps links and copied text from
/// reaching the person's browser and clipboard.
struct Reader(Arc<Mutex<Vec<Seen>>>);

impl egui::Plugin for Reader {
    fn debug_name(&self) -> &'static str {
        "amber-drive"
    }

    fn output_hook(&mut self, _: &egui::Context, output: &mut egui::FullOutput) {
        output.platform_output.commands.retain(|c| {
            !matches!(
                c,
                egui::OutputCommand::OpenUrl(_)
                    | egui::OutputCommand::CopyText(_)
                    | egui::OutputCommand::CopyImage(_)
            )
        });
        let Some(update) = &output.platform_output.accesskit_update else {
            return;
        };
        let mut seen: Vec<Seen> = update
            .nodes
            .iter()
            .filter_map(|(_, node)| {
                let b = node.bounds()?;
                let rect = egui::Rect::from_min_max(
                    egui::pos2(b.x0 as f32, b.y0 as f32),
                    egui::pos2(b.x1 as f32, b.y1 as f32),
                );
                // The parts a line of text is drawn in say nothing new.
                if node.role() == Role::TextRun {
                    return None;
                }
                let label = node.label().or_else(|| node.value());
                let name = match node.numeric_value() {
                    // A number's own name is what stands after it.
                    Some(v) => format!("{}{}", short_number(v), label.unwrap_or("")),
                    None => match (label, control(node.role())) {
                        (Some(label), _) if !plain(label).is_empty() => label.to_owned(),
                        // Shown as what it is, so it can be put right.
                        (_, true) => NAMELESS.to_owned(),
                        _ => return None,
                    },
                };
                // A field with a name of its own also says what is in it.
                let holds = node
                    .value()
                    .filter(|_| node.label().is_some() && node.role() == Role::TextInput)
                    .map(str::to_owned);
                Some(Seen {
                    name: plain(&name),
                    holds,
                    role: node.role(),
                    rect,
                    off: node.is_disabled(),
                    ticked: node.toggled().map(|t| t == Toggled::True),
                })
            })
            .filter(|s| !s.name.is_empty() && s.rect.is_positive())
            .collect();
        // As they are read: line by line.
        seen.sort_by(|a, b| {
            let (a, b) = (a.rect.center(), b.rect.center());
            ((a.y / 6.0).round() as i32, a.x as i32).cmp(&((b.y / 6.0).round() as i32, b.x as i32))
        });
        if let Ok(mut all) = self.0.lock() {
            *all = seen;
        }
    }
}

/// How a control nobody gave a name is listed.
const NAMELESS: &str = "(no name)";

/// Whether a person works this kind of thing, so it needs a name.
fn control(role: Role) -> bool {
    matches!(
        role,
        Role::Button
            | Role::CheckBox
            | Role::ComboBox
            | Role::Link
            | Role::RadioButton
            | Role::Slider
            | Role::SpinButton
            | Role::TextInput
            | Role::MultilineTextInput
    )
}

/// A name without the icons in it.
fn plain(name: &str) -> String {
    let words: String = name
        .chars()
        .filter(|c| !('\u{E000}'..='\u{F8FF}').contains(c))
        .collect();
    words.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(super) struct Drive {
    lines: Receiver<String>,
    seen: Arc<Mutex<Vec<Seen>>>,
    now: Option<Doing>,
    finger: Finger,
}

/// A command under way.
struct Doing {
    /// What to put in, a frame at a time.
    frames: VecDeque<Vec<egui::Event>>,
    /// Frames still to let pass, so that what it set off is on the screen.
    settle: u8,
    since: Instant,
    until: Instant,
    result: Value,
    picture: Option<Receiver<Result<Value, String>>>,
}

impl Drive {
    /// Reads commands, if this Amber is a driven one.
    pub fn start(ctx: &egui::Context) -> Option<Self> {
        if !on() {
            return None;
        }
        let seen = Arc::new(Mutex::new(Vec::new()));
        ctx.enable_accesskit();
        ctx.add_plugin(Reader(seen.clone()));
        let (send, lines) = channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            for line in std::io::stdin().lock().lines() {
                let Ok(line) = line else { break };
                if send.send(line).is_err() {
                    return;
                }
                ctx.request_repaint();
            }
            // Nobody is left to ask for anything.
            let _ = send.send("quit".into());
            ctx.request_repaint();
        });
        Some(Self {
            lines,
            seen,
            now: None,
            finger: Finger::default(),
        })
    }

    /// Puts the next of a command's events in, before the frame reads them.
    pub fn step(&mut self, app: &mut AmberApp, ctx: &egui::Context, raw: &mut egui::RawInput) {
        // The person's own mouse and keys are not for this window.
        raw.events.clear();
        raw.hovered_files.clear();
        raw.dropped_files.clear();
        raw.focused = true;
        ctx.enable_accesskit();
        let Some(doing) = &mut self.now else {
            while let Ok(line) = self.lines.try_recv() {
                let line = line.trim();
                if line.is_empty() || line.starts_with("//") {
                    continue;
                }
                match self.begin(app, ctx, line) {
                    Ok(doing) => {
                        self.now = Some(doing);
                        ctx.request_repaint();
                        return;
                    }
                    Err(why) => reply(&json!({ "ok": false, "error": why })),
                }
            }
            ctx.request_repaint_after(Duration::from_millis(250));
            return;
        };
        ctx.request_repaint();
        if let Some(events) = doing.frames.pop_front() {
            raw.events = if super::touch::on() {
                self.finger.touch(events)
            } else {
                events
            };
            return;
        }
        if doing.settle > 0 {
            doing.settle -= 1;
            return;
        }
        if let Some(picture) = &doing.picture {
            match picture.try_recv() {
                Ok(Ok(made)) => doing.result = made,
                Ok(Err(why)) => {
                    reply(&json!({ "ok": false, "error": why }));
                    self.now = None;
                    return;
                }
                Err(_) if doing.since.elapsed() < Duration::from_secs(20) => return,
                Err(_) => {
                    reply(&json!({ "ok": false, "error": "no picture came" }));
                    self.now = None;
                    return;
                }
            }
        }
        let busy = app.at_work();
        if Instant::now() < doing.until || busy && doing.since.elapsed() < PATIENCE {
            return;
        }
        let mut answer = json!({ "ok": true, "status": app.status });
        if !doing.result.is_null() {
            answer["result"] = doing.result.take();
        }
        if busy {
            answer["still_working"] = true.into();
        }
        reply(&answer);
        self.now = None;
        ctx.request_repaint();
    }

    fn begin(&self, app: &mut AmberApp, ctx: &egui::Context, line: &str) -> Result<Doing, String> {
        let (mut verb, rest) = line.split_once(' ').unwrap_or((line, ""));
        let rest = rest.trim();
        let mut held = egui::Modifiers::NONE;
        while let Some((key, after)) = verb.split_once('+') {
            held |= modifier(key).ok_or_else(|| format!("no key called {key}"))?;
            verb = after;
        }
        let mut frames = VecDeque::new();
        let mut wait = Duration::ZERO;
        let mut result = Value::Null;
        let mut picture = None;
        let left = egui::PointerButton::Primary;
        match verb {
            "click" => press(&mut frames, self.find(rest)?, left, held),
            "doubleclick" => {
                let at = self.find(rest)?;
                press(&mut frames, at, left, held);
                press(&mut frames, at, left, held);
            }
            "rightclick" => {
                let button = egui::PointerButton::Secondary;
                press(&mut frames, self.find(rest)?, button, held);
            }
            "hover" => {
                frames.push_back(vec![egui::Event::PointerMoved(self.find(rest)?)]);
                // As long as it takes a tip to show.
                wait = Duration::from_millis(900);
            }
            "drag" => {
                let (from, to) = if let Some((from, by)) = rest.split_once(" by ") {
                    let from = self.find(from)?;
                    (from, from + place(by).ok_or("drag T by DX DY")?.to_vec2())
                } else {
                    let (from, to) = rest
                        .split_once(" to ")
                        .ok_or("drag T to T, or drag T by DX DY")?;
                    (self.find(from)?, self.find(to)?)
                };
                frames.push_back(vec![egui::Event::PointerMoved(from)]);
                frames.push_back(vec![button(from, left, true, held)]);
                for i in 1..=12 {
                    let at = from.lerp(to, i as f32 / 12.0);
                    frames.push_back(vec![egui::Event::PointerMoved(at)]);
                }
                frames.push_back(vec![button(to, left, false, held)]);
            }
            "scroll" => {
                let (target, dy) = rest.rsplit_once(' ').ok_or("scroll T DY")?;
                let dy: f32 = dy.parse().map_err(|_| "scroll T DY")?;
                frames.push_back(vec![egui::Event::PointerMoved(self.find(target)?)]);
                for _ in 0..4 {
                    frames.push_back(vec![egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Point,
                        delta: egui::vec2(0.0, -dy / 4.0),
                        phase: egui::TouchPhase::Move,
                        source: egui::MouseWheelSource::Trackpad,
                        modifiers: held,
                    }]);
                }
                wait = Duration::from_millis(300);
            }
            "fill" => {
                let (target, text) = rest.split_once('=').ok_or("fill T = TEXT")?;
                press(&mut frames, self.find(target)?, left, held);
                frames.push_back(Vec::new());
                strike(&mut frames, egui::Key::A, egui::Modifiers::COMMAND);
                frames.push_back(vec![egui::Event::Text(text.trim().into())]);
                strike(&mut frames, egui::Key::Enter, egui::Modifiers::NONE);
            }
            "type" => frames.push_back(vec![egui::Event::Text(rest.into())]),
            "key" => {
                let mut parts: Vec<&str> = rest.split('+').collect();
                let name = parts.pop().unwrap_or("");
                for part in parts {
                    held |= modifier(part).ok_or_else(|| format!("no key called {part}"))?;
                }
                let key = egui::Key::from_name(name)
                    .or_else(|| egui::Key::from_name(&name.to_ascii_uppercase()))
                    .ok_or_else(|| format!("no key called {name}"))?;
                strike(&mut frames, key, held);
            }
            "list" => {
                let wanted = rest.to_lowercase();
                let seen = self.seen.lock().map_err(|_| "nothing drawn yet")?;
                let lines: Vec<String> = seen
                    .iter()
                    .filter(|s| s.name.to_lowercase().contains(&wanted))
                    .map(Seen::line)
                    .collect();
                result = json!(lines);
            }
            "open" => {
                let path = PathBuf::from(rest);
                if !path.is_file() {
                    return Err(format!("no file {rest}"));
                }
                app.open_files(vec![path]);
            }
            "answer" => crate::files::answer_next(PathBuf::from(rest)),
            "wait" => {
                let s: f32 = rest.parse().map_err(|_| "wait SECONDS")?;
                wait = Duration::from_secs_f32(s.clamp(0.0, 300.0));
            }
            "shot" => picture = Some(shoot(ctx, rest)?),
            "quit" => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            "help" => result = HELP.into(),
            _ => return Err(format!("no command {verb}\n{HELP}")),
        }
        if held != egui::Modifiers::NONE {
            frames.push_front(vec![egui::Event::ModifiersChanged(held)]);
            frames.push_back(vec![egui::Event::ModifiersChanged(egui::Modifiers::NONE)]);
        }
        Ok(Doing {
            frames,
            settle: 4,
            since: Instant::now(),
            until: Instant::now() + wait,
            result,
            picture,
        })
    }

    /// Where on the screen a target is.
    fn find(&self, target: &str) -> Result<egui::Pos2, String> {
        let target = target.trim();
        if let Some(at) = place(target) {
            return Ok(at);
        }
        let seen = self.seen.lock().map_err(|_| "nothing drawn yet")?;
        pick(&seen, target).map(|s| s.rect.center())
    }
}

/// The thing a target names.
fn pick<'a>(seen: &'a [Seen], target: &str) -> Result<&'a Seen, String> {
    let (name, beside) = match target.rsplit_once(" > ") {
        Some((name, n)) => (name, n.trim().parse::<usize>().map_err(|_| "NAME > 1")?),
        None => (target, 0),
    };
    let (name, nth) = match name.rsplit_once('#') {
        Some((name, n)) if n.trim().parse::<usize>().is_ok() => (name, n.trim().parse().unwrap()),
        _ => (name, 1usize),
    };
    let name = plain(name.trim().trim_matches('"')).to_lowercase();
    // The whole name before a part of one, and a button before a label.
    let score = |s: &Seen| {
        let own = s.name.to_lowercase();
        let near = if own == name {
            0
        } else if own.starts_with(&name) {
            2
        } else if own.contains(&name) {
            4
        } else {
            return None;
        };
        Some(near + usize::from(beside == 0 && !s.takes_input()))
    };
    let best = seen.iter().filter_map(score).min();
    let found = best
        .and_then(|best| {
            seen.iter()
                .filter(|s| score(s) == Some(best))
                .nth(nth.max(1) - 1)
        })
        .ok_or_else(|| format!("nothing called \"{name}\" is on the screen · try list"))?;
    if beside == 0 {
        return Ok(found);
    }
    let mut row: Vec<&Seen> = seen
        .iter()
        .filter(|s| {
            s.takes_input()
                && s.rect.left() >= found.rect.right() - 1.0
                && s.rect.y_range().contains(found.rect.center().y)
        })
        .collect();
    row.sort_by(|a, b| a.rect.left().total_cmp(&b.rect.left()));
    row.get(beside - 1)
        .copied()
        .ok_or_else(|| format!("only {} beside \"{name}\"", row.len()))
}

/// Two numbers, as a place or a distance.
fn place(text: &str) -> Option<egui::Pos2> {
    let mut parts = text
        .split([' ', ','])
        .filter(|p| !p.is_empty())
        .map(str::parse::<f32>);
    let (Some(Ok(x)), Some(Ok(y)), None) = (parts.next(), parts.next(), parts.next()) else {
        return None;
    };
    Some(egui::pos2(x, y))
}

fn modifier(name: &str) -> Option<egui::Modifiers> {
    Some(match name.to_ascii_lowercase().as_str() {
        "shift" => egui::Modifiers::SHIFT,
        "ctrl" | "cmd" => egui::Modifiers::COMMAND | egui::Modifiers::CTRL,
        "alt" => egui::Modifiers::ALT,
        _ => return None,
    })
}

fn button(
    pos: egui::Pos2,
    button: egui::PointerButton,
    pressed: bool,
    modifiers: egui::Modifiers,
) -> egui::Event {
    egui::Event::PointerButton {
        pos,
        button,
        pressed,
        modifiers,
    }
}

/// Turns the main mouse button into a finger, for the layout phones get.
/// The system tells egui of both, the finger first.
#[derive(Default)]
struct Finger {
    down: bool,
}

impl Finger {
    fn touch(&mut self, events: Vec<egui::Event>) -> Vec<egui::Event> {
        let mut out = Vec::with_capacity(events.len() * 2);
        for event in events {
            let felt = match event {
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    ..
                } => {
                    self.down = pressed;
                    let phase = if pressed {
                        egui::TouchPhase::Start
                    } else {
                        egui::TouchPhase::End
                    };
                    Some((phase, pos))
                }
                egui::Event::PointerMoved(pos) if self.down => Some((egui::TouchPhase::Move, pos)),
                _ => None,
            };
            if let Some((phase, pos)) = felt {
                out.push(egui::Event::Touch {
                    device_id: egui::TouchDeviceId(1),
                    id: egui::TouchId(1),
                    phase,
                    pos,
                    force: None,
                });
            }
            out.push(event);
        }
        out
    }
}

fn press(
    frames: &mut VecDeque<Vec<egui::Event>>,
    at: egui::Pos2,
    with: egui::PointerButton,
    held: egui::Modifiers,
) {
    frames.push_back(vec![egui::Event::PointerMoved(at)]);
    frames.push_back(vec![button(at, with, true, held)]);
    frames.push_back(vec![button(at, with, false, held)]);
}

fn strike(frames: &mut VecDeque<Vec<egui::Event>>, key: egui::Key, held: egui::Modifiers) {
    for pressed in [true, false] {
        frames.push_back(vec![egui::Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: held,
        }]);
    }
}

/// Asks for a picture of the window, saved a pixel a point so that places in
/// it are places to click.
fn shoot(ctx: &egui::Context, rest: &str) -> Result<Receiver<Result<Value, String>>, String> {
    // Up to four numbers after a path that may itself have spaces.
    let words: Vec<&str> = rest.split(' ').collect();
    let area: Option<Vec<f32>> = (words.len() > 4)
        .then(|| {
            words[words.len() - 4..]
                .iter()
                .map(|w| w.parse().ok())
                .collect()
        })
        .flatten();
    let path = match &area {
        Some(_) => words[..words.len() - 4].join(" "),
        None => rest.to_string(),
    };
    if path.is_empty() {
        return Err("shot PATH [X Y W H]".into());
    }
    let scale = ctx.pixels_per_point();
    let (send, receive) = channel();
    ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(
        egui::ScreenshotCallback::new(move |shot| {
            let save = || -> Result<Value, String> {
                let [w, h] = shot.resolution();
                let pixels = shot.pixels().iter().flat_map(|c| [c.r(), c.g(), c.b()]);
                let whole = image::RgbImage::from_raw(w as u32, h as u32, pixels.collect())
                    .ok_or("the picture came out empty")?;
                let to = |v: u32| ((v as f32 / scale).round() as u32).max(1);
                let filter = image::imageops::FilterType::Triangle;
                let mut small =
                    image::imageops::resize(&whole, to(whole.width()), to(whole.height()), filter);
                if let Some(a) = area {
                    let at = |v: f32, most: u32| (v.max(0.0) as u32).min(most.saturating_sub(1));
                    let (x, y) = (at(a[0], small.width()), at(a[1], small.height()));
                    let (w, h) = (
                        (a[2].max(1.0) as u32).min(small.width() - x),
                        (a[3].max(1.0) as u32).min(small.height() - y),
                    );
                    small = image::imageops::crop_imm(&small, x, y, w, h).to_image();
                }
                small.save(&path).map_err(|e| format!("{path}: {e}"))?;
                Ok(json!({ "picture": path, "width": small.width(), "height": small.height() }))
            };
            let _ = send.send(save());
        }),
    ));
    Ok(receive)
}

fn reply(answer: &Value) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{answer}");
    let _ = out.flush();
}

impl AmberApp {
    /// Whether something is being opened, worked out or written.
    fn at_work(&self) -> bool {
        self.opening.is_some()
            || !self.importing.is_empty()
            || self.job.is_some()
            || self.export.is_some()
            || self.mesh_export.is_some()
            || self.all_export.is_some()
            || self.shaping()
            || self.carrying.working()
            || self.litho.working()
            || self.fixing.working()
            || self.cad.limbs.preparing()
            || self.reading_picture.is_some()
            || self.updates.working()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(name: &str, role: Role, x: f32, y: f32) -> Seen {
        Seen {
            holds: None,
            name: name.into(),
            role,
            rect: egui::Rect::from_center_size(egui::pos2(x, y), egui::vec2(40.0, 20.0)),
            off: false,
            ticked: None,
        }
    }

    #[test]
    fn targets_find_buttons_by_name_and_fields_beside_labels() {
        let all = [
            seen("Scale", Role::Label, 900.0, 10.0),
            seen("Scale", Role::Button, 50.0, 100.0),
            seen("Auto scale", Role::Button, 50.0, 130.0),
            seen("X", Role::Label, 900.0, 200.0),
            seen("100", Role::SpinButton, 950.0, 202.0),
            seen("60", Role::SpinButton, 1000.0, 202.0),
            seen("Y", Role::Label, 900.0, 230.0),
            seen("100", Role::SpinButton, 950.0, 230.0),
        ];
        let at = |t: &str| pick(&all, t).map(|s| s.rect.center());
        assert_eq!(at("scale"), Ok(egui::pos2(50.0, 100.0)));
        assert_eq!(at("\"Auto\""), Ok(egui::pos2(50.0, 130.0)));
        assert_eq!(at("X > 2"), Ok(egui::pos2(1000.0, 202.0)));
        assert_eq!(at("Y > 1"), Ok(egui::pos2(950.0, 230.0)));
        assert_eq!(at("100 #2"), Ok(egui::pos2(950.0, 230.0)));
        assert!(at("Y > 2").is_err() && at("Rotate").is_err());
        assert_eq!(place("12, 34.5"), Some(egui::pos2(12.0, 34.5)));
        assert_eq!(place("12"), None);
        assert_eq!(plain("\u{e123}  Slice"), "Slice");
    }
}
