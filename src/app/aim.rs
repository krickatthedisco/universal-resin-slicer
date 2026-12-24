//! Supports by finger. A fingertip hides the very spot it points at, and a
//! stray tap would leave a tip behind. So a crosshair stays in the middle of
//! the view, the model is moved under it, and buttons by the thumb act on
//! what it points at. A tip is moved like a crane's load: picked up, carried
//! by sliding the view, and set down.

use super::touch;
use super::*;
use egui_phosphor::regular as icon;

pub(super) struct Aim {
    /// The Support tool works by crosshair, not by click.
    pub on: bool,
    grab: Option<Grab>,
    glide: Option<Glide>,
    /// Which spot "Next" goes to.
    next: usize,
    /// The spot it went to, and the view of it. A fold of the model may hide
    /// it, so until the view changes the crosshair means this spot, not the
    /// face in front of it.
    goal: Option<(Vec3, [f32; 6])>,
}

impl Default for Aim {
    fn default() -> Self {
        Self {
            on: touch::on(),
            grab: None,
            glide: None,
            next: 0,
            goal: None,
        }
    }
}

/// A tip, or the base of its support, being carried.
#[derive(Clone, Copy)]
struct Grab {
    id: u64,
    base: bool,
    /// The step to undo is stored with the first move.
    moved: bool,
    /// Where the view was when the load last followed it.
    seen: [f32; 6],
}

/// The view on its way to a new place.
struct Glide {
    from: Camera,
    to: Camera,
    start: f64,
}

const GLIDE_S: f64 = 0.35;

/// What the crosshair points at.
#[derive(Clone, Copy, PartialEq)]
enum Under {
    /// A tip near enough to act on.
    Tip(u64),
    /// A spot that still wants a tip.
    Spot(u64, Vec3, Vec3),
    /// A face a tip can hold.
    Face(u64, Vec3, Vec3),
    /// A face that looks up, or a plain wall's upper half.
    Up(Vec3),
    Nothing,
}

fn view_of(c: &Camera) -> [f32; 6] {
    [
        c.yaw, c.pitch, c.distance, c.target.x, c.target.y, c.target.z,
    ]
}

/// Part of the way from one view to another, turning the short way round.
fn between(from: &Camera, to: &Camera, t: f32) -> Camera {
    let t = t.clamp(0.0, 1.0);
    let k = t * t * (3.0 - 2.0 * t);
    let turn = (to.yaw - from.yaw + 180.0).rem_euclid(360.0) - 180.0;
    Camera {
        yaw: from.yaw + turn * k,
        pitch: from.pitch + (to.pitch - from.pitch) * k,
        distance: from.distance + (to.distance - from.distance) * k,
        target: from.target.lerp(to.target, k),
        ortho: to.ortho,
    }
}

impl AmberApp {
    /// The crosshair is up: single tips by hand, not lines or the eraser.
    pub(super) fn aiming(&self) -> bool {
        self.aim.on
            && self.tool == Tool::Support
            && self.view == View::Prepare
            && !self.erase_supports
            && self.support_draw == SupportDraw::Single
            && !self.doc.objects.is_empty()
    }

    fn aim_ray(&self, rect: egui::Rect) -> (Vec3, Vec3) {
        let aspect = (rect.width() / rect.height().max(1.0)).clamp(0.2, 5.0);
        self.camera.ray(0.5, 0.5, aspect)
    }

    fn under_aim(&self, rect: egui::Rect) -> Under {
        let spots = self.aim_spots();
        if let Some((goal, view)) = self.aim.goal
            && view == view_of(&self.camera)
            && let Some(&(id, p, n)) = spots.iter().find(|(_, p, _)| p.distance(goal) < 0.01)
        {
            return Under::Spot(id, p, n);
        }
        let (origin, dir) = self.aim_ray(rect);
        let hit = self.visible_hit(origin, dir);
        let (reach, max_t) = self.tip_pick_bounds(rect, origin, dir, hit);
        // Whichever is nearest the middle of the crosshair: a spot beside a
        // tip is still a spot. Spots pull from a little further, so the tip
        // goes exactly where it is wanted.
        let off = |p: Vec3| p.distance(origin + dir * (p - origin).dot(dir));
        let tip = self
            .doc
            .support_near_ray(origin, dir, reach, max_t)
            .and_then(|id| self.doc.supports.iter().find(|s| s.id == id))
            .map(|s| (off(self.doc.support_world(s).0), s.id));
        let spot = spots
            .into_iter()
            .filter(|(_, p, _)| {
                (0.0..=max_t).contains(&(*p - origin).dot(dir)) && off(*p) <= reach * 1.6
            })
            .min_by(|a, b| off(a.1).total_cmp(&off(b.1)));
        match (tip, spot) {
            (Some((far, _)), Some((id, p, n))) if off(p) < far => return Under::Spot(id, p, n),
            (Some((_, id)), _) => return Under::Tip(id),
            (None, Some((id, p, n))) => return Under::Spot(id, p, n),
            (None, None) => {}
        }
        match hit {
            Some((id, p, n)) if n.z < crate::scene::UP_FACING => Under::Face(id, p, n),
            Some((_, p, _)) => Under::Up(p),
            None => Under::Nothing,
        }
    }

