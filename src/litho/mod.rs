//! Lithophanes: pictures made into plates, lamps, cubes and globes that
//! show them when lit from behind. The resin is thick where the picture is
//! dark and thin where it is light.
//!
//! Everything comes out the way resin prints it best. Plates stand upright
//! on the bottom of their frame, so each layer is a thin strip: the peel is
//! gentle, nothing needs supports, and the shading is drawn at the screen's
//! pixel size rather than in layer steps. Lamps stand on their fitting end,
//! with their walls upright; a lamp that hangs from its socket prints upside
//! down and its pictures are turned to match. Globes print opening down.
//!
//! Each shape is one sheet: a region of a surface given a thickness, built
//! by [`sheet`]. Bases, socket rings, stands and loops are solids of their
//! own that overlap it; the slicer fills overlapping solids as one.

mod outline;
mod parts;
mod picture;
mod shapes;
mod sheet;

use outline::Form;
pub use outline::Outline;
pub use picture::{Picture, Tone};

use crate::mesh::Mesh;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::borrow::Borrow;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// An enum of choices with a name for the command line and a label for the
/// window.
macro_rules! choices {
    ($(#[$m:meta])* $name:ident { $($(#[$vm:meta])* $v:ident = $cli:literal, $label:literal;)+ }) => {
        $(#[$m])*
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
        pub enum $name { $($(#[$vm])* $v,)+ }

        impl $name {
            pub const ALL: &'static [$name] = &[$($name::$v,)+];

            /// The name on the command line.
            pub fn name(self) -> &'static str {
                match self { $($name::$v => $cli,)+ }
            }

            pub fn label(self) -> &'static str {
                match self { $($name::$v => $label,)+ }
            }

            pub fn from_name(name: &str) -> Option<$name> {
                let name = name.trim();
                Self::ALL.iter().copied().find(|c| c.name().eq_ignore_ascii_case(name))
            }

            /// All the names, for help and errors.
            pub fn names() -> String {
                Self::ALL.iter().map(|c| c.name()).collect::<Vec<_>>().join(", ")
            }
        }
    };
}

choices! {
    /// What the picture becomes.
    Shape {
        #[default]
        Flat = "flat", "Flat";
        Curved = "curved", "Curved";
        Cylinder = "cylinder", "Cylinder";
        Lampshade = "lampshade", "Lampshade";
        Prism = "prism", "Prism";
        Cube = "cube", "Cube";
        Globe = "globe", "Globe";
    }
}

choices! {
    /// How the frame looks.
    FrameStyle {
        #[default]
        Flat = "flat", "Flat";
        Raised = "raised", "Raised";
        Rounded = "rounded", "Rounded";
        Beveled = "beveled", "Beveled";
    }
}

choices! {
    /// How a picture fills a space of another shape.
    Fit {
        #[default]
        Fill = "fill", "Fill, cutting off the edges";
        Fit = "fit", "Fit, with blank edges";
        Stretch = "stretch", "Stretch";
    }
}

choices! {
    /// What a flat or curved plate stands on.
    Stand {
        #[default]
        None = "none", "None";
        Foot = "foot", "Foot";
    }
}

choices! {
    /// How a plate hangs.
    Hanger {
        #[default]
        None = "none", "None";
        Hole = "hole", "Hole";
        Loop = "loop", "Loop";
    }
}

choices! {
    /// What a lamp holds at its end.
    Fitting {
        #[default]
        Open = "open", "Open";
        Light = "light", "Light base";
        Socket = "socket", "Lamp socket";
    }
}

choices! {
    /// The light a light base holds.
    Light {
        #[default]
        Tealight = "tealight", "Tea light";
        Puck = "puck", "Puck light";
        Custom = "custom", "Custom size";
    }
}

choices! {
    /// The lamp fitting a socket ring goes over.
    Socket {
        E12 = "e12", "E12 candelabra";
        E14 = "e14", "E14 small screw";
        E26 = "e26", "E26 screw (US)";
        #[default]
        E27 = "e27", "E27 screw";
        B22 = "b22", "B22 bayonet";
        Harp = "harp", "Harp and finial";
        Custom = "custom", "Custom size";
    }
}

choices! {
    /// The top of a globe.
    Top {
        #[default]
        Vent = "vent", "Vent hole";
        Closed = "closed", "Closed";
        Loop = "loop", "Hanging loop";
    }
}

choices! {
    /// How picture luminance maps to resin thickness.
    ReliefCurve {
        #[default]
        Linear = "linear", "Linear";
        BeerLambert = "beer-lambert", "Beer-Lambert (resin light)";
        Sigmoid = "sigmoid", "S-curve (high pop)";
    }
}

choices! {
    /// Which wall of a light box holds the cord hole.
    CordSide {
        #[default]
        Right = "right", "Right side";
        Left = "left", "Left side";
        Bottom = "bottom", "Bottom";
        Top = "top", "Top";
    }
}

impl Shape {
    /// What the shape is, for a hover.
    pub fn about(self) -> &'static str {
        match self {
            Shape::Flat => "Plate in any outline · stands on its frame or hangs in a window",
            Shape::Curved => "Bent plate, picture outside · stands on its own",
            Shape::Cylinder => "Round lamp, picture all the way round",
            Shape::Lampshade => "Cone for a lamp socket or over a light",
            Shape::Prism => "Lamp with 3 to 12 flat sides, a picture on each",
            Shape::Cube => "Box of four pictures, optional lid",
            Shape::Globe => "Ball lit from inside · moon, world map or any picture",
        }
    }

    /// A lamp: a hollow round a light.
    pub fn lamp(self) -> bool {
        matches!(
            self,
            Shape::Cylinder | Shape::Lampshade | Shape::Prism | Shape::Cube | Shape::Globe
        )
    }
}

impl Light {
    /// Across and tall, in millimetres.
    pub fn size_mm(self) -> Option<[f32; 2]> {
        match self {
            Light::Tealight => Some([38.0, 16.0]),
            Light::Puck => Some([70.0, 20.0]),
            Light::Custom => None,
        }
    }
}

impl Socket {
    /// The hole the fitting passes through, with a little room.
    pub fn hole_mm(self) -> Option<f32> {
        match self {
            Socket::E12 => Some(28.0),
            Socket::E14 => Some(29.0),
            Socket::E26 => Some(39.0),
            Socket::E27 => Some(41.0),
            Socket::B22 => Some(29.0),
            Socket::Harp => Some(7.5),
            Socket::Custom => None,
        }
    }
}

/// How to make a lithophane. Sizes are in millimetres; a size of 0 follows
/// the picture where that makes sense.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Litho {
    /// Which round of designs these settings come from: saved settings
    /// from before the light box are brought up to date once.
    #[serde(default)]
    pub design: u32,
    pub shape: Shape,
    /// Flat and curved: across, frame included; curved, round the outside.
    pub width_mm: f32,
    /// Height, frame and rims included; 0 follows the picture. Globes are
    /// as tall as they are wide.
    pub height_mm: f32,
    pub outline: Outline,
    /// Rounds a rectangle's corners.
    pub corner_mm: f32,
    /// A star's points, and how far in its inner corners come, as a part of
    /// its radius.
    pub star_points: u32,
    pub star_inner: f32,
    /// How far a curved plate bends round, in degrees.
    pub curve_deg: f32,
    /// A cylinder's outside diameter.
    pub diameter_mm: f32,
    /// A lampshade's outside diameter at the bottom and at the top, as it
    /// stands in use.
    pub bottom_mm: f32,
    pub top_mm: f32,
    /// A prism's sides, and how wide each is.
    pub sides: u32,
    pub side_mm: f32,
    /// A cube's width and depth; its height is `height_mm`.
    pub cube_mm: [f32; 2],
    /// One picture all the way round a prism or cube, not one a side.
    pub panorama: bool,
    /// Make a lid for the cube.
    pub lid: bool,
    /// A globe's outside diameter, the opening it stands on, and its top.
    pub globe_mm: f32,
    pub opening_mm: f32,
    pub top: Top,
    pub vent_mm: f32,
    /// The picture covers the whole ball, as a moon or world map does.
    pub whole_sphere: bool,
    /// Thickness where the picture is white, and where it is black.
    pub thinnest_mm: f32,
    pub thickest_mm: f32,
    /// Distance between samples of the picture.
    pub step_mm: f32,
    /// Thick where the picture is light.
    pub negative: bool,
    /// The relief on the outside, the smooth face inside toward the light.
    pub relief_outside: bool,
    pub tone: Tone,
    pub fit: Fit,
    /// How many times the picture goes round a lamp or globe.
    pub repeat: u32,
    /// The frame round a plate, or the rims of a lamp, and their thickness.
    pub frame_mm: f32,
    pub frame_thick_mm: f32,
    pub frame_style: FrameStyle,
    /// How far a raised frame stands out in front.
    pub raise_mm: f32,
    /// Slope the step from the frame down to the picture at 45° on the
    /// relief's side, so the frame never hangs over the picture as it
    /// prints and its inner edge looks finished.
    pub bevel: bool,
    pub stand: Stand,
    /// The foot's depth front to back, and its height.
    pub stand_mm: [f32; 2],
    pub hanger: Hanger,
    /// The hanger hole's diameter, or the loop's inside diameter.
    pub hanger_mm: f32,
    pub fitting: Fitting,
    /// The socket is at the top in use: the lamp hangs from it.
    pub at_top: bool,
    pub light: Light,
    /// Your own light: across and tall.
    pub light_mm: [f32; 2],
    /// Extra room round the light, on its diameter.
    pub clearance_mm: f32,
    /// The base's height; 0 makes it as tall as the light.
    pub base_mm: f32,
    /// How far the base reaches out past the lamp.
    pub rim_mm: f32,
    pub socket: Socket,
    /// Your own socket hole.
    pub hole_mm: f32,
    /// The ring round the socket hole: its width and thickness.
    pub ring_mm: f32,
    pub ring_thick_mm: f32,
    /// Spokes from the ring to the wall; 0 makes a solid plate instead.
    pub spokes: u32,
    pub spoke_mm: f32,
    /// A notch at the fitting end for a cord, wide and tall.
    pub notch: bool,
    pub notch_mm: [f32; 2],
    /// Small vents where a lamp or box meets the bed, so resin flows into
    /// its inside as each layer lifts instead of pulling like a suction cup.
    pub vents: bool,
    /// Quarter turns clockwise for each side's picture, on top of `tone`'s
    /// turn. A side not listed is not turned.
    pub turns: Vec<u8>,
    /// Which part of each side's picture shows when filling cuts some of it
    /// off: across, -1 its left edge to 1 its right; up, -1 its bottom to 1
    /// its top. A side not listed shows the middle.
    pub crops: Vec<[f32; 2]>,
    /// The same for the lid's picture.
    pub lid_turn: u8,
    pub lid_crop: [f32; 2],
    /// Room above and below a cube's lid in its groove, so it slides in.
    pub lid_fit_mm: f32,
    /// A cube's light comes in through its back wall: the back is plain
    /// round the hole, the floor is closed, and the lid carries the top
    /// picture.
    pub light_back: bool,
    /// The bulb in a back-wall socket, across and long, to check it fits.
    pub bulb_mm: [f32; 2],
    /// A box behind a flat plate that holds a light, printed beside it.
    pub light_box: bool,
    /// Room for the light between the box's back and the plate.
    pub box_depth_mm: f32,
    /// The box's walls and back.
    pub box_wall_mm: f32,
    /// Room round the plate where it presses into the box.
    pub box_fit_mm: f32,
    /// A hole for the light's cord in the box's right side, by the back;
    /// 0 for none. Not in the back: the back prints on the bed, and a hole
    /// there would close into a little suction cup.
    pub cord_mm: f32,
    /// A keyhole high in the box's back, to hang it on a screw.
    pub keyhole: bool,
    /// A flat foot under a box whose outline has no flat bottom.
    pub box_foot: bool,
    /// Maximum mesh sample budget in millions of corners (default 2.4M).
    pub max_samples_m: f32,
    /// Luminance-to-thickness mapping curve (linear, Beer-Lambert, S-curve).
    pub relief_curve: ReliefCurve,
    /// Split the relief symmetrically onto both front and back faces.
    pub double_sided: bool,
    /// Inner frame bevel angle in degrees (default 45°).
    pub bevel_angle_deg: f32,
    /// Picture zoom multiplier inside the window (1.0 = default).
    pub zoom: f32,
    /// Light box back wall thickness in mm (0 = match box_wall_mm).
    pub box_back_mm: f32,
    /// Light box standing bottom floor thickness in mm (0 = match box_wall_mm).
    pub box_floor_mm: f32,
    /// Light box internal plate-rest ledge thickness in mm.
    pub box_ledge_mm: f32,
    /// Light box internal plate-rest ledge inward width in mm (0 = auto from frame).
    pub box_ledge_width_mm: f32,
    /// Which wall of the light box gets the cord pass-through opening.
    pub cord_side: CordSide,
    /// Keyhole screw-head diameter in mm.
    pub keyhole_head_mm: f32,
    /// Keyhole distance down from the top edge in mm.
    pub keyhole_drop_mm: f32,
    /// Cube bottom floor slab thickness in mm (0 = auto from frame/relief).
    pub cube_floor_mm: f32,
    /// Cube plain back wall thickness in mm when lit from back (0 = auto from frame).
    pub cube_back_mm: f32,
    /// Cube lid slide-in groove depth in mm.
    pub lid_groove_mm: f32,
    /// Bed-level anti-suction vent slot size [width, height] in mm.
    pub vent_size_mm: [f32; 2],
}

/// The round of designs this Amber makes: a cube is a light box, plates
/// face their relief out, and detail is 0.15 mm.
pub const DESIGN: u32 = 3;

impl Default for Litho {
    fn default() -> Self {
        Litho {
            design: DESIGN,
            shape: Shape::Flat,
            width_mm: 100.0,
            height_mm: 0.0,
            outline: Outline::Rectangle,
            corner_mm: 0.0,
            star_points: 5,
            star_inner: 0.45,
            curve_deg: 120.0,
            diameter_mm: 80.0,
            bottom_mm: 110.0,
            top_mm: 70.0,
            sides: 6,
            side_mm: 45.0,
            cube_mm: [80.0, 80.0],
            panorama: false,
            lid: false,
            globe_mm: 100.0,
            opening_mm: 60.0,
            top: Top::Vent,
            vent_mm: 8.0,
            whole_sphere: true,
            thinnest_mm: 0.8,
            thickest_mm: 3.0,
            step_mm: 0.15,
            negative: false,
            relief_outside: false,
            tone: Tone::default(),
            fit: Fit::Fill,
            repeat: 1,
            frame_mm: 5.0,
            frame_thick_mm: 3.5,
            frame_style: FrameStyle::Flat,
            raise_mm: 1.0,
            bevel: true,
            stand: Stand::None,
            stand_mm: [30.0, 6.0],
            hanger: Hanger::None,
            hanger_mm: 5.0,
            fitting: Fitting::Open,
            at_top: false,
            light: Light::Tealight,
            light_mm: [40.0, 20.0],
            clearance_mm: 1.0,
            base_mm: 0.0,
            rim_mm: 2.0,
            socket: Socket::E27,
            hole_mm: 30.0,
            ring_mm: 6.0,
            ring_thick_mm: 3.0,
            spokes: 3,
            spoke_mm: 6.0,
            notch: false,
            notch_mm: [12.0, 8.0],
            vents: true,
            turns: Vec::new(),
            crops: Vec::new(),
            lid_turn: 0,
            lid_crop: [0.0, 0.0],
            lid_fit_mm: 0.4,
            light_back: false,
            bulb_mm: [35.0, 60.0],
            light_box: false,
            box_depth_mm: 25.0,
            box_wall_mm: 2.0,
            box_fit_mm: 0.3,
            cord_mm: 6.0,
            keyhole: false,
            box_foot: true,
            max_samples_m: 2.4,
            relief_curve: ReliefCurve::Linear,
            double_sided: false,
            bevel_angle_deg: 45.0,
            zoom: 1.0,
            box_back_mm: 0.0,
            box_floor_mm: 0.0,
            box_ledge_mm: 1.5,
            box_ledge_width_mm: 0.0,
            cord_side: CordSide::Right,
            keyhole_head_mm: 9.0,
            keyhole_drop_mm: 16.0,
            cube_floor_mm: 0.0,
            cube_back_mm: 0.0,
            lid_groove_mm: 2.5,
            vent_size_mm: [4.0, 2.5],
        }
    }
}

impl Litho {
    /// The same settings with every value in a range that makes something.
    pub fn sanitized(&self) -> Litho {
        let d = Litho::default();
        let f = |v: f32, fallback: f32, lo: f32, hi: f32| {
            if v.is_finite() {
                v.clamp(lo, hi)
            } else {
                fallback
            }
        };
        let thinnest = f(self.thinnest_mm, d.thinnest_mm, 0.2, 10.0);
        let thickest = f(self.thickest_mm, d.thickest_mm, thinnest + 0.1, 20.0);
        let height = f(self.height_mm, 0.0, 0.0, 800.0);
        let bottom = f(self.bottom_mm, d.bottom_mm, 20.0, 600.0);
        let top = f(self.top_mm, d.top_mm, 10.0, 600.0);
        let globe = f(self.globe_mm, d.globe_mm, 30.0, 400.0);
        Litho {
            design: self.design,
            shape: self.shape,
            width_mm: f(self.width_mm, d.width_mm, 10.0, 600.0),
            height_mm: if height > 0.0 { height.max(10.0) } else { 0.0 },
            outline: self.outline,
            corner_mm: f(self.corner_mm, 0.0, 0.0, 300.0),
            star_points: self.star_points.clamp(3, 24),
            star_inner: f(self.star_inner, d.star_inner, 0.1, 0.95),
            curve_deg: f(self.curve_deg, d.curve_deg, 5.0, 330.0),
            diameter_mm: f(self.diameter_mm, d.diameter_mm, 20.0, 600.0),
            bottom_mm: bottom,
            top_mm: top,
            sides: self.sides.clamp(3, 12),
            side_mm: f(self.side_mm, d.side_mm, 10.0, 400.0),
            cube_mm: [
                f(self.cube_mm[0], d.cube_mm[0], 20.0, 400.0),
                f(self.cube_mm[1], d.cube_mm[1], 20.0, 400.0),
            ],
            panorama: self.panorama,
            lid: self.lid,
            globe_mm: globe,
            opening_mm: f(self.opening_mm, d.opening_mm, 10.0, globe * 0.95),
            top: self.top,
            vent_mm: f(self.vent_mm, d.vent_mm, 2.0, globe * 0.5),
            whole_sphere: self.whole_sphere,
            thinnest_mm: thinnest,
            thickest_mm: thickest,
            step_mm: f(self.step_mm, d.step_mm, 0.03, 2.0),
            negative: self.negative,
            relief_outside: self.relief_outside,
            tone: self.tone.sanitized(),
            fit: self.fit,
            repeat: self.repeat.clamp(1, 12),
            frame_mm: f(self.frame_mm, d.frame_mm, 0.0, 60.0),
            frame_thick_mm: f(
                self.frame_thick_mm,
                d.frame_thick_mm,
                thinnest.max(0.5),
                30.0,
            ),
            frame_style: self.frame_style,
            raise_mm: f(self.raise_mm, d.raise_mm, 0.1, 10.0),
            bevel: self.bevel,
            stand: self.stand,
            stand_mm: [
                f(self.stand_mm[0], d.stand_mm[0], 5.0, 200.0),
                f(self.stand_mm[1], d.stand_mm[1], 1.0, 50.0),
            ],
            hanger: self.hanger,
            hanger_mm: f(self.hanger_mm, d.hanger_mm, 1.0, 50.0),
            fitting: self.fitting,
            at_top: self.at_top,
            light: self.light,
            light_mm: [
                f(self.light_mm[0], d.light_mm[0], 5.0, 400.0),
                f(self.light_mm[1], d.light_mm[1], 1.0, 200.0),
            ],
            clearance_mm: f(self.clearance_mm, d.clearance_mm, 0.0, 10.0),
            base_mm: f(self.base_mm, 0.0, 0.0, 200.0),
            rim_mm: f(self.rim_mm, d.rim_mm, 0.0, 50.0),
            socket: self.socket,
            hole_mm: f(self.hole_mm, d.hole_mm, 2.0, 300.0),
            ring_mm: f(self.ring_mm, d.ring_mm, 1.0, 100.0),
            ring_thick_mm: f(self.ring_thick_mm, d.ring_thick_mm, 0.8, 30.0),
            spokes: self.spokes.min(12),
            spoke_mm: f(self.spoke_mm, d.spoke_mm, 1.0, 50.0),
            vents: self.vents,
            notch: self.notch,
            notch_mm: [
                f(self.notch_mm[0], d.notch_mm[0], 2.0, 100.0),
                f(self.notch_mm[1], d.notch_mm[1], 2.0, 200.0),
            ],
            // Only as many as there can be sides, and a plain side dropped
            // from the end, so the same lithophane always reads the same.
            turns: {
                let mut turns: Vec<u8> = self.turns.iter().take(12).map(|t| t % 4).collect();
                while turns.last() == Some(&0) {
                    turns.pop();
                }
                turns
            },
            crops: {
                let mut crops: Vec<[f32; 2]> = self
                    .crops
                    .iter()
                    .take(12)
                    .map(|c| c.map(|v| f(v, 0.0, -1.0, 1.0)))
                    .collect();
                while crops.last() == Some(&[0.0, 0.0]) {
                    crops.pop();
                }
                crops
            },
            lid_turn: self.lid_turn % 4,
            lid_crop: self.lid_crop.map(|v| f(v, 0.0, -1.0, 1.0)),
            lid_fit_mm: f(self.lid_fit_mm, d.lid_fit_mm, 0.0, 3.0),
            light_back: self.light_back,
            bulb_mm: [
                f(self.bulb_mm[0], d.bulb_mm[0], 5.0, 300.0),
                f(self.bulb_mm[1], d.bulb_mm[1], 5.0, 400.0),
            ],
            light_box: self.light_box,
            box_depth_mm: f(self.box_depth_mm, d.box_depth_mm, 5.0, 300.0),
            box_wall_mm: f(self.box_wall_mm, d.box_wall_mm, 1.0, 15.0),
            box_fit_mm: f(self.box_fit_mm, d.box_fit_mm, 0.0, 3.0),
            cord_mm: f(self.cord_mm, d.cord_mm, 0.0, 30.0),
            keyhole: self.keyhole,
            box_foot: self.box_foot,
            max_samples_m: f(self.max_samples_m, d.max_samples_m, 0.5, 12.0),
            relief_curve: self.relief_curve,
            double_sided: self.double_sided,
            bevel_angle_deg: f(self.bevel_angle_deg, d.bevel_angle_deg, 15.0, 80.0),
            zoom: f(self.zoom, d.zoom, 0.5, 3.0),
            box_back_mm: f(self.box_back_mm, 0.0, 0.0, 20.0),
            box_floor_mm: f(self.box_floor_mm, 0.0, 0.0, 20.0),
            box_ledge_mm: f(self.box_ledge_mm, d.box_ledge_mm, 0.5, 10.0),
            box_ledge_width_mm: f(self.box_ledge_width_mm, 0.0, 0.0, 20.0),
            cord_side: self.cord_side,
            keyhole_head_mm: f(self.keyhole_head_mm, d.keyhole_head_mm, 4.0, 20.0),
            keyhole_drop_mm: f(self.keyhole_drop_mm, d.keyhole_drop_mm, 6.0, 80.0),
            cube_floor_mm: f(self.cube_floor_mm, 0.0, 0.0, 20.0),
            cube_back_mm: f(self.cube_back_mm, 0.0, 0.0, 20.0),
            lid_groove_mm: f(self.lid_groove_mm, d.lid_groove_mm, 0.5, 8.0),
            vent_size_mm: [
                f(self.vent_size_mm[0], d.vent_size_mm[0], 1.0, 20.0),
                f(self.vent_size_mm[1], d.vent_size_mm[1], 1.0, 15.0),
            ],
        }
    }

    /// What the plate's outline takes besides its size.
    fn form(&self) -> Form {
        Form {
            corner: self.corner_mm,
            points: self.star_points,
            inner: self.star_inner,
        }
    }

    /// Quarter turns for side `j`'s picture, besides the picture's own.
    pub fn turn_of(&self, j: usize) -> u8 {
        self.turns.get(j).copied().unwrap_or(0) % 4
    }

    /// Which part of side `j`'s picture shows when it is cut to fit.
    pub fn crop_of(&self, j: usize) -> [f32; 2] {
        self.crops.get(j).copied().unwrap_or([0.0, 0.0])
    }

    /// Sets side `j`'s turn, growing the list as needed.
    pub fn set_turn(&mut self, j: usize, turn: u8) {
        if self.turns.len() <= j {
            self.turns.resize(j + 1, 0);
        }
        self.turns[j] = turn % 4;
    }

    /// Sets side `j`'s crop, growing the list as needed.
    pub fn set_crop(&mut self, j: usize, crop: [f32; 2]) {
        if self.crops.len() <= j {
            self.crops.resize(j + 1, [0.0, 0.0]);
        }
        self.crops[j] = crop;
    }

    /// A cube whose light comes in through its back wall.
    pub fn lit_from_back(&self) -> bool {
        self.shape == Shape::Cube && self.light_back
    }

    /// A flat plate with a light box behind it.
    pub fn boxed(&self) -> bool {
        self.shape == Shape::Flat && self.light_box
    }

    /// The light a light base holds: across and tall.
    pub fn light_size(&self) -> [f32; 2] {
        self.light.size_mm().unwrap_or(self.light_mm)
    }

    /// The hole a socket ring has for the fitting.
    pub fn socket_hole(&self) -> f32 {
        self.socket.hole_mm().unwrap_or(self.hole_mm)
    }

    /// How many sides take a picture of their own.
    pub fn panels(&self) -> usize {
        match self.shape {
            Shape::Prism if !self.panorama => self.sides.clamp(3, 12) as usize,
            Shape::Cube if !self.panorama => 4,
            _ => 1,
        }
    }

    /// A lamp that hangs from its socket, so prints upside down.
    pub fn hangs(&self) -> bool {
        self.shape.lamp() && self.fitting == Fitting::Socket && self.at_top && !self.lit_from_back()
    }

    /// The cube has a lid.
    pub fn has_lid(&self) -> bool {
        self.shape == Shape::Cube && self.lid && !self.hangs()
    }

    /// Ready-made designs to start from: the name on the command line, and
    /// what it is.
    pub const PRESETS: [(&'static str, &'static str); 10] = [
        ("photo", "Photo on a foot"),
        ("window", "Window picture with a hanging hole"),
        ("ornament", "Round ornament with a loop"),
        ("heart", "Heart with a loop"),
        ("curved", "Curved desk photo"),
        ("tealight", "Tea light lamp"),
        ("night-light", "Hexagon night light for a puck light"),
        ("box", "Light box: four pictures, a socket in the back"),
        ("pendant", "Lampshade hanging from an E27 socket"),
        ("moon", "Moon lamp over a tea light"),
    ];

    /// A ready-made design from [`Self::PRESETS`], by name.
    pub fn preset(name: &str) -> Option<Litho> {
        // Relief out, as a shape picked on its own has it; the light box
        // keeps its own.
        let d = Litho {
            relief_outside: true,
            ..Litho::default()
        };
        let name = name.trim().to_ascii_lowercase().replace([' ', '_'], "-");
        Some(match name.as_str() {
            "photo" => Litho {
                width_mm: 100.0,
                frame_mm: 5.0,
                frame_thick_mm: 4.0,
                frame_style: FrameStyle::Flat,
                stand: Stand::Foot,
                ..d.clone()
            },
            "window" => Litho {
                width_mm: 90.0,
                corner_mm: 6.0,
                hanger: Hanger::Hole,
                ..d.clone()
            },
            "ornament" => Litho {
                width_mm: 75.0,
                height_mm: 75.0,
                outline: Outline::Oval,
                frame_style: FrameStyle::Rounded,
                hanger: Hanger::Loop,
                ..d.clone()
            },
            "heart" => Litho {
                width_mm: 85.0,
                height_mm: 78.0,
                outline: Outline::Heart,
                frame_style: FrameStyle::Rounded,
                hanger: Hanger::Loop,
                ..d.clone()
            },
            "curved" => Litho {
                shape: Shape::Curved,
                width_mm: 130.0,
                curve_deg: 120.0,
                frame_mm: 4.0,
                ..d.clone()
            },
            "tealight" => Litho {
                shape: Shape::Cylinder,
                diameter_mm: 70.0,
                height_mm: 90.0,
                fitting: Fitting::Light,
                light: Light::Tealight,
                ..d
            },
            "night-light" => Litho {
                shape: Shape::Prism,
                sides: 6,
                side_mm: 50.0,
                height_mm: 110.0,
                fitting: Fitting::Light,
                light: Light::Puck,
                notch: true,
                ..d
            },
            "box" => Litho::for_shape(Shape::Cube, &d),
            "pendant" => Litho {
                shape: Shape::Lampshade,
                bottom_mm: 150.0,
                top_mm: 100.0,
                height_mm: 130.0,
                fitting: Fitting::Socket,
                socket: Socket::E27,
                at_top: true,
                ..d
            },
            "moon" => Litho {
                shape: Shape::Globe,
                globe_mm: 120.0,
                opening_mm: 70.0,
                top: Top::Vent,
                vent_mm: 6.0,
                whole_sphere: true,
                fitting: Fitting::Light,
                light: Light::Tealight,
                ..d
            },
            _ => return None,
        })
    }

    /// The design a shape starts from when it is picked: its own sizes and
    /// fittings, with `look`'s thickness, detail and picture settings.
    /// A cube is a light box: pictures on the front and sides, a lid with
    /// a picture of its own, a floor, and a lamp socket through its back.
    pub fn for_shape(shape: Shape, look: &Litho) -> Litho {
        let d = Litho::default();
        match shape {
            // Frames wide enough to hold the lid's groove at the top.
            Shape::Cube => Litho {
                shape,
                cube_mm: [100.0, 100.0],
                height_mm: 100.0,
                frame_mm: 10.0,
                lid: true,
                light_back: true,
                fitting: Fitting::Socket,
                socket: Socket::E26,
                relief_outside: true,
                ..d
            },
            // Every shape faces its relief toward whoever looks at it, with
            // a smooth side to the light, as Lithophane Maker's do: the
            // picture shows even unlit, and the frame or rims stand proud
            // of it with a bevel down into it.
            _ => Litho {
                shape,
                relief_outside: true,
                ..d
            },
        }
        .with_look_of(look)
    }

    /// Settings saved by an older Amber, brought up to this round of
    /// designs: the shape's own design, keeping how the picture was tuned,
    /// with the finer detail unless another was chosen.
    pub fn upgraded(self) -> Litho {
        if self.design >= DESIGN {
            return self;
        }
        let mut s = Litho::for_shape(self.shape, &self);
        if (s.step_mm - 0.2).abs() < 1e-6 {
            s.step_mm = Litho::default().step_mm;
        }
        s
    }

    /// The same design with `other`'s thickness, detail and picture
    /// settings: picking a preset keeps how the picture was tuned.
    pub fn with_look_of(self, other: &Litho) -> Litho {
        Litho {
            thinnest_mm: other.thinnest_mm,
            thickest_mm: other.thickest_mm,
            step_mm: other.step_mm,
            negative: other.negative,
            tone: other.tone,
            fit: other.fit,
            vents: other.vents,
            vent_size_mm: other.vent_size_mm,
            bevel: other.bevel,
            bevel_angle_deg: other.bevel_angle_deg,
            max_samples_m: other.max_samples_m,
            relief_curve: other.relief_curve,
            double_sided: other.double_sided,
            zoom: other.zoom,
            ..self
        }
    }
}

/// One thing to print.
pub struct Piece {
    pub name: String,
    pub mesh: Mesh,
}

/// What [`make`] gives back: the pieces, each standing on the bed the way it
/// prints, and anything worth knowing about them.
pub struct Made {
    pub pieces: Vec<Piece>,
    pub notes: Vec<String>,
}

/// How finely to sample.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Detail {
    /// The settings' own step, within the usual limits.
    Print,
    /// About this many samples along the longer side, and no fixtures.
    Preview(f32),
}

