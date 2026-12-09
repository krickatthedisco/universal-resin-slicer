//! The Design tab: tools that change the models themselves. Shapes, text,
//! drawings and textures live here; Prepare lays the finished models out
//! and supports them.

use super::*;
use crate::solids::{Shape, ShapeKind};
use crate::texture::{Category, Heightmap, Mapping, Pattern, Texture};

/// Where pictures added as textures are kept between runs.
pub(super) fn picture_dir() -> Option<PathBuf> {
    eframe::storage_dir("Amber").map(|dir| dir.join("textures"))
}

fn shape_icon(kind: ShapeKind) -> &'static str {
    use egui_phosphor::regular as icon;
    match kind {
        ShapeKind::Box => icon::CUBE,
        ShapeKind::Cylinder => icon::CYLINDER,
        ShapeKind::Cone => icon::TRAFFIC_CONE,
        ShapeKind::Sphere => icon::SPHERE,
        ShapeKind::Torus => icon::CIRCLE_NOTCH,
        ShapeKind::Tube => icon::CIRCLE_DASHED,
        ShapeKind::Wedge => icon::TRIANGLE,
        ShapeKind::Pyramid => icon::TRIANGLE_DASHED,
        ShapeKind::Prism => icon::HEXAGON,
        ShapeKind::Capsule => icon::PILL,
    }
}

/// A millimetre field with a label.
pub(super) fn mm_field(
    ui: &mut egui::Ui,
    label: &str,
    value: &mut f32,
    range: std::ops::RangeInclusive<f32>,
    tip: &str,
) -> bool {
    ui.horizontal(|ui| {
        ui.label(label);
        ui.add(
            egui::DragValue::new(value)
                .update_while_editing(false)
                .range(range)
                .speed(0.1)
                .suffix(" mm")
                .max_decimals(2),
        )
        .on_hover_text(tip)
        .changed()
    })
    .inner
}

/// One tile of the texture library: the swatch with its name under it, in
/// a box of fixed size so a shelf of them wraps cleanly.
fn texture_tile(
    ui: &mut egui::Ui,
    swatch: &egui::TextureHandle,
    name: &str,
    on: bool,
    tile: f32,
) -> egui::Response {
    let pad = 4.0;
    let size = egui::vec2(tile + 2.0 * pad, tile + pad + 18.0);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, on, name));
    if ui.is_rect_visible(rect) {
        let visuals = ui.style().interact_selectable(&response, on);
        let painter = ui.painter();
        painter.rect(
            rect,
            4.0,
            visuals.weak_bg_fill,
            visuals.bg_stroke,
            egui::StrokeKind::Inside,
        );
        let image =
            egui::Rect::from_min_size(rect.min + egui::vec2(pad, pad), egui::vec2(tile, tile));
        egui::Image::new((swatch.id(), image.size()))
            .corner_radius(3.0)
            .paint_at(ui, image);
        // The theme sets one text colour for everything; use it here too.
        let color = ui
            .visuals()
            .override_text_color
            .unwrap_or_else(|| visuals.text_color());
        let mut job = egui::text::LayoutJob::simple_singleline(
            name.to_owned(),
            egui::FontId::proportional(10.5),
            color,
        );
        job.wrap = egui::text::TextWrapping::truncate_at_width(size.x - 4.0);
        let galley = painter.layout_job(job);
        let at = egui::pos2(rect.center().x - galley.size().x * 0.5, image.max.y + 2.0);
        painter.galley(at, galley, color);
    }
    response
}

