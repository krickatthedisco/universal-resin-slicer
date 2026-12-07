//! Text on a model: the settings of one piece of raised or sunken
//! lettering, and the solid built from them.
//!
//! A label is a part of its host's assembly. Raised text is an extra part
//! that fuses with the model; sunken text is a negative part that the
//! slicer cuts out of it at the printer's own pixel size, so no mesh
//! boolean is ever needed. The solid is kept in the host's own coordinates
//! and the label takes the host's place on the plate, so it rides along
//! with every move, turn and scale of the model.

use crate::bvh::Bvh;
use crate::emboss::{Flat, Frame, Relief, extrude};
use crate::mesh::Mesh;
use crate::text::{TextError, TextStyle, layout};
use glam::{Mat3, Mat4, Vec3};
use lyon_tessellation::FillRule;
use serde::{Deserialize, Serialize};

fn yes() -> bool {
    true
}

fn plus_z() -> [f32; 3] {
    [0.0, 0.0, 1.0]
}

fn plus_y() -> [f32; 3] {
    [0.0, 1.0, 0.0]
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Label {
    pub text: String,
    pub style: TextStyle,
    /// How far raised text stands out, or how deep sunken text goes.
    pub depth_mm: f32,
    /// Bend the letters over a curved surface instead of keeping them flat.
    #[serde(default = "yes")]
    pub follow_surface: bool,
    /// Turn about the surface normal.
    #[serde(default)]
    pub angle_deg: f32,
    /// The model this text sits on, or zero for a text model of its own.
    #[serde(default)]
    pub host: u64,
    /// Where on the host, in the host's own coordinates.
    #[serde(default)]
    pub anchor: [f32; 3],
    #[serde(default = "plus_z")]
    pub normal: [f32; 3],
    /// Which way is up for the letters, in the host's own coordinates.
    #[serde(default = "plus_y")]
    pub up: [f32; 3],
}

impl Default for Label {
    fn default() -> Self {
        Self {
            text: "Amber".into(),
            style: TextStyle::default(),
            depth_mm: 1.0,
            follow_surface: true,
            angle_deg: 0.0,
            host: 0,
            anchor: [0.0; 3],
            normal: plus_z(),
            up: plus_y(),
        }
    }
}

impl Label {
    /// A short name for the model list.
    pub fn title(&self) -> String {
        let line = self.text.lines().next().unwrap_or("").trim();
        let mut short: String = line.chars().take(18).collect();
        if line.chars().count() > 18 || self.text.lines().count() > 1 {
            short.push('…');
        }
        format!("Text \"{short}\"")
    }

    /// Where the label sits on its host, on the plate.
    pub fn world_frame(&self, host: Mat4) -> Frame {
        let linear = Mat3::from_mat4(host);
        let origin = host.transform_point3(Vec3::from_array(self.anchor));
        let normal = (linear.inverse().transpose() * Vec3::from_array(self.normal))
            .try_normalize()
            .unwrap_or(Vec3::Z);
        let up = linear * Vec3::from_array(self.up);
        Frame::new(origin, normal, up).rotated(self.angle_deg)
    }

    /// Puts the label at a plate point on its host, facing out along
    /// `normal`, reading upright for a viewer whose up is `view_up`.
    pub fn place(&mut self, host: Mat4, point: Vec3, normal: Vec3, view_up: Vec3) {
        let inv = host.inverse();
        let linear = Mat3::from_mat4(host);
        self.anchor = inv.transform_point3(point).to_array();
        // A normal goes back through the transpose; a direction through the inverse.
        self.normal = (linear.transpose() * normal)
            .try_normalize()
            .unwrap_or(Vec3::Z)
            .to_array();
        let frame = Frame::new(point, normal, view_up);
        self.up = (Mat3::from_mat4(inv) * frame.up)
            .try_normalize()
            .unwrap_or(Vec3::Y)
            .to_array();
        self.angle_deg = 0.0;
    }

    /// Slides the label to another point, keeping its turn. Its up
    /// direction turns with the surface, the way a sticker pushed over an
    /// edge would, so it keeps reading the same way round.
    pub fn slide(&mut self, host: Mat4, point: Vec3, normal: Vec3) {
        let inv = host.inverse();
        let linear = Mat3::from_mat4(host);
        let before = Vec3::from_array(self.normal);
        let after = (linear.transpose() * normal).try_normalize().unwrap_or(Vec3::Z);
        self.anchor = inv.transform_point3(point).to_array();
        self.normal = after.to_array();
        if let Some(before) = before.try_normalize() {
            let turn = glam::Quat::from_rotation_arc(before, after);
            let up = turn * Vec3::from_array(self.up);
            if let Some(up) = (up - after * up.dot(after)).try_normalize() {
                self.up = up.to_array();
            }
        }
    }
}

/// What a build has to tell the user.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Notes {
    /// Characters the font has no letter for.
    pub missing: Vec<char>,
    /// Some of the lettering runs past the edge of the model.
    pub hanging: bool,
}