/// Makes the lithophane for `sides`, one picture for each side that takes
/// one (repeated if there are fewer), and `lid` for a cube's lid.
pub fn make<P: Borrow<Picture>>(
    sides: &[P],
    lid: Option<&Picture>,
    settings: &Litho,
) -> Result<Made> {
    if sides.is_empty() {
        bail!("choose a picture first");
    }
    let s = settings.sanitized();
    let toned: Vec<Picture> = sides
        .iter()
        .enumerate()
        .map(|(j, p)| p.borrow().toned(&s.tone.turned(s.turn_of(j))))
        .collect();
    let lid = lid.map(|p| p.toned(&s.tone.turned(s.lid_turn)));
    let built = shapes::build(&s, &toned, lid.as_ref(), Detail::Print)?;
    let mut mesh = built.body.mesh();
    for part in &built.parts {
        mesh.append(part);
    }
    let mut pieces = vec![Piece {
        name: s.shape.label().to_string(),
        mesh: settle(mesh),
    }];
    for (name, mesh) in built.pieces {
        pieces.push(Piece {
            name: name.to_string(),
            mesh: settle(mesh),
        });
    }
    if pieces.len() > 1 {
        layout_side_by_side(&mut pieces, PIECE_GAP_MM);
    }
    Ok(Made {
        pieces,
        notes: built.notes,
    })
}

