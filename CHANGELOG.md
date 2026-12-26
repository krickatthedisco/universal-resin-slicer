# Changelog

## 0.6.11

### Fixes

- **Edge supports on every die.** The button now finds the flatter edges of
  dice such as a truncated d12, which got no fins before.
- A note by the button says what edge supports are for: dice and other
  polyhedral shapes. Amber also says so when no edge takes a fin.

## 0.6.10

### Features

- **Updates.** Amber looks for a new version when it opens and asks before
  installing it. Help › Updates can go back to the version before, install new
  ones without asking, or stop looking.
- **Fins by hand.** Click along the edge of a wing, a blade or a cape and a
  thin wall stands under it. It follows the edge between clicks, and your
  other supports stay as they are.

### Fixes

- Continuous edge supports say that they are made for dice and other shapes
  with flat faces, and offer a fin by hand on anything else.
- **Safety.** Damaged or hostile project and model files are refused instead of
  crashing Amber or filling its memory, and Amber listens only on the printer's
  own network while it sends.
- Logins to printers and cameras with unusual names work.

## 0.6.9

### Features

- **DragonFruit scenes.** Open `.voxl` files with their plates, printer and
  supports, and export a plate for DragonFruit to open.
- **An open project format.** Any program may read and write `.amber` files:
  see [docs/amber-format.md](docs/amber-format.md).
- **Elegoo Jupiter 2** files in the newer version of the format it reads.

### Fixes

- **Speed.** Limb cuts no longer freeze the window, and Stop works at once.
  Prints with drain holes slice much faster. Copies and undo take far less
  memory.
- **Undo.** Filling the plate or making copies is one step. Hollow settings
  can be undone, and limb cut nodes redone. Undo goes back 100 steps.
- **Safety.** A printer's UV light goes off if you stop it or close Amber.
  Damaged or hostile files and network replies are refused instead of filling
  its memory.
- **Accessibility.** Buttons and fields have names for screen readers.
- Colour pages for light boxes line up with the print.
- Shrink compensation takes drain holes and supports along.
- Zortrax Inkspire files no longer drop exposure times they cannot hold: Amber
  says so before slicing.
- Changing plates no longer keeps supports selected from the last one.
- Limb cut nodes stay on a model that moves.
- Carrying cases say when a magnet hole, bump or label had to be left out.
- A mistyped command says so instead of opening the window.

## 0.6.8

### Features

- **Find the limbs.** One click puts a cut at a figure's shoulders, hips and
  neck, ready to adjust or cut.
- **Cuts that follow the creases.** A wrapped limb comes off along the seam
  where it meets clothes or body.
- **Place or draw the line yourself.** Put down all the nodes, or draw round
  the limb, then preview the cut.

### Fixes

- A click beside a cut adds a node on the model there, shown before you click.
- Cutting off limbs is many times faster on detailed models.

## 0.6.7

### Features

- **Cut round a limb.** One click wraps an arm, tail or head, and only that
  comes off. Move, add or delete the nodes, or place them all yourself.
- **Pegs you shape on the model.** Turn, tilt, scale and slide a limb's peg by
  its handles and see it as it will be cut.
- **Sphere connectors,** as domes or loose balls.

### Fixes

- One undo puts a model cut into pieces back together.
- Connectors that fit are no longer left out now and then.

## 0.6.6

### Features

- **Units check.** Amber asks which unit a file uses when a model comes in
  tiny.

### Fixes

- Models can be scaled up to 1,000,000%.

## 0.6.5

### Features

- **Simpler scaling.** Type one percentage to scale a model, or set its size
  in millimetres. X, Y and Z change together or on their own.
- **AI agents can use the app itself,** through the built-in MCP server,
  without touching your screen or settings.

### Fixes

- Uniform scaling now applies to the percentages too.
- Numbers typed for position, rotation and scale can now be undone.

## 0.6.4

### Features

- **Smoother carrying cases.** Pocket walls are now flowing curves that
  print cleanly in TPU, with a new Wall smoothing setting.