impl Notes {
    /// One line for the user, or nothing when all is well.
    pub fn message(&self) -> String {
        let mut lines = Vec::new();
        if !self.missing.is_empty() {
            lines.push(format!(
                "This font has no letter for {}. Those are left out; pick another font to show them.",
                self.missing.iter().take(8).collect::<String>()
            ));
        }
        if self.hanging {
            lines.push(
                "Part of the text runs past the edge of the model. Slide it or make it smaller to keep it all on the surface."
                    .to_string(),
            );
        }
        lines.join(" ")
    }
}

/// What was built: the solid, and what the user should hear about it.
pub struct Built {
    pub mesh: Mesh,
    pub notes: Notes,
}

/// Builds the label's solid. On a host, `host` is the host's matrix and its
/// surface on the plate; the solid comes back in the host's own coordinates.
/// A text model of its own is built lying on its back, letters facing up,
/// with its bottom at zero.
pub fn build(label: &Label, engrave: bool, host: Option<(Mat4, &Bvh)>) -> Result<Built, TextError> {
    let laid = layout(&label.text, &label.style)?;
    let height = label.style.height_mm.clamp(0.1, 1000.0);
    let tolerance = (height * 0.002).clamp(0.003, 0.05);
    let mut flat = Flat::fill(&laid.path, tolerance, FillRule::NonZero).ok_or(TextError::Empty)?;
    let relief = Relief {
        engrave,
        depth_mm: label.depth_mm,
        follow_surface: label.follow_surface,
    };
    let mut hanging = false;
    let mesh = match host {
        Some((matrix, surface)) => {
            // Fine enough to hug a curve, coarse enough to stay quick.
            flat.refine((height * 0.12).clamp(0.2, 1.5));
            let frame = label.world_frame(matrix);
            let world = extrude(&flat, &frame, &relief, Some(surface));
            hanging = world.hanging > 0.02;
            let inv = matrix.inverse();
            let mut local = world
                .mesh
                .transformed(|p| inv.transform_point3(Vec3::from_array(p)).to_array());
            // The host's mirror turns the solid inside out on the way back;
            // its transform turns it right again on the plate.
            if matrix.determinant() < 0.0 {
                local.flip_winding();
            }
            local
        }
        None => {
            let frame = Frame::new(Vec3::ZERO, Vec3::Z, Vec3::Y).rotated(label.angle_deg);
            let mut mesh = extrude(&flat, &frame, &relief, None).mesh;
            if engrave {
                mesh.translate([0.0, 0.0, label.depth_mm.clamp(0.05, 100.0)]);
            }
            mesh
        }
    };
    Ok(Built {
        mesh,
        notes: Notes {
            missing: laid.missing,
            hanging,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::{EulerRot, Quat};

    fn closed(mesh: &Mesh) -> bool {
        let health = mesh.health();
        health.closed() && health.flipped == 0 && mesh.signed_volume_mm3() > 0.0
    }

    fn cube(size: f32) -> Mesh {
        crate::mesh::box_mesh([-size * 0.5; 3], [size * 0.5; 3])
    }

    #[test]
    fn a_label_on_a_turned_scaled_box_lands_on_its_face_in_its_frame() {
        let host = cube(20.0);
        let matrix = Mat4::from_scale_rotation_translation(
            Vec3::new(1.5, 1.0, 0.8),
            Quat::from_euler(EulerRot::XYZ, 0.3, -0.2, 0.9),
            Vec3::new(40.0, 50.0, 10.0),
        );
        let world = host.transformed(|p| matrix.transform_point3(Vec3::from_array(p)).to_array());
        let bvh = Bvh::build(&world.vertices, &world.indices);
        // The +X face of the box, on the plate.
        let normal_local = Vec3::X;
        let point = matrix.transform_point3(Vec3::new(10.0, 0.0, 0.0));
        let normal = (Mat3::from_mat4(matrix).inverse().transpose() * normal_local).normalize();
        let mut label = Label {
            text: "HIT".into(),
            ..Label::default()
        };
        label.place(matrix, point, normal, Vec3::Z);
        assert!((Vec3::from_array(label.anchor) - Vec3::new(10.0, 0.0, 0.0)).length() < 1e-3);
        assert!((Vec3::from_array(label.normal) - Vec3::X).length() < 1e-3);
        for engrave in [false, true] {
            let built = build(&label, engrave, Some((matrix, &bvh))).unwrap();
            assert!(closed(&built.mesh), "engrave {engrave}");
            // In the host's frame, the letters stand on the +X face: raised
            // text outside it, sunken text cutting in.
            let (min, max) = built.mesh.bounds().unwrap();
            if engrave {
                assert!(min[0] < 10.0 - 0.5 && max[0] > 10.0, "{min:?} {max:?}");
            } else {
                assert!(max[0] > 10.0 + 0.5 && min[0] < 10.0, "{min:?} {max:?}");
            }
            // Six millimetre capitals on the plate, whatever the host's scale.
            let plate = built
                .mesh
                .transformed(|p| matrix.transform_point3(Vec3::from_array(p)).to_array());
            let frame = label.world_frame(matrix);
            let (lo, hi) = plate.vertices.iter().fold((f32::MAX, f32::MIN), |(lo, hi), v| {
                let along = (Vec3::from_array(*v) - frame.origin).dot(frame.up);
                (lo.min(along), hi.max(along))
            });
            assert!((hi - lo - 6.0).abs() < 0.3, "letters {} mm tall", hi - lo);
        }
    }

    #[test]
    fn a_mirrored_host_still_gets_an_outward_solid() {
        let host = cube(20.0);
        let matrix = Mat4::from_scale(Vec3::new(-1.0, 1.0, 1.0));
        let world = host.transformed(|p| matrix.transform_point3(Vec3::from_array(p)).to_array());
        let mut world = world;
        world.flip_winding();
        let bvh = Bvh::build(&world.vertices, &world.indices);
        let mut label = Label::default();
        label.place(matrix, Vec3::new(0.0, 0.0, 10.0), Vec3::Z, Vec3::Y);
        let built = build(&label, false, Some((matrix, &bvh))).unwrap();
        // On the plate (mirrored back, winding flipped back) it is outward.
        let mut plate = built
            .mesh
            .transformed(|p| matrix.transform_point3(Vec3::from_array(p)).to_array());
        plate.flip_winding();
        assert!(closed(&plate));
    }

    #[test]
    fn a_text_model_lies_on_its_back_from_zero_up() {
        let label = Label {
            depth_mm: 2.0,
            ..Label::default()
        };
        for engrave in [false, true] {
            let built = build(&label, engrave, None).unwrap();
            assert!(closed(&built.mesh));
            let (min, max) = built.mesh.bounds().unwrap();
            assert!(min[2].abs() < 1e-5 && (max[2] - 2.0).abs() < 1e-5);
        }
    }

    #[test]
    fn sliding_over_an_edge_keeps_the_reading_direction() {
        let mut label = Label::default();
        // On the front (-Y) face of a box, reading along +X, up +Z.
        label.place(Mat4::IDENTITY, Vec3::new(0.0, -10.0, 5.0), Vec3::NEG_Y, Vec3::Z);
        let before = label.world_frame(Mat4::IDENTITY);
        assert!((before.right() - Vec3::X).length() < 1e-4);
        // Pushed up and over onto the top face.
        label.slide(Mat4::IDENTITY, Vec3::new(0.0, -5.0, 10.0), Vec3::Z);
        let after = label.world_frame(Mat4::IDENTITY);
        assert!((after.right() - Vec3::X).length() < 1e-4, "{:?}", after.right());
        assert!((after.up - Vec3::Y).length() < 1e-4, "{:?}", after.up);
    }

    #[test]
    fn titles_are_short() {
        let label = Label {
            text: "A very long line of lettering here\nand more".into(),
            ..Label::default()
        };
        assert_eq!(label.title(), "Text \"A very long line o…\"");
    }
}
