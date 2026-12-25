# Changelog

## Unreleased

### Carrying cases

- **Smooth pocket walls.** The sides of each pocket are flowing curves
  instead of small steps, which prints far cleaner in TPU. A new **Wall
  smoothing** setting says how flowing, and the minis keep their clearance
  at any setting.
- **Crisp blocks.** The outside of the block is exactly flat and square, with
  even chamfers round the pockets.

### View

- Sharp edges on detailed models are drawn sharp.

## 0.6.3

### Phones

- **A layout made for phones.** Tools show their names, the settings panel
  can be put away to give the model the whole screen, and every menu and
  page fits a wide, short screen and scrolls.
- **Supports by crosshair.** Turn the model under a crosshair in the
  middle of the screen, then add, move, resize or delete a tip with large
  buttons, so a finger never covers the spot. **Next** goes straight to
  each place that still needs a tip, and **Trunks** hides the trunks for a
  clear look at the model.
- **Swiping never changes a setting.** Up and down always scrolls; only a
  sideways drag changes a number or a slider.
- **More with fingers.** Twist two fingers to turn the plate, and draw a
  line or an area of tips in one stroke.
- **One button opens anything.** The button on an empty plate takes models,
  saved plates and print files.
- **Back closes what is open.** Android's Back closes the window or page in
  front, and small buttons are now finger-sized.

### Supports

- **Tips per trunk shows what it does.** The slider reacts evenly over its
  whole range and says how many trunks there are and what the fullest
  carries. It is greyed out for pillars, which carry one tip each.

### Fixes

- Selecting a model or a tip no longer asks for a new slice.
- The printer list on the Device page reads properly before a printer is
  added.

## 0.6.2

### Android

- **Amber runs on Android.** The same slicer as on a computer, for tablets,
  phones and Chromebooks with Android 11 or newer. Drag beside a model to
  turn the plate, use two fingers to move and zoom, and press and hold for
  the menu.

## 0.6.1

### Supports

- **Fins close on rounded-corner dice.** Continuous thin fins now wrap all
  the way around dice with truncated or chamfered corners, such as a
  truncated d12, instead of stopping at every corner.
- **Easier selecting and moving.** Shift+click reliably adds tips to the
  selection, and a support's base is easier to grab and drag.
- **Tips on textured models.** On a model with a surface texture, a tip
  now lands on the texture itself, right where you click.

### Lithophanes

- **Printable colour pages.** Exporting a light box to a folder also
  writes colour pages at 300 DPI: each side's picture at its window's
  exact size, mirrored to sit behind the lithophane.

## 0.6.0

### Supports

- **Easier supports by hand.** Each tip can now be a straight column, a
  branch into a nearby support, a short strut onto the model, or a brace,
  chosen from a new Kind row. Click a tip to select it, Shift+click to
  select several, drag a tip or its base to move it, and change the size
  or kind of the whole selection at once. Every edit is one step to undo.
- **Edits stay where you make them.** Adding, moving or deleting a support
  by hand no longer rearranges the automatic supports around it, and tips
  drawn as a line or an area share trunks with each other.
- **Tips land where you click.** A click places the tip exactly under the
  pointer, and tips hidden behind the model no longer catch clicks meant
  for the surface in front.
- **Stronger tall columns.** The extra posts that steady tall pillars now
  tie into their pillar at the top instead of ending alone, and tall
  pillars that stand on the model are braced to nearby supports too.

### Lithophanes

- **Cleaner light box.** The cube light box's frame corners meet cleanly,
  its lid slot follows the overhang angle so it prints without supports,
  and the lid has corner wedges that finish the top flush with the box.
- **Laid out to print.** The box and its lid sit side by side on the
  plate, with the lid standing on its widest edge.
- **Export to a folder.** A new Export folder button saves every part, the
  settings and copies of the pictures into one folder named after the
  first picture.

## 0.5.9

### Slicing

- **Smoother anti-aliasing.** Edges are now softened in every direction,
  not only side to side, for smoother curved surfaces. New controls set the
  dimmest grey an edge pixel uses, so faint edges still cure, and can dim
  the model as a whole.
- **Crisper first layers.** The burn-in layers print with hard edges, and
  blur no longer softens drain holes.
- **Better elephant's foot control.** Compensation now fades out over the
  transition layers instead of stopping abruptly, leaves supports and rafts
  at full size, keeps thin walls and lettering on the plate from
  disappearing, can treat holes separately, and can dim the edge instead
  of shrinking it.
- **First-layer rest and light power.** A longer wait before curing the
  first layers lets pressed-out resin settle, and UV light power can be set
  for bottom and normal layers. Both go into every print file that has room
  for them, and the settings panel says when the chosen file does not.
- **Truer XY offset.** Growing or shrinking a part keeps its anti-aliased
  edges smooth, and an offset smaller than a pixel now takes effect.

## 0.5.8

### Supports

- **Supports that stand on the model end in a proper tip.** Where a
  support comes down onto the model, it now ends in the same tip used
  everywhere else, angled to meet the surface, instead of a large ball.
- **Supports no longer cut into the model.** Pillars that stand on the
  model keep clear of it all the way down, on slopes and in creases too.
  A tight gap, such as one part hovering just above another, gets a thin
  strut between them instead.
- **Ball contacts are now the default.** Each tip ends in a small ball
  sitting just outside the surface, so a support snaps off above it and
  leaves a small nub that sands flush, rather than pulling a crater out of
  the part. Each ball sizes itself to the space it has, and a plain cone
  is still one checkbox away.
- **Smoother supports.** Contact balls and joints are drawn at a much
  higher resolution, so they print round. Pillars stay hexagonal for
  strength.

## 0.5.7

### Fixes

- **Pillars per group no longer jumps to 1 and sticks.** On a big model
  with supports, every change to a support setting worked out all the
  supports again, and every place the model wants a tip, on the window's
  own thread: over two seconds a step on the Apocalypse Whale. A slider
  dragged across that stalled at each step and was let go wherever the
  pointer had got to, often all the way to the left. Now a big model's
  supports are worked out away from the window, the last ones showing
  until the new ones arrive, and where the model wants tips is kept until
  the model or the settings that find them change. A change on the whale
  answers in a fifth of a second.
- Placing tips by hand on a big model no longer stalls the window either.
  Whether a new tip has a way down is said once its supports are worked
  out.
- **A sculpt with tangled faces opens facing the right way.** Amber turned
  faces to agree by walking from one face to the next, so where a sculpt's
  edges cannot all agree, the walk's path decided which way whole surfaces
  faced. The Apocalypse Whale opened with large parts facing inward and
  read 26.8 ml instead of the 240 ml its layers hold; Repair took it to
  8.5 ml, and checking what Repair saved found millions of faces still
  turned. Faces are now turned patch by patch: faces that already agree
  stay together, the biggest patch keeps the file's winding, and the rest
  follow most of their border. The whale opens, checks, repairs and is
  mended for supports at 240.65 ml with no faces left turned the wrong
  way, so its resin estimate and exports are right. The Jetpack Bandit
  Rifle, with 7,337 faces turned, opened at 0.81 ml and now opens at the
  2.45 ml its layers hold. Models that were sound are turned exactly as
  before.

