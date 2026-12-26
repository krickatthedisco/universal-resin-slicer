//! Fins drawn by hand with the Support tool: click along an edge, and a thin
//! wall stands under it. Nothing else on the model changes.

use super::touch;
use super::*;
use crate::supports::fin::Spot;

/// How many places along the line show where the wall would stand.
const PREVIEW_SAMPLES: usize = 48;
/// A click this near a lower edge means the edge, as a share of the view's
/// height: about as well as a hand aims.
const AIM: f32 = 0.04;

/// The fin being drawn.
#[derive(Default)]
pub(super) struct FinPen {
    /// The model and the underside at the first click.
    start: Option<(u64, Spot)>,
    /// The last point of each stretch drawn so far, and whether that click
    /// was on a lower edge. After an undo the fin goes on from the stretch
    /// before.
    ends: Vec<(u64, bool)>,
}

/// Where the next stretch starts.
#[derive(Clone, Copy)]
struct From {
    model: u64,
    spot: Spot,
    /// The end of the fin it goes on, once there is one.
    end: Option<u64>,
}

impl AmberApp {
    pub(super) fn drawing_fins(&self) -> bool {
        !self.erase_supports && self.support_draw == SupportDraw::Fin
    }

    fn fin_from(&self) -> Option<From> {
        let end = self.fin_pen.ends.iter().rev().find_map(|&(id, edge)| {
            let s = self.doc.supports.iter().find(|s| s.id == id && s.fin > 0)?;
            let (pos, normal) = self.doc.support_world(s);
            Some(From {
                model: s.object_id,
                spot: Spot { pos, normal, edge },
                end: Some(id),
            })
        });
        end.or_else(|| {
            let (model, spot) = self.fin_pen.start?;
            self.doc.object(model)?;
            Some(From {
                model,
                spot,
                end: None,
            })
        })
    }

    /// Lets go of the fin being drawn; what stands stays. False when there
    /// was none.
    pub(super) fn finish_fin(&mut self) -> bool {
        let drawing = self.fin_from().is_some();
        self.fin_pen = FinPen::default();
        drawing
    }

    /// How far a click at a place in the view may be from a lower edge and
    /// still mean it, in millimetres on the model there.
    pub(super) fn edge_reach(&self, at: [f32; 2], aspect: f32, point: Vec3) -> f32 {
        let (origin, dir) = self.camera.ray(at[0], at[1], aspect);
        let (_, beside) = self.camera.ray(at[0], at[1] + AIM, aspect);
        (dir.distance(beside) * point.distance(origin)).clamp(2.0, 15.0)
    }

    /// The model and the underside a fin would hold at a place in the view.
    /// Without a `reach`, a lower edge as near as a hand aims takes it.
    fn fin_spot(&self, at: [f32; 2], aspect: f32, reach: Option<f32>) -> Option<(u64, Spot)> {
        let (origin, dir) = self.camera.ray(at[0], at[1], aspect);
        let (id, point, normal) = self.visible_hit(origin, dir)?;
        let reach = reach.unwrap_or_else(|| self.edge_reach(at, aspect, point));
        Some((id, self.doc.fin_spot(id, point, normal, reach)?))
    }

    /// The same for a click, which may land in the air just beside an edge.
    fn fin_spot_near(&self, at: [f32; 2], aspect: f32) -> Option<(u64, Spot)> {
        self.fin_spot(at, aspect, None).or_else(|| {
            (1..=3)
                .flat_map(|ring| (0..8).map(move |k| (ring as f32 * 0.006, k)))
                .find_map(|(far, k)| {
                    let (up, right) = (k as f32 * std::f32::consts::FRAC_PI_4).sin_cos();
                    let p = [at[0] + right * far / aspect, at[1] - up * far];
                    self.fin_spot(p, aspect, None)
                })
        })
    }

    /// A dot on the edge a click there would hold.
    pub(super) fn fin_dot(&self, response: &egui::Response, pick_mm: f32) -> Vec<f32> {
        let rect = response.rect;
        let Some(pos) = response.hover_pos() else {
            return Vec::new();
        };
        let at = [
            (pos.x - rect.left()) / rect.width().max(1.0),
            (pos.y - rect.top()) / rect.height().max(1.0),
        ];
        let aspect = (rect.width() / rect.height().max(1.0)).clamp(0.2, 5.0);
        let Some((_, spot)) = self.fin_spot_near(at, aspect) else {
            return Vec::new();
        };
        let r = (pick_mm * 0.35).clamp(0.3, 1.0);
        let dot = crate::shapes::uv_sphere(spot.pos.to_array(), r, 6, 12);
        viewport::colored_tris(&dot, [0.98, 0.72, 0.32])
    }

