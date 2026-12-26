# Automatic supports

How **Generate supports** decides where tips go and how they reach the plate,
and how that is tested. The aim: one pass leaves no island, whatever the
preset, and puts nothing on a surface that needs no support.

## Where tips go

A resin print hangs from the plate, so every layer must be joined to the
layer below it. Three things need a tip.

**Islands.** A piece of a layer that nothing on the layer below holds starts
in mid-air: it cures on the film instead of on the print. Amber finds them
the way the slicer does. The slicer cuts each layer's outline on the plane
through the middle of the layer, so Amber sweeps the model's surface upward
one layer at a time: the corners below each plane join along the edges
between them, and a group of corners that is new on a layer, joined to
nothing from an earlier one, starts a piece in mid-air when the model lies
above it. The floor of a pit in an upper surface lies on the model, so it
is no island. A bump shallower than a layer joins its neighbours on the
layer it shows on and needs nothing; anything deeper gets a tip, however
small. Thinner layers therefore find more islands, and Amber uses the
print's own layer height.

Then Amber slices the model alone, at the printer's own pixel size and
layer height, and puts a tip under any island the slicer still finds that
no tip holds: a thin point or a flaw in the mesh can show on one layer and
not on the one below without being a low point of the surface. The result
is kept until the model moves or the printer or layers change.

**Ridges.** A downward edge that runs nearly level, like a keel, grows
sideways on every layer, so it gets tips along its length.

**Overhangs.** Faces flatter than the preset's overhang angle get tips
spaced across them, closest on the flattest faces and along the edges where
peeling curls them first. Near a rim that rests on the model below, such as
the wall under a shelf or the sides of a slot, the resin bridges the gap
and no tip is needed. An overhang with the model less than 5 mm below it,
such as the roof of a pocket in a lattice or a crease in sculpted skin, is
bridged from its sides too: it gets no tip, which would stand on the
model's own surface and scar it. Islands always keep their tips.

A model with holes, or with faces turned against their neighbours, is
mended first, as Repair does, unless it is painted: the slicer fills such a
model wrongly, and pieces that vanish from some layers leave islands that no
support can hold.

## How tips reach the plate

Each tip leaves the model along its surface normal, leaning no more than
the tip angle, and ends in a knee. From the highest knee down, a knee joins
a nearby trunk, merges with a neighbour into a branch that both share, drops
straight to the plate, steps aside to a clear column, or, when supports may
stand on the model, comes down on it. Every piece keeps the clearance from
the model and leans no further than the branch angle, so it prints on the
layers below it. In **Pillars** mode every tip has its own trunk.

A tip that holds an island is never moved or dropped. Where the usual tip
finds no room, between lattice strands or under a fringe of points, a finer
one goes in, and failing that a strut to the model below, however short.
Any other tip whose trunk finds no room to stand, in a gap a couple of
millimetres tall such as a jaw over a jaw, gets a strut to the model below
it as well.
A trunk that comes down on the model stands on a tip turned over: the
same contact and neck as a tip at the top, leaving the face along its
normal and leaning no more than the tip angle. A short taper stands
straight on the neck's knee and widens to the trunk, so the pieces meet
face to face with no ball between them. The trunk ends as low as keeps
every piece but the contact clear of the model: beside a bump or in a
crease it ends higher, on a longer taper that stays thin where the model
is near. A trunk that cannot come straight down clear of the model comes
down at a slant instead, its branch ending at the knee of the tip it
stands on.

A strut from the model to the model comes down at its lean to just above
its landing and stands on an upright foot, so no rim of it hangs in the
air beside the landing. A short strut has room for only a low foot, so
the low edge of its end can reach below the landing: it lands only where
the model under the landing is at least that thick, and goes through a
thinner sheet, such as a crease or a sculpt's loose skin, to the floor
under it. A strut too short for a neck and a branch is one post from the
tip to its foot, and its tip is set along the post, so the contact's rim
does not hang out under the post's low side.

## Contacts

