//! Anycubic's zip container, read by the Photon Mono 4 Ultra (`.pm4u`), Mono
//! M7 (`.pm7`), M7 Max (`.pm7m`), M7 Pro (`.pwsz`), P1 (`.pp1`) and P1 Max
//! (`.pp1m`).
//!
//! The zip holds JSON settings (`anycubic_photon_resins.pwsp` with the
//! machine and the active resin, `layers_controller.conf` with every
//! layer's height and exposure, print estimates, the slicer's name), three
//! PNG previews, one `pw0Img` run-length image per layer, and two small
//! binary tables: the layer outline summary in `scene.slice` and resin use
//! per slab in `calc_layer_volumes.data`.
//!
//! Layer images use the same 4-bit runs as the Photon Workshop files, which
//! is the slice's own encoding, so they are stored without re-encoding.
//!
//! Layout as documented by UVtools.

use crate::archive;
use crate::printer::{LiftSupport, Machine, PrintSettings};
use crate::slice::{Slice, TripAt, rle_bounds, rle_parts};
use rayon::prelude::*;
use serde::Serialize;
use std::io::{self, BufWriter, Seek, Write};
use std::path::Path;
use zip::ZipWriter;

/// The suffixes this container is saved under, one per printer family.
pub const EXTENSIONS: [&str; 6] = ["pm4u", "pm7", "pm7m", "pwsz", "pp1", "pp1m"];

const PREVIEWS: [(u32, u32); 3] = [(224, 168), (336, 252), (800, 600)];
const SCENE_MAGIC: &str = "ANYCUBIC-PWSZ";
const VOLUMES_MAGIC: u32 = 0x2025_1024;
/// Slab height of the resin-use table, and its raw units per millilitre.
const VOLUME_STEP_MM: f32 = 0.2;
const RAW_VOLUME_TO_ML: f32 = 0.0011;
const RESIN_NAME: &str = "default_resin";
const CURRENCY: &str = "$";

pub fn write_anycubic_zip(
    path: &Path,
    slice: &Slice,
    machine: Machine,
    settings: &PrintSettings,
) -> io::Result<()> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .filter(|e| EXTENSIONS.contains(&e.as_str()))
        .unwrap_or_else(|| "pwsz".into());
    let file = std::fs::File::create(path)?;
    let mut out = BufWriter::with_capacity(1 << 20, file);
    encode_into(&mut out, slice, machine, settings, &ext)?;
    out.flush()
}

pub fn encode_anycubic_zip(
    slice: &Slice,
    machine: Machine,
    settings: &PrintSettings,
    ext: &str,
) -> io::Result<Vec<u8>> {
    let mut out = io::Cursor::new(Vec::new());
    encode_into(&mut out, slice, machine, settings, ext)?;
    Ok(out.into_inner())
}