- **Crisper case blocks.** Flat, square sides and even chamfers round every
  pocket.

### Fixes

- Sharp edges on detailed models are now drawn sharp in the 3D view.

## 0.6.3

### Features

- **A layout made for phones.** Menus and pages fit the screen and scroll,
  and the settings panel can be put away.
- **Supports by crosshair.** Aim by moving the model, then add, move, resize
  or delete tips with large buttons.
- **More touch gestures.** Twist to turn the plate, and draw a line or area
  of tips in one stroke.
- **One button opens anything:** models, plates and print files.
- Tips per trunk now shows its effect as you change it.

### Fixes

- Swiping a panel no longer changes its settings.
- Android's Back button closes the open window or page.
- Selecting a model or tip no longer asks for a new slice.
- The printer list on the Device page reads properly before a printer is
  added.

## 0.6.2

### Features

- **Amber for Android.** The full slicer on phones, tablets and Chromebooks
  with Android 11 or newer.

## 0.6.1

### Features

- **Printable colour pages** for light boxes, sized to sit behind each
  lithophane.
- Selecting several supports and moving their bases is easier.

### Fixes

- Edge fins now wrap all the way round dice with cut or rounded corners.
- Tips placed on a textured model land on the texture itself.

## 0.6.0

### Features

- **Easier supports by hand.** Choose the kind of each support, select
  several at once, and drag tips and bases.
- **Stronger tall supports,** tied together at the top and braced to their
  neighbours.
- **Cleaner light boxes** that print without supports, laid out ready to
  print with their lids.
- **Export folder** saves every part, the settings and the pictures of a
  lithophane together.

### Fixes

- Editing a support by hand no longer rearranges the automatic ones.
- Tips land exactly where you click, and never on hidden surfaces.

## 0.5.9

### Features

- **Smoother anti-aliasing** in every direction, with control over the
  dimmest grey.
- **Better elephant's foot control** that fades out gradually and protects
  thin walls, lettering and supports.
- **First-layer rest and UV light power** settings, saved in every print
  file that supports them.

### Fixes

- Burn-in layers keep hard edges, and blur no longer softens drain holes.
- XY offset keeps edges smooth and works below the size of a pixel.

## 0.5.8

### Features

- **Ball contacts by default,** which snap off cleanly and sand flush.
- **Gentler supports on the model,** ending in a proper tip instead of a
  large ball.
- Contact balls and joints print rounder.

### Fixes

- Supports no longer cut into the model on slopes and in creases.

## 0.5.7

### Features

- **Twenty scanned surfaces** join the texture library, with new Stone and
  Buildings shelves.
- Supports and auto orient are faster on large models.

### Changes

- Drawing textures from a written description has been removed.

### Fixes

- Support settings and hand-placed tips no longer stall on large models.
- Sculpts with tangled surfaces open the right way out, with correct resin
  estimates.

## 0.5.6

### Features

- **Supports work in the background,** so the window stays usable and the
  work can be stopped.
- **Connectors for cut models:** pegs, pins and magnets in several designs
  and shapes, with adjustable fit and placement.
- Auto orient and model repair are faster on large models.

### Fixes

- Small struts no longer stand on parts of the model too thin to hold them.

## 0.5.5

### Features

- **Supports that leave no islands.** Every unsupported spot gets a tip,
  checked at the printer's own resolution.
- **Tall pillars are braced in groups** so they stay steady while printing.
- **Holes are repaired first,** before supports are placed.

### Fixes

- Supports no longer start in mid-air or poke through thin parts.
- Upper surfaces no longer collect tiny, scarring supports.

## 0.5.4

### Features

- Orthographic view.
- Faster handling of large, detailed models.

### Fixes

- The cut view shows solid sections on every model.

## 0.4.10

### Features

- Adjustable vents at the bottom of edge fins.
- The cut view shows supports as solid sections.

### Fixes

- Continuous edge supports work reliably on dice.

## 0.4.1

### Features

- Edge fins follow the large faces of dice.
- Start and step controls for the RERF exposure test.

