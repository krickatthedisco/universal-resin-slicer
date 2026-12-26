# How Amber compares

This page lists what desktop resin slicers commonly offer, free and paid
(Chitubox Basic and Pro, Lychee, VoxelDance Tango, PrusaSlicer, UVtools, and
the makers' own slicers such as Photon Workshop and HALOT BOX), and where
Amber stands on each. It is a checklist of capabilities, not a review of
those programs; their editions and features change often.

**Have** means Amber does it today. **Partly** says what is missing.
**Not yet** is a known gap.

## Models and plate

| Capability | Amber |
| --- | --- |
| Import STL, OBJ, 3MF | Have |
| Import PLY | Have |
| Open another slicer's project | Have (DragonFruit `.voxl`, with plates and supports) |
| Several models per plate, copies, fill the plate, arrange | Have |
| Arrange only the selected models | Have |
| A place beside the plate for models that wait | Have (set aside: kept with the project, not sliced) |
| Copy and paste models with their supports | Have (on the same plate or another) |
| Several plates in one project | Have (tabs, move models between them, export every plate in one go) |
| Move, rotate, scale, mirror, lay a face flat, drop to bed | Have |
| Auto-orient | Have |
| Mesh check and repair (holes, normals, loose parts, self-intersection) | Have |
| Simplify, smooth | Have |
| Boolean union, subtract, intersect | Have (exact) |
| Split into parts, negative volumes | Have |
| Cut on a plane, round a limb, a grid, into wedges or to fit the printer, with pegs, pins or magnets (straight, tapered, stepped or snap; eight shapes; fit and place set by hand) | Have |
| Drill holes for magnets, screws, nut traps | Have |
| Text and logo emboss or engrave | Have |
| Surface textures (knurl, patterns, your own pictures) | Have |
| Save the whole plate as a project | Have (`.amber`, an [open format](amber-format.md)) |
| Export the plate as a mesh with supports | Have (3MF, STL, OBJ, DragonFruit `.voxl`) |
| Carrying case for miniatures | Have (soft TPU block for a filament printer, pockets shaped to each mini) |
| Lithophane from a photo | Have (plates in eight outlines, curved, cylinder, lampshade, prism, cube with lid, globe; light bases, socket rings, stands and hangers) |

## Supports

| Capability | Amber |
| --- | --- |
| Automatic supports with presets (light to heavy) | Have |
| Tree / branching supports that share trunks | Have |
| Supports that land on the model when the plate is blocked | Have |
| Manual tips: click, drag, type a position, nudge, erase | Have |
| Draw a line of tips, fill an area | Have |
| Paint where supports must and must not go | Have |
| Island detection and one-click tips on islands | Have |
| Every island held by one pass of automatic supports, checked on the printer's pixels | Have (see [supports](supports.md)) |
| No tiny supports in pockets and creases of upper surfaces | Have |
| Braces between trunks | Have |
| Tall pillars braced into groups, with posts added where none stand near | Have (longest lone pillar, pillars per group) |
| Contact shape and size, neck, trunk, foot settings | Have |
| Raft | Have (skate, solid or grid, with a lip) |
| Supports only from the plate | Have |

## Hollowing and drains

| Capability | Amber |
| --- | --- |
| Hollow with wall thickness | Have (measured in 3D) |
| Infill inside the hollow | Have (pillars, lattice) |
| Drain holes with plug kept as a model | Have (plug sized to fit back) |
| Automatic drain holes at the lowest point | Have |
| Warning for sealed pockets (suction cups) | Have |

## Slicing and settings

| Capability | Amber |
| --- | --- |
| Anti-aliasing, image blur | Have (edges shaded both ways; grey floor, curve and cutoff; smooth blur) |
| XY offset, elephant-foot compensation, shrink compensation | Have (inset, dimmed edge or both; fades over the transition layers; holes apart; thin walls kept) |
| Bottom, transition and normal exposure | Have |
| Two-stage lift (TSMC) | Have |
| Lift by layer area (dynamic lift) | Have |
| Rest and light-off times | Have (a longer rest on the first layers, in files that keep each layer's wait) |
| UV light power (PWM) | Have (bottom and normal, in every format with a light power field) |
| Resin profiles from manufacturers | Have (402 resins, about 1,600 rows) |
| Custom printers and saved settings | Have |
| Variable layer height | Have (each layer's exposure follows its thickness) |
| Different exposure for parts of one layer | Have (each model its own time, cured in steps in files that hold them) |
| Exposure test generator | Have (cards of pins, fins, slits and holes, one per time in one print; numbered cards on Anycubic's RERF zones) |

## Print files

| Capability | Amber |
| --- | --- |
| Native file for every printer in the catalog | Have (23 kinds, 167 printers) |
| Encrypted CTB | Have |
| Previews in the file | Have (shaded 3D render) |
| Open print files from other slicers | Have (all 23 kinds) |
| Convert between formats and printers | Have |
| Re-time an existing file | Have |
| Edit single layers pixel by pixel | Have (brush, line, box and fill, on one layer or a run of them, with undo) |
| Islands in opened print files | Have (found as the file opens, with steps between them) |

## Printing

| Capability | Amber |
| --- | --- |
| Send to the printer over the local network | Have (SDCP 1 and 3, early Chitu, PrusaLink, NanoDLP) |
| Watch progress live, pause, resume, stop | Have (also Anycubic WiFi and HALOT) |
| Files on the printer: list, start, delete | Have, where the printer allows |
| Camera | Have: live in a window (the printer's own over SDCP 3, or any RTSP H.264 or HTTP Motion JPEG camera), and save a picture |
| Makers' cloud services | Not planned: Amber talks to printers directly |

## Other

| Capability | Amber |
| --- | --- |
| Command line for slicing and conversion | Have |
| Volume, weight, cost and time estimate | Have |
| Windows and Linux | Have |
| macOS | Have: one app for Apple silicon and Intel, macOS 11 or newer |

## What is next

No gaps are left in the tables above. Makers' cloud services stay out on
purpose: Amber talks to printers directly.
