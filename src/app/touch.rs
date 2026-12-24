//! What a touch screen changes: a layout for phones, menus that scroll,
//! and buttons a finger can hit.

use eframe::egui;

/// Whether fingers are the way in. `AMBER_TOUCH` turns it on elsewhere, to
/// try the phone's layout in a small window on a computer.
pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| cfg!(target_os = "android") || std::env::var_os("AMBER_TOUCH").is_some())
}

#[derive(Default)]
pub(super) struct Touch {
    /// The screen is a phone's: too short for the desktop layout.
    pub compact: bool,
    /// The settings on the right are put away, to give the plate the room.
    pub panel_hidden: bool,
    /// The style last given to egui was for a phone.
    styled: Option<bool>,
    finger: Finger,
    /// What the settings panel last showed.
    pub page: Option<(super::View, super::Tool, u8, bool)>,
}

/// How a screen of this size, in Android's own points, is laid out: whether
/// as a phone, and how far everything is drawn smaller to fit.
fn layout_for(size: egui::Vec2) -> (bool, f32) {
    if size.y < 600.0 || size.x < 900.0 {
        let zoom = (size.x / 800.0).min(size.y / 380.0);
        (true, zoom.clamp(0.6, 1.15))
    } else {
        let zoom = (size.x / 1100.0).min(size.y / 620.0);
        (false, zoom.clamp(0.45, 1.0))
    }
}

impl Touch {
    /// Picks the layout for the screen. A computer keeps its own.
    pub fn fit_screen(&mut self, ctx: &egui::Context) {
        if !on() {
            return;
        }
        let size = ctx.input(|i| i.viewport_rect().size()) * ctx.zoom_factor();
        if size.x <= 1.0 {
            return;
        }
        let (compact, zoom) = layout_for(size);
        self.compact = compact;
        if (zoom - ctx.zoom_factor()).abs() > 0.01 {
            ctx.set_zoom_factor(zoom);
        }
        if self.styled != Some(compact) {
            self.styled = Some(compact);
            ctx.all_styles_mut(|style| {
                let spacing = &mut style.spacing;
                spacing.interact_size.y = if compact { 28.0 } else { 24.0 };
                spacing.button_padding = egui::vec2(8.0, if compact { 5.0 } else { 3.0 });
                spacing.icon_width = 18.0;
                // Short enough for its number and name to fit beside it.
                spacing.slider_width = if compact { 80.0 } else { 120.0 };
            });
        }
    }
}

/// How far a finger goes before it means to scroll or to drag.
const DECIDE: f32 = 8.0;
/// How long a finger rests before it means the thing under it.
const REST: f64 = 0.3;

/// Tells scrolling from dragging before anything under the finger feels it.
/// Otherwise a swipe up a list of settings that starts on a number changes
/// the number instead.
#[derive(Default)]
struct Finger {
    doing: Doing,
    /// Events for the next frame: a tap's press and lift need one each.
    later: Vec<egui::Event>,
    seen: f64,
}

#[derive(Default)]
enum Doing {
    /// No finger, or one that whatever is under it has.
    #[default]
    Through,
    /// Down, and not yet clear what for.
    Waiting {
        press: egui::Event,
        at: egui::Pos2,
        since: f64,
        /// It came down to stop a glide, and a tap means no more than that.
        stopping: bool,
    },
    Scrolling {
        last: egui::Pos2,
        moved: f64,
        speed: f32,
    },
    /// Lifted, and the list still running.
    Gliding { speed: f32 },
}

fn wheel(phase: egui::TouchPhase, y: f32) -> egui::Event {
    egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: egui::vec2(0.0, y),
        phase,
        source: egui::MouseWheelSource::Trackpad,
        modifiers: egui::Modifiers::NONE,
    }
}