## 0.4.0

### Features

- **Edge fin supports** for dice and other sharp-edged parts.
- **Carrying cases:** a TPU block with a pocket shaped to each miniature,
  finger scoops, labels and magnets.
- **Light boxes and more lithophane shapes,** with frames, lids, vents and a
  sharper preview.
- **Textures drawn from a description,** on your own computer.
- **Crisper textures,** following each pattern and picture closely.
- **Cut into many pieces** by grid, by wedge, or to fit the printer.
- **UniFormation GK3 Ultra** support, with its exposure test and resins.
- Select several models by drawing a box, and clear all supports at once.
- Scrolling zooms toward the pointer, and number fields accept a decimal
  comma.

### Fixes

- Print file names use characters every printer can show.

## 0.3.1

### Features

- **Several plates in one project,** each with its own models and undo, and
  one export for them all.
- **Set models aside** beside the plate, and arrange only the ones selected.
- **Copy, cut and paste** models with their supports and holes.

### Fixes

- Plates exported as 3MF with supports open correctly.
- Hairline gaps on high-resolution screens no longer count as islands.

## 0.3.0

### Features

- **167 printers from 21 makers,** with 23 print file formats written
  natively and 390 resins.
- **Open, change and convert print files** from Amber and other slicers.
- **New automatic supports,** auto orient, painted support areas and three
  kinds of raft.
- **Design tab:** shapes, text, logos, textures, cutting, combining,
  drilling and mesh repair.
- **Lithophanes:** plates, lamps, globes and cubes, with frames and light
  fittings.
- **Variable layer height** with matching exposure.
- **Exposure tests** on one plate, and an exposure of its own for any model.
- **Pixel editing** on sliced layers.
- **Hollowing** with infill, automatic drains and plugs.
- **Suction cup detection** and one-click vents.
- **Printers on the network:** send, monitor and control prints, and watch
  their cameras.
- **Amber for macOS.**
- **Command line** for slicing, converting, repair and printer control.
- Unsaved work is recovered after a crash.

### Fixes

- Damaged model and print files are refused instead of closing Amber.
- Layers on screens without square pixels preview and compensate correctly.
- Turned models that fit the plate no longer warn that they do not.
- 3MF and STL files from more programs open correctly.
- Slicing recovers after an error without a restart.

## 0.2.8

### Fixes

- The layer preview faces the same way as the plate.

## 0.2.7

### Features

- Zoom and pan in the layer preview, down to single printer pixels.

## 0.2.6

### Fixes

- Sharp edges and lettering stay crisp in the plate view.
- Closing hairline gaps no longer fills small holes and details.

## 0.2.5

### Fixes

- The Windows app identifies itself properly, to reduce false virus
  warnings.

## 0.2.4

### Fixes

- Holes, slots and lettering are no longer filled in when slicing.

## 0.2.3

### Features

- Well-known calibration models in the File menu.
- Arrange copies of a model on the RERF exposure grid.

## 0.2.2

### Features

- Split, assemble and combine models, and cut with negative volumes.
- Light and dark themes in four colour schemes.
- Primitive shapes and sample models in the File menu.

## 0.2.1

### Fixes

- Hollow models show their walls and empty inside in the cut view.

## 0.2.0

### Features

- **Cut view** with top and bottom handles and solid sections.
- **Better hole punching,** with a preview and the option to keep the plug.
- Hexagonal support pillars by default, with round and square available.
- Export defaults to the format the chosen printer reads.

### Fixes

- Overlapping supports no longer leave gaps between them.

## 0.1.0

The first release of Amber, a desktop resin slicer.

### Features

- Simple view for a first print, and Workshop for every control.
- Import STL, OBJ and 3MF; move, rotate, scale, mirror, copy and cut.
- Tree and manual supports, braces and a skate raft.
- Hollowing and drain holes.
- Anti-aliasing, XY offset, elephant's foot and shrink compensation.
- Layer preview, island marks, measuring and print time estimates.
- Projects that save the whole plate.