/// A quick look at a lithophane, before making it.
pub struct Preview {
    /// Pixels across and up, and their RGBA row by row from the top: the
    /// lithophane lit from behind and unrolled flat, warm white where it is
    /// thin, dark where it is thick, and clear outside it.
    pub size: [usize; 2],
    pub rgba: Vec<u8>,
    /// How big it prints, its stand, base or loop included: across and
    /// front to back on the bed, and tall, in millimetres. A cube's lid
    /// prints beside it.
    pub extent: [f32; 3],
    /// The same for the lithophane alone, without its stand, base or loop:
    /// its height is the one the settings give.
    pub sheet: [f32; 3],
    /// Anything worth knowing before printing it.
    pub notes: Vec<String>,
}

/// A quick look at the lithophane, about `side` pixels along the longer
/// side of the picture, with its size and notes.
pub fn preview<P: Borrow<Picture>>(sides: &[P], settings: &Litho, side: u32) -> Result<Preview> {
    preview_with_lid(sides, None, settings, side)
}

/// [`preview`], with the lid's own picture beside the sides when the
/// design has a lid. A cube or prism shows each side that has a picture
/// on its own, laid out in rows, and its lid after them; `side` samples
/// span each.
pub fn preview_with_lid<P: Borrow<Picture>>(
    sides: &[P],
    lid: Option<&Picture>,
    settings: &Litho,
    side: u32,
) -> Result<Preview> {
    if sides.is_empty() {
        bail!("choose a picture first");
    }
    let s = settings.sanitized();
    // A few pixels a sample is plenty for a preview.
    let small = |p: &Picture, turn: u8| {
        let most = side * 3;
        let k = (most as f32 / p.width.max(p.height) as f32).min(1.0);
        let fit = |n: u32| ((n as f32 * k).round() as u32).max(2);
        p.shrunk(fit(p.width), fit(p.height))
            .unwrap_or_else(|| p.clone())
            .toned(&s.tone.turned(turn))
    };
    let toned: Vec<Picture> = sides
        .iter()
        .enumerate()
        .map(|(j, p)| small(p.borrow(), s.turn_of(j)))
        .collect();
    let built = shapes::build(&s, &toned, None, Detail::Preview(side as f32))?;
    let body = &built.body;
    let whole = backlit(body, &s);
    let mut tiles = if built.panels.is_empty() {
        vec![whole]
    } else {
        let us = &body.grid.us;
        built
            .panels
            .iter()
            .map(|&[u0, u1]| {
                let first = us.partition_point(|&u| u < u0 - 1e-4);
                let last = us.partition_point(|&u| u < u1 - 1e-4).min(us.len());
                whole.columns(first, last.max(first + 1))
            })
            .collect()
    };
    if let (true, Some(lid)) = (s.has_lid(), lid) {
        // The lid's picture as the plate it is, at the sides' scale.
        let plate = shapes::lid_plate(&s);
        let lid_pic = small(lid, s.lid_turn);
        let top = shapes::build(&plate, &[lid_pic], None, Detail::Preview(side as f32))?;
        let mut tile = backlit(&top.body, &plate);
        let step = |g: &sheet::Grid| (g.vs[1] - g.vs[0]).max(1e-3);
        if body.grid.vs.len() > 1 && top.body.grid.vs.len() > 1 {
            tile = tile.scaled(step(&top.body.grid) / step(&body.grid));
        }
        tiles.push(tile);
    }
    let (size, rgba) = Tile::arrange(&tiles);
    let (mut lo, mut hi) = body.extent().unwrap_or(([0.0; 3], [0.0; 3]));
    let sheet = [hi[0] - lo[0], hi[1] - lo[1], hi[2] - lo[2]];
    for (a, b) in &built.boxes {
        for axis in 0..3 {
            lo[axis] = lo[axis].min(a[axis]);
            hi[axis] = hi[axis].max(b[axis]);
        }
    }
    Ok(Preview {
        size,
        rgba,
        extent: [hi[0] - lo[0], hi[1] - lo[1], hi[2] - lo[2]],
        sheet,
        notes: built.notes,
    })
}