### Textures

- **Textures from words are gone**: both Amber's own pattern maker and the
  image model it could fetch drew textures too messy to print, so they
  are taken out, with `amber texture`. Your own pictures, under Mine, and
  the library stay. Amber no longer uses the drawing model it fetched
  (the `ai` folder beside its settings, about 5 GB), which can be deleted.
- **Twenty surfaces scanned from life** join the library, by Poly Haven,
  who give them to everyone (CC0). A new **Stone** shelf: cobblestones,
  fan cobbles, crazy paving, stone setts, stone, slate and rubble walls,
  rock ledges, cliff and gravel. A new **Buildings** shelf: brick wall,
  herringbone, roof tiles and slates, thatch, rough planks, floorboards
  and corrugated iron. Burlap joins the fabrics and Pine bark the nature
  shelf. Each starts about as big as it would be on a 28 to 32 mm
  miniature. Help → Licenses and [assets/textures](assets/textures/README.md)
  say who scanned each.

### Faster on big models

- **Generate supports** on the whale takes about 10 seconds instead of 13
  the first time: slicing the model alone for islands now runs beside the
  search for the other tips. Pressed again with the same settings for
  where tips go, it takes half a second instead of two and a half, as
  where the model wants tips is kept.
- **Auto orient** takes 3.2 seconds instead of 3.8 on the whale and finds
  the same way up: a direction is scored in full only while its overhang
  and height alone could still beat the best so far.
- Tested on the ten models and the whale, auto-oriented, every preset as
  trees and as pillars, at the GK3 Ultra's pixels: all 88 runs leave no
  island. Nine of the models get exactly the same tips as in 0.5.6. The
  rifle and the whale now open facing the right way, so auto orient turns
  them differently, and the whale needs about a tenth fewer tips. On the
  whale with Hairpin trees, one tip in 1,754, high on its new pose, finds
  no way down and is drawn red; it leaves no island.
- One-pixel cracks in each layer are found eight pixels at a time, in the
  island check and in the slice.
- Heavy work away from the window runs on threads of its own, so the
  window's own drawing never waits behind it.

## 0.5.6

### The window keeps answering

- **Supports are worked out in the background.** Generate supports, Add
  missing tips, Auto-Prepare and picking another preset now work on a copy
  of the models while the window carries on, as cutting, combining and the
  other Design tools already did. On a sculpt of millions of triangles you
  can turn the view, switch tabs and change settings meanwhile, and the
  panel shows a spinner with **Stop**. What comes back is one step to
  undo, as before. If the plate changes while the supports are worked out,
  they are not applied, and the status line says so.

### Connectors for cut models

- **Three kinds:** pegs on one piece with sockets in the other; pins, with
  a socket in each piece and loose pins that print alongside, or metal rod
  of 1.5, 2 or 3 mm, for which the status line says how many pins to cut
  and how long; and magnets, in pockets sized as magnets are sold, from
  2 × 1 to 10 × 3 mm, or your own size.
- **Four designs** for pegs and pins: straight; tapered, with its tip's
  width; stepped; and snap, split into fingers with a lip that clicks into
  a groove, with the lip's height. **Seven shapes:** round, triangle,
  square, pentagon, hex, octagon and D.
- **Every fit in millimetres:** the room round the sides, the room at the
  end, a chamfer that eases them in, and the wall left round each socket.
  **Usual settings** puts them back.
- **Put them where you want:** spread evenly, as many as you ask for, or
  put by hand on a drawing of the cut in the panel: click to add, drag to
  move, right-click to take one away.
- Every connector is checked to stay inside the model: it is made shorter
  where it would come out through a thin piece and left out where it does
  not fit, and the status line says how many fit.
- Grid, Wedges and To fit the printer put connectors on every cut. A snap
  pin in a triangle no longer ends with two faces meeting in a single
  line. A model the exact cut cannot take is still cut, face by face,
  without connectors. See [docs/cutting.md](docs/cutting.md).

### Faster on big models

- **Auto orient** finds the same way up as before in less than half the
  time: 3.7 seconds instead of 8.8 on the 5.3 million triangles of the
  Apocalypse Whale. Only faces close to the support angle have their slope
  worked out exactly; the others count as nothing or in full, as they did.
- **Mending** a model before supports, and opening a model of many shells,
  tell which shell sits inside which on every core: 3.6 seconds instead
  of 8.6 on the whale.
- The cut's outline is worked out on every core, once per place of the
  plane.

### Supports

- A strut that holds an island no longer stands on a sheet of the model too
  thin for it. A short strut has room for only a low foot, so the low edge
  of its end reached below its landing and hung under a thin sheet, a
  crease or a sculpt's loose skin, as a speck in mid-air. It now goes
  through such a sheet to the floor under it.
- Tested again on the ten models and the whale, turned by auto orient, with
  every preset as trees and as pillars at the GK3 Ultra's pixels and
  0.05 mm layers: all 88 runs leave no island. So do Captain Ahathid's eight
  runs turned another way up, which found the strut above.

### For developers

- `islands --save FILE` writes the model as it stands on the plate, turned
  and repaired, to look at a case again without `--orient`.

## 0.5.5

### Automatic supports that leave no islands

- **Every island gets a tip.** Automatic supports find islands the way the
  slicer does: the model is swept upward a layer at a time, and every place
  where a layer starts a new piece in mid-air gets a tip, however small or
  close to the rest it is: a fin's edge, the low end of a scale, a claw,
  the strands of a lattice. Filters meant to keep tips off sculpted skin
  had thrown away real islands, whole rows of them along the underside of
  a fin.
- **Checked on the printer's own pixels.** With the tips placed, Amber
  slices the model on its own, at the printer's pixel size and layer
  height, and puts a tip under any island still there: thin points and
  flaws in a mesh that show on one layer and not the one below. The check
  is kept until the model moves or the printer or layers change, so trying
  another preset is quick. On a model of millions of triangles the first
  pass takes a while: about half a minute for the 5.3 million of the
  Apocalypse Whale, mending its holes included.
- A tip that holds an island is never thinned out, moved or dropped. Where
  the usual tip finds no room, between the strands of a lattice or under a
  fringe of points, a finer one goes in, and failing that a strut to the
  model below it.
- No piece of a support starts in mid-air any more. A trunk or strut that
  comes down on the model at a slant stands on it with an upright foot,
  and a contact sinks into the model only as deep as the model is thick,
  so a tip on a thin fin or tentacle no longer pokes out the far side.
