//! Built-in Model Context Protocol (MCP) JSON-RPC 2.0 stdio server (`amber mcp`).
//!
//! Lets any MCP-compatible client or AI assistant drive Amber headlessly on
//! Windows, macOS, or Linux: list printers and resins, inspect and repair 3D
//! meshes, run full slicing workflows (orient, hollow, auto-drain, vent cups,
//! auto-supports, continuous edge fins, raft, export), and run hardware-safety
//! verification on exported print files.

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
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = io::BufWriter::new(stdout.lock());

    for line in stdin.lock().lines() {
        let line = line?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                let err = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("Parse error: {e}") }
                });
                writeln!(out, "{err}")?;
                out.flush()?;
                continue;
            }
        };
        if let Some(resp) = handle_request(&req) {
            writeln!(out, "{resp}")?;
            out.flush()?;
        }
    }
    Ok(())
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
                Ok(payload) => Ok(json!({
                    "content": [{
                        "type": "text",
                        "text": serde_json::to_string_pretty(&payload).unwrap_or_default()
                    }],
                    "isError": false
                })),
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

fn tool_definitions() -> Value {
    json!([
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
            "description": "Repair a non-manifold or broken 3D mesh and save the repaired mesh to disk.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "input": { "type": "string", "description": "Path to input STL/OBJ/3MF/PLY." },
                    "output": { "type": "string", "description": "Path to write repaired STL." }
                },
                "required": ["input", "output"]
            }
        },
        {
            "name": "amber_slice_workflow",
            "description": "Run a full end-to-end resin slicing workflow (orient, hollow + auto-drain, vent suction cups, auto-supports, continuous edge fins, raft, slice, export, and hardware-safety verification).",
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
                    "edge_fins": { "type": "boolean", "description": "Enable continuous thin-fin edge supports with bottom vents." },
                    "raft": { "type": "string", "description": "Raft kind: none, skate, solid, grid." },
                    "verify": { "type": "boolean", "description": "Re-parse and hardware-verify the output file (default true)." }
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

fn call_tool(name: &str, args: &Value) -> std::result::Result<Value, String> {
    match name {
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