impl Finger {
    /// What egui gets to see of these events. `scrolls` says whether the
    /// place a finger came down on is one to scroll.
    fn feed(
        &mut self,
        now: f64,
        events: Vec<egui::Event>,
        scrolls: impl Fn(egui::Pos2) -> bool,
    ) -> Vec<egui::Event> {
        use egui::{Event, PointerButton, TouchPhase};
        let dt = (now - self.seen).clamp(0.0, 0.05) as f32;
        self.seen = now;
        let mut out = std::mem::take(&mut self.later);
        for event in events {
            match (&mut self.doing, event) {
                (
                    doing,
                    Event::PointerButton {
                        pos,
                        button: PointerButton::Primary,
                        pressed: true,
                        modifiers,
                    },
                ) => {
                    let press = Event::PointerButton {
                        pos,
                        button: PointerButton::Primary,
                        pressed: true,
                        modifiers,
                    };
                    if scrolls(pos) {
                        let stopping = matches!(doing, Doing::Gliding { .. });
                        *doing = Doing::Waiting {
                            press,
                            at: pos,
                            since: now,
                            stopping,
                        };
                    } else {
                        *doing = Doing::Through;
                        out.push(press);
                    }
                }
                (Doing::Waiting { press, at, .. }, Event::PointerMoved(to)) => {
                    let by = to - *at;
                    if by.length() < DECIDE {
                        continue;
                    }
                    if by.y.abs() > by.x.abs() {
                        out.push(wheel(TouchPhase::Start, 0.0));
                        self.doing = Doing::Scrolling {
                            last: to,
                            moved: now,
                            speed: 0.0,
                        };
                    } else {
                        out.push(press.clone());
                        out.push(Event::PointerMoved(to));
                        self.doing = Doing::Through;
                    }
                }
                (
                    Doing::Waiting {
                        press, stopping, ..
                    },
                    lift @ Event::PointerButton { pressed: false, .. },
                ) => {
                    if !*stopping {
                        out.push(press.clone());
                        self.later.push(lift);
                    }
                    self.doing = Doing::Through;
                }
                (Doing::Scrolling { last, moved, speed }, Event::PointerMoved(to)) => {
                    let y = to.y - last.y;
                    let took = ((now - *moved) as f32).max(1.0 / 240.0);
                    *speed += (y / took - *speed) * 0.4;
                    (*last, *moved) = (to, now);
                    out.push(wheel(TouchPhase::Move, y));
                }
                (
                    Doing::Scrolling { moved, speed, .. },
                    Event::PointerButton { pressed: false, .. },
                ) => {
                    self.doing = if speed.abs() > 80.0 && now - *moved < 0.08 {
                        Doing::Gliding {
                            speed: speed.clamp(-4000.0, 4000.0),
                        }
                    } else {
                        Doing::Through
                    };
                }
                // The place it points at has to last as long as the glide.
                (Doing::Gliding { .. }, Event::PointerGone) => {}
                (doing, Event::PointerGone) => {
                    if self.later.is_empty() {
                        *doing = Doing::Through;
                        out.push(Event::PointerGone);
                    } else {
                        self.later.push(Event::PointerGone);
                    }
                }
                (_, event) => out.push(event),
            }
        }
        match &mut self.doing {
            Doing::Waiting { press, since, .. } if now - *since >= REST => {
                out.push(press.clone());
                self.doing = Doing::Through;
            }
            Doing::Gliding { speed } => {
                out.push(wheel(TouchPhase::Move, *speed * dt));
                *speed *= (-3.5 * dt).exp();
                if speed.abs() < 25.0 {
                    out.push(Event::PointerGone);
                    self.doing = Doing::Through;
                }
            }
            _ => {}
        }
        out
    }

    /// Something is still to come, finger or not.
    fn busy(&self) -> bool {
        !self.later.is_empty()
            || matches!(self.doing, Doing::Waiting { .. } | Doing::Gliding { .. })
    }
}

/// A place where a finger works the thing itself, whichever way it goes.
type Direct = Vec<(Option<egui::LayerId>, egui::Rect)>;

fn direct_id() -> egui::Id {
    egui::Id::unique("touch-direct")
}

/// Marks a place to draw, slide or turn things in, not one to scroll.
pub(super) fn direct(ui: &egui::Ui, rect: egui::Rect) {
    if on() {
        let layer = Some(ui.layer_id()).filter(|l| l.order != egui::Order::Background);
        ui.ctx().data_mut(|d| {
            d.get_temp_mut_or_default::<Direct>(direct_id())
                .push((layer, rect));
        });
    }
}