    /// Where tips are still wanted: spots no tip holds, and islands the last
    /// slice found.
    fn aim_spots(&self) -> Vec<(u64, Vec3, Vec3)> {
        let mut spots: Vec<(u64, Vec3, Vec3)> = Vec::new();
        if let Some(c) = &self.support_cache
            && self.doc.object(c.id).is_some()
        {
            spots.extend(c.spots.iter().map(|&(p, n)| (c.id, p, n)));
        }
        if self.model_stamp() == self.island_stamp {
            for &(x, y, z) in &self.island_marks {
                let at = Vec3::new(x, y, z);
                if let Some(id) = self.model_under(at)
                    && spots.iter().all(|(_, p, _)| p.distance(at) > 0.5)
                {
                    spots.push((id, at, -Vec3::Z));
                }
            }
        }
        // One with a tip on it already has a tip with no way down: that tip
        // is what to act on, not another on top of it.
        spots.retain(|(_, p, _)| {
            self.doc
                .supports
                .iter()
                .all(|s| self.doc.support_world(s).0.distance(*p) > 0.3)
        });
        spots
    }

    /// Whether this tip found no way down, once its supports are routed.
    fn tip_failed(&self, id: u64) -> bool {
        self.doc
            .supports
            .iter()
            .find(|s| s.id == id)
            .is_some_and(|s| {
                self.doc.routes_ready(s.object_id)
                    && self.doc.failed_tips_of(s.object_id).contains(&id)
            })
    }

    fn glide_to(&mut self, to: Camera, now: f64) {
        self.aim.glide = Some(Glide {
            from: self.camera.clone(),
            to,
            start: now,
        });
    }

    /// Puts a point of the model under the crosshair.
    fn aim_at(&mut self, point: Vec3, now: f64) {
        let mut to = self.camera.clone();
        to.target = point;
        to.distance = to.distance.min(110.0);
        self.glide_to(to, now);
    }

    /// A view of `at` from outside its surface, with no model in the way.
    fn clear_view(&self, at: Vec3, normal: Vec3) -> Camera {
        let mut best = self.camera.clone();
        best.target = at;
        best.distance = best.distance.min(45.0);
        let out = at + normal.normalize_or_zero() * 0.05;
        let facing = if normal.x.hypot(normal.y) > 0.15 {
            normal.x.atan2(-normal.y).to_degrees()
        } else {
            self.camera.yaw
        };
        let square = normal.z.clamp(-1.0, 1.0).asin().to_degrees();
        let mut most = f32::MIN;
        for pitch in [-65.0f32, -45.0, -28.0, -12.0, 15.0] {
            for turn in [0.0f32, 35.0, -35.0, 75.0, -75.0, 120.0, -120.0, 180.0] {
                let mut view = best.clone();
                view.yaw = facing + turn;
                view.pitch = pitch;
                let to_eye = view.eye() - out;
                let dir = to_eye.normalize_or_zero();
                let face_on = dir.dot(normal.normalize_or_zero());
                if face_on < 0.15 {
                    continue;
                }
                let open = self
                    .doc
                    .raycast_visible(out, dir, &self.hidden_models, None)
                    .is_none_or(|(_, p, _)| p.distance(out) >= to_eye.length());
                let score = if open { 10.0 } else { 0.0 } + face_on
                    - turn.abs() / 360.0
                    - (pitch - square.clamp(-65.0, 15.0)).abs() / 180.0;
                if score > most {
                    most = score;
                    best.yaw = view.yaw;
                    best.pitch = view.pitch;
                }
            }
        }
        best
    }