impl AmberApp {
    /// What the Design tab is for, with a way into each tool.
    pub(super) fn design_intro(&mut self, ui: &mut egui::Ui) {
        use egui_phosphor::regular as icon;
        ui.heading(format!("{}  Design", icon::PENCIL_RULER));
        ui.label("Change the models themselves. Pick a tool on the left, or one of these:");
        for (tool, text) in [
            (
                Tool::Shapes,
                format!(
                    "{}  Shapes: boxes, cylinders, spheres and more, as models or as parts",
                    icon::SHAPES
                ),
            ),
            (
                Tool::Text,
                format!("{}  Text: raised or sunken lettering", icon::TEXT_T),
            ),
            (
                Tool::Svg,
                format!(
                    "{}  SVG: a logo or drawing pressed into a surface",
                    icon::FILE_SVG
                ),
            ),
            (
                Tool::Texture,
                format!(
                    "{}  Texture: knurling, wood, leather, or your own picture",
                    icon::PAINT_ROLLER
                ),
            ),
            (
                Tool::Lithophane,
                format!(
                    "{}  Lithophane: a picture that shows when lit from behind",
                    icon::IMAGE
                ),
            ),
            (
                Tool::Cut,
                format!(
                    "{}  Cut: on a plane at any angle, with pegs or pins",
                    icon::KNIFE
                ),
            ),
            (
                Tool::Combine,
                format!(
                    "{}  Combine: join models, cut one out of another, or bake parts into one",
                    icon::UNITE
                ),
            ),
            (
                Tool::Drill,
                format!(
                    "{}  Drill: holes for magnets, screws and nuts",
                    icon::CROSSHAIR
                ),
            ),
            (
                Tool::Mesh,
                format!(
                    "{}  Mesh: repair, simplify, smooth or wrap in a hull",
                    icon::WRENCH
                ),
            ),
        ] {
            if ui.link(text).clicked() {
                self.tool = tool;
            }
        }
        ui.label(
            egui::RichText::new(
                "Each change is one undo step. When the models are done, Prepare lays them out and supports them.",
            )
            .weak(),
        );
    }

    // -----------------------------------------------------------------------
    // Texture

    pub(super) fn texture_ui(&mut self, ui: &mut egui::Ui) {
        use egui_phosphor::regular as icon;
        ui.heading(format!("{}  Texture", icon::PAINT_ROLLER));
        let target = self.doc.edit_target().map(|id| self.doc.owner(id));
        let mut texture = target
            .and_then(|id| self.doc.object(id))
            .map_or(self.texture_template, |obj| obj.texture);
        let before = texture;
        let mut settled = true;
        self.describe_ui(ui, &mut texture);
        ui.separator();
        self.texture_gallery(ui, &mut texture);
        ui.separator();
        self.texture_settings(ui, &mut texture, &mut settled);
        if texture != before {
            self.texture_template = texture;
            if let Some(id) = target {
                if !self.paint_armed {
                    self.doc.remember_paint(id);
                    self.paint_armed = true;
                }
                self.doc.set_texture(id, texture);
                self.invalidate_slice();
            }
        }
        if settled && !ui.ctx().input(|i| i.pointer.primary_down()) {
            self.paint_armed = false;
        }
        ui.separator();
        self.brush_ui(ui);
        ui.separator();
        match target {
            Some(id) => self.texture_model_ui(ui, id),
            None => {
                ui.label("Pick a texture, then paint it on a model. Click a model to see its own.");
            }
        }
    }