/// A sheet as it looks lit from behind, one pixel a sample, top row
/// highest: light where it is thin, a tenth of the light through the
/// thickest part, and clear outside it.
fn backlit(body: &shapes::Body, s: &Litho) -> Tile {
    let (nu, nv) = (body.grid.nu(), body.grid.nv());
    let span = (s.thickest_mm - s.thinnest_mm).max(0.1);
    let k = 10f32.ln() / span;
    let mut rgba = vec![0u8; nu * nv * 4];
    for row in 0..nv {
        let k_row = nv - 1 - row;
        for i in 0..nu {
            let [sdf, front, back] = body.samples[k_row * nu + i];
            if sdf >= 0.0 {
                continue;
            }
            let through = (-(back - front - s.thinnest_mm).max(0.0) * k).exp();
            let level = through.powf(1.0 / 2.2);
            let px = &mut rgba[(row * nu + i) * 4..][..4];
            px.copy_from_slice(&[
                (255.0 * level) as u8,
                (232.0 * level) as u8,
                (190.0 * level) as u8,
                255,
            ]);
        }
    }
    Tile {
        width: nu,
        height: nv,
        rgba,
    }
}

/// A picture in a preview: RGBA rows from the top.
struct Tile {
    width: usize,
    height: usize,
    rgba: Vec<u8>,
}