- Tested on ten models, from a d20 to the Apocalypse Whale, each turned the
  way auto orient turns it, with every preset as trees and as pillars, and
  sliced at the UniFormation GK3 Ultra's 20 × 26 µm pixels and 0.05 mm
  layers: all 88 runs left no island. Before, one pass left 575 islands
  on the whale alone.

### No tiny supports on upper surfaces

- An overhang with the model less than 5 mm below it gets no tip of its
  own: the roof of a pocket in a lattice, a crease in sculpted skin. Resin
  bridges such a roof from its sides, and its tip stood on the model's own
  surface as a tiny strut that left a scar. Islands keep their tips.

### Tall pillars stand braced in groups

- A pillar taller than **Longest lone pillar** is braced into a group of at
  least **Pillars per group**, three by default, that brace each other all
  the way up as a triangular tower. Where no other pillar stands near
  enough, posts are added beside it, on the plate and clear of the model.
  By default a pillar may stand alone up to ten times its width: 5 mm for
  Hairpin, 8.5 for Light, 10.5 for Medium and 13.5 for Heavy. A group of
  one lets a pillar stand alone. Both settings are under Trunks and
  branches.

### Models with holes

- Automatic supports mend a model with holes first, as Repair and
  Auto-Prepare do. Holes split a sculpt into pieces that each turn on their
  own, some inside out, and the slicer then filled some layers wrongly:
  pieces vanished and left islands that no support could hold. A painted
  model is left as it is, since mending would wipe its paint, and each
  mesh is mended once. Mending is its own undo step.

### For developers

- `cargo run --release --example islands -- model.stl --orient` places
  supports once with every preset and mode, slices at the GK3 Ultra's
  pixels and reports the islands left. See [docs/supports.md](docs/supports.md).

## 0.4.0 to 0.5.4

These releases went out without notes of their own. Their commits name:

- Continuous thin-fin edge supports along the sharp lower edges of dice and
  other crisp parts, with breakaway teeth, crisp welded corners and vents
  against suction (0.4.0, 0.4.1, 0.4.10).
- The UniFormation GK3 Ultra, its RERF exposure test with start and step
  controls, and a resin catalogue from UniFormation's printer profiles
  (0.4.0, 0.4.1).
- Bounding boxes for several selected models, and clearing every support
  at once (0.4.0).
- Solid section caps where the view clips through supports, an
  orthographic camera, and speed on large models (0.4.10, 0.5.4).

They also carried everything below, first listed as unreleased.

### Textures drawn from words, on your own computer

- **Get Amber's drawing model** under Describe a texture → AI setup sets up
  FLUX.2 [klein] 4B by Black Forest Labs, which anybody may use (Apache
  2.0), in one click: about 5 GB from its makers' pages, checked byte for
  byte, carrying on after an interruption. Type `dragon scales`, `rounded
  cobblestones` or `sci-fi hull panels with hexagons` and it draws a
  seamless height map in about ten seconds on a recent graphics card.
  Nothing leaves the computer. `amber texture --get-model` and `--ai` on the
  command line.
- Models in three parts (FLUX.2 [klein] and Z-Image) work alongside Stable
  Diffusion ones; Amber finds their parts beside them.

### Carrying cases for miniatures

- **Design → Case** makes a block to print in soft TPU on a filament
  printer, with a pocket for each mini on the plate, like the tray inside
  an action figure's box. Each pocket follows its mini seen from above and
  opens straight up, so swords, wings and capes never catch. **Fit** goes
  from a tight shrink-wrap to a plain rounded pocket; clearance, smoothing,
  flare, walls, floor, corners and chamfers are all set in millimetres.
- Small bumps on the pocket walls click past the mini and hold it until it
  is pulled out. They give by a set distance, never press on the mini at
  rest, and stay off parts thinner than you say. The grip round a mini's
  base is loose, snug or tight, and finger scoops beside the pockets make
  it easy to lift minis out.
- The panel shows the case from above as the settings change, and **View in
  3D** puts it on a plate of its own that keeps up with them. Saves as 3MF
  or STL. The block can be an exact size or fit a box or drawer, and can
  take labels, magnet holes and weight-saving holes.
- `amber case minis... --lay -o case.3mf` does the same from the command
  line, with a numbered plan as a picture (`--plan`). See
  [docs/carrying-cases.md](docs/carrying-cases.md).
- Set the `AMBER_DATA` environment variable to keep Amber's settings,
  printers and textures in a folder of your choice, such as on a USB stick.

### Lithophanes

- Light boxes: a flat plate of any outline can sit in a box of the same
  outline that it presses into from the front, for an LED strip, puck or
  tea light. The box's depth, wall, press fit and cord hole (in its side,
  next to the back) are set in millimetres; it can have a keyhole to hang
  it and, for outlines without
  a flat bottom, a flat foot to stand on. The plate rests on a ledge that
  slopes in at 45° underneath, so the box prints on its back with no
  supports. `--light-box`, `--box-depth`, `--box-wall`, `--box-fit`,
  `--cord`, `--keyhole` and `--no-foot` on the command line.
- A cube can be lit through its back wall: it stands on a floor of its
  own, the back is plain, and the light comes in through an arched doorway
  on the floor, a lamp socket's hole or a back open inside its frame. The
  notes say when the bulb is too long or too wide for the cube.
  `--light-back` and `--bulb DxL`.
- Each side's picture, and the lid's, turns on its own a quarter at a time,
  and **Which part shows** slides a picture that fills its space to the
  part you want. The lid's press fit can be set. `--turns`, `--crop`,
  `--lid-turn`, `--lid-crop` and `--lid-fit`.
- Eleven more outlines for plates: triangle, pentagon, capsule, egg,
  teardrop, crescent moon, cloud, flower, butterfly, cross and Christmas
  tree. A star takes 3 to 24 points and a depth for its inner corners
  (`--points`, `--inner`).