    /// Goes to the next spot that wants a tip, or tip with no way down.
    fn aim_next(&mut self, now: f64) {
        let mut places: Vec<(Vec3, Vec3, bool)> = self
            .aim_spots()
            .into_iter()
            .map(|(_, p, n)| (p, n, false))
            .collect();
        if let Some(id) = self.doc.edit_target()
            && self.doc.routes_ready(id)
        {
            for tip in self.doc.failed_tips_of(id) {
                if let Some(s) = self.doc.supports.iter().find(|s| s.id == tip) {
                    let (p, n) = self.doc.support_world(s);
                    places.push((p, n, true));
                }
            }
        }
        if places.is_empty() {
            self.status = "Nothing left to support on this model".into();
            return;
        }
        let k = self.aim.next % places.len();
        self.aim.next = k + 1;
        let (at, normal, failed) = places[k];
        let view = self.clear_view(at, normal);
        self.aim.goal = Some((at, view_of(&view)));
        self.glide_to(view, now);
        self.status = format!(
            "{} {} of {}",
            if failed {
                "Tip with no way down · place"
            } else {
                "Needs a tip · place"
            },
            k + 1,
            places.len()
        );
    }

    /// Moves the view along, and what is carried with it. Called before the
    /// view is drawn.
    pub(super) fn step_aim(&mut self, ctx: &egui::Context, rect: egui::Rect) {
        if !self.aiming() {
            self.aim.grab = None;
            self.aim.glide = None;
            return;
        }
        if let Some(glide) = &self.aim.glide {
            let t = (ctx.input(|i| i.time) - glide.start) / GLIDE_S;
            self.camera = if t >= 1.0 {
                glide.to.clone()
            } else {
                between(&glide.from, &glide.to, t as f32)
            };
            if t >= 1.0 {
                self.aim.glide = None;
            } else {
                // Tips and routes wait for the view to arrive.
                self.gesture |= self.aim.grab.is_some();
                ctx.request_repaint();
            }
        }
        if let Some(grab) = self.aim.grab {
            self.carry(grab, rect);
        }
    }

    fn carry(&mut self, mut grab: Grab, rect: egui::Rect) {
        let Some(owner) = self
            .doc
            .supports
            .iter()
            .find(|s| s.id == grab.id)
            .map(|s| s.object_id)
        else {
            self.aim.grab = None;
            return;
        };
        let view = view_of(&self.camera);
        if view == grab.seen {
            return;
        }
        grab.seen = view;
        let (origin, dir) = self.aim_ray(rect);
        let base_to = grab
            .base
            .then(|| self.base_target(grab.id, origin, dir))
            .flatten();
        let tip_to = (!grab.base)
            .then(|| self.visible_hit(origin, dir))
            .flatten()
            .filter(|(id, _, n)| *id == owner && n.z < crate::scene::UP_FACING);
        if base_to.is_some() || tip_to.is_some() {
            if !grab.moved {
                self.doc.remember_supports();
                grab.moved = true;
            }
            let moved = match (base_to, tip_to) {
                (Some(point), _) => self.doc.relocate_support_base(grab.id, point),
                (_, Some((_, p, n))) => self.doc.relocate_support_hit(grab.id, p, n),
                _ => false,
            };
            if moved {
                self.invalidate_slice();
            }
        }
        self.aim.grab = Some(grab);
    }

    /// Where the base of a support would stand, for a ray through the view:
    /// on the model below its tip if the ray meets it there, or the plate.
    pub(super) fn base_target(&self, id: u64, origin: Vec3, dir: Vec3) -> Option<Vec3> {
        let support = self.doc.supports.iter().find(|s| s.id == id)?;
        let obj = self.doc.object(support.object_id)?;
        let bed_z = if obj.support.raft {
            obj.support.raft_mm
        } else {
            0.0
        };
        let (tip, _) = self.doc.support_world(support);
        let on_model = if obj.support.platform_only {
            None
        } else {
            self.visible_hit(origin, dir)
                .filter(|(_, p, n)| n.z > 0.25 && p.z < tip.z - 0.5 && p.z > bed_z + 0.15)
                .map(|(_, p, _)| p)
        };
        on_model.or_else(|| {
            hit_z(origin, dir, bed_z).map(|p| {
                Vec3::new(
                    p.x.clamp(0.0, self.machine.size_x),
                    p.y.clamp(0.0, self.machine.size_y),
                    bed_z,
                )
            })
        })
    }