    /// The top of a fin that stands, lit up from end to end.
    pub(super) fn fin_lit(&self, id: u64) -> Vec<f32> {
        let mut lit = Vec::new();
        for id in self.doc.whole_fins(&[id]) {
            if let Some(s) = self.doc.supports.iter().find(|s| s.id == id) {
                let at = self.doc.support_world(s).0;
                let dot = crate::shapes::uv_sphere(at.to_array(), 0.7, 6, 12);
                lit.extend(viewport::colored_tris(&dot, [1.0, 0.92, 0.62]));
            }
        }
        lit
    }

    /// The undersides below a line across the view, from the fin's end to a
    /// place in the view, both as shares of it.
    fn fin_line(
        &self,
        from: From,
        to: [f32; 2],
        aspect: f32,
        samples: Option<usize>,
    ) -> Vec<Option<Spot>> {
        let clip = self.camera.view_proj(aspect) * from.spot.pos.extend(1.0);
        if clip.w <= 1e-6 {
            return Vec::new();
        }
        let a = [clip.x / clip.w * 0.5 + 0.5, 0.5 - clip.y / clip.w * 0.5];
        let end = self
            .fin_spot_near(to, aspect)
            .filter(|(id, _)| *id == from.model)
            .map(|(_, spot)| spot);
        let (dx, dy) = (to[0] - a[0], to[1] - a[1]);
        let n = samples.unwrap_or_else(|| (dx.hypot(dy) * 600.0).clamp(12.0, 500.0) as usize);
        let places = || (1..=n).map(|k| k as f32 / n as f32);
        let look = |p: [f32; 2], reach: f32| {
            self.fin_spot(p, aspect, Some(reach))
                .filter(|(id, _)| *id == from.model)
                .map(|(_, spot)| spot)
        };
        let on_line = |t: f32| [a[0] + dx * t, a[1] + dy * t];
        // Any line across an underside is held just where it was drawn.
        let mut found = vec![Some(from.spot)];
        found.extend(places().map(|t| look(on_line(t), 0.0)));
        let Some(end) = end else {
            return found;
        };
        // From edge to edge the wall keeps to the edge, however it bows. So
        // it does when most of the line is in the open air beside the model:
        // only the edge can have been meant.
        let missed = found.iter().filter(|spot| spot.is_none()).count();
        if !(from.spot.edge && end.edge) && missed * 5 < n * 2 {
            // It ends where the dot under the pointer said it would.
            found.pop();
            found.push(Some(end));
            return found;
        }
        let reach = (end.pos.distance(from.spot.pos) * 0.5).clamp(10.0, 60.0);
        // Across the line, as a share of the view's height, for where a bowed
        // edge leaves the line in the open air beside it.
        let long = (dx * aspect).hypot(dy).max(1e-6);
        let across = [-dy / long / aspect, dx * aspect / long];
        let apart = (long * 0.02).max(0.006);
        let near: Vec<Spot> = places()
            .filter_map(|t| {
                let p = on_line(t);
                let beside = (1..=16).flat_map(|k| [k as f32 * apart, k as f32 * -apart]);
                std::iter::once(0.0)
                    .chain(beside)
                    .find_map(|d| look([p[0] + across[0] * d, p[1] + across[1] * d], reach))
            })
            .collect();
        let line = self.doc.fin_along(from.model, from.spot, end, &near);
        line.into_iter().map(Some).collect()
    }