impl Touch {
    /// Sorts out what a finger is doing before egui sees it.
    pub fn read_finger(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        if !on() {
            return;
        }
        let now = raw.time.unwrap_or_else(|| ctx.input(|i| i.time));
        // As the last frame was drawn, which is what the finger went for.
        let places: Direct = ctx
            .data_mut(|d| d.remove_temp(direct_id()))
            .unwrap_or_default();
        let events = std::mem::take(&mut raw.events);
        raw.events = self.finger.feed(now, events, |at| {
            let layer = ctx
                .layer_id_at(at)
                .filter(|l| l.order != egui::Order::Background);
            !places.iter().any(|(l, r)| *l == layer && r.contains(at))
        });
        if self.finger.busy() {
            ctx.request_repaint();
        }
    }
}

/// Words that name the mouse, said for a finger on a touch screen.
pub(crate) fn words(text: &str) -> String {
    if on() { for_fingers(text) } else { text.into() }
}

fn for_fingers(text: &str) -> String {
    text.replace("right-click", "press and hold")
        .replace("Click", "Tap")
        .replace("click", "tap")
        .replace(" · Esc to restart", "")
}

/// A menu's contents, scrolling when they are taller than the screen.
pub(super) fn tall(ui: &mut egui::Ui, contents: impl FnOnce(&mut egui::Ui)) {
    let room = (ui.ctx().content_rect().height() - 56.0).max(120.0);
    egui::ScrollArea::vertical()
        .max_height(room)
        .show(ui, contents);
}

/// A window that stays within a phone's screen. `scrolls` is for one whose
/// contents have no scroll of their own.
pub(super) fn window<'a>(
    ctx: &egui::Context,
    window: egui::Window<'a>,
    scrolls: bool,
) -> egui::Window<'a> {
    let screen = ctx.content_rect().size();
    if !on() || screen.y > 500.0 {
        return window;
    }
    let room = screen - egui::vec2(24.0, 56.0);
    window
        .resizable(false)
        .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, 6.0))
        .default_width(room.x.min(620.0))
        .max_width(room.x)
        .max_height(room.y)
        .vscroll(scrolls)
}

pub(super) trait Fingers {
    /// egui's small button, or a whole one where a finger has to hit it.
    fn little_button(&mut self, label: impl Into<egui::WidgetText>) -> egui::Response;
}

impl Fingers for egui::Ui {
    fn little_button(&mut self, label: impl Into<egui::WidgetText>) -> egui::Response {
        let button = egui::Button::new(label.into());
        self.add(if on() { button } else { button.small() })
    }
}

/// The height of a list inside a panel that scrolls by itself: a finger
/// would catch on a list with a scroll of its own.
pub(super) fn list_height(desktop: f32) -> f32 {
    if on() { f32::INFINITY } else { desktop }
}

/// A square button: an icon over its name.
pub(super) fn icon_button(
    ui: &mut egui::Ui,
    glyph: &str,
    label: &str,
    height: f32,
    lit: bool,
) -> egui::Response {
    let width = ui.available_width().max(48.0);
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::click());
    paint_icon_button(ui, rect, &response, glyph, label, lit);
    response
}

