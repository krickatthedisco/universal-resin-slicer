//! Hardware-safety and format-integrity verifier for exported resin print files.
//!
//! Re-parses a sliced print file from disk (every format supported by
//! [`crate::open`]) and checks every hardware-critical invariant so a malformed
//! header, corrupt RLE stream, out-of-bounds Z height, or dangerous motion
//! profile never reaches a physical printer.

use crate::open::{self, PrintFile};
use crate::printer::Machine;
use crate::slice::rle_runs;
use serde::Serialize;
use std::path::Path;

#[derive(Clone, Debug, Serialize)]
pub struct VerifyReport {
    pub ok: bool,
    pub path: String,
    pub format: String,
    pub kind: String,
    pub printer: String,
    pub res_x: u32,
    pub res_y: u32,
    pub size_mm: [f32; 3],
    pub layer_count: usize,
    pub max_z_mm: f32,
    pub lit_layers: usize,
    pub total_nonzero_px: u64,
    pub cured_ml: f32,
    pub seconds: u32,
    pub islands: usize,
    pub cups: usize,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

impl VerifyReport {
    fn failed(path: &Path, err: String) -> Self {
        Self {
            ok: false,
            path: path.display().to_string(),
            format: String::new(),
            kind: String::new(),
            printer: String::new(),
            res_x: 0,
            res_y: 0,
            size_mm: [0.0; 3],
            layer_count: 0,
            max_z_mm: 0.0,
            lit_layers: 0,
            total_nonzero_px: 0,
            cured_ml: 0.0,
            seconds: 0,
            islands: 0,
            cups: 0,
            errors: vec![err],
            warnings: Vec::new(),
        }
    }

