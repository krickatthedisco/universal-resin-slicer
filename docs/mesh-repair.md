# Mesh repair: requirements

What Amber's mesh check and repair tools must do, why, and how each
requirement is tested. Written before the work, kept up to date after it.

## Where these come from

The tools people already use to fix models for printing, and what each
contributes:

| Tool | What it does that matters here |
| --- | --- |
| Materialise Magics, Fix Wizard | A diagnostics page that counts each kind of error, a page per error with advice, semi-automatic fixes per row, a combined automatic fix, and stitching with a gap tolerance it estimates itself. Separates *noise shells* (tiny loose bits) from real shells. |
| Autodesk Netfabb | Named repair actions: stitch triangles (join open edges that are close and nearly parallel), remove degenerate faces (collapse faces with a side shorter than a threshold), remove double triangles, close trivial holes, fix flipped triangles by flipping the minority, resolve or split off self-intersections. A "simple repair" script runs flip fix, trivial holes, then all holes. |
| Autodesk Meshmixer, Inspector and Make Solid | Highlights holes, non-manifold areas and small disconnected parts on the model. Auto Repair All deletes the faces round a non-manifold spot and fills the hole, eroding one more ring and retrying if that fails; small floating parts are discarded; hole fill can be minimal, flat or smooth. Make Solid rebuilds the whole model as a voxel solid when nothing else works, at the cost of re-meshing everything. Analysis → Thickness shows thin walls. |
| Blender 3D Print Toolbox | Checks: solid (non-manifold edges, edges whose faces disagree), intersections, degenerate faces and edges (zero area or length), distorted faces, thickness, overhangs. Make Manifold fixes normals, fills holes and removes empty faces. |
| MeshLab cleaning filters | Remove duplicate vertices and faces, zero-area faces, unreferenced vertices, isolated pieces by size or face count, T-vertices; repair non-manifold edges by removing faces and non-manifold vertices by splitting; close holes up to a size; re-orient faces coherently; invert faces. Its advice: clean duplicates before filling holes. |
| PrusaSlicer (admesh) | Repairs every model as it is loaded and reports counts: degenerate facets, edges fixed, facets removed, added and reversed, backwards edges. A warning icon marks models that needed it. |
| Lychee Slicer | An option to repair every model as it is imported or updated. Its own documentation says it fixes simple holes but not reversed normals. |
| Formlabs design guide | Resin walls under about 0.2 mm warp or fail to print; 0.4 mm is the safer rule for most desktop printers. |