fn invalid(msg: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

/// Millimetres kept to four places, so sums of layer heights print cleanly.
fn mm(v: f32) -> f32 {
    (v * 10_000.0).round() / 10_000.0
}

/// What the layer table and scene summary need from each layer.
struct LayerFacts {
    /// Lit area in mm², counting partly lit edge pixels by their gray.
    area_mm2: f32,
    parts: u32,
    largest_mm2: f32,
    /// `[x0, y0, x1, y1]` in mm from the screen centre.
    rect: [f32; 4],
}

fn rect_mm(bounds: Option<[u32; 4]>, machine: Machine) -> [f32; 4] {
    let Some([x0, y0, x1, y1]) = bounds else {
        return [0.0; 4];
    };
    let (px, py) = (machine.pixel_mm(), machine.pixel_mm_y());
    let (cx, cy) = (machine.size_x / 2.0, machine.size_y / 2.0);
    [
        mm(x0 as f32 * px - cx),
        mm(y0 as f32 * py - cy),
        mm((x1 + 1) as f32 * px - cx),
        mm((y1 + 1) as f32 * py - cy),
    ]
}

fn encode_into<W: Write + Seek>(
    w: &mut W,
    slice: &Slice,
    machine: Machine,
    settings: &PrintSettings,
    ext: &str,
) -> io::Result<()> {
    if slice.layers.is_empty() {
        return Err(invalid("nothing to export"));
    }
    let s = settings.sanitized();
    let pixel_area = machine.pixel_mm() as f64 * machine.pixel_mm_y() as f64;
    let area = |px: f64| ((px * pixel_area * 10_000.0).round() / 10_000.0) as f32;
    let facts: Vec<LayerFacts> = slice
        .layers
        .par_iter()
        .map(|layer| {
            let parts = rle_parts(&layer.rle, slice.width);
            LayerFacts {
                area_mm2: area(parts.lit_px),
                parts: parts.count,
                largest_mm2: area(parts.largest_px),
                rect: rect_mm(rle_bounds(&layer.rle, slice.width), machine),
            }
        })
        .collect();

    let mut zip = ZipWriter::new(w);
    for (i, (pw, ph)) in PREVIEWS.into_iter().enumerate() {
        zip.start_file(
            format!("preview_images/preview_{i}.png"),
            archive::png_entry(),
        )?;
        zip.write_all(&archive::preview_png(slice, pw, ph)?)?;
    }
    archive::write_text(
        &mut zip,
        "anycubic_photon_resins.pwsp",
        &json(&manifest(
            machine,
            &s,
            ext,
            slice.moves_vary(&s, SUPPORT) || slice.exposures_vary(&s) || slice.heights_vary(),
        ))?,
    )?;
    archive::write_text(
        &mut zip,
        "layers_controller.conf",
        &json(&layers(slice, &s))?,
    )?;
    archive::write_text(&mut zip, "lcd_function.json", &json(&lcd_function())?)?;
    archive::write_text(&mut zip, "print_info.json", &json(&print_info(slice, &s))?)?;
    archive::write_text(&mut zip, "software_info.conf", &json(&software_info())?)?;
    for (i, layer) in slice.layers.iter().enumerate() {
        zip.start_file(
            format!("layer_images/layer_{i}.pw0Img"),
            archive::png_entry(),
        )?;
        zip.write_all(&layer.rle)?;
    }
    zip.start_file("calc_layer_volumes.data", archive::text_entry())?;
    zip.write_all(&layer_volumes(slice, &facts))?;
    zip.start_file("scene.slice", archive::text_entry())?;
    zip.write_all(&scene(slice, machine, &facts))?;
    zip.finish()?;
    Ok(())
}

fn json<T: Serialize>(value: &T) -> io::Result<Vec<u8>> {
    serde_json::to_vec_pretty(value).map_err(io::Error::other)
}

// --- anycubic_photon_resins.pwsp ---------------------------------------

#[derive(Serialize)]
struct Manifest {
    version: &'static str,
    machine_type: MachineType,
    machine_extern: MachineExtern,
}

#[derive(Serialize)]
struct Screen {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}

#[derive(Serialize)]
struct MachineType {
    version: &'static str,
    name: String,
    key_suffix: String,
    key_image_format: &'static str,
    res_x: u32,
    res_y: u32,
    xy_pixel: f32,
    xy_pixel_y: f32,
    rotate_z: f32,
    max_samples: u8,
    property: u16,
    print_xsize: f32,
    print_ysize: f32,
    print_zsize: f32,
    max_file_version: u32,
    prev_back_color: [f32; 3],
    prev_model_color: [f32; 3],
    prev_supports_color: [f32; 3],
    prev_image_size: [u32; 2],
    child_screen: [Screen; 1],
    prev2_back_color: [f32; 3],
    prev2_image_size: [u32; 2],
    raster_segments_capacity: u32,
    raster_antialiasing: u8,
    cloudprev_back_color: [f32; 3],
    cloudprev_imag_size: [u32; 2],
    print_platform_zheights: [f32; 1],
}

#[derive(Serialize)]
struct MachineExtern {
    version: &'static str,
    alias: String,
    picture: String,
    cloud_property: u32,
    device_cn_code: &'static str,
    factory_resins: [Resin; 1],
    user_resins: [Resin; 1],
    active_resins: [&'static str; 1],
    firmware_calc_print_time: u8,
    firmware_calc_print_time_paras: PrintTimeParas,
    firmware_calc_exp_time_paras: ExposureTimeParas,
}

#[derive(Serialize, Clone)]
struct Resin {
    version: &'static str,
    property: ResinProperty,
    depth_penetration_curve: PenetrationCurve,
    slice_extpara: SliceExtPara,
    slicepara: SlicePara,
}

/// The optional brand, resin and setting names stay out: Photon Workshop
/// rejects user resins that carry them.
#[derive(Serialize, Clone)]
struct ResinProperty {
    version: &'static str,
    code: &'static str,
    currency: &'static str,
    price: f32,
    #[serde(rename = "type")]
    kind: &'static str,
    volume: f32,
    subfunc_code: i32,
    density: f32,
    target_temperature: f32,
    film_name: &'static str,
    name: &'static str,
}

#[derive(Serialize, Clone)]
struct TemperatureCoefficient {
    temperature: f32,
    x_coefficient: f32,
    y_compensation: f32,
}

#[derive(Serialize, Clone)]
struct PenetrationCurve {
    zthick_min: f32,
    zthick_max: f32,
    light_intensity: f32,
    safety_coefficient: f32,
    current_tempcurve_selector: i32,
    temperature_coefficients: Vec<TemperatureCoefficient>,
}

#[derive(Serialize, Clone)]
struct Stage {
    height: f32,
    up_speed: f32,
    down_speed: f32,
}

/// Two-stage motion: the first stage is the slow part next to the film. A
/// one-stage lift has the whole height in the first and nothing in the
/// second.
#[derive(Serialize, Clone)]
struct Stages {
    bott_0: Stage,
    bott_1: Stage,
    normal_0: Stage,
    normal_1: Stage,
}

#[derive(Serialize, Clone)]
struct ScaleXyz {
    x: f32,
    y: f32,
    z: f32,
}

#[derive(Serialize, Clone)]
struct SliceExtPara {
    version: &'static str,
    multi_state_used: u8,
    transition_layercount: u16,
    transition_type: u8,
    multi_state_paras: Stages,
    exposure_compensate: f32,
    intelli_mode: u8,
    max_acceleration: f32,
    separate_support_exposure_delayed: f32,
    material_scale_coeffs: [f32; 0],
    material_scale_coeffs_mode: i32,
    material_scale_xyz: ScaleXyz,
}

#[derive(Serialize, Clone)]
struct SlicePara {
    anti_count: u8,
    blur_level: u8,
    bott_layers: u16,
    bott_off_time: f32,
    bott_time: f32,
    bott_wait_before_lift: f32,
    bott_time_dual: f32,
    exposure_time: f32,
    wait_before_lift: f32,
    gray_level: u8,
    off_time: f32,
    use_indivi_layerpara: f32,
    use_random_erode: u8,
    zthick: f32,
    zup_height: f32,
    zup_speed: f32,
    zdown_speed: f32,
    bott_wait_after_lift: f32,
    wait_after_lift: f32,
}

/// The firmware's motion model for its own time estimate. Anycubic's
/// defaults.
#[derive(Serialize)]
#[allow(non_snake_case)]
struct PrintTimeParas {
    version: &'static str,
    MACHINE_AXIS_STEPS_PER_UNIT: [f32; 4],
    MACHINE_BLOCK_BUFFER_SIZE: i32,
    MACHINE_DEFAULT_ACCELERATION: f32,
    MACHINE_DEFAULT_MINSEGMENTTIME: f32,
    MACHINE_DEFAULT_XYJERK: f32,
    MACHINE_DEFAULT_ZJERK: f32,
    MACHINE_GENERATE_FRAME_TIME: f32,
    MACHINE_MAX_ACCELERATION: [f32; 4],
    MACHINE_MAX_FEEDRATE: [f32; 4],
    MACHINE_MAX_STEP_FREQUENCY: f32,
    MACHINE_MINIMUM_PLANNER_SPEED: f32,
    MACHINE_NOR_LAYER_DOWN_HEIGHT_DIV: f32,
    MACHINE_NOR_LAYER_DOWN_SPEED_DIV: f32,
    MACHINE_NOR_LAYER_UP_HEIGHT_DIV: f32,
    MACHINE_NOR_LAYER_UP_SPEED_DIV: f32,
    MACHINE_STEP_MUL: f32,
    MACHINE_TIME_COMPENSATE: f32,
    MACHINE_TIM_PRES: f32,
    MACHINE_TIM_RCC_CLK: f32,
    FUNCTION: f32,
    MACHINE_MODE_ACCELERATION: [f32; 4],
    LAYER_COMPENSATE: [f32; 4],
    HEIGHT_COMPENSATE: [f32; 4],
    TIMES_COMPENSATE: [f32; 4],
}

#[derive(Serialize)]
struct ExposureTimeParas {
    precision_range_branch: [f32; 3],
    precision_per_volume: f32,
    precision_coeff_value: [f32; 3],
    energy_coeff: f32,
    machine_exposure_ton: f32,
}

/// What these files keep of the lift: global stages, and each layer's own
/// height and speed while the lift is one stage.
const SUPPORT: LiftSupport = LiftSupport {
    two_stage: true,
    per_layer: true,
    per_layer_two_stage: false,
};

fn resin(s: &PrintSettings, per_layer: bool) -> Resin {
    let stages = |index: u32| {
        crate::photon::anycubic_stages(s.layer_move(index)).map(|(height, up, down)| Stage {
            height: mm(height),
            up_speed: mm(up),
            down_speed: mm(down),
        })
    };
    let [bott_0, bott_1] = stages(0);
    let [normal_0, normal_1] = stages(s.bottom_layers);
    let two_stage = bott_1.height > 0.0 || normal_1.height > 0.0;
    // The plain lift fields hold the whole height at the slower speed, for
    // a reader that skips the stages.
    let normal = s.layer_move(s.bottom_layers).single();
    let wait = s.light_off_s + s.rest_before_s;
    Resin {
        version: "2",
        property: ResinProperty {
            version: "3",
            code: "10",
            currency: CURRENCY,
            price: s.price_per_liter,
            kind: "Standard resin",
            volume: 1000.0,
            subfunc_code: 0,
            density: s.density_g_ml,
            target_temperature: 25.0,
            film_name: "NFEP",
            name: RESIN_NAME,
        },
        depth_penetration_curve: PenetrationCurve {
            zthick_min: 0.01,
            zthick_max: 0.2,
            light_intensity: 9000.0,
            safety_coefficient: 1.6,
            current_tempcurve_selector: 0,
            temperature_coefficients: [
                (10.0, 184.27, 1675.8),
                (25.0, 197.78, 1803.2),
                (35.0, 161.19, 1417.3),
                (45.0, 167.31, 1480.9),
                (55.0, 166.76, 1474.1),
            ]
            .into_iter()
            .map(
                |(temperature, x_coefficient, y_compensation)| TemperatureCoefficient {
                    temperature,
                    x_coefficient,
                    y_compensation,
                },
            )
            .collect(),
        },
        slice_extpara: SliceExtPara {
            version: "3",
            multi_state_used: u8::from(two_stage),
            transition_layercount: s.transition_layers.min(u16::MAX as u32) as u16,
            transition_type: 0,
            multi_state_paras: Stages {
                bott_0,
                bott_1,
                normal_0,
                normal_1,
            },
            exposure_compensate: 0.0,
            intelli_mode: 0,
            max_acceleration: 2.0,
            separate_support_exposure_delayed: 0.0,
            material_scale_coeffs: [],
            material_scale_coeffs_mode: 0,
            material_scale_xyz: ScaleXyz {
                x: 1.0,
                y: 1.0,
                z: 1.0,
            },
        },
        slicepara: SlicePara {
            anti_count: 1,
            blur_level: 0,
            bott_layers: s.bottom_layers.min(u16::MAX as u32) as u16,
            bott_off_time: mm(wait),
            bott_time: mm(s.bottom_exposure_s),
            bott_wait_before_lift: 0.0,
            bott_time_dual: mm(s.bottom_exposure_s),
            exposure_time: mm(s.exposure_s),
            wait_before_lift: 0.0,
            gray_level: 0,
            off_time: mm(wait),
            use_indivi_layerpara: if per_layer { 1.0 } else { 0.0 },
            use_random_erode: 0,
            zthick: mm(s.layer_mm),
            zup_height: mm(normal.lift_mm),
            zup_speed: mm(normal.lift_speed),
            zdown_speed: mm(normal.retract_speed),
            bott_wait_after_lift: mm(s.rest_after_lift_s),
            wait_after_lift: mm(s.rest_after_lift_s),
        },
    }
}

fn manifest(machine: Machine, s: &PrintSettings, ext: &str, per_layer: bool) -> Manifest {
    let user = resin(s, per_layer);
    Manifest {
        version: "3",
        machine_type: MachineType {
            version: "3",
            name: machine.name.to_string(),
            key_suffix: ext.to_string(),
            key_image_format: "pwszImg",
            res_x: machine.res_x,
            res_y: machine.res_y,
            xy_pixel: machine.pixel_um,
            xy_pixel_y: machine.pixel_um_y,
            rotate_z: 0.0,
            max_samples: 16,
            property: 119,
            print_xsize: machine.size_x,
            print_ysize: machine.size_y,
            print_zsize: machine.size_z,
            max_file_version: 518,
            prev_back_color: [0.0, 0.28, 0.39],
            prev_model_color: [0.8, 0.8, 0.8],
            prev_supports_color: [0.07, 0.93, 0.93],
            prev_image_size: [PREVIEWS[0].0, PREVIEWS[0].1],
            child_screen: [Screen {
                x: 0,
                y: 0,
                width: machine.res_x,
                height: machine.res_y,
            }],
            prev2_back_color: [0.08, 0.11, 0.16],
            prev2_image_size: [PREVIEWS[1].0, PREVIEWS[1].1],
            raster_segments_capacity: 0,
            raster_antialiasing: s.anti_alias.clamp(1, 16),
            cloudprev_back_color: [0.0, 0.28, 0.39],
            cloudprev_imag_size: [PREVIEWS[2].0, PREVIEWS[2].1],
            print_platform_zheights: [0.0],
        },
        machine_extern: MachineExtern {
            version: "3",
            alias: machine.name.to_string(),
            picture: format!("{}.png", machine.name.replace(' ', "")),
            cloud_property: 0,
            device_cn_code: "",
            factory_resins: [user.clone()],
            user_resins: [user],
            active_resins: [RESIN_NAME],
            firmware_calc_print_time: 1,
            firmware_calc_print_time_paras: PrintTimeParas {
                version: "2",
                MACHINE_AXIS_STEPS_PER_UNIT: [100.0, 100.0, 3200.0, 94.0],
                MACHINE_BLOCK_BUFFER_SIZE: 32,
                MACHINE_DEFAULT_ACCELERATION: 1000.0,
                MACHINE_DEFAULT_MINSEGMENTTIME: 20000.0,
                MACHINE_DEFAULT_XYJERK: 20.0,
                MACHINE_DEFAULT_ZJERK: 0.2,
                MACHINE_GENERATE_FRAME_TIME: 450.0,
                MACHINE_MAX_ACCELERATION: [1000.0, 1000.0, 160.0, 1000.0],
                MACHINE_MAX_FEEDRATE: [200.0, 200.0, 20.0, 45.0],
                MACHINE_MAX_STEP_FREQUENCY: 256_000.0,
                MACHINE_MINIMUM_PLANNER_SPEED: 0.5,
                MACHINE_NOR_LAYER_DOWN_HEIGHT_DIV: 0.25,
                MACHINE_NOR_LAYER_DOWN_SPEED_DIV: 0.5,
                MACHINE_NOR_LAYER_UP_HEIGHT_DIV: 0.25,
                MACHINE_NOR_LAYER_UP_SPEED_DIV: 0.5,
                MACHINE_STEP_MUL: 1.0,
                MACHINE_TIME_COMPENSATE: 0.0,
                MACHINE_TIM_PRES: 30.0,
                MACHINE_TIM_RCC_CLK: 60.0,
                FUNCTION: 1.0,
                MACHINE_MODE_ACCELERATION: [0.0; 4],
                LAYER_COMPENSATE: [0.0; 4],
                HEIGHT_COMPENSATE: [0.0; 4],
                TIMES_COMPENSATE: [0.0; 4],
            },
            firmware_calc_exp_time_paras: ExposureTimeParas {
                precision_range_branch: [0.0, 5.0, 25.0],
                precision_per_volume: 5.0,
                precision_coeff_value: [0.024, 0.010, -0.200],
                energy_coeff: 0.0,
                machine_exposure_ton: 0.4,
            },
        },
    }
}

// --- layers_controller.conf --------------------------------------------

#[derive(Serialize)]
struct LayerEntry {
    exposure_time: f32,
    layer_index: u32,
    layer_minheight: f32,
    layer_thickness: f32,
    zup_height: f32,
    zup_speed: f32,
}

#[derive(Serialize)]
struct Layers {
    count: usize,
    paras: Vec<LayerEntry>,
}

fn layers(slice: &Slice, s: &PrintSettings) -> Layers {
    let paras = slice
        .layers
        .iter()
        .map(|layer| {
            let m = slice
                .written_move(layer, s, SUPPORT, TripAt::After)
                .single();
            LayerEntry {
                exposure_time: mm(layer.exposure_s),
                layer_index: layer.index,
                layer_minheight: mm(layer.z_top_mm - layer.thickness_mm),
                layer_thickness: mm(layer.thickness_mm),
                zup_height: mm(m.lift_mm),
                zup_speed: mm(m.lift_speed),
            }
        })
        .collect::<Vec<_>>();
    Layers {
        count: paras.len(),
        paras,
    }
}

// --- lcd_function.json, print_info.json, software_info.conf -----------

#[derive(Serialize)]
struct LcdModel {
    auto_support: i32,
    hollow: i32,
    makeronline_sourceid: i32,
    manual_support: i32,
    name: &'static str,
    punch: i32,
    source_from: i32,
}

#[derive(Serialize)]
struct ModelsProcessed {
    models: [LcdModel; 1],
    scene_models_from: i32,
    slice_paras_process: i32,
    software_version: String,
}

#[derive(Serialize)]
struct RerfFunction {
    enable: bool,
    model_name: &'static str,
    model_type: i32,
    partition_exposure_array: [f32; 0],
    partition_num: i32,
}

#[derive(Serialize)]
struct LcdFunction {
    models_processed_info: ModelsProcessed,
    rerf_function: RerfFunction,
}

fn lcd_function() -> LcdFunction {
    LcdFunction {
        models_processed_info: ModelsProcessed {
            models: [LcdModel {
                auto_support: 0,
                hollow: 0,
                makeronline_sourceid: -1,
                manual_support: 0,
                name: "",
                punch: 0,
                source_from: 0,
            }],
            scene_models_from: 0,
            slice_paras_process: 0,
            software_version: software(),
        },
        rerf_function: RerfFunction {
            enable: false,
            model_name: "",
            model_type: 1,
            partition_exposure_array: [],
            partition_num: 0,
        },
    }
}

#[derive(Serialize)]
struct SubEstimate {
    model_layers_count: u32,
    estimated_cost: f32,
    estimated_cost_currency: &'static str,
    estimated_time: f32,
    estimated_volume: f32,
    estimated_weight: f32,
}

#[derive(Serialize)]
struct PrintInfo {
    model_layers_count: u32,
    cost: f32,
    currency: &'static str,
    print_time: f32,
    volume: f32,
    weight: f32,
    sub_estimated_infos: [SubEstimate; 1],
}

fn print_info(slice: &Slice, s: &PrintSettings) -> PrintInfo {
    let count = slice.layers.len() as u32;
    let cost = (slice.cured_ml * s.price_per_liter / 1000.0 * 100.0).round() / 100.0;
    let time = slice.seconds as f32;
    let volume = (slice.cured_ml * 1000.0).round() / 1000.0;
    let weight = (slice.weight_g * 1000.0).round() / 1000.0;
    PrintInfo {
        model_layers_count: count,
        cost,
        currency: CURRENCY,
        print_time: time,
        volume,
        weight,
        sub_estimated_infos: [SubEstimate {
            model_layers_count: count,
            estimated_cost: cost,
            estimated_cost_currency: CURRENCY,
            estimated_time: time,
            estimated_volume: volume,
            estimated_weight: weight,
        }],
    }
}

#[derive(Serialize)]
struct SoftwareInfo {
    mark: &'static str,
    opengl: &'static str,
    os: String,
    version: &'static str,
}

fn software() -> String {
    format!("Amber {}", crate::VERSION)
}

fn software_info() -> SoftwareInfo {
    SoftwareInfo {
        mark: "Amber",
        opengl: "3.3-CoreProfile",
        os: format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH),
        version: crate::VERSION,
    }
}

// --- binary tables -------------------------------------------------------

fn fixed_text(out: &mut Vec<u8>, text: &str, len: usize) {
    let bytes = &text.as_bytes()[..text.len().min(len - 1)];
    out.extend_from_slice(bytes);
    out.resize(out.len() + len - bytes.len(), 0);
}

/// `scene.slice`: the model's bounds and each layer's height, area, bounds,
/// part count and largest part.
fn scene(slice: &Slice, machine: Machine, facts: &[LayerFacts]) -> Vec<u8> {
    let mut out = Vec::with_capacity(400 + facts.len() * 64);
    let f = |out: &mut Vec<u8>, v: f32| out.extend_from_slice(&v.to_le_bytes());
    let u = |out: &mut Vec<u8>, v: u32| out.extend_from_slice(&v.to_le_bytes());
    let n = slice.layers.len() as u32;
    let rect = rect_mm(slice.lit_bounds(), machine);
    fixed_text(&mut out, SCENE_MAGIC, 16);
    fixed_text(&mut out, &software(), 64);
    u(&mut out, 3); // binary type
    u(&mut out, 1); // version
    u(&mut out, 0); // slice type
    u(&mut out, 0); // model unit
    f(&mut out, 1.0); // point ratio
    u(&mut out, n);
    f(&mut out, rect[0]);
    f(&mut out, rect[1]);
    f(&mut out, 0.0);
    f(&mut out, rect[2]);
    f(&mut out, rect[3]);
    f(
        &mut out,
        mm(slice.layers.last().map_or(0.0, |l| l.z_top_mm)),
    );
    u(&mut out, 0); // model stats
    out.extend_from_slice(&[0u8; 64 * 4]);
    out.extend_from_slice(b"<---");
    u(&mut out, n);
    for (layer, fact) in slice.layers.iter().zip(facts) {
        f(&mut out, mm(layer.z_top_mm));
        f(&mut out, fact.area_mm2);
        for v in fact.rect {
            f(&mut out, v);
        }
        u(&mut out, fact.parts);
        f(&mut out, fact.largest_mm2);
        out.extend_from_slice(&[0u8; 8 * 4]);
    }
    out.extend_from_slice(b"--->");
    out
}

/// `calc_layer_volumes.data`: resin use per 0.2 mm slab, scaled so the
/// whole table adds up to the print's volume. The top half slab is left
/// out, as Photon Workshop does.
fn layer_volumes(slice: &Slice, facts: &[LayerFacts]) -> Vec<u8> {
    let n = slice.layers.len();
    let first = slice.layers[0].thickness_mm.max(0.001);
    let per_slab = ((VOLUME_STEP_MM / first).round() as usize).max(1);
    let omitted = ((VOLUME_STEP_MM / 2.0 / first).round() as usize).max(1);
    let effective = n.saturating_sub(omitted).max(1);
    let mut slabs: Vec<(u32, f32, f32, f32)> = Vec::new();
    let mut z = 0.0f32;
    let mut start = 0;
    while start < effective {
        let take = per_slab.min(effective - start);
        let mut thickness = 0.0;
        let mut raw = 0.0;
        let range = start..start + take;
        for (layer, fact) in slice.layers[range.clone()].iter().zip(&facts[range]) {
            thickness += layer.thickness_mm;
            raw += fact.area_mm2 * layer.thickness_mm;
        }
        slabs.push((start.saturating_sub(1) as u32, mm(z), mm(thickness), raw));
        z += thickness;
        start += take;
    }
    let source: f32 = slabs.iter().map(|s| s.3).sum();
    let target = slice.cured_ml / RAW_VOLUME_TO_ML;
    let scale = if source > 0.0 && target > 0.0 && (target / source).is_finite() {
        target / source
    } else {
        1.0
    };
    let mut out = Vec::with_capacity(16 + slabs.len() * 48);
    out.extend_from_slice(&VOLUMES_MAGIC.to_le_bytes());
    out.extend_from_slice(&VOLUME_STEP_MM.to_le_bytes());
    out.extend_from_slice(&1u32.to_le_bytes());
    out.extend_from_slice(&(slabs.len() as u32).to_le_bytes());
    for (layer_ref, z, thickness, raw) in slabs {
        out.extend_from_slice(&layer_ref.to_le_bytes());
        out.extend_from_slice(&z.to_le_bytes());
        out.extend_from_slice(&thickness.to_le_bytes());
        out.extend_from_slice(&[0u8; 8 * 4]);
        out.extend_from_slice(&mm(raw * scale).to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ctb::tests::sample_slice;
    use std::io::Read;

    fn machine() -> Machine {
        let mut m =
            Machine::from_profile(crate::catalog::find("anycubic-photon-mono-m7-pro").unwrap());
        m.res_x = 64;
        m.res_y = 40;
        m
    }

    fn entry(zip: &mut zip::ZipArchive<io::Cursor<Vec<u8>>>, name: &str) -> Vec<u8> {
        let mut bytes = Vec::new();
        zip.by_name(name).unwrap().read_to_end(&mut bytes).unwrap();
        bytes
    }

    #[test]
    fn zip_holds_settings_layers_and_tables() {
        let (mut slice, _) = sample_slice();
        let settings = PrintSettings::default();
        slice.apply_exposures(&settings);
        let bytes = encode_anycubic_zip(&slice, machine(), &settings, "pwsz").unwrap();
        let mut zip = zip::ZipArchive::new(io::Cursor::new(bytes)).unwrap();

        let pwsp: serde_json::Value =
            serde_json::from_slice(&entry(&mut zip, "anycubic_photon_resins.pwsp")).unwrap();
        let mt = &pwsp["machine_type"];
        assert_eq!(mt["key_suffix"], "pwsz");
        assert_eq!(mt["res_x"], 64);
        assert_eq!(mt["child_screen"][0]["height"], 40);
        let me = &pwsp["machine_extern"];
        assert_eq!(me["active_resins"][0], RESIN_NAME);
        let user = &me["user_resins"][0];
        assert_eq!(user["property"]["name"], RESIN_NAME);
        assert!(user["property"].get("resin_name").is_none());
        let s = settings.sanitized();
        assert!(
            (user["slicepara"]["exposure_time"].as_f64().unwrap() - s.exposure_s as f64).abs()
                < 1e-4
        );
        assert_eq!(user["slicepara"]["bott_layers"], s.bottom_layers);
        assert!(user["slice_extpara"]["multi_state_paras"]["normal_0"]["height"].is_number());

        let layers: serde_json::Value =
            serde_json::from_slice(&entry(&mut zip, "layers_controller.conf")).unwrap();
        assert_eq!(layers["count"], 3);
        let paras = layers["paras"].as_array().unwrap();
        assert_eq!(paras.len(), 3);
        assert!((paras[1]["layer_minheight"].as_f64().unwrap() - 0.05).abs() < 1e-6);
        for (i, layer) in slice.layers.iter().enumerate() {
            assert_eq!(
                entry(&mut zip, &format!("layer_images/layer_{i}.pw0Img")),
                layer.rle
            );
        }
        for i in 0..3 {
            assert!(
                zip.by_name(&format!("preview_images/preview_{i}.png"))
                    .is_ok()
            );
        }
        for name in ["lcd_function.json", "print_info.json", "software_info.conf"] {
            let _: serde_json::Value = serde_json::from_slice(&entry(&mut zip, name)).unwrap();
        }

        let scene = entry(&mut zip, "scene.slice");
        assert_eq!(&scene[..14], b"ANYCUBIC-PWSZ\0");
        let at = 16 + 64 + 4 * 5;
        assert_eq!(u32::from_le_bytes(scene[at..at + 4].try_into().unwrap()), 3);
        let defs = at + 4 + 6 * 4 + 4 + 256;
        assert_eq!(&scene[defs..defs + 4], b"<---");
        assert_eq!(
            u32::from_le_bytes(scene[defs + 4..defs + 8].try_into().unwrap()),
            3
        );
        assert_eq!(scene.len(), defs + 8 + 3 * 64 + 4);
        assert_eq!(&scene[scene.len() - 4..], b"--->");
        // Layer 1 is a single ring: one part.
        let rec = defs + 8 + 64;
        assert_eq!(
            u32::from_le_bytes(scene[rec + 24..rec + 28].try_into().unwrap()),
            1
        );

        // One stage: the whole lift in the first, nothing in the second.
        let stages = &user["slice_extpara"]["multi_state_paras"];
        assert_eq!(user["slice_extpara"]["multi_state_used"], 0);
        assert!((stages["normal_0"]["height"].as_f64().unwrap() - s.lift_mm as f64).abs() < 1e-4);
        assert_eq!(stages["normal_1"]["height"], 0.0);
        assert_eq!(user["slicepara"]["use_indivi_layerpara"], 0.0);

        let volumes = entry(&mut zip, "calc_layer_volumes.data");
        assert_eq!(
            u32::from_le_bytes(volumes[..4].try_into().unwrap()),
            VOLUMES_MAGIC
        );
        let slabs = u32::from_le_bytes(volumes[12..16].try_into().unwrap()) as usize;
        assert_eq!(volumes.len(), 16 + slabs * 48);
        let total: f32 = (0..slabs)
            .map(|k| {
                f32::from_le_bytes(
                    volumes[16 + k * 48 + 44..16 + k * 48 + 48]
                        .try_into()
                        .unwrap(),
                )
            })
            .sum();
        assert!((total * RAW_VOLUME_TO_ML - slice.cured_ml).abs() < 0.01);
    }

    #[test]
    fn two_stages_and_dynamic_lift_reach_the_settings() {
        let (mut slice, _) = sample_slice();
        let mut s = PrintSettings {
            bottom_layers: 1,
            lift_mm: 7.0,
            lift_speed: 4.0,
            peel_mm: 2.0,
            peel_speed: 0.5,
            retract_speed: 5.0,
            approach_mm: 2.0,
            approach_speed: 1.0,
            ..PrintSettings::default()
        };
        slice.apply_moves(&s);
        slice.apply_exposures(&s);
        let read = |slice: &Slice, s: &PrintSettings| {
            let bytes = encode_anycubic_zip(slice, machine(), s, "pwsz").unwrap();
            let mut zip = zip::ZipArchive::new(io::Cursor::new(bytes)).unwrap();
            let pwsp: serde_json::Value =
                serde_json::from_slice(&entry(&mut zip, "anycubic_photon_resins.pwsp")).unwrap();
            let layers: serde_json::Value =
                serde_json::from_slice(&entry(&mut zip, "layers_controller.conf")).unwrap();
            (pwsp["machine_extern"]["user_resins"][0].clone(), layers)
        };
        let (user, layers) = read(&slice, &s);
        let ext = &user["slice_extpara"];
        assert_eq!(ext["multi_state_used"], 1);
        let stage = |name: &str| {
            let st = &ext["multi_state_paras"][name];
            [
                st["height"].as_f64().unwrap(),
                st["up_speed"].as_f64().unwrap(),
                st["down_speed"].as_f64().unwrap(),
            ]
        };
        assert_eq!(stage("normal_0"), [2.0, 0.5, 1.0]);
        assert_eq!(stage("normal_1"), [5.0, 4.0, 5.0]);
        assert_eq!(user["slicepara"]["zup_height"], 7.0);
        assert_eq!(user["slicepara"]["zup_speed"], 0.5);
        assert_eq!(user["slicepara"]["use_indivi_layerpara"], 0.0);
        assert_eq!(layers["paras"][2]["zup_height"], 7.0);

        s.set_two_stage(false);
        s.dynamic_lift = true;
        s.small_lift_mm = 3.0;
        s.small_lift_speed = 2.0;
        slice.layers[1].coverage = 10.0;
        slice.layers[2].coverage = 40.0;
        slice.apply_moves(&s);
        let (user, layers) = read(&slice, &s);
        assert_eq!(user["slice_extpara"]["multi_state_used"], 0);
        assert_eq!(user["slicepara"]["use_indivi_layerpara"], 1.0);
        assert_eq!(layers["paras"][2]["zup_height"], 7.0);
        assert_eq!(layers["paras"][1]["zup_height"], 4.0);
    }
}