pub(super) fn paint_icon_button(
    ui: &egui::Ui,
    rect: egui::Rect,
    response: &egui::Response,
    glyph: &str,
    label: &str,
    lit: bool,
) {
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::Role::Button, ui.is_enabled(), lit, label)
    });
    let look = ui.style().interact(response);
    let fill = if lit {
        egui::Color32::from_rgb(176, 92, 32)
    } else if response.is_pointer_button_down_on() {
        ui.visuals().selection.bg_fill
    } else {
        look.weak_bg_fill
    };
    let ink = if ui.is_enabled() {
        ui.visuals().text_color()
    } else {
        ui.visuals().weak_text_color()
    };
    let painter = ui.painter();
    painter.rect_filled(rect, 6.0, fill);
    painter.text(
        rect.center_top() + egui::vec2(0.0, rect.height() * 0.36),
        egui::Align2::CENTER_CENTER,
        glyph,
        egui::FontId::proportional(18.0),
        ink,
    );
    painter.text(
        rect.center_bottom() - egui::vec2(0.0, rect.height() * 0.22),
        egui::Align2::CENTER_CENTER,
        label,
        egui::FontId::proportional(11.5),
        ink,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(x: f32, y: f32, pressed: bool) -> egui::Event {
        egui::Event::PointerButton {
            pos: egui::pos2(x, y),
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        }
    }

    fn moved(x: f32, y: f32) -> egui::Event {
        egui::Event::PointerMoved(egui::pos2(x, y))
    }

    fn pressed(events: &[egui::Event]) -> bool {
        events
            .iter()
            .any(|e| matches!(e, egui::Event::PointerButton { .. }))
    }

    #[test]
    fn a_swipe_up_a_list_scrolls_and_never_presses() {
        let mut finger = Finger::default();
        let mut y = 0.0;
        let mut feed = |t: f64, events: Vec<egui::Event>| {
            let out = finger.feed(t, events, |_| true);
            assert!(!pressed(&out));
            for e in &out {
                if let egui::Event::MouseWheel { delta, .. } = e {
                    y += delta.y;
                }
            }
            (y, out.contains(&egui::Event::PointerGone))
        };
        feed(0.0, vec![press(50.0, 300.0, true)]);
        for i in 1..=10 {
            feed(i as f64 * 0.016, vec![moved(51.0, 300.0 - 10.0 * i as f32)]);
        }
        let (by, gone) = feed(
            0.17,
            vec![press(51.0, 200.0, false), egui::Event::PointerGone],
        );
        assert!(by <= -90.0 && !gone, "{by}");
        // It runs on, slows down and stops.
        let mut end = false;
        for i in 1..400 {
            end |= feed(0.17 + i as f64 * 0.016, vec![]).1;
        }
        assert!(end && feed(9.0, vec![]).0 < by - 50.0);
    }

    #[test]
    fn a_tap_a_hold_and_a_sideways_drag_reach_what_is_under_them() {
        let mut finger = Finger::default();
        // A tap: the press, then the lift a frame later.
        assert!(!pressed(&finger.feed(
            0.0,
            vec![press(5.0, 5.0, true)],
            |_| true
        )));
        let lift = vec![press(5.0, 5.0, false), egui::Event::PointerGone];
        assert_eq!(
            finger.feed(0.05, lift, |_| true),
            vec![press(5.0, 5.0, true)]
        );
        assert_eq!(
            finger.feed(0.07, vec![], |_| true),
            vec![press(5.0, 5.0, false), egui::Event::PointerGone]
        );
        // A hold.
        finger.feed(1.0, vec![press(5.0, 5.0, true)], |_| true);
        assert!(pressed(&finger.feed(1.4, vec![], |_| true)));
        finger.feed(1.5, vec![press(5.0, 5.0, false)], |_| true);
        // Sideways, as on a slider.
        finger.feed(2.0, vec![press(5.0, 5.0, true)], |_| true);
        assert_eq!(
            finger.feed(2.1, vec![moved(30.0, 8.0)], |_| true),
            vec![press(5.0, 5.0, true), moved(30.0, 8.0)]
        );
        finger.feed(2.2, vec![press(30.0, 8.0, false)], |_| true);
        // Where nothing scrolls, at once.
        assert!(pressed(&finger.feed(
            3.0,
            vec![press(5.0, 5.0, true)],
            |_| false
        )));
    }

    #[test]
    fn hints_name_the_finger_instead_of_the_mouse() {
        assert_eq!(
            for_fingers("Click the cut to add one · right-click to take one away"),
            "Tap the cut to add one · press and hold to take one away"
        );
    }

    #[test]
    fn phones_get_their_own_layout_and_tablets_the_desktops() {
        // 21:9, 20:9 and small 16:9 phones: buttons stay near full size.
        for (w, h) in [(960.0, 411.0), (915.0, 412.0), (640.0, 360.0)] {
            let (compact, zoom) = layout_for(egui::vec2(w, h));
            assert!(compact, "{w}x{h}");
            assert!(zoom >= 0.75, "{w}x{h}: {zoom}");
        }
        let (compact, zoom) = layout_for(egui::vec2(1280.0, 800.0));
        assert!(!compact);
        assert_eq!(zoom, 1.0);
    }
}