impl Tile {
    /// Columns `first..last`.
    fn columns(&self, first: usize, last: usize) -> Tile {
        let last = last.min(self.width);
        let width = last.saturating_sub(first).max(1);
        let mut rgba = Vec::with_capacity(width * self.height * 4);
        for row in 0..self.height {
            let start = (row * self.width + first.min(self.width - 1)) * 4;
            rgba.extend_from_slice(&self.rgba[start..start + width * 4]);
        }
        Tile {
            width,
            height: self.height,
            rgba,
        }
    }

    /// Resized by `k`, each pixel the average of those it covers.
    fn scaled(&self, k: f32) -> Tile {
        let width = ((self.width as f32 * k).round() as usize).max(1);
        let height = ((self.height as f32 * k).round() as usize).max(1);
        let mut rgba = vec![0u8; width * height * 4];
        for y in 0..height {
            let y0 = ((y as f32 / k) as usize).min(self.height - 1);
            let y1 = (((y + 1) as f32 / k).ceil() as usize).clamp(y0 + 1, self.height);
            for x in 0..width {
                let x0 = ((x as f32 / k) as usize).min(self.width - 1);
                let x1 = (((x + 1) as f32 / k).ceil() as usize).clamp(x0 + 1, self.width);
                let mut sum = [0u32; 4];
                for sy in y0..y1 {
                    for sx in x0..x1 {
                        let px = &self.rgba[(sy * self.width + sx) * 4..][..4];
                        for c in 0..4 {
                            sum[c] += u32::from(px[c]);
                        }
                    }
                }
                let n = ((y1 - y0) * (x1 - x0)) as u32;
                for c in 0..4 {
                    rgba[(y * width + x) * 4 + c] = (sum[c] / n.max(1)) as u8;
                }
            }
        }
        Tile {
            width,
            height,
            rgba,
        }
    }