    /// Turns the view about what is under the crosshair, so that it stays
    /// there. The eye does not move, so nothing jumps.
    pub(super) fn pivot_on_aim(&mut self, rect: egui::Rect) {
        self.aim.glide = None;
        let (origin, dir) = self.aim_ray(rect);
        let Some((_, point, _)) = self.visible_hit(origin, dir) else {
            return;
        };
        if !self.camera.ortho {
            self.camera.distance = (point - self.camera.eye()).length();
        }
        self.camera.target = point;
    }

    /// One finger: turns the view, or slides it while something is carried.
    pub(super) fn aim_drag(&mut self, response: &egui::Response) {
        if response.drag_started() {
            self.pivot_on_aim(response.rect);
        }
        if self.aim.grab.is_some() {
            let d = response.drag_delta();
            self.camera.pan(d.x, d.y);
            self.keep_target_near_plate();
            self.gesture = true;
        } else {
            self.orbit(response.drag_delta());
        }
    }

    /// A tap brings what it touches under the crosshair; it never adds or
    /// changes anything.
    pub(super) fn aim_tap(&mut self, response: &egui::Response) {
        let Some((origin, dir)) = self.pointer_ray(response) else {
            return;
        };
        let now = response.ctx.input(|i| i.time);
        let hit = self.visible_hit(origin, dir);
        if self.aim.grab.is_none() {
            let (reach, max_t) = self.tip_pick_bounds(response.rect, origin, dir, hit);
            if let Some(id) = self.doc.support_near_ray(origin, dir, reach * 2.0, max_t)
                && let Some(s) = self.doc.supports.iter().find(|s| s.id == id)
            {
                let (at, _) = self.doc.support_world(s);
                if !self.selected_supports.contains(&id) {
                    self.selected_supports.clear();
                    self.selected_supports.insert(id);
                }
                self.doc.selection = Selection::Support(id);
                self.touch_view();
                self.aim_at(at, now);
                return;
            }
        }
        if let Some((_, point, _)) = hit {
            self.aim_at(point, now);
        } else if self.aim.grab.is_some_and(|g| g.base) {
            if let Some(point) = hit_z(origin, dir, 0.0) {
                self.aim_at(point, now);
            }
        } else if self.aim.grab.is_none() {
            self.let_go_of_tips();
        }
    }

    /// No tip is selected any more; their model is.
    fn let_go_of_tips(&mut self) {
        let owner = self.selected_support_ids().first().and_then(|&id| {
            self.doc
                .supports
                .iter()
                .find(|s| s.id == id)
                .map(|s| s.object_id)
        });
        if let Some(owner) = owner {
            self.selected_supports.clear();
            self.doc.selection = Selection::Object(owner);
            self.touch_view();
        }
    }

    /// Puts back what is carried. True if something was.
    pub(super) fn aim_put_back(&mut self) -> bool {
        let Some(grab) = self.aim.grab.take() else {
            return false;
        };
        if grab.moved {
            self.undo_edit();
        }
        self.status = "Put back".into();
        true
    }

    /// What a tip added now would look like.
    pub(super) fn aim_ghost(&self, rect: egui::Rect) -> Vec<f32> {
        if self.aim.grab.is_some() {
            return Vec::new();
        }
        let style = |id: u64| {
            self.doc
                .object(id)
                .map(|obj| obj.support.style)
                .unwrap_or(self.doc.style)
        };
        match self.under_aim(rect) {
            Under::Tip(id) => {
                let Some(s) = self.doc.supports.iter().find(|s| s.id == id) else {
                    return Vec::new();
                };
                let (at, normal) = self.doc.support_world(s);
                let mut big = style(s.object_id);
                big.contact_mm *= 1.5;
                big.tip_upper_mm *= 1.3;
                big.tip_lower_mm *= 1.3;
                let mesh = crate::supports::tip_preview(at, normal, s.tip, &big);
                viewport::colored_tris(&mesh, [1.0, 0.92, 0.62])
            }
            Under::Spot(id, p, n) | Under::Face(id, p, n) => {
                let mesh = crate::supports::tip_preview(p, n, self.doc.tip_size, &style(id));
                viewport::colored_tris(&mesh, [0.98, 0.72, 0.32])
            }
            Under::Up(_) | Under::Nothing => Vec::new(),
        }
    }