A support snaps off where it is thinnest. With **Ball contact**, on in
every preset, each tip ends in a ball half again as wide as the neck that
leaves it. The ball sinks into the face only as deep as the contact depth
allows, and never past seven tenths of its radius, so its widest ring
stays outside the face. The neck, where it comes out of the ball, is then
the thinnest place between the model and the support, and it is outside
the model: the support breaks there and leaves the ball's cap on the
face, a small nub to sand flush. A cone contact, with the ball off, is
thinnest at the face itself and snaps there. It leaves a flatter mark,
but it can pull a small crater out of the face.

Each ball is fitted to the room it has, so it touches the model at its
own contact only and never prints a speck in mid-air:

- Where the model comes near in front of the face, a thin sheet under a
  ceiling or the far side of a narrow gap, the ball is smaller. Where not
  even a ball as wide as the neck fits, as in a gap a quarter of a
  millimetre tall, the contact is a cone.
- A ball hanging from a leaning tip puts its lowest point off to one
  side of the neck. Past about 35 degrees of lean it is made smaller, so
  that point stays over the neck.
- A ball under a foot must rest on the model. Where the face falls away
  under it, it is smaller or a cone.

The feet that stand on the model have the same contact as the tips at
the top. A contact sinks into the model only as deep as the model is
thick there.

Round parts are drawn finely: a ball's edges, and a round shaft's, stay
within 5 µm of the true round shape, a quarter of a 20 µm pixel. Pillars
keep the section the preset gives them, a hexagon, which is stiffer than
a round pillar as wide across the flats.

## Fins

A fin is one thin wall under an edge instead of a row of tips. It tapers to
a fraction of a millimetre where it touches, and peels off in a strip.

- **Edge supports** finds every sharp lower edge by itself. It is made for
  dice and other shapes with flat faces and straight edges. On a figure it
  finds little and takes long, and the panel says so.
- **Edit by hand › Fin** stands one just where it is wanted, such as under a
  wing, a blade or the hem of a cape. Click along the edge, point by point.
  Clicks near a lower edge take the edge, and the wall follows it between
  them; any other line is held where it was drawn. Right-click or Esc
  finishes. No other support changes. The eraser takes away part of a fin,
  and a right-click on one removes it.

## Tall pillars

A thin pillar standing tall on its own sways under the peel and snaps. One
taller than **Longest lone pillar** is braced into a group of at least
**Pillars per group** that brace each other diagonally all the way up, as a
triangular tower. Where too few pillars stand within the brace reach, posts
are added beside it: they stand on the plate, clear of the model, and carry
nothing but the braces. The tower is wider for a taller pillar.

| Preset | Longest lone pillar | Pillars per group |
| --- | --- | --- |
| Light | 8.5 mm | 3 |
| Medium | 10.5 mm | 3 |
| Heavy | 13.5 mm | 3 |
| Hairpin | 5 mm | 3 |

That is ten times the trunk's width; a style saved before these settings
existed takes the same.

A group of one lets every pillar stand alone. Turning off diagonal braces
turns off the groups too.

## How it is tested

`cargo run --release --example islands -- model.stl --orient` turns the
model the way auto orient does, places supports once with every preset as
trees and as pillars, slices it at the UniFormation GK3 Ultra's 20 × 26 µm
pixels and 0.05 mm layers, and prints the tips, the tips with no way down,
the short supports standing on the model, and every island the slice still
finds. Options choose the printer, layer, presets, modes and more;
`--save FILE` writes the model as it stands on the plate, turned and
repaired, so a case can be looked at again without `--orient`.

The unit tests check that a point hanging under a slab is an island while a
bump shallower than a layer and the floor of a pit are not, that an island
tip in a gap too narrow for a tree gets a strut, that a short strut goes
through a sheet its end would hang under, that a tall lone pillar
gets two posts braced to it on every side, and that a ball, a ring, a lying
cylinder and a bridge sliced with every preset in both modes leave no
island. They also check that a trunk on the model stands on a tip turned
over with no ball wider than a tip's knee, that on a slope that tip meets
the face square on, that a trunk beside a post on the model keeps clear of
it, corners and all, and that every preset's ball contact is thinnest
outside the face, round to a quarter of a pixel, and fitted to the room
in front of its face, over a step's edge and under a leaning tip.
