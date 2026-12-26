# Cutting models

**Design → Cut** splits a model into pieces: to fit the printer, to print
each piece with fewer supports, or to paint the pieces apart and put them
together after. Pegs, pins or magnets line the pieces up again.

## Ways to cut

- **In two:** one plane at any angle. Drag the slider or click the model
  where the cut should go, tilt the plane about X and Y, or use **Level**,
  **Upright, across X** and **Upright, across Y**.
- **Round a limb:** takes off an arm, a tail or a head and leaves the rest of
  the model whole. See [below](#round-a-limb).
- **Grid:** planes square to X, Y and Z, into 1 to 12 even sections each
  way. **Stagger like bricks** moves every other layer's cuts half a piece
  along, so no seam runs straight through: stronger once glued.
- **Wedges:** planes through an upright axis, like slices of a cake: 2 to
  24 wedges, turned to start where you like, with the axis moved across the
  model if it should not be in the middle. An odd number of wedges takes
  no connectors.
- **To fit the printer:** as few cuts as it takes for every piece to fit
  the printer's build volume, with the room you ask for kept clear round
  each piece for supports and the plate's edge. Pieces may be turned to
  fit, and ones that do not fit on this plate go on new plates.

**Keep** both pieces or only one. **Lay pieces on their cut faces** puts
them cut face down, side by side, ready to print; a piece with pegs stays
as it is, so its pegs do not end up in the plate. On the many-piece cuts,
**Number the pieces** sinks each piece's number 0.6 mm into one of its cut
faces, clear of the connectors.

## Round a limb

**Find the limbs** puts a cut at each joint of a figure it can make out:
shoulders, hips and neck. Look them over, adjust or remove any, and cut them
all off at once. Loose clothes, capes and props can hide a joint or look like
one, so add those by hand.

There are three ways to put a cut down yourself:

- **Wrap:** click a limb where it should come off. The cut goes round it
  there, along the crease where it meets clothes or body if there is one.
- **Place nodes:** click all round the limb, then **Preview the cut** or
  press Enter.
- **Draw:** draw the line on the model. Turn it with the right button and
  draw on; preview when done, and any gap is closed for you.

However it was made, a cut has nodes to adjust:

- **Drag** a node to move it.
- **Click** the model to add one. A faint dot shows where it goes, and which
  nodes it goes between.
- **Right-click** a node to delete it, or press Delete for the one last used.
- **Drag beside the nodes** to turn the view.

Between nodes the cut keeps to creases. **Make flat** takes the nearest flat
cut instead, and **Space nodes evenly** tidies them.

A limb that touches the body again further along, like a hand on a hip, is
still joined after one cut. The panel says so: cut there too.

The peg shows inside the model as it will be cut, sized to the limb. Click
its blue dot for its handles:

- The **three circles** turn it round its middle. Hold Ctrl for steps of 15°.
- The **orange square** makes all of it bigger or smaller.
- The **white square** makes it longer or shorter.
- The **middle** slides it over the cut.

It stops where its socket would come through the skin. **Fit it to the limb**
starts it over. Undo takes back one change at a time, and after a cut brings
back the model with its nodes.

## Connectors

Pick a kind under **Connectors**:

- **Pegs:** a peg on one piece and a socket in the other. **Pegs on** says
  which piece gets them.
- **Pins:** a socket in each piece, and loose pins that print as models of
  their own beside the pieces. The **Metal rod** buttons set round,
  straight pins of 1.5, 2 or 3 mm, to cut from brass or steel rod or a
  paper clip instead of printing them, and turn off **Print the pins**:
  only the sockets are made, and the status line says how many pins to
  cut, and how long.
- **Magnets:** a pocket in each piece. Pick a size as magnets are sold,
  from 2 × 1 to 10 × 3 mm, or set your own width and height. Mark which way
  up the magnets pull before you glue them in.

Pegs and pins come in four designs:

| Design | What it does |
| --- | --- |
| Straight | The same width all along; grips by its sides. |
| Tapered | Narrows to its tip (**tip %** of its width at the root), so it slides home by itself. Best with glue. |
| Stepped | Three steps, each narrower: easy to start, then grips. |
| Snap | Split into four fingers with a lip that clicks into a groove and holds without glue. **click lip** sets how far the lip stands out: more clicks harder and holds tighter. For tough or flexible resin. |

and eight shapes: round, sphere, triangle, square, pentagon, hex, octagon and D (a
circle with one flat side, like a motor's shaft). One round connector lets
the pieces turn; any other shape, or two connectors, does not.

**across** is the connector's width, across the flats for a shape with
sides. **long** is how far a peg stands out, or the whole length of a pin,
half in each piece. A connector that would come out through the far side
of a thin piece is made shorter by itself, and the status line says so.

### Fit

| Setting | Usual | What it does |
| --- | --- | --- |
| room round the sides | 0.15 mm | Added all round each socket so the peg slides in. 0.1 to 0.2 mm suits most resins. |
| room at the end | 0.2 mm | How much deeper each socket goes than its peg, so the faces of the pieces meet before the peg touches the bottom. |
| chamfer | 0.2 mm | Bevels the mouth of each socket and the tip of each peg, so they find each other. |
| wall round sockets | 0.8 mm | The least model left round a socket. Connectors keep this far in from the edge of the cut. |

**Usual settings** puts this kind of connector's sizes and fit back as they
come. Resins shrink by different amounts, so for a part that matters, cut
a small test piece first and change the room round the sides to suit.

## Where the connectors go

- **Spread evenly:** as many as you ask for, 1 to 12, spread over the cut
  and kept clear of its edge.
- **Where I put them:** the panel shows the cut's outline, seen from the
  side the plane faces. Click inside it to add a connector (up to 64),
  drag one to move it, and right-click to take one away. Each is drawn
  numbered, in its own shape and size, and the view shows them on the
  plane as well.
  **Spread evenly again** starts over from the even spread; **Clear**
  takes them all away.

A connector too close to the edge of the cut, or where the model is too
thin for its socket, is left out. The status line then says how many of
them fit; smaller ones fit more.

On Grid, Wedges and To fit the printer, **on each cut** sets how many
connectors every cut face gets.

Cutting runs in the background, so a big model can be cut without the
window stopping. Undo puts the model back whole.
