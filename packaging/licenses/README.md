# License texts kept here

Some packages built into Amber are published without their license text.
`packaging/licenses.py` uses these files for them instead. Each is the
text from the package's own repository:

| File | Packages | From |
| --- | --- | --- |
| accesskit-LICENSE-MIT.txt | accesskit | github.com/AccessKit/accesskit, LICENSE-MIT |
| clipboard-win-LICENSE.txt | clipboard-win | github.com/DoumanAsh/clipboard-win, LICENSE |
| dashu-LICENSE-MIT.txt | dashu-base, dashu-ratio | github.com/cmpute/dashu, LICENSE-MIT |
| dispatch-LICENSE-MIT.txt | dispatch | No text anywhere: the MIT License with the author its Cargo.toml names |
| egui-LICENSE-MIT.txt | egui, eframe, ecolor, emath, epaint, epaint_default_fonts, egui-winit, egui-wgpu, egui_glow | github.com/emilk/egui, LICENSE-MIT |
| lyon-LICENSE-MIT.txt | lyon_geom, lyon_path, lyon_tessellation | github.com/nical/lyon, LICENSE-MIT |
| objc2-LICENSE-MIT.txt | objc2, objc-sys, objc2-encode, block2, dispatch2 and the objc2-* framework packages | github.com/madsmtm/objc2, LICENSE-MIT.txt |
| phosphor-icons-LICENSE.txt | the Phosphor icon font inside egui-phosphor | github.com/phosphor-icons/core, LICENSE |
| profiling-LICENSE-MIT.txt | profiling | github.com/aclysma/profiling, LICENSE-MIT |
| rusty_h264-LICENSE.txt | rusty_h264-common, rusty_h264-decoder | github.com/remade-with-rust/rusty_h264, LICENSE |

When a new package without a license file joins the build, the script
stops and names it. Add its project's text here and to `UPSTREAM` in the
script.
