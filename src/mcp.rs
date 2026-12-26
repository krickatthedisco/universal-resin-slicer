//! Built-in Model Context Protocol (MCP) JSON-RPC 2.0 stdio server (`amber mcp`).
//!
//! Lets any MCP-compatible client or AI assistant drive Amber headlessly on
//! Windows, macOS, or Linux: list printers and resins, inspect and repair 3D
//! meshes, run full slicing workflows (orient, hollow, auto-drain, vent cups,
//! auto-supports, continuous edge fins, raft, export), and run hardware-safety
//! verification on exported print files. It can also work the window itself,
//! off the screen, to try out the interface (see `app::drive`).

use crate::catalog;
use crate::cli;
use crate::mesh;
use crate::open;
use crate::printer::Machine;
use crate::resins;
use crate::verify;
use anyhow::Result;
use serde_json::{Value, json};
use std::io::{self, BufRead, Write};
use std::path::Path;

const PROTOCOL_VERSION: &str = "2024-11-05";

/// Run the MCP server over stdin/stdout until EOF.
pub fn serve_stdio() -> Result<()> {
    let mut stdin = io::stdin().lock();
    let stdout = io::stdout();
    let mut out = io::BufWriter::new(stdout.lock());

    while let Some(line) = next_line(&mut stdin, MOST_LINE)? {
        if let Some(resp) = answer(&line) {
            writeln!(out, "{resp}")?;
            out.flush()?;
        }
    }
    Ok(())
}

/// The longest request read. They hold paths and commands, not files.
const MOST_LINE: usize = 16 << 20;

/// The next line, or `None` at the end. One longer than `most` is read past
/// and comes back empty of all but its start, which is no request.
fn next_line(from: &mut impl BufRead, most: usize) -> io::Result<Option<Vec<u8>>> {
    let mut line = Vec::new();
    if io::Read::take(&mut *from, most as u64).read_until(b'\n', &mut line)? == 0 {
        return Ok(None);
    }
    if line.len() >= most && !line.ends_with(b"\n") {
        line.truncate(64);
        loop {
            let held = from.fill_buf()?;
            let end = held.iter().position(|&b| b == b'\n');
            let used = end.map_or(held.len(), |at| at + 1);
            from.consume(used);
            if end.is_some() || used == 0 {
                break;
            }
        }
    }
    Ok(Some(line))
}

/// What to say to one line: nothing to an empty one or a notification.
fn answer(line: &[u8]) -> Option<Value> {
    let line = line.trim_ascii();
    if line.is_empty() {
        return None;
    }
    let refuse = |code: i32, message: String| {
        Some(json!({
            "jsonrpc": "2.0",
            "id": Value::Null,
            "error": { "code": code, "message": message }
        }))
    };
    match serde_json::from_slice::<Value>(line) {
        Ok(Value::Array(_)) => refuse(-32600, "Send one request at a time, not a batch".into()),
        Ok(req) => handle_request(&req),
        Err(e) => refuse(-32700, format!("Parse error: {e}")),
    }
}

/// Dispatch one MCP JSON-RPC 2.0 request object. Returns `None` for notifications.
pub fn handle_request(req: &Value) -> Option<Value> {
    let id = req.get("id").cloned();
    let method = req.get("method").and_then(|m| m.as_str()).unwrap_or("");
    let params = req.get("params").cloned().unwrap_or(Value::Null);

    // Notifications (no id) get no response.
    if id.is_none() || method.starts_with("notifications/") {
        return None;
    }
    let id = id.unwrap_or(Value::Null);

    let result = match method {
        "initialize" => Ok(json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {
                "tools": { "listChanged": false }
            },
            "serverInfo": {
                "name": "amber-slicer",
                "version": crate::VERSION
            }
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tool_definitions() })),
        "tools/call" => {
            let name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            match call_tool(name, &args) {
                Ok(mut payload) => {
                    // A picture goes beside the text, not in it.
                    let picture = payload.as_object_mut().and_then(|p| p.remove(PICTURE));
                    let mut content = vec![json!({
                        "type": "text",
                        "text": serde_json::to_string_pretty(&payload).unwrap_or_default()
                    })];
                    if let Some(data) = picture {
                        content.push(
                            json!({ "type": "image", "data": data, "mimeType": "image/png" }),
                        );
                    }
                    Ok(json!({ "content": content, "isError": false }))
                }
                Err(msg) => Ok(json!({
                    "content": [{
                        "type": "text",
                        "text": msg
                    }],
                    "isError": true
                })),
            }
        }
        _ => Err((-32601, format!("Method not found: {method}"))),
    };

    Some(match result {
        Ok(res) => json!({ "jsonrpc": "2.0", "id": id, "result": res }),
        Err((code, message)) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": code, "message": message }
        }),
    })
}