    /// The tiles in rows, two or three across, with a gap between them.
    fn arrange(tiles: &[Tile]) -> ([usize; 2], Vec<u8>) {
        if let [only] = tiles {
            return ([only.width, only.height], only.rgba.clone());
        }
        let across = match tiles.len() {
            0..=3 => tiles.len().max(1),
            4 => 2,
            _ => 3,
        };
        let gap = 12;
        let cell_w = tiles.iter().map(|t| t.width).max().unwrap_or(1);
        let cell_h = tiles.iter().map(|t| t.height).max().unwrap_or(1);
        let rows = tiles.len().div_ceil(across);
        let width = across * cell_w + (across - 1) * gap;
        let height = rows * cell_h + (rows - 1) * gap;
        let mut rgba = vec![0u8; width * height * 4];
        for (n, t) in tiles.iter().enumerate() {
            // Each in the middle of its cell.
            let x0 = (n % across) * (cell_w + gap) + (cell_w - t.width) / 2;
            let y0 = (n / across) * (cell_h + gap) + (cell_h - t.height) / 2;
            for row in 0..t.height {
                let from = row * t.width * 4;
                let to = ((y0 + row) * width + x0) * 4;
                rgba[to..to + t.width * 4].copy_from_slice(&t.rgba[from..from + t.width * 4]);
            }
        }
        ([width, height], rgba)
    }
}

/// Gap between pieces laid out side by side on the bed.
const PIECE_GAP_MM: f32 = 8.0;

/// The mesh centred across the bed and standing on it.
fn settle(mut mesh: Mesh) -> Mesh {
    if let Some((lo, hi)) = mesh.bounds() {
        mesh.translate([-(lo[0] + hi[0]) * 0.5, -(lo[1] + hi[1]) * 0.5, -lo[2]]);
    }
    mesh
}

/// Arranges multiple pieces left to right along X with `gap` mm between them,
/// centred as a group on X = 0, each centred in Y and standing on Z = 0.
fn layout_side_by_side(pieces: &mut [Piece], gap: f32) {
    let bounds: Vec<Option<([f32; 3], [f32; 3])>> =
        pieces.iter().map(|p| p.mesh.bounds()).collect();
    let mut widths = Vec::with_capacity(pieces.len());
    let mut total = 0.0_f32;
    let mut non_empty = 0usize;
    for b in &bounds {
        let w = b.map_or(0.0, |(lo, hi)| (hi[0] - lo[0]).max(0.0));
        widths.push(w);
        if b.is_some() {
            if non_empty > 0 {
                total += gap;
            }
            total += w;
            non_empty += 1;
        }
    }
    let mut cursor = -total * 0.5;
    for ((piece, b), w) in pieces.iter_mut().zip(bounds).zip(widths) {
        let Some((lo, hi)) = b else {
            continue;
        };
        let dx = cursor - lo[0];
        let dy = -(lo[1] + hi[1]) * 0.5;
        let dz = -lo[2];
        piece.mesh.translate([dx, dy, dz]);
        cursor += w + gap;
    }
}

/// What [`export_folder`] wrote into a project folder.
pub struct ExportedFolder {
    pub dir: PathBuf,
    pub files: Vec<PathBuf>,
}