    /// A click with the Fin tool: the first picks where the fin starts, each
    /// one after carries it on.
    pub(super) fn draw_fin(&mut self, at: [f32; 2], aspect: f32) {
        let Some(from) = self.fin_from() else {
            let Some(start) = self.fin_spot_near(at, aspect) else {
                self.status = "No underside there".into();
                return;
            };
            self.fin_pen.start = Some(start);
            self.status = if touch::on() {
                "Draw along the edge".into()
            } else {
                "Click along the edge · right-click or Esc to finish".into()
            };
            return;
        };
        let found = self.fin_line(from, at, aspect, None);
        let Some((walls, last)) = self.doc.add_fin(from.model, &found, from.end) else {
            self.status = "No underside along that line".into();
            return;
        };
        let edge = found.last().is_some_and(|s| s.is_some_and(|s| s.edge));
        self.fin_pen.ends.push((last, edge));
        self.invalidate_slice();
        self.status = if walls > 1 {
            format!("Fin drawn in {walls} pieces · the line left the edge between them")
        } else if from.end.is_some() {
            "Fin carried on".into()
        } else {
            touch::words("Fin drawn · click further along to carry it on")
        };
        self.route_check = Some(RouteCheck {
            owners: vec![from.model],
            tip: None,
            status: self.status.clone(),
        });
        self.finish_route_check();
    }

    /// A finger draws one stretch in a go. It carries on a fin whose end it
    /// starts from, and begins a new one anywhere else. False when it came
    /// down beside every edge.
    pub(super) fn start_fin_by_finger(&mut self, rect: egui::Rect, press: egui::Pos2) -> bool {
        let near = self
            .fin_from()
            .and_then(|from| self.to_screen(rect, from.spot.pos))
            .is_some_and(|end| end.distance(press) < 36.0);
        if !near {
            self.finish_fin();
            let aspect = (rect.width() / rect.height().max(1.0)).clamp(0.2, 5.0);
            self.draw_fin(
                [
                    (press.x - rect.left()) / rect.width().max(1.0),
                    (press.y - rect.top()) / rect.height().max(1.0),
                ],
                aspect,
            );
        }
        self.fin_from().is_some()
    }

    /// Shows where the wall would stand between the fin's end and the
    /// pointer.
    pub(super) fn paint_fin_pen(&self, ui: &egui::Ui, rect: egui::Rect, pointer: egui::Pos2) {
        let Some(from) = self.fin_from() else {
            return;
        };
        let color = egui::Color32::from_rgb(255, 196, 96);
        let aspect = (rect.width() / rect.height().max(1.0)).clamp(0.2, 5.0);
        let to = [
            (pointer.x - rect.left()) / rect.width().max(1.0),
            (pointer.y - rect.top()) / rect.height().max(1.0),
        ];
        let line: Vec<Option<egui::Pos2>> = self
            .fin_line(from, to, aspect, Some(PREVIEW_SAMPLES))
            .into_iter()
            .map(|spot| self.to_screen(rect, spot?.pos))
            .collect();
        for pair in line.windows(2) {
            if let [Some(a), Some(b)] = pair {
                ui.painter()
                    .line_segment([*a, *b], egui::Stroke::new(3.0, color));
            }
        }
        if let Some(start) = self.to_screen(rect, from.spot.pos) {
            ui.painter().line_segment(
                [start, pointer],
                egui::Stroke::new(1.0, color.gamma_multiply(0.45)),
            );
            ui.painter().circle_filled(start, 4.0, color);
        }
    }

    /// What the Fin tool needs beside the view: how to draw, and the shape.
    pub(super) fn fin_tool_ui(&mut self, ui: &mut egui::Ui, id: u64) {
        ui.label(if touch::on() {
            "Draw along an edge with one finger · two fingers move the view"
        } else {
            "Click along an edge, point by point · right-click or Esc to finish"
        });
        ui.weak("For a wing, a blade or the hem of a cape · your other supports stay as they are");
        if self.fin_from().is_some() && ui.button("Finish this fin").clicked() {
            self.finish_fin();
            self.status = "Fin finished".into();
        }
        let Some(mut fin) = self.doc.object(id).map(|o| o.support.edge_fin) else {
            return;
        };
        egui::CollapsingHeader::new("Fin shape")
            .id_salt("hand-fin-shape")
            .show(ui, |ui| {
                if Self::fin_shape_ui(ui, &mut fin) {
                    self.doc.set_edge_fin(id, fin);
                    self.invalidate_slice();
                }
            });
    }