    /// The library: a shelf of tiles, one per texture.
    fn texture_gallery(&mut self, ui: &mut egui::Ui, texture: &mut Texture) {
        use egui_phosphor::regular as icon;
        ui.horizontal_wrapped(|ui| {
            for shelf in Category::ALL {
                if ui
                    .selectable_label(self.texture_shelf == shelf, shelf.label())
                    .clicked()
                {
                    self.texture_shelf = shelf;
                }
            }
        });
        let dark = ui.visuals().dark_mode;
        let patterns = self.texture_shelf.patterns();
        let tile = 60.0;
        let mut remove = None;
        let mut add = false;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(4.0, 6.0);
            for &pattern in &patterns {
                let swatch = self.swatch(ui.ctx(), pattern, dark);
                let on = texture.pattern == pattern;
                let response = texture_tile(ui, &swatch, &pattern.name(), on, tile).on_hover_text(pattern.about());
                if response.clicked() {
                    texture.pattern = pattern;
                }
                if let Pattern::Custom(id) = pattern {
                    response.context_menu(|ui| {
                        if ui.button("Remove from my textures").clicked() {
                            remove = Some(id);
                            ui.close();
                        }
                    });
                }
            }
            if self.texture_shelf == Category::Mine
                && ui
                    .add_sized(
                        egui::vec2(tile + 8.0, tile + 22.0),
                        egui::Button::new(format!("{}\nAdd your\nown…", icon::PLUS)),
                    )
                    .on_hover_text(
                        "A PNG, JPEG, BMP, WebP, TGA, TIFF or GIF picture. Light parts stand up, dark parts sink in. Pictures that tile without a seam work best.",
                    )
                    .clicked()
            {
                add = true;
            }
        });
        if self.texture_shelf == Category::Mine && patterns.is_empty() {
            ui.label(
                egui::RichText::new(
                    "Your own textures go here. Add a picture: a photo of bark, a pattern you drew, a scan of fabric.",
                )
                .weak(),
            );
        }
        if add && let Some(id) = self.add_picture() {
            texture.pattern = Pattern::Custom(id);
        }
        if let Some(id) = remove {
            self.remove_picture(id, texture);
        }
    }

    /// The preview tile for a texture, drawn once and kept.
    fn swatch(&mut self, ctx: &egui::Context, pattern: Pattern, dark: bool) -> egui::TextureHandle {
        if let Some(handle) = self.swatches.get(&(pattern, dark)) {
            return handle.clone();
        }
        let px = 96;
        let rgba = texture::swatch(
            &Texture {
                pattern,
                ..Texture::default()
            },
            px,
            dark,
        );
        let image = egui::ColorImage::from_rgba_unmultiplied([px, px], &rgba);
        let handle = ctx.load_texture(
            format!("texture-{pattern:?}-{dark}"),
            image,
            egui::TextureOptions::LINEAR,
        );
        self.swatches.insert((pattern, dark), handle.clone());
        handle
    }

    /// Asks for a picture, adds it to the library and keeps a copy for next
    /// time. Returns its id.
    fn add_picture(&mut self) -> Option<u64> {
        let path = rfd::FileDialog::new()
            .add_filter(
                "Pictures",
                &[
                    "png", "jpg", "jpeg", "bmp", "webp", "tga", "tif", "tiff", "gif",
                ],
            )
            .pick_file()?;
        let name = path.file_name().map_or_else(
            || "Picture".to_string(),
            |n| n.to_string_lossy().into_owned(),
        );
        let made = std::fs::read(&path)
            .map_err(|e| format!("Could not read {}: {e}", path.display()))
            .and_then(|bytes| Heightmap::from_picture(&bytes, &name));
        let map = match made {
            Ok(map) => map,
            Err(err) => {
                self.status = err;
                return None;
            }
        };
        let png = map.to_png();
        let shown = map.name.clone();
        let id = texture::add_picture(map);
        let kept = picture_dir().is_some_and(|dir| {
            std::fs::create_dir_all(&dir).is_ok()
                && std::fs::write(texture::picture_file(&dir, id), &png).is_ok()
        });
        self.status = if kept {
            format!("Added {shown} to your textures. Paint it on a model.")
        } else {
            format!("Added {shown} for now, but it could not be saved for next time.")
        };
        Some(id)
    }

    fn remove_picture(&mut self, id: u64, texture: &mut Texture) {
        if let Some(dir) = picture_dir() {
            texture::delete_picture_files(&dir, id);
        }
        let in_use = self
            .doc
            .objects
            .iter()
            .any(|obj| obj.texture.pattern == Pattern::Custom(id));
        if in_use {
            self.status = "Taken out of your library. The models that use it keep it until you change their texture.".into();
            // It stays loaded for those models, but is no longer offered.
        } else {
            texture::forget_picture(id);
            self.swatches.retain(|(p, _), _| *p != Pattern::Custom(id));
            self.status = "Removed that picture from your textures.".into();
        }
        if texture.pattern == Pattern::Custom(id) && !in_use {
            texture.pattern = Pattern::Knurl;
        }
    }

    /// Depth, size, angle and the rest, for the texture picked.
    fn texture_settings(&mut self, ui: &mut egui::Ui, texture: &mut Texture, settled: &mut bool) {
        let pattern = texture.pattern;
        ui.strong(pattern.name());
        ui.label(egui::RichText::new(pattern.about()).weak());
        if let Pattern::Custom(id) = pattern
            && texture::picture(id).is_none()
        {
            ui.colored_label(
                egui::Color32::from_rgb(230, 150, 60),
                "This picture is not in your library, so the texture prints flat. Add the picture again.",
            );
        }
        ui.horizontal_wrapped(|ui| {
            let way = (texture.sunken, texture.both_ways);
            if ui
                .radio(!way.0 && !way.1, "Raised")
                .on_hover_text("The pattern stands out of the surface.")
                .clicked()
            {
                (texture.sunken, texture.both_ways) = (false, false);
            }
            if ui
                .radio(way.0 && !way.1, "Sunken")
                .on_hover_text("The pattern cuts into the surface.")
                .clicked()
            {
                (texture.sunken, texture.both_ways) = (true, false);
            }
            if ui
                .radio(way.1, "Both ways")
                .on_hover_text("Mid grey stays on the surface: light parts stand out, dark parts sink in, so the part keeps about the same size and volume.")
                .clicked()
            {
                texture.both_ways = true;
            }
            ui.checkbox(&mut texture.invert, "Invert")
                .on_hover_text("Swap high and low: grooves become ridges.");
        });
        let mut slider = |ui: &mut egui::Ui, slider: egui::Slider, tip: &str| {
            let response = ui.add(slider).on_hover_text(tip);
            if response.dragged() {
                *settled = false;
            }
        };
        slider(
            ui,
            egui::Slider::new(&mut texture.depth_mm, 0.05..=2.0)
                .update_while_editing(false)
                .logarithmic(true)
                .text("depth")
                .suffix(" mm")
                .max_decimals(2),
            "How far the pattern stands out, or cuts in. 0.3 to 0.6 mm reads well and still feels smooth enough to hold.",
        );
        let (size_label, size_tip) = if pattern == Pattern::Fuzzy {
            ("point spacing", "How far apart the random points are.")
        } else {
            ("repeat", "One repeat of the pattern on the printed part.")
        };
        slider(
            ui,
            egui::Slider::new(&mut texture.size_mm, 0.3..=20.0)
                .update_while_editing(false)
                .logarithmic(true)
                .text(size_label)
                .suffix(" mm")
                .max_decimals(2),
            size_tip,
        );
        if pattern.turns() {
            slider(
                ui,
                egui::Slider::new(&mut texture.angle_deg, -90.0..=90.0)
                    .update_while_editing(false)
                    .text("angle")
                    .suffix("°")
                    .max_decimals(0),
                "Turns the pattern. Wrapped round a model it leans into a spiral.",
            );
        }
        if pattern.layered() {
            let mut octaves = u32::from(texture.octaves);
            slider(
                ui,
                egui::Slider::new(&mut octaves, 1..=8)
                    .update_while_editing(false)
                    .text("detail layers"),
                "Layers of finer and finer noise on top of each other.",
            );
            texture.octaves = octaves as u8;
            slider(
                ui,
                egui::Slider::new(&mut texture.persistence, 0.1..=0.9)
                    .update_while_editing(false)
                    .text("roughness")
                    .max_decimals(2),
                "How strong each finer layer is. Higher is rougher.",
            );
        }
        if pattern.uses_mapping() {
            self.mapping_ui(ui, texture, settled);
        }
        Self::plain_faces_ui(ui, texture, settled);
    }

    /// Faces facing up or down that stay smooth.
    fn plain_faces_ui(ui: &mut egui::Ui, texture: &mut Texture, settled: &mut bool) {
        ui.horizontal(|ui| {
            ui.label("Leave plain:");
            for (on, deg, label, tip) in [
                (
                    texture.plain_top_deg > 0.0,
                    &mut texture.plain_top_deg,
                    "the top",
                    "Faces pointing up stay smooth, in the model's own frame (as it was made, before any turn on the plate).",
                ),
                (
                    texture.plain_bottom_deg > 0.0,
                    &mut texture.plain_bottom_deg,
                    "the bottom",
                    "Faces pointing down stay smooth, such as a base that sits flat on the plate.",
                ),
            ] {
                let mut keep = on;
                if ui.checkbox(&mut keep, label).on_hover_text(tip).changed() {
                    *deg = if keep { 30.0 } else { 0.0 };
                }
            }
        });
        for (deg, which) in [
            (&mut texture.plain_top_deg, "top"),
            (&mut texture.plain_bottom_deg, "bottom"),
        ] {
            if *deg > 0.0 {
                let response = ui
                    .add(
                        egui::Slider::new(deg, 1.0..=90.0).update_while_editing(false)
                            .text(format!("plain {which}, within"))
                            .suffix("°")
                            .max_decimals(0),
                    )
                    .on_hover_text("How far a face may lean from flat and still stay plain. 90° keeps the whole half plain.");
                if response.dragged() {
                    *settled = false;
                }
            }
        }
    }

    /// How a flat pattern or picture is laid on the model, and its
    /// stretch, shift and softness.
    /// A direction on the plate, turned into the frame of the model being
    /// textured, where its texture is laid.
    fn in_model_frame(&self, direction: Vec3) -> Vec3 {
        let Some(obj) = self
            .doc
            .edit_target()
            .map(|id| self.doc.owner(id))
            .and_then(|id| self.doc.object(id))
        else {
            return direction;
        };
        let r = obj.rotation_deg;
        let turn = glam::Mat3::from_euler(
            glam::EulerRot::XYZ,
            r.x.to_radians(),
            r.y.to_radians(),
            r.z.to_radians(),
        );
        turn.transpose() * direction
    }

    fn mapping_ui(&mut self, ui: &mut egui::Ui, texture: &mut Texture, settled: &mut bool) {
        let mut slider = |ui: &mut egui::Ui, slider: egui::Slider, tip: &str| {
            if ui.add(slider).on_hover_text(tip).dragged() {
                *settled = false;
            }
        };
        egui::ComboBox::from_label("mapping")
            .selected_text(texture.mapping.label())
            .height(400.0)
            .show_ui(ui, |ui| {
                for mapping in Mapping::ALL {
                    ui.selectable_value(&mut texture.mapping, mapping, mapping.label())
                        .on_hover_text(mapping.about());
                }
            })
            .response
            .on_hover_text(texture.mapping.about());
        let mapping = texture.mapping;
        if mapping.blends() {
            let (label, tip) = if mapping == Mapping::Box {
                (
                    "corner blend",
                    "How softly the three sides blend into each other. Low keeps each side crisp.",
                )
            } else {
                (
                    "seam blend",
                    "How wide the blend is where one side of the mapping meets the next. Low leaves a crisp seam.",
                )
            };
            slider(
                ui,
                egui::Slider::new(&mut texture.blend, 0.0..=1.0)
                    .update_while_editing(false)
                    .text(label)
                    .max_decimals(2),
                tip,
            );
        }
        if mapping.aimed() {
            let (what, tip) = match mapping {
                Mapping::Sphere => (
                    "pole",
                    "Which way the globe's pole points. The pattern gathers in at the poles, so point them where they show least.",
                ),
                Mapping::WrapAimed => (
                    "axis",
                    "The line the pattern wraps around, like the middle of a can.",
                ),
                _ => (
                    "aim",
                    "The side the pattern is projected from, like a slide projector. Surfaces facing it read the pattern the right way round.",
                ),
            };
            slider(
                ui,
                egui::Slider::new(&mut texture.aim_turn_deg, -180.0..=180.0)
                    .update_while_editing(false)
                    .text(format!("{what} turned"))
                    .suffix("°")
                    .max_decimals(0),
                &format!(
                    "{tip}\n\nTurned round the plate: 0° points to +X, 90° to +Y, in the model's own frame."
                ),
            );
            slider(
                ui,
                egui::Slider::new(&mut texture.aim_tilt_deg, -90.0..=90.0)
                    .update_while_editing(false)
                    .text(format!("{what} tilted"))
                    .suffix("°")
                    .max_decimals(0),
                &format!(
                    "{tip}\n\nTilted up from flat: 90° points straight up, −90° straight down."
                ),
            );
            ui.horizontal_wrapped(|ui| {
                ui.label("Point it");
                for (label, direction, about) in [
                    ("Up", Vec3::Z, "Straight up from the plate."),
                    ("Front", Vec3::NEG_Y, "Towards the front of the plate."),
                    ("Right", Vec3::X, "Towards the right of the plate."),
                ] {
                    if ui.small_button(label).on_hover_text(about).clicked() {
                        texture.aim_along(self.in_model_frame(direction));
                    }
                }
                if ui
                    .small_button("At me")
                    .on_hover_text("Towards you, along the way you are looking at the model now.")
                    .clicked()
                {
                    let towards = self.camera.eye() - self.camera.target;
                    texture.aim_along(self.in_model_frame(towards));
                }
            });
        }
        if mapping.has_caps() {
            slider(
                ui,
                egui::Slider::new(&mut texture.cap_deg, 0.0..=90.0)
                    .update_while_editing(false)
                    .text("end caps within")
                    .suffix("°")
                    .max_decimals(0),
                "Surfaces this close to facing along the axis are ends, and take the pattern flat instead of wrapped. 0 wraps everything.",
            );
        }
        egui::CollapsingHeader::new("Stretch, shift and soften")
            .id_salt("texture-stretch")
            .show(ui, |ui| {
                let mut tall = texture.size_v_mm > 0.0;
                if ui
                    .checkbox(&mut tall, "Its own height")
                    .on_hover_text(
                        "Stretch the pattern: a repeat taller or shorter than it is wide.",
                    )
                    .changed()
                {
                    texture.size_v_mm = if tall { texture.size_mm } else { 0.0 };
                }
                if tall {
                    slider(
                        ui,
                        egui::Slider::new(&mut texture.size_v_mm, 0.3..=20.0)
                            .update_while_editing(false)
                            .logarithmic(true)
                            .text("repeat height")
                            .suffix(" mm")
                            .max_decimals(2),
                        "One repeat up the surface. The repeat above is its width.",
                    );
                }
                for (k, label) in [(0, "shift across"), (1, "shift up")] {
                    let mut percent = texture.offset[k] * 100.0;
                    slider(
                        ui,
                        egui::Slider::new(&mut percent, 0.0..=100.0)
                            .update_while_editing(false)
                            .text(label)
                            .suffix("% of a repeat")
                            .max_decimals(0),
                        "Slides the pattern so a groove or a tile lands where you want it.",
                    );
                    texture.offset[k] = (percent / 100.0).rem_euclid(1.0);
                }
                slider(
                    ui,
                    egui::Slider::new(&mut texture.soften, 0.0..=1.0)
                        .update_while_editing(false)
                        .text("soften")
                        .max_decimals(2),
                    "Rounds off sharp edges in the pattern, so it prints and feels smoother.",
                );
            });
    }

    /// What to do with the texture on the model.
    fn texture_model_ui(&mut self, ui: &mut egui::Ui, id: u64) {
        let painted = self
            .doc
            .object(id)
            .is_some_and(|obj| obj.painted(paint::TEXTURE).is_some());
        ui.horizontal_wrapped(|ui| {
            if ui
                .button("Texture the whole model")
                .on_hover_text("Paint every face. Erase where you want it plain.")
                .clicked()
                && self.doc.paint_all(id, paint::TEXTURE, paint::TEXTURE)
            {
                self.invalidate_slice();
                self.status = "The whole model is textured. Undo takes it off.".into();
            }
            if ui
                .add_enabled(painted, egui::Button::new("Clear texture"))
                .clicked()
                && self.doc.clear_paint(id, paint::TEXTURE)
            {
                self.invalidate_slice();
                self.status = "Texture cleared. Undo puts it back.".into();
            }
        });
        let mut relief = self.plate_view.relief;
        if ui
            .checkbox(&mut relief, "Show the texture")
            .on_hover_text("Off shows only where the paint is, which is quicker on a big model.")
            .changed()
        {
            self.plate_view.relief = relief;
            self.view_rev = self.view_rev.wrapping_add(1);
        }
        let supported = self.doc.supports.iter().any(|s| s.object_id == id);
        if painted && supported {
            ui.label(
                egui::RichText::new(
                    "Tips land on the plain surface. Leave the underside they hold untextured, most of all with a sunken pattern.",
                )
                .weak(),
            );
        }
        if painted {
            // Deeper than a tenth of the thinnest side can break through
            // or swallow a thin part.
            let thinnest = self
                .doc
                .object(id)
                .and_then(Document::world_bounds)
                .map(|(lo, hi)| (hi - lo).min_element());
            let depth = self.doc.object(id).map_or(0.0, |obj| obj.texture.depth_mm);
            if let Some(thin) = thinnest.filter(|&t| depth > 0.1 * t) {
                ui.colored_label(
                    egui::Color32::from_rgb(230, 150, 60),
                    format!(
                        "The texture is {depth:.2} mm deep on a part {thin:.1} mm across at its thinnest: more than a tenth of it, so thin walls may break through."
                    ),
                );
            }
            ui.label(
                egui::RichText::new(
                    "The texture prints with the model. Cut, split and the booleans press it in for good.",
                )
                .weak(),
            );
        }
    }

    /// A stroke on a model with no texture yet gives it the one picked.
    pub(super) fn adopt_texture(&mut self, id: u64) {
        if self.tool != Tool::Texture {
            return;
        }
        let fresh = self
            .doc
            .object(id)
            .is_some_and(|obj| obj.painted(paint::TEXTURE).is_none());
        if fresh {
            self.doc.set_texture(id, self.texture_template);
        }
    }

    // -----------------------------------------------------------------------
    // Shapes

    pub(super) fn shapes_ui(&mut self, ui: &mut egui::Ui) {
        use egui_phosphor::regular as icon;
        ui.heading(format!("{}  Shapes", icon::SHAPES));
        ui.horizontal_wrapped(|ui| {
            for kind in ShapeKind::ALL {
                let on = self.shape.kind == kind;
                if ui
                    .selectable_label(on, format!("{}  {}", shape_icon(kind), kind.label()))
                    .clicked()
                    && !on
                {
                    self.shape = Shape::of(kind);
                }
            }
        });
        ui.separator();
        self.shape_fields(ui);
        ui.separator();
        let host = self
            .doc
            .edit_target()
            .map(|id| self.doc.owner(id))
            .filter(|id| self.doc.object(*id).is_some_and(|o| o.label.is_none()));
        if host.is_none() && self.shape_use != ShapeUse::Model {
            self.shape_use = ShapeUse::Model;
        }
        ui.horizontal_wrapped(|ui| {
            ui.radio_value(&mut self.shape_use, ShapeUse::Model, "A model of its own")
                .on_hover_text("A new model on the plate.");
            ui.add_enabled_ui(host.is_some(), |ui| {
                ui.radio_value(&mut self.shape_use, ShapeUse::Add, "Join to the model")
                    .on_hover_text("Another part of the selected model, sitting on top of it. Move it where you want it.");
                ui.radio_value(&mut self.shape_use, ShapeUse::Cut, "Cut out of the model")
                    .on_hover_text("A negative part: it cuts its shape out of the selected model, for a pocket, a slot or a hole.");
            });
        });
        if host.is_none() {
            ui.label(
                egui::RichText::new("Select a model to join a shape to it or cut one out of it.")
                    .weak(),
            );
        }
        let label = match self.shape_use {
            ShapeUse::Model => format!(
                "{}  Add {}",
                icon::PLUS,
                self.shape.kind.label().to_lowercase()
            ),
            ShapeUse::Add => format!(
                "{}  Join {}",
                icon::UNITE,
                self.shape.kind.label().to_lowercase()
            ),
            ShapeUse::Cut => format!(
                "{}  Cut out {}",
                icon::SUBTRACT,
                self.shape.kind.label().to_lowercase()
            ),
        };
        if ui
            .add(egui::Button::new(label).fill(egui::Color32::from_rgb(176, 92, 32)))
            .clicked()
        {
            self.add_solid(host);
        }
        ui.label(
            egui::RichText::new(
                "Move, Rotate and Scale place it. A cut-out shows red and cuts the model when it slices; Combine bakes it in for good.",
            )
            .weak(),
        );
    }

    /// The measurements that matter for the shape picked.
    fn shape_fields(&mut self, ui: &mut egui::Ui) {
        let s = &mut self.shape;
        let big = 0.2..=1000.0;
        match s.kind {
            ShapeKind::Box | ShapeKind::Wedge | ShapeKind::Pyramid => {
                mm_field(ui, "width", &mut s.size.x, big.clone(), "Along X.");
                mm_field(ui, "depth", &mut s.size.y, big.clone(), "Along Y.");
                mm_field(ui, "height", &mut s.size.z, big.clone(), "Along Z.");
                if s.kind == ShapeKind::Box {
                    let most = s.size.x.min(s.size.y) * 0.5;
                    mm_field(
                        ui,
                        "round corners",
                        &mut s.round_mm,
                        0.0..=most,
                        "Rounds the four upright edges.",
                    );
                }
            }
            ShapeKind::Cylinder | ShapeKind::Capsule | ShapeKind::Prism => {
                let mut d = s.size.x;
                let tip = if s.kind == ShapeKind::Prism {
                    "Across the corners."
                } else {
                    "Across the round."
                };
                if mm_field(ui, "diameter", &mut d, big.clone(), tip) {
                    s.size.x = d;
                    s.size.y = d;
                }
                mm_field(ui, "height", &mut s.size.z, big.clone(), "Along Z.");
                if s.kind == ShapeKind::Prism {
                    ui.add(
                        egui::Slider::new(&mut s.sides, 3..=12)
                            .update_while_editing(false)
                            .text("sides"),
                    );
                }
            }
            ShapeKind::Sphere => {
                let mut d = s.size.x;
                if mm_field(ui, "diameter", &mut d, big.clone(), "Across the ball.") {
                    s.size = Vec3::splat(d);
                }
            }
            ShapeKind::Cone => {
                let mut d = s.size.x;
                if mm_field(ui, "base", &mut d, big.clone(), "Across the bottom.") {
                    s.size.x = d;
                    s.size.y = d;
                }
                let mut top = s.top * s.size.x;
                if mm_field(
                    ui,
                    "top",
                    &mut top,
                    0.0..=s.size.x,
                    "Across the top. 0 comes to a point.",
                ) {
                    s.top = (top / s.size.x.max(0.01)).clamp(0.0, 1.0);
                }
                mm_field(ui, "height", &mut s.size.z, big.clone(), "Along Z.");
            }
            ShapeKind::Torus => {
                let mut d = s.size.x;
                if mm_field(
                    ui,
                    "outside",
                    &mut d,
                    big.clone(),
                    "Across the outside of the ring.",
                ) {
                    s.size.x = d;
                    s.size.y = d;
                }
                let most = s.size.x * 0.5;
                mm_field(
                    ui,
                    "thickness",
                    &mut s.size.z,
                    0.2..=most,
                    "How thick the ring's tube is.",
                );
            }
            ShapeKind::Tube => {
                let mut d = s.size.x;
                if mm_field(ui, "outside", &mut d, big.clone(), "Across the outside.") {
                    s.size.x = d;
                    s.size.y = d;
                }
                let most = (s.size.x * 0.5 - 0.1).max(0.1);
                mm_field(
                    ui,
                    "wall",
                    &mut s.wall_mm,
                    0.1..=most,
                    "How thick the tube's wall is.",
                );
                mm_field(ui, "height", &mut s.size.z, big, "Along Z.");
            }
        }
    }

    /// Adds the shape picked: as a model, or as a part of `host`.
    fn add_solid(&mut self, host: Option<u64>) {
        let shape = self.shape.sanitized();
        let mesh = shape.mesh();
        let size = shape.size;
        let plate = self.plate();
        let name = shape.kind.label().to_string();
        let host_box = host
            .and_then(|id| self.doc.object(id))
            .and_then(Document::world_bounds);
        let (at, join) = match (self.shape_use, host, host_box) {
            (ShapeUse::Add, Some(id), Some((min, max))) => (
                Vec3::new((min.x + max.x) * 0.5, (min.y + max.y) * 0.5, max.z),
                Some((id, VolumeKind::Part)),
            ),
            (ShapeUse::Cut, Some(id), Some((min, max))) => (
                // Half in, half out of the top, so it reads as a pocket.
                Vec3::new(
                    (min.x + max.x) * 0.5,
                    (min.y + max.y) * 0.5,
                    max.z - size.z * 0.5,
                ),
                Some((id, VolumeKind::Negative)),
            ),
            _ => (self.free_spot(size, plate), None),
        };
        let id = self.doc.add_solid(name.clone(), mesh, at, join);
        self.picked.clear();
        self.picked.insert(id);
        self.export_name = default_export_name(&self.doc, self.machine.extension);
        self.invalidate_slice();
        self.status = match join {
            None => format!(
                "Added a {}. Move it where you want it.",
                name.to_lowercase()
            ),
            Some((_, VolumeKind::Part)) => format!(
                "Joined a {} to the model. Move it where you want it.",
                name.to_lowercase()
            ),
            Some((_, VolumeKind::Negative)) => format!(
                "A {} now cuts the model, shown red. Move it where the cut should be.",
                name.to_lowercase()
            ),
        };
    }

    /// A place on the plate for a new model `size` big: right of the others
    /// if there is room, otherwise the middle.
    pub(super) fn free_spot(&self, size: Vec3, plate: Vec3) -> Vec3 {
        let middle = Vec3::new(plate.x * 0.5, plate.y * 0.5, 0.0);
        let mut right = f32::MIN;
        let mut y = middle.y;
        for obj in &self.doc.objects {
            if let Some((min, max)) = Document::world_bounds(obj)
                && max.x > right
            {
                right = max.x;
                y = (min.y + max.y) * 0.5;
            }
        }
        if right == f32::MIN {
            return middle;
        }
        let x = right + 4.0 + size.x * 0.5;
        if x + size.x * 0.5 < plate.x - 2.0 {
            Vec3::new(
                x,
                y.clamp(size.y * 0.5, (plate.y - size.y * 0.5).max(size.y * 0.5)),
                0.0,
            )
        } else {
            middle
        }
    }
}