/// Where a tool's answer holds a picture, as base64.
const PICTURE: &str = "picture_png";

/// The window being worked, if one is open.
#[cfg(not(target_os = "android"))]
static WINDOW: std::sync::Mutex<Option<Window>> = std::sync::Mutex::new(None);

#[cfg(not(target_os = "android"))]
struct Window {
    process: std::process::Child,
    say: Option<std::process::ChildStdin>,
    hear: io::BufReader<std::process::ChildStdout>,
}

#[cfg(not(target_os = "android"))]
impl Window {
    fn open(touch: bool) -> Result<Self> {
        use std::process::{Command, Stdio};
        let mut command = Command::new(std::env::current_exe()?);
        command
            .arg("--drive")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if touch {
            command.env("AMBER_TOUCH", "1");
        }
        let mut process = command.spawn()?;
        let say = process.stdin.take();
        let hear = process
            .stdout
            .take()
            .ok_or_else(|| anyhow::anyhow!("no way to hear Amber"))?;
        Ok(Self {
            process,
            say,
            hear: io::BufReader::new(hear),
        })
    }

    /// One command, and what came of it.
    fn tell(&mut self, command: &str) -> Result<Value> {
        let say = self
            .say
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("Amber is closing"))?;
        // A command is one line, whatever it holds.
        writeln!(say, "{}", command.replace(['\r', '\n'], " "))?;
        say.flush()?;
        let mut line = String::new();
        anyhow::ensure!(self.hear.read_line(&mut line)? > 0, "Amber has closed");
        Ok(serde_json::from_str(&line)?)
    }
}