    /// The shape of a model's fins, found or drawn. True when it changed.
    pub(super) fn fin_shape_ui(ui: &mut egui::Ui, fin: &mut crate::supports::EdgeFin) -> bool {
        let mut changed = false;
        for (name, value, speed, min, max) in [
            ("Contact thickness", &mut fin.contact_mm, 0.02, 0.10, 1.0),
            ("Fin thickness", &mut fin.body_mm, 0.05, 0.25, 2.5),
            ("Taper height", &mut fin.taper_mm, 0.1, 0.3, 8.0),
            ("Base foot width", &mut fin.base_mm, 0.1, 0.5, 8.0),
            ("Tip embed", &mut fin.penetration_mm, 0.02, 0.0, 0.8),
        ] {
            changed |= drag_f32(ui, name, value, speed, min, max, "mm");
        }
        changed |= ui
            .checkbox(&mut fin.perforated, "Breakaway notches")
            .on_hover_text(
                "Micro-perforated contact teeth along the top of the fin for clean peel-off",
            )
            .changed();
        if fin.perforated {
            changed |= drag_f32(
                ui,
                "Notch spacing",
                &mut fin.tooth_spacing_mm,
                0.1,
                0.8,
                8.0,
                "mm",
            );
        }
        changed |= ui
            .checkbox(&mut fin.vent_enabled, "Bottom suction vents")
            .on_hover_text(
                "Open 45° self-supporting vent arches at the bed so closed fin rings drain freely",
            )
            .changed();
        if fin.vent_enabled {
            for (name, value, min, max) in [
                ("Vent height", &mut fin.vent_height_mm, 0.5, 10.0),
                ("Vent width", &mut fin.vent_width_mm, 1.0, 16.0),
            ] {
                changed |= drag_f32(ui, name, value, 0.1, min, max, "mm");
            }
        }
        changed
    }

    /// False for a figure or another curved shape, which has few straight
    /// edges for fins to be found on.
    pub(super) fn suits_edge_fins(&mut self, id: u64) -> bool {
        let Some((rev, mesh)) = self
            .doc
            .object(id)
            .map(|o| (o.mesh_rev, Arc::clone(&o.mesh)))
        else {
            return true;
        };
        match self.fin_suits {
            Some((of, at, suits)) if (of, at) == (id, rev) => suits,
            _ => {
                let suits = crate::supports::fin::suits_edge_fins(&mesh);
                self.fin_suits = Some((id, rev, suits));
                suits
            }
        }
    }

    /// What to say once edge fins are turned on for some models.
    pub(super) fn edge_fins_note(&mut self, ids: &[u64]) -> String {
        self.edge_fins_sought = ids.to_vec();
        let unsuited = ids.iter().filter(|&&id| !self.suits_edge_fins(id)).count();
        if unsuited > 0 {
            "Edge fins are made for dice and other polyhedral shapes · for one edge, use Edit by hand › Fin"
                .into()
        } else if ids.len() == 1 {
            "Continuous thin-fin edge support enabled (adjust features under Continuous edge supports)"
                .into()
        } else {
            format!(
                "Continuous thin-fin edge support enabled on {} models",
                ids.len()
            )
        }
    }

    /// Says so when edge fins were turned on and no edge took one, once that
    /// is worked out.
    pub(super) fn finish_edge_fins(&mut self) {
        let ids = std::mem::take(&mut self.edge_fins_sought);
        if ids.is_empty() {
            return;
        }
        let found: Vec<Option<bool>> = ids.iter().map(|&id| self.doc.has_edge_fins(id)).collect();
        let still = |id: &u64| {
            let on = |o: &crate::scene::Object| o.support.edge_fin.enabled;
            self.doc.object(*id).is_some_and(on)
        };
        if found.contains(&Some(true)) {
            return;
        }
        if found.contains(&None) && ids.iter().any(still) {
            // Still being worked out.
            self.edge_fins_sought = ids;
        } else if found.contains(&Some(false)) {
            let suited = ids.iter().all(|&id| self.suits_edge_fins(id));
            self.status = if suited {
                format!(
                    "No lower edge is sharper than {:.0}°, so no fins · lower the Sharpness angle under Continuous edge supports",
                    self.edge_angle_deg
                )
            } else {
                "No edge here takes a fin · they are for dice and other polyhedral shapes · draw one with Edit by hand › Fin".into()
            };
        }
    }

    /// Picks the Fin tool, from anywhere in the window.
    pub(super) fn pick_fin_tool(&mut self) {
        self.tool = Tool::Support;
        self.erase_supports = false;
        self.support_draw = SupportDraw::Fin;
        self.support_anchor = None;
        self.finish_fin();
        self.status = touch::words("Click where the fin starts");
    }
}
