# Lithophanes

A lithophane is a picture made in translucent resin: thick where the picture
is dark and thin where it is light, so it shows when a light shines through
it. The **Design** tab's **Lithophane** tool makes them, and so does
`amber lithophane` on the command line.

## Shapes

| Shape | What it is |
| --- | --- |
| Flat | A plate in any of eight outlines: rectangle (corners rounded if you like), oval or circle, heart, hexagon, octagon, star, arch and diamond. It stands on a foot, or hangs from a hole or a loop. |
| Curved | A plate bent round, picture outside, so it stands by itself. |
| Cylinder | A round lamp with the picture all the way round. |
| Lampshade | A cone, wider at one end, over a light or hanging from a lamp socket. |
| Prism | A lamp of 3 to 12 flat sides, with a picture on each side or one picture all the way round. |
| Cube | A box of four pictures, any width and depth, with a lid if you like. The lid can carry a picture of its own. |
| Globe | A ball lit from inside: a moon, a world map, or a picture round the middle. |

Every size is set in millimetres: a plate's width and height, a cylinder's
diameter, each end of a lampshade, the number and width of a prism's sides,
a cube's width and depth, and a globe's diameter and opening. The height can
follow the picture, so it keeps its shape. **Start from** offers ten
ready-made designs: a photo on a foot, a window picture, a round ornament, a
heart, a curved desk photo, a tea light lamp, a hexagon night light, a
picture box, a pendant lampshade and a moon lamp. A design changes the shape,
size and fitting, and keeps your thickness and picture settings.

## Light fittings

A lamp holds its light at the end it stands on:

- **Open:** it stands over a light.
- **Light base:** a base with a pocket for a tea light (38 × 16 mm), a puck
  light (about 70 × 20 mm) or a light of your own size, with room round it,
  a height of its own and a rim past the lamp.
- **Lamp socket:** a ring that goes over a lamp holder and is held there by
  the holder's shade ring, joined to the wall by spokes that let the heat
  out, or a solid plate. The holes for E12 (28 mm), E14 (29 mm), E26
  (39 mm), E27 (41 mm), B22 (29 mm) and a harp's finial (7.5 mm) are built
  in, and any other hole can be typed in. Holders differ between makers, so
  measure yours.
- **Hangs from the socket:** a pendant. It prints upside down, socket end on
  the plate, and its pictures are turned to match.
- **Notch for a cord:** a notch at the back of the fitting end for a cable or a
  switch.

A globe takes the same fittings under its opening, and a vent hole, a closed
top or a hanging loop at the top.

## Thickness and the picture

- **Thinnest** is where the picture is white, **thickest** where it is
  black. 0.8 and 3 mm suit white resin; gray or tinted resin wants less.
  Under 0.6 mm breaks easily.
- **Detail** is the distance between samples of the picture. 0.2 mm keeps a
  photo sharp. Very big lithophanes sample a little more coarsely so they
  stay quick to slice; finer than the picture's own pixels adds nothing.
- **Negative** makes it thick where the picture is light.
- The relief faces the light and the outside is smooth, unless **Relief on
  the outside** is on.
- **Picture** sets brightness, contrast, gamma, a stretch to black and
  white, mirror and quarter turns. A picture of another shape than its
  space fills it (cutting off the edges), fits inside it (with blank
  edges) or stretches. A lamp or globe can repeat the picture round it.
- The **frame** of a plate, or the rims of a lamp, is flat, raised, rounded
  or beveled, as wide and thick as you set.

## How it prints

Everything comes out standing the way resin prints it best:

- Plates stand upright on the bottom of their frame. Each layer is a thin
  strip, so the peel is gentle and nothing needs supports, and the shading
  is drawn at the screen's pixel size rather than in layer steps.
- Lamps stand on their fitting end with their walls upright. A lampshade's
  wall keeps its thickness square to its face, and its rims are flat.
- Globes stand on their opening, on a flat ring.

Print in white or natural resin. The notes under the preview say when a
wall leans more than 35° from upright, when a light is wider than the lamp,
when a socket hole is too wide for its ring, and when a closed globe would
make a sealed hollow that pulls on each layer.

## The preview and the plate

The panel shows the lithophane lit from behind as the settings change, with
a lamp unrolled flat, and gives its size as it prints. **Add lithophane**
makes it at full detail in the background and puts it on the plate, where
it shows in the round. While it is there and unchanged, changes in the panel
make it again in place, keeping where it stands and how it is turned; undo
puts back the one before. A model changed by hand is left alone.

A picture dropped on the window, or opened with Amber from a file manager
or the command line (`amber photo.jpg`), opens the tool with it. A prism or
cube can take a picture for each side at once.

## Command line

```text
amber lithophane photo.jpg                              # a 100 mm plate
amber lithophane photo.jpg --preset photo --width 150   # on a foot
amber lithophane heart.jpg --outline heart --hanger loop --frame-style rounded
amber lithophane pano.jpg --shape cylinder --diameter 80 --light tealight
amber lithophane a.jpg b.jpg c.jpg d.jpg --shape cube --cube 90x90 --lid
amber lithophane moon.jpg --preset moon --diameter 150 --preview moon.png
amber lithophane shade.jpg --preset pendant --socket e26
```

It writes an STL beside the first picture, with `-lithophane` added to its
name, and a cube's lid with `-lid` added. `amber lithophane --help` lists
every option.