#[cfg(not(target_os = "android"))]
impl Drop for Window {
    fn drop(&mut self) {
        // With nobody to ask it for anything, it closes by itself. One that
        // hangs is ended, or whoever runs this would hang with it.
        self.say = None;
        let end = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while matches!(self.process.try_wait(), Ok(None)) {
            if std::time::Instant::now() >= end {
                let _ = self.process.kill();
                let _ = self.process.wait();
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
}

#[cfg(target_os = "android")]
fn work_window(_: &str, _: &Value) -> std::result::Result<Value, String> {
    Err("not on Android".into())
}

#[cfg(not(target_os = "android"))]
fn work_window(name: &str, args: &Value) -> std::result::Result<Value, String> {
    let mut window = WINDOW.lock().map_err(|_| "the window is in a bad way")?;
    if name == "amber_app_stop" {
        return Ok(json!({ "closed": window.take().is_some() }));
    }
    let mut commands: Vec<String> = Vec::new();
    let texts = |key: &str| -> Vec<String> {
        let list = args.get(key).and_then(|v| v.as_array());
        let texts = list.into_iter().flatten().filter_map(|v| v.as_str());
        texts.map(str::to_owned).collect()
    };
    if name == "amber_app_start" {
        *window = None;
        let touch = args.get("touch").and_then(|v| v.as_bool()).unwrap_or(false);
        *window = Some(Window::open(touch).map_err(|e| format!("{e:#}"))?);
        commands.push("wait 0.5".into());
        commands.extend(texts("files").iter().map(|f| format!("open {f}")));
    } else {
        commands.extend(texts("commands"));
    }
    let Some(app) = window.as_mut() else {
        return Err("no window is open · call amber_app_start first".into());
    };
    // Up to the first that fails: the rest were meant for what it would do.
    let mut answers = Vec::new();
    let mut failed = false;
    for command in &commands {
        let answer = match app.tell(command) {
            Ok(answer) => answer,
            Err(e) => {
                *window = None;
                return Err(format!("{command}: {e:#}"));
            }
        };
        failed = answer["ok"] != json!(true);
        answers.push(json!({ "command": command, "answer": answer }));
        if failed {
            break;
        }
    }
    let mut result = json!({ "ok": !failed, "answers": answers });
    let wanted = args.get("screenshot").and_then(|v| v.as_bool());
    if wanted.unwrap_or(true)
        && let Some(app) = window.as_mut()
    {
        let name = format!("amber-shot-{}.png", crate::remote::random_hex(8));
        let path = std::env::temp_dir().join(name);
        let area: Vec<String> = args
            .get("area")
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_f64())
            .map(|v| v.to_string())
            .collect();
        let command = format!("shot {} {}", path.display(), area.join(" "));
        let shot = app.tell(command.trim());
        let png = std::fs::read(&path);
        let _ = std::fs::remove_file(&path);
        let shot = shot.map_err(|e| format!("{e:#}"))?;
        if let Ok(png) = png {
            result[PICTURE] = crate::remote::base64(&png).into();
        } else {
            result["screenshot_error"] = shot["error"].clone();
        }
    }
    Ok(result)
}

fn tool_definitions() -> Value {
    json!([
        {
            "name": "amber_app_start",
            "description": "Open Amber's real window off the screen to try out or test its interface. It never touches the person's screen, mouse, clipboard or settings. Returns a screenshot. A window already open this way is closed first.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "files": { "type": "array", "items": { "type": "string" }, "description": "Models, plates or print files to open, as absolute paths." },
                    "touch": { "type": "boolean", "description": "Use the layout for touch screens (default false)." },
                    "screenshot": { "type": "boolean", "description": "Return a picture of the window (default true)." }
                }
            }
        },
        {
            "name": "amber_app_do",
            "description": format!("Work the window opened by amber_app_start, as a person would with mouse and keyboard. Commands run in order, each once Amber has finished the one before, and stop at the first that fails. Returns each one's answer and a screenshot, a pixel a point.\n\nCommands:\n{}", crate::app::DRIVE_HELP),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "commands": { "type": "array", "items": { "type": "string" }, "description": "For example: [\"click Scale\", \"fill X > 1 = 150\", \"list mm\"]." },
                    "screenshot": { "type": "boolean", "description": "Return a picture of the window afterwards (default true)." },
                    "area": { "type": "array", "items": { "type": "number" }, "description": "Only this part of the window in the picture: x, y, width, height in points." }
                },
                "required": ["commands"]
            }
        },
        {
            "name": "amber_app_stop",
            "description": "Close the window opened by amber_app_start. Its settings and unsaved work are thrown away.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "amber_list_printers",
            "description": "List supported resin 3D printers from Amber's catalog, optionally filtered by keyword (e.g. 'gk3', 'saturn', 'photon').",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Optional case-insensitive filter." },
                    "limit": { "type": "integer", "description": "Maximum results to return (default 25)." }
                }
            }
        },
        {
            "name": "amber_list_resins",
            "description": "List resin presets known to Amber, optionally filtered by keyword.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Optional case-insensitive filter." },
                    "limit": { "type": "integer", "description": "Maximum results to return (default 25)." }
                }
            }
        },
        {
            "name": "amber_check_model",
            "description": "Inspect a 3D mesh file (STL, OBJ, 3MF, PLY) for triangle count, dimensions, open edges, and manifold health.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Absolute path to the 3D model file." }
                },
                "required": ["path"]
            }
        },
        {
            "name": "amber_repair_model",
            "description": "Repair a non-manifold or broken 3D mesh and save the repaired mesh to disk, at any path the user can write to. A file already there is kept unless overwrite is true.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "input": { "type": "string", "description": "Path to input STL/OBJ/3MF/PLY." },
                    "output": { "type": "string", "description": "Path to write repaired STL." },
                    "overwrite": { "type": "boolean", "description": "Replace the output file if there is one (default false)." }
                },
                "required": ["input", "output"]
            }
        },
        {
            "name": "amber_slice_workflow",
            "description": "Run a full end-to-end resin slicing workflow (orient, hollow + auto-drain, vent suction cups, auto-supports, continuous edge fins, raft, slice, export, and hardware-safety verification). Writes to any path the user can write to; a file already there is kept unless overwrite is true.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "models": { "type": "array", "items": { "type": "string" }, "description": "Input model file paths." },
                    "output": { "type": "string", "description": "Output sliced file path (.ctb, .goo, .jxs, .sl1, .pm3m, etc.)." },
                    "printer": { "type": "string", "description": "Printer profile ID (e.g. 'uniformation-gk3-ultra')." },
                    "resin": { "type": "string", "description": "Optional resin name or ID." },
                    "format": { "type": "string", "description": "Optional explicit format override." },
                    "layer_mm": { "type": "number", "description": "Layer height in mm (e.g. 0.05)." },
                    "orient": { "type": "boolean", "description": "Auto-orient models before supporting." },
                    "hollow_mm": { "type": "number", "description": "Hollow wall thickness in mm (auto-drains lowest points)." },
                    "infill": { "type": "string", "description": "Hollow infill: 'pillars' or 'lattice'." },
                    "vent_cups": { "type": "boolean", "description": "Automatically vent suction cups and re-slice." },
                    "supports": { "type": "string", "description": "Support preset: none, light, medium, heavy, hairpin." },
                    "edge_fins": { "type": "boolean", "description": "Enable continuous thin-fin edge supports with bottom vents. For dice and other shapes with flat faces; leave off for figures and other detailed models." },
                    "raft": { "type": "string", "description": "Raft kind: none, skate, solid, grid." },
                    "verify": { "type": "boolean", "description": "Re-parse and hardware-verify the output file (default true)." },
                    "overwrite": { "type": "boolean", "description": "Replace the output file if there is one (default false)." }
                },
                "required": ["models", "output"]
            }
        },
        {
            "name": "amber_inspect_file",
            "description": "Open any exported resin print file (.ctb, .goo, .jxs, .sl1, .pwmb, etc.) and return its header, layer count, resin usage, and estimated print time.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Path to sliced print file." }
                },
                "required": ["path"]
            }
        },
        {
            "name": "amber_verify_file",
            "description": "Run Amber's hardware-safety and format-integrity verifier on a sliced print file to catch bad headers, corrupt RLE streams, Z-limit crashes, or unsafe speeds.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Path to sliced print file." },
                    "printer": { "type": "string", "description": "Optional target printer ID to check resolution and build volume match." }
                },
                "required": ["path"]
            }
        }
    ])
}

