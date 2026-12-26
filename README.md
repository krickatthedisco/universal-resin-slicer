# Amber

Amber is a free desktop slicer for resin (MSLA, DLP and LCD) 3D printers. It
prepares and supports models, slices them, and saves the file your printer
reads. It knows **167 printers from 21 makers**, writes **23
kinds of print file**, carries **402 resins** with about 1,600 published
starting points, and can send a print to printers on your network and watch
it run.

The window is a native app (Rust, egui, OpenGL) for Windows, macOS, Linux
and Android. Nothing is uploaded anywhere, and no account is needed.

[![Buy Me a Coffee](https://img.shields.io/badge/Buy%20Me%20a%20Coffee-krickatthedisco-FFDD00?style=for-the-badge&logo=buy-me-a-coffee&logoColor=black)](https://buymeacoffee.com/krickatthedisco)

## Get it

Download `amber.exe` (Windows, 64-bit), `Amber-macos.dmg` (macOS 11 or newer,
Apple silicon or Intel), `amber-linux-x86_64.tar.gz` or `Amber-android.apk`
(Android 11 or newer) from the
[latest release](https://github.com/krickatthedisco/universal-resin-slicer/releases/latest).
`amber.exe` needs no installer: copy it anywhere and double-click it.

Windows Defender sometimes calls unsigned Rust programs
`Trojan:Win32/Wacatac.B!ml`. That name is a machine-learning guess that also
hits a hello-world built the same way. File Properties should show Amber,
its version, and Tyler Krick. If the download is blocked, open Properties
and check Unblock. If Defender already quarantined it, open Windows Security,
Protection history, and choose Restore. SmartScreen may say the publisher is
unrecognized because the file is not code-signed: More info, then Run anyway.
To get the detection removed for everyone, submit the exe at
<https://www.microsoft.com/en-us/wdsi/filesubmission> and mark it as
incorrectly detected.

On a Mac, open the disk image and drag Amber onto Applications. Amber is not
signed with an Apple Developer ID, so the first time you open it macOS says
it could not check it for malware. Click Done, then open System Settings,
Privacy & Security, and click Open Anyway beside the line about Amber. On
macOS 14 and earlier you can instead Control-click Amber in Applications and
choose Open. If macOS says Amber is damaged, run
`xattr -dr com.apple.quarantine /Applications/Amber.app` in Terminal. When
Amber asks to find devices on your local network, allow it: that is how it
finds printers, sends them prints and shows their cameras. Shortcuts use ⌘
where this README says Ctrl. The command line is inside the app:
`/Applications/Amber.app/Contents/MacOS/amber`.

On Linux, unpack the archive and run `amber/amber`. It needs OpenGL 3.3 and X11
or Wayland.

On Android, open `Amber-android.apk` and let your browser or file manager
install it when asked. The first time you open or save a file, tap Allow file
access and turn it on for Amber, so it can reach your Downloads and other
folders. On a phone the tools and settings make room for the model, and the
button at the top right of the plate puts the settings away. Drag beside a
model to turn the view; use two fingers to slide, zoom and twist it; and press
and hold where this README says right-click. In the Support tool, turn the
model until the crosshair is on the spot, then add, move or delete tips with
the buttons below it. Everything runs on the device, so big models want a fast
one with plenty of memory. There is no command line there.

### Updates

When Amber opens it asks GitHub whether there is a new version, and offers to
install it. Nothing is downloaded or installed until you click **Install**,
and nothing about you or your models is sent. **Later** asks again next time,
and **Skip this one** waits for the version after it.

**Help › Updates** has the choice between being asked, installing new versions
without asking, and not looking at all. It also goes back to the version you
had before, which Amber keeps. A new version takes the old one's place only
after it matches the checksum GitHub gives for it and has opened its window on
your computer.

This works on Windows, macOS and Linux, and as `amber update` from the command
line. On Android, get new versions from the
[download page](https://github.com/krickatthedisco/universal-resin-slicer/releases/latest).

## A first print

1. **Open a model** (Ctrl+O, or drop STL, OBJ, 3MF or PLY files on the
   window). Pick or drop several at once and they are arranged on the
   plate together. File → Add test object has #3DBenchy, a 20 mm cube and
   other test parts.
2. **Pick your printer and resin.** Picking a printer sets the plate, the
   pixel grid, the image orientation and the file it reads. Picking a resin
   fills the times from the maker's published table for that printer, when
   there is one. When there is none, the times stay as they are: run a RERF
   before a long print.
3. **Print solid.** Hollowing is not recommended: the inside of a hollow
   part is very hard to cure. If you hollow a part anyway, it is at your own
   risk, and it needs a drain hole at its lowest point: Drain at the lowest
   point drills one into each space inside.
4. **Add supports.** Pick Light, Medium, Heavy or Hairpin and press Add
   supports. Tips that cannot reach the plate show red; press N to visit
   them.
5. **Slice and save** (Ctrl+Enter, then Ctrl+S), copy the file to a USB stick
   and print, or press **Send** to print over the network.

The window opens in **Simple**, which is those five steps. **Workshop** in
the top bar has every control, and **Design** has the modeling tools.
Help → How to print (F1) repeats the steps.

## What it does

### Prepare

- Import STL (binary or ASCII), OBJ, 3MF and PLY (text or binary). Each
  object in a 3MF file comes in as its own model, where the file puts it.
  DragonFruit scenes (`.voxl`) open too, with their plates, printer and
  supports.
  Several models per plate, each with its own supports, holes and paint.
- Move, rotate, scale to a size in millimetres, mirror, lay a face flat,
  auto-orient (the way up that needs the fewest supports, with flat faces
  tilted off the bed), drop to the bed, arrange the plate, fill it with
  copies, or make a set number of copies with a gap. Arrow keys nudge by
  1 mm (0.1 mm with Shift). Undo and redo cover every edit.
- Arrange selected packs only the selected models into the room the others
  leave. Set aside parks models in a strip beside the plate: they keep
  their supports, show grey, and are not sliced until they go back.
- Ctrl+C, Ctrl+X and Ctrl+V copy, cut and paste models with their supports
  and holes. A pasted model stands where the original stood when that spot
  is free, and in free space otherwise.
- Keep several plates in one project, as tabs above the view. Each plate
  has its own models, supports and undo history. Right-click a model to
  move it to another plate, and Export all plates writes one print file
  per plate into a folder.
- Split a model into parts, assemble several into one, mark a part as a
  negative volume that cuts its siblings, and combine models exactly
  (union, subtract, intersect).
- Cut the view at two heights to see inside and to click supports onto the
  surface that is left. The cut is capped with a solid face.
- Save the plate as an `.amber` file with everything on it, or export it as
  3MF (each model and the supports kept apart), STL, OBJ or a DragonFruit
  scene for another program. The `.amber` format is open, for any program to
  read and write: see [docs/amber-format.md](docs/amber-format.md).
- Amber keeps a copy of the plate as you work. If the window closes before
  the plate is saved, or Amber stops unexpectedly, the next start offers
  the plate back with **Restore** (also under File → Restore last plate).

### Supports

- **Automatic tree supports** found from the mesh itself: islands, ridges,
  overhang rims and sampled areas get tips at the style's spacing. Tips
  lean clear of the model, nearby tips share branches and trunks, trunks
  thicken with their load, and a tip with no way down lands on the model
  or shows red instead of passing through the part. A trunk that lands on
  the model stands on the same tip as the ones at the top, clear of the
  model all the way down.
- **Ball contacts snap off above the face.** Each tip ends in a ball wider
  than the tip, sitting just outside the face, so a support breaks above
  the ball and leaves a small nub to sand flush rather than a crater. Each
  ball is sized to the room it has, and a gap too tight for one gets a
  cone. On in every preset; a plain cone is a checkbox away.
- **One pass leaves no island.** Islands are found layer by layer, the way
  the slicer finds them, then checked by slicing the model on the
  printer's own pixels; every one gets a tip. Pockets and creases in upper
  surfaces get none, so no tiny supports scar them. See
  [docs/supports.md](docs/supports.md).
- **Supports by hand:** click to place a tip exactly where you point (a
  ghost shows it first, red where the face points up), pick its kind
  (straight, tree, mini strut or brace), Shift+click to select several,
  drag a tip or its base, type its position, nudge it, erase tips in a
  radius, draw a **line** of tips, fill an **area**, or stand a thin **fin**
  under an edge such as a wing's, click by click. Edits by hand leave
  the automatic supports where they are. Tip size presets, contact shape
  and every diameter are adjustable.
- **Paint** support enforcers (blue) and blockers (red) on the model;
  automatic supports follow the paint.
- Tall pillars never stand alone: each is braced into a group of three or
  more, as a triangular tower, with posts added beside it where none stand
  near. The longest lone pillar and the pillars per group are settings.
- Diagonal braces, a raft with a lip a scraper can get under (a **skate**
  of joined pads, a **solid** plate, or a **grid** of crossed bars round open
  squares that uses less resin and lets it drain), a lift off the plate, and
  supports only to the platform.
- Islands from the last slice are marked on the plate; click one to plant a
  tip.

### Hollow and drain

**Not recommended.** The inside of a hollow part is very hard to cure, and
resin left in it can seep out or crack the part later. Print solid where
you can; hollowing and infill are there for those who accept the risk, and
Amber shows this warning wherever they can be turned on.

- Hollowing measures the wall in 3D, so sloped roofs and floors keep their
  full thickness. Top and bottom caps are set apart from the wall.
- Leave **pillars** or a **lattice** inside: rods, not walls, so the hollow
  stays one open space that drains.
- **Drain at the lowest point** drills a hole into each closed space the
  hollow leaves, at its lowest point: up through the floor when the model
  stands on supports, clear of their tips, or in through the side just
  above the floor when it rests on the plate.
- Drain holes with an outer and inner diameter, depth and stub, square to
  the surface or to the screen, placed by clicking. A hole into a hollow
  always runs through the wall.
- **Keep plug** keeps the piece each hole cuts out as its own model beside
  the part, a little narrower than the hole (Plug fit) so it slides back
  in once the inside is clean.
- Holes move, turn and lift with their model, and supports keep off them.
- The slice reports layers that seal an interior pocket.

### Design tab

- **Shapes:** boxes, cylinders, spheres, cones, rings, tubes, wedges,
  pyramids, prisms and capsules, as models, joined parts or cut-outs.
- **Text:** raised or sunken lettering that follows the surface, with
  kerning and ligatures, seven bundled fonts or any installed font, weight,
  spacing, slant, turn and alignment. Text stays editable.
- **SVG:** raise or sink a logo or drawing, mirrored for stamps if needed.
- **Texture:** 39 built-in patterns (knurls, tread plate, honeycomb, wood,
  stone, weaves, fuzzy skin…), 20 surfaces scanned from life (cobbles,
  stone and slate walls, cliffs, gravel, bricks, roof tiles, thatch, planks,
  corrugated iron…) and your own pictures, pressed into the
  surface as real geometry. Mappings include triplanar, box, cylindrical,
  spherical, planar from any direction and a follow-the-surface unwrap.
- **Lithophane:** pictures made into plates in nineteen outlines, light
  boxes for them, curved photos, cylinder, lampshade and prism lamps,
  picture boxes with lids or lit through the back, and moon globes. Every
  size is adjustable, and each side's picture turns and crops on its own.
  Frames, stands and hangers, bases for tea lights and puck lights, socket
  rings for E12, E14, E26, E27, B22 and harp fittings, pendants and cord
  notches. It shows lit from behind as you tune it, and prints standing up
  without supports, with vents so nothing hollow pulls like a suction cup.
  Export folder saves every part, the settings, copies of the pictures and
  printable colour pages to put behind them. See [docs/lithophanes.md](docs/lithophanes.md).
- **Case:** a carrying case to print in soft TPU, with a pocket shaped to
  each mini on the plate, like the tray in an action figure's box. Pockets
  open straight up so nothing catches, the fit goes from a tight shrink-wrap
  to a plain rounded pocket, and soft bumps and finger scoops hold each mini
  and let it out. See [docs/carrying-cases.md](docs/carrying-cases.md).
- **Cut** in two at any angle, round a limb, on a grid, into wedges or
  into pieces that fit the printer, joined again by pegs, pins or magnets:
  straight, tapered, stepped or snap-fit, in eight shapes, with their fit
  set in millimetres and placed evenly or where you click. See
  [docs/cutting.md](docs/cutting.md).
- **Combine**, **Drill**
  holes for magnets, screws and nut traps, and **Mesh**: check and repair
  (holes, flipped faces, loose parts, inside walls and more, and fill
  sealed hollows), simplify,
  smooth, wrap in a hull, mirror. See [docs/mesh-repair.md](docs/mesh-repair.md)
  and [docs/textures.md](docs/textures.md).

### Slice and preview

- Layers are sliced in parallel with an oriented non-zero fill, so
  overlapping supports and models merge cleanly and modeled holes stay
  open. XY offset that moves anti-aliased edges by part of a pixel, XY/Z
  shrink compensation, and healing of hairline gaps.
- **Anti-aliasing** 2×, 4× or 8× shades every edge, whichever way it runs
  across the screen, with an optional grey floor, curve and cutoff for the
  resin's cure threshold, and a dimmer model brightness. Burn-in layers
  keep hard edges. Image blur, box or smooth, never softens drain holes.
- **Elephant's foot:** the first layers' edge is pulled in, lit dimmer, or
  both, fading out over the transition layers with no step. Holes can take
  their own amount, thin walls and lettering on the plate keep a minimum
  width, and supports and rafts keep their full size. A longer rest before
  the cure on the first layers, and UV light power for bottom and normal
  layers, go into the files that hold them.
- **Variable layer height:** thin layers where a shallow surface would
  show steps, thick layers on upright walls, and a layer that ends exactly
  on each flat ledge. Set the thinnest and thickest layer and how much
  detail you want; at the middle setting no surface steps more than with
  even layers, and walls print faster. Each layer's exposure follows its
  thickness, and the layer bar in Preview shows how thick each one is.
- **Exposure test:** cards of pins, fins, slits and holes, one for each
  time in a range, all in one print, each labelled with its time (File →
  Calibration models → Exposure test). Anycubic printers get eight numbered
  cards on the RERF zones.
- **Exposure per model:** any model can cure for its own time. Amber cures
  each layer in steps, every model for the shortest time and the others
  for the rest, in the files that can hold steps.
- Exposure for normal, bottom and transition layers; light-off and rest
  times; **two-stage lift** (slow peel, fast travel, slow approach) and
  **dynamic lift** (smaller layers lift less and faster), each written into
  the files that keep them.
- Layer preview with zoom to single printer pixels, islands tinted, a
  strip of each layer's cured area beside the layer slider, and a print
  time split into light and lifting. Volume, weight and cost.
- **Suction cups:** slicing finds hollows closed toward the plate and open
  toward the film, which each lift pulls on like a plunger, and marks the
  floor of each with a blue ring where a vent lets resin in. One click
  drills that vent up through each floor, stepping around support tips,
  or in through the side of a cup standing on the plate.
  Islands and cups show through the model, so none hides under an
  overhang.
- **Pixel editing** on any layer, sliced here or opened from a file: a
  brush, straight strokes, boxes and fills light or darken printer pixels,
  on one layer or on a run of layers at once, in any of 16 grays, with
  their own undo. Fill with Dark on an island takes it away; fill a hole
  with Light to close it. Buttons step from one layer with islands to the
  next.
- Custom printers (screen, build height, image flips, file type) and saved
  print settings, per printer or for all.

### Print files

Amber writes the file each printer's firmware reads, with shaded 3D
previews:

| File | Suffixes | Printers |
| --- | --- | --- |
| Photon Workshop v1, 515–518 | `.pwmx`, `.pm3m`, `.pm5s`, `.pws` and the rest | Anycubic Photon and Photon Mono series |
| Anycubic zip | `.pm7`, `.pm7m`, `.pwsz`, `.pp1`, `.pp1m`, `.pm4u` | Anycubic M7, M7 Max, M7 Pro, P1, P1 Max, Mono 4 Ultra |
| Chitubox CTB v2–v5 | `.ctb` | Older Chitu boards: Creality LD, EPAX, Elegoo Mars and Mars 2, Peopoly Phenom, Phrozen 4K, QIDI, UniFormation GKtwo |
| Encrypted CTB | `.ctb` | Elegoo Saturn 2, 8K and 4 Ultra, Mars 3 and 5 Ultra, Jupiter; Phrozen 8K, 16K and Revo; EPAX 5K and 8K; Nova3D Whale; UniFormation GK3; ApexMaker |
| Elegoo GOO | `.goo`, `.prz` | Elegoo Saturn 3, 3 Ultra and 4, Mars 4 and 5, Jupiter SE, Jupiter 2 (GOO 5.1), Phrozen Sonic Mini 8K S |
| CBDDLP and Photon | `.cbddlp`, `.photon` | Original Anycubic Photon and early Chitu printers |
| Creality CXDLP v2/v3 and v4 | `.cxdlp`, `.cxdlpv4` | All HALOT and CT printers |
| Prusa SL1 | `.sl1` | Prusa SL1 and SL1S Speed |
| Chitubox zip, Klipper zip | `.zip` | Phrozen Shuffle and Sonic, Wanhao D8 and CGR, Kelant, Uniz IBEE (Klipper) |
| Phrozen PHZ, Voxelab FDG | `.phz`, `.fdg` | Phrozen Sonic Mini, Voxelab Polaris, Proxima, Ceres |
| Longer LGS | `.lgs`, `.lgs30`, `.lgs120`, `.lgs4k` | Longer Orange 10, 30, 120, 4K |
| NanoDLP plate | `.nanodlp` | Concepts3D Athena 8K, 12K, II |
| NovaMaker / Creation Workshop | `.cws` | Nova3D, Wanhao D7 |
| Peopoly OSF | `.osf` | Phenom Forge, Phenom XXL V2 |
| FlashForge SVGX | `.svgx` | Hunter, Explorer MAX, Foto, Focus |
| Anet | `.n4`, `.n7` | Anet N4, N7 |
| UniFormation JXS | `.jxs` | UniFormation GKone |
| Zortrax ZCODEX | `.zcodex` | Zortrax Inkspire |
| Emake3D QDT | `.qdt` | Emake3D Galaxy 1 |
| Uniz ZCODE | `.zcode` | Uniz IBEE |

Amber opens every one of these files too, whichever slicer wrote it. They
show in Preview with their printer and settings, and Amber finds their
islands. Change their times and lifts, or their pixels, and save them
again, in any format or for another printer: layers drawn for another
screen are redrawn at the same size and place.

### Printing over the network

Find printers on your network, watch each print live from the top bar, send
the slice and start it, pause, resume and stop, and manage the files on the
printer. Supported: Elegoo and other Chitu WiFi boards (SDCP 1 and 3, and
the early UDP boards), Anycubic WiFi, Creality HALOT, Prusa SL1/SL1S
(PrusaLink) and NanoDLP. No cloud service is involved.

Watch a printer's camera live in Amber: the printer's own on an Elegoo
Saturn 4 Ultra or Mars 5 Ultra, or a camera you point at any printer (an
RTSP camera sending H.264, or an HTTP camera sending Motion JPEG). See
[docs/network.md](docs/network.md) for what each kind can do and how to set
it up.

AI agents can slice, repair and check files, and work the window itself, through
`amber mcp`: see [docs/testing.md](docs/testing.md).

## Command line

The same program slices without opening the window. Run `amber --help` for
every option.

```text
amber slice model.stl --printer elegoo-saturn-3-ultra --resin "elegoo abs-like grey" --supports medium
amber slice part.stl --supports heavy --two-stage -o part.ctb
amber slice bust.stl --variable-layers --min-layer 0.02 --max-layer 0.1 --layer-detail 0.7
amber slice mini.stl --supports medium --raft grid --raft-thickness 1.2
amber slice cup.stl --supports medium --vent-cups  # drill a vent into each suction cup
amber slice bust.stl --hollow 2 --supports medium   # hollow, drained at the lowest point
amber slice plate.amber -o plate.3mf            # the plate and its supports as a mesh
amber slice project.amber --plate 2             # the second plate of a project
amber slice scene.voxl --supports none          # a DragonFruit scene, its supports kept
amber slice model.stl --send "Workshop Saturn" --print
amber info print.ctb --layers                   # what is in a print file
amber convert print.pwmx --printer anycubic-photon-mono-m7 --exposure 2.2
amber printers saturn                           # printer ids
amber resins --printer prusa-sl1s-speed         # resins with published times
amber exposure-test --printer elegoo-saturn-4-ultra-12k --from 1.5 --to 4 --cards 8
amber check model.stl --deep
amber repair model.stl --smooth -o fixed.stl
amber lithophane moon.jpg --preset moon --diameter 150
amber remote scan
amber remote camera "Workshop Saturn" --picture shot.png
```

## Limits worth knowing

- SVGX, QDT and Anet files hold no grey, so they open in black and white.
  Curves in an SVGX file are read as straight lines between their ends;
  Amber writes only straight lines.
- Layers opened from a print file keep 16 grey levels, and a file redrawn
  for another screen is resampled. Slicing the model again is sharper.
- File formats and network protocols were built from published and
  open-source descriptions. Every writer is checked by reading its files
  back, and several against independent readers, but not every printer has
  been printed on.
- The print time counts the Z moves in the file. Printers that release by
  tilting the vat, such as the Saturn 4 Ultra, may finish sooner.
- Resin rows are manufacturer starting points, copied with their source.
  Run a RERF with your own bottle before a long print.
- Variable layers need a file that keeps each layer's height and time.
  Printers whose files hold one layer height for the whole print (SL1,
  CXDLP v2 and v3, LGS, NanoDLP, OSF, SVGX, Anet, QDT, ZCODEX) say so before
  slicing. Firmware follows those per-layer values, but print a small test
  first on a printer you have not used them with.
- Models with their own exposure need a file that can cure a layer in
  steps (CTB v3 and up, encrypted CTB, GOO, CXDLP v4, Chitubox and Klipper
  zip, CWS, JXS, ZCODE), and print on one layer height. Other
  printers say so, and their exposure test prints one card at a time.
- [docs/parity.md](docs/parity.md) lists what Amber covers next to other
  resin slicers, and what is still missing.

## Build

Install Rust 1.90 or newer.

```text
cargo build --release
```

On Windows, `windres` from MinGW-w64 on the `PATH` (or named in `WINDRES`)
gives amber.exe its icon and version details. Without it the build says so
and leaves them out.

Linux needs a few system packages first:

```text
sudo apt install build-essential pkg-config libgtk-3-dev libx11-dev libxcb1-dev libxkbcommon-dev libgl1-mesa-dev
```

Cross-compile the Windows build from Linux:

```text
rustup target add x86_64-pc-windows-gnu
sudo apt install gcc-mingw-w64
cargo build --release --target x86_64-pc-windows-gnu
```

On a Mac with the Xcode command line tools, build for both kinds of Mac and
pack Amber.app and `dist/Amber-macos.dmg`:

```text
rustup target add aarch64-apple-darwin x86_64-apple-darwin
cargo build --release --target aarch64-apple-darwin
cargo build --release --target x86_64-apple-darwin
packaging/macos/make-app.sh
```

With the Android SDK, the NDK and Java, build `dist/Amber-android.apk`
([packaging/android/make-apk.py](packaging/android/make-apk.py) says how to
point it at them and at a signing key):

```text
rustup target add aarch64-linux-android x86_64-linux-android
python3 packaging/android/make-apk.py
```

GitHub builds all four on every pull request and every push to main
([.github/workflows/build.yml](.github/workflows/build.yml)), and
publishing a release attaches `Amber-macos.dmg`,
`amber-linux-x86_64.tar.gz`, `amber.exe` and `Amber-android.apk` to it.

`cargo test --release` runs the test suite.

## Credits

Printer screens and build volumes were checked against the makers' figures
and the UVtools printer list. Resin times come from the makers' published
tables (Elegoo's sheet of 2023-12-11, Anycubic's store guide, PrusaSlicer's
SLA material presets and others), each with its source in the app. File
layouts and network protocols follow their public documentation and the
open-source projects that describe them; Amber's code is its own. Exact
booleans use manifold-rust (Apache-2.0). Bundled fonts are under the SIL
Open Font License ([assets/fonts](assets/fonts)). The scanned textures are
by Poly Haven, given to everyone under CC0 ([assets/textures](assets/textures)).
#3DBenchy is by Creative Tools, released to the public domain. Help → Licenses (or `amber --licenses`)
lists every library and font built into Amber with its license
([assets/licenses.txt](assets/licenses.txt)); the Linux and macOS downloads
carry the same file.

## Buy me a coffee

Amber is free. If it saves a print, [buy Tyler a coffee](https://buymeacoffee.com/krickatthedisco).
The same link is in the app under Help.

## License

MIT. See [LICENSE](LICENSE).
