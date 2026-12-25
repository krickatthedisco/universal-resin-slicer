# Working on Amber

Amber is a resin slicer in Rust: egui and eframe on glow, for Windows, macOS,
Linux and Android.

## Try changes in the real window

Do not drive the desktop's mouse. Build, then use `amber mcp` (tools
`amber_app_start`, `amber_app_do`, `amber_app_stop`) or pipe commands to
`amber --drive`. The window stays off the screen and leaves the person's
settings alone. See [docs/testing.md](docs/testing.md).

    cargo build --release
    printf 'click Scale\nlist\nshot scale.png\n' | target/release/amber --drive

Give every button, checkbox and field a name: that is how screen readers and
these tools find it.

## Check

    cargo fmt --check
    cargo test --release
    cargo run --release --example islands -- model.stl --orient

The last must report no islands for any support preset after a change to
supports.

## Where things are

- `src/app.rs`, `src/app/`: the window. `drive.rs` is the test driver and
  `touch.rs` the layout for phones.
- `src/scene.rs`, `src/scene/`: models, supports and undo.
- `src/supports/`: where tips go and how they reach the plate.
- `src/slice.rs` and the format modules beside it: layers and print files.
- `src/case.rs`, `src/litho/`: carrying cases and lithophanes.
- `src/cli.rs`, `src/mcp.rs`: the command line and the MCP server.

## House rules

- Amber is MIT. Take no code from GPL or AGPL slicers.
- Edge fins on dice are tuned by test prints. Leave them alone unless asked.
- Ask for files through `src/files.rs`, never `rfd` directly: Android cannot
  wait for a dialog.
- CHANGELOG.md has only features and fixes, a line or two each, with no test
  models, timings or internals.