/// Whether a tool may write `output`: not over a file that is there, unless
/// told to.
fn may_write(output: &str, args: &Value) -> std::result::Result<(), String> {
    let told = args.get("overwrite").and_then(Value::as_bool) == Some(true);
    if !told && Path::new(output).exists() {
        return Err(format!(
            "{output} is there already · choose another name, or pass overwrite: true"
        ));
    }
    Ok(())
}

fn call_tool(name: &str, args: &Value) -> std::result::Result<Value, String> {
    match name {
        "amber_app_start" | "amber_app_do" | "amber_app_stop" => work_window(name, args),
        "amber_list_printers" => {
            let query = args
                .get("query")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(25) as usize;
            let list: Vec<Value> = catalog::all()
                .into_iter()
                .filter(|p| {
                    query.is_empty()
                        || p.id.to_ascii_lowercase().contains(&query)
                        || p.name.to_ascii_lowercase().contains(&query)
                        || p.vendor.to_ascii_lowercase().contains(&query)
                })
                .take(limit)
                .map(|p| {
                    json!({
                        "id": p.id,
                        "name": p.name,
                        "vendor": p.vendor,
                        "res_x": p.res_x,
                        "res_y": p.res_y,
                        "size_mm": [p.size_x, p.size_y, p.size_z],
                        "extension": p.printer_extension,
                        "format": p.format_name
                    })
                })
                .collect();
            Ok(json!({ "count": list.len(), "printers": list }))
        }
        "amber_list_resins" => {
            let query = args
                .get("query")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(25) as usize;
            let list: Vec<Value> = resins::RESINS
                .iter()
                .filter(|r| {
                    query.is_empty()
                        || r.name.to_ascii_lowercase().contains(&query)
                        || r.vendor.to_ascii_lowercase().contains(&query)
                })
                .take(limit)
                .map(|r| {
                    json!({
                        "vendor": r.vendor,
                        "name": r.name,
                        "density_g_ml": r.density_g_ml
                    })
                })
                .collect();
            Ok(json!({ "count": list.len(), "resins": list }))
        }
        "amber_check_model" => {
            let path = args
                .get("path")
                .and_then(|v| v.as_str())
                .ok_or("missing required argument: path")?;
            let m = mesh::load_mesh(Path::new(path)).map_err(|e| format!("{e:#}"))?;
            let health = m.health();
            let (min, max) = m.bounds().unwrap_or(([0.0; 3], [0.0; 3]));
            Ok(json!({
                "path": path,
                "vertices": m.vertices.len(),
                "triangles": m.triangle_count(),
                "size_mm": [max[0] - min[0], max[1] - min[1], max[2] - min[2]],
                "bounds_min": min,
                "bounds_max": max,
                "watertight": health.open_edges == 0 && health.nonmanifold_edges == 0,
                "open_edges": health.open_edges,
                "nonmanifold_edges": health.nonmanifold_edges,
                "shells": health.shells
            }))
        }
        "amber_repair_model" => {
            let input = args
                .get("input")
                .and_then(|v| v.as_str())
                .ok_or("missing required argument: input")?;
            let output = args
                .get("output")
                .and_then(|v| v.as_str())
                .ok_or("missing required argument: output")?;
            may_write(output, args)?;
            let mut m = mesh::load_mesh(Path::new(input)).map_err(|e| format!("{e:#}"))?;
            let health = m.repair();
            mesh::save_mesh(&m, Path::new(output)).map_err(|e| format!("{e:#}"))?;
            Ok(json!({
                "input": input,
                "output": output,
                "triangles": m.triangle_count(),
                "open_edges": health.open_edges,
                "nonmanifold_edges": health.nonmanifold_edges,
                "watertight": health.open_edges == 0 && health.nonmanifold_edges == 0
            }))
        }
        "amber_slice_workflow" => {
            let models = args
                .get("models")
                .and_then(|v| v.as_array())
                .ok_or("missing required argument: models")?;
            if models.is_empty() {
                return Err("models array must not be empty".into());
            }
            let output = args
                .get("output")
                .and_then(|v| v.as_str())
                .ok_or("missing required argument: output")?;
            may_write(output, args)?;
            let mut cli_args: Vec<String> = Vec::new();
            for m in models {
                if let Some(s) = m.as_str() {
                    cli_args.push(s.to_string());
                }
            }
            cli_args.push("-o".into());
            cli_args.push(output.to_string());

            let printer_id = args.get("printer").and_then(|v| v.as_str());
            if let Some(p) = printer_id {
                cli_args.push("--printer".into());
                cli_args.push(p.to_string());
            }
            if let Some(r) = args.get("resin").and_then(|v| v.as_str()) {
                cli_args.push("--resin".into());
                cli_args.push(r.to_string());
            }
            if let Some(f) = args.get("format").and_then(|v| v.as_str()) {
                cli_args.push("--format".into());
                cli_args.push(f.to_string());
            }
            if let Some(l) = args.get("layer_mm").and_then(|v| v.as_f64()) {
                cli_args.push("--layer".into());
                cli_args.push(format!("{l}"));
            }
            if args
                .get("orient")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
            {
                cli_args.push("--orient".into());
            }
            if let Some(h) = args.get("hollow_mm").and_then(|v| v.as_f64()) {
                cli_args.push("--hollow".into());
                cli_args.push(format!("{h}"));
            }
            if let Some(inf) = args.get("infill").and_then(|v| v.as_str()) {
                cli_args.push("--infill".into());
                cli_args.push(inf.to_string());
            }
            if args
                .get("vent_cups")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
            {
                cli_args.push("--vent-cups".into());
            }
            if let Some(sup) = args.get("supports").and_then(|v| v.as_str()) {
                cli_args.push("--supports".into());
                cli_args.push(sup.to_string());
            }
            if args
                .get("edge_fins")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
            {
                cli_args.push("--edge-fins".into());
            }
            if let Some(raft) = args.get("raft").and_then(|v| v.as_str()) {
                cli_args.push("--raft".into());
                cli_args.push(raft.to_string());
            }

            cli::run(&cli_args).map_err(|e| format!("{e:#}"))?;

            let do_verify = args.get("verify").and_then(|v| v.as_bool()).unwrap_or(true);
            if do_verify && open::can_open(Path::new(output)) {
                let expected = printer_id
                    .and_then(catalog::find)
                    .map(Machine::from_profile);
                let report = verify::verify_file(Path::new(output), expected);
                Ok(json!({
                    "sliced": true,
                    "output": output,
                    "verification": report
                }))
            } else {
                Ok(json!({
                    "sliced": true,
                    "output": output
                }))
            }
        }
        "amber_inspect_file" => {
            let path = args
                .get("path")
                .and_then(|v| v.as_str())
                .ok_or("missing required argument: path")?;
            let pf = open::open(Path::new(path)).map_err(|e| format!("{e:#}"))?;
            Ok(json!({
                "path": path,
                "format": pf.format.label(),
                "kind": pf.kind,
                "printer": pf.printer,
                "res_x": pf.slice.width,
                "res_y": pf.slice.height,
                "size_mm": pf.size_mm,
                "layers": pf.slice.layers.len(),
                "cured_ml": pf.slice.cured_ml,
                "seconds": pf.slice.seconds,
                "exposure_s": pf.settings.exposure_s,
                "bottom_exposure_s": pf.settings.bottom_exposure_s,
                "lift_mm": pf.settings.lift_mm,
                "lift_speed": pf.settings.lift_speed,
                "retract_speed": pf.settings.retract_speed
            }))
        }
        "amber_verify_file" => {
            let path = args
                .get("path")
                .and_then(|v| v.as_str())
                .ok_or("missing required argument: path")?;
            let expected = args
                .get("printer")
                .and_then(|v| v.as_str())
                .and_then(catalog::find)
                .map(Machine::from_profile);
            let report = verify::verify_file(Path::new(path), expected);
            serde_json::to_value(&report).map_err(|e| e.to_string())
        }
        other => Err(format!("Unknown tool: {other}")),
    }
}

#[cfg(test)]
mod line_tests {
    use super::*;

    #[test]
    fn lines_too_long_and_batches_are_answered_not_swallowed() {
        let mut text = vec![b'x'; 5000];
        text.extend_from_slice(b"\n{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n\n[{}]");
        let mut from = io::BufReader::with_capacity(100, &text[..]);
        let mut said = Vec::new();
        while let Some(line) = next_line(&mut from, 1000).unwrap() {
            assert!(line.len() <= 1000);
            said.push(answer(&line));
        }
        assert_eq!(said.len(), 4);
        let code = |v: &Option<Value>| v.as_ref().unwrap()["error"]["code"].clone();
        assert_eq!(code(&said[0]), -32700);
        assert_eq!(said[1].as_ref().unwrap()["id"], 1);
        assert!(said[2].is_none());
        assert_eq!(code(&said[3]), -32600);
    }

    #[test]
    fn tools_keep_files_that_are_there() {
        let here = file!();
        assert!(may_write(here, &json!({})).is_err());
        assert!(may_write(here, &json!({ "overwrite": true })).is_ok());
        assert!(may_write("no/such/file.ctb", &json!({})).is_ok());
    }
}