    /// The crosshair, the words under it, and the buttons along the bottom.
    pub(super) fn aim_overlay(&mut self, ui: &mut egui::Ui, rect: egui::Rect) {
        let under = self.under_aim(rect);
        let gold = egui::Color32::from_rgb(255, 196, 96);
        let (color, words) = match (self.aim.grab, under) {
            (Some(g), _) if g.base => (gold, "Slide the view · the base follows".to_string()),
            (Some(_), _) => (gold, "Slide the view · the tip follows".to_string()),
            (None, Under::Tip(id)) if self.tip_failed(id) => (
                egui::Color32::from_rgb(240, 110, 90),
                "No way down · move or delete".to_string(),
            ),
            (None, Under::Tip(id)) => {
                let tip = self.doc.supports.iter().find(|s| s.id == id);
                let size = tip.map_or("", |s| s.tip.label());
                (gold, format!("{size} tip"))
            }
            (None, Under::Spot(..)) => (
                egui::Color32::from_rgb(250, 130, 70),
                "Needs a tip".to_string(),
            ),
            (None, Under::Face(..)) => (
                egui::Color32::from_rgb(130, 210, 130),
                "Ready for a tip".to_string(),
            ),
            (None, Under::Up(_)) => (
                egui::Color32::from_gray(190),
                "Faces up · tips hold undersides".to_string(),
            ),
            (None, Under::Nothing) => (
                egui::Color32::from_gray(190),
                "Tap the model to aim there".to_string(),
            ),
        };
        let c = rect.center();
        let painter = ui.painter();
        if self.aim.grab.is_none() {
            // Every spot left, seen through the model.
            let aspect = (rect.width() / rect.height().max(1.0)).clamp(0.2, 5.0);
            let project = self.camera.view_proj(aspect);
            for (_, p, _) in self.aim_spots() {
                let q = project * p.extend(1.0);
                if q.w <= 0.0 {
                    continue;
                }
                let at = rect.lerp_inside(egui::vec2(q.x / q.w * 0.5 + 0.5, 0.5 - q.y / q.w * 0.5));
                if rect.contains(at) {
                    let ink = egui::Color32::from_rgb(250, 130, 70);
                    painter.circle_stroke(at, 6.0, egui::Stroke::new(2.0, ink));
                }
            }
        }
        for (width, ink) in [(4.0, egui::Color32::from_black_alpha(150)), (2.0, color)] {
            let line = egui::Stroke::new(width, ink);
            painter.circle_stroke(c, 13.0, line);
            for d in [
                egui::vec2(1.0, 0.0),
                egui::vec2(-1.0, 0.0),
                egui::vec2(0.0, 1.0),
                egui::vec2(0.0, -1.0),
            ] {
                painter.line_segment([c + d * 13.0, c + d * 22.0], line);
            }
        }
        painter.circle_filled(c, 1.5, color);
        let text = painter.layout_no_wrap(words, egui::FontId::proportional(13.0), color);
        // Over the crosshair: the support hangs below it.
        let at = c - egui::vec2(text.size().x * 0.5, 30.0 + text.size().y);
        let back = egui::Rect::from_min_size(at, text.size()).expand2(egui::vec2(6.0, 3.0));
        painter.rect_filled(back, 5.0, egui::Color32::from_black_alpha(170));
        painter.galley(at, text, color);

        // Seen from below, trunks stand between the eye and the model.
        let bare = !self.plate_view.trunks;
        let at = egui::Rect::from_min_size(
            rect.left_top() + egui::vec2(8.0, 8.0),
            egui::vec2(78.0, 46.0),
        );
        let id = ui.scope_id().with("aim-bare");
        let response = ui.interact(at, id, egui::Sense::click_and_drag());
        let eye = if bare { icon::EYE_SLASH } else { icon::EYE };
        touch::paint_icon_button(ui, at, &response, eye, "Trunks", !bare);
        if response.clicked() {
            if bare {
                self.plate_view.show_all_pieces();
            } else {
                self.plate_view.tips_only();
            }
            self.touch_view();
        }

        self.aim_buttons(ui, rect, under);
    }

