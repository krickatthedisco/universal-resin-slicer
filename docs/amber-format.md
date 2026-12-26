# The `.amber` project format

An `.amber` file is a whole Amber project: the plates, their models and
where they stand, supports, drain holes, paint, text and print settings.

**The format is open.** Any program may read and write it, for any purpose,
without asking and without giving credit. This page is in the public domain
([CC0](https://creativecommons.org/publicdomain/zero/1.0/)), and Amber's own
reader and writer, [`src/plate.rs`](../src/plate.rs), is MIT licensed, so you
may copy that too. If something here is unclear, or your program needs
something the format lacks, please open an issue.

- Suffix: `.amber`. Media type: `application/vnd.amber.project+zip`.
- Lengths are millimetres, angles degrees, times seconds, speeds mm/s.
- Numbers in binary parts are little-endian.

## The short version

The file is a zip. `plate.json` says what is on the plate, and each model's
mesh is an entry of its own. This is a complete project, with
`meshes/1.stl` beside it in the zip:

```json
{
  "version": 1,
  "objects": [
    { "id": 1, "name": "Knight", "mesh": "meshes/1.stl", "position": [40, 30, 0] }
  ]
}
```

**To read one:** open `plate.json`, and for each object load its mesh and
place it as described under [Where a model stands](#where-a-model-stands).
Leave out what your program has no use for.

**To write one:** only `version`, and each object's `id`, `name` and `mesh`,
have to be there. Amber fills in its defaults for the rest.

## What is in the zip

| Entry | What it is |
| --- | --- |
| `plate.json` | The project, as UTF-8 JSON |
| `meshes/<id>.amsh` | A model's mesh. Amber also reads `.stl`, `.obj` and `.ply` here |
| `paint/<id>.bin` | Paint on a model, if it has any |
| `plates/<n>/…` | The same folders for plate `n`, from 2 up |
| `textures/<id>.png` | Pictures used as textures, named by their id in 16 hex digits |
| `note.json` | In the copies Amber keeps while it runs: where the project was opened from |

Entries are stored or deflated, and none may unpack to more than 512 MB.
Entries not listed here are ignored.

## Versions

`version` is 1 for a project of one plate and 2 for one of several. It goes
up only when an older reader would otherwise lose or misplace something, so
refuse a version you do not know. Everything else grows by adding: new fields
may appear at any time, so ignore those you do not know, and do not count on
one that is not marked as required.

## `plate.json`

| Field | Kind | What it is |
| --- | --- | --- |
| `version` | whole number | **Required.** 1 or 2 |
| `objects` | list | **Required.** The first plate's models |
| `supports` | list | The first plate's support tips |
| `drains` | list | The first plate's drain holes |
| `machine_id` | text | The printer, as `amber printers` lists it. Not known: Amber keeps the one it has |
| `rotate_180`, `mirror_x`, `mirror_y` | true or false | How the printer's picture is turned |
| `settings` | object | See [Print settings](#print-settings) |
| `names` | list of text | What each plate is called, the first included |
| `more` | list | The plates after the first, each `{ "objects", "supports", "drains" }` |
| `shown` | whole number | The plate in view, 0 for the first |

Each plate numbers its own models, tips and holes, so the same `id` on two
plates is two things.

### Models

| Field | Kind | What it is |
| --- | --- | --- |
| `id` | whole number | **Required.** Above 0, and unlike any other in its plate |
| `name` | text | **Required** |
| `mesh` | text | **Required.** The zip entry that holds the mesh |
| `position`, `rotation_deg`, `scale` | 3 numbers | Where it stands: see below. Without them it is as its mesh has it |
| `assembly` | whole number | Models with the same number are parts of one model. 0 is a model of its own, whose number is its `id` |
| `kind` | text | `"Part"` adds resin. `"Negative"` is cut out of the parts of its assembly |
| `hollow` | true or false | Hollowed as it is sliced; the mesh stays solid |
| `wall_mm`, `bottom_cap_mm`, `top_cap_mm` | number | Thickness of a hollow model's wall, bottom and top. A cap of 0 is open |
| `infill` | text | Inside a hollow: `"None"`, `"Pillars"` or `"Lattice"` |
| `infill_spacing_mm`, `infill_thickness_mm` | number | How far apart its rods are, and how thick |
| `exposure_s` | number | Its own cure time on normal layers, if it has one |
| `support` | object | How its supports are made: see [Supports](#supports) |
| `paint` | text | The zip entry with its paint |
| `texture` | object | How painted texture looks: see [Textures](#textures) |
| `label` | object | For lettering, what it says, so it can be edited: see [Text](#text). The mesh holds the letters |

### Where a model stands

The plate's front left corner is the origin, X runs right, Y back and Z up,
and the plate is at Z = 0. To place a corner of the mesh:

1. multiply it by `scale`, axis by axis (below 0 mirrors it);
2. turn it by `rotation_deg[2]` about Z, then `[1]` about Y, then `[0]`
   about X, each counterclockwise seen from the axis's positive end and about
   the plate's own fixed axes;
3. add `position`.

A model wholly outside the plate is set aside: it stays in the project and
does not print.

## Meshes (`.amsh`)

| Bytes | What they are |
| --- | --- |
| 4 | `AMSH` |
| 4 | How many corners there are, `v` |
| 4 | How many indices there are, `i`: three to a triangle |
| 12 × `v` | Each corner's x, y and z, as 32-bit floats |
| 4 × `i` | The indices, as 32-bit whole numbers |

Triangles run counterclockwise seen from outside.

## Supports

A project keeps where supports touch and how they are to be made, and Amber
works the pillars out from that each time. To get the supports as solids,
have Amber write them. Any of these holds the models and the supports apart:

```text
amber slice project.amber -o plate.3mf
amber slice project.amber -o plate.voxl
```

### Tips

| Field | Kind | What it is |
| --- | --- | --- |
| `id` | whole number | Its number, unlike any other in the plate. |
| `object_id` | whole number | Model this tip belongs to. It moves, turns and scales with it. |
| `x` | number | Contact point. In the model's own coordinates when `local` is set, else in plate coordinates (plates saved before 1.0). |
| `y` | number | See `x`. |
| `z_top` | number | See `x`. |
| `z_base` | number | Legacy: where a straight column under the tip landed. |
| `normal` | 3 numbers | Outward surface normal at the contact, same space as the point. |
| `tip` | text | `"fine"`, `"normal"` or `"strong"`. |
| `manual` | true or false | Placed by hand. Auto supports leave these alone. |
| `local` | true or false | Always true in files written now. |
| `island` | true or false | Holds an island, where the print would otherwise start a piece in mid-air. Such a tip may not be moved or dropped, and its support may stand on the model however short it is. |
| `kind` | text | How a manual support routes from its tip to the plate or model. |
| `base` | 3 numbers or null | Pinned base position (same space as the tip) when dragged by hand. |
| `group` | whole number | Shared group id for tips placed together (Line, Area, Continuous); 0 means this tip is in a group of its own. |
| `fin` | whole number | Place along a fin drawn by hand, from 1; 0 is an ordinary tip. Points of one group whose places follow one another carry one thin wall. A program that has no fins can treat them as a row of tips. |

### A model's support settings

| Field | Kind | What it is |
| --- | --- | --- |
| `preset` | whole number | Which preset it started from: 0 light, 1 medium, 2 heavy, 3 hairpin. |
| `style` | object | See **Support style**. |
| `platform_only` | true or false | Pillars may stand on the plate only, never on the model. |
| `lift_mm` | number | How far the model is raised when supports are added. |
| `raft` | true or false | Whether its pillars stand on a raft. |
| `raft_kind` | text | `"Skate"` (joined pads), `"Solid"` or `"Grid"`. |
| `raft_mm` | number | Thickness of the raft. |
| `raft_margin` | number | How far it reaches past the pillars' feet. |
| `raft_angle` | number | Slope of its edge, in degrees from upright. |
| `braces_on` | true or false | Whether pillars are braced. |
| `brace_dist` | number | Farthest two braced pillars stand apart. |
| `brace_angle` | number | Slope of a brace, in degrees. |
| `edge_fin` | object | Thin fins along sharp downward edges. See **Edge fins**. |

### Support style

| Field | Kind | What it is |
| --- | --- | --- |
| `overhang_deg` | number | Faces steeper than this from vertical get support. A higher angle leaves steeper walls alone. |
| `spacing_mm` | number | Distance between tips on a flat ceiling. Steeper faces get up to 60 % more. |
| `contact_mm` | number | Width of a tip where it touches the model. |
| `contact_depth` | number | How far a tip goes into the model. |
| `ball` | true or false | A ball at the contact, rather than a cone's end. |
| `tip_upper_mm` | number | Width at the top of the tip. |
| `tip_lower_mm` | number | Width at the bottom of the tip. |
| `tip_len_mm` | number | Length of the tip. |
| `trunk_mm` | number | Width of a pillar. |
| `section` | text | Shape of a pillar: `"hexagon"`, `"round"` and so on. |
| `branch_deg` | number | Steepest lean of a branch, from vertical. |
| `cluster_mm` | number | How far a branch reaches sideways to join another. |
| `foot_mm` | number | Height of a pillar's foot. |
| `foot_diam_mm` | number | Bottom diameter of a foot on the bed. 0 keeps a little over twice the trunk. |
| `brace_mm` | number | Width of a brace. |
| `clearance_mm` | number | Gap kept between any branch or trunk and the model. |
| `max_tips_per_trunk` | whole number | Most tips one trunk carries. |
| `mode` | text | `"tree"` merges tips into shared trunks; `"pillars"` gives each its own. |
| `tip_tilt_deg` | number | Steepest lean of a tip from vertical. Tips follow the surface normal up to this. |
| `lone_pillar_mm` | number | The tallest a pillar may stand on its own. A thin pillar taller than this sways under the peel and snaps, so it is braced into a group. 0, as in styles saved before there was a choice, means ten times the trunk's width. |
| `pillar_group` | whole number | The fewest pillars in a group that a tall pillar is braced into: three make a triangular tower. Where too few stand near, more are added beside it. |

### Edge fins

| Field | Kind | What it is |
| --- | --- | --- |
| `enabled` | true or false | Generate continuous thin fins along sharp downward edges of this model. |
| `min_angle_deg` | number | Minimum dihedral angle (degrees) between adjacent faces treated as sharp. |
| `contact_mm` | number | Breakaway knife-edge thickness where the fin touches the model edge (mm). |
| `body_mm` | number | Rigid fin body thickness below the upper taper (mm). |
| `taper_mm` | number | Height over which the fin tapers from `body_mm` to `contact_mm` (mm). |
| `penetration_mm` | number | Overlap into the sharp model edge for reliable adhesion (mm). |
| `base_mm` | number | Flared base foot width where the fin meets the build plate (mm). |
| `perforated` | true or false | Add micro-perforated breakaway notches along the top contact neck so the fin peels off in one clean strip. |
| `tooth_spacing_mm` | number | Spacing between breakaway teeth when `perforated` is enabled (mm). |
| `vent_enabled` | true or false | Open 45° self-supporting suction-relief vent arches along the bottom of bed-touching fins so closed rings never form a suction cup. |
| `vent_height_mm` | number | Maximum height of bottom suction-relief vent arches (mm). |
| `vent_width_mm` | number | Target width of bottom suction-relief vent arches (mm). |

## Drain holes

| Field | Kind | What it is |
| --- | --- | --- |
| `id` | whole number | Its number, unlike any other in the plate. |
| `object_id` | whole number or null | The model the hole is in. Its mouth and axis are then in that model's own coordinates, so the hole moves, turns and lifts with it; without one they are plate coordinates (plates saved before 0.3). |
| `origin` | 3 numbers | Middle of the hole's mouth. |
| `axis` | 3 numbers | Which way it runs, into the model. |
| `radius_mm` | number | Radius at the mouth (D1 / 2). |
| `depth_mm` | number | How far the hole runs into the model (L2). |
| `inner_radius_mm` | number | Radius at the inner end (D2 / 2). Zero matches the mouth. |
| `extend_mm` | number | How far the mouth stands out past the surface (L1). |

## Paint (`.bin`)

| Bytes | What they are |
| --- | --- |
| 4 | `APNT` |
| 1 | 1 |
| 4 | How many triangles the mesh has. Paint for another number is ignored |
| 4 | How many triangles are painted |

Then, for each painted triangle, its number in 4 bytes and its pieces. A
piece is one byte. Below 128 it is painted with those bits: 1 where supports
must go, 2 where none may, 4 where the texture is. 128 is a triangle split at
the middles of its sides, and its four pieces follow: those at its first,
second and third corner, then the middle one. They may be split again, up to
12 deep.

## Textures

| Field | Kind | What it is |
| --- | --- | --- |
| `pattern` | text or object | A pattern's name, or `{"Custom": id}` for `textures/<id in 16 hex digits>.png`. |
| `depth_mm` | number | How far the texture stands out of the surface, or cuts into it. |
| `size_mm` | number | One repeat of the pattern. |
| `sunken` | true or false | Cut in rather than stand out. |
| `angle_deg` | number | Turns the pattern on the surface. Wrapped, it leans it into a helix. |
| `mapping` | text | How it is laid on the surface. |
| `invert` | true or false | Swaps high and low. |
| `octaves` | whole number | Layers of finer detail in the noise patterns. |
| `persistence` | number | How strong each finer layer is next to the one before. |
| `size_v_mm` | number | The height of one repeat when it differs from its width; zero keeps the repeat square. |
| `offset` | 2 numbers | Shifts the pattern across and up, in repeats. |
| `blend` | number | How softly the planes blend where the mapping changes from one to the next: 0 is a hard seam, 1 a wide blend. |
| `cap_deg` | number | Wrapped mappings: a surface within this many degrees of facing along the axis is an end, and takes the pattern flat. |
| `both_ways` | true or false | Mid grey is the surface itself: light parts stand out and dark parts sink in, so the part keeps about the same volume. |
| `once` | true or false | A picture shows once, at the middle of what is painted, instead of repeating; the rest of the paint stays plain. |
| `soften` | number | Rounds off the pattern's sharp edges, 0 to 1. |
| `plain_top_deg` | number | Faces pointing within this many degrees of straight up, in the model's own frame, stay plain. Zero textures them too. |
| `plain_bottom_deg` | number | The same for faces pointing down, such as a base that sits flat. |
| `aim_turn_deg` | number | Where the aimed mappings point, in the model's own frame: turned round Z from +X toward +Y... |
| `aim_tilt_deg` | number | ...and tilted up from level. Straight up, along +Z, by default. |

## Text

| Field | Kind | What it is |
| --- | --- | --- |
| `text` | text | The words. |
| `style` | object | Font and letters: `font`, `weight`, `height_mm`, `spacing_mm`, `line_gap`, `align`, `skew_deg`. |
| `art` | object | An SVG drawing raised or sunk instead of the text. |
| `depth_mm` | number | How far raised text stands out, or how deep sunken text goes. |
| `follow_surface` | true or false | Bend the letters over a curved surface instead of keeping them flat. |
| `angle_deg` | number | Turn about the surface normal. |
| `host` | whole number | The model this text sits on, or zero for a text model of its own. |
| `anchor` | 3 numbers | Where on the host, in the host's own coordinates. |
| `normal` | 3 numbers | Which way the letters face, in the host's own coordinates. |
| `up` | 3 numbers | Which way is up for the letters, in the host's own coordinates. |

## Print settings

| Field | Kind | What it is |
| --- | --- | --- |
| `resin` | text | The resin's name. |
| `layer_mm` | number | Layer height. |
| `exposure_s` | number | Cure time of a normal layer. |
| `bottom_exposure_s` | number | Cure time of a bottom layer. |
| `bottom_layers` | whole number | How many bottom layers. |
| `transition_layers` | whole number | Layers over which the time eases from bottom to normal. |
| `light_off_s` | number | Wait before the cure, with the plate still. |
| `rest_before_s` | number | Wait after the lift, before the cure. Added to the file's light-off. |
| `rest_after_lift_s` | number | Wait at the top of the lift, before the retract. Added to the light-off in files that have no rest times of their own. |
| `bottom_rest_before_s` | number | A longer wait before the cure on the first layers, while the resin the plate pressed out is still flowing away, easing back to `rest_before_s` by `bottom_rest_height_mm`. Curing before it settles sets a lip around the base. 0 keeps `rest_before_s` throughout. |
| `bottom_rest_height_mm` | number |  |
| `lift_mm` | number | How far the plate lifts between layers. |
| `lift_speed` | number | In mm/s, as all speeds here. |
| `retract_speed` | number | On the way down. |
| `bottom_lift_mm` | number | The same for the bottom layers. |
| `bottom_lift_speed` | number |  |
| `bottom_retract_speed` | number |  |
| `anti_alias` | whole number | 1, 2, 4, or 8. 1 is a hard edge. |
| `image_blur` | whole number | Extra box blur in pixels. Zero leaves the anti-aliased edge alone. |
| `aa_exclude_supports` | true or false | Keep supports sharp (no anti-aliasing, blur, or XY inset) for stronger tips and fins. |
| `aa_exclude_bottom` | true or false | Hard edges on the bottom layers: no anti-aliasing or blur, which the long burn-in exposure would only cure into a soft rim. |
| `aa_gray_floor` | whole number | The dimmest grey an edge pixel is lit with (0 to 240). Grey below the resin's cure threshold gels into loose film instead of edge. |
| `aa_gamma` | number | The curve from how much of a pixel the part covers to its grey above the floor: under 1 lifts faint edge pixels, over 1 lowers them. |
| `aa_heal_cutoff` | whole number | Grey at or below this is not lit at all (0 keeps every edge pixel). |
| `image_gray_pct` | whole number | How bright the model is lit on normal layers, in percent of full. Dims the model only; supports stay at full strength. |
| `blur_smooth` | true or false | A smooth (Gaussian) blur in place of the box blur. |
| `density_g_ml` | number | For the weight estimate. |
| `xy_offset_mm` | number | Positive grows the solid (and shrinks holes). Millimetres. |
| `elephant_foot_mm` | number | Extra inset on the bottom layers, against elephant's foot. |
| `elephant_foot_mode` | text | Inset the edge, dim it, or both. |
| `elephant_foot_inner_mm` | number | The same for the edges of holes; below zero, as much as the outside. |
| `elephant_foot_taper` | text | How the compensation fades out after the bottom layers. |
| `elephant_foot_layers` | whole number | Layers the compensation reaches up to; 0 is the bottom and transition layers. |
| `elephant_foot_dim_pct` | number | How bright a dimmed edge is lit, in percent; 0 follows the normal exposure over the layer's own. |
| `elephant_foot_min_wall_mm` | number | The narrowest a feature of the first layers is kept, however far the compensation pulls the edge in; 0 lets thin features go. |
| `elephant_foot_exclude_supports` | true or false | Leave supports, rafts and their feet out of the compensation, so what holds the print to the plate keeps its full size. |
| `light_pwm_pct` | whole number | UV light power on normal layers, in percent, for files that store it. |
| `bottom_light_pwm_pct` | whole number | UV light power on the bottom layers, in percent. |
| `shrink_xy_pct` | number | How much the resin shrinks in XY. The slice is scaled up to match. |
| `shrink_z_pct` | number | How much the resin shrinks in Z. |
| `price_per_liter` | number | Currency per litre. Zero hides the cost. |
| `fill_voids` | true or false | Close a one-pixel crack. Modeled holes stay open. |
| `peel_mm` | number | The first part of the lift, taken slowly at `peel_speed` to peel the layer off the film; the rest goes at `lift_speed`. Zero lifts at one speed. Chitu calls this two-stage motion (TSMC). |
| `peel_speed` | number | See `peel_mm`. |
| `approach_mm` | number | The last part of the way down, taken slowly at `approach_speed` so the plate settles onto the resin; the rest goes at `retract_speed`. Zero retracts at one speed. |
| `approach_speed` | number | See `approach_mm`. |
| `bottom_peel_mm` | number | The same for the bottom layers. |
| `bottom_peel_speed` | number |  |
| `bottom_approach_mm` | number |  |
| `bottom_approach_speed` | number |  |
| `dynamic_lift` | true or false | Lift each normal layer by its area: the largest layer of the print gets the full lift, a tiny one `small_lift_mm` at `small_lift_speed`. |
| `small_lift_mm` | number | See `dynamic_lift`. |
| `small_lift_speed` | number | See `dynamic_lift`. |
| `variable_layers` | true or false | Thin layers where the model's surface is shallow and thick ones up its upright walls, between `min_layer_mm` and `max_layer_mm`. The bottom and transition layers keep `layer_mm`. |
| `min_layer_mm` | number | See `variable_layers`. |
| `max_layer_mm` | number | See `variable_layers`. |
| `layer_detail` | number | How closely variable layers follow slopes: 0 favours speed, 1 detail. |
| `cure_depth_mm` | number | How deep the light reaches into the resin before it fades to a third: the slope of the resin's working curve. A layer `d` mm thicker than `layer_mm` gets its exposure times e^(d / cure_depth_mm). |
