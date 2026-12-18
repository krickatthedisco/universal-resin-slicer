# Scanned textures

The Texture tool's Stone and Buildings shelves, Burlap on the Fabric shelf
and Pine bark on the Nature shelf are surfaces scanned from life by
[Poly Haven](https://polyhaven.com), who give every texture to everyone
under [CC0](https://creativecommons.org/publicdomain/zero/1.0/): no rights
reserved. Amber uses each one's height map (its displacement map, 1024
pixels across), shrunk to 512 pixels by averaging, most of its broad rise
and fall taken out so the fine relief prints, and its heights stretched to
the full range. `examples/stock_textures.rs` does that:

```
cargo run --release --example stock_textures -- <downloads> <out> [sheet.png]
```

| File | Poly Haven texture | Scanned by |
| --- | --- | --- |
| cobblestones.png | [Cobblestone Floor 001](https://polyhaven.com/a/cobblestone_floor_001) | Rob Tuytel |
| fan-cobbles.png | [Patterned Cobblestone](https://polyhaven.com/a/patterned_cobblestone) | Rob Tuytel |
| crazy-paving.png | [Slate Floor 02](https://polyhaven.com/a/slate_floor_02) | Dimitrios Savva |
| stone-setts.png | [Stone Floor](https://polyhaven.com/a/stone_floor) | Dimitrios Savva |
| stone-wall.png | [Japanese Stone Wall](https://polyhaven.com/a/japanese_stone_wall) | Rico Cilliers, Charlotte Baglioni, Dario Barresi |
| slate-wall.png | [Castle Wall Slates](https://polyhaven.com/a/castle_wall_slates) | Rob Tuytel |
| rock-ledges.png | [Dry Riverbed Rock](https://polyhaven.com/a/dry_riverbed_rock) | Amal Kumar |
| rubble-wall.png | [Medieval Blocks 02](https://polyhaven.com/a/medieval_blocks_02) | Rob Tuytel |
| cliff.png | [Cliff Side](https://polyhaven.com/a/cliff_side) | James Ray Cock, Jenelle van Heerden, Dario Barresi |
| gravel.png | [Rocky Gravel](https://polyhaven.com/a/rocky_gravel) | Dario Barresi, Dimitrios Savva |
| brick-wall.png | [Large Red Bricks](https://polyhaven.com/a/large_red_bricks) | Rob Tuytel |
| herringbone.png | [Herringbone Brick](https://polyhaven.com/a/herringbone_brick) | Rob Tuytel |
| roof-tiles.png | [Roof Tiles](https://polyhaven.com/a/roof_tiles) | Stephan Seeliger |
| roof-slates.png | [Roof Slates 02](https://polyhaven.com/a/roof_slates_02) | Rob Tuytel |
| thatch.png | [Thatch Roof Angled](https://polyhaven.com/a/thatch_roof_angled) | Rob Tuytel, Dimitrios Savva |
| rough-planks.png | [Raw Plank Wall](https://polyhaven.com/a/raw_plank_wall) | Dimitrios Savva |
| floorboards.png | [Wood Planks](https://polyhaven.com/a/wood_planks) | Amal Kumar |
| corrugated-iron.png | [Corrugated Iron](https://polyhaven.com/a/corrugated_iron) | Jenelle van Heerden, Dimitrios Savva |
| burlap.png | [Hessian 230](https://polyhaven.com/a/hessian_230) | colormass, Rico Cilliers |
| pine-bark.png | [Pine Bark](https://polyhaven.com/a/pine_bark) | Dimitrios Savva |