    fn aim_buttons(&mut self, ui: &mut egui::Ui, rect: egui::Rect, under: Under) {
        #[derive(Clone, Copy)]
        enum Do {
            Add,
            Below,
            Next,
            Size,
            Move,
            Base,
            Pick,
            Delete,
            PutBack,
            Drop,
        }
        let now = ui.input(|i| i.time);
        let busy = self.shaping();
        // From the thumb's corner inward: the likeliest first.
        let mut row: Vec<(Do, &str, String, bool, bool)> = Vec::new();
        let picked = self.selected_supports.len();
        let failed = self.support_cache.as_ref().map_or(0, |c| c.stats.failed);
        let waiting = self.aim_spots().len() + failed;
        if self.aim.grab.is_some() {
            row.push((Do::Drop, icon::CHECK, "Set down".into(), true, true));
            row.push((Do::PutBack, icon::X, "Put back".into(), false, true));
        } else {
            let size = match under {
                Under::Tip(id) => self.doc.supports.iter().find(|s| s.id == id).map(|s| s.tip),
                _ => None,
            }
            .unwrap_or(self.doc.tip_size);
            // The first three keep their places whatever is under the
            // crosshair, so that a second tap never lands on another button.
            // What only a tip has comes after them, Delete furthest off.
            row.push(match under {
                Under::Tip(_) => (Do::Move, icon::HAND_GRABBING, "Move".into(), true, true),
                Under::Up(_) => {
                    let label = "See below".into();
                    (Do::Below, icon::ARROW_BEND_LEFT_UP, label, true, true)
                }
                _ => {
                    let can = matches!(under, Under::Spot(..) | Under::Face(..));
                    (Do::Add, icon::PLUS, "Add tip".into(), can, can)
                }
            });
            row.push((
                Do::Size,
                icon::CIRCLE_HALF,
                size.label().to_string(),
                false,
                true,
            ));
            let next = if waiting > 0 {
                format!("Next ({waiting})")
            } else {
                "Next".into()
            };
            row.push((Do::Next, icon::SKIP_FORWARD, next, waiting > 0, true));
            if let Under::Tip(id) = under {
                let mine = self.selected_supports.contains(&id);
                let label = if mine {
                    format!("{picked} picked")
                } else {
                    "Pick".into()
                };
                row.push((Do::Pick, icon::CHECK_SQUARE, label, mine, true));
                row.push((Do::Base, icon::ANCHOR, "Move base".into(), false, true));
                let label = if mine && picked > 1 {
                    format!("Delete {picked}")
                } else {
                    "Delete".into()
                };
                row.push((Do::Delete, icon::TRASH, label, false, true));
            }
        }
        let gap = 6.0;
        // As wide as leaves room for all six, however many there are now.
        let room = rect.width() - 16.0 + gap;
        let wide = (room / 6.0 - gap).clamp(40.0, 78.0);
        let high = 50.0;
        let mut right = rect.right() - 8.0;
        let mut act = None;
        for (what, glyph, label, lit, can) in &row {
            let at = egui::Rect::from_min_size(
                egui::pos2(right - wide, rect.bottom() - 8.0 - high),
                egui::vec2(wide, high),
            );
            right -= wide + gap;
            let name = label.split(' ').next().unwrap_or("").to_string();
            ui.add_enabled_ui(*can && !busy, |ui| {
                // A drag begun on a button is not one of the view's.
                let id = ui.scope_id().with(("aim", *what as u8));
                let response = ui.interact(at, id, egui::Sense::click_and_drag());
                touch::paint_icon_button(ui, at, &response, glyph, label, *lit);
                if response.on_hover_text(name).clicked() {
                    act = Some(*what);
                }
            });
        }
        let tip = match under {
            Under::Tip(id) => Some(id),
            _ => None,
        };
        match (act, under) {
            (Some(Do::Next), _) => self.aim_next(now),
            (Some(Do::Add), Under::Spot(id, p, n) | Under::Face(id, p, n)) => {
                let result = self.doc.add_support_at_hit(id, p, n);
                if let crate::scene::AddTip::Added(new) = result {
                    self.selected_supports.clear();
                    self.selected_supports.insert(new);
                    // The spot leaves the list, and the next takes its place.
                    self.aim.next = self.aim.next.saturating_sub(1);
                }
                self.report_tip(result);
            }
            (Some(Do::Below), Under::Up(point)) => {
                let mut to = self.camera.clone();
                to.target = point;
                to.pitch = -35.0;
                to.distance = to.distance.min(110.0);
                self.glide_to(to, now);
            }
            (Some(Do::Size), _) => {
                let old = tip
                    .and_then(|id| self.doc.supports.iter().find(|s| s.id == id))
                    .map_or(self.doc.tip_size, |s| s.tip);
                let at = TipSize::ALL.iter().position(|s| *s == old).unwrap_or(0);
                let size = TipSize::ALL[(at + 1) % TipSize::ALL.len()];
                match tip {
                    Some(id) => {
                        let mut ids = self.selected_support_ids();
                        if !ids.contains(&id) {
                            ids = vec![id];
                        }
                        self.doc.tip_size = size;
                        if self.doc.set_supports_tip_size(&ids, size) {
                            self.invalidate_slice();
                        }
                        self.status = format!(
                            "{} set to {}",
                            plural(ids.len(), "tip", "tips"),
                            size.label()
                        );
                    }
                    None => {
                        self.doc.tip_size = size;
                        self.status = format!("New tips: {}", size.label());
                    }
                }
            }
            (Some(what @ (Do::Move | Do::Base)), Under::Tip(id)) => {
                let base = matches!(what, Do::Base);
                if base && !self.plate_view.trunks {
                    self.plate_view.show_all_pieces();
                    self.touch_view();
                }
                let Some(support) = self.doc.supports.iter().find(|s| s.id == id).copied() else {
                    return;
                };
                self.selected_supports.clear();
                self.selected_supports.insert(id);
                self.doc.selection = Selection::Support(id);
                self.touch_view();
                // Start with the load under the crosshair, so that it does
                // not leap to where the view happened to point.
                let at = if base {
                    self.doc.support_base_world(&support)
                } else {
                    Some(self.doc.support_world(&support).0)
                };
                let mut to = self.camera.clone();
                to.target = at.unwrap_or(to.target);
                self.aim.grab = Some(Grab {
                    id,
                    base,
                    moved: false,
                    seen: view_of(&to),
                });
                self.camera = to;
                self.status = "Slide the view, then Set down".into();
            }
            (Some(Do::Pick), Under::Tip(id)) => {
                if !self.selected_supports.remove(&id) {
                    self.selected_supports.insert(id);
                    self.doc.selection = Selection::Support(id);
                } else if let Some(&other) = self.selected_supports.iter().next() {
                    self.doc.selection = Selection::Support(other);
                } else if let Some(s) = self.doc.supports.iter().find(|s| s.id == id) {
                    self.doc.selection = Selection::Object(s.object_id);
                }
                self.touch_view();
                let n = self.selected_supports.len();
                self.status = format!("{} picked", plural(n, "tip", "tips"));
            }
            (Some(Do::Delete), Under::Tip(id)) => {
                let mut ids = self.selected_support_ids();
                if !ids.contains(&id) {
                    ids = vec![id];
                }
                self.tip_field_for = None;
                let gone = self.doc.delete_supports(&ids);
                self.selected_supports.clear();
                if gone > 0 {
                    self.invalidate_slice();
                    self.status = format!("Deleted {}", plural(gone, "tip", "tips"));
                }
            }
            (Some(Do::PutBack), _) => {
                self.aim_put_back();
            }
            (Some(Do::Drop), _) => {
                self.aim.grab = None;
                self.status = "Set down".into();
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_glide_turns_the_short_way_and_ends_where_it_should() {
        let from = Camera {
            yaw: 170.0,
            pitch: 0.0,
            distance: 100.0,
            target: Vec3::ZERO,
            ortho: false,
        };
        let mut to = from.clone();
        to.yaw = -170.0;
        to.pitch = -40.0;
        to.target = Vec3::X * 10.0;
        let half = between(&from, &to, 0.5);
        assert!((half.yaw - 180.0).abs() < 1e-3, "{}", half.yaw);
        let end = between(&from, &to, 1.0);
        assert!((end.yaw - 190.0).abs() < 1e-3);
        assert!((end.pitch + 40.0).abs() < 1e-3);
        assert!(end.target.distance(to.target) < 1e-4);
    }
}
