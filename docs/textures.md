# Textures

The **Design** tab's **Texture** tool raises or sinks a pattern into the
surface of a model, for grip, decoration or to hide layer lines. The texture
is real geometry: it prints, and Cut, Split and the booleans press it in for
good.

## Picking a texture

- **The library.** Shelves of built-in textures: Grip (knurls, cross-hatch,
  bumps, tread plate…), Lines, Tiles (honeycomb, bricks, scales, studs…),
  Nature (wood, stone, bark, sand, noise…), Fabric and Fuzzy skin.
- **Mine.** Pictures you add, and textures you make. Any greyscale picture
  works: light stands up, dark sinks in.
- **Describe a texture.** Type what you want, such as
  `diamond plate with TK on every other diamond`, `10 mm bricks with "AMBER"
  on every third brick` or `rough stone squares, 0.6 mm deep`, and press
  **Make it**. Amber reads the layout, the pictures and letters on it, how
  often they appear, sizes and depths, and draws a seamless heightmap. Words
  it did not understand are listed, so you can rephrase.
- **Draw with AI.** For anything the pattern maker cannot draw, Amber can run
  a small image model on your own computer through
  [stable-diffusion.cpp](https://github.com/leejet/stable-diffusion.cpp):
  nothing leaves the machine. Open **AI setup**, put `sd-cli` and a model
  (for example SD-Turbo or a distilled SD 1.5, as `.safetensors` or `.gguf`)
  in the ai folder, or pick them, and press **Draw with AI**. Amber asks for
  a tileable heightmap (`--circular`), then evens out the light, stretches
  the heights to the full range and softens grain so it prints cleanly.

## How deep, how big

| Setting | What it does |
|---|---|
| Raised / Sunken / Both ways | Stand out, cut in, or both about the surface (mid grey stays put, so the part keeps its size) |
| Invert | Swap high and low |
| depth | How far the pattern stands out or cuts in |
| repeat | The size of one repeat on the surface. Each pattern starts at the size it reads best at: 1.6 mm knurls, 3 mm honeycomb and scales, 5 mm bricks, 30 mm for a picture |
| Show it once | A picture of your own at the middle of what is painted, once, with the rest plain, instead of repeating like wallpaper. On when a picture is picked; its width is then the picture's |
| angle | Turns the pattern on the surface |
| Its own height | A repeat taller or shorter than it is wide |
| shift across / up | Moves the pattern by part of a repeat |
| soften | Rounds off sharp steps |
| Leave plain | Keeps faces facing straight up or down smooth, for example the bottom a part stands on |

## Mappings: how the pattern is laid on

Different shapes want the flat pattern wrapped on in different ways, the
same choices Blender offers for texture coordinates and UV projection.

| Mapping | Best for | How it works |
|---|---|---|
| Triplanar | Almost anything | Projected from three sides and blended by which way each face points |
| Cuboid (six sides) | Boxy parts | Each face takes the side it faces most; only corners blend |
| Follow the surface (unwrap) | Figures, organic shapes, curved panels | The surface is cut into charts that turn less than 55°, each flattened by least squares conformal maps, so squares stay square. Charts are slid into line so the pattern runs across the seams; the one seam that closes a loop goes round the back |
| Cylindrical around Z / X / Y | Knobs, handles, bottles | Wrapped round the axis like a label on a can, a whole number of repeats round |
| Cylindrical around any axis | Tilted handles, arms | As above, round an axis you aim |
| Outline around Z | Trays, rounded boxes | Follows the outline seen from above, keeping the repeat even round corners |
| Spherical | Balls and domes | Latitude and longitude, with the pole aimed any way |
| Planar from above / front / side | One flat face | Pressed straight through along an axis |
| Planar from any direction | A sloping face, a decal | Pressed through along an aim you set, like Blender's Project from View |

The aimed mappings show **aim turned** and **aim tilted** sliders and
**Point it: Up, Front, Right, At me**. **At me** aims along the way you are
looking at the model now, so you can turn the view until the face you care
about is square on and press it.

## How fine it is

The texture is pressed in as real triangles, and Amber puts them where
the pattern needs them. Each textured face is first split into even,
nearly equilateral triangles about a twelfth of a repeat across. Then every
triangle that the pattern bends across is split in four again, and again,
until no flat triangle misses the pattern by more than about a hundredth of
a millimetre, or the triangles are 0.02 mm across: the pixel of the finest
resin printers. Grooves, ridges and the edges of tiles come out crisp and
straight, while flat parts stay light. A picture is followed down to its
own pixels. A sheer step in a pattern, such as the rim of a scale, is
softened into a bevel a few hundredths of a millimetre wide, so it prints
clean rather than jagged. On a very big painted area the finest triangles
are made a little bigger to stay within about six million triangles.

The plate view presses the texture in away from the window and shows it as
soon as it is done, so a slider can be dragged without the window stalling.

## Painting it on

Use **Brush** to paint the texture where you want it, **Smart fill** to fill
a face up to its edges, or **Texture the whole model**. Shift-drag or
**Erase** takes it off. **Show the texture** turns the preview off while you
work on a big model; it still prints.

## From the command line

```
amber texture diamond plate with TK on every other diamond -o plate.png
amber texture "weathered oak bark" --ai --steps 4 --seed 7
```

Both write a 16-bit greyscale PNG you can add to the library. See
`amber --help` for every option.