/// Cleans a user-facing folder or file stem so it is safe on every platform.
fn clean_stem(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches(['.', ' ']);
    if trimmed.is_empty() {
        "lithophane".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Exports a lithophane into a folder named after `name` inside `parent`:
/// - `"<name> box.stl"` for a cube's main piece (or `"<name>.stl"` for other shapes)
/// - `"<name> top.stl"` for the lid, and `"<name> <part>.stl"` for any other separate part
/// - `"<name>.json"` with Amber's sanitized settings
/// - `"Color Images Page N.png"` at 300 DPI (with PNG `pHYs` metadata) for light-box panels
/// - copies of each unique source image file in `source_images`
pub fn export_folder<P: Borrow<Picture>>(
    made: &Made,
    sides: &[P],
    lid: Option<&Picture>,
    settings: &Litho,
    name: &str,
    parent: &Path,
    source_images: &[PathBuf],
) -> Result<ExportedFolder> {
    if made.pieces.is_empty() {
        bail!("nothing to export");
    }
    let stem = clean_stem(name);
    let dir = parent.join(&stem);
    std::fs::create_dir_all(&dir).with_context(|| format!("could not create {}", dir.display()))?;
    let mut files = Vec::new();
    for (i, piece) in made.pieces.iter().enumerate() {
        let filename = if i == 0 {
            if settings.shape == Shape::Cube {
                format!("{stem} box.stl")
            } else {
                format!("{stem}.stl")
            }
        } else if piece.name.eq_ignore_ascii_case("lid") {
            format!("{stem} top.stl")
        } else {
            format!("{stem} {}.stl", piece.name.to_lowercase())
        };
        let path = dir.join(filename);
        crate::mesh::save_mesh(&piece.mesh, &path)
            .with_context(|| format!("could not write {}", path.display()))?;
        files.push(path);
    }
    let settings_path = dir.join(format!("{stem}.json"));
    let json = serde_json::to_string_pretty(&settings.sanitized())
        .context("could not serialize lithophane settings")?;
    std::fs::write(&settings_path, json)
        .with_context(|| format!("could not write {}", settings_path.display()))?;
    files.push(settings_path);
    let mut seen_src = HashSet::new();
    let mut used_names = HashSet::new();
    for src in source_images {
        if !src.is_file() {
            continue;
        }
        let key = std::fs::canonicalize(src).unwrap_or_else(|_| src.clone());
        if !seen_src.insert(key.clone()) {
            continue;
        }
        let Some(orig_name) = src.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            continue;
        };
        let mut target_name = orig_name;
        if !used_names.insert(target_name.to_ascii_lowercase()) {
            let base = src
                .file_stem()
                .map_or_else(|| "image".to_string(), |s| s.to_string_lossy().into_owned());
            let ext = src
                .extension()
                .map(|e| format!(".{}", e.to_string_lossy()))
                .unwrap_or_default();
            let mut n = 2u32;
            loop {
                let candidate = format!("{base}_{n}{ext}");
                if used_names.insert(candidate.to_ascii_lowercase()) {
                    target_name = candidate;
                    break;
                }
                n += 1;
            }
        }
        let dst = dir.join(&target_name);
        let dst_key = std::fs::canonicalize(&dst).ok();
        if dst_key.as_ref() != Some(&key) {
            std::fs::copy(src, &dst).with_context(|| {
                format!("could not copy {} to {}", src.display(), dst.display())
            })?;
        }
        files.push(dst);
    }
    if settings.shape == Shape::Cube && !sides.is_empty() {
        let pages = write_color_pages(sides, lid, &settings.sanitized(), &dir)?;
        files.extend(pages);
    }
    Ok(ExportedFolder { dir, files })
}

/// Resolution of printable colour backing pages, in dots per inch.
const COLOR_PAGE_DPI: f32 = 300.0;
/// US Letter sheet dimensions at 300 DPI (215.9 × 279.4 mm).
const COLOR_PAGE_W_PX: u32 = 2550;
const COLOR_PAGE_H_PX: u32 = 3300;
const COLOR_PAGE_MARGIN_MM: f32 = 10.0;
const COLOR_PAGE_GAP_MM: f32 = 6.0;

fn mm_to_px(mm: f32) -> u32 {
    ((mm * COLOR_PAGE_DPI / 25.4).round() as u32).max(1)
}

/// The part of a line a picture is shown on, from 0 to 1, and where on the
/// picture that part begins and ends.
struct Shown {
    from: f32,
    to: f32,
    first: f32,
    last: f32,
}

/// How the print lays a picture along one side of its window: `scale` is
/// the part of the picture filling shows, or of the window fitting covers,
/// `focus` moves it from -1 at the start to 1 at the end, and `zoom` works
/// about the middle. `None` when nothing of it shows.
fn laid(fit: Fit, scale: f32, focus: f32, zoom: f32) -> Option<Shown> {
    // Place on the picture = start + reach × place on the window.
    let (start, reach) = match fit {
        Fit::Stretch => (0.0, 1.0),
        Fit::Fill => (0.5 - 0.5 * scale + 0.5 * focus * (1.0 - scale), scale),
        Fit::Fit => (0.5 - 0.5 / scale, 1.0 / scale),
    };
    let within = |start: f32, reach: f32| (-start / reach, (1.0 - start) / reach);
    let zoomed = (0.5 + (start - 0.5) / zoom, reach / zoom);
    let (a, b) = (within(start, reach), within(zoomed.0, zoomed.1));
    let from = a.0.max(b.0).max(0.0);
    let to = a.1.min(b.1).min(1.0);
    (to > from).then(|| Shown {
        from,
        to,
        first: (zoomed.0 + zoomed.1 * from).clamp(0.0, 1.0),
        last: (zoomed.0 + zoomed.1 * to).clamp(0.0, 1.0),
    })
}

/// Renders one panel's colour image to sit behind the lithophane: turned,
/// cropped and zoomed as the print has it, and seen from the back, scaled
/// to its window's size at 300 DPI.
fn render_color_panel(
    pic: &Picture,
    turn: u8,
    crop: [f32; 2],
    s: &Litho,
    size_mm: [f32; 2],
) -> Result<image::RgbaImage> {
    use image::imageops::{self, FilterType::Lanczos3};
    let mut img = image::RgbaImage::from_raw(pic.width, pic.height, pic.color_rgba())
        .context("invalid picture dimensions")?;
    img = match (s.tone.turn % 4 + turn % 4) % 4 {
        1 => imageops::rotate90(&img),
        2 => imageops::rotate180(&img),
        3 => imageops::rotate270(&img),
        _ => img,
    };
    if s.tone.flip_v {
        img = imageops::flip_vertical(&img);
    }
    // Seen from the back, so the other way round from the print, unless
    // the user's tone already mirrored it.
    if !s.tone.mirror {
        img = imageops::flip_horizontal(&img);
    }
    let (iw, ih) = img.dimensions();
    let (picture, window) = (
        iw as f32 / ih.max(1) as f32,
        size_mm[0] / size_mm[1].max(1e-3),
    );
    let wider = picture > window;
    let scale = match s.fit {
        Fit::Stretch => [1.0, 1.0],
        Fit::Fill if wider => [window / picture, 1.0],
        Fit::Fill => [1.0, picture / window],
        Fit::Fit if wider => [1.0, window / picture],
        Fit::Fit => [picture / window, 1.0],
    };
    let (out_w, out_h) = (mm_to_px(size_mm[0]), mm_to_px(size_mm[1]));
    let mut out = image::RgbaImage::from_pixel(out_w, out_h, image::Rgba([255; 4]));
    // Across it is seen from the back; up counts from the top here.
    let (Some(x), Some(y)) = (
        laid(s.fit, scale[0], -crop[0], s.zoom),
        laid(s.fit, scale[1], -crop[1], s.zoom),
    ) else {
        return Ok(out);
    };
    let piece = |shown: &Shown, count: u32| {
        let first = ((shown.first * count as f32).round() as u32).min(count - 1);
        let last = ((shown.last * count as f32).round() as u32).clamp(first + 1, count);
        (first, last - first)
    };
    let place = |shown: &Shown, count: u32| {
        let first = ((shown.from * count as f32).round() as u32).min(count - 1);
        let last = ((shown.to * count as f32).round() as u32).clamp(first + 1, count);
        (first, last - first)
    };
    let ((sx, sw), (sy, sh)) = (piece(&x, iw), piece(&y, ih));
    let ((dx, dw), (dy, dh)) = (place(&x, out_w), place(&y, out_h));
    let cut = imageops::crop_imm(&img, sx, sy, sw, sh).to_image();
    let cut = imageops::resize(&cut, dw, dh, Lanczos3);
    imageops::overlay(&mut out, &cut, i64::from(dx), i64::from(dy));
    Ok(out)
}

/// The colour pictures behind a box's four walls when one picture runs all
/// the way round, its middle in the middle of the front.
fn color_panels_round(pic: &Picture, s: &Litho, rows: f32) -> Result<Vec<image::RgbaImage>> {
    let [w, d] = s.cube_mm;
    let round = 2.0 * (w + d);
    let repeat = s.repeat.max(1) as f32;
    let strip = render_color_panel(pic, s.turn_of(0), s.crop_of(0), s, [round / repeat, rows])?;
    let mut from = 0.0;
    let walls = [w, d, w, d].map(|long| {
        let start = from;
        from += long;
        let px = mm_to_px(long);
        image::RgbaImage::from_fn(px, strip.height(), |x, y| {
            // From the back, right to left.
            let u = start + long * (1.0 - (x as f32 + 0.5) / px as f32);
            let t = (((u - 0.5 * w) / round + 0.5).rem_euclid(1.0) * repeat).fract();
            let column = ((1.0 - t) * strip.width() as f32) as u32;
            *strip.get_pixel(column.min(strip.width() - 1), y)
        })
    });
    Ok(walls.into())
}

/// Writes a PNG with a `pHYs` chunk declaring `dpi` so print dialogs honour
/// the physical millimetre dimensions.
fn save_png_with_dpi(img: &image::RgbaImage, path: &Path, dpi: f32) -> Result<()> {
    let file = std::fs::File::create(path)
        .with_context(|| format!("could not create {}", path.display()))?;
    let w = std::io::BufWriter::new(file);
    let mut enc = png::Encoder::new(w, img.width(), img.height());
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let dpm = (f64::from(dpi) / 0.0254).round() as u32;
    enc.set_pixel_dims(Some(png::PixelDimensions {
        xppu: dpm,
        yppu: dpm,
        unit: png::Unit::Meter,
    }));
    let mut writer = enc
        .write_header()
        .with_context(|| format!("could not write PNG header for {}", path.display()))?;
    writer
        .write_image_data(img.as_raw())
        .with_context(|| format!("could not write PNG data for {}", path.display()))?;
    Ok(())
}

/// Tiles a light box's panel colour pictures onto 300 DPI paper sheets and
/// writes `"Color Images Page 1.png"`, `"Color Images Page 2.png"`, etc.
fn write_color_pages<P: Borrow<Picture>>(
    sides: &[P],
    lid: Option<&Picture>,
    s: &Litho,
    dir: &Path,
) -> Result<Vec<PathBuf>> {
    let [w, d] = s.cube_mm;
    let first = sides[0].borrow();
    let turned = (s.tone.turn % 4 + s.turn_of(0)) % 2 == 1;
    let aspect = if turned {
        1.0 / first.aspect()
    } else {
        first.aspect()
    };
    let across = if s.panorama {
        2.0 * (w + d) / s.repeat.max(1) as f32
    } else {
        (w - 2.0 * s.frame_mm.min(w * 0.3)).max(1.0)
    };
    let h = shapes::tube_height(s, across, 0.0, aspect);
    let frame = s.frame_mm.min(h * 0.3);
    let rows = (h - 2.0 * frame).max(1.0);
    let bar = frame.min(w.min(d) * 0.3);
    let mut tiles = Vec::new();
    if s.panorama {
        tiles = color_panels_round(first, s, rows)?;
    } else {
        for j in 0..s.panels() {
            // Lit through its back, a cube's back holds no picture.
            if j == 2 && s.lit_from_back() {
                continue;
            }
            let pic = sides[j % sides.len()].borrow();
            let wide = if j % 2 == 0 { w } else { d };
            let window = [(wide - 2.0 * bar).max(1.0), rows];
            tiles.push(render_color_panel(
                pic,
                s.turn_of(j),
                s.crop_of(j),
                s,
                window,
            )?);
        }
    }
    if s.has_lid() {
        let pic = lid.unwrap_or_else(|| sides[0].borrow());
        let face = s.frame_thick_mm.max(s.thickest_mm);
        let wing = (face + 1.0).min(w * 0.35);
        let d_lid = (d - wing).max(10.0);
        let max_groove = (w.min(d) * 0.5 - face - 1.0).max(0.5);
        let groove = s.lid_groove_mm.clamp(0.5, 8.0).min(max_groove);
        let lip_play = s.lid_fit_mm.clamp(0.25, 1.0);
        let cap_inset = (face + groove + lip_play).min(w * 0.45).min(d * 0.45);
        let front_cap = (d - cap_inset).clamp(wing.min(d_lid * 0.5), d_lid);
        let fw = s.frame_mm.min(w * 0.3).min(d_lid * 0.3);
        let u0 = fw.max(cap_inset + 0.5).min(w * 0.4);
        let u1 = (w - u0).max(u0 + 1.0);
        let v0 = fw.min(d_lid * 0.4);
        let v1 = (d_lid - fw).min(front_cap - 0.5).max(v0 + 1.0);
        let win = [(u1 - u0).max(1.0), (v1 - v0).max(1.0)];
        tiles.push(render_color_panel(pic, s.lid_turn, s.lid_crop, s, win)?);
    }

    let margin = mm_to_px(COLOR_PAGE_MARGIN_MM);
    let gap = mm_to_px(COLOR_PAGE_GAP_MM);
    let usable_w = COLOR_PAGE_W_PX - 2 * margin;
    let usable_h = COLOR_PAGE_H_PX - 2 * margin;

    let mut pages: Vec<image::RgbaImage> = Vec::new();
    let mut x = margin;
    let mut y = margin;
    let mut row_h = 0u32;

    for mut tile in tiles {
        let fits = |tw: u32, th: u32, cur_x: u32, cur_y: u32| {
            cur_x + tw <= margin + usable_w && cur_y + th <= margin + usable_h
        };
        if pages.is_empty() {
            pages.push(image::RgbaImage::from_pixel(
                COLOR_PAGE_W_PX,
                COLOR_PAGE_H_PX,
                image::Rgba([255; 4]),
            ));
        }
        // Try rotating 90° if that lets the tile fit on the current shelf.
        if !fits(tile.width(), tile.height(), x, y) && fits(tile.height(), tile.width(), x, y) {
            tile = image::imageops::rotate90(&tile);
        }
        if x + tile.width() > margin + usable_w && x > margin {
            x = margin;
            y = y.saturating_add(row_h + gap);
            row_h = 0;
        }
        if y + tile.height() > margin + usable_h && y > margin {
            pages.push(image::RgbaImage::from_pixel(
                COLOR_PAGE_W_PX,
                COLOR_PAGE_H_PX,
                image::Rgba([255; 4]),
            ));
            x = margin;
            y = margin;
            row_h = 0;
        }
        let page = pages.last_mut().expect("page created above");
        image::imageops::overlay(page, &tile, i64::from(x), i64::from(y));
        x = x.saturating_add(tile.width() + gap);
        row_h = row_h.max(tile.height());
    }

    let mut out_paths = Vec::with_capacity(pages.len());
    for (i, page) in pages.iter().enumerate() {
        let path = dir.join(format!("Color Images Page {}.png", i + 1));
        save_png_with_dpi(page, &path, COLOR_PAGE_DPI)?;
        out_paths.push(path);
    }
    Ok(out_paths)
}

#[cfg(test)]
mod tests;