    pub fn summary_line(&self) -> String {
        if self.ok {
            format!(
                "PASS {} ({}) · {}×{} px · {} layers · {:.2} mm tall · {:.1} ml · {} warnings",
                self.path,
                self.kind,
                self.res_x,
                self.res_y,
                self.layer_count,
                self.max_z_mm,
                self.cured_ml,
                self.warnings.len()
            )
        } else {
            format!(
                "FAIL {} · {} error(s): {}",
                self.path,
                self.errors.len(),
                self.errors.join("; ")
            )
        }
    }
}

/// Open and safety-verify a sliced print file on disk.
pub fn verify_file(path: &Path, expected_machine: Option<Machine>) -> VerifyReport {
    match open::open(path) {
        Ok(pf) => verify_print_file(&path.display().to_string(), &pf, expected_machine),
        Err(e) => VerifyReport::failed(path, format!("could not decode print file: {e:#}")),
    }
}

/// Run all hardware-safety and format-integrity checks on an already-opened [`PrintFile`].
pub fn verify_print_file(
    path_label: &str,
    pf: &PrintFile,
    expected_machine: Option<Machine>,
) -> VerifyReport {
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    let sl = &pf.slice;

    if sl.width == 0 || sl.height == 0 {
        errors.push(format!("invalid LCD resolution {}×{}", sl.width, sl.height));
    }
    if sl.layers.is_empty() {
        errors.push("file contains zero layers".into());
    }

    if let Some(m) = expected_machine {
        if sl.width != m.res_x || sl.height != m.res_y {
            errors.push(format!(
                "resolution mismatch: file is {}×{} but {} expects {}×{}",
                sl.width, sl.height, m.name, m.res_x, m.res_y
            ));
        }
        if pf.size_mm[0] > 0.5 && (pf.size_mm[0] - m.size_x).abs() > 2.0 {
            warnings.push(format!(
                "bed X size {:.2} mm differs from {} ({:.2} mm)",
                pf.size_mm[0], m.name, m.size_x
            ));
        }
        if pf.size_mm[1] > 0.5 && (pf.size_mm[1] - m.size_y).abs() > 2.0 {
            warnings.push(format!(
                "bed Y size {:.2} mm differs from {} ({:.2} mm)",
                pf.size_mm[1], m.name, m.size_y
            ));
        }
    }

    let z_limit = expected_machine
        .map(|m| m.size_z)
        .filter(|&z| z > 1.0)
        .or_else(|| (pf.size_mm[2] > 1.0).then_some(pf.size_mm[2]));

    let expected_px = (sl.width as u64).saturating_mul(sl.height as u64);
    let mut prev_z = -0.001f32;
    let mut max_z = 0.0f32;
    let mut lit_layers = 0usize;
    let mut total_nonzero_px = 0u64;
    let mut total_islands = 0usize;
    let mut rle_errors = 0usize;

    for (idx, layer) in sl.layers.iter().enumerate() {
        if !layer.z_top_mm.is_finite() || layer.z_top_mm < 0.0 {
            errors.push(format!(
                "layer {idx}: invalid negative or non-finite Z ({:.3} mm)",
                layer.z_top_mm
            ));
        } else if layer.z_top_mm + 1e-4 < prev_z {
            errors.push(format!(
                "layer {idx}: Z moved backward ({:.3} mm < previous {:.3} mm)",
                layer.z_top_mm, prev_z
            ));
        }
        prev_z = layer.z_top_mm;
        max_z = max_z.max(layer.z_top_mm);

        if let Some(lim) = z_limit
            && layer.z_top_mm > lim + 0.15
        {
            errors.push(format!(
                "layer {idx}: Z {:.2} mm exceeds printer Z limit {:.1} mm",
                layer.z_top_mm, lim
            ));
        }

        // As long as Amber lets a model take, and as short as the shortest
        // step it cures a layer in.
        let longest = *crate::slice::stack::OWN_EXPOSURE_S.end();
        if !(crate::slice::stack::SAME_S..=longest).contains(&layer.exposure_s) {
            errors.push(format!(
                "layer {idx}: unsafe exposure time {:.2} s",
                layer.exposure_s
            ));
        }

        if layer.nonzero > 0 {
            lit_layers += 1;
            total_nonzero_px += layer.nonzero as u64;
        }
        total_islands += layer.islands.len();

        // Decode RLE runs to verify exact pixel count matches LCD dimensions.
        if expected_px > 0 && rle_errors < 3 {
            let mut decoded = 0u64;
            for (_, run) in rle_runs(&layer.rle) {
                decoded = decoded.saturating_add(run as u64);
            }
            if decoded != expected_px {
                rle_errors += 1;
                errors.push(format!(
                    "layer {idx}: RLE pixel count {decoded} != screen {expected_px} ({}×{})",
                    sl.width, sl.height
                ));
            }
        }
    }

    if total_nonzero_px == 0 && !sl.layers.is_empty() {
        errors.push("all layers are blank (zero lit pixels)".into());
    }

    // Motion & UV safety checks on global print settings.
    let s = &pf.settings;
    if !s.lift_mm.is_finite() || s.lift_mm < 0.5 || s.lift_mm > 30.0 {
        errors.push(format!("unsafe lift distance {:.2} mm", s.lift_mm));
    }
    if !s.lift_speed.is_finite() || s.lift_speed <= 0.0 || s.lift_speed > 20.0 {
        errors.push(format!("unsafe lift speed {:.2} mm/s", s.lift_speed));
    }
    if !s.retract_speed.is_finite() || s.retract_speed <= 0.0 || s.retract_speed > 20.0 {
        errors.push(format!("unsafe retract speed {:.2} mm/s", s.retract_speed));
    }
    let plate_x = expected_machine.map(|m| m.size_x).unwrap_or(pf.size_mm[0]);
    if plate_x >= 200.0 && s.lift_mm < 5.0 {
        warnings.push(format!(
            "large build plate ({plate_x:.0} mm) with low lift distance ({:.1} mm) may fail to release FEP",
            s.lift_mm
        ));
    }
    if !sl.cups.is_empty() {
        warnings.push(format!(
            "{} unvented suction cup(s) detected",
            sl.cups.len()
        ));
    }
    if total_islands > 0 {
        warnings.push(format!("{total_islands} unsupported island(s) detected"));
    }

    VerifyReport {
        ok: errors.is_empty(),
        path: path_label.to_string(),
        format: pf.format.label().to_string(),
        kind: pf.kind.clone(),
        printer: pf.printer.clone(),
        res_x: sl.width,
        res_y: sl.height,
        size_mm: pf.size_mm,
        layer_count: sl.layers.len(),
        max_z_mm: max_z,
        lit_layers,
        total_nonzero_px,
        cured_ml: sl.cured_ml,
        seconds: sl.seconds,
        islands: total_islands,
        cups: sl.cups.len(),
        errors,
        warnings,
    }
}
