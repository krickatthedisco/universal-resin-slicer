# Carrying cases

A carrying case is a block to print in soft TPU on a filament printer, with a
pocket shaped to each mini, like the plastic tray inside an action figure's
box. The **Design** tab's **Case** tool makes one round the minis on the
plate, and so does `amber case` on the command line.

## Making one

1. Put your minis on a plate and turn them the way they should sit in the
   case: standing, or lying with their best side up. Space them out as they
   should be in the case.
2. Open **Design → Case** and press **Make case**. It is made round every
   model on the plate, or round the picked ones only.
3. The picture shows the case from above: pockets in blue, deeper where
   darker, finger scoops round, and green dots where bumps hold the minis.
   Problems that would spoil the print show in red, advice in amber.
4. **Save case…** writes a 3MF or STL to slice for the filament printer,
   open side up. **View in 3D** puts the case on a plate of its own to look
   at from every side.

With **Live update** on, the case follows every change: move a mini, change a
setting, and it is made again, on its own plate too.

## The pockets

Each pocket follows its mini as seen from above and goes straight up to the
opening, so nothing that sticks out, such as a sword or a wing, can catch:
the mini drops in and lifts straight out. Under parts that hang over, the
block rises to hold them.

| Setting | What it does |
| --- | --- |
| Fit | How closely the pocket follows the mini. 100% hugs every detail. Lower settings bridge narrow gaps, such as between the legs, and take away thin posts under thin parts. 0% is a plain, rounded pocket with a nearly flat floor. |
| Clearance | The gap all round the mini. |
| Wall smoothing | Turns the side walls into flowing curves, which print cleaner in TPU. 0 follows every fold of the mini. The clearance is kept at any setting. |
| Floor smoothing | Rounds the floors and shelves inside. |
| Flare | Leans the walls outward toward the opening, so minis go in and out more easily. |
| Below the top | How deep the mini's highest point sits below the top of the block, so nothing sticks out. |

Nothing thinner than **Thinnest part** is left anywhere in the block, since
a filament printer would drop it or snap it off.

## Holding the minis

**Bumps** are small wedges on the pocket walls, placed just over the mini.
The soft TPU gives as the mini clicks past them, by exactly the **Click**
distance, and then they hold it until you pull it out. Their faces are
slanted both ways, so they never block it. Bumps go only over parts of the
mini at least as thick as **Keep off parts under**, so they stay off swords,
wings and capes, and they are spread round the pocket to hold from opposite
sides.

If the mini has a round or square base, **Round bases** says how closely the
pocket grips it: loose, snug, or tight enough to hold by rubbing.

**Finger scoops** beside each pocket let a finger in to lift the mini out.
They are placed next to its sturdiest part, away from thin parts, other
pockets and the edge of the block.

## The block

By default the block is as big as the pockets need, with **Side walls**,
**Between pockets** and **Floor** set in millimetres. It can also be an exact
size, or fit a box or drawer measured on the inside. Corners can be rounded
and edges chamfered.

Letters can be sunk into the front, and each pocket can carry its mini's
name. Magnet holes go in the top corners, for a lid. Holes from below save
TPU in the solid parts between pockets.

## Printing it

- Print it open side up, in TPU of 85A to 95A, with no supports.
- 2 to 3 walls and 10 to 20% infill leave the block soft; a solid block is
  stiffer, heavier and slower.
- For a looser or tighter hold, change **Click** by 0.1 mm at a time.
- A carrying case for painted minis wants a little more clearance, 0.6 to
  0.8 mm, so the walls never rub on the paint.

## Command line

```
amber case orc.stl knight.stl --lay -o squad.3mf --plan squad.png
amber case *.stl --preset display --fit 80 --label "Squad 1" --magnets
```

`--lay` lays each mini on its back with its front up, and the minis are
packed side by side. With `--keep-place`, they stay where their files put
them. `amber case --help` lists every option.