- Vents at the bed, on by default: lamps, globes, cubes, lids and light
  boxes stood on the plate were each one big suction cup inside while they
  printed (Amber's own slice said so: a plain cube lamp from 0 to 80 mm).
  Small arched gaps where the wall meets the plate, with slots under the
  fittings and one vent between each pair of a socket ring's spokes, let
  resin in instead. Walls that lean out as they print thin gradually from
  the frame into the picture, so no lip closes a groove inside. A test
  slices every lamp, globe, cube and box and finds no suction cups.
  `--no-vents` leaves them out.

### Lithophanes, sharper and more like Lithophane Maker

- The cube is a light box from the start, as Lithophane Maker's four-sided
  box: pictures on the outside of the front and both sides, a picture lid
  that slides into a groove round the top, a closed floor, and a hole for
  an E26 lamp socket in the plain back, 100 mm each way with 10 mm frames.
  The groove's rail and lip slope in at 45° underneath so the box prints
  upright without supports; the back wall stops at the groove's floor so
  the lid slides in over it; the lid is a flat lithophane that prints
  standing up like any plate (`--lid-fit`, 0.4 mm). Picking a shape now
  starts from that shape's own design instead of keeping the last shape's
  sizes, so a cube no longer comes out with no floor and no lid. On the
  command line a
  light box takes pictures for its front, right and left and a fourth for
  the lid, and the lid takes the first picture unless it has its own.
  `--light-under` stands it open over its light instead; `--no-lid`.
- Every shape faces its relief toward you, with a smooth side to the
  light, as Lithophane Maker's do, so the picture shows on it in the view
  and even unlit. `--relief-inside` and `--relief-outside` choose.
- Finer by default: samples every 0.15 mm (was 0.2), as Lithophane
  Maker's flat plates, with room for half again as many on big lamps.
- Lithophane settings saved by an older Amber come up to date once when
  it opens: a cube saved without a floor or a lid opens as the light box,
  at the finer detail, keeping how its pictures were tuned.
- Frames are 5 mm wide to start, and their inner edge slopes down to the
  picture at 45° on the relief's side, like Lithophane Maker's overhang
  angle: no frame hangs over the picture as it prints. `--no-bevel`.
- The preview is sharper and larger: about the print's own detail
  (720 samples, was 360), each side of a cube or prism on its own instead
  of a thin unrolled strip, the lid's picture after them, and a click
  shows it large in a window of its own.
- Vents no longer push the frame into the picture round them, and a light
  box's vents sit low in its back.

### Textures, crisp at a resin printer's pixel

- Textured faces are split into even, nearly equilateral triangles (points
  along every edge and on a lattice inside each face, joined by a Delaunay
  triangulation from the spade crate), then split finer only where the
  pattern bends: until no flat triangle misses it by more than about a
  hundredth of a millimetre, down to 0.02 mm. Edges of tiles, grooves and
  knurl ridges come out sharp and straight; the old way halved long thin
  faces into slivers that drew streaks, saw teeth and broken rows. A 40 mm
  can textures in one to two seconds.
- Edges are split where the pattern bends across them as well as along
  them, so each face matches its neighbours, and long thin faces are tiled
  whole rather than cut into thinner wedges: under 1 % of the triangles
  are thin.
- Sheer steps in a pattern, such as the rims of scales or Voronoi
  terraces, come out as a clean bevel a few hundredths of a millimetre
  wide instead of spikes.
- Where a step or crease crosses two triangles at an angle, their shared
  edge is turned to run along it when that matches the pattern clearly
  better and keeps both triangles well shaped, as OrcaSlicer's texture
  bake does: tile edges come out as straight walls rather than ticks.
- A picture of your own is followed down to its own pixels, sits at the
  middle of what is painted, and by default shows once with the rest left
  plain (**Show it once**), instead of tiling with seams. A picture can be
  up to 150 mm wide.
- Each pattern starts at the repeat it reads best at (1.6 mm knurl, 3 mm
  honeycomb and scales, 5 mm bricks, 30 mm pictures) unless you set one.
- The plate view presses textures in away from the window and shows each
  as soon as it is done.
- The sphere, cylinder, cone, torus, capsule, hemisphere and tube in **Add
  primitive** have corners about a third of a millimetre apart, as the
  Design tab's solids do, instead of 24 round: no flat bands under a
  texture or on the print.
- The texture library's swatches are drawn at twice the pixels their tile
  covers on the screen, so they stay sharp on a scaled-up display.

### Cutting big models apart

- **Cut** can now cut a model into many pieces, as LuBan's Mesh Cut does:
  on a **grid** of planes square to X, Y and Z (staggered like bricks if
  you like, so no seam runs straight through), into **wedges** round an
  axis turned and moved where you want, or **to fit the printer**: as few
  even cuts as it takes for every piece to fit the build volume, turned
  whichever way fits, with room to spare round each. Pegs or pins go
  across every cut, each piece's number is sunk into one of its cut faces
  clear of the connectors, and the panel lists the order to put the pieces
  back together. Pieces that do not fit on the plate go onto new plates.

### Plate view and fields

- Scrolling zooms toward what is under the pointer, a model or else the
  plate, as the layer view already did.
- Ctrl-drag in Select or Combine draws a box: the models whose middle is
  in it are picked, and with Shift they are added to those picked already.
- Every number field and slider takes a decimal comma: 0,05 is 0.05.
- Print file names are spelt in plain ASCII for the printer's screen:
  Drachenkönig saves as Drachenkoenig and Чайка as Chayka, and spaces
  become underscores instead of vanishing.

## 0.3.1

Several plates in one project, a place beside the plate for models that
wait, copy and paste, and fixes for 3MF files and hairline islands.

### Plates

- A project can hold several plates, shown as tabs above the view. Each
  plate keeps its own models, supports, holes and undo history; support,
  raft and hole settings stay the project's. Double-click a tab to rename
  it. Deleting a plate that holds models asks for a second click.
- Right-click a model to move it to another plate or a new one. It keeps
  its spot when that is free there and finds free space otherwise, and
  undoing on either plate takes back both halves of the move.
- Export all plates slices every plate that has models and writes one
  print file per plate, named for it, into one folder, which starts
  beside the project. It runs away from the window and can be stopped.
- `amber slice project.amber --plate 2` slices the second plate and says
  which plate it sliced. The `.amber` file goes to version 2 to hold the
  extra plates; a project of one plate is still written as version 1, so
  Amber 0.3.0 opens it.

### Arranging

- Set aside parks the selected models in a strip right of the plate. A
  model wholly past the plate's edges waits there: it is saved with the
  project and keeps its supports, but it is drawn grey, does not slice or
  export, and raises no warnings. The checklist says how many wait, with
  a button that puts them back. A model only partly over an edge is still
  flagged.
- Arrange selected moves only the selected models into the free space
  left on the plate, as near the middle as they fit, without moving the
  rest. A model with no room is set aside. Each is one undo step.
- Ctrl+C, Ctrl+X and Ctrl+V (also in the Edit menu) copy, cut and paste
  models with their supports and holes, on the same plate or another. A
  pasted model stands where the original stood when that spot is free,
  and in free space otherwise.

### Fixes

- A plate exported as 3MF, with its supports as their own object, came
  back broken: each object was set down on the plate by itself, so the
  model fell through its supports. Objects of one file whose boxes touch
  are now set down together, keeping their heights, in the window and on
  the command line.
- On the Saturn 4 Ultra 16K, a supported #3DBenchy sliced with an island
  where coarser screens found none: rounding at 14 µm a pixel opened a
  one-pixel gap that resin cures across. Lit areas of a layer up to one
  dark pixel apart now count as one when islands are found, and an area
  that touches the layer below only at a corner rests on it. The same
  rule covers islands in opened print files.
- `amber slice` counts the islands left after slicing properly, gives the
  layer and place of the first three, and suggests `--supports` only when
  supports are off. `amber info` says "1 layer" for one bottom layer.

## 0.3.0

Amber now slices for 167 printers from 21 makers and writes the file each
one's firmware reads.

### Print files

- 23 kinds of print file, all written natively: Photon Workshop v1 and
  515 to 518, Anycubic zip (M7, M7 Max, M7 Pro, P1, P1 Max, Mono 4 Ultra),
  CTB v2 to v5, encrypted CTB, Elegoo GOO (and .prz), CBDDLP and Photon,
  Phrozen PHZ, Voxelab FDG, Longer LGS, NanoDLP, NovaMaker and Creation
  Workshop CWS, Creality CXDLP v2, v3 and v4, Chitubox zip, Klipper zip,
  Prusa SL1, Peopoly OSF, FlashForge SVGX, Anet N4 and N7, UniFormation
  JXS, Zortrax ZCODEX, Emake3D QDT and Uniz ZCODE. Printers that used to
  fall back to .sl1 now get their own file.
- Every file carries a shaded 3D picture of the plate as its preview.
- Export runs in the background and writes to a staging file that is
  renamed at the end, so a failed export never leaves half a file.
- Open print files that Amber or another slicer wrote, of every kind
  Amber writes: see the layers with their heights, times, lifts and waits,
  change times and lifts, and save again in any format or for another
  printer. Layers for another screen are redrawn at the same size and
  place. CWS opens in all three flavours, a Uniz ZCODE's signed script is
  read back, and FlashForge SVGX outlines are filled back into pixels.
- Two-stage lift (slow peel, fast travel, slow approach) and dynamic lift
  (small layers lift less and faster), written into the files that keep
  them and counted in the time estimate.

### Supports

- Automatic supports are rebuilt: tips come from the mesh itself (islands,
  ridges, overhang rims and sampled areas), necks lean clear of the model,
  nearby tips share branches and trunks, and a tip with no way down lands
  on the model or shows red. Supports follow the model when it moves,
  turns, scales or mirrors.
- Editing by hand: a ghost shows where a click puts a tip, drag tips, type
  their position, erase in a radius, draw a line of tips or fill an area,
  and press N to visit tips that need attention.
- Paint support enforcers and blockers onto the model.
- An overhang that rests against a wall below it needs no tips there: the
  roof of a slot, the top of a level hole up to 3 mm across, the part of a
  ledge next to its wall. Holes and slots keep clean insides, and fewer
  supports stand on the model. On a #3DBenchy at Medium, 139 tips instead
  of 216, and 18 standing on the boat instead of 63, with no islands.
- Tips are no longer placed on faces buried inside the model, where one
  body of a file passes through another (an arm through a torso, steps
  round a post). They had no way down and showed red.
- A new automatic tip that finds no way down moves to the nearest spot
  within two tip spacings that has one. On Amber's test shapes this
  clears every red tip that was left after automatic supports except
  three, which sit between close steps with nowhere to go.
- Overlapping supports slice as one solid, and skate rafts are always
  closed.
- Auto orient looks at every way up for the one that needs the fewest
  supports at the model's own overhang angle, and tilts large flat faces
  off the bed so no layer cures far past the one below. On Amber's test
  shapes at Medium it takes up to three quarters fewer tips (a #3DBenchy
  139 to 126, a tilted plate 85 to 29, stairs 154 to 60), and the layer
  area that reaches more than 1 mm past the layer below falls from
  hundreds of mm² to almost none. `amber slice --orient` does the same.

### Rafts

- Three kinds of raft: a skate (pads under the feet, nearby ones joined), a
  solid plate under each group of feet, and a grid: the plate's outline
  with crossed bars round 4 mm open squares and a pad under each foot. The
  grid's squares have straight walls and go right through, so it takes
  less resin and less force to peel, and resin drains; the outer edge keeps
  its lip. On a #3DBenchy the grid's first layer is a fifth smaller than
  the solid plate's.
- The command line can add rafts: `--raft skate|solid|grid|none`,
  `--raft-thickness`, `--raft-oversize` and `--raft-angle`.

### Hollowing

- Hollowing and infill are not recommended, and Amber says so wherever
  they can be turned on: the inside of a hollow part is very hard to cure,
  so print solid where you can and hollow at your own risk. The plate's
  checklist names hollow models, and the command line prints the same
  warning.
- Walls are measured in 3D, so sloped roofs and floors keep their full
  thickness.
- Pillars or a lattice can stay inside a hollow, as rods that leave it one
  space that drains.
- Drain at the lowest point finds each closed space a hollow leaves inside
  a model and drills a hole into it at its lowest point: up through the
  floor from the underside when the model stands on supports, stepping
  aside from their tips, or in level through the nearest side just above
  the floor when it rests on the plate. It is in the model's menu, the
  Hollow and Hole panels and the models list, and the plate's checklist
  offers it for a hollow with no hole. One undo step covers every hole.
  `amber slice --hollow` drains each model the same way, after its
  supports.
- Keep plug keeps the piece each hole cuts out as a model of its own,
  beside the model on the plate: as long as the wall it came out of,
  narrower all round by a Plug fit gap (0.1 mm unless set) so it slides
  back in, and standing on its inner end so its outer face prints clean.
  Set it back with a drop of resin once the inside is clean.
- Holes belong to their model. Moving, turning, mirroring or lifting a
  model onto supports takes its holes along, as do a cut, a split or a
  boolean. Deleting a model takes its holes with it, hiding it hides them,
  and holes in a plate saved by an earlier version join the model they
  are on when it opens. They used to stay where they were on the plate,
  so a model lifted for supports printed with its drain short of it and
  its hollow sealed.
- A hole punched into a hollow runs through the wall whatever depth is
  set, and a thicker wall or cap deepens the model's holes to match.
  Automatic supports keep their tips off a hole's mouth.

### Design tab

- A new tab for changing the models themselves: Shapes, Text (raised or
  sunken lettering that follows the surface), SVG logos and drawings,
  Texture, Cut (any angle, with pegs or pins), Combine (exact union,
  subtract, intersect), Drill (magnets, screws, nut traps) and Mesh.
- Textures: 39 built-in patterns and your own pictures, pressed into the
  surface as real geometry, with triplanar, box, cylindrical, spherical,
  planar from any direction and follow-the-surface mappings. Describe a
  texture in words and Amber draws it, or use a local image model you
  install.
- Mesh check and repair: holes, flipped faces, loose and tiny parts,
  inside walls, doubled edges, faces passing through others and thin
  walls, each marked on the model, with Fix all as one undo step.
  Simplify, smooth, wrap in a hull.

### Mesh repair

- Fill makes a model with hollows sealed inside it solid: on the Hollows
  row in Mesh, and `amber repair --fill`. The hollow's walls go, and
  anything sealed inside it. Hollows are marked on the model.

### Lithophanes

- A Lithophane tool in the Design tab, and `amber lithophane` on the
  command line. Seven shapes: flat plates in eight outlines (rectangle with
  rounded corners if you like, oval or circle, heart, hexagon, octagon,
  star, arch, diamond), curved plates, cylinders, lampshades, prisms of 3
  to 12 sides, cubes with a lid if you like, and globes. Every size is set
  in millimetres, and the height can follow the picture.
- Light fittings for lamps: a base for a tea light, a puck light or a light
  of your own size; a socket ring with spokes, or a solid plate, for E12,
  E14, E26, E27, B22 and harp fittings or a hole of your own; lamps that
  hang from their socket; and a notch for a cord. Plates take a foot, a
  hanging hole or a loop. Globes take a vent, a closed top or a loop.
- Four frame styles (flat, raised, rounded, beveled), negative pictures,
  relief inside or out, brightness, contrast, gamma, a stretch to black and
  white, mirror, quarter turns, fill, fit or stretch, and repeats round a
  lamp. A prism or cube takes a picture a side or one panorama all the way
  round, and a cube's lid can carry a picture of its own.
- Everything comes out standing the way resin prints it best, without
  supports: plates on their edge, so the shading is drawn at the screen's
  pixel size; lamps on their fitting end; globes on their opening, on a
  flat ring. Pieces are closed solids, and the slicer joins their fittings
  to them.
- The panel shows the lithophane lit from behind as you change it, with
  its size as it prints and notes for walls that lean too far, lights wider
  than the lamp, socket holes too wide for their ring and sealed hollows.
  On the plate it updates in place as the settings change, with undo. Ten
  ready-made designs to start from, from a photo on a foot to a moon lamp.
  Pictures can be dropped on the window, and photos stand the way the
  camera says.

### Variable layer height

- Amber plans each layer's thickness from the model's surfaces: thin
  layers where a shallow slope or dome would show steps, thick layers on
  upright walls, and a layer top on every flat ledge so it prints at its
  true height. Set the thinnest and thickest layer and a detail level. At
  the middle setting no surface steps more than with even layers while
  walls print faster; a #3DBenchy at 0.05 mm takes 833 layers instead of
  960. Supports and rafts do not thin the layers, and bottom and
  transition layers keep the base height.
- Each layer's exposure follows its thickness along the resin's working
  curve, E = E0 · exp((h − h0) / Dp). The cure depth Dp comes from the
  resin's published times at several layer heights where there are any,
  else 0.15 mm, and can be set by hand.
- The layer bar in Preview shows each layer's thickness, and the caption
  gives it. The slicing progress counts the planned layers.
- Written into every file that keeps per-layer heights: CTB v2 to v5 and
  encrypted CTB, CBDDLP, GOO, Photon Workshop, Anycubic zip, CXDLP v4,
  Chitubox and Klipper zip, PHZ, FDG, CWS, JXS, ZCODEX and ZCODE. Printers
  whose files hold one layer height say so before slicing, and an export
  to such a file is refused instead of written wrong.
- Print files with layers of several heights open with them, keep each
  layer's time, and take their cure depth from those times.
- Command line: `--variable-layers`, `--min-layer`, `--max-layer`,
  `--layer-detail` and `--cure-depth`. `amber info` gives the thickness
  range and each layer's thickness.

### Exposure test and exposure per model

- Any model can cure for its own exposure (Own exposure under its name in
  the model list). Amber cures each layer in steps: every model for the
  shortest time, then the models that need longer for the rest, so each
  pixel gets its model's time. Text on a model and the other parts of an
  assembly take the model's time, and undo covers it.
- An exposure test (File → Calibration models → Exposure test…, or the
  button beside Exposure) puts cards of pins, fins, slits and holes on the
  plate, one for each time from a range you set, up to 16, each labelled
  with its time and cured for it, all in one print. Too little light and
  the thin pins and fins go missing; too much and the narrow slits and
  small holes close. Each card's base is thicker than the bottom and
  transition layers, so its features print at its own time.
- On Anycubic printers the test lays eight numbered cards on the RERF zones
  and names the file R_E_R_F, so the printer steps the time zone by zone.
  Printers whose files cannot cure a layer in steps print one card at the
  plate's time.
- Steps go in CTB v3 and up, encrypted CTB, GOO, CXDLP v4, Chitubox and
  Klipper zip, CWS, JXS, ZCODEX and ZCODE files. A layer cured in steps
  lifts once: each step adds only its light and the wait before it.
  Other files refuse such a plate and name the file the printer reads that
  can hold it. Models with their own times print on one layer height, so
  variable layers are left off for them.
- Preview says which step of a layer is shown and the light it adds;
  `amber info` counts heights and steps.
- Command line: `amber exposure-test` with `--from`, `--to`, `--cards`,
  `--rerf` or `--one` and the slice options. `amber slice` gives a saved
  plate's models their own times.

### Pixel editing

- Edit pixels, above the layer in Preview, draws on the layers themselves:
  a brush, straight strokes, boxes and fills that light or darken printer
  pixels in any of 16 grays, on the layer shown or on a run of layers
  below and above it as well. The brush can be round or square, and stays
  round on screens whose pixels are taller than wide. A fill takes the
  whole lit area joined to a pixel, or the whole dark one, so Fill with
  Dark takes an island away and Fill with Light closes a hole. Undo and
  redo have their own history; Ctrl+Z, Ctrl+Y, and [ and ] for the brush
  size work as elsewhere. Large edits run alongside the window, the
  volume, weight and dynamic lifts follow the change, and Export saves
  the layers as drawn.
- Opened print files show their islands, found while the file opens,
  tinted red as on a fresh slice. Buttons above the layer step to the next
  layer with islands, up or down.

### Printers and resins

- New printers and makers, including ApexMaker, UniFormation GK3, Creality
  HALOT-MAGE S, Elegoo Jupiter SE, Phrozen Sonic Mega 8K S and V2,
  Concepts3D Athena II and Nova3D Whale4 Ultra 16K.
- 390 resins with about 1,480 published starting points, including the
  PrusaSlicer SLA material presets for the SL1 and SL1S.
- Add your own printer by its screen, height, image flips and file type,
  and save print settings by name for one printer or all.

### Network

- Find printers on the network, watch prints live, send and start a slice,
  pause, resume and stop, and manage the files on the printer: SDCP 1 and
  3 (Elegoo and other Chitu WiFi boards), early Chitu UDP boards, Anycubic
  WiFi, Creality HALOT, PrusaLink and NanoDLP.

### Printer cameras

- A printer's camera plays live in a window of its own inside Amber,
  with its size and frame rate, a button to save the picture shown as a
  PNG and one to copy the stream's address. Elegoo's SDCP 3 printers with
  a camera (Saturn 4 Ultra, Mars 5 Ultra) are asked to turn theirs on. Any
  printer can be given a camera of its own: an RTSP camera sending H.264,
  or an HTTP camera sending Motion JPEG or one picture at a time
  (mjpg-streamer, ustreamer, ESP32 cameras, go2rtc and the like).
- The video is decoded inside Amber with nothing else to install: H.264
  in the Baseline, Main and High profiles, B-frames included, over UDP or
  TCP, with a user name and password where the camera asks for them.
- Printers keep only a viewer or two, and hold a viewer's place until it
  says goodbye. Amber always ends the stream properly, also when the
  window or Amber closes, and tells the printer its camera is no longer
  watched. A camera that does not answer is tried three times, slowly,
  then left alone. A printer's own camera starts from the print's third
  layer, because printers asked to stream during the first layers can stop
  streaming until they are restarted; **Start now** skips the wait.
- `amber remote camera PRINTER --picture shot.png` saves one picture, and
  `amber remote add … --camera URL` gives a printer a camera.

### macOS

- Amber runs on Macs. `Amber-macos.dmg` holds one app for Apple silicon
  and Intel, for macOS 11 or newer. Shortcuts use ⌘, and the help page and
  tooltips name it. Settings and saved printers live in
  `~/Library/Application Support/Amber`, the Text tool offers the Mac's
  installed fonts, and a describe-a-texture program installed with
  Homebrew is found even when Amber is opened from the Finder.
- The app is signed ad hoc, not with an Apple Developer ID, so macOS asks
  once before it opens: the README's Get it section says what to click.
- Amber has an icon, on the window, in the Dock and taskbar, and on the
  Windows exe.
- Every pull request builds Amber for macOS, Linux and Windows and runs the
  tests on macOS and Linux. Publishing a release attaches the three
  downloads. The Linux build is made on Ubuntu 22.04, so it runs on systems
  that old and newer.
- If the 3D view cannot start, Amber also says why on the terminal, where
  it can be copied into a bug report.

### Licenses

- Help → Licenses and `amber --licenses` show the license of every library
  and font built into Amber, about 300 of them, as their licenses ask. The
  Linux and macOS downloads carry the same text as `licenses.txt`. Where a
  library offers a choice, Amber takes it under the MIT License.

### More

- Amber keeps a copy of the plate a moment after each change. If the window
  closes before the plate is saved, or Amber stops unexpectedly, the next
  start offers it back. Each open window keeps its own copy, so two windows
  never write over each other's.
- Saving a plate writes the new file beside the old one and swaps it in
  once it is whole, so a crash or a full disk no longer leaves half a plate.
- Slicing finds suction cups: a hollow closed toward the plate and open
  toward the film, such as a cup printed standing on its floor, which each
  lift pulls on like a plunger. The status line, the plate's checklist and
  the layer view name it, a blue ring marks its floor where a vent lets
  resin in, and the command line prints where to put the vent.
- Vent suction cups, in the plate's checks, the Slice menu and the layer
  view's toolbar, drills a drain up through each cup's floor from the
  underside, stepping around support tips, as one undo step. A cup whose
  floor rests on the plate, or that the plate closes, is vented level
  through its side just above the floor instead. `amber slice --vent-cups`
  does the same and slices again. The layer view's toolbar also steps
  between suction cups.
- Island marks and suction cup rings are drawn wider and show through the
  model in front of them, so one under an overhang is not missed.
- Beside the layer slider in Preview, a strip shows each layer's cured
  area, so the layers that pull hardest on each lift stand out. Hovering
  names the widest; a click shows a layer.
- The window title names the plate's file, or its models before it is
  saved, and says when the plate has changed since.
- Show overhangs shades each model at its own support style's angle, also
  when nothing is selected.
- Import PLY. Export the plate as 3MF, STL or OBJ with its supports.
- Models are read and tidied in the background: a large file no longer
  freezes the window while it opens, and the status line shows a spinner
  until it is in. Opening a large model is also about a quarter faster.
- Open model picks several files at once, and models picked or dropped
  together are arranged on the plate once the last is in.
- The selected model's size on the plate and the resin it takes printed
  solid show under its name.
- 3MF files open with each object as its own model, placed and turned as
  the file places it, and one undo takes the whole file back. Files from
  Bambu Studio and Orca Slicer, which keep their meshes in a separate part
  of the package, now open; some opened as "no triangles" before. Mirrored
  parts and centimetre, inch and other units come in the right way round
  and the right size. Large 3MF files are read on every core and written
  in half the time, at the same size.
- A command line for everything: `amber slice`, `info`, `convert`,
  `printers`, `resins`, `check`, `repair`, `texture` and `remote`.
- Slicing is several times faster on plates with many models, and large
  layers are encoded across cores.
- Rust 2024 and current versions of egui and the other libraries.

### Fixes

- Slicing no longer crashes when hollow infill spacing is below 0.4 mm,
  and the cut sliders no longer crash after a model shrinks under them.
- Settings, command-line numbers and G-code scripts reject NaN and
  infinity.
- An output name without a suffix gets the container's suffix.
- Long status messages no longer run into the version number.
- A turned model that fits the plate no longer shows red or warns that it
  is outside the build area. The check measured the box around the
  unturned model, turned with it, which is larger than the model.
- Lay flat and auto orient turn a model about its middle, so it stays
  where it was on the plate.
- The warning that a layer seals an interior pocket no longer shows for a
  hollow that a drain vents. Pockets are now followed up through the
  layers, as for suction cups, and only one that nothing vents counts.
- Printers whose screen pixels are not square (most 12K and 16K screens,
  such as 19 × 24 µm or 14 × 19 µm) showed every layer in Preview stretched
  sideways by the pixels' shape, so a #3DBenchy's round chimney looked
  oval. The files were right; Preview now draws each pixel its true shape.
- On those screens, XY compensation and elephant-foot compensation now
  grow and shrink a layer by the same distance across and down. They took
  the two pixel sizes' average, which reached about an eighth too short one
  way and too far the other.
- On Linux and macOS, a command whose output goes to a program that stops
  reading early (`amber printers | head`) ended with a "Broken pipe"
  panic. It now ends quietly, as command-line tools do.
- Damaged files no longer close Amber. A plate, OBJ or 3MF file whose
  triangles name corners it does not have, or whose corners are not
  numbers, is refused with the line or part at fault. SVGX and Anet print
  files with damaged headers are refused too. A test now damages every kind
  of print file Amber writes, cutting it short and overwriting its bytes,
  and checks that each is opened or refused.
- An OBJ file whose lines separate their words with tabs lost those
  corners and opened scrambled.
- Binary STL files whose header gives no triangle count or the wrong one,
  or that have bytes after the last triangle, failed as "not valid
  UTF-8". They now open, counted by their length as other slicers do.
- A fault inside the slicer ended the slicing thread without a word: the
  window kept showing its progress and would not slice again until it was
  restarted. It now says the slice failed and slices again on the next
  click. A mesh check that fails likewise stops being waited on.

## 0.2.8

- The layer preview matches the plate. +X is to the right and +Y is toward the top, the same as the top view. Rotate 180°, Mirror X, and Mirror Y still change the file the printer reads, and the Photon M3 Max default stays rotate 180°. Turning that off no longer leaves the preview mirrored.

## 0.2.7

- The layer preview zooms and pans. Scroll zooms toward the pointer, drag moves the plate, and Fit or a double-click shows the whole layer again. 1:1 is one printer pixel per screen pixel, which is the slice itself. Zoomed out, any exposed printer pixel in a texel still shows, so a thin line is not dropped.

## 0.2.6

- The plate view keeps a hard edge. A flat top no longer blends into the wall under it, so the validation matrix, lettering, and other sharp detail read as the mesh instead of a soft blob.
- Heal hairline gaps only closes a crack a pixel or two wide. It no longer packs the infinity mark, the line fan, or the pin holes into solid resin. That option used to be "Fill enclosed voids". Leave it on; modeled holes stay open.

## 0.2.5

- The Windows build carries a version resource and an application manifest, and it declares a current Windows subsystem. Defender's Trojan:Win32/Wacatac.B!ml result on the previous exe is a false positive on the unsigned MinGW build.

## 0.2.4

- A slice keeps the holes in a part. The Photonsters validation matrix was coming out as solid blocks: the infinity mark, the lettering, the slots, and the pin holes were filled in. Those outlines are cut out again. Overlapping supports still meet as one solid.

## 0.2.3

- File → Calibration models opens AmeraLabs Town, the Cones of Calibration, and the Photonsters XP2 matrix. Amber's own city, pin, hole, and slope cards are gone.
- Right-click → Arrange on the RERF grid puts eight copies in a 4 by 2 grid, each one centered in its box. The copies are the model only. No digits are added.

## 0.2.2

- Split a model into objects or into parts, assemble several models into one object, and mark a volume as negative so it cuts only its siblings. Union, subtract, and intersect bake two meshes into one. Shift-click picks the second model. Undo puts the plate back.
- A negative volume is drawn in red, and a cut through it leaves the hole open.
- View → Theme switches light and dark, and each mode keeps its own scheme: Amber, Slate, Pine, or Plum.
- File can add #3DBenchy, a drain cup, the basic primitives, and Amber's own exposure tests (a city, pins, holes, and slopes). AmeraLabs Town and the Cones of Calibration open their own download pages.
- Right-click → Arrange on the RERF grid lays the selected model across the plate, one copy per zone, with a digit on each. On an Anycubic printer the save name becomes R_E_R_F.

## 0.2.1

- A hollow model shows its wall and the empty inside in the cut view. The top and bottom caps stay solid, the same as the slice.
- The GitHub page has a Sponsor this project link to https://buymeacoffee.com/krickatthedisco.

## 0.2.0

- Prepare cuts the model with two handles: one at the top of the part, and one that comes up from the bottom. Each cut is capped the way a model viewer caps a clip plane, one solid face with the holes left open. The stack of thin strips that drew dark bands across the cut is gone.
- The Hole tool previews the punch under the pointer. The hole can follow the surface or the screen. Outer and inner diameters, the stub outside the surface, and the depth into the model are set in the Punch panel. Keep Hole saves the removed resin as its own model, set beside the part, so it can be printed and glued back in.
- Support pillars default to a hexagon. Round and square are in the same menu. The diameter is flat to flat.
- Simple view can show every support piece again after showing only the contact points.
- A layer where two supports overlap stays solid instead of leaving a one-layer line between them.
- Export defaults to the file the selected printer reads: Photon Workshop v516, unencrypted CTB, Prusa SL1, or a PNG layer zip. The file-format menu can write any of those four.
- Help → Buy me a coffee opens https://buymeacoffee.com/krickatthedisco. The same link is on How to print.

## 0.1.0

Amber is a desktop resin slicer. The first printer it was built around is the Anycubic Photon M3 Max. It also knows the plate and pixel grid of the other machines in the UVtools list, writes a Photon Workshop v516 file when that is the machine's format, and writes an open `.sl1` for every machine.

- Simple view for a first print, and Workshop for every control.
- Import STL, OBJ, and 3MF. Move, rotate, scale to a size in millimetres, mirror, duplicate, copy across the bed, cut on Z, and undo.
- Hollow with a wall and caps. The inside stays empty. Drain holes have a diameter and a depth.
- Tree supports, manual supports from under the bed, island supports, braces, and a skate raft whose lip overhangs so a scraper can get under it.
- Cut the view on a height so a custom support can be clicked onto the surface that is left. Hide a model, or show only contact points, necks, trunks, feet, branches, braces, or the raft. Hiding something only changes the view. The slice still includes it.
- Drag a selected tip onto a new spot on that model. Erase tips removes every contact within a radius, and one undo puts the stroke back.
- With a tip selected, the arrow keys nudge it by 1 mm (Shift is 0.1 mm) and seat it on the model again. X and Y in the Select and Support panels do the same. A nudge that leaves the model does nothing. In the layer view the arrows still step through layers.
- After a slice, each island column is a red mark on the plate. Click a mark with the Support tool to plant a tip. The marks stay until a model moves.
- Rest before the cure and rest after the lift, counted once and stored in the file's light-off.
- Fill enclosed voids heals speckles and accidental pockets, and leaves a model you hollowed empty.
- Anti-alias, optional image blur, XY offset, elephant foot, and shrink compensation.
- Measure, overhang colors, overlap warning, layer preview, and a print time split into light and lifting.
- Layers are sliced across cores. Island tracking only clears the pixels a layer actually set, instead of wiping the whole plate each time. The island scan reuses one visited mask up the part, and only wipes it every 255 layers.
- Redo (Ctrl+Y) puts an undone edit back, including a move, a delete, and a cut. A new edit clears that. The status line says the next step: open a model, punch a hole, add supports, slice, or save.
- Save plate writes an `.amber` file: the models, where they sit, their supports and holes, and the printer and resin settings. Open plate puts that job back. Ctrl+Shift+S saves it again.
- Duplicate, copy across the bed, and fill the bed take the supports and the drain holes with each copy. Undo removes that copy's tips and holes.
