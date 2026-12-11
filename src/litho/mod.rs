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
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::borrow::Borrow;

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
    /// Room round the ridge under a cube's lid, so it drops in.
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
}

impl Default for Litho {
    fn default() -> Self {
        Litho {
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
            step_mm: 0.2,
            negative: false,
            relief_outside: false,
            tone: Tone::default(),
            fit: Fit::Fill,
            repeat: 1,
            frame_mm: 3.0,
            frame_thick_mm: 3.0,
            frame_style: FrameStyle::Flat,
            raise_mm: 1.0,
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
            lid_fit_mm: 0.3,
            light_back: false,
            bulb_mm: [35.0, 60.0],
            light_box: false,
            box_depth_mm: 25.0,
            box_wall_mm: 2.0,
            box_fit_mm: 0.3,
            cord_mm: 6.0,
            keyhole: false,
            box_foot: true,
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
            step_mm: f(self.step_mm, d.step_mm, 0.05, 2.0),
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
            box_wall_mm: f(self.box_wall_mm, d.box_wall_mm, 1.0, 10.0),
            box_fit_mm: f(self.box_fit_mm, d.box_fit_mm, 0.0, 3.0),
            cord_mm: f(self.cord_mm, d.cord_mm, 0.0, 30.0),
            keyhole: self.keyhole,
            box_foot: self.box_foot,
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
        ("box", "Picture box with a lid, over a tea light"),
        ("pendant", "Lampshade hanging from an E27 socket"),
        ("moon", "Moon lamp over a tea light"),
    ];

    /// A ready-made design from [`Self::PRESETS`], by name.
    pub fn preset(name: &str) -> Option<Litho> {
        let d = Litho::default();
        let name = name.trim().to_ascii_lowercase().replace([' ', '_'], "-");
        Some(match name.as_str() {
            "photo" => Litho {
                width_mm: 100.0,
                frame_mm: 4.0,
                frame_thick_mm: 4.0,
                frame_style: FrameStyle::Rounded,
                stand: Stand::Foot,
                ..d
            },
            "window" => Litho {
                width_mm: 90.0,
                corner_mm: 6.0,
                hanger: Hanger::Hole,
                ..d
            },
            "ornament" => Litho {
                width_mm: 75.0,
                height_mm: 75.0,
                outline: Outline::Oval,
                frame_style: FrameStyle::Rounded,
                hanger: Hanger::Loop,
                ..d
            },
            "heart" => Litho {
                width_mm: 85.0,
                height_mm: 78.0,
                outline: Outline::Heart,
                frame_style: FrameStyle::Rounded,
                hanger: Hanger::Loop,
                ..d
            },
            "curved" => Litho {
                shape: Shape::Curved,
                width_mm: 130.0,
                curve_deg: 120.0,
                frame_mm: 4.0,
                ..d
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
            "box" => Litho {
                shape: Shape::Cube,
                cube_mm: [80.0, 80.0],
                height_mm: 80.0,
                lid: true,
                fitting: Fitting::Light,
                light: Light::Tealight,
                ..d
            },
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

    /// The same design with `other`'s thickness, detail and picture
    /// settings: picking a preset keeps how the picture was tuned.
    pub fn with_look_of(self, other: &Litho) -> Litho {
        Litho {
            thinnest_mm: other.thinnest_mm,
            thickest_mm: other.thickest_mm,
            step_mm: other.step_mm,
            negative: other.negative,
            relief_outside: other.relief_outside,
            tone: other.tone,
            fit: other.fit,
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
    let (nu, nv) = (body.grid.nu(), body.grid.nv());
    let span = (s.thickest_mm - s.thinnest_mm).max(0.1);
    // A tenth of the light gets through the thickest part.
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
    let (mut lo, mut hi) = body.extent().unwrap_or(([0.0; 3], [0.0; 3]));
    let sheet = [hi[0] - lo[0], hi[1] - lo[1], hi[2] - lo[2]];
    for (a, b) in &built.boxes {
        for axis in 0..3 {
            lo[axis] = lo[axis].min(a[axis]);
            hi[axis] = hi[axis].max(b[axis]);
        }
    }
    Ok(Preview {
        size: [nu, nv],
        rgba,
        extent: [hi[0] - lo[0], hi[1] - lo[1], hi[2] - lo[2]],
        sheet,
        notes: built.notes,
    })
}

/// The mesh centred across the bed and standing on it.
fn settle(mut mesh: Mesh) -> Mesh {
    if let Some((lo, hi)) = mesh.bounds() {
        mesh.translate([-(lo[0] + hi[0]) * 0.5, -(lo[1] + hi[1]) * 0.5, -lo[2]]);
    }
    mesh
}

#[cfg(test)]
mod tests;