Sources: [Magics fixing tutorials](https://www.materialise.com/en/academy/industrial/magics/video-tutorials/fix-geometry-errors-manual-tools),
[Netfabb repair menu reference](https://help.autodesk.com/cloudhelp/2024/ENU/NETF/files/GUID-DD2C8E19-0B9C-43B2-A888-0367193E0B75.htm),
[Meshmixer Make Solid](https://help.autodesk.com/cloudhelp/2019/ENU/MSHMXR/files/GUID-F8C64203-AFB7-449C-A395-2C029A80BB6C.htm),
[Blender 3D Print Toolbox](https://docs.blender.org/manual/en/4.1/addons/mesh/3d_print_toolbox.html),
[Lychee repair tool](https://doc.mango3d.io/doc/resin-documentation/resin-layout/repair-tool/),
[Prusa: repairing models](https://help.prusa3d.com/article/repairing-models_2205),
[Formlabs minimum wall thickness](https://formlabs.com/blog/minimum-wall-thickness-3d-printing/).
Only their documented behaviour was used; no code from them.

## The problems, and why a resin printer cares

A printable model is a set of closed surfaces, every edge shared by exactly
two faces, every face turned outward, with no stray bits. Amber's slicer
fills each layer by winding, so it forgives a lot, but every problem below
can still print wrong, slow the slicer down, or stop a tool (cut, drill,
combine, hollow, texture) that needs an exact inside.

| Problem | What it is | What goes wrong |
| --- | --- | --- |
| Loose corners | Faces meet at the same point but do not share the corner, as in an STL that was never joined up. | Every edge reads as a hole; nothing knows where the inside is. |
| Holes | A loop of edges with a face on one side only. | Layers through the hole have no inside; streaks or missing walls. |
| Doubled edges | An edge shared by three or more faces: a fin, or two parts touching along a line. | No single inside; booleans refuse it. |
| Pinched corners | Two pieces of surface meet at one corner only. | Same as doubled edges, at a point. |
| Flipped faces | A face wound the other way from its neighbours. | Wrong inside under the winding fill; stripes in layers. |
| Inside-out parts | A whole part wound inward. | Prints as nothing, or as a hole in what it overlaps. |
| Broken faces | Zero area, or two corners the same. | Divide-by-zero normals; noise in every tool. Deleting one that holds the surface closed opens a hole, so they are mended instead. |
| Repeated faces, internal walls | The same face twice, or the same face both ways round (a wall between two bodies). | Doubled edges; a wall that cancels the solid on each side of it. |
| Tiny floating parts | Loose bits far smaller than the model: scan noise, leftovers. | Print as specks that fall into the vat; need their own supports. |
| Parts hidden inside parts | A closed part wholly inside another, wound the same way. | Harmless to the winding fill, but doubles the work and confuses hollowing. A part inside wound the other way is a hollow and must be kept. |
| Overlapping parts | Parts that pass through each other or through themselves. | Faces cross; exact tools refuse it until the parts are joined. |
| Thin walls | Walls thinner than the printer can hold. | Break, warp, or vanish. |

## Requirements

### Check (find and count)

- C1. A check runs on demand from the Mesh tool and reports a count for
  every problem in the table above, in plain words, with the number of
  triangles, parts and the volume.
- C2. Holes are counted as holes (loops), not just open edges, with the size
  of the largest.
- C3. Loose corners are counted as corners within the join distance that are
  not joined, so a never-joined STL reads as "loose corners", not as
  thousands of holes.
- C4. Hollows (parts inside parts wound the other way) are reported as
  hollows, never as a problem, and marked on the model so they can be
  found.
- C5. Overlaps are found by testing faces against each other through the
  spatial index, so a million-face model checks in seconds, in the
  background, with progress and Stop.
- C6. Thin walls are found by measuring from each face straight into the
  part to the wall opposite, against a threshold the user sets (0.4 mm by
  default), and reported with the thinnest wall found. Four more rays,
  leaning 25° to each side, must mostly agree before a face counts, and
  surfaces closer than 0.005 mm are left to the overlap check: without
  these, folds in #3DBenchy read as walls 0.00 mm thick.
- C7. Opening a model runs the quick part of the check; a model with
  problems gets a status message that says what is wrong and where to fix
  it. Opening also does the fixes that never change the shape: corners in
  one place joined, broken faces mended, parts that touch pulled apart,
  faces turned to agree. So the check reports what is left after that.

### Show (where)

- S1. The check marks problems on the model in the viewport: open edges and
  doubled edges as coloured lines; flipped, overlapping, thin and tiny-part
  faces as coloured faces; each kind has its own colour, named in the
  panel.
- S1a. Lines are drawn a few pixels wide whatever the driver allows for GL
  lines, so a rim on a dense mesh is not lost among the faces.
- S1b. Each hole is also filled with a see-through film in its colour,
  the patch Close would add, so a hole is seen at once and so is how it
  will close.
- S1c. A tiny part gets a box round it no smaller than 3% of the model, so
  a speck too small to see on screen is still found.
- S2. Marks show through the model faintly, so problems on the far side are
  not missed.
- S3. Marks go away when the model changes, and the check reruns.

### Fix

- F1. Each problem has its own fix, run from its row in the report, and one
  Fix all runs them in the right order: join loose corners; remove broken
  and repeated faces and internal walls; split pinched corners and doubled
  edges; turn faces to agree and face out; close holes; remove tiny parts;
  remove parts hidden inside parts; then check again.
- F2. Join loose corners uses a distance the user can change (0.001 mm by
  default) and finds every pair within it, including pairs that straddle a
  grid cell. Only corners on open edges are joined (stitching): corners
  inside a closed surface are never merged however close, since a fine
  model such as #3DBenchy has hundreds of legitimate corners under
  0.001 mm apart, and merging them opened holes in testing.
- F2a. A face with no area that holds the surface closed is mended, not
  deleted: a cap (a corner lying on its own far edge) is removed by
  splitting the face across that edge at the corner; a needle (two corners
  in one place) by joining those corners, which folds it and its neighbour
  away. #3DBenchy has 11 such faces; deleting them, as Amber did before,
  opened 29 edges on import.
- F3. Splitting a pinched corner gives each fan of faces round it its own
  copy of the corner. Splitting a doubled edge pairs the faces round the
  edge by angle and direction, so two parts touching along an edge come
  apart cleanly and a fin is left with an open edge for the hole step.
- F4. Turning faces trusts the file where its faces already agree. Faces
  that agree with their neighbours make patches; the biggest patch of each
  part stays as the file has it, and every other patch, biggest first,
  turns if most of its border with the patches already decided says so.
  Stray faces then follow the surface round them, and a stray join between
  two surfaces, such as a sculpt's skin welded to the wall of a hollow
  where they touch, cannot turn a whole surface the wrong way. Then
  outermost parts turn outward, and hollows stay hollow.
- F5. Holes close with faces that follow the rim and do not cross each other
  or the model: small holes by the best triangulation of the rim, large
  ones by clipping the flattest corners first. A smooth fill option adds
  points inside the patch and relaxes them so it follows the curve of the
  surface round it, instead of a flat cap.
- F6. Tiny parts are those under a share of the largest part's size the
  user can change (default 1%), removed only when the model has a bigger
  part to keep.
- F7. Join overlapping parts unions closed parts exactly. When a part is
  still open it says so and points to Rebuild as one solid.
- F8. Rebuild as one solid samples the model's inside on a grid, by winding
  along three directions with a vote so a leftover hole cannot leak, and
  builds a new closed surface through it, then simplifies it within a
  fraction of the grid step. It fixes anything (overlaps, holes, tangles)
  at the cost of re-meshing; the detail is the user's choice and the panel
  says how fine that is in millimetres. The simplified result has its
  slivers mended and is kept only if it checks sound; otherwise the
  unsimplified surface is kept.
- F9. Turn inside out flips every face, for a model that is wrong as a
  whole.
- F10. Every fix is one undo step, says what it changed in the status line
  ("closed 3 holes and turned 120 faces outward"), and never runs on a
  model that is fine (a clean model reports "nothing needed fixing" and
  stays unchanged, face for face).
- F11. Fixes that can take a while run in the background with progress and
  Stop, like the other model edits.
- F13. Fill makes a model with sealed hollows solid, on request only: it
  tidies, turns and closes holes so the inside is known, removes the walls
  of every hollow, and then any part that sat inside a hollow, which is
  now hidden in solid. Fix all never fills, since a model can be hollow on
  purpose; Amber's own Hollow, with drain holes, can hollow it again.
- F14. Automatic supports mend a model with holes or faces turned
  against their neighbours first, the way Repair does it: corners joined,
  faces turned, holes closed, faces turned again. Holes split a sculpt
  into pieces that each turn on their own, some inside out, and the slicer
  then fills some layers wrongly: pieces vanish and leave islands that no
  support can hold. A painted model is left alone, since mending wipes the
  paint; a mesh is mended once; opening a file still leaves it as it is,
  so the check reports what the file holds.
- F12. Thin walls are only reported: making a wall thicker changes the
  design, so Amber says where they are and leaves the choice to the user.
  Faces passing through others are reported the same way, as notes: the
  slicer fills layers by winding, so they print as they are, and only the
  exact tools need them joined.

### Command line

- L1. `amber check model.stl` prints the report.
- L2. `amber repair model.stl -o fixed.stl` runs Fix all and writes the
  result (STL or OBJ); `--join` then joins overlapping parts; `--solid`
  rebuilds it as one solid instead, `--detail N` setting the grid;
  `--smooth` patches holes to follow the surface; `--fill` also fills
  sealed hollows (after `--solid` too); `--weld MM` and
  `--tiny PERCENT` set the distances. `amber check` exits with status 1
  when a model needs fixing; `--deep` adds overlaps and thin walls as
  notes.

## How each requirement is tested

| Test | Covers |
| --- | --- |
| A cube saved as loose triangles reads as loose corners, not holes, and Fix all makes it closed with the cube's volume. | C1, C3, F2 |
| Corners a hair apart across a grid cell edge join. | F2 |
| A cube with a face missing: one hole; fixed, it is closed with the cube's volume. | C2, F5 |
| A bent, non-convex hole closes without faces crossing each other. | F5 |
| A smooth fill on a cut sphere stays close to the sphere. | F5 |
| A cube with flipped faces, and an inside-out cube, both end up facing out. | F4 |
| A sphere with a third of its faces turned, and a cap, ends up facing out with every edge agreeing, and turning it again changes nothing. | F4 |
| A strip with half a twist, where one edge must disagree, keeps the winding it came with. | F4 |
| A hollow box keeps its hollow through Fix all. | C4, F4 |
| Fill turns a hollow box with a ball inside into one solid box with the box's volume, and fills two hollows side by side. | F13 |
| Two cubes touching at a corner: one pinched corner, split into two closed cubes. | F3 |
| Two cubes touching along an edge, and a fin on a cube: doubled edges, split. | F3 |
| A big cube plus a speck: one tiny part, removed; the cube stays. | F6 |
| A cube inside a cube wound the same way: one hidden part, removed. | F1 |
| Two overlapping cubes: overlaps found; joined, one closed part with the union's volume. | C5, F7 |
| A plate 0.2 mm thick is thin, a 5 mm cube is not. | C6 |
| Rebuild as one solid turns two overlapping open boxes into one closed part of about the right volume, and its result checks sound. | F8 |
| A clean model goes through Fix all unchanged. | F10 |
| A cube closed by a face with no area is mended and stays closed. | F2a |
| Automatic supports on a box with its top missing mend it closed first, once; a painted one is left as it is. | F14 |
| Every built-in primitive checks sound. | C1 |
| The command line checks and repairs a file. | L1, L2 |

## Out of scope for now

- Thickening thin walls (F12).
- Re-meshing to even triangle sizes, beyond the simplify and smooth tools
  the Mesh tool already has.
- Fixing faces by hand, one at a time.
