//! Plane cut, scanline fill, shell, drains, islands, and suction checks.
//!
//! Layers are slabs stacked from the bed. Layer `i` is sampled on the plane
//! through the middle of that slab, so a part's height in the file matches
//! the printer's layer count. Blank layers under a floating part are kept:
//! the Photon exposes layer 0 on the plate and then steps by the layer height.

use crate::printer::{FootMode, LiftSupport, Machine, Move, PrintSettings};
use rayon::prelude::*;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

mod cups;
pub mod heights;
mod hollow;
pub mod stack;
pub use cups::Cup;
pub use heights::Slab;
use hollow::Field;
pub use hollow::{Cavities, cavity_floors};

#[derive(Clone, Debug)]
pub struct Solid {
    pub vertices: Vec<[f32; 3]>,
    pub indices: Vec<u32>,
    pub hollow: Option<Hollow>,
    /// Cuts pixels out of the positive solid that was just rasterized.
    /// Negatives are stored immediately after that solid.
    pub negative: bool,
    /// Every shell winds one way, outward, with at most a few cracks:
    /// supports, rafts, and models that [`crate::mesh::Mesh::orient`] could
    /// make consistent. These are filled with the non-zero winding rule, so
    /// overlapping bodies stay solid and only a loop wound the other way is
    /// a hole. Other meshes keep the forgiving even-odd fill.
    pub watertight: bool,
    /// Supports and rafts: their slopes do not steer variable layer heights.
    pub support: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Hollow {
    pub wall_mm: f32,
    pub bottom_cap_mm: f32,
    pub top_cap_mm: f32,
    pub infill_spacing_mm: f32,
    pub infill_thickness_mm: f32,
    pub pattern: InfillPattern,
    pub z_min: f32,
    pub z_max: f32,
}

/// Struts left standing inside a hollow. Rods, not walls: the cavity stays
/// one open space, so it drains through one hole and keeps no pocket of
/// resin or air to blow out or suck on the film.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum InfillPattern {
    #[default]
    None,
    /// Upright columns on a square grid, from the bottom cap to the top
    /// one, which they hold up.
    Pillars,
    /// The columns tied by level rods both ways at every grid step: a
    /// cubic lattice, stiffer than columns alone.
    Lattice,
}

impl InfillPattern {
    pub const ALL: [InfillPattern; 3] = [Self::None, Self::Pillars, Self::Lattice];

    pub fn label(self) -> &'static str {
        match self {
            Self::None => "Empty",
            Self::Pillars => "Pillars",
            Self::Lattice => "Lattice",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Drain {
    pub origin: [f32; 3],
    pub axis: [f32; 3],
    /// Radius at the mouth, outside the surface.
    pub radius_mm: f32,
    /// Radius at the inner end. Zero uses `radius_mm`.
    pub inner_radius_mm: f32,
    /// How far the mouth stands out past the surface.
    pub extend_mm: f32,
    /// How far the hole runs into the model.
    pub depth_mm: f32,
}

#[derive(Clone, Debug)]
pub struct Island {
    pub x_mm: f32,
    pub y_mm: f32,
    pub z_mm: f32,
    pub area_px: u32,
    pub bbox: [i32; 4],
}

#[derive(Clone, Debug)]
pub struct Layer {
    pub index: u32,
    /// Top of this slab, in millimetres above the bed.
    pub z_top_mm: f32,
    pub thickness_mm: f32,
    pub exposure_s: f32,
    /// The trip up and back down after this layer cures. With dynamic lift
    /// it follows the layer's area; a file that cannot hold it writes the
    /// bottom or normal trip instead.
    pub motion: Move,
    pub rle: Vec<u8>,
    pub nonzero: u32,
    pub coverage: f64,
    pub islands: Vec<Island>,
    pub seals_cavity_px: u32,
}

#[derive(Clone, Debug)]
pub struct Slice {
    pub width: u32,
    pub height: u32,
    pub layers: Vec<Layer>,
    pub cured_ml: f32,
    pub weight_g: f32,
    pub seconds: u32,
    pub warnings: Vec<String>,
    /// 224×168 silhouette, row-major gray.
    pub thumbnail: crate::thumbs::Picture,
    /// Interior air summed over the slice, in millilitres.
    pub cavity_ml: f32,
    /// Layers that closed over an interior pocket.
    pub sealed_layers: u32,
    /// Pockets open toward the film and closed below, which pull on every
    /// lift until vented.
    pub cups: Vec<Cup>,
}

pub struct Request<'a> {
    pub solids: &'a [Solid],
    pub drains: &'a [Drain],
    pub machine: Machine,
    pub settings: &'a PrintSettings,
    pub cancel: Option<Arc<AtomicBool>>,
    pub progress: Option<Arc<AtomicU32>>,
}

#[derive(Clone)]
pub(crate) struct Image {
    x0: i32,
    y0: i32,
    width: i32,
    height: i32,
    pixels: Vec<u8>,
}

impl Image {
    fn empty() -> Self {
        Self {
            x0: 0,
            y0: 0,
            width: 0,
            height: 0,
            pixels: Vec::new(),
        }
    }

    fn get(&self, x: i32, y: i32) -> u8 {
        if x < self.x0 || y < self.y0 || x >= self.x0 + self.width || y >= self.y0 + self.height {
            return 0;
        }
        let lx = (x - self.x0) as usize;
        let ly = (y - self.y0) as usize;
        self.pixels[ly * self.width as usize + lx]
    }
}

struct Bits {
    w: usize,
    h: usize,
    data: Vec<u64>,
    /// Inclusive pixel bounds of bits that are currently set.
    dirty: Option<(i32, i32, i32, i32)>,
}

impl Bits {
    fn new(w: usize, h: usize) -> Self {
        let words = (w * h).div_ceil(64);
        Self {
            w,
            h,
            data: vec![0; words],
            dirty: None,
        }
    }

    /// Forget the pixels set since the last clear. Only that rectangle is
    /// written, so a small part does not wipe a full Photon plate every layer.
    fn clear(&mut self) {
        let Some((x0, y0, x1, y1)) = self.dirty.take() else {
            return;
        };
        if self.w == 0 || self.h == 0 || self.data.is_empty() {
            return;
        }
        let x0 = x0.clamp(0, self.w as i32 - 1) as usize;
        let x1 = x1.clamp(0, self.w as i32 - 1) as usize;
        let y0 = y0.clamp(0, self.h as i32 - 1) as usize;
        let y1 = y1.clamp(0, self.h as i32 - 1) as usize;
        for y in y0..=y1 {
            let start = y * self.w + x0;
            let end = y * self.w + x1;
            let first = start / 64;
            let last = (end / 64).min(self.data.len() - 1);
            for word in &mut self.data[first..=last] {
                *word = 0;
            }
        }
    }

    /// Set pixels `x0..x1` of row `y`, a word at a time.
    fn set_run(&mut self, x0: i32, x1: i32, y: i32) {
        let (x0, x1) = (x0.max(0), x1.min(self.w as i32));
        if x0 >= x1 || y < 0 || y as usize >= self.h {
            return;
        }
        let start = y as usize * self.w + x0 as usize;
        let end = y as usize * self.w + x1 as usize;
        let (first, last) = (start / 64, (end - 1) / 64);
        let head = !0u64 << (start % 64);
        let tail = !0u64 >> (63 - (end - 1) % 64);
        if first == last {
            self.data[first] |= head & tail;
        } else {
            self.data[first] |= head;
            for word in &mut self.data[first + 1..last] {
                *word = !0;
            }
            self.data[last] |= tail;
        }
        self.dirty = Some(match self.dirty {
            Some((a, b, c, d)) => (a.min(x0), b.min(y), c.max(x1 - 1), d.max(y)),
            None => (x0, y, x1 - 1, y),
        });
    }

    /// True when any pixel `x0..x1` of row `y` is set.
    fn any_run(&self, x0: i32, x1: i32, y: i32) -> bool {
        let (x0, x1) = (x0.max(0), x1.min(self.w as i32));
        if x0 >= x1 || y < 0 || y as usize >= self.h {
            return false;
        }
        let start = y as usize * self.w + x0 as usize;
        let end = y as usize * self.w + x1 as usize;
        let (first, last) = (start / 64, (end - 1) / 64);
        let head = !0u64 << (start % 64);
        let tail = !0u64 >> (63 - (end - 1) % 64);
        if first == last {
            return self.data[first] & head & tail != 0;
        }
        self.data[first] & head != 0
            || self.data[first + 1..last].iter().any(|&w| w != 0)
            || self.data[last] & tail != 0
    }
}

pub fn slice(req: Request<'_>) -> Result<Slice, String> {
    let settings = req.settings.sanitized();
    let machine = req.machine;
    let shrink = Shrink::of(req.solids, &settings);
    let scaled = shrink.map(|k| (k.solids(req.solids), k.drains(req.drains)));
    let (solids, drains): (&[Solid], &[Drain]) = match &scaled {
        Some((solids, drains)) => (solids, drains),
        None => (req.solids, req.drains),
    };
    if solids.is_empty() {
        return Err("Nothing to slice".into());
    }
    let mut max_z = 0.0f32;
    for solid in solids {
        for v in &solid.vertices {
            max_z = max_z.max(v[2]);
        }
    }
    if max_z <= 0.0 {
        return Err("Everything is below the bed".into());
    }
    let mut warnings = Vec::new();
    if max_z > machine.size_z + 0.05 {
        warnings.push(format!(
            "Plate is {max_z:.1} mm tall · {} stops at {:.0} mm · slice clipped",
            machine.name, machine.size_z
        ));
        max_z = machine.size_z;
    }
    let mut outside = false;
    for solid in solids {
        for v in &solid.vertices {
            if v[0] < -0.05
                || v[1] < -0.05
                || v[0] > machine.size_x + 0.05
                || v[1] > machine.size_y + 0.05
            {
                outside = true;
                break;
            }
        }
    }
    if outside {
        warnings.push(format!(
            "Part of a model hangs off the {:.2} × {:.2} mm plate · clipped",
            machine.size_x, machine.size_y
        ));
    }

    let slabs = heights::plan(solids, &settings, max_z);
    let layer_count = slabs.len() as u32;
    // Sort each mesh once. Every core then walks its own z range forward,
    // instead of re-sorting or clipping triangles that are already behind it.
    let templates: Vec<Sweep> = solids.iter().map(Sweep::build).collect();
    let cores = rayon::current_num_threads().max(1);
    // Several bands per core so a wide base does not leave the top of the
    // model waiting on one thread.
    let bands = cores.saturating_mul(4).min(layer_count as usize).max(1);
    let chunk = (layer_count as usize).div_ceil(bands);
    let ranges: Vec<(u32, u32)> = (0..bands)
        .map(|t| {
            let start = (t * chunk) as u32;
            let end = (((t + 1) * chunk) as u32).min(layer_count);
            (start, end)
        })
        .filter(|(start, end)| start < end)
        .collect();
    let cancel = req.cancel.clone();
    let progress = req.progress.clone();
    let fields = hollow_fields(solids, machine);
    if cancel.as_ref().is_some_and(|c| c.load(Ordering::Relaxed)) {
        return Err("Slice cancelled".into());
    }
    let band = Band {
        solids,
        fields: &fields,
        drains,
        machine,
        settings: &settings,
        slabs: &slabs,
        cancel: &cancel,
        progress: &progress,
    };
    let mut products: Vec<RangeProduct> = ranges
        .into_par_iter()
        .map(|(start, end)| {
            let sweeps: Vec<Sweep> = templates.iter().map(Sweep::fork).collect();
            raster_range(&band, sweeps, start, end)
        })
        .collect::<Result<Vec<_>, String>>()?;
    // Islands and sealed pockets need the previous layer. Each range already
    // did that for its own layers; only the first layer of a later range is
    // still open, and it is one decode per core.
    let mut carry_bits = Bits::new(machine.res_x as usize, machine.res_y as usize);
    let mut carry_enclosed: Vec<(i32, i32, u32)> = Vec::new();
    // Enclosed pixels times their layer's thickness.
    let mut cavity_px_mm = 0.0f64;
    let mut sealed_layers = 0u32;
    let mut carry_map = cups::DarkMap::bed();
    for (range, product) in products.iter_mut().enumerate() {
        if range > 0
            && let Some(first) = product.links.first_mut()
        {
            *first = cups::link(&carry_map, &product.head_map);
        }
        carry_map = std::mem::replace(&mut product.tail_map, cups::DarkMap::empty());
        if let Some(layer) = product.layers.first_mut()
            && layer.boundary
        {
            let img = image_from_rle(&layer.rle, machine.res_x as i32, machine.res_y as i32)?;
            let z = slabs[layer.index as usize].sample;
            if img.width > 0 {
                let spans = lit_spans(&img);
                layer.islands = find_islands(&img, &spans, &carry_bits, machine, z);
                let mut seals = 0u32;
                for (x, y, area) in &carry_enclosed {
                    if img.get(*x, *y) > 0 {
                        seals += *area;
                    }
                }
                layer.seals = seals;
                if seals > 0 {
                    product.sealed += 1;
                }
            }
        }
        carry_bits = std::mem::replace(&mut product.tail_bits, Bits::new(1, 1));
        carry_enclosed = std::mem::take(&mut product.tail_enclosed);
        cavity_px_mm += product.cavity_px_mm;
        sealed_layers += product.sealed;
    }
    let links: Vec<cups::Links> = products
        .iter_mut()
        .flat_map(|product| std::mem::take(&mut product.links))
        .collect();
    let mut last_solid = 0u32;
    let mut raw: Vec<Option<Layer>> = Vec::with_capacity(layer_count as usize);
    for product in products {
        for layer in product.layers {
            if layer.nonzero > 0 {
                last_solid = layer.index;
            }
            raw.push(Some(Layer {
                index: layer.index,
                z_top_mm: layer.z_top_mm,
                thickness_mm: layer.thickness_mm,
                exposure_s: layer.exposure_s,
                motion: settings.layer_move(layer.index),
                rle: layer.rle,
                nonzero: layer.nonzero,
                coverage: layer.coverage,
                islands: layer.islands,
                seals_cavity_px: layer.seals,
            }));
        }
    }
    let mut layers = Vec::with_capacity(layer_count as usize);
    for layer in raw.into_iter().take((last_solid + 1) as usize).flatten() {
        layers.push(layer);
    }
    if layers.is_empty() {
        return Err(
            "No lit pixels · the mesh may be below the bed or inside out · try Flip normals".into(),
        );
    }

    if settings.dynamic_lift {
        apply_dynamic_lift(&mut layers, &settings);
    }
    let pixel_area = (machine.pixel_mm() as f64) * (machine.pixel_mm_y() as f64);
    let mut cured_mm3 = 0.0f64;
    let mut seconds = 0.0f32;
    // Time the trips the printer's own file will hold.
    let support = machine.lift_support(machine.default_format());
    let first_rest = machine.keeps_first_rest(machine.default_format());
    for layer in &layers {
        cured_mm3 += layer.coverage * pixel_area * layer.thickness_mm as f64;
        let trip = support.written(layer.motion, settings.layer_move(layer.index));
        seconds += layer.exposure_s + settings.wait_s() + trip.seconds();
        if first_rest {
            seconds += settings.extra_rest_at(layer.index, layer.z_top_mm);
        }
    }
    let cured_ml = (cured_mm3 / 1000.0) as f32;
    let cavity_ml = (cavity_px_mm * pixel_area / 1000.0) as f32;
    let (cups, sealed_hollows) = cups::find(
        &links[..layers.len().min(links.len())],
        |k| (slabs[k].top - slabs[k].thickness, slabs[k].top),
        pixel_area as f32,
        machine,
    );
    warnings.extend(cups::warning(&cups));
    // A layer closing over a pocket only matters when nothing vents it: a
    // drain near the floor lets resin in and out.
    if sealed_layers > 0 && sealed_hollows > 0 {
        let which = if sealed_layers == 1 {
            "1 layer seals".to_string()
        } else {
            format!("{sealed_layers} layers seal")
        };
        warnings.push(format!(
            "{which} an interior pocket ({cavity_ml:.2} ml of air) · add a drain near the bottom or it can suction onto the film"
        ));
    }
    Ok(Slice {
        width: machine.res_x,
        height: machine.res_y,
        layers,
        cured_ml,
        weight_g: cured_ml * settings.density_g_ml,
        seconds: seconds.round() as u32,
        warnings,
        thumbnail: crate::thumbs::render(solids),
        cavity_ml,
        sealed_layers,
        cups,
    })
}

/// The islands a slice of `req` would find, without making the rest of the
/// slice: no layer files, pockets or picture. Quicker than [`slice`], for
/// checking where supports are still needed.
pub fn islands_only(req: Request<'_>) -> Result<Vec<Island>, String> {
    let settings = req.settings.sanitized();
    let machine = req.machine;
    let shrink = Shrink::of(req.solids, &settings);
    let scaled = shrink.map(|k| (k.solids(req.solids), k.drains(req.drains)));
    let (solids, _): (&[Solid], &[Drain]) = match &scaled {
        Some((solids, drains)) => (solids, drains),
        None => (req.solids, req.drains),
    };
    if solids.is_empty() {
        return Ok(Vec::new());
    }
    let max_z = solids
        .iter()
        .flat_map(|s| s.vertices.iter().map(|v| v[2]))
        .fold(0.0f32, f32::max)
        .min(machine.size_z);
    if max_z <= 0.0 {
        return Ok(Vec::new());
    }
    let slabs = heights::plan(solids, &settings, max_z);
    let layer_count = slabs.len() as u32;
    let templates: Vec<Sweep> = solids.iter().map(Sweep::build).collect();
    let cores = rayon::current_num_threads().max(1);
    let bands = cores.saturating_mul(4).min(layer_count as usize).max(1);
    let chunk = (layer_count as usize).div_ceil(bands);
    let ranges: Vec<(u32, u32)> = (0..bands)
        .map(|t| {
            let start = (t * chunk) as u32;
            (start, (((t + 1) * chunk) as u32).min(layer_count))
        })
        .filter(|(start, end)| start < end)
        .collect();
    let fields = hollow_fields(solids, machine);
    let band = Band {
        solids,
        fields: &fields,
        drains: req.drains,
        machine,
        settings: &settings,
        slabs: &slabs,
        cancel: &req.cancel,
        progress: &req.progress,
    };
    let found: Vec<Vec<Island>> = ranges
        .into_par_iter()
        .map(|(start, end)| {
            let mut sweeps: Vec<Sweep> = templates.iter().map(Sweep::fork).collect();
            let mut below = Bits::new(machine.res_x as usize, machine.res_y as usize);
            let mut spare = Vec::new();
            let mut out = Vec::new();
            // A band starts from the layer under its first, as the slice does.
            for index in start.saturating_sub(1)..end {
                if req
                    .cancel
                    .as_ref()
                    .is_some_and(|c| c.load(Ordering::Relaxed))
                {
                    return Err("Island check cancelled".to_string());
                }
                let image = layer_image(&band, &mut sweeps, index, &mut spare);
                if image.width > 0 {
                    let spans = lit_spans(&image);
                    if index >= start && index > 0 {
                        out.extend(find_islands(
                            &image,
                            &spans,
                            &below,
                            machine,
                            slabs[index as usize].sample,
                        ));
                    }
                    paint_bits(&mut below, &image, &spans);
                } else {
                    below.clear();
                }
                spare = image.pixels;
            }
            Ok(out)
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(found.into_iter().flatten().collect())
}

/// Give each normal layer a trip that follows its cured area: the largest
/// normal layer keeps the full lift, smaller ones lift less and faster.
pub fn apply_dynamic_lift(layers: &mut [Layer], settings: &PrintSettings) {
    let largest = layers
        .iter()
        .filter(|l| l.index >= settings.bottom_layers)
        .map(|l| l.coverage)
        .fold(0.0f64, f64::max);
    for layer in layers.iter_mut() {
        let share = if largest > 0.0 {
            (layer.coverage / largest) as f32
        } else {
            1.0
        };
        layer.motion = settings.dynamic_move(layer.index, share);
    }
}

struct LayerJob {
    index: u32,
    z_top_mm: f32,
    thickness_mm: f32,
    exposure_s: f32,
    rle: Vec<u8>,
    nonzero: u32,
    coverage: f64,
    islands: Vec<Island>,
    seals: u32,
    /// First exposed layer of a range that did not see the previous range.
    boundary: bool,
}

struct RangeProduct {
    layers: Vec<LayerJob>,
    /// Enclosed pixels times their layer's thickness.
    cavity_px_mm: f64,
    sealed: u32,
    tail_bits: Bits,
    tail_enclosed: Vec<(i32, i32, u32)>,
    /// How each layer's pockets meet the layer below. The first layer of a
    /// later range is linked once the range before it is done.
    links: Vec<cups::Links>,
    head_map: cups::DarkMap,
    tail_map: cups::DarkMap,
}

/// The distance field of each hollowed solid, less the negatives stored
/// after it.
fn hollow_fields(solids: &[Solid], machine: Machine) -> Vec<Option<Field>> {
    solids
        .iter()
        .enumerate()
        .map(|(i, solid)| {
            let hollow = solid
                .hollow
                .filter(|h| h.wall_mm > 0.0 && !solid.negative)?;
            let negatives = solids[i + 1..]
                .iter()
                .position(|s| !s.negative)
                .map_or(&solids[i + 1..], |n| &solids[i + 1..i + 1 + n]);
            Field::build(solid, negatives, &hollow, machine)
        })
        .collect()
}

/// What every band of layers reads while it slices: the models, their
/// hollowing fields, the drains, the printer and the settings.
#[derive(Clone, Copy)]
struct Band<'a> {
    solids: &'a [Solid],
    fields: &'a [Option<Field>],
    drains: &'a [Drain],
    machine: Machine,
    settings: &'a PrintSettings,
    /// Where each layer sits.
    slabs: &'a [Slab],
    cancel: &'a Option<Arc<AtomicBool>>,
    progress: &'a Option<Arc<AtomicU32>>,
}

fn raster_range(
    band: &Band,
    mut sweeps: Vec<Sweep>,
    start: u32,
    end: u32,
) -> Result<RangeProduct, String> {
    let Band {
        machine,
        settings,
        slabs,
        cancel,
        progress,
        ..
    } = *band;
    let mut layers = Vec::with_capacity((end - start) as usize);
    let mut prev_solid = Bits::new(machine.res_x as usize, machine.res_y as usize);
    let mut prev_enclosed: Vec<(i32, i32, u32)> = Vec::new();
    let mut cavity_px_mm = 0.0f64;
    let mut sealed = 0u32;
    let mut spare = Vec::new();
    // The bed closes the first layer's pockets. A later range's first
    // layer is linked to the range before it afterwards.
    let mut prev_map = cups::DarkMap::bed();
    let mut head_map = cups::DarkMap::empty();
    let mut links = Vec::with_capacity((end - start) as usize);
    for index in start..end {
        if cancel.as_ref().is_some_and(|c| c.load(Ordering::Relaxed)) {
            return Err("Slice cancelled".into());
        }
        let slab = slabs[index as usize];
        let z = slab.sample;
        let image = layer_image(band, &mut sweeps, index, &mut spare);
        let exposure = settings.exposure_at(index, slab.thickness);
        let boundary = index == start && start > 0 && image.width > 0;
        let mut islands = Vec::new();
        let mut seals = 0u32;
        let here = if image.width > 0 {
            let spans = lit_spans(&image);
            if !boundary && index > 0 {
                islands = find_islands(&image, &spans, &prev_solid, machine, z);
                for (x, y, area) in &prev_enclosed {
                    if image.get(*x, *y) > 0 {
                        seals += *area;
                    }
                }
                if seals > 0 {
                    sealed += 1;
                }
            }
            let pockets = cups::pockets(&image, &spans);
            prev_enclosed = enclosed_of(&pockets);
            cavity_px_mm +=
                prev_enclosed.iter().map(|p| p.2 as f64).sum::<f64>() * slab.thickness as f64;
            paint_bits(&mut prev_solid, &image, &spans);
            cups::DarkMap::layer(&image, spans, pockets)
        } else {
            if index > 0 {
                prev_enclosed.clear();
                prev_solid.clear();
            }
            cups::DarkMap::empty()
        };
        links.push(cups::link(&prev_map, &here));
        if index == start && start > 0 {
            head_map = here.clone();
        }
        prev_map = here;
        let (rle, nonzero, coverage) =
            encode_rle(&image, machine.res_x as i32, machine.res_y as i32);
        layers.push(LayerJob {
            index,
            z_top_mm: slab.top,
            thickness_mm: slab.thickness,
            exposure_s: exposure,
            rle,
            nonzero,
            coverage,
            islands,
            seals,
            boundary,
        });
        spare = image.pixels;
        if let Some(p) = progress {
            p.fetch_add(1, Ordering::Relaxed);
        }
    }
    Ok(RangeProduct {
        layers,
        cavity_px_mm,
        sealed,
        tail_bits: prev_solid,
        tail_enclosed: prev_enclosed,
        links,
        head_map,
        tail_map: prev_map,
    })
}

/// Layer `index` of a slice as it is lit: each model cut on the layer's
/// plane, its negatives and hollow taken out, grown or shrunk, compensated
/// for elephant's foot, blurred and given its grey curve, the drains
/// punched and the supports added.
fn layer_image(band: &Band, sweeps: &mut [Sweep], index: u32, spare: &mut Vec<u8>) -> Image {
    let Band {
        solids,
        fields,
        drains,
        machine,
        settings,
        slabs,
        ..
    } = *band;
    let slab = slabs[index as usize];
    let z = slab.sample;
    let bottom = index < settings.bottom_layers;
    // The burn-in layers' long exposure cures a grey edge into a soft rim:
    // they keep hard edges, with no blur.
    let hard = bottom && settings.aa_exclude_bottom;
    let mut parts = Vec::new();
    // Supports drawn like the models, when they are not kept sharp.
    let mut soft_supports = Vec::new();
    let mut support_parts = Vec::new();
    let mut cursor = 0;
    while cursor < solids.len() {
        if solids[cursor].negative {
            cursor += 1;
            continue;
        }
        let is_support = solids[cursor].support;
        let sharp_support = is_support && settings.aa_exclude_supports;
        let aa = if sharp_support || hard {
            1
        } else {
            settings.anti_alias
        };
        let hollow = solids[cursor].hollow;
        let field = fields[cursor].as_ref();
        let active = sweeps[cursor].activate(z).to_vec();
        let mut part = raster_solid(&solids[cursor], z, machine, aa, &active);
        // Close a one-pixel crack in a noisy mesh. A wider close, or
        // filling every enclosed loop, packs the validation matrix: the
        // line fan becomes a bar and the infinity mark becomes a square.
        // A hollow is cut after this, so that cavity stays empty too.
        if settings.fill_voids && !sharp_support {
            heal_speckles(&mut part, 2);
            fill_pinholes(&mut part, 4);
        }
        cursor += 1;
        while cursor < solids.len() && solids[cursor].negative {
            let active = sweeps[cursor].activate(z).to_vec();
            let cut = raster_solid(&solids[cursor], z, machine, aa, &active);
            blit_sub(&mut part, &cut);
            cursor += 1;
        }
        if let (Some(hollow), Some(field)) = (hollow, field) {
            let cap =
                z <= hollow.z_min + hollow.bottom_cap_mm || z >= hollow.z_max - hollow.top_cap_mm;
            if !cap {
                field.carve(&mut part, &hollow, machine, z);
            }
        }
        if sharp_support {
            support_parts.push(part);
        } else if is_support {
            soft_supports.push(part);
        } else {
            parts.push(part);
        }
    }
    let foot = settings.elephant_foot_factor(index);
    // Grow or shrink the cured shape, pull the first layers' edge in
    // against elephant's foot, blur, and give the edge its grey curve. The
    // drains are punched after all that, so a hole stays the diameter you
    // asked for and its rim is not blurred.
    // A dimmed foot is lit last, so the grey curve cannot brighten or cut
    // the band it dims.
    // The grey steps an edge moved by part of a pixel is shaded in.
    let levels = if hard {
        1
    } else {
        aa_level(settings.anti_alias)
    };
    let finish = |image: &mut Image, support: bool| {
        offset_image(image, settings.xy_offset_mm, machine, levels);
        let footed = foot > 0.0 && !(support && settings.elephant_foot_exclude_supports);
        if footed {
            elephant_foot(
                image,
                settings,
                index,
                foot,
                machine,
                FootStage::Inset,
                levels,
            );
        }
        if settings.image_blur > 0 && !hard {
            blur_image(image, settings, machine);
        }
        if let Some(curve) = gray_curve(settings, bottom, !support) {
            for p in image.pixels.iter_mut() {
                *p = curve[*p as usize];
            }
        }
        if footed {
            elephant_foot(
                image,
                settings,
                index,
                foot,
                machine,
                FootStage::Dim,
                levels,
            );
        }
    };
    let mut image = merge_max(parts, spare);
    finish(&mut image, false);
    if !soft_supports.is_empty() {
        let mut soft = merge_max(soft_supports, &mut Vec::new());
        finish(&mut soft, true);
        blit_max(&mut image, &soft);
    }
    apply_drains(&mut image, drains, z, machine);
    if !support_parts.is_empty() {
        if image.width > 0 {
            support_parts.push(image);
        }
        image = merge_max(support_parts, spare);
    }
    image
}

/// Triangles sorted by the lowest vertex so a layer can skip the rest of a tall mesh.
struct Sweep {
    zmin: Arc<[f32]>,
    zmax: Arc<[f32]>,
    order: Arc<[u32]>,
    cursor: usize,
    active: Vec<u32>,
}

impl Sweep {
    fn build(solid: &Solid) -> Self {
        let n = solid.indices.len() / 3;
        let mut zmin = Vec::with_capacity(n);
        let mut zmax = Vec::with_capacity(n);
        let verts = &solid.vertices;
        for tri in solid.indices.chunks_exact(3) {
            let z_of = |i: u32| verts.get(i as usize).map(|v| v[2]).unwrap_or(f32::NAN);
            let z0 = z_of(tri[0]);
            let z1 = z_of(tri[1]);
            let z2 = z_of(tri[2]);
            if z0.is_finite() && z1.is_finite() && z2.is_finite() {
                zmin.push(z0.min(z1).min(z2));
                zmax.push(z0.max(z1).max(z2));
            } else {
                zmin.push(f32::INFINITY);
                zmax.push(f32::NEG_INFINITY);
            }
        }
        let mut order: Vec<u32> = (0..n as u32).collect();
        order.sort_by(|&a, &b| zmin[a as usize].total_cmp(&zmin[b as usize]));
        Self {
            zmin: zmin.into(),
            zmax: zmax.into(),
            order: order.into(),
            cursor: 0,
            active: Vec::new(),
        }
    }

    fn fork(&self) -> Self {
        Self {
            zmin: Arc::clone(&self.zmin),
            zmax: Arc::clone(&self.zmax),
            order: Arc::clone(&self.order),
            cursor: 0,
            active: Vec::new(),
        }
    }

    /// Triangles with a vertex below `z` and a vertex on or above it.
    /// That is the same test `clip_triangle` uses (`z` counts as above).
    fn activate(&mut self, z: f32) -> &[u32] {
        while self.cursor < self.order.len() {
            let i = self.order[self.cursor] as usize;
            if self.zmin[i] >= z {
                break;
            }
            if self.zmax[i] >= z {
                self.active.push(self.order[self.cursor]);
            }
            self.cursor += 1;
        }
        let zmax = &self.zmax;
        self.active.retain(|&i| zmax[i as usize] >= z);
        &self.active
    }
}

fn raster_solid(solid: &Solid, z: f32, machine: Machine, aa: u8, tris: &[u32]) -> Image {
    if solid.watertight {
        let mut segs = clip_tris_oriented(solid, z, machine, tris);
        stitch_oriented(&mut segs);
        return fill_nonzero(&segs, machine, aa);
    }
    let mut segs = clip_tris(solid, z, machine, tris);
    stitch_open_ends(&mut segs);
    // Each closed outline is filled on its own. An outline that sits inside
    // another is a hole (the infinity mark, a pin hole, a letter counter).
    // Two supports that merely overlap are not one inside the other, so the
    // overlap stays solid instead of leaving a one-layer gap.
    fill_components(&segs, machine, aa)
}

fn fill_components(segs: &[([f32; 2], [f32; 2])], machine: Machine, aa: u8) -> Image {
    if segs.len() <= 1 {
        return fill_segments(segs, machine, aa);
    }
    let n = segs.len();
    let mut parent: Vec<usize> = (0..n).collect();
    let mut rank = vec![0u8; n];
    let quant = |p: [f32; 2]| ((p[0] * 2.0).round() as i32, (p[1] * 2.0).round() as i32);
    let mut ends: HashMap<(i32, i32), usize> = HashMap::with_capacity(n);
    for (i, (a, b)) in segs.iter().copied().enumerate() {
        for p in [a, b] {
            let key = quant(p);
            if let Some(&other) = ends.get(&key) {
                union_seg(&mut parent, &mut rank, i, other);
            } else {
                ends.insert(key, i);
            }
        }
    }
    let first = find_seg(&mut parent, 0);
    let mut split = false;
    for i in 1..n {
        if find_seg(&mut parent, i) != first {
            split = true;
            break;
        }
    }
    if !split {
        return fill_segments(segs, machine, aa);
    }
    let mut groups: Vec<Vec<([f32; 2], [f32; 2])>> = Vec::new();
    let mut slot: HashMap<usize, usize> = HashMap::new();
    for (i, &seg) in segs.iter().enumerate() {
        let root = find_seg(&mut parent, i);
        let index = *slot.entry(root).or_insert_with(|| {
            groups.push(Vec::new());
            groups.len() - 1
        });
        groups[index].push(seg);
    }
    let parts: Vec<Image> = groups
        .iter()
        .map(|group| fill_segments(group, machine, aa))
        .collect();
    let mut order: Vec<usize> = (0..parts.len()).collect();
    let counts: Vec<u32> = parts.iter().map(nonzero_count).collect();
    order.sort_by(|&a, &b| counts[b].cmp(&counts[a]).then(a.cmp(&b)));
    let mut placed: Vec<usize> = Vec::new();
    let mut image = Image::empty();
    for index in order {
        if counts[index] == 0 {
            continue;
        }
        let depth = placed
            .iter()
            .filter(|&&other| covered_by(&parts[other], &parts[index], counts[index]))
            .count();
        if depth % 2 == 0 {
            blit_max(&mut image, &parts[index]);
        } else {
            blit_sub(&mut image, &parts[index]);
        }
        placed.push(index);
    }
    image
}

fn nonzero_count(img: &Image) -> u32 {
    img.pixels.iter().filter(|px| **px > 0).count() as u32
}

/// True when almost every painted pixel of `inner` is already painted in `outer`.
/// A hole passes. Two supports that only cross do not.
/// Whether `inner`, with `lit` pixels on, lies inside `outer`: nine tenths
/// of its pixels on `outer`'s.
fn covered_by(outer: &Image, inner: &Image, lit: u32) -> bool {
    if outer.width == 0 || inner.width == 0 || lit == 0 {
        return false;
    }
    // Most outlines of a layer lie well apart. Only the part of `inner` in
    // `outer`'s box can be on it, so when that part is smaller than nine
    // tenths of its pixels, no pixel needs a look.
    let x0 = outer.x0.max(inner.x0);
    let y0 = outer.y0.max(inner.y0);
    let x1 = (outer.x0 + outer.width).min(inner.x0 + inner.width);
    let y1 = (outer.y0 + outer.height).min(inner.y0 + inner.height);
    if x1 <= x0 || y1 <= y0 {
        return false;
    }
    let shared = i64::from(x1 - x0) * i64::from(y1 - y0);
    if shared * 10 < i64::from(lit) * 9 {
        return false;
    }
    let mut on = 0u32;
    let mut hit = 0u32;
    for y in 0..inner.height {
        let row = (y * inner.width) as usize;
        for x in 0..inner.width {
            if inner.pixels[row + x as usize] == 0 {
                continue;
            }
            on += 1;
            if outer.get(inner.x0 + x, inner.y0 + y) > 0 {
                hit += 1;
            }
        }
    }
    on > 0 && hit * 10 >= on * 9
}

fn find_seg(parent: &mut [usize], mut i: usize) -> usize {
    while parent[i] != i {
        parent[i] = parent[parent[i]];
        i = parent[i];
    }
    i
}

fn union_seg(parent: &mut [usize], rank: &mut [u8], a: usize, b: usize) {
    let mut a = find_seg(parent, a);
    let mut b = find_seg(parent, b);
    if a == b {
        return;
    }
    if rank[a] < rank[b] {
        std::mem::swap(&mut a, &mut b);
    }
    parent[b] = a;
    if rank[a] == rank[b] {
        rank[a] = rank[a].saturating_add(1);
    }
}

fn clip_tris(solid: &Solid, z: f32, machine: Machine, tris: &[u32]) -> Vec<([f32; 2], [f32; 2])> {
    let verts = &solid.vertices;
    let indices = &solid.indices;
    let one = |ti: u32| -> Option<([f32; 2], [f32; 2])> {
        let base = ti as usize * 3;
        if base + 2 >= indices.len() {
            return None;
        }
        let a = *verts.get(indices[base] as usize)?;
        let b = *verts.get(indices[base + 1] as usize)?;
        let c = *verts.get(indices[base + 2] as usize)?;
        let seg = clip_triangle(a, b, c, z)?;
        let p0 = snap_px(to_px(seg.0, machine));
        let p1 = snap_px(to_px(seg.1, machine));
        if (p0[0] - p1[0]).abs() + (p0[1] - p1[1]).abs() > 1e-5 {
            Some((p0, p1))
        } else {
            None
        }
    };
    // Order is preserved so a cracked contour still stitches the same way.
    // A layer worker is already on a rayon thread. Nested row or triangle
    // pools only fight that and make a tall slice slower.
    let nested = rayon::current_thread_index().is_some();
    if !nested && tris.len() >= 4096 {
        tris.par_iter().copied().filter_map(one).collect()
    } else {
        tris.iter().copied().filter_map(one).collect()
    }
}

fn snap_px(p: [f32; 2]) -> [f32; 2] {
    const Q: f32 = 32.0;
    [(p[0] * Q).round() / Q, (p[1] * Q).round() / Q]
}

/// Join contour ends that nearly meet. A sculpt often has a crack a pixel or
/// two wide; even-odd fill turns that into a missing line through the layer.
fn stitch_open_ends(segs: &mut Vec<([f32; 2], [f32; 2])>) {
    const GAP: f32 = 2.5;
    const ALREADY: f32 = 0.4;
    if segs.len() < 2 || segs.len() > 1_500_000 {
        return;
    }
    let cell = GAP;
    let key = |p: [f32; 2]| ((p[0] / cell).floor() as i32, (p[1] / cell).floor() as i32);
    let mut grid: HashMap<(i32, i32), Vec<usize>> = HashMap::new();
    for (i, (a, b)) in segs.iter().enumerate() {
        grid.entry(key(*a)).or_default().push(i * 2);
        grid.entry(key(*b)).or_default().push(i * 2 + 1);
    }
    let ends: Vec<[f32; 2]> = segs.iter().flat_map(|(a, b)| [*a, *b]).collect();
    let nearest = |id: usize, p: [f32; 2]| -> Option<f32> {
        let (cx, cy) = key(p);
        let mut best = f32::MAX;
        for dy in -1..=1 {
            for dx in -1..=1 {
                let Some(bucket) = grid.get(&(cx + dx, cy + dy)) else {
                    continue;
                };
                for &other in bucket {
                    if other == id || other == id ^ 1 {
                        continue;
                    }
                    let q = ends[other];
                    let d2 = (p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2);
                    if d2 < best {
                        best = d2;
                    }
                }
            }
        }
        if best < f32::MAX { Some(best) } else { None }
    };
    let mut open = Vec::new();
    for (id, p) in ends.iter().copied().enumerate() {
        match nearest(id, p) {
            None => open.push(id),
            Some(d2) => {
                let d = d2.sqrt();
                if d > ALREADY && d <= GAP {
                    open.push(id);
                }
            }
        }
    }
    if open.len() > 8_000 {
        return;
    }
    let mut used = vec![false; open.len()];
    let mut extra = Vec::new();
    for i in 0..open.len() {
        if used[i] {
            continue;
        }
        let p = ends[open[i]];
        let mut best: Option<(usize, f32)> = None;
        for j in (i + 1)..open.len() {
            if used[j] {
                continue;
            }
            let q = ends[open[j]];
            let d2 = (p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2);
            if d2 > ALREADY * ALREADY
                && d2 <= GAP * GAP
                && best.map(|(_, bd)| d2 < bd).unwrap_or(true)
            {
                best = Some((j, d2));
            }
        }
        if let Some((j, _)) = best {
            used[i] = true;
            used[j] = true;
            extra.push((p, ends[open[j]]));
        }
    }
    segs.extend(extra);
}

/// Which axes of the exposure file are opposite the plate.
///
/// The preview shows the part the way the top view does: +X to the right,
/// +Y toward the top of the screen. The file may be rotated or mirrored for
/// the printer. `flip_x` means file column 0 is the right of the plate.
/// `flip_y` means file row 0 is the bottom of the plate.
pub fn plate_axis_flips(machine: Machine) -> (bool, bool) {
    let [fx, fy] = to_px(
        [0.5 * machine.pixel_mm(), 0.5 * machine.pixel_mm_y()],
        machine,
    );
    let flip_x = fx > machine.res_x as f32 * 0.5;
    // Low model Y in the top half of the file means row 0 is the near edge.
    // The preview puts +Y at the top, so that image is flipped.
    let flip_y = fy < machine.res_y as f32 * 0.5;
    (flip_x, flip_y)
}

/// Turn an exposure bitmap into plate orientation. Pixel `(0, 0)` is the
/// minimum X at the back of the bed (+Y), matching a top view.
pub fn orient_gray_to_plate(src: &[u8], width: u32, height: u32, machine: Machine) -> Vec<u8> {
    let (flip_x, flip_y) = plate_axis_flips(machine);
    let w = width as usize;
    let h = height as usize;
    if src.len() < w.saturating_mul(h) || w == 0 || h == 0 {
        return Vec::new();
    }
    if !flip_x && !flip_y {
        return src[..w * h].to_vec();
    }
    let mut out = vec![0u8; w * h];
    for sy in 0..h {
        let fy = if flip_y { h - 1 - sy } else { sy };
        let src_row = fy * w;
        let dst_row = sy * w;
        if flip_x {
            for sx in 0..w {
                out[dst_row + sx] = src[src_row + (w - 1 - sx)];
            }
        } else {
            out[dst_row..dst_row + w].copy_from_slice(&src[src_row..src_row + w]);
        }
    }
    out
}

/// Flip a tightly packed RGBA image the same way as `orient_gray_to_plate`.
pub fn flip_rgba(rgba: &mut [u8], width: u32, height: u32, flip_x: bool, flip_y: bool) {
    let w = width as usize;
    let h = height as usize;
    if (!flip_x && !flip_y) || rgba.len() < w.saturating_mul(h).saturating_mul(4) {
        return;
    }
    if flip_y {
        for y in 0..h / 2 {
            let a = y * w * 4;
            let b = (h - 1 - y) * w * 4;
            for i in 0..w * 4 {
                rgba.swap(a + i, b + i);
            }
        }
    }
    if flip_x {
        for y in 0..h {
            let row = y * w * 4;
            for x in 0..w / 2 {
                let a = row + x * 4;
                let b = row + (w - 1 - x) * 4;
                for i in 0..4 {
                    rgba.swap(a + i, b + i);
                }
            }
        }
    }
}

/// Move an island box into the same plate pixels as `orient_gray_to_plate`.
pub fn orient_bbox_to_plate(bbox: [i32; 4], width: i32, height: i32, machine: Machine) -> [i32; 4] {
    let (flip_x, flip_y) = plate_axis_flips(machine);
    let (x0, x1) = if flip_x {
        (width - 1 - bbox[2], width - 1 - bbox[0])
    } else {
        (bbox[0], bbox[2])
    };
    let (y0, y1) = if flip_y {
        (height - 1 - bbox[3], height - 1 - bbox[1])
    } else {
        (bbox[1], bbox[3])
    };
    [x0, y0, x1, y1]
}

pub(crate) fn to_px(p: [f32; 2], machine: Machine) -> [f32; 2] {
    let w = machine.res_x as f32;
    let h = machine.res_y as f32;
    let mut x = p[0] / machine.pixel_mm();
    let mut y = p[1] / machine.pixel_mm_y();
    if machine.mirror_x {
        x = w - x;
    }
    if machine.mirror_y {
        y = h - y;
    }
    if machine.rotate_180 {
        x = w - x;
        y = h - y;
    }
    [x, y]
}

pub(crate) fn from_px(x: f32, y: f32, machine: Machine) -> [f32; 2] {
    let w = machine.res_x as f32;
    let h = machine.res_y as f32;
    let mut px = x;
    let mut py = y;
    if machine.rotate_180 {
        px = w - px;
        py = h - py;
    }
    if machine.mirror_x {
        px = w - px;
    }
    if machine.mirror_y {
        py = h - py;
    }
    [px * machine.pixel_mm(), py * machine.pixel_mm_y()]
}

/// Intersection of a triangle with a horizontal plane.
///
/// A vertex that lands exactly on the plane counts as above it. The wall under
/// a flat face then emits that edge, and the face itself does not emit it a
/// second time. Treating the hit as "on the plane, drop it" left a missing
/// scanline whenever a vertex sat on the layer.
/// Cut segments that keep the triangle's facing: walking from the first
/// point to the second, the outside of the shell is on the right (in plate
/// millimetres, before any mirror). A mirror flips every loop the same way,
/// so the non-zero rule is unaffected.
fn clip_tris_oriented(
    solid: &Solid,
    z: f32,
    machine: Machine,
    tris: &[u32],
) -> Vec<([f32; 2], [f32; 2])> {
    let verts = &solid.vertices;
    let indices = &solid.indices;
    let one = |ti: u32| -> Option<([f32; 2], [f32; 2])> {
        let base = ti as usize * 3;
        if base + 2 >= indices.len() {
            return None;
        }
        let a = *verts.get(indices[base] as usize)?;
        let b = *verts.get(indices[base + 1] as usize)?;
        let c = *verts.get(indices[base + 2] as usize)?;
        let (mut p, mut q) = clip_triangle(a, b, c, z)?;
        // Face normal (x, y) only; z does not matter for the cut direction.
        let e1 = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
        let e2 = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
        let nx = e1[1] * e2[2] - e1[2] * e2[1];
        let ny = e1[2] * e2[0] - e1[0] * e2[2];
        // Up × n is the direction that keeps the outside on the right.
        let want = [-ny, nx];
        if (q[0] - p[0]) * want[0] + (q[1] - p[1]) * want[1] < 0.0 {
            std::mem::swap(&mut p, &mut q);
        }
        let p0 = to_px(p, machine);
        let p1 = to_px(q, machine);
        if (p0[0] - p1[0]).abs() + (p0[1] - p1[1]).abs() > 1e-6 {
            Some((p0, p1))
        } else {
            None
        }
    };
    let nested = rayon::current_thread_index().is_some();
    if !nested && tris.len() >= 4096 {
        tris.par_iter().copied().filter_map(one).collect()
    } else {
        tris.iter().copied().filter_map(one).collect()
    }
}

/// Bridge the loose ends of an oriented outline. Where a crack in the mesh
/// leaves an outline open, the end of one run is joined to the nearest start
/// of another within a few pixels, keeping the direction of travel, so every
/// row still winds back to zero.
fn stitch_oriented(segs: &mut Vec<([f32; 2], [f32; 2])>) {
    const GAP: f32 = 2.5;
    if segs.len() < 2 || segs.len() > 2_000_000 {
        return;
    }
    let q = |p: [f32; 2]| ((p[0] * 256.0).round() as i64, (p[1] * 256.0).round() as i64);
    // Starts minus ends at each point: positive is a start nothing leads
    // into, negative an end nothing leaves.
    let mut net: HashMap<(i64, i64), (i32, [f32; 2])> = HashMap::with_capacity(segs.len());
    for (a, b) in segs.iter() {
        net.entry(q(*a)).or_insert((0, *a)).0 += 1;
        net.entry(q(*b)).or_insert((0, *b)).0 -= 1;
    }
    let mut ends: Vec<[f32; 2]> = Vec::new();
    let mut starts: Vec<[f32; 2]> = Vec::new();
    for (count, p) in net.values() {
        for _ in 0..count.unsigned_abs().min(4) {
            if *count < 0 {
                ends.push(*p);
            } else {
                starts.push(*p);
            }
        }
    }
    if ends.is_empty() || starts.is_empty() || ends.len() > 20_000 {
        return;
    }
    let cell = GAP;
    let key = |p: [f32; 2]| ((p[0] / cell).floor() as i32, (p[1] / cell).floor() as i32);
    let mut grid: HashMap<(i32, i32), Vec<usize>> = HashMap::new();
    for (i, p) in starts.iter().enumerate() {
        grid.entry(key(*p)).or_default().push(i);
    }
    // Shortest bridges first, so two cracks next to each other pair up right.
    let mut pairs: Vec<(f32, usize, usize)> = Vec::new();
    for (e, p) in ends.iter().enumerate() {
        let (cx, cy) = key(*p);
        for dy in -1..=1 {
            for dx in -1..=1 {
                if let Some(list) = grid.get(&(cx + dx, cy + dy)) {
                    for &s in list {
                        let t = starts[s];
                        let d2 = (p[0] - t[0]).powi(2) + (p[1] - t[1]).powi(2);
                        if d2 <= GAP * GAP {
                            pairs.push((d2, e, s));
                        }
                    }
                }
            }
        }
    }
    pairs.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut end_used = vec![false; ends.len()];
    let mut start_used = vec![false; starts.len()];
    for (_, e, s) in pairs {
        if end_used[e] || start_used[s] {
            continue;
        }
        end_used[e] = true;
        start_used[s] = true;
        if ends[e] != starts[s] {
            segs.push((ends[e], starts[s]));
        }
    }
}

/// Scanline fill by winding number: a pixel is lit when the oriented loops
/// around it do not cancel out. Shells that overlap stay one solid.
fn fill_nonzero(segs: &[([f32; 2], [f32; 2])], machine: Machine, aa: u8) -> Image {
    if segs.len() < 2 {
        return Image::empty();
    }
    let Some(frame) = Frame::around(segs, machine) else {
        return Image::empty();
    };
    let edges = frame.buckets(segs, true);
    let mut hits: Vec<(f32, i32)> = Vec::new();
    frame.fill(&edges, aa_level(aa), |active, y, spans| {
        nonzero_spans(active, y, &mut hits, spans)
    })
}

/// The pixels a slice outline covers: its box on the plate, with a margin.
struct Frame {
    x0: i32,
    y0: i32,
    width: i32,
    height: i32,
}

/// One edge of an outline as a scanline fill sees it.
#[derive(Clone, Copy)]
struct Edge {
    ax: f32,
    ay: f32,
    bx: f32,
    by: f32,
    y_lo: f32,
    y_hi: f32,
    wind: i32,
}

impl Frame {
    fn around(segs: &[([f32; 2], [f32; 2])], machine: Machine) -> Option<Frame> {
        let mut min_x = f32::MAX;
        let mut min_y = f32::MAX;
        let mut max_x = f32::MIN;
        let mut max_y = f32::MIN;
        for (a, b) in segs {
            min_x = min_x.min(a[0]).min(b[0]);
            min_y = min_y.min(a[1]).min(b[1]);
            max_x = max_x.max(a[0]).max(b[0]);
            max_y = max_y.max(a[1]).max(b[1]);
        }
        let x0 = (min_x.floor() as i32 - 2).clamp(0, machine.res_x as i32);
        let y0 = (min_y.floor() as i32 - 2).clamp(0, machine.res_y as i32);
        let x1 = (max_x.ceil() as i32 + 3).clamp(0, machine.res_x as i32);
        let y1 = (max_y.ceil() as i32 + 3).clamp(0, machine.res_y as i32);
        (x1 > x0 && y1 > y0).then_some(Frame {
            x0,
            y0,
            width: x1 - x0,
            height: y1 - y0,
        })
    }

    /// The edges by the first pixel row each reaches into. Every scanline
    /// tests an edge again, so one that starts or ends inside a row counts
    /// on that row's lower or upper scanlines only.
    fn buckets(&self, segs: &[([f32; 2], [f32; 2])], wound: bool) -> Vec<Vec<Edge>> {
        let y0f = self.y0 as f32;
        let mut buckets: Vec<Vec<Edge>> = vec![Vec::new(); self.height as usize];
        for (a, b) in segs {
            let y_lo = a[1].min(b[1]);
            let y_hi = a[1].max(b[1]);
            if y_hi - y_lo < 1e-8 || y_hi <= y0f {
                continue;
            }
            let row = ((y_lo - y0f).floor() as i32).max(0);
            if row >= self.height {
                continue;
            }
            buckets[row as usize].push(Edge {
                ax: a[0],
                ay: a[1],
                bx: b[0],
                by: b[1],
                y_lo,
                y_hi,
                wind: if !wound || b[1] > a[1] { 1 } else { -1 },
            });
        }
        buckets
    }

    /// Fills the frame row by row from `spans`, which lists where a
    /// scanline at height `y` is inside the outline. Without anti-aliasing
    /// a pixel is lit when the scanline through its middle is inside it.
    /// With it, `aa` scanlines cross each row and a pixel's grey is how much
    /// of it they cover, so an edge gets grey pixels whichever way it runs:
    /// one scanline through the middle only shades the edges that run up
    /// and down the plate, and leaves those running across it stepped.
    fn fill(
        &self,
        buckets: &[Vec<Edge>],
        aa: u8,
        mut spans: impl FnMut(&[Edge], f32, &mut Vec<(f32, f32)>),
    ) -> Image {
        let (width, height) = (self.width, self.height);
        let mut pixels = vec![0u8; (width * height) as usize];
        let y0f = self.y0 as f32;
        let scans = if aa > 1 { aa as usize } else { 1 };
        let mut cover = (aa > 1).then(|| RowCover::new(width as usize));
        let mut active: Vec<Edge> = Vec::new();
        let mut found: Vec<(f32, f32)> = Vec::new();
        for row in 0..height {
            let top = y0f + row as f32;
            active.retain(|e| e.y_hi > top);
            active.extend_from_slice(&buckets[row as usize]);
            if active.is_empty() {
                continue;
            }
            for k in 0..scans {
                let y = top + (k as f32 + 0.5) / scans as f32;
                spans(&active, y, &mut found);
                for &(s, e) in &found {
                    match cover.as_mut() {
                        Some(c) => c.add(s - self.x0 as f32, e - self.x0 as f32),
                        None => paint_span(&mut pixels, width, self.x0, row, s, e, 1),
                    }
                }
            }
            if let Some(c) = cover.as_mut() {
                let base = row as usize * width as usize;
                c.flush(&mut pixels[base..base + width as usize], aa);
            }
        }
        Image {
            x0: self.x0,
            y0: self.y0,
            width,
            height,
            pixels,
        }
    }
}

/// 2, 4 or 8 grey steps, or 1 for hard edges.
fn aa_level(aa: u8) -> u8 {
    match aa {
        2 => 2,
        4 => 4,
        8 => 8,
        _ => 1,
    }
}

/// Where the scanline at `y` is inside the outline by winding number. An
/// outline the scanline crosses that is still open pairs the crossings
/// instead, which is what the forgiving fill does.
fn nonzero_spans(active: &[Edge], y: f32, hits: &mut Vec<(f32, i32)>, spans: &mut Vec<(f32, f32)>) {
    hits.clear();
    spans.clear();
    for e in active {
        if y >= e.y_lo && y < e.y_hi {
            let t = (y - e.ay) / (e.by - e.ay);
            hits.push((e.ax + t * (e.bx - e.ax), e.wind));
        }
    }
    if hits.len() < 2 {
        return;
    }
    // Crossings at the same place light nothing between them, in either
    // order, so the faster unstable sort draws the same pixels.
    hits.sort_unstable_by(|p, q| p.0.total_cmp(&q.0));
    let balance: i32 = hits.iter().map(|h| h.1).sum();
    if balance != 0 {
        let mut i = 0;
        while i + 1 < hits.len() {
            spans.push((hits[i].0, hits[i + 1].0));
            i += 2;
        }
        return;
    }
    let mut winding = 0i32;
    let mut start = 0.0f32;
    for &(x, wind) in hits.iter() {
        let was = winding != 0;
        winding += wind;
        let now = winding != 0;
        if !was && now {
            start = x;
        } else if was && !now {
            spans.push((start, x));
        }
    }
}

/// Where the scanline at `y` is inside the outline, even-odd across unique
/// crossings. A sculpted STL often has flipped or doubled faces; non-zero
/// winding turns those into empty stripes. Each model is filled on its own
/// and then unioned, so two objects that overlap still print as one solid.
///
/// Only exact duplicate hits are merged. A wider merge was collapsing two
/// real walls into one crossing and leaving the rest of that scanline blank.
fn even_odd_spans(
    active: &[Edge],
    y: f32,
    xs: &mut Vec<f32>,
    crossings: &mut Vec<f32>,
    spans: &mut Vec<(f32, f32)>,
) {
    xs.clear();
    spans.clear();
    for e in active {
        if y >= e.y_lo && y < e.y_hi {
            let denom = e.by - e.ay;
            if denom.abs() < 1e-12 {
                continue;
            }
            let t = (y - e.ay) / denom;
            xs.push(e.ax + t * (e.bx - e.ax));
        }
    }
    if xs.is_empty() {
        return;
    }
    xs.sort_unstable_by(|p, q| p.total_cmp(q));
    crossings.clear();
    for &x in xs.iter() {
        if let Some(prev) = crossings.last()
            && (x - *prev).abs() < 0.02
        {
            continue;
        }
        crossings.push(x);
    }
    // An odd count is a tangent or a cracked edge, not a license to pair
    // this shape with the next one. A near-duplicate is dropped. Anything
    // else, the most isolated hit is the stray, and removing a real wall
    // instead would paint a line across the gap.
    repair_odd_crossings(crossings);
    if crossings.len() < 2 {
        return;
    }
    let mut i = 0;
    while i + 1 < crossings.len() {
        spans.push((crossings[i], crossings[i + 1]));
        i += 2;
    }
}

/// The light one pixel row gathers from several scanlines across it:
/// whole pixels inside a span on a running tally, the pixels where a span
/// ends by how much of them it covers. Only the stretch of the row the
/// spans touched is visited, so a wide plate costs no more than the spans.
struct RowCover {
    full: Vec<i32>,
    part: Vec<f32>,
    lo: usize,
    top: usize,
}

impl RowCover {
    fn new(width: usize) -> Self {
        Self {
            full: vec![0; width + 1],
            part: vec![0.0; width],
            lo: usize::MAX,
            top: 0,
        }
    }

    /// Adds the span from `s` to `e`, in pixels from the row's left end.
    fn add(&mut self, s: f32, e: f32) {
        let w = self.part.len();
        if w == 0 {
            return;
        }
        let s = s.max(0.0);
        let e = e.min(w as f32);
        if e.partial_cmp(&s) != Some(std::cmp::Ordering::Greater) {
            return;
        }
        let si = (s.floor() as usize).min(w - 1);
        let ei = (e.floor() as usize).min(w);
        self.lo = self.lo.min(si);
        self.top = self.top.max(ei);
        if si == ei {
            self.part[si] += e - s;
            return;
        }
        self.part[si] += (si + 1) as f32 - s;
        if ei > si + 1 {
            self.full[si + 1] += 1;
            self.full[ei] -= 1;
        }
        if ei < w {
            self.part[ei] += e - ei as f32;
        }
    }

    /// Writes the row as `aa` grey steps, the brighter where a pixel is
    /// already lit, and clears what it used for the next row.
    fn flush(&mut self, row: &mut [u8], aa: u8) {
        if self.lo == usize::MAX {
            return;
        }
        let w = self.part.len();
        let n = aa as f32;
        let mut run = 0i32;
        for x in self.lo..=self.top {
            run += self.full[x];
            self.full[x] = 0;
            if x < w {
                let c = ((run as f32 + self.part[x]) / n).clamp(0.0, 1.0);
                self.part[x] = 0.0;
                let v = ((c * n).round() / n * 255.0).round() as u8;
                if v > row[x] {
                    row[x] = v;
                }
            }
        }
        self.lo = usize::MAX;
        self.top = 0;
    }
}

fn clip_triangle(v0: [f32; 3], v1: [f32; 3], v2: [f32; 3], z: f32) -> Option<([f32; 2], [f32; 2])> {
    let vs = [v0, v1, v2];
    let above = |v: [f32; 3]| v[2] >= z;
    let mut pts = Vec::with_capacity(3);
    for i in 0..3 {
        let mut a = vs[i];
        let mut b = vs[(i + 1) % 3];
        if above(a) == above(b) {
            continue;
        }
        // Interpolate from the same end in both faces that share this edge,
        // so their cut points are bit for bit the same and the outline closes.
        if (b[2], b[0], b[1]) < (a[2], a[0], a[1]) {
            std::mem::swap(&mut a, &mut b);
        }
        let denom = b[2] - a[2];
        if denom.abs() < 1e-12 {
            continue;
        }
        let t = ((z - a[2]) / denom).clamp(0.0, 1.0);
        pts.push([a[0] + t * (b[0] - a[0]), a[1] + t * (b[1] - a[1])]);
    }
    if pts.len() < 2 {
        return None;
    }
    let p0 = pts[0];
    let p1 = pts[pts.len() - 1];
    if (p0[0] - p1[0]).abs() + (p0[1] - p1[1]).abs() < 1e-6 {
        None
    } else {
        Some((p0, p1))
    }
}

fn fill_segments(segs: &[([f32; 2], [f32; 2])], machine: Machine, aa: u8) -> Image {
    if segs.is_empty() {
        return Image::empty();
    }
    let Some(frame) = Frame::around(segs, machine) else {
        return Image::empty();
    };
    let edges = frame.buckets(segs, false);
    let mut xs: Vec<f32> = Vec::new();
    let mut crossings: Vec<f32> = Vec::new();
    let mut img = frame.fill(&edges, aa_level(aa), |active, y, spans| {
        even_odd_spans(active, y, &mut xs, &mut crossings, spans)
    });
    seal_hairlines(&mut img.pixels, img.width, img.height);
    img
}

/// 0x80 in each byte of `x` that is zero, and nothing in the others.
#[inline]
fn zero_bytes(x: u64) -> u64 {
    const LOW7: u64 = 0x7f7f_7f7f_7f7f_7f7f;
    !((x & LOW7).wrapping_add(LOW7) | x | LOW7)
}

/// 0x80 in each byte of `x` that is not zero.
#[inline]
fn lit_bytes(x: u64) -> u64 {
    !zero_bytes(x) & 0x8080_8080_8080_8080
}

/// Eight pixels from `i` on, as one word.
#[inline]
fn eight(pixels: &[u8], i: usize) -> u64 {
    let mut b = [0u8; 8];
    b.copy_from_slice(&pixels[i..i + 8]);
    u64::from_le_bytes(b)
}

/// Calls `found` with each pixel, from `i` on, whose byte is marked in `hits`.
#[inline]
fn each_hit(mut hits: u64, i: usize, mut found: impl FnMut(usize)) {
    while hits != 0 {
        found(i + (hits.trailing_zeros() / 8) as usize);
        hits &= hits - 1;
    }
}

/// Fill a one- or two-pixel crack that has solid resin on both sides.
/// That is the missing line in an otherwise solid layer, not a real hole.
/// Eight pixels are looked at together, so the solid and the empty parts of
/// the layer, nearly all of it, pass at a glance.
fn seal_hairlines(pixels: &mut [u8], width: i32, height: i32) {
    let w = width as usize;
    let h = height as usize;
    if w < 3 || h < 3 {
        return;
    }
    let mut extra: Vec<(usize, u8)> = Vec::new();
    for y in 1..h - 1 {
        let row = y * w;
        let mut x = 0;
        while x + 8 <= w {
            let i = row + x;
            let hits = zero_bytes(eight(pixels, i))
                & lit_bytes(eight(pixels, i - w))
                & lit_bytes(eight(pixels, i + w));
            each_hit(hits, i, |k| {
                extra.push((k, pixels[k - w].min(pixels[k + w])))
            });
            x += 8;
        }
        for x in x..w {
            let i = row + x;
            if pixels[i] == 0 && pixels[i - w] > 0 && pixels[i + w] > 0 {
                extra.push((i, pixels[i - w].min(pixels[i + w])));
            }
        }
    }
    for y in 1..h.saturating_sub(2) {
        let row = y * w;
        let mut x = 0;
        while x + 8 <= w {
            let i = row + x;
            let j = i + w;
            let hits = zero_bytes(eight(pixels, i))
                & zero_bytes(eight(pixels, j))
                & lit_bytes(eight(pixels, i - w))
                & lit_bytes(eight(pixels, j + w));
            each_hit(hits, i, |k| {
                let v = pixels[k - w].min(pixels[k + 2 * w]);
                extra.push((k, v));
                extra.push((k + w, v));
            });
            x += 8;
        }
        for x in x..w {
            let i = row + x;
            let j = i + w;
            if pixels[i] == 0 && pixels[j] == 0 && pixels[i - w] > 0 && pixels[j + w] > 0 {
                let v = pixels[i - w].min(pixels[j + w]);
                extra.push((i, v));
                extra.push((j, v));
            }
        }
    }
    for (i, v) in &extra {
        if pixels[*i] < *v {
            pixels[*i] = *v;
        }
    }
    extra.clear();
    for y in 0..h {
        let row = y * w;
        let mut x = 1;
        while x + 9 <= w {
            let i = row + x;
            let hits = zero_bytes(eight(pixels, i))
                & lit_bytes(eight(pixels, i - 1))
                & lit_bytes(eight(pixels, i + 1));
            each_hit(hits, i, |k| {
                extra.push((k, pixels[k - 1].min(pixels[k + 1])))
            });
            x += 8;
        }
        for x in x..w - 1 {
            let i = row + x;
            if pixels[i] == 0 && pixels[i - 1] > 0 && pixels[i + 1] > 0 {
                extra.push((i, pixels[i - 1].min(pixels[i + 1])));
            }
        }
    }
    for (i, v) in extra {
        if pixels[i] < v {
            pixels[i] = v;
        }
    }
}

/// [`seal_hairlines`] a pixel at a time, as the tests check it against.
#[cfg(test)]
fn seal_hairlines_plain(pixels: &mut [u8], width: i32, height: i32) {
    let w = width as usize;
    let h = height as usize;
    if w < 3 || h < 3 {
        return;
    }
    let mut extra: Vec<(usize, u8)> = Vec::new();
    for y in 1..h - 1 {
        for x in 0..w {
            let i = y * w + x;
            if pixels[i] == 0 && pixels[i - w] > 0 && pixels[i + w] > 0 {
                extra.push((i, pixels[i - w].min(pixels[i + w])));
            }
        }
    }
    for y in 1..h.saturating_sub(2) {
        for x in 0..w {
            let i = y * w + x;
            let j = i + w;
            if pixels[i] == 0 && pixels[j] == 0 && pixels[i - w] > 0 && pixels[j + w] > 0 {
                let v = pixels[i - w].min(pixels[j + w]);
                extra.push((i, v));
                extra.push((j, v));
            }
        }
    }
    for (i, v) in &extra {
        if pixels[*i] < *v {
            pixels[*i] = *v;
        }
    }
    extra.clear();
    for y in 0..h {
        let row = y * w;
        for x in 1..w - 1 {
            let i = row + x;
            if pixels[i] == 0 && pixels[i - 1] > 0 && pixels[i + 1] > 0 {
                extra.push((i, pixels[i - 1].min(pixels[i + 1])));
            }
        }
    }
    for (i, v) in extra {
        if pixels[i] < v {
            pixels[i] = v;
        }
    }
}

fn repair_odd_crossings(crossings: &mut Vec<f32>) {
    const DUP: f32 = 0.75;
    while crossings.len() % 2 == 1 && !crossings.is_empty() {
        if crossings.len() == 1 {
            crossings.clear();
            return;
        }
        let mut close_i = 0usize;
        let mut close_d = f32::MAX;
        for i in 0..crossings.len() - 1 {
            let d = crossings[i + 1] - crossings[i];
            if d < close_d {
                close_d = d;
                close_i = i;
            }
        }
        if close_d < DUP {
            crossings.remove(close_i + 1);
            continue;
        }
        let mut lone_i = 0usize;
        let mut lone_d = -1.0f32;
        for i in 0..crossings.len() {
            let left = if i == 0 {
                f32::MAX
            } else {
                crossings[i] - crossings[i - 1]
            };
            let right = if i + 1 == crossings.len() {
                f32::MAX
            } else {
                crossings[i + 1] - crossings[i]
            };
            let near = left.min(right);
            if near > lone_d {
                lone_d = near;
                lone_i = i;
            }
        }
        crossings.remove(lone_i);
    }
}

fn paint_span(pixels: &mut [u8], width: i32, x0: i32, row: i32, s: f32, e: f32, aa: u8) {
    if e <= s {
        return;
    }
    let left = s.floor().max(x0 as f32) as i32;
    let right = (e.ceil() as i32).min(x0 + width);
    let base = row as usize * width as usize;
    for x in left..right {
        let pix_l = x as f32;
        let pix_r = pix_l + 1.0;
        let v = if aa == 1 {
            let c = pix_l + 0.5;
            if c >= s && c < e { 255 } else { 0 }
        } else {
            let cover = (e.min(pix_r) - s.max(pix_l)).clamp(0.0, 1.0);
            let levels = aa as f32;
            let q = (cover * levels).round() / levels;
            (q * 255.0).round() as u8
        };
        if v > 0 {
            let i = base + (x - x0) as usize;
            if v > pixels[i] {
                pixels[i] = v;
            }
        }
    }
}

/// Clear `dst` wherever `src` has any light. Only the overlap is visited.
fn blit_sub(dst: &mut Image, src: &Image) {
    if dst.width <= 0 || dst.height <= 0 || src.width <= 0 || src.height <= 0 {
        return;
    }
    let (x0, x1) = (
        dst.x0.max(src.x0),
        (dst.x0 + dst.width).min(src.x0 + src.width),
    );
    let (y0, y1) = (
        dst.y0.max(src.y0),
        (dst.y0 + dst.height).min(src.y0 + src.height),
    );
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let w = (x1 - x0) as usize;
    for y in y0..y1 {
        let d = ((y - dst.y0) * dst.width + (x0 - dst.x0)) as usize;
        let s = ((y - src.y0) * src.width + (x0 - src.x0)) as usize;
        for (a, &b) in dst.pixels[d..d + w].iter_mut().zip(&src.pixels[s..s + w]) {
            if b > 0 {
                *a = 0;
            }
        }
    }
}

/// `dst = max(dst, src)`, growing `dst` to hold `src` when it must.
fn blit_max(dst: &mut Image, src: &Image) {
    if src.width <= 0 || src.height <= 0 {
        return;
    }
    if dst.width <= 0 || dst.height <= 0 {
        *dst = src.clone();
        return;
    }
    let x0 = dst.x0.min(src.x0);
    let y0 = dst.y0.min(src.y0);
    let x1 = (dst.x0 + dst.width).max(src.x0 + src.width);
    let y1 = (dst.y0 + dst.height).max(src.y0 + src.height);
    if (x0, y0, x1 - x0, y1 - y0) != (dst.x0, dst.y0, dst.width, dst.height) {
        let mut grown = Image {
            x0,
            y0,
            width: x1 - x0,
            height: y1 - y0,
            pixels: vec![0u8; ((x1 - x0) * (y1 - y0)) as usize],
        };
        max_into(&mut grown, dst);
        *dst = grown;
    }
    max_into(dst, src);
}

/// Several parts' rasters as one, sized once to hold them all, each pixel
/// the brightest any part gives it. `spare` is a buffer from an earlier
/// layer, reused so a wide plate is not allocated afresh every layer.
fn merge_max(mut parts: Vec<Image>, spare: &mut Vec<u8>) -> Image {
    parts.retain(|p| p.width > 0 && p.height > 0);
    if parts.len() <= 1 {
        return parts.pop().unwrap_or_else(Image::empty);
    }
    let x0 = parts.iter().map(|p| p.x0).min().unwrap_or(0);
    let y0 = parts.iter().map(|p| p.y0).min().unwrap_or(0);
    let x1 = parts.iter().map(|p| p.x0 + p.width).max().unwrap_or(0);
    let y1 = parts.iter().map(|p| p.y0 + p.height).max().unwrap_or(0);
    let mut pixels = std::mem::take(spare);
    pixels.clear();
    pixels.resize(((x1 - x0) * (y1 - y0)) as usize, 0);
    let mut out = Image {
        x0,
        y0,
        width: x1 - x0,
        height: y1 - y0,
        pixels,
    };
    for part in &parts {
        max_into(&mut out, part);
    }
    out
}

/// `dst = max(dst, src)` row by row, where `src` lies inside `dst`.
fn max_into(dst: &mut Image, src: &Image) {
    let w = src.width as usize;
    for y in 0..src.height {
        let d = ((src.y0 - dst.y0 + y) * dst.width + (src.x0 - dst.x0)) as usize;
        let s = (y * src.width) as usize;
        for (a, &b) in dst.pixels[d..d + w].iter_mut().zip(&src.pixels[s..s + w]) {
            if b > *a {
                *a = b;
            }
        }
    }
}

/// Shrink compensation: everything on the plate scaled up about its middle
/// and the bed, so it comes out right once the resin has shrunk.
#[derive(Clone, Copy)]
struct Shrink {
    centre: [f32; 2],
    xy: f32,
    z: f32,
}

impl Shrink {
    /// The scaling `settings` ask for, if any.
    fn of(solids: &[Solid], settings: &PrintSettings) -> Option<Shrink> {
        let (xy, z) = (settings.shrink_xy_pct, settings.shrink_z_pct);
        if xy.abs() < 0.01 && z.abs() < 0.01 {
            return None;
        }
        let mut n = 0.0f32;
        let mut centre = [0.0f32; 2];
        for v in solids.iter().flat_map(|s| &s.vertices) {
            centre[0] += v[0];
            centre[1] += v[1];
            n += 1.0;
        }
        (n > 0.0).then(|| Shrink {
            centre: centre.map(|c| c / n),
            xy: 1.0 / (1.0 - xy / 100.0),
            z: 1.0 / (1.0 - z / 100.0),
        })
    }

    fn point(self, p: [f32; 3]) -> [f32; 3] {
        let [cx, cy] = self.centre;
        [
            cx + (p[0] - cx) * self.xy,
            cy + (p[1] - cy) * self.xy,
            p[2] * self.z,
        ]
    }

    fn solids(self, solids: &[Solid]) -> Vec<Solid> {
        solids
            .iter()
            .map(|solid| Solid {
                vertices: solid.vertices.iter().map(|v| self.point(*v)).collect(),
                indices: solid.indices.clone(),
                hollow: solid.hollow.map(|h| Hollow {
                    z_min: h.z_min * self.z,
                    z_max: h.z_max * self.z,
                    ..h
                }),
                ..*solid
            })
            .collect()
    }

    /// The drains, still where they were on the models.
    fn drains(self, drains: &[Drain]) -> Vec<Drain> {
        drains
            .iter()
            .map(|drain| {
                let along = normalize(drain.axis);
                let axis = [along[0] * self.xy, along[1] * self.xy, along[2] * self.z];
                let long = axis.iter().map(|v| v * v).sum::<f32>().sqrt();
                Drain {
                    origin: self.point(drain.origin),
                    axis,
                    radius_mm: drain.radius_mm * self.xy,
                    inner_radius_mm: drain.inner_radius_mm * self.xy,
                    extend_mm: drain.extend_mm * long,
                    depth_mm: drain.depth_mm * long,
                }
            })
            .collect()
    }
}

/// Grows the lit shape by `delta_mm`, or shrinks it when that is below
/// zero. Where the edge is anti-aliased it moves by part of a pixel, as
/// far as its grey says, and comes out shaded in `levels` steps of grey
/// (1 keeps it hard, moved to the nearest whole pixel). Moving it a whole
/// pixel at a time hardened the edge on the way in and left the old grey
/// as a dim ring just inside it on the way out.
fn offset_image(img: &mut Image, delta_mm: f32, machine: Machine, levels: u8) {
    if img.width <= 0 || img.height <= 0 || delta_mm.abs() < 0.001 {
        return;
    }
    let steps = Steps::of(machine);
    let amount = delta_mm.abs() * 1000.0 * Steps::PER_UM;
    if delta_mm > 0.0 {
        let finest = machine.pixel_mm().min(machine.pixel_mm_y()).max(1e-4);
        pad_image(
            img,
            (delta_mm / finest).ceil() as i32 + 1,
            machine.res_x as i32,
            machine.res_y as i32,
        );
    }
    let w = img.width as usize;
    let h = img.height as usize;
    let n = w * h;
    if img.pixels.len() < n {
        return;
    }
    // A pixel at no distance, or farther than the offset and a step, keeps
    // what it has: only those near the edge are worked out.
    let far = EdgeDistance::beyond(amount, steps);
    if delta_mm > 0.0 {
        let out = EdgeDistance::outside(&img.pixels[..n], w, h, steps);
        for (i, p) in img.pixels[..n].iter_mut().enumerate() {
            let q = out.packed[i];
            if q != 0 && q < far {
                *p = shade(out.grown(i, amount, steps), levels);
            }
        }
    } else {
        let inside = EdgeDistance::inside(&img.pixels[..n], w, h, steps, |_| true);
        for (i, p) in img.pixels[..n].iter_mut().enumerate() {
            let q = inside.packed[i];
            if q != 0 && q < far {
                *p = shade(inside.inset(i, amount, steps), levels);
            }
        }
    }
}

/// What a step to the next pixel costs in a distance transform, in
/// hundredths of a micron: across, down, and corner to corner. Screens whose
/// pixels are taller than wide (most 12K and 16K ones) cost more down than
/// across, so an offset reaches the same distance in every direction. The
/// corner step is a third longer than an even step on square pixels, the
/// 3-4 chamfer, which keeps the round-off within about 6% of true distance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Steps {
    across: u32,
    down: u32,
    corner: u32,
}

impl Steps {
    const PER_UM: f32 = 100.0;

    fn of(machine: Machine) -> Steps {
        let (x, y) = (machine.pixel_um.max(0.01), machine.pixel_um_y.max(0.01));
        let units = |um: f32| ((um * Self::PER_UM).round() as u32).max(1);
        Steps {
            across: units(x),
            down: units(y),
            corner: units(x.hypot(y) * (4.0 / 3.0) / std::f32::consts::SQRT_2),
        }
    }
}

/// Which kind of step carried a distance its last stretch.
const BY_ACROSS: u8 = 0;
const BY_DOWN: u8 = 1;
const BY_CORNER: u8 = 2;

/// A distance no seed reached.
const UNREACHED: u32 = u32::MAX / 2;

impl Steps {
    /// How long a step of kind `by` is.
    fn length(self, by: u8) -> u32 {
        match by {
            BY_ACROSS => self.across,
            BY_DOWN => self.down,
            _ => self.corner,
        }
    }
}

/// How far each pixel reaches from the lit shape's edge, finer than a
/// pixel: the distance from the edge to the pixel's far side. An
/// anti-aliased edge pixel's grey says how much of it the shape covers,
/// so the edge runs that far from its far side; distances go on from
/// there a step at a time, and each pixel keeps the kind of step that
/// reached it last, to read its distance back as a share of a pixel. The
/// kind sits in the low bits of the distance, so the distance transform
/// costs no more than a plain one.
struct EdgeDistance {
    packed: Vec<u32>,
}

/// The low bits of a packed distance: the kind of step that reached it.
const KIND_BITS: u32 = 2;
const KIND_MASK: u32 = (1 << KIND_BITS) - 1;

impl EdgeDistance {
    /// Distances in from the edge, from the pixels the shape does not fill
    /// that `from` picks.
    fn inside(px: &[u8], w: usize, h: usize, steps: Steps, from: impl Fn(usize) -> bool) -> Self {
        Self::measure(px, w, h, steps, |i| {
            (px[i] < 255 && from(i)).then_some(px[i])
        })
    }

    /// Distances out from the edge, from every lit pixel.
    fn outside(px: &[u8], w: usize, h: usize, steps: Steps) -> Self {
        Self::measure(px, w, h, steps, |i| (px[i] > 0).then_some(255 - px[i]))
    }

    /// Distances from the pixels `seed` gives a share for: how far, in
    /// 255ths of a step, the edge inside one lies from its far side.
    fn measure(
        px: &[u8],
        w: usize,
        h: usize,
        steps: Steps,
        seed: impl Fn(usize) -> Option<u8>,
    ) -> Self {
        let mut packed: Vec<u32> = (0..w * h)
            .map(|i| match seed(i) {
                Some(0) => 0,
                Some(share) => {
                    let axis = edge_axis(px, w, h, i);
                    let d = (share as u32 * steps.length(axis) + 127) / 255;
                    (d << KIND_BITS) | axis as u32
                }
                None => UNREACHED,
            })
            .collect();
        chamfer_packed(&mut packed, w, h, steps);
        Self { packed }
    }

    /// The packed value from which a pixel lies farther than `amount` and
    /// a whole step from the edge, so moving the edge by `amount` leaves
    /// it as it is.
    fn beyond(amount: f32, steps: Steps) -> u32 {
        let longest = steps.across.max(steps.down).max(steps.corner) as f32;
        let d = (amount.max(0.0) + longest)
            .ceil()
            .min((UNREACHED >> KIND_BITS) as f32);
        (d as u32) << KIND_BITS
    }

    /// Pixel `i`'s distance, and how long the step that reached it is.
    fn at(&self, i: usize, steps: Steps) -> Option<(f32, f32)> {
        let q = self.packed[i];
        (q < UNREACHED).then(|| {
            let len = steps.length((q & KIND_MASK) as u8);
            ((q >> KIND_BITS) as f32, len as f32)
        })
    }

    /// Pixel `i`'s distance alone.
    fn distance(&self, i: usize) -> u32 {
        let q = self.packed[i];
        if q < UNREACHED {
            q >> KIND_BITS
        } else {
            UNREACHED
        }
    }

    /// The share of pixel `i` still inside an edge brought in by `amount`.
    fn inset(&self, i: usize, amount: f32, steps: Steps) -> f32 {
        match self.at(i, steps) {
            Some((d, len)) => ((d - amount) / len).clamp(0.0, 1.0),
            None => 1.0,
        }
    }

    /// The share of pixel `i` inside an edge taken out by `amount`.
    fn grown(&self, i: usize, amount: f32, steps: Steps) -> f32 {
        match self.at(i, steps) {
            Some((d, len)) => (1.0 - (d - amount) / len).clamp(0.0, 1.0),
            None => 0.0,
        }
    }
}

/// Which way an edge pixel's grey measures distance: down the plate when
/// the grey changes more from the pixel above to the one below than from
/// left to right, across otherwise.
fn edge_axis(px: &[u8], w: usize, h: usize, i: usize) -> u8 {
    let (x, y) = (i % w, i / w);
    let get = |x: usize, y: usize| px[y * w + x] as i32;
    let left = if x > 0 { get(x - 1, y) } else { 0 };
    let right = if x + 1 < w { get(x + 1, y) } else { 0 };
    let above = if y > 0 { get(x, y - 1) } else { 0 };
    let below = if y + 1 < h { get(x, y + 1) } else { 0 };
    if (above - below).abs() > (left - right).abs() {
        BY_DOWN
    } else {
        BY_ACROSS
    }
}

/// [`chamfer`] over packed distances, each keeping in its low bits the
/// kind of step that carried it the last stretch. A seed with a distance
/// of its own above zero can still be reached sooner from a neighbour.
fn chamfer_packed(dist: &mut [u32], w: usize, h: usize, steps: Steps) {
    if w == 0 || h == 0 {
        return;
    }
    let step = |len: u32, kind: u8| (len << KIND_BITS) | kind as u32;
    let across = step(steps.across, BY_ACROSS);
    let down = step(steps.down, BY_DOWN);
    let corner = step(steps.corner, BY_CORNER);
    let via = |from: u32, cost: u32| (from & !KIND_MASK).saturating_add(cost);
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            let mut d = dist[i];
            if d == 0 {
                continue;
            }
            if x > 0 {
                d = d.min(via(dist[i - 1], across));
            }
            if y > 0 {
                d = d.min(via(dist[i - w], down));
                if x > 0 {
                    d = d.min(via(dist[i - w - 1], corner));
                }
                if x + 1 < w {
                    d = d.min(via(dist[i - w + 1], corner));
                }
            }
            dist[i] = d;
        }
    }
    for y in (0..h).rev() {
        for x in (0..w).rev() {
            let i = y * w + x;
            let mut d = dist[i];
            if d == 0 {
                continue;
            }
            if x + 1 < w {
                d = d.min(via(dist[i + 1], across));
            }
            if y + 1 < h {
                d = d.min(via(dist[i + w], down));
                if x + 1 < w {
                    d = d.min(via(dist[i + w + 1], corner));
                }
                if x > 0 {
                    d = d.min(via(dist[i + w - 1], corner));
                }
            }
            dist[i] = d;
        }
    }
}

/// A share of a pixel as the grey it is lit with, in `levels` steps; with
/// 1 it is on when at least half covered.
fn shade(cover: f32, levels: u8) -> u8 {
    if levels <= 1 {
        if cover >= 0.5 { 255 } else { 0 }
    } else {
        let n = levels as f32;
        ((cover * n).round() / n * 255.0).round() as u8
    }
}

/// The two passes of elephant's foot compensation: the inset, before the
/// blur, and the dimming, after the grey curve.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FootStage {
    Inset,
    Dim,
}

/// Elephant's foot compensation, at `factor` of its full amount: the
/// edge of the lit shape pulled in by `elephant_foot_mm`, the edges of its
/// holes by `elephant_foot_inner_mm`, or the band along them lit dimly
/// instead, as the mode says; both does half of each. A feature narrower
/// than twice the inset would be taken away whole; it keeps a band
/// `elephant_foot_min_wall_mm` wide down its middle instead, so thin walls
/// and lettering on the plate stay. An anti-aliased edge comes in by part
/// of a pixel and stays shaded in `levels` steps of grey.
fn elephant_foot(
    img: &mut Image,
    s: &PrintSettings,
    index: u32,
    factor: f32,
    machine: Machine,
    stage: FootStage,
    levels: u8,
) {
    // How far in from the present edge this pass reaches, as a share of the
    // amount. After half an inset, the dimmed band is the other half.
    let share = match (s.elephant_foot_mode, stage) {
        (FootMode::Erode, FootStage::Inset) | (FootMode::Dim, FootStage::Dim) => 1.0,
        (FootMode::Hybrid, _) => 0.5,
        _ => return,
    };
    if img.width <= 0 || img.height <= 0 || img.pixels.len() < (img.width * img.height) as usize {
        return;
    }
    let units = |mm: f32| mm.max(0.0) * 1000.0 * Steps::PER_UM * share;
    let outer = units(s.elephant_foot_mm * factor);
    let inner = if s.elephant_foot_inner_mm >= 0.0 {
        units(s.elephant_foot_inner_mm * factor)
    } else {
        outer
    };
    if outer < 0.5 && inner < 0.5 {
        return;
    }
    let steps = Steps::of(machine);
    match stage {
        FootStage::Inset => foot_inset(img, s, outer, inner, steps, levels),
        FootStage::Dim => foot_dim(img, s, index, outer, inner, steps),
    }
}

/// The inset of [`elephant_foot`]: the edge comes in by `outer` and the
/// edges of holes by `inner`, in hundredths of a micron.
fn foot_inset(
    img: &mut Image,
    s: &PrintSettings,
    outer: f32,
    inner: f32,
    steps: Steps,
    levels: u8,
) {
    let (w, h) = (img.width as usize, img.height as usize);
    let n = w * h;
    let px = &img.pixels[..n];
    let fields = FootFields::new(px, w, h, steps, (outer - inner).abs() >= 0.5);
    // How much of each pixel stays lit, in 255ths: as it was, unless it
    // lies near enough an edge for the inset to reach.
    let mut cover: Vec<u8> = px.to_vec();
    for (i, c) in cover.iter_mut().enumerate() {
        if *c > 0 && fields.near(i, outer, inner, steps) {
            *c = (fields.inset(i, outer, inner, steps) * 255.0).round() as u8;
        }
    }
    let min_wall = s.elephant_foot_min_wall_mm.max(0.0) * 1000.0 * Steps::PER_UM;
    if min_wall > 0.0 {
        let reach = outer.max(inner);
        keep_thin_walls(
            px,
            &fields.nearest(),
            &mut cover,
            w,
            h,
            steps,
            reach,
            min_wall * 0.5,
        );
    }
    for (p, c) in img.pixels[..n].iter_mut().zip(cover) {
        if c != *p {
            *p = shade(c as f32 / 255.0, levels);
        }
    }
}

/// The dimming of [`elephant_foot`]: the band an inset of the same amounts
/// would take off is lit at the dimmed level instead. It is measured from
/// where the edge is half lit, so a blur before it does not push the band
/// out into its glow.
fn foot_dim(img: &mut Image, s: &PrintSettings, index: u32, outer: f32, inner: f32, steps: Steps) {
    let (w, h) = (img.width as usize, img.height as usize);
    let n = w * h;
    let half_lit: Vec<u8> = img.pixels[..n]
        .iter()
        .map(|&p| if p >= 128 { 255 } else { 0 })
        .collect();
    let fields = FootFields::new(&half_lit, w, h, steps, (outer - inner).abs() >= 0.5);
    let dim = if s.elephant_foot_dim_pct > 0.0 {
        (255.0 * s.elephant_foot_dim_pct / 100.0)
            .round()
            .clamp(1.0, 255.0) as u8
    } else {
        let ratio = s.exposure_s / s.layer_exposure(index).max(1e-3);
        (255.0 * ratio.clamp(0.15, 0.85)).round() as u8
    };
    for (i, p) in img.pixels[..n].iter_mut().enumerate() {
        if *p > 0
            && fields.near(i, outer, inner, steps)
            && fields.inset(i, outer, inner, steps) < 0.5
        {
            *p = (*p).min(dim);
        }
    }
}

/// The distances an elephant's foot pass goes by: in from the open space
/// round the parts, and in from their holes when those take their own
/// amount.
struct FootFields {
    outer: EdgeDistance,
    holes: Option<EdgeDistance>,
}

impl FootFields {
    fn new(px: &[u8], w: usize, h: usize, steps: Steps, holes_apart: bool) -> Self {
        let open = holes_apart.then(|| open_space(w, h, |i| px[i] < 255));
        let outer = EdgeDistance::inside(px, w, h, steps, |i| open.as_ref().is_none_or(|o| o[i]));
        let holes = open
            .as_ref()
            .map(|o| EdgeDistance::inside(px, w, h, steps, |i| !o[i]));
        Self { outer, holes }
    }

    /// The share of pixel `i` left lit by an inset of `outer` from the
    /// outside and `inner` from the holes.
    fn inset(&self, i: usize, outer: f32, inner: f32, steps: Steps) -> f32 {
        let c = self.outer.inset(i, outer, steps);
        match &self.holes {
            Some(holes) => c.min(holes.inset(i, inner, steps)),
            None => c,
        }
    }

    /// Whether pixel `i` lies near enough an edge for an inset of `outer`
    /// from the outside or `inner` from the holes to reach it.
    fn near(&self, i: usize, outer: f32, inner: f32, steps: Steps) -> bool {
        self.outer.packed[i] < EdgeDistance::beyond(outer, steps)
            || self
                .holes
                .as_ref()
                .is_some_and(|holes| holes.packed[i] < EdgeDistance::beyond(inner, steps))
    }

    /// Each pixel's distance from the nearest edge, outside or hole.
    fn nearest(&self) -> Vec<u32> {
        (0..self.outer.packed.len())
            .map(|i| {
                let d = self.outer.distance(i);
                match &self.holes {
                    Some(holes) => d.min(holes.distance(i)),
                    None => d,
                }
            })
            .collect()
    }
}

/// The pixels `dark` picks that reach the image's border, 4-connected: the
/// open space around the parts. The rest of the dark is holes in them.
fn open_space(w: usize, h: usize, dark: impl Fn(usize) -> bool) -> Vec<bool> {
    let mut open = vec![false; w * h];
    let mut queue: Vec<usize> = Vec::new();
    let seed = |i: usize, open: &mut Vec<bool>, queue: &mut Vec<usize>| {
        if !open[i] && dark(i) {
            open[i] = true;
            queue.push(i);
        }
    };
    for x in 0..w {
        seed(x, &mut open, &mut queue);
        seed((h - 1) * w + x, &mut open, &mut queue);
    }
    for y in 0..h {
        seed(y * w, &mut open, &mut queue);
        seed(y * w + w - 1, &mut open, &mut queue);
    }
    while let Some(i) = queue.pop() {
        let (x, y) = (i % w, i / w);
        if x > 0 {
            seed(i - 1, &mut open, &mut queue);
        }
        if x + 1 < w {
            seed(i + 1, &mut open, &mut queue);
        }
        if y > 0 {
            seed(i - w, &mut open, &mut queue);
        }
        if y + 1 < h {
            seed(i + w, &mut open, &mut queue);
        }
    }
    open
}

/// Gives back the middle of every feature an inset of `reach` took away
/// whole: a lit pixel that no kept pixel comes within `reach` of was part
/// of a feature narrower than twice it. Its ridge, the pixels farthest
/// across it from the edge (`dist`), is kept with `half` either side; and
/// the ridge is followed on through the inset rim to what was kept, so a
/// thin wall stays joined to the body it stands out from instead of
/// starting a gap away. `cover` is each pixel's lit share in 255ths.
#[allow(clippy::too_many_arguments)]
fn keep_thin_walls(
    px: &[u8],
    dist: &[u32],
    cover: &mut [u8],
    w: usize,
    h: usize,
    steps: Steps,
    reach: f32,
    half: f32,
) {
    let n = w * h;
    let mut near: Vec<u32> = cover
        .iter()
        .map(|&c| if c >= 128 { 0 } else { UNREACHED })
        .collect();
    chamfer(&mut near, w, h, steps);
    let slack = steps.across.max(steps.down) as f32;
    // Lit before the inset, and taken off by it.
    let removed: Vec<bool> = (0..n).map(|i| px[i] >= 128 && cover[i] < 128).collect();
    let mut on = vec![false; n];
    let mut queue: Vec<usize> = (0..n)
        .filter(|&i| removed[i] && near[i] as f32 > reach + slack && ridge_at(dist, w, h, i))
        .collect();
    for &i in &queue {
        on[i] = true;
    }
    while let Some(i) = queue.pop() {
        let (x, y) = (i % w, i / w);
        for ny in y.saturating_sub(1)..(y + 2).min(h) {
            for nx in x.saturating_sub(1)..(x + 2).min(w) {
                let j = ny * w + nx;
                if !on[j] && removed[j] && ridge_at(dist, w, h, j) {
                    on[j] = true;
                    queue.push(j);
                }
            }
        }
    }
    let mut band: Vec<u32> = on.iter().map(|&o| if o { 0 } else { UNREACHED }).collect();
    chamfer(&mut band, w, h, steps);
    for i in 0..n {
        if removed[i] && band[i] as f32 <= half {
            cover[i] = cover[i].max(px[i]);
        }
    }
}

/// Whether pixel `i` is on a ridge of `dist`: in some direction no nearer
/// the edge than the pixels either side of it, and farther than one.
fn ridge_at(dist: &[u32], w: usize, h: usize, i: usize) -> bool {
    let (x, y) = ((i % w) as i64, (i / w) as i64);
    let d = dist[i];
    let at = |x: i64, y: i64| {
        (x >= 0 && y >= 0 && x < w as i64 && y < h as i64)
            .then(|| dist[y as usize * w + x as usize])
    };
    [(1, 0), (0, 1), (1, 1), (1, -1)]
        .into_iter()
        .any(|(dx, dy)| match (at(x - dx, y - dy), at(x + dx, y + dy)) {
            (Some(a), Some(b)) => d >= a && d >= b && (d > a || d > b),
            _ => false,
        })
}

/// Blurs the lit shape as the settings ask, a box or a smooth (Gaussian)
/// blur `image_blur` pixels wide; both spread the light as far, the smooth
/// one without the box's square halo. The image is widened first by as
/// far as the blur reaches, so the glow around an edge fades out instead
/// of stopping at the old border.
fn blur_image(img: &mut Image, s: &PrintSettings, machine: Machine) {
    let r = s.image_blur.min(8) as i32;
    if r == 0 || img.width <= 0 || img.height <= 0 {
        return;
    }
    let (plate_w, plate_h) = (machine.res_x as i32, machine.res_y as i32);
    if s.blur_smooth {
        // A box `r` pixels each way spreads light over (r * r + r) / 3
        // square pixels; the Gaussian is given the same.
        let sigma = (((r * r + r) as f32) / 3.0).sqrt();
        let reach = (3.0 * sigma).ceil() as i32;
        pad_image(img, reach, plate_w, plate_h);
        gauss_blur(img, sigma, reach as usize);
    } else {
        pad_image(img, r, plate_w, plate_h);
        box_blur(img, r);
    }
}

/// A Gaussian blur of spread `sigma` pixels, out to `reach` pixels each
/// way, along the rows and then down the columns.
fn gauss_blur(img: &mut Image, sigma: f32, reach: usize) {
    let w = img.width.max(0) as usize;
    let h = img.height.max(0) as usize;
    if w == 0 || h == 0 || img.pixels.len() < w * h {
        return;
    }
    let kernel: Vec<u32> = (0..=2 * reach)
        .map(|k| {
            let d = k as f32 - reach as f32;
            ((-d * d / (2.0 * sigma * sigma)).exp() * 4096.0)
                .round()
                .max(1.0) as u32
        })
        .collect();
    let mut sums = Vec::new();
    let mut across = vec![0u8; w * h];
    for (src, dst) in img.pixels[..w * h]
        .chunks_exact(w)
        .zip(across.chunks_exact_mut(w))
    {
        blur_line(src, dst, &kernel, reach, &mut sums);
    }
    let (mut column, mut out) = (vec![0u8; h], vec![0u8; h]);
    for x in 0..w {
        for (y, c) in column.iter_mut().enumerate() {
            *c = across[y * w + x];
        }
        blur_line(&column, &mut out, &kernel, reach, &mut sums);
        for (y, &v) in out.iter().enumerate() {
            img.pixels[y * w + x] = v;
        }
    }
}

/// One line of [`gauss_blur`], weighting by the part of the kernel that
/// falls on the line. Where the window is all dark or all lit, which is
/// most of a layer, the answer is known without it.
fn blur_line(src: &[u8], dst: &mut [u8], kernel: &[u32], reach: usize, sums: &mut Vec<u32>) {
    let n = src.len();
    sums.clear();
    sums.push(0);
    let mut run = 0u32;
    for &v in src {
        run += v as u32;
        sums.push(run);
    }
    for x in 0..n {
        let lo = x.saturating_sub(reach);
        let hi = (x + reach).min(n - 1);
        let total = sums[hi + 1] - sums[lo];
        if total == 0 || total == 255 * (hi - lo + 1) as u32 {
            dst[x] = src[x];
            continue;
        }
        let (mut light, mut weight) = (0u32, 0u32);
        for (j, &v) in src.iter().enumerate().take(hi + 1).skip(lo) {
            let k = kernel[j + reach - x];
            light += k * v as u32;
            weight += k;
        }
        dst[x] = ((light + weight / 2) / weight) as u8;
    }
}

/// Widens an image by `pad` dark pixels on every side, within the plate.
fn pad_image(img: &mut Image, pad: i32, plate_w: i32, plate_h: i32) {
    let x0 = (img.x0 - pad).clamp(0, plate_w);
    let y0 = (img.y0 - pad).clamp(0, plate_h);
    let x1 = (img.x0 + img.width + pad).clamp(0, plate_w);
    let y1 = (img.y0 + img.height + pad).clamp(0, plate_h);
    if (x0, y0, x1 - x0, y1 - y0) == (img.x0, img.y0, img.width, img.height) {
        return;
    }
    let mut grown = Image {
        x0,
        y0,
        width: x1 - x0,
        height: y1 - y0,
        pixels: vec![0u8; ((x1 - x0) * (y1 - y0)) as usize],
    };
    max_into(&mut grown, img);
    *img = grown;
}

/// The grey each anti-aliased level becomes. A floor keeps faint edge
/// pixels above the light the resin needs to set at all (grey below that
/// gels into loose film); a curve above it lifts or lowers the faint
/// ones; a cutoff turns what is left at or below it off; and on normal
/// layers a model may be lit dimmer as a whole. None when it changes
/// nothing, which is the default.
fn gray_curve(s: &PrintSettings, bottom: bool, model: bool) -> Option<[u8; 256]> {
    let ceiling = if bottom || !model {
        255.0
    } else {
        255.0 * s.image_gray_pct.clamp(50, 100) as f32 / 100.0
    };
    let floor = (s.aa_gray_floor.min(240) as f32).min(ceiling);
    let gamma = if s.aa_gamma.is_finite() {
        s.aa_gamma.clamp(0.25, 3.0)
    } else {
        1.0
    };
    let cutoff = s.aa_heal_cutoff.min(220);
    if ceiling >= 255.0 && floor == 0.0 && (gamma - 1.0).abs() < 1e-6 && cutoff == 0 {
        return None;
    }
    let mut curve = [0u8; 256];
    for (raw, out) in curve.iter_mut().enumerate().skip(1) {
        let a = raw as f32 / 255.0;
        let v = if raw == 255 {
            ceiling
        } else {
            floor + (ceiling - floor) * a.powf(gamma)
        };
        let v = v.round().clamp(0.0, 255.0) as u8;
        *out = if v <= cutoff { 0 } else { v };
    }
    Some(curve)
}

/// Chamfer distance, each step costing what [`Steps`] says.
fn chamfer(dist: &mut [u32], w: usize, h: usize, steps: Steps) {
    if w == 0 || h == 0 {
        return;
    }
    let Steps {
        across,
        down,
        corner,
    } = steps;
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            if dist[i] == 0 {
                continue;
            }
            let mut d = dist[i];
            if x > 0 {
                d = d.min(dist[i - 1].saturating_add(across));
            }
            if y > 0 {
                d = d.min(dist[i - w].saturating_add(down));
            }
            if x > 0 && y > 0 {
                d = d.min(dist[i - w - 1].saturating_add(corner));
            }
            if x + 1 < w && y > 0 {
                d = d.min(dist[i - w + 1].saturating_add(corner));
            }
            dist[i] = d;
        }
    }
    for y in (0..h).rev() {
        for x in (0..w).rev() {
            let i = y * w + x;
            if dist[i] == 0 {
                continue;
            }
            let mut d = dist[i];
            if x + 1 < w {
                d = d.min(dist[i + 1].saturating_add(across));
            }
            if y + 1 < h {
                d = d.min(dist[i + w].saturating_add(down));
            }
            if x + 1 < w && y + 1 < h {
                d = d.min(dist[i + w + 1].saturating_add(corner));
            }
            if x > 0 && y + 1 < h {
                d = d.min(dist[i + w - 1].saturating_add(corner));
            }
            dist[i] = d;
        }
    }
}

/// Punches the drains out of a layer at `z`. Each looks only at the pixels
/// it can reach: most layers have none, and a full plate has millions.
fn apply_drains(img: &mut Image, drains: &[Drain], z: f32, machine: Machine) {
    if img.width == 0 {
        return;
    }
    for drain in drains {
        let bore = Bore::of(drain);
        let r = bore.outer.max(bore.inner);
        let (lo, hi) = (
            [0, 1, 2].map(|k| bore.start[k].min(bore.end[k]) - r),
            [0, 1, 2].map(|k| bore.start[k].max(bore.end[k]) + r),
        );
        if z < lo[2] || z > hi[2] {
            continue;
        }
        let a = to_px([lo[0], lo[1]], machine);
        let b = to_px([hi[0], hi[1]], machine);
        // The pixels from one corner to the other, which way round the
        // screen has them, and one more for rounding.
        let span = |a: f32, b: f32, from: i32, count: i32| {
            let first = (a.min(b).floor() as i32).saturating_sub(1).max(from);
            let last = (a.max(b).ceil() as i32)
                .saturating_add(1)
                .min(from + count - 1);
            first..=last
        };
        for py in span(a[1], b[1], img.y0, img.height) {
            for px in span(a[0], b[0], img.x0, img.width) {
                let i = ((py - img.y0) * img.width + (px - img.x0)) as usize;
                if img.pixels[i] == 0 {
                    continue;
                }
                let mm = from_px(px as f32 + 0.5, py as f32 + 0.5, machine);
                if bore.holds([mm[0], mm[1], z]) {
                    img.pixels[i] = 0;
                }
            }
        }
    }
}

/// The room a drain takes: from its mouth to its end, round at both.
struct Bore {
    start: [f32; 3],
    end: [f32; 3],
    /// Radius at the mouth and at the inner end.
    outer: f32,
    inner: f32,
}

impl Bore {
    fn of(drain: &Drain) -> Bore {
        let axis = normalize(drain.axis);
        let extend = drain.extend_mm.max(0.0);
        let depth = drain.depth_mm.max(0.0);
        let outer = drain.radius_mm.max(0.05);
        Bore {
            start: [0, 1, 2].map(|k| drain.origin[k] - axis[k] * extend),
            end: [0, 1, 2].map(|k| drain.origin[k] + axis[k] * depth),
            outer,
            inner: if drain.inner_radius_mm > 0.05 {
                drain.inner_radius_mm
            } else {
                outer
            },
        }
    }

    fn holds(&self, point: [f32; 3]) -> bool {
        let ab = [0, 1, 2].map(|k| self.end[k] - self.start[k]);
        let ap = [0, 1, 2].map(|k| point[k] - self.start[k]);
        let ab2 = ab[0] * ab[0] + ab[1] * ab[1] + ab[2] * ab[2];
        let t = if ab2 < 1e-12 {
            0.0
        } else {
            ((ap[0] * ab[0] + ap[1] * ab[1] + ap[2] * ab[2]) / ab2).clamp(0.0, 1.0)
        };
        let d = [0, 1, 2].map(|k| ap[k] - ab[k] * t);
        let dist = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
        dist <= self.outer + (self.inner - self.outer) * t
    }
}

fn normalize(v: [f32; 3]) -> [f32; 3] {
    let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if len < 1e-8 {
        [0.0, 0.0, -1.0]
    } else {
        [v[0] / len, v[1] / len, v[2] / len]
    }
}

fn paint_bits(bits: &mut Bits, img: &Image, spans: &RowSpans) {
    bits.clear();
    for y in 0..img.height {
        for &(x0, x1) in spans.row(y) {
            bits.set_run(img.x0 + x0 as i32, img.x0 + x1 as i32, img.y0 + y);
        }
    }
}

/// The lit runs of each row of an image, `x0..x1` in image columns.
#[derive(Clone)]
struct RowSpans {
    runs: Vec<(u32, u32)>,
    /// Row `y` holds `runs[starts[y]..starts[y + 1]]`.
    starts: Vec<u32>,
}

impl RowSpans {
    fn row(&self, y: i32) -> &[(u32, u32)] {
        let y = y as usize;
        &self.runs[self.starts[y] as usize..self.starts[y + 1] as usize]
    }
}

/// Where the next pixel at or after `from` is lit, or `row.len()`. Eight
/// dark pixels are skipped at a time.
fn next_lit(row: &[u8], mut from: usize) -> usize {
    while from + 8 <= row.len() {
        let word = u64::from_le_bytes(row[from..from + 8].try_into().unwrap_or([0; 8]));
        if word != 0 {
            return from + (word.trailing_zeros() / 8) as usize;
        }
        from += 8;
    }
    row[from.min(row.len())..]
        .iter()
        .position(|&p| p != 0)
        .map_or(row.len(), |i| from + i)
}

/// Where the next dark pixel at or after `from` is, or `row.len()`.
fn next_dark(row: &[u8], mut from: usize) -> usize {
    const LOW: u64 = 0x0101_0101_0101_0101;
    const HIGH: u64 = 0x8080_8080_8080_8080;
    while from + 8 <= row.len() {
        let word = u64::from_le_bytes(row[from..from + 8].try_into().unwrap_or([0; 8]));
        // The lowest flagged byte is the first zero byte.
        let zero = word.wrapping_sub(LOW) & !word & HIGH;
        if zero != 0 {
            return from + (zero.trailing_zeros() / 8) as usize;
        }
        from += 8;
    }
    row[from.min(row.len())..]
        .iter()
        .position(|&p| p == 0)
        .map_or(row.len(), |i| from + i)
}

/// Where the next pixel at or after `from` is not fully lit, or `row.len()`.
fn next_unfull(row: &[u8], mut from: usize) -> usize {
    while from + 8 <= row.len() {
        let word = u64::from_le_bytes(row[from..from + 8].try_into().unwrap_or([0; 8]));
        if word != u64::MAX {
            return from + ((!word).trailing_zeros() / 8) as usize;
        }
        from += 8;
    }
    row[from.min(row.len())..]
        .iter()
        .position(|&p| p != 255)
        .map_or(row.len(), |i| from + i)
}

fn lit_spans(img: &Image) -> RowSpans {
    let (w, h) = (img.width.max(0) as usize, img.height.max(0) as usize);
    let mut runs = Vec::new();
    let mut starts = Vec::with_capacity(h + 1);
    for y in 0..h {
        starts.push(runs.len() as u32);
        let row = &img.pixels[y * w..(y + 1) * w];
        let mut x = next_lit(row, 0);
        while x < w {
            let end = next_dark(row, x);
            runs.push((x as u32, end as u32));
            x = next_lit(row, end);
        }
    }
    starts.push(runs.len() as u32);
    RowSpans { runs, starts }
}

/// Union-find over run indices.
fn find_root(parent: &mut [u32], mut i: u32) -> u32 {
    while parent[i as usize] != i {
        let up = parent[parent[i as usize] as usize];
        parent[i as usize] = up;
        i = up;
    }
    i
}

/// Join runs on neighbouring rows that share a column, so each root names
/// one 4-connected region. `rows` gives each row's runs, sorted by `x0`.
fn join_rows(rows: &[&[(u32, u32)]], offsets: &[usize], parent: &mut [u32]) {
    for y in 1..rows.len() {
        let (above, here) = (rows[y - 1], rows[y]);
        let (base_above, base_here) = (offsets[y - 1], offsets[y]);
        let (mut i, mut j) = (0, 0);
        while i < above.len() && j < here.len() {
            let (a, b) = (above[i], here[j]);
            if a.0 < b.1 && b.0 < a.1 {
                let ra = find_root(parent, (base_above + i) as u32);
                let rb = find_root(parent, (base_here + j) as u32);
                if ra != rb {
                    let (lo, hi) = (ra.min(rb), ra.max(rb));
                    parent[hi as usize] = lo;
                }
            }
            if a.1 <= b.1 {
                i += 1;
            } else {
                j += 1;
            }
        }
    }
}

/// Join runs that come within `gap` dark pixels of one another, across a
/// row or up to `gap` dark rows, so each root names the runs that cure
/// together once light spreads `gap` pixels past a lit edge.
fn join_near(rows: &[&[(u32, u32)]], offsets: &[usize], parent: &mut [u32], gap: u32) {
    fn union(parent: &mut [u32], a: usize, b: usize) {
        let (ra, rb) = (find_root(parent, a as u32), find_root(parent, b as u32));
        if ra != rb {
            let (lo, hi) = (ra.min(rb), ra.max(rb));
            parent[hi as usize] = lo;
        }
    }
    let g = i64::from(gap);
    for (y, row) in rows.iter().enumerate() {
        // Along the row: runs are sorted and apart, so only neighbours.
        for k in 1..row.len() {
            if i64::from(row[k].0) - i64::from(row[k - 1].1) <= g {
                union(parent, offsets[y] + k - 1, offsets[y] + k);
            }
        }
        // With the rows above, up to `gap` dark rows away.
        for up in 1..=(gap as usize + 1).min(y) {
            let above = rows[y - up];
            for (j, &(b0, b1)) in row.iter().enumerate() {
                let (b0, b1) = (i64::from(b0), i64::from(b1));
                // The first run above whose end, widened, passes b0.
                let mut i = above.partition_point(|&(_, a1)| i64::from(a1) + g < b0);
                while i < above.len() && i64::from(above[i].0) - g <= b1 {
                    union(parent, offsets[y - up] + i, offsets[y] + j);
                    i += 1;
                }
            }
        }
    }
}

/// One 4-connected region of runs: its size, centre sums and bounds.
#[derive(Clone, Copy)]
struct Region {
    area: u32,
    sum_x: i64,
    sum_y: i64,
    min_x: i32,
    max_x: i32,
    min_y: i32,
    max_y: i32,
    /// Lit on the layer below (islands) or open to the outside (pockets).
    flag: bool,
    first: usize,
}

/// Group the runs into regions, in the order a row-major scan meets them.
/// `flag(y, x0, x1)` marks a run; a region is flagged when any run is.
#[cfg(test)]
fn regions(
    rows: &[&[(u32, u32)]],
    img: &Image,
    flag: impl FnMut(i32, u32, u32) -> bool,
) -> Vec<Region> {
    regions_within(rows, img, 0, flag)
}

/// [`regions`], with runs up to `gap` dark pixels apart in one region.
fn regions_within(
    rows: &[&[(u32, u32)]],
    img: &Image,
    gap: u32,
    mut flag: impl FnMut(i32, u32, u32) -> bool,
) -> Vec<Region> {
    let mut offsets = Vec::with_capacity(rows.len() + 1);
    let mut total = 0usize;
    for row in rows {
        offsets.push(total);
        total += row.len();
    }
    let mut parent: Vec<u32> = (0..total as u32).collect();
    if gap == 0 {
        join_rows(rows, &offsets, &mut parent);
    } else {
        join_near(rows, &offsets, &mut parent, gap);
    }
    let mut slot = vec![u32::MAX; total];
    let mut out: Vec<Region> = Vec::new();
    for (y, row) in rows.iter().enumerate() {
        for (k, &(x0, x1)) in row.iter().enumerate() {
            let index = offsets[y] + k;
            let root = find_root(&mut parent, index as u32) as usize;
            if slot[root] == u32::MAX {
                slot[root] = out.len() as u32;
                out.push(Region {
                    area: 0,
                    sum_x: 0,
                    sum_y: 0,
                    min_x: i32::MAX,
                    max_x: i32::MIN,
                    min_y: i32::MAX,
                    max_y: i32::MIN,
                    flag: false,
                    first: index,
                });
            }
            let r = &mut out[slot[root] as usize];
            let len = (x1 - x0) as i64;
            let (gx0, gy) = (img.x0 as i64 + x0 as i64, img.y0 as i64 + y as i64);
            r.area += len as u32;
            r.sum_x += len * gx0 + len * (len - 1) / 2;
            r.sum_y += len * gy;
            r.min_x = r.min_x.min(x0 as i32);
            r.max_x = r.max_x.max(x1 as i32 - 1);
            r.min_y = r.min_y.min(y as i32);
            r.max_y = r.max_y.max(y as i32);
            if !r.flag {
                r.flag = flag(y as i32, x0, x1);
            }
        }
    }
    out.sort_by_key(|r| r.first);
    out
}

/// Dark pixels between two lit areas that still cure into one, on one
/// layer or from one layer to the next.
pub const BOND_GAP_PX: u32 = 1;

fn find_islands(
    img: &Image,
    spans: &RowSpans,
    prev: &Bits,
    machine: Machine,
    z: f32,
) -> Vec<Island> {
    if img.width <= 0 || img.height <= 0 {
        return Vec::new();
    }
    let rows: Vec<&[(u32, u32)]> = (0..img.height).map(|y| spans.row(y)).collect();
    // Resin cures a little past the lit edge. Two areas of one layer, lit
    // together, cure across a dark pixel between them; on fine screens such
    // hairline gaps come from rounding, not from the model, and would show
    // as islands that need no support. An area also bonds to resin on the
    // layer below that it touches only at a corner.
    regions_within(&rows, img, BOND_GAP_PX, |y, x0, x1| {
        let (x0, x1) = (img.x0 + x0 as i32 - 1, img.x0 + x1 as i32 + 1);
        (img.y0 + y - 1..=img.y0 + y + 1).any(|row| prev.any_run(x0, x1, row))
    })
    .into_iter()
    .filter(|r| !r.flag && r.area >= 8)
    .map(|r| {
        let cx = r.sum_x as f32 / r.area as f32 + 0.5;
        let cy = r.sum_y as f32 / r.area as f32 + 0.5;
        let mm = from_px(cx, cy, machine);
        Island {
            x_mm: mm[0],
            y_mm: mm[1],
            z_mm: z,
            area_px: r.area,
            bbox: [
                img.x0 + r.min_x,
                img.y0 + r.min_y,
                img.x0 + r.max_x,
                img.y0 + r.max_y,
            ],
        }
    })
    .collect()
}

/// The islands of one layer, as slicing marks them: lit areas of `rle`, at
/// least 8 pixels, that touch nothing lit in `below`, the layer under it,
/// not even at a corner, and come no nearer than [`BOND_GAP_PX`] dark
/// pixels to a lit area of their own layer that does. Both are `width` ×
/// `height` runs; `z` is the layer's height.
pub fn islands_in(
    rle: &[u8],
    below: &[u8],
    width: u32,
    height: u32,
    machine: Machine,
    z: f32,
) -> Result<Vec<Island>, String> {
    let (w, h) = (width as i32, height as i32);
    let img = image_from_rle(rle, w, h)?;
    if img.width <= 0 {
        return Ok(Vec::new());
    }
    let under = image_from_rle(below, w, h)?;
    let mut bits = Bits::new(width as usize, height as usize);
    if under.width > 0 {
        paint_bits(&mut bits, &under, &lit_spans(&under));
    }
    Ok(find_islands(&img, &lit_spans(&img), &bits, machine, z))
}

/// Close small gaps, then paint the interior solid. Gray speckles and
/// pinholes up to about twice `radius` become 255. A cavity much larger
/// than that, such as a hollow, is left alone. The outer anti-aliased
/// fringe stays, because only the inside of the healed shape is forced.
fn heal_speckles(img: &mut Image, radius: i32) {
    let radius = radius.max(1);
    let w = img.width;
    let h = img.height;
    if w < 3 || h < 3 || img.pixels.len() < (w * h) as usize {
        return;
    }
    let r = radius as usize;
    let pw = w as usize + r * 2;
    let ph = h as usize + r * 2;
    let mut solid = vec![false; pw * ph];
    for y in 0..h as usize {
        for x in 0..w as usize {
            if img.pixels[y * w as usize + x] > 0 {
                solid[(y + r) * pw + (x + r)] = true;
            }
        }
    }
    let closed = morph_close(&solid, pw, ph, radius);
    let interior = erode_mask(&closed, pw, ph, 1);
    for y in 0..h as usize {
        for x in 0..w as usize {
            let i = y * w as usize + x;
            let p = (y + r) * pw + (x + r);
            if interior[p] || (closed[p] && img.pixels[i] == 0) {
                img.pixels[i] = 255;
            }
        }
    }
}

fn morph_close(solid: &[bool], w: usize, h: usize, radius: i32) -> Vec<bool> {
    let dilated = dilate_mask(solid, w, h, radius);
    erode_mask(&dilated, w, h, radius)
}

fn dilate_mask(solid: &[bool], w: usize, h: usize, radius: i32) -> Vec<bool> {
    window_any(solid, w, h, radius, true)
}

fn erode_mask(solid: &[bool], w: usize, h: usize, radius: i32) -> Vec<bool> {
    window_any(solid, w, h, radius, false)
}

/// `any` keeps a pixel when the window contains one solid pixel (dilate).
/// Otherwise the whole window must be solid and in-bounds (erode).
fn window_any(solid: &[bool], w: usize, h: usize, radius: i32, any: bool) -> Vec<bool> {
    let stride = w + 1;
    let mut integral = vec![0u32; stride * (h + 1)];
    for y in 0..h {
        let mut row = 0u32;
        for x in 0..w {
            row += u32::from(solid[y * w + x]);
            integral[(y + 1) * stride + (x + 1)] = integral[y * stride + (x + 1)] + row;
        }
    }
    let mut out = vec![false; w * h];
    let r = radius.max(0);
    let full = (r as u32 * 2) + 1;
    let full_area = full * full;
    for y in 0..h as i32 {
        for x in 0..w as i32 {
            let x0 = (x - r).max(0) as usize;
            let y0 = (y - r).max(0) as usize;
            let x1 = (x + r + 1).min(w as i32) as usize;
            let y1 = (y + r + 1).min(h as i32) as usize;
            let sum = integral[y1 * stride + x1] + integral[y0 * stride + x0]
                - integral[y0 * stride + x1]
                - integral[y1 * stride + x0];
            let span = ((x1 - x0) * (y1 - y0)) as u32;
            out[y as usize * w + x as usize] = if any {
                sum > 0
            } else {
                sum == span && span == full_area
            };
        }
    }
    out
}

/// Fill an enclosed empty spot no bigger than `max_area` pixels.
/// A hole in the mesh is larger than that and stays open.
fn fill_pinholes(img: &mut Image, max_area: u32) {
    if img.width <= 2 || img.height <= 2 || max_area == 0 {
        return;
    }
    let w = img.width;
    let h = img.height;
    let n = (w * h) as usize;
    if img.pixels.len() < n {
        return;
    }
    let pixels = &img.pixels;
    let mut seen = vec![false; n];
    let mut q = VecDeque::new();
    let consider = |x: i32, y: i32, seen: &[bool]| -> Option<usize> {
        if x < 0 || y < 0 || x >= w || y >= h {
            return None;
        }
        let i = (y * w + x) as usize;
        if seen[i] || pixels[i] > 0 {
            None
        } else {
            Some(i)
        }
    };
    for x in 0..w {
        for y in [0, h - 1] {
            if let Some(i) = consider(x, y, &seen) {
                seen[i] = true;
                q.push_back((x, y));
            }
        }
    }
    for y in 0..h {
        for x in [0, w - 1] {
            if let Some(i) = consider(x, y, &seen) {
                seen[i] = true;
                q.push_back((x, y));
            }
        }
    }
    let dirs = [(1i32, 0i32), (-1, 0), (0, 1), (0, -1)];
    while let Some((x, y)) = q.pop_front() {
        for (dx, dy) in dirs {
            if let Some(i) = consider(x + dx, y + dy, &seen) {
                seen[i] = true;
                q.push_back((x + dx, y + dy));
            }
        }
    }
    for start in 0..n {
        if seen[start] || img.pixels[start] > 0 {
            continue;
        }
        let mut stack = Vec::new();
        seen[start] = true;
        q.push_back(((start % w as usize) as i32, (start / w as usize) as i32));
        while let Some((x, y)) = q.pop_front() {
            stack.push((y as usize) * (w as usize) + (x as usize));
            for (dx, dy) in dirs {
                let nx = x + dx;
                let ny = y + dy;
                if nx < 0 || ny < 0 || nx >= w || ny >= h {
                    continue;
                }
                let i = (ny * w + nx) as usize;
                if seen[i] || img.pixels[i] > 0 {
                    continue;
                }
                seen[i] = true;
                q.push_back((nx, ny));
            }
        }
        if stack.len() as u32 <= max_area {
            for i in stack {
                img.pixels[i] = 255;
            }
        }
    }
}

/// Each pocket's centre and size in pixels, for pockets of 20 pixels or
/// more.
fn enclosed_of(pockets: &[cups::Pocket]) -> Vec<(i32, i32, u32)> {
    pockets
        .iter()
        .filter(|p| p.area >= 20)
        .map(|p| {
            let (x, y) = p.centre();
            (x, y, p.area)
        })
        .collect()
}

/// Dark pockets the layer closes all round: each one's centre and size in
/// pixels, for pockets of 20 pixels or more. Dark that reaches the edge of
/// the layer's box is open to the outside.
#[cfg(test)]
fn enclosed_centroids(img: &Image, spans: &RowSpans) -> Vec<(i32, i32, u32)> {
    if img.width <= 0 || img.height <= 0 {
        return Vec::new();
    }
    let (w, h) = (img.width as u32, img.height);
    let mut gaps: Vec<(u32, u32)> = Vec::new();
    let mut starts = Vec::with_capacity(h as usize + 1);
    for y in 0..h {
        starts.push(gaps.len());
        let mut x = 0u32;
        for &(x0, x1) in spans.row(y) {
            if x0 > x {
                gaps.push((x, x0));
            }
            x = x1;
        }
        if x < w {
            gaps.push((x, w));
        }
    }
    starts.push(gaps.len());
    let rows: Vec<&[(u32, u32)]> = (0..h as usize)
        .map(|y| &gaps[starts[y]..starts[y + 1]])
        .collect();
    regions(&rows, img, |y, x0, x1| {
        y == 0 || y == h - 1 || x0 == 0 || x1 == w
    })
    .into_iter()
    .filter(|r| !r.flag && r.area >= 20)
    .map(|r| {
        (
            (r.sum_x / r.area as i64) as i32,
            (r.sum_y / r.area as i64) as i32,
            r.area,
        )
    })
    .collect()
}

pub(crate) fn encode_rle(img: &Image, plate_w: i32, plate_h: i32) -> (Vec<u8>, u32, f64) {
    if img.width <= 0 || img.height <= 0 {
        let mut out = Vec::new();
        let n = (plate_w.max(0) as usize).saturating_mul(plate_h.max(0) as usize);
        push_pw0(&mut out, 0, n);
        return (out, 0, 0.0);
    }
    let content = img.width as i64 * img.height as i64;
    // A full-plate layer is tens of millions of pixels. Rows do not depend on
    // each other, so those layers split across cores. Smaller layers stay on
    // one core and keep a single run across empty rows. Inside a layer worker
    // the cores are already busy, so the encode stays on that worker.
    let nested = rayon::current_thread_index().is_some();
    if !nested && content >= 250_000 && plate_w > 0 && plate_h > 0 {
        encode_rle_rows(img, plate_w, plate_h)
    } else {
        encode_rle_serial(img, plate_w, plate_h)
    }
}

/// Rebuild the cropped gray image a layer stored. Empty plates stay empty
/// instead of allocating the full LCD.
fn image_from_rle(rle: &[u8], plate_w: i32, plate_h: i32) -> Result<Image, String> {
    if plate_w <= 0 || plate_h <= 0 {
        return Ok(Image::empty());
    }
    let n = (plate_w as usize)
        .checked_mul(plate_h as usize)
        .ok_or("resolution overflow")?;
    let mut min_x = plate_w;
    let mut min_y = plate_h;
    let mut max_x = -1i32;
    let mut max_y = -1i32;
    let mut i = 0usize;
    let mut p = 0usize;
    while i < rle.len() && p < n {
        let (color, reps, step) = next_run(rle, i)?;
        i += step;
        if reps == 0 || p + reps > n {
            return Err(format!("RLE run of {reps} at pixel {p} does not fit {n}"));
        }
        if color > 0 {
            cover_span(
                p,
                reps,
                plate_w as usize,
                &mut min_x,
                &mut min_y,
                &mut max_x,
                &mut max_y,
            );
        }
        p += reps;
    }
    if p != n {
        return Err(format!("RLE decoded {p} pixels, expected {n}"));
    }
    if max_x < min_x || max_y < min_y {
        return Ok(Image::empty());
    }
    let width = max_x - min_x + 1;
    let height = max_y - min_y + 1;
    let mut pixels = vec![0u8; (width * height) as usize];
    let w = plate_w as usize;
    i = 0;
    p = 0;
    while i < rle.len() && p < n {
        let (color, reps, step) = next_run(rle, i)?;
        i += step;
        if color > 0 {
            let mut left = p;
            let end = p + reps;
            while left < end {
                let y = left / w;
                let row_end = ((y + 1) * w).min(end);
                let lx = (left % w) as i32 - min_x;
                let ly = y as i32 - min_y;
                let count = row_end - left;
                let dst = (ly as usize) * width as usize + lx as usize;
                pixels[dst..dst + count].fill(color);
                left = row_end;
            }
        }
        p += reps;
    }
    Ok(Image {
        x0: min_x,
        y0: min_y,
        width,
        height,
        pixels,
    })
}

fn next_run(rle: &[u8], i: usize) -> Result<(u8, usize, usize), String> {
    if i >= rle.len() {
        return Err("RLE ended early".into());
    }
    let b = rle[i];
    let code = b >> 4;
    let low = b & 0x0f;
    if code == 0 || code == 0x0f {
        if i + 1 >= rle.len() {
            return Err("RLE ended inside a black or white run".into());
        }
        let reps = ((low as usize) << 8) | rle[i + 1] as usize;
        let color = if code == 0 { 0 } else { 255 };
        Ok((color, reps, 2))
    } else {
        let color = (code << 4) | code;
        Ok((color, low as usize, 1))
    }
}

fn cover_span(
    p: usize,
    reps: usize,
    plate_w: usize,
    min_x: &mut i32,
    min_y: &mut i32,
    max_x: &mut i32,
    max_y: &mut i32,
) {
    let mut left = p;
    let end = p + reps;
    while left < end {
        let y = (left / plate_w) as i32;
        let row_end = ((y as usize + 1) * plate_w).min(end);
        let x0 = (left % plate_w) as i32;
        let x1 = ((row_end - 1) % plate_w) as i32;
        *min_x = (*min_x).min(x0);
        *max_x = (*max_x).max(x1);
        *min_y = (*min_y).min(y);
        *max_y = (*max_y).max(y);
        left = row_end;
    }
}

fn box_blur(img: &mut Image, radius: i32) {
    let radius = radius.max(0) as usize;
    if radius == 0 || img.width < 1 || img.height < 1 {
        return;
    }
    let w = img.width as usize;
    let h = img.height as usize;
    if img.pixels.len() < w * h {
        return;
    }
    let mut tmp = vec![0u8; w * h];
    blur_rows(&img.pixels, &mut tmp, w, h, radius);
    blur_cols(&tmp, &mut img.pixels, w, h, radius);
}

fn blur_rows(src: &[u8], dst: &mut [u8], w: usize, h: usize, radius: usize) {
    for y in 0..h {
        let row = y * w;
        let mut prefix = vec![0u32; w + 1];
        for x in 0..w {
            prefix[x + 1] = prefix[x] + src[row + x] as u32;
        }
        for x in 0..w {
            let a = x.saturating_sub(radius);
            let b = (x + radius).min(w - 1);
            let sum = prefix[b + 1] - prefix[a];
            let n = (b - a + 1) as u32;
            dst[row + x] = (sum / n) as u8;
        }
    }
}

fn blur_cols(src: &[u8], dst: &mut [u8], w: usize, h: usize, radius: usize) {
    for x in 0..w {
        let mut prefix = vec![0u32; h + 1];
        for y in 0..h {
            prefix[y + 1] = prefix[y] + src[y * w + x] as u32;
        }
        for y in 0..h {
            let a = y.saturating_sub(radius);
            let b = (y + radius).min(h - 1);
            let sum = prefix[b + 1] - prefix[a];
            let n = (b - a + 1) as u32;
            dst[y * w + x] = (sum / n) as u8;
        }
    }
}

fn encode_rle_serial(img: &Image, plate_w: i32, plate_h: i32) -> (Vec<u8>, u32, f64) {
    let mut out = Vec::new();
    let mut nonzero = 0u32;
    let mut coverage = 0.0f64;
    let mut run_color: i32 = -1;
    let mut run_len = 0i32;
    let emit = |out: &mut Vec<u8>, run_color: &mut i32, run_len: &mut i32, color: i32, len: i32| {
        if len <= 0 {
            return;
        }
        if color == *run_color {
            *run_len += len;
            return;
        }
        if *run_color >= 0 && *run_len > 0 {
            push_pw0(out, *run_color as u8, *run_len as usize);
        }
        *run_color = color;
        *run_len = len;
    };
    for y in 0..plate_h {
        let inside = img.height > 0 && y >= img.y0 && y < img.y0 + img.height;
        if !inside {
            emit(&mut out, &mut run_color, &mut run_len, 0, plate_w);
            continue;
        }
        let left = img.x0.clamp(0, plate_w);
        let right = (img.x0 + img.width).clamp(0, plate_w);
        emit(&mut out, &mut run_color, &mut run_len, 0, left);
        let row = (y - img.y0) as usize * img.width as usize;
        let pixels = &img.pixels[row + (left - img.x0) as usize..row + (right - img.x0) as usize];
        row_runs(pixels, &mut nonzero, &mut coverage, |color, len| {
            emit(&mut out, &mut run_color, &mut run_len, color, len)
        });
        emit(&mut out, &mut run_color, &mut run_len, 0, plate_w - right);
    }
    if run_color >= 0 && run_len > 0 {
        push_pw0(&mut out, run_color as u8, run_len as usize);
    }
    (out, nonzero, coverage)
}

fn encode_rle_rows(img: &Image, plate_w: i32, plate_h: i32) -> (Vec<u8>, u32, f64) {
    let y_start = img.y0.clamp(0, plate_h);
    let y_end = (img.y0 + img.height).clamp(y_start, plate_h);
    let mut out = Vec::new();
    push_pw0(
        &mut out,
        0,
        (y_start as usize).saturating_mul(plate_w as usize),
    );
    let rows: Vec<(Vec<u8>, u32, f64)> = (y_start..y_end)
        .into_par_iter()
        .map(|y| encode_one_row(img, plate_w, y))
        .collect();
    let mut nonzero = 0u32;
    let mut coverage = 0.0f64;
    for (bytes, nz, cov) in rows {
        out.extend_from_slice(&bytes);
        nonzero += nz;
        coverage += cov;
    }
    push_pw0(
        &mut out,
        0,
        ((plate_h - y_end) as usize).saturating_mul(plate_w as usize),
    );
    (out, nonzero, coverage)
}

fn encode_one_row(img: &Image, plate_w: i32, y: i32) -> (Vec<u8>, u32, f64) {
    let mut out = Vec::new();
    let mut nonzero = 0u32;
    let mut coverage = 0.0f64;
    let mut run_color: i32 = -1;
    let mut run_len = 0i32;
    let emit = |out: &mut Vec<u8>, run_color: &mut i32, run_len: &mut i32, color: i32, len: i32| {
        if len <= 0 {
            return;
        }
        if color == *run_color {
            *run_len += len;
            return;
        }
        if *run_color >= 0 && *run_len > 0 {
            push_pw0(out, *run_color as u8, *run_len as usize);
        }
        *run_color = color;
        *run_len = len;
    };
    let left = img.x0.clamp(0, plate_w);
    let right = (img.x0 + img.width).clamp(0, plate_w);
    emit(&mut out, &mut run_color, &mut run_len, 0, left);
    if img.height > 0 && y >= img.y0 && y < img.y0 + img.height {
        let row = (y - img.y0) as usize * img.width as usize;
        let pixels = &img.pixels[row + (left - img.x0) as usize..row + (right - img.x0) as usize];
        row_runs(pixels, &mut nonzero, &mut coverage, |color, len| {
            emit(&mut out, &mut run_color, &mut run_len, color, len)
        });
    } else if right > left {
        emit(&mut out, &mut run_color, &mut run_len, 0, right - left);
    }
    emit(&mut out, &mut run_color, &mut run_len, 0, plate_w - right);
    if run_color >= 0 && run_len > 0 {
        push_pw0(&mut out, run_color as u8, run_len as usize);
    }
    (out, nonzero, coverage)
}

/// Hand one row's pixels to `emit` as runs of the same 4-bit level, and
/// count the lit pixels and their coverage. Dark and full runs are skipped
/// eight pixels at a time; only the soft edge goes pixel by pixel.
fn row_runs(row: &[u8], nonzero: &mut u32, coverage: &mut f64, mut emit: impl FnMut(i32, i32)) {
    let mut x = 0;
    while x < row.len() {
        let v = row[x];
        let end = match v {
            0 => next_lit(row, x),
            255 => next_unfull(row, x),
            _ => x + 1,
        };
        let len = end - x;
        if v > 0 {
            *nonzero += len as u32;
            *coverage += v as f64 / 255.0 * len as f64;
        }
        emit((v >> 4) as i32, len as i32);
        x = end;
    }
}

fn push_pw0(out: &mut Vec<u8>, color: u8, mut len: usize) {
    // color is already 0..=15
    while len > 0 {
        if color == 0 || color == 15 {
            let done = len.min(0xfff);
            let packed = (done as u16) | ((color as u16) << 12);
            out.push((packed >> 8) as u8);
            out.push((packed & 0xff) as u8);
            len -= done;
        } else {
            let done = len.min(0xf);
            out.push((done as u8) | (color << 4));
            len -= done;
        }
    }
}

/// Call `f(y, row)` for every row of a layer, rebuilding one row at a time
/// from the runs. A short stream ends in black; extra runs are ignored.
pub fn for_each_row(rle: &[u8], width: u32, height: u32, mut f: impl FnMut(u32, &[u8])) {
    let w = width as usize;
    if w == 0 {
        return;
    }
    let mut row = vec![0u8; w];
    let mut filled = 0usize;
    let mut y = 0u32;
    for (gray, mut len) in rle_runs(rle) {
        while len > 0 && y < height {
            let take = len.min(w - filled);
            row[filled..filled + take].fill(gray);
            filled += take;
            len -= take;
            if filled == w {
                f(y, &row);
                y += 1;
                filled = 0;
            }
        }
        if y >= height {
            return;
        }
    }
    if y < height {
        row[filled..].fill(0);
        f(y, &row);
        y += 1;
        row.fill(0);
        while y < height {
            f(y, &row);
            y += 1;
        }
    }
}

/// The separate lit parts of one layer: parts touch at an edge or a corner.
/// Areas are gray-weighted pixels, so a half-lit edge pixel counts a half.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Parts {
    pub count: u32,
    pub largest_px: f64,
    pub smallest_px: f64,
    pub lit_px: f64,
}

/// Count a layer's parts and measure them, as stored in its runs.
///
/// Works on the runs, never on pixels: each row's lit spans are joined to
/// the spans they touch in the row above with a union-find.
pub fn rle_parts(rle: &[u8], width: u32) -> Parts {
    let w = width.max(1) as usize;
    let mut parent: Vec<u32> = Vec::new();
    // Summed gray of each part, kept at its root.
    let mut size: Vec<u64> = Vec::new();
    // Lit spans of the row above and of this row: start, end (exclusive), label.
    let mut above: Vec<(usize, usize, u32)> = Vec::new();
    let mut here: Vec<(usize, usize, u32)> = Vec::new();
    let mut row = 0usize;
    let mut first = 0usize; // first span above that can still touch
    let mut pos = 0usize;

    fn root(parent: &mut [u32], mut a: u32) -> u32 {
        while parent[a as usize] != a {
            let up = parent[parent[a as usize] as usize];
            parent[a as usize] = up;
            a = up;
        }
        a
    }

    for (gray, len) in rle_runs(rle) {
        if gray == 0 {
            pos += len;
            continue;
        }
        let end = pos + len;
        let mut start = pos;
        while start < end {
            let r = start / w;
            if r != row {
                if r == row + 1 {
                    std::mem::swap(&mut above, &mut here);
                } else {
                    above.clear();
                }
                here.clear();
                row = r;
                first = 0;
            }
            let x0 = start - r * w;
            let x1 = (end - r * w).min(w);
            start = r * w + x1;
            let weight = (x1 - x0) as u64 * gray as u64;
            let label = match here.last_mut() {
                // Touches the span just before it in this row: grow that one.
                Some(last) if last.1 == x0 => {
                    last.1 = x1;
                    let top = root(&mut parent, last.2);
                    size[top as usize] += weight;
                    last.2
                }
                _ => {
                    let label = parent.len() as u32;
                    parent.push(label);
                    size.push(weight);
                    here.push((x0, x1, label));
                    label
                }
            };
            while first < above.len() && above[first].1 < x0 {
                first += 1;
            }
            let mut k = first;
            while k < above.len() && above[k].0 <= x1 {
                let a = root(&mut parent, label);
                let b = root(&mut parent, above[k].2);
                if a != b {
                    let (big, small) = if size[a as usize] >= size[b as usize] {
                        (a, b)
                    } else {
                        (b, a)
                    };
                    parent[small as usize] = big;
                    size[big as usize] += size[small as usize];
                }
                k += 1;
            }
        }
        pos = end;
    }
    let mut count = 0;
    let mut largest = 0;
    let mut smallest = u64::MAX;
    let mut lit = 0;
    for i in 0..parent.len() {
        if parent[i] == i as u32 {
            count += 1;
            largest = largest.max(size[i]);
            smallest = smallest.min(size[i]);
            lit += size[i];
        }
    }
    Parts {
        count,
        largest_px: largest as f64 / 255.0,
        smallest_px: if count == 0 {
            0.0
        } else {
            smallest as f64 / 255.0
        },
        lit_px: lit as f64 / 255.0,
    }
}

/// The lit pixel rectangle of one RLE layer, `[x0, y0, x1, y1]` inclusive.
pub fn rle_bounds(rle: &[u8], width: u32) -> Option<[u32; 4]> {
    rle_bounds_from(rle, width, 1)
}

/// The rectangle of pixels at least `min_gray`, `[x0, y0, x1, y1]`
/// inclusive: what a writer without gray prints.
pub fn rle_bounds_from(rle: &[u8], width: u32, min_gray: u8) -> Option<[u32; 4]> {
    let w = width as usize;
    if w == 0 {
        return None;
    }
    let mut bounds: Option<[usize; 4]> = None;
    let mut p = 0usize;
    for (gray, len) in rle_runs(rle) {
        if gray >= min_gray.max(1) && len > 0 {
            let (y0, y1) = (p / w, (p + len - 1) / w);
            let (x0, x1) = if y0 == y1 {
                (p % w, (p + len - 1) % w)
            } else {
                (0, w - 1)
            };
            let b = bounds.get_or_insert([x0, y0, x1, y1]);
            b[0] = b[0].min(x0);
            b[1] = b[1].min(y0);
            b[2] = b[2].max(x1);
            b[3] = b[3].max(y1);
        }
        p += len;
    }
    bounds.map(|b| b.map(|v| v as u32))
}

impl Slice {
    /// The lit pixel rectangle over every layer, `[x0, y0, x1, y1]` inclusive.
    pub fn lit_bounds(&self) -> Option<[u32; 4]> {
        self.layers
            .iter()
            .filter_map(|layer| rle_bounds(&layer.rle, self.width))
            .reduce(|a, b| {
                [
                    a[0].min(b[0]),
                    a[1].min(b[1]),
                    a[2].max(b[2]),
                    a[3].max(b[3]),
                ]
            })
    }

    /// True when some layer's trip, as a file with `support` keeps it, is
    /// not its bottom or normal one, so the file has to mark its layers as
    /// carrying their own.
    pub fn moves_vary(&self, s: &PrintSettings, support: LiftSupport) -> bool {
        self.layers.iter().any(|layer| {
            let global = s.layer_move(layer.index);
            support.written(layer.motion, global) != support.global(global)
        })
    }

    /// True when some layer cures for longer or shorter than the bottom,
    /// transition and normal times of `s` give it, as in a file another tool
    /// edited layer by layer. Such a file has to mark its layers as carrying
    /// their own values.
    pub fn exposures_vary(&self, s: &PrintSettings) -> bool {
        self.layers
            .iter()
            .any(|layer| (layer.exposure_s - s.layer_exposure(layer.index)).abs() > 1e-3)
    }

    /// True when a file with `support` must mark its layers as carrying
    /// their own exposure and trip.
    pub fn layers_vary(&self, s: &PrintSettings, support: LiftSupport) -> bool {
        s.transition_layers > 0
            || s.bottom_rest_before_s > s.rest_before_s
            || self.moves_vary(s, support)
            || self.exposures_vary(s)
            || self.heights_vary()
    }

    /// True when the layers are not all one thickness, as with variable
    /// layer height. Only a file that gives each layer its own height or
    /// position can hold such a slice.
    pub fn heights_vary(&self) -> bool {
        let (thin, thick) = self.thickness_range();
        thick - thin > 1e-4
    }

    /// The thinnest and thickest layer, in mm. The later steps of a layer
    /// cured in steps add no height and do not count.
    pub fn thickness_range(&self) -> (f32, f32) {
        let range = self
            .layers
            .iter()
            .filter(|l| l.thickness_mm > 0.0)
            .fold((f32::MAX, 0.0f32), |(lo, hi), l| {
                (lo.min(l.thickness_mm), hi.max(l.thickness_mm))
            });
        if range.0 > range.1 { (0.0, 0.0) } else { range }
    }

    /// Give every layer the exposure `s` sets for it: the bottom time, the
    /// transition ramp, then the normal time, scaled for a layer thicker or
    /// thinner than the layer height.
    pub fn apply_exposures(&mut self, s: &PrintSettings) {
        for layer in &mut self.layers {
            layer.exposure_s = s.exposure_at(layer.index, layer.thickness_mm);
        }
    }

    /// Give every layer the trip `s` sets for it, as a fresh slice would,
    /// dynamic lift included.
    pub fn apply_moves(&mut self, s: &PrintSettings) {
        for layer in &mut self.layers {
            layer.motion = s.layer_move(layer.index);
        }
        if s.dynamic_lift {
            apply_dynamic_lift(&mut self.layers, s);
        }
    }

    /// The trip a layer gets in a file with `support` that runs it `at`
    /// the layer's cure.
    pub fn written_move(
        &self,
        layer: &Layer,
        s: &PrintSettings,
        support: LiftSupport,
        at: TripAt,
    ) -> Move {
        let trip = self.trip_at(layer, at);
        let global = s.layer_move(layer.index);
        // A step that stays put stays put, even where the file keeps the
        // trip's second stage only once for the whole print.
        if support.per_layer && trip.lift_mm <= 0.0 {
            let stay = global.stay();
            return support.written(stay, stay);
        }
        support.written(trip, global)
    }

    /// The trip `layer` keeps in a file that runs it `at` the cure. A
    /// layer cured in steps trips once: before its first step, or after
    /// its last, with the trip whichever of its steps kept it.
    pub fn trip_at(&self, layer: &Layer, at: TripAt) -> Move {
        let i = layer.index as usize;
        let same = |l: &Layer| (l.z_top_mm - layer.z_top_mm).abs() < 1e-5;
        if self.layers.get(i).is_none_or(|l| !same(l)) {
            return layer.motion;
        }
        let first = (0..i)
            .rev()
            .take_while(|&j| same(&self.layers[j]))
            .last()
            .unwrap_or(i);
        let last = (i + 1..self.layers.len())
            .take_while(|&j| same(&self.layers[j]))
            .last()
            .unwrap_or(i);
        if first == last {
            return layer.motion;
        }
        let runs = match at {
            TripAt::Before => i == first,
            TripAt::After => i == last,
        };
        if !runs {
            return layer.motion.stay();
        }
        self.layers[first..=last]
            .iter()
            .map(|l| l.motion)
            .max_by(|a, b| a.lift_mm.total_cmp(&b.lift_mm))
            .unwrap_or(layer.motion)
    }
}

/// When a file runs the trip between layers: before the next layer's cure,
/// as layer scripts move, or after the layer's own cure, as the binary
/// files' lift does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TripAt {
    Before,
    After,
}

/// Walk a layer's runs as `(gray, length)` without building the bitmap.
/// Writers for other containers re-encode from this, so a 16K layer never
/// needs a full-size buffer. A truncated stream simply ends.
pub fn rle_runs(rle: &[u8]) -> RleRuns<'_> {
    RleRuns { rle, i: 0 }
}

pub struct RleRuns<'a> {
    rle: &'a [u8],
    i: usize,
}

impl Iterator for RleRuns<'_> {
    type Item = (u8, usize);

    fn next(&mut self) -> Option<(u8, usize)> {
        let b = *self.rle.get(self.i)?;
        let code = b >> 4;
        let low = b & 0x0f;
        if code == 0 || code == 0x0f {
            let next = *self.rle.get(self.i + 1)?;
            self.i += 2;
            let reps = ((low as usize) << 8) | next as usize;
            Some((if code == 0 { 0 } else { 255 }, reps))
        } else {
            self.i += 1;
            Some(((code << 4) | code, low as usize))
        }
    }
}

pub fn decode_rle(rle: &[u8], width: u32, height: u32) -> Result<Vec<u8>, String> {
    let n = (width as usize)
        .checked_mul(height as usize)
        .ok_or("resolution overflow")?;
    let mut pixels = vec![0u8; n];
    let mut i = 0usize;
    let mut p = 0usize;
    while i < rle.len() && p < n {
        let b = rle[i];
        let code = b >> 4;
        let low = b & 0x0f;
        let (color, reps) = if code == 0 || code == 0x0f {
            i += 1;
            if i >= rle.len() {
                return Err("RLE ended inside a black or white run".into());
            }
            let reps = ((low as usize) << 8) | rle[i] as usize;
            let color = if code == 0 { 0 } else { 255 };
            i += 1;
            (color, reps)
        } else {
            i += 1;
            let color = (code << 4) | code;
            (color, low as usize)
        };
        if reps == 0 || p + reps > n {
            return Err(format!("RLE run of {reps} at pixel {p} does not fit {n}"));
        }
        pixels[p..p + reps].fill(color);
        p += reps;
    }
    if p != n {
        return Err(format!("RLE decoded {p} pixels, expected {n}"));
    }
    Ok(pixels)
}

/// One point per column: the lowest island in a cell.
/// A floating blob is an island on many layers. A support wants the first one.
pub fn island_contacts(
    islands: impl IntoIterator<Item = (f32, f32, f32)>,
    cell_mm: f32,
) -> Vec<(f32, f32, f32)> {
    let cell = cell_mm.max(0.2);
    let mut map: HashMap<(i32, i32), (f32, f32, f32)> = HashMap::new();
    for (x, y, z) in islands {
        let key = ((x / cell).round() as i32, (y / cell).round() as i32);
        map.entry(key)
            .and_modify(|old| {
                if z < old.2 {
                    *old = (x, y, z);
                }
            })
            .or_insert((x, y, z));
    }
    let mut out: Vec<(f32, f32, f32)> = map.into_values().collect();
    out.sort_by(|a, b| a.2.total_cmp(&b.2).then(a.0.total_cmp(&b.0)));
    out.truncate(500);
    out
}

/// Downsample a decoded full-plate gray image. `island_boxes` tints matches red.
pub fn preview_rgba(
    rle: &[u8],
    width: u32,
    height: u32,
    max_edge: u32,
    islands: &[Island],
) -> Result<(u32, u32, Vec<u8>), String> {
    let scale = (max_edge as f32 / width as f32).min(max_edge as f32 / height as f32);
    let dw = ((width as f32 * scale).round() as u32).max(1);
    let dh = ((height as f32 * scale).round() as u32).max(1);
    let src = decode_rle(rle, width, height)?;
    let mut rgba = vec![0u8; (dw * dh * 4) as usize];
    for y in 0..dh {
        for x in 0..dw {
            let sx = ((x as f32 + 0.5) / dw as f32 * width as f32) as u32;
            let sy = ((y as f32 + 0.5) / dh as f32 * height as f32) as u32;
            let sx = sx.min(width - 1);
            let sy = sy.min(height - 1);
            let v = src[(sy * width + sx) as usize];
            let mut r = v;
            let mut g = v;
            let mut b = v;
            if v > 0 {
                let ix = sx as i32;
                let iy = sy as i32;
                for island in islands {
                    if ix >= island.bbox[0]
                        && iy >= island.bbox[1]
                        && ix <= island.bbox[2]
                        && iy <= island.bbox[3]
                    {
                        r = 230;
                        g = 70;
                        b = 60;
                        break;
                    }
                }
            }
            let o = ((y * dw + x) * 4) as usize;
            rgba[o] = r;
            rgba[o + 1] = g;
            rgba[o + 2] = b;
            rgba[o + 3] = 255;
        }
    }
    Ok((dw, dh, rgba))
}

/// How much taller than wide a printer pixel is. Most screens have square
/// pixels; many 12K and 16K screens have pixels a quarter taller than they
/// are wide. The preview draws them that shape, so a round hole shows round.
pub fn pixel_aspect(machine: Machine) -> f32 {
    let aspect = machine.pixel_um_y / machine.pixel_um;
    if aspect.is_finite() && aspect > 0.0 {
        aspect.clamp(0.05, 20.0)
    } else {
        1.0
    }
}

/// How many screen pixels one printer pixel gets across when the whole
/// plate fits. A printer pixel is `aspect` times as tall as it is wide.
pub fn preview_fit_zoom(src_w: u32, src_h: u32, out_w: u32, out_h: u32, aspect: f32) -> f32 {
    if src_w == 0 || src_h == 0 || out_w == 0 || out_h == 0 {
        return 1.0;
    }
    (out_w as f32 / src_w as f32)
        .min(out_h as f32 / (src_h as f32 * aspect.max(1e-4)))
        .max(1e-4)
}

/// Keep a zoom that can still show the whole plate, and can still reach one
/// printer pixel per screen pixel.
pub fn clamp_preview_zoom(zoom: f32, fit: f32) -> f32 {
    let fit = fit.max(1e-4);
    zoom.clamp(fit.min(1.0), 32.0_f32.max(fit))
}

/// Source-pixel position under a point in the preview image.
/// `tx` and `ty` are texture pixels, origin at the top left; `zoom` is
/// screen pixels across a printer pixel, `aspect` its height over width.
pub fn source_at(
    center: [f32; 2],
    zoom: f32,
    aspect: f32,
    out_w: u32,
    out_h: u32,
    tx: f32,
    ty: f32,
) -> [f32; 2] {
    let zoom = zoom.max(1e-4);
    [
        center[0] + (tx - out_w as f32 * 0.5) / zoom,
        center[1] + (ty - out_h as f32 * 0.5) / (zoom * aspect.max(1e-4)),
    ]
}

/// Center that keeps `src` under the same preview point after a zoom change.
pub fn center_keeping(
    src: [f32; 2],
    zoom: f32,
    aspect: f32,
    out_w: u32,
    out_h: u32,
    tx: f32,
    ty: f32,
) -> [f32; 2] {
    let zoom = zoom.max(1e-4);
    [
        src[0] - (tx - out_w as f32 * 0.5) / zoom,
        src[1] - (ty - out_h as f32 * 0.5) / (zoom * aspect.max(1e-4)),
    ]
}

/// Stop the plate sliding out of the window. A view larger than the plate
/// stays centered on it.
pub fn clamp_preview_center(
    center: [f32; 2],
    zoom: f32,
    aspect: f32,
    src_w: u32,
    src_h: u32,
    out_w: u32,
    out_h: u32,
) -> [f32; 2] {
    let zoom = zoom.max(1e-4);
    let half_x = out_w as f32 * 0.5 / zoom;
    let half_y = out_h as f32 * 0.5 / (zoom * aspect.max(1e-4));
    let cx = if half_x * 2.0 >= src_w as f32 {
        src_w as f32 * 0.5
    } else {
        center[0].clamp(half_x, src_w as f32 - half_x)
    };
    let cy = if half_y * 2.0 >= src_h as f32 {
        src_h as f32 * 0.5
    } else {
        center[1].clamp(half_y, src_h as f32 - half_y)
    };
    [cx, cy]
}

/// Draw the visible window of a decoded layer.
///
/// `zoom` is screen pixels across a printer pixel, `aspect` how much taller
/// than wide a printer pixel is, and `center` is the printer pixel in the
/// middle of the window. Below 1:1 a texel covers several
/// printer pixels and keeps any exposed one, so a thin gap is not dropped
/// the way a single point sample drops it. At 1:1 and closer, each texel is
/// the printer pixel under it.
#[allow(clippy::too_many_arguments)]
pub fn preview_window(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    out_w: u32,
    out_h: u32,
    center: [f32; 2],
    zoom: f32,
    aspect: f32,
    islands: &[Island],
    out: &mut Vec<u8>,
) {
    let n = (out_w as usize)
        .saturating_mul(out_h as usize)
        .saturating_mul(4);
    out.clear();
    out.resize(n, 0);
    if src_w == 0
        || src_h == 0
        || out_w == 0
        || out_h == 0
        || src.len() < (src_w as usize) * (src_h as usize)
    {
        return;
    }
    let zoom = zoom.max(1e-4);
    let zoom_y = zoom * aspect.max(1e-4);
    let sw = src_w as i32;
    let sh = src_h as i32;
    for y in 0..out_h {
        let sy0 = center[1] + (y as f32 - out_h as f32 * 0.5) / zoom_y;
        let sy1 = sy0 + 1.0 / zoom_y;
        for x in 0..out_w {
            let sx0 = center[0] + (x as f32 - out_w as f32 * 0.5) / zoom;
            let sx1 = sx0 + 1.0 / zoom;
            let (v, ix, iy) = preview_cover(src, sw, sh, sx0, sy0, sx1, sy1);
            let mut r = v;
            let mut g = v;
            let mut b = v;
            if v > 0 {
                for island in islands {
                    if ix >= island.bbox[0]
                        && iy >= island.bbox[1]
                        && ix <= island.bbox[2]
                        && iy <= island.bbox[3]
                    {
                        r = 230;
                        g = 70;
                        b = 60;
                        break;
                    }
                }
            }
            let o = ((y as usize) * (out_w as usize) + x as usize) * 4;
            out[o] = r;
            out[o + 1] = g;
            out[o + 2] = b;
            out[o + 3] = 255;
        }
    }
}

/// Brightest printer pixel in the half-open source rectangle.
/// A texel that covers one pixel or less reads that pixel, so zooming in
/// does not smear a gap shut.
fn preview_cover(src: &[u8], w: i32, h: i32, x0: f32, y0: f32, x1: f32, y1: f32) -> (u8, i32, i32) {
    let (x0, x1) = if x1 < x0 { (x1, x0) } else { (x0, x1) };
    let (y0, y1) = if y1 < y0 { (y1, y0) } else { (y0, y1) };
    if x1 - x0 <= 1.001 && y1 - y0 <= 1.001 {
        let ix = (x0 + (x1 - x0) * 0.5).floor() as i32;
        let iy = (y0 + (y1 - y0) * 0.5).floor() as i32;
        if ix < 0 || iy < 0 || ix >= w || iy >= h {
            return (0, ix, iy);
        }
        let v = src[(iy as usize) * (w as usize) + ix as usize];
        return (v, ix, iy);
    }
    let xa = (x0.floor() as i32).max(0);
    let ya = (y0.floor() as i32).max(0);
    let xb = (x1.ceil() as i32).min(w);
    let yb = (y1.ceil() as i32).min(h);
    let mut best = 0u8;
    let mut bx = xa;
    let mut by = ya;
    for y in ya..yb {
        let row = (y as usize) * (w as usize);
        for x in xa..xb {
            let v = src[row + x as usize];
            if v >= best {
                best = v;
                bx = x;
                by = y;
            }
        }
    }
    (best, bx, by)
}

/// The sliced layer as a plate-aligned image. Empty pixels are transparent.
/// World millimetres go through the same mirror and rotation as the file,
/// so a white pixel sits on the model that produced it.
pub fn layer_on_plate(
    rle: &[u8],
    width: u32,
    height: u32,
    machine: Machine,
    max_edge: u32,
) -> Result<(u32, u32, Vec<u8>), String> {
    if width == 0 || height == 0 {
        return Err("empty layer".into());
    }
    let src = decode_rle(rle, width, height)?;
    let aspect = machine.size_x / machine.size_y.max(0.1);
    let max_edge = max_edge.clamp(32, 1024);
    let (dw, dh) = if aspect >= 1.0 {
        (max_edge, ((max_edge as f32 / aspect).round() as u32).max(1))
    } else {
        (((max_edge as f32 * aspect).round() as u32).max(1), max_edge)
    };
    let mut rgba = vec![0u8; (dw * dh * 4) as usize];
    for y in 0..dh {
        for x in 0..dw {
            let mx = (x as f32 + 0.5) / dw as f32 * machine.size_x;
            let my = (y as f32 + 0.5) / dh as f32 * machine.size_y;
            let [px, py] = to_px([mx, my], machine);
            let ix = px.floor() as i32;
            let iy = py.floor() as i32;
            let v = if ix >= 0 && iy >= 0 && (ix as u32) < width && (iy as u32) < height {
                src[(iy as u32 * width + ix as u32) as usize]
            } else {
                0
            };
            let o = ((y * dw + x) * 4) as usize;
            if v > 0 {
                rgba[o] = 232;
                rgba[o + 1] = 148;
                rgba[o + 2] = 48;
                rgba[o + 3] = v.max(170);
            }
        }
    }
    Ok((dw, dh, rgba))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::box_mesh;
    use crate::printer::{FootMode, PrintFormat, PrintSettings};

    fn machine_no_flip() -> Machine {
        let mut m = Machine::photon_m3_max();
        m.rotate_180 = false;
        m
    }

    /// A closed square outline, wound one way, from (x0, y0) to (x1, y1) in pixels.
    fn square(x0: f32, y0: f32, x1: f32, y1: f32) -> Vec<([f32; 2], [f32; 2])> {
        vec![
            ([x0, y0], [x1, y0]),
            ([x1, y0], [x1, y1]),
            ([x1, y1], [x0, y1]),
            ([x0, y1], [x0, y0]),
        ]
    }

    fn at(img: &Image, x: i32, y: i32) -> u8 {
        img.pixels[((y - img.y0) * img.width + (x - img.x0)) as usize]
    }

    fn part(min: [f32; 3], max: [f32; 3], support: bool) -> Solid {
        let mesh = box_mesh(min, max);
        Solid {
            vertices: mesh.vertices,
            indices: mesh.indices,
            hollow: None,
            negative: false,
            watertight: true,
            support,
        }
    }

    #[test]
    fn drains_take_out_every_pixel_in_reach_and_no_other() {
        let mut m = machine_no_flip();
        (m.res_x, m.res_y) = (200, 160);
        let full = Image {
            x0: 20,
            y0: 10,
            width: 150,
            height: 130,
            pixels: vec![255; 150 * 130],
        };
        let mm = |x: f32, y: f32| {
            let p = from_px(x, y, m);
            [p[0], p[1], 1.0]
        };
        let drain = |at: [f32; 3], axis: [f32; 3]| Drain {
            origin: at,
            axis,
            radius_mm: 1.2,
            inner_radius_mm: 0.6,
            extend_mm: 0.7,
            depth_mm: 4.0,
        };
        let drains = [
            drain(mm(60.0, 60.0), [0.0, 0.0, 1.0]),
            drain(mm(110.0, 90.0), [1.0, -0.4, 0.3]),
            // Partly off the lit part, and wholly off the layer.
            drain(mm(21.0, 12.0), [-1.0, 0.0, 0.0]),
            drain([5.0, 5.0, 40.0], [0.0, 0.0, 1.0]),
        ];
        for (mirror_x, mirror_y, rotate_180) in [
            (false, false, false),
            (true, false, false),
            (false, true, true),
        ] {
            (m.mirror_x, m.mirror_y, m.rotate_180) = (mirror_x, mirror_y, rotate_180);
            for z in [0.2f32, 1.0, 2.5, 6.0] {
                let mut img = full.clone();
                apply_drains(&mut img, &drains, z, m);
                for y in 0..img.height {
                    for x in 0..img.width {
                        let p = from_px((img.x0 + x) as f32 + 0.5, (img.y0 + y) as f32 + 0.5, m);
                        let out = drains.iter().any(|d| Bore::of(d).holds([p[0], p[1], z]));
                        let lit = img.pixels[(y * img.width + x) as usize] > 0;
                        assert_eq!(lit, !out, "({x}, {y}) at {z}");
                    }
                }
            }
        }
    }

    #[test]
    fn shrink_compensation_takes_the_drains_and_the_supports_along() {
        let s = PrintSettings {
            shrink_xy_pct: 4.0,
            shrink_z_pct: 2.0,
            ..PrintSettings::default()
        };
        let solids = [
            part([10.0, 10.0, 0.0], [90.0, 50.0, 40.0], false),
            part([10.0, 10.0, 0.0], [11.0, 11.0, 5.0], true),
        ];
        // A drain straight through the wall at the far end.
        let drain = Drain {
            origin: [90.0, 30.0, 20.0],
            axis: [-1.0, 0.0, 0.0],
            radius_mm: 1.0,
            inner_radius_mm: 1.0,
            extend_mm: 0.5,
            depth_mm: 3.0,
        };
        let k = Shrink::of(&solids, &s).unwrap();
        let scaled = k.solids(&solids);
        assert!(scaled[1].support && scaled[1].watertight && !scaled[0].support);
        let wall = scaled[0].vertices.iter().map(|v| v[0]).fold(0.0, f32::max);
        assert!(wall > 91.0, "{wall}");
        let moved = k.drains(&[drain])[0];
        assert!((moved.origin[0] - wall).abs() < 1e-3, "{moved:?}");
        assert!((moved.origin[2] - 20.0 / 0.98).abs() < 1e-3);
        assert!((moved.depth_mm - 3.0 / 0.96).abs() < 1e-3);
        let off = PrintSettings::default();
        assert!(Shrink::of(&solids, &off).is_none());
    }

    #[test]
    fn anti_aliasing_shades_edges_across_the_plate_as_well_as_along_it() {
        // Every edge of this square covers three quarters of its pixels, so
        // with 4x anti-aliasing all four get the same grey: the top and
        // bottom ones too, which one scanline per row used to leave stepped.
        let outline = square(10.25, 30.25, 20.75, 40.75);
        for fill in [
            fill_nonzero as fn(&[([f32; 2], [f32; 2])], Machine, u8) -> Image,
            fill_segments,
        ] {
            let img = fill(&outline, machine_no_flip(), 4);
            assert_eq!(at(&img, 10, 35), 191, "left edge");
            assert_eq!(at(&img, 20, 35), 191, "right edge");
            assert_eq!(at(&img, 15, 30), 191, "top edge");
            assert_eq!(at(&img, 15, 40), 191, "bottom edge");
            assert_eq!(at(&img, 10, 30), 128, "a corner, a quarter in each way");
            assert_eq!(at(&img, 15, 35), 255);
            assert_eq!(at(&img, 9, 35), 0);
            // Without anti-aliasing a pixel is lit when its middle is inside.
            let hard = fill(&outline, machine_no_flip(), 1);
            assert!(hard.pixels.iter().all(|&p| p == 0 || p == 255));
            assert_eq!(at(&hard, 10, 35), 255);
            assert_eq!(at(&hard, 15, 30), 255);
            assert_eq!(at(&hard, 15, 41), 0);
            assert_eq!(hard.pixels.iter().filter(|&&p| p == 255).count(), 11 * 11);
        }
    }

    #[test]
    fn the_grey_curve_changes_nothing_until_asked() {
        let mut s = PrintSettings::default();
        assert!(gray_curve(&s, false, true).is_none());
        s.aa_gray_floor = 128;
        let c = gray_curve(&s, false, true).unwrap();
        assert_eq!((c[0], c[255]), (0, 255));
        assert!(c[1] >= 128 && c[64] > 128 && c[128] < c[200]);
        s.aa_gray_floor = 0;
        s.aa_heal_cutoff = 100;
        let c = gray_curve(&s, false, true).unwrap();
        assert_eq!((c[64], c[100], c[101], c[200]), (0, 0, 101, 200));
        s.aa_heal_cutoff = 0;
        s.aa_gamma = 0.5;
        let c = gray_curve(&s, false, true).unwrap();
        assert!(c[64] > 64, "a curve under 1 lifts faint edges");
        s.aa_gamma = 1.0;
        s.image_gray_pct = 80;
        assert_eq!(gray_curve(&s, false, true).unwrap()[255], 204);
        // The bottom layers and supports keep full strength.
        assert!(gray_curve(&s, true, true).is_none());
        assert!(gray_curve(&s, false, false).is_none());
    }

    /// An image at (100, 100) with these blocks lit, (x0, y0, x1, y1) each.
    fn blocks(w: i32, h: i32, lit: &[(i32, i32, i32, i32)]) -> Image {
        let mut img = Image {
            x0: 100,
            y0: 100,
            width: w,
            height: h,
            pixels: vec![0; (w * h) as usize],
        };
        for &(x0, y0, x1, y1) in lit {
            for y in y0..y1 {
                for x in x0..x1 {
                    img.pixels[(y * w + x) as usize] = 255;
                }
            }
        }
        img
    }

    /// The lit pixels of row `y`, as columns of the image.
    fn lit_in_row(img: &Image, y: i32) -> Vec<i32> {
        (0..img.width)
            .filter(|&x| img.pixels[(y * img.width + x) as usize] > 0)
            .collect()
    }

    /// Both passes of elephant's foot compensation on a bottom layer.
    fn foot_both(img: &mut Image, s: &PrintSettings, m: Machine) {
        elephant_foot(img, s, 0, 1.0, m, FootStage::Inset, 1);
        elephant_foot(img, s, 0, 1.0, m, FootStage::Dim, 1);
    }

    #[test]
    fn a_foot_both_insets_half_and_dims_the_other_half() {
        let m = machine_no_flip();
        let mut s = foot_settings(0.20);
        s.elephant_foot_mode = FootMode::Hybrid;
        s.elephant_foot_dim_pct = 25.0;
        s.aa_heal_cutoff = 100;
        let mut img = blocks(240, 240, &[(20, 20, 220, 220)]);
        foot_both(&mut img, &s, m);
        let half = (0.10 * 1000.0 / m.pixel_um).floor() as i32;
        let row = lit_in_row(&img, 120);
        assert_eq!(row.first(), Some(&(20 + half)), "half the inset");
        assert_eq!(
            img.pixels[(120 * 240 + 20 + half) as usize],
            64,
            "then dimmed"
        );
        assert_eq!(img.pixels[(120 * 240 + 120) as usize], 255);
    }

    fn foot_settings(mm: f32) -> PrintSettings {
        PrintSettings {
            elephant_foot_mm: mm,
            ..PrintSettings::default()
        }
    }

    #[test]
    fn elephant_foot_pulls_the_edge_in_but_keeps_a_thin_wall() {
        let m = machine_no_flip();
        let px = m.pixel_mm();
        let rib = (0.30 / px).round() as i32;
        let make = || blocks(400, 300, &[(20, 20, 220, 280), (260, 20, 260 + rib, 280)]);
        let inset = (0.25 * 1000.0 / m.pixel_um).floor() as i32;
        let mut s = foot_settings(0.25);
        s.elephant_foot_min_wall_mm = 0.0;
        let mut bare = make();
        foot_both(&mut bare, &s, m);
        let row = lit_in_row(&bare, 150);
        assert_eq!(
            row.first(),
            Some(&(20 + inset)),
            "the block's edge comes in"
        );
        assert!(
            row.iter().all(|&x| x < 260),
            "a rib this thin goes whole without the guard"
        );
        s.elephant_foot_min_wall_mm = 0.15;
        let mut kept = make();
        foot_both(&mut kept, &s, m);
        let row = lit_in_row(&kept, 150);
        assert_eq!(
            row.first(),
            Some(&(20 + inset)),
            "the block still comes in as far"
        );
        let rib_left: Vec<i32> = row.iter().copied().filter(|&x| x >= 260).collect();
        assert!(
            !rib_left.is_empty() && rib_left.len() < rib as usize,
            "{rib_left:?} of {rib}"
        );
        assert!(
            (0.15 / px) as usize <= rib_left.len() + 1,
            "at least the wall it keeps"
        );
    }

    #[test]
    fn holes_take_their_own_elephant_foot_compensation() {
        let m = machine_no_flip();
        let make = || {
            let mut img = blocks(340, 340, &[(20, 20, 320, 320)]);
            for y in 120..220 {
                for x in 120..220 {
                    img.pixels[(y * 340 + x) as usize] = 0;
                }
            }
            img
        };
        let steps = |mm: f32| (mm * 1000.0 / m.pixel_um).round() as i32;
        let mut s = foot_settings(0.30);
        s.elephant_foot_inner_mm = 0.10;
        let mut img = make();
        foot_both(&mut img, &s, m);
        let row = lit_in_row(&img, 170);
        assert_eq!(
            row.first(),
            Some(&(20 + steps(0.30))),
            "outside comes in 0.3 mm"
        );
        assert_eq!(row.last(), Some(&(319 - steps(0.30))));
        let gap: Vec<i32> = (1..row.len())
            .filter(|&k| row[k] - row[k - 1] > 1)
            .map(|k| k as i32)
            .collect();
        assert_eq!(gap.len(), 1);
        let k = gap[0] as usize;
        assert_eq!(row[k - 1], 119 - steps(0.10), "the hole opens 0.1 mm");
        assert_eq!(row[k], 220 + steps(0.10));
    }

    #[test]
    fn a_dimmed_foot_keeps_its_outline_and_lights_its_edge_dimly() {
        let m = machine_no_flip();
        let mut s = foot_settings(0.20);
        s.elephant_foot_mode = FootMode::Dim;
        s.elephant_foot_dim_pct = 25.0;
        let mut img = blocks(240, 240, &[(20, 20, 220, 220)]);
        foot_both(&mut img, &s, m);
        let row = lit_in_row(&img, 120);
        assert_eq!(
            (row.first(), row.last()),
            (Some(&20), Some(&219)),
            "outline unchanged"
        );
        assert_eq!(
            img.pixels[(120 * 240 + 20) as usize],
            64,
            "edge at a quarter"
        );
        assert_eq!(
            img.pixels[(120 * 240 + 120) as usize],
            255,
            "middle at full"
        );
    }

    #[test]
    fn supports_and_rafts_keep_their_size_under_elephant_foot() {
        let m = machine_no_flip();
        let model = solid_of(box_mesh([30.0, 30.0, 0.0], [40.0, 40.0, 2.0]));
        let mut support = solid_of(box_mesh([80.0, 30.0, 0.0], [85.0, 35.0, 2.0]));
        support.support = true;
        let solids = vec![model, support];
        let layer0 = |foot: f32| {
            let s = PrintSettings {
                layer_mm: 0.05,
                aa_exclude_supports: false,
                elephant_foot_mm: foot,
                ..PrintSettings::default()
            };
            let sliced = slice(Request {
                solids: &solids,
                drains: &[],
                machine: m,
                settings: &s,
                cancel: None,
                progress: None,
            })
            .unwrap();
            let img = decode_rle(&sliced.layers[0].rle, m.res_x, m.res_y).unwrap();
            // Lit pixels per run of lit columns: the two blocks, by size.
            let w = m.res_x as usize;
            let cols: Vec<u64> = (0..w)
                .map(|x| img.iter().skip(x).step_by(w).filter(|&&p| p > 0).count() as u64)
                .collect();
            let mut runs = Vec::new();
            let mut sum = 0u64;
            for &c in &cols {
                if c > 0 {
                    sum += c;
                } else if sum > 0 {
                    runs.push(sum);
                    sum = 0;
                }
            }
            runs.sort();
            runs
        };
        let (plain, footed) = (layer0(0.0), layer0(0.4));
        assert_eq!(plain.len(), 2);
        assert_eq!(footed[0], plain[0], "the support keeps its size");
        assert!(footed[1] < plain[1], "the model comes in");
    }

    #[test]
    fn a_blur_fades_out_past_the_old_edge() {
        let m = machine_no_flip();
        let s = PrintSettings {
            image_blur: 4,
            ..PrintSettings::default()
        };
        let mut img = blocks(24, 24, &[(2, 2, 22, 22)]);
        blur_image(&mut img, &s, m);
        assert_eq!((img.width, img.x0), (32, 96), "widened by the blur's reach");
        let row = 16;
        let v = |x: i32| img.pixels[(row * img.width + x) as usize];
        assert!(v(2) > 0 && v(1) == 0, "the glow reaches four pixels out");
        for k in 0..8 {
            assert_eq!(v(2 + k), v(29 - k), "even on both sides");
        }
        let mut smooth = blocks(24, 24, &[(2, 2, 22, 22)]);
        let s = PrintSettings {
            blur_smooth: true,
            ..s
        };
        blur_image(&mut smooth, &s, m);
        assert!(smooth.width > 24);
    }

    #[test]
    fn an_offset_moves_an_anti_aliased_edge_by_part_of_a_pixel() {
        let m = machine_no_flip();
        let base = fill_nonzero(&square(10.25, 30.25, 40.75, 60.75), m, 4);
        // The grey of each pixel along the square's middle row, whatever
        // frame the image has been widened to.
        let profile = |img: &Image| -> Vec<u8> {
            (0..img.width)
                .map(|x| img.pixels[((45 - img.y0) * img.width + x) as usize])
                .collect()
        };
        let width = |p: &[u8]| p.iter().map(|&v| v as f32 / 255.0).sum::<f32>();
        let before = width(&profile(&base));
        // Each lands the edge part way into a pixel, so it stays grey.
        for shift in [-0.6f32, -0.4, 0.4, 0.6] {
            let mut img = base.clone();
            offset_image(&mut img, shift * m.pixel_mm(), m, 4);
            let p = profile(&img);
            // Up to full and down again: no dim ring left inside the edge.
            let top = p.iter().position(|&v| v == 255).unwrap();
            assert!(p[..top].windows(2).all(|w| w[0] <= w[1]), "{shift}: {p:?}");
            assert!(p[top..].windows(2).all(|w| w[0] >= w[1]), "{shift}: {p:?}");
            assert!(p.iter().any(|&v| v > 0 && v < 255), "{shift}: shaded {p:?}");
            let moved = (width(&p) - before) / 2.0;
            assert!((moved - shift).abs() <= 0.15, "{shift}: moved {moved}");
        }
    }

    #[test]
    fn a_hard_edge_moves_by_the_nearest_whole_pixel() {
        let m = machine_no_flip();
        let base = blocks(80, 40, &[(20, 0, 60, 40)]);
        // Lit pixels along the middle row of the plate.
        let lit = |img: &Image| {
            (0..img.width)
                .filter(|&x| img.pixels[((120 - img.y0) * img.width + x) as usize] > 0)
                .count()
        };
        for (shift, want) in [(-0.6f32, 38), (-0.4, 40), (0.4, 40), (0.6, 42)] {
            let mut img = base.clone();
            offset_image(&mut img, shift * m.pixel_mm(), m, 1);
            assert_eq!(lit(&img), want, "{shift}");
            assert!(img.pixels.iter().all(|&p| p == 0 || p == 255));
        }
    }

    #[test]
    fn a_thin_wall_kept_from_the_foot_stays_joined_to_the_body() {
        let m = machine_no_flip();
        let rib = (0.30 / m.pixel_mm()).round() as i32;
        // A block with a thin rib standing out from its side.
        let top = 150 - rib / 2;
        let mut img = blocks(400, 300, &[(20, 20, 220, 280), (220, top, 330, top + rib)]);
        let mut s = foot_settings(0.25);
        s.elephant_foot_min_wall_mm = 0.15;
        foot_both(&mut img, &s, m);
        // Along the rib's middle the light runs unbroken from the body out
        // along the rib.
        let row = lit_in_row(&img, 150);
        assert!(row.windows(2).all(|p| p[1] == p[0] + 1), "{row:?}");
        assert!(*row.last().unwrap() > 300, "the rib is kept: {row:?}");
    }

    #[test]
    fn a_dimmed_band_starts_where_a_blurred_edge_is_half_lit() {
        let m = machine_no_flip();
        let mut s = foot_settings(0.10);
        s.elephant_foot_mode = FootMode::Dim;
        s.elephant_foot_dim_pct = 25.0;
        s.image_blur = 2;
        let mut img = blocks(240, 240, &[(20, 20, 220, 220)]);
        blur_image(&mut img, &s, m);
        elephant_foot(&mut img, &s, 0, 1.0, m, FootStage::Dim, 4);
        // The block's left edge was between plate columns 119 and 120; the
        // blur leaves it half lit there, and the band runs on in from it.
        let at = |x: i32| img.pixels[((220 - img.y0) * img.width + (x - img.x0)) as usize];
        assert_eq!(
            (at(120), at(121)),
            (64, 64),
            "the band, from the half-lit edge"
        );
        assert_eq!(at(122), 255, "past the band");
        assert!(
            at(118) > 0 && at(118) <= 64,
            "the glow outside it is no brighter"
        );
    }

    #[test]
    fn a_smooth_blur_spreads_as_far_as_the_box_blur() {
        let m = machine_no_flip();
        for r in [1u8, 2, 3, 4] {
            // The light that spreads out past a straight edge.
            let glow = |smooth: bool| {
                let s = PrintSettings {
                    image_blur: r,
                    blur_smooth: smooth,
                    ..PrintSettings::default()
                };
                let mut img = blocks(80, 40, &[(40, 0, 80, 40)]);
                blur_image(&mut img, &s, m);
                let y = 120 - img.y0;
                (0..img.width)
                    .filter(|&x| x + img.x0 < 140)
                    .map(|x| img.pixels[(y * img.width + x) as usize] as f32 / 255.0)
                    .sum::<f32>()
            };
            let (boxed, smooth) = (glow(false), glow(true));
            assert!(
                (smooth - boxed).abs() <= 0.15 * boxed + 0.05,
                "{r}: box {boxed}, smooth {smooth}"
            );
        }
    }

    /// Parts by flood fill over pixels, 8-connected, with the largest one's
    /// summed gray.
    fn parts_by_flood(img: &[u8], w: usize, h: usize) -> (u32, u64, u64) {
        let mut seen = vec![false; w * h];
        let (mut count, mut largest, mut smallest) = (0, 0, u64::MAX);
        for start in 0..w * h {
            if img[start] == 0 || seen[start] {
                continue;
            }
            count += 1;
            let mut size = 0;
            let mut stack = vec![start];
            seen[start] = true;
            while let Some(p) = stack.pop() {
                size += img[p] as u64;
                let (x, y) = ((p % w) as i32, (p / w) as i32);
                for (dx, dy) in [
                    (-1, -1),
                    (0, -1),
                    (1, -1),
                    (-1, 0),
                    (1, 0),
                    (-1, 1),
                    (0, 1),
                    (1, 1),
                ] {
                    let (nx, ny) = (x + dx, y + dy);
                    if nx < 0 || ny < 0 || nx >= w as i32 || ny >= h as i32 {
                        continue;
                    }
                    let q = ny as usize * w + nx as usize;
                    if img[q] != 0 && !seen[q] {
                        seen[q] = true;
                        stack.push(q);
                    }
                }
            }
            largest = largest.max(size);
            smallest = smallest.min(size);
        }
        (count, largest, if count == 0 { 0 } else { smallest })
    }

    #[test]
    fn parts_from_runs_match_a_flood_fill() {
        let (w, h) = (37usize, 23usize);
        let mut seed = 12345u32;
        let mut next = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            seed >> 8
        };
        for round in 0..300 {
            let density = (round % 9) * 10 + 5;
            let img: Vec<u8> = (0..w * h)
                .map(|_| {
                    if next() % 100 < density {
                        [255u8, 0x88, 0x11][next() as usize % 3]
                    } else {
                        0
                    }
                })
                .collect();
            let rle = crate::ctb::tests::pw0(&img);
            let (count, largest, smallest) = parts_by_flood(&img, w, h);
            let lit = img.iter().map(|&g| g as u64).sum::<u64>() as f64 / 255.0;
            let parts = rle_parts(&rle, w as u32);
            assert_eq!(
                (
                    parts.count,
                    parts.largest_px,
                    parts.smallest_px,
                    parts.lit_px
                ),
                (count, largest as f64 / 255.0, smallest as f64 / 255.0, lit),
                "round {round}"
            );
        }
        // Whole rows lit in one run, a gap, and an empty layer.
        let mut img = vec![0u8; w * h];
        img[2 * w..5 * w].fill(255);
        img[9 * w + 3] = 255;
        let rle = crate::ctb::tests::pw0(&img);
        let parts = rle_parts(&rle, w as u32);
        assert_eq!(
            (parts.count, parts.largest_px, parts.smallest_px),
            (2, 3.0 * w as f64, 1.0)
        );
        assert_eq!(parts.lit_px, 3.0 * w as f64 + 1.0);
        let empty = rle_parts(&crate::ctb::tests::pw0(&vec![0; w * h]), w as u32);
        assert_eq!((empty.count, empty.largest_px, empty.lit_px), (0, 0.0, 0.0));
    }

    fn tiny_machine() -> Machine {
        let mut m = Machine::photon_m3_max();
        m.res_x = 8;
        m.res_y = 6;
        m.rotate_180 = false;
        m.mirror_x = false;
        m.mirror_y = false;
        m
    }

    #[test]
    fn plate_preview_keeps_a_corner_put_whether_or_not_the_file_is_spun() {
        let mut flags = Vec::new();
        for rotate in [false, true] {
            for mirror_x in [false, true] {
                for mirror_y in [false, true] {
                    flags.push((rotate, mirror_x, mirror_y));
                }
            }
        }
        for (rotate, mirror_x, mirror_y) in flags {
            let mut machine = tiny_machine();
            machine.rotate_180 = rotate;
            machine.mirror_x = mirror_x;
            machine.mirror_y = mirror_y;
            let w = machine.res_x;
            let h = machine.res_y;
            let mut src = vec![0u8; (w * h) as usize];
            // One pixel in from the high-X, high-Y corner of the bed.
            let mx = (w as f32 - 1.5) * machine.pixel_mm();
            let my = (h as f32 - 1.5) * machine.pixel_mm_y();
            let [fx, fy] = to_px([mx, my], machine);
            let ix = fx.floor() as usize;
            let iy = fy.floor() as usize;
            src[iy * w as usize + ix] = 200;
            let plate = orient_gray_to_plate(&src, w, h, machine);
            let sx = (w - 2) as usize;
            let sy = 1usize;
            assert_eq!(
                plate[sy * w as usize + sx],
                200,
                "rotate {rotate} mirror {mirror_x},{mirror_y} put the corner at file {ix},{iy}"
            );
            assert_eq!(
                plate.iter().filter(|p| **p == 200).count(),
                1,
                "the corner was copied more than once"
            );
        }
    }

    #[test]
    fn separate_shapes_do_not_grow_a_line_between_them() {
        let machine = machine_no_flip();
        let wall =
            |x0: f32, x1: f32, y0: f32, y1: f32| vec![([x0, y0], [x0, y1]), ([x1, y0], [x1, y1])];
        let mut segs = wall(10.0, 30.0, 10.0, 40.0);
        segs.extend(wall(80.0, 100.0, 10.0, 40.0));
        // One leftover edge, as a tangent or a cracked contour leaves behind.
        segs.push(([55.0, 10.0], [55.0, 40.0]));
        let img = fill_segments(&segs, machine, 1);
        assert!(img.get(20, 25) > 0, "first shape missing");
        assert!(img.get(90, 25) > 0, "second shape missing");
        assert_eq!(img.get(42, 25), 0, "filled the gap up to the stray edge");
        assert_eq!(img.get(68, 25), 0, "filled the gap past the stray edge");
    }

    fn solid_of(mesh: crate::mesh::Mesh) -> Solid {
        Solid {
            vertices: mesh.vertices,
            indices: mesh.indices,
            hollow: None,
            negative: false,
            watertight: true,
            support: false,
        }
    }

    /// The suction cups of meshes on the Photon M3 Max, at 0.25 mm layers.
    fn cups_of(meshes: Vec<crate::mesh::Mesh>, drains: &[Drain]) -> Vec<Cup> {
        cups_on(machine_no_flip(), meshes, drains)
    }

    fn cups_on(machine: Machine, meshes: Vec<crate::mesh::Mesh>, drains: &[Drain]) -> Vec<Cup> {
        let settings = PrintSettings {
            layer_mm: 0.25,
            ..Default::default()
        };
        let solids: Vec<Solid> = meshes.into_iter().map(solid_of).collect();
        let sliced = slice(Request {
            solids: &solids,
            drains,
            machine,
            settings: &settings,
            cancel: None,
            progress: None,
        })
        .unwrap();
        if !sliced.cups.is_empty() {
            assert!(
                sliced.warnings.iter().any(|w| w.contains("uction cup")),
                "{:?}",
                sliced.warnings
            );
        }
        sliced.cups
    }

    /// The drain cup: 24 mm across, 18 mm tall, a 1.6 mm floor and a
    /// 19 mm opening at the top.
    fn cup_at(x: f32, y: f32, z: f32) -> crate::mesh::Mesh {
        let mut cup = crate::shapes::drain_cup();
        cup.translate([x, y, z]);
        cup
    }

    #[test]
    fn a_cup_standing_on_its_floor_is_a_suction_cup() {
        let cups = cups_of(vec![cup_at(60.0, 40.0, 0.0)], &[]);
        assert_eq!(cups.len(), 1, "{cups:?}");
        let cup = &cups[0];
        assert!((cup.z_mm - 1.6).abs() < 0.3, "floor {cup:?}");
        assert!((cup.top_mm - 18.0).abs() < 0.3, "top {cup:?}");
        // The opening: a 32-sided 9.5 mm circle, about 282 mm².
        assert!((cup.area_mm2 - 282.0).abs() < 12.0, "area {cup:?}");
        assert!((cup.x_mm - 60.0).abs() < 0.5 && (cup.y_mm - 40.0).abs() < 0.5);
    }

    #[test]
    fn the_bed_closes_a_tube_and_raising_it_opens_it() {
        let tube = |z: f32| {
            let mut tube = crate::shapes::tube(10.0, 7.0, 20.0, 32);
            tube.translate([60.0, 40.0, z]);
            tube
        };
        let on_bed = cups_of(vec![tube(0.0)], &[]);
        assert_eq!(on_bed.len(), 1, "{on_bed:?}");
        assert!(on_bed[0].z_mm < 0.3, "{on_bed:?}");
        assert!(cups_of(vec![tube(3.0)], &[]).is_empty());
    }

    #[test]
    fn a_cup_turned_over_above_the_bed_is_open() {
        // Upside down with its rim 2 mm up: its inside opens to the resin
        // below.
        let flipped = cup_at(0.0, 0.0, 0.0).transformed(|[x, y, z]| [x + 60.0, 40.0 - y, 20.0 - z]);
        assert!(cups_of(vec![flipped], &[]).is_empty());
    }

    #[test]
    fn a_vent_through_the_floor_lets_resin_in() {
        let raised = || vec![cup_at(60.0, 40.0, 3.0)];
        assert_eq!(cups_of(raised(), &[]).len(), 1, "raised, still closed");
        let vent = Drain {
            origin: [60.0, 40.0, 3.0],
            axis: [0.0, 0.0, 1.0],
            radius_mm: 1.5,
            inner_radius_mm: 0.0,
            extend_mm: 1.0,
            depth_mm: 3.0,
        };
        let vented = cups_of(raised(), &[vent]);
        assert!(vented.is_empty(), "{vented:?}");
    }

    #[test]
    fn two_cups_side_by_side_are_two() {
        let cups = cups_of(vec![cup_at(40.0, 40.0, 0.0), cup_at(90.0, 40.0, 0.0)], &[]);
        assert_eq!(cups.len(), 2, "{cups:?}");
    }

    #[test]
    fn a_cup_reads_back_where_it_stands_on_a_turned_screen() {
        // The M3 Max turns its image 180°: the floor still reads in plate
        // millimetres, where the vent goes.
        let cups = cups_on(Machine::photon_m3_max(), vec![cup_at(60.0, 40.0, 0.0)], &[]);
        assert_eq!(cups.len(), 1, "{cups:?}");
        let cup = &cups[0];
        assert!(
            (cup.x_mm - 60.0).abs() < 0.5 && (cup.y_mm - 40.0).abs() < 0.5,
            "{cup:?}"
        );
    }

    #[test]
    fn a_tapered_hole_is_wide_at_the_mouth_and_narrow_inside() {
        let drain = Drain {
            origin: [0.0, 0.0, 0.0],
            axis: [0.0, 0.0, 1.0],
            radius_mm: 2.0,
            inner_radius_mm: 0.5,
            extend_mm: 1.0,
            depth_mm: 4.0,
        };
        assert!(Bore::of(&drain).holds([1.5, 0.0, -1.0]));
        assert!(!Bore::of(&drain).holds([2.5, 0.0, -1.0]));
        assert!(Bore::of(&drain).holds([0.3, 0.0, 4.0]));
        assert!(
            !Bore::of(&drain).holds([1.5, 0.0, 4.0]),
            "the inner end is the narrow diameter"
        );
    }

    /// A wide block under a thin post.
    fn block_and_post() -> Solid {
        let mut mesh = box_mesh([10.0, 10.0, 0.0], [40.0, 40.0, 1.0]);
        mesh.append(&box_mesh([24.0, 24.0, 1.0], [26.0, 26.0, 2.0]));
        Solid {
            vertices: mesh.vertices,
            indices: mesh.indices,
            hollow: None,
            negative: false,
            watertight: true,
            support: false,
        }
    }

    fn slice_with(settings: &PrintSettings) -> Slice {
        slice(Request {
            solids: &[block_and_post()],
            drains: &[],
            machine: machine_no_flip(),
            settings,
            cancel: None,
            progress: None,
        })
        .unwrap()
    }

    #[test]
    fn dynamic_lift_shortens_the_trip_over_a_small_layer() {
        let plain = PrintSettings {
            layer_mm: 0.1,
            bottom_layers: 2,
            lift_mm: 8.0,
            lift_speed: 1.0,
            retract_speed: 3.0,
            ..PrintSettings::default()
        };
        let still = slice_with(&plain);
        assert!(
            still
                .layers
                .iter()
                .all(|l| l.motion == plain.layer_move(l.index))
        );
        let dynamic = PrintSettings {
            dynamic_lift: true,
            small_lift_mm: 2.0,
            small_lift_speed: 4.0,
            ..plain.clone()
        };
        let moved = slice_with(&dynamic);
        let block = &moved.layers[5];
        let post = &moved.layers[15];
        assert_eq!(
            block.motion,
            dynamic.layer_move(5),
            "the largest layer lifts in full"
        );
        assert_eq!(
            moved.layers[0].motion,
            dynamic.layer_move(0),
            "bottom layers too"
        );
        // The post is under 1 % of the block: nearly the small lift.
        assert!(
            post.motion.lift_mm < 2.1 && post.motion.lift_speed > 3.9,
            "{:?}",
            post.motion
        );
        // The time estimate counts the shorter trips.
        assert!(
            moved.seconds + 20 < still.seconds,
            "{} vs {}",
            moved.seconds,
            still.seconds
        );
    }

    #[test]
    fn two_stage_time_counts_both_stages() {
        let one = PrintSettings {
            layer_mm: 0.1,
            bottom_layers: 2,
            ..PrintSettings::default()
        };
        let mut two = one.clone();
        two.set_two_stage(true);
        let a = slice_with(&one);
        let b = slice_with(&two);
        // The M3 Max file keeps two stages; the fast middle saves time.
        assert!(
            Machine::photon_m3_max()
                .lift_support(PrintFormat::Photon)
                .two_stage
        );
        assert!(b.seconds < a.seconds, "{} vs {}", b.seconds, a.seconds);
        let trip = |s: &PrintSettings, i: u32| s.layer_move(i).seconds();
        let want: f32 = b
            .layers
            .iter()
            .map(|l| l.exposure_s + two.wait_s() + trip(&two, l.index))
            .sum();
        assert_eq!(b.seconds, want.round() as u32);
    }

    #[test]
    fn overlapping_supports_stay_solid_where_they_cross() {
        let machine = machine_no_flip();
        let mut mesh = box_mesh([0.0, 0.0, 0.0], [10.0, 10.0, 5.0]);
        mesh.append(&box_mesh([7.0, 0.0, 0.0], [15.0, 10.0, 5.0]));
        let solid = Solid {
            vertices: mesh.vertices,
            indices: mesh.indices,
            hollow: None,
            negative: false,
            watertight: false,
            support: false,
        };
        let sweep = Sweep::build(&solid);
        let mut sweep = sweep;
        let active = sweep.activate(2.0).to_vec();
        let img = raster_solid(&solid, 2.0, machine, 1, &active);
        let px = |x_mm: f32, y_mm: f32| {
            let [x, y] = to_px([x_mm, y_mm], machine);
            img.get(x.round() as i32, y.round() as i32)
        };
        assert!(px(3.0, 5.0) > 0, "left pillar missing");
        assert!(px(13.0, 5.0) > 0, "right pillar missing");
        assert!(
            px(8.5, 5.0) > 0,
            "the overlap was left empty, which is the one-layer line between supports"
        );
    }

    #[test]
    fn a_hole_in_a_plate_stays_open_and_an_island_inside_it_stays() {
        let machine = machine_no_flip();
        let mut mesh = box_mesh([0.0, 0.0, 0.0], [30.0, 30.0, 4.0]);
        mesh.append(&box_mesh([8.0, 8.0, 0.0], [22.0, 22.0, 4.0]));
        mesh.append(&box_mesh([12.0, 12.0, 0.0], [18.0, 18.0, 4.0]));
        let solid = Solid {
            vertices: mesh.vertices,
            indices: mesh.indices,
            hollow: None,
            negative: false,
            watertight: false,
            support: false,
        };
        let sweep = Sweep::build(&solid);
        let mut sweep = sweep;
        let active = sweep.activate(2.0).to_vec();
        let img = raster_solid(&solid, 2.0, machine, 1, &active);
        let px = |x_mm: f32, y_mm: f32| {
            let [x, y] = to_px([x_mm, y_mm], machine);
            img.get(x.round() as i32, y.round() as i32)
        };
        assert!(px(4.0, 15.0) > 0, "the plate border is missing");
        assert_eq!(px(10.0, 15.0), 0, "the hole was filled solid");
        assert!(
            px(15.0, 15.0) > 0,
            "the island inside the hole was cut away"
        );
    }

    #[test]
    fn cube_cross_section_matches_its_footprint() {
        let mesh = box_mesh([10.0, 20.0, 0.0], [20.0, 30.0, 10.0]);
        let solid = Solid {
            vertices: mesh.vertices,
            indices: mesh.indices,
            hollow: None,
            negative: false,
            watertight: false,
            support: false,
        };
        let settings = PrintSettings {
            layer_mm: 0.5,
            anti_alias: 1,
            ..Default::default()
        };
        let slice = slice(Request {
            solids: &[solid],
            drains: &[],
            machine: machine_no_flip(),
            settings: &settings,
            cancel: None,
            progress: None,
        })
        .unwrap();
        let mid = &slice.layers[4];
        let expected = (10.0_f32 / 0.046) * (10.0 / 0.046);
        let got = mid.nonzero as f32;
        assert!(
            (got - expected).abs() / expected < 0.04,
            "nonzero {got} expected ~{expected}"
        );
        let pixels = decode_rle(&mid.rle, slice.width, slice.height).unwrap();
        assert_eq!(
            pixels.iter().filter(|p| **p > 0).count(),
            mid.nonzero as usize
        );
    }

    #[test]
    fn flipped_triangles_still_fill_the_cube() {
        let mut mesh = box_mesh([10.0, 20.0, 0.0], [20.0, 30.0, 10.0]);
        for tri in mesh.indices.chunks_exact_mut(6) {
            tri.swap(1, 2);
        }
        let solid = Solid {
            vertices: mesh.vertices,
            indices: mesh.indices,
            hollow: None,
            negative: false,
            watertight: false,
            support: false,
        };
        let settings = PrintSettings {
            layer_mm: 0.5,
            anti_alias: 1,
            ..Default::default()
        };
        let slice = slice(Request {
            solids: &[solid],
            drains: &[],
            machine: machine_no_flip(),
            settings: &settings,
            cancel: None,
            progress: None,
        })
        .unwrap();
        let expected = (10.0_f32 / 0.046) * (10.0 / 0.046);
        let got = slice.layers[4].nonzero as f32;
        assert!(
            (got - expected).abs() / expected < 0.06,
            "flipped nonzero {got} expected ~{expected}"
        );
    }

    #[test]
    fn hairlines_sealed_eight_at_a_time_match_one_at_a_time() {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for case in 0..300 {
            let width = 3 + (next() % 40) as i32;
            let height = 3 + (next() % 30) as i32;
            // Mostly solid or mostly empty, with cracks and specks, as
            // layers are.
            let lit = next() % 100;
            let pixels: Vec<u8> = (0..width * height)
                .map(|_| {
                    if next() % 100 < lit {
                        1 + (next() % 255) as u8
                    } else {
                        0
                    }
                })
                .collect();
            let mut fast = pixels.clone();
            let mut plain = pixels;
            seal_hairlines(&mut fast, width, height);
            seal_hairlines_plain(&mut plain, width, height);
            assert_eq!(fast, plain, "case {case}: {width} × {height}");
        }
    }

    #[test]
    fn hairline_between_solid_rows_is_filled() {
        let width = 6i32;
        let height = 4i32;
        let mut pixels = vec![0u8; (width * height) as usize];
        for x in 0..width as usize {
            pixels[x] = 255;
            pixels[3 * width as usize + x] = 255;
        }
        seal_hairlines(&mut pixels, width, height);
        for x in 0..width as usize {
            assert_eq!(pixels[width as usize + x], 255, "row 1 col {x}");
            assert_eq!(pixels[2 * width as usize + x], 255, "row 2 col {x}");
        }
    }

    #[test]
    fn edge_on_the_slice_plane_still_draws() {
        let seg = clip_triangle([0.0, 0.0, 5.0], [8.0, 0.0, 5.0], [0.0, 4.0, 0.0], 5.0);
        let (a, b) = seg.expect("a wall under a flat edge must cross the plane");
        let span = (a[0] - b[0]).abs() + (a[1] - b[1]).abs();
        assert!(span > 1.0, "segment collapsed to {a:?} {b:?}");
    }

    #[test]
    fn top_of_a_box_is_not_a_blank_layer() {
        let h = 0.5f32;
        let index = 8u32;
        let plane = (index as f32 + 0.5) * h;
        let mesh = box_mesh([10.0, 20.0, 0.0], [20.0, 30.0, plane]);
        let solid = Solid {
            vertices: mesh.vertices,
            indices: mesh.indices,
            hollow: None,
            negative: false,
            watertight: false,
            support: false,
        };
        let settings = PrintSettings {
            layer_mm: h,
            anti_alias: 1,
            ..Default::default()
        };
        let slice = slice(Request {
            solids: &[solid],
            drains: &[],
            machine: machine_no_flip(),
            settings: &settings,
            cancel: None,
            progress: None,
        })
        .unwrap();
        let top = slice
            .layers
            .iter()
            .find(|layer| layer.index == index)
            .expect("the layer whose plane is the top face");
        let expected = (10.0_f32 / 0.046) * (10.0 / 0.046);
        let got = top.nonzero as f32;
        assert!(
            (got - expected).abs() / expected < 0.08,
            "top layer nonzero {got} expected ~{expected}"
        );
    }

    #[test]
    fn sphere_mid_layer_is_a_disk() {
        let mut vertices = Vec::new();
        let mut indices = Vec::new();
        let stacks = 12i32;
        let slices = 18i32;
        let radius = 8.0f32;
        let cx = 30.0f32;
        let cy = 30.0f32;
        let cz = 8.0f32;
        for stack in 0..=stacks {
            let v = stack as f32 / stacks as f32;
            let phi = std::f32::consts::PI * v;
            for slice_i in 0..=slices {
                let u = slice_i as f32 / slices as f32;
                let theta = std::f32::consts::TAU * u;
                vertices.push([
                    cx + radius * phi.sin() * theta.cos(),
                    cy + radius * phi.sin() * theta.sin(),
                    cz + radius * phi.cos(),
                ]);
            }
        }
        let row = slices + 1;
        for stack in 0..stacks {
            for slice_i in 0..slices {
                let a = stack * row + slice_i;
                let b = a + row;
                indices.extend_from_slice(&[a as u32, b as u32, (a + 1) as u32]);
                indices.extend_from_slice(&[b as u32, (b + 1) as u32, (a + 1) as u32]);
            }
        }
        let solid = Solid {
            vertices,
            indices,
            hollow: None,
            negative: false,
            watertight: false,
            support: false,
        };
        let settings = PrintSettings {
            layer_mm: 0.05,
            anti_alias: 1,
            ..Default::default()
        };
        let slice = slice(Request {
            solids: &[solid],
            drains: &[],
            machine: machine_no_flip(),
            settings: &settings,
            cancel: None,
            progress: None,
        })
        .unwrap();
        let got = slice.layers.iter().map(|l| l.nonzero).max().unwrap_or(0) as f32;
        let expected = std::f32::consts::PI * (radius / 0.046) * (radius / 0.046);
        assert!(
            (got - expected).abs() / expected < 0.08,
            "sphere {got} expected ~{expected}"
        );
        let islands: usize = slice.layers.iter().map(|l| l.islands.len()).sum();
        assert!(islands < 5, "sphere broke into {islands} islands");
    }

    #[test]
    fn hollow_cube_loses_its_core() {
        let mesh = box_mesh([0.0, 0.0, 0.0], [20.0, 20.0, 10.0]);
        let solid = Solid {
            vertices: mesh.vertices.clone(),
            indices: mesh.indices.clone(),
            hollow: None,
            negative: false,
            watertight: false,
            support: false,
        };
        let hollowed = Solid {
            vertices: mesh.vertices,
            indices: mesh.indices,
            hollow: Some(Hollow {
                wall_mm: 1.5,
                bottom_cap_mm: 0.0,
                top_cap_mm: 0.0,
                infill_spacing_mm: 0.0,
                infill_thickness_mm: 0.4,
                pattern: InfillPattern::None,
                z_min: 0.0,
                z_max: 10.0,
            }),
            negative: false,
            watertight: false,
            support: false,
        };
        let settings = PrintSettings {
            layer_mm: 1.0,
            anti_alias: 1,
            ..Default::default()
        };
        let full = slice(Request {
            solids: &[solid],
            drains: &[],
            machine: machine_no_flip(),
            settings: &settings,
            cancel: None,
            progress: None,
        })
        .unwrap();
        let shell = slice(Request {
            solids: &[hollowed],
            drains: &[],
            machine: machine_no_flip(),
            settings: &settings,
            cancel: None,
            progress: None,
        })
        .unwrap();
        let full_px = full.layers[4].nonzero;
        let shell_px = shell.layers[4].nonzero;
        assert!(shell_px < full_px / 2, "shell {shell_px} full {full_px}");
        assert!(shell_px > 1000, "shell collapsed: {shell_px}");
    }

    /// A 60 x 40 mm plate of 0.1 mm square pixels, unmirrored.
    fn tenth_mm_machine() -> Machine {
        let mut m = Machine::photon_m3_max();
        (m.res_x, m.res_y, m.size_x, m.size_y) = (600, 400, 60.0, 40.0);
        (m.pixel_um, m.pixel_um_y) = (100.0, 100.0);
        (m.mirror_x, m.mirror_y, m.rotate_180) = (false, false, false);
        m
    }

    #[test]
    fn variable_layers_slice_a_dome_on_a_block() {
        // A 20 mm block under a half ball: upright walls, then a dome.
        let mut mesh = box_mesh([20.0, 10.0, 0.0], [40.0, 30.0, 6.0]);
        let ball = crate::shapes::uv_sphere([30.0, 20.0, 6.0], 8.0, 48, 64);
        mesh.append(&ball);
        let solid = Solid {
            vertices: mesh.vertices,
            indices: mesh.indices,
            hollow: None,
            negative: false,
            watertight: true,
            support: false,
        };
        let even = PrintSettings {
            layer_mm: 0.05,
            exposure_s: 2.0,
            bottom_layers: 3,
            anti_alias: 1,
            ..Default::default()
        };
        let variable = PrintSettings {
            variable_layers: true,
            ..even.clone()
        };
        let run = |settings: &PrintSettings| {
            slice(Request {
                solids: std::slice::from_ref(&solid),
                drains: &[],
                machine: tenth_mm_machine(),
                settings,
                cancel: None,
                progress: None,
            })
            .unwrap()
        };
        let (a, b) = (run(&even), run(&variable));
        assert!(!a.heights_vary());
        assert!(b.heights_vary());
        assert!(
            b.layers.len() < a.layers.len(),
            "{} vs {}",
            b.layers.len(),
            a.layers.len()
        );
        let top = |s: &Slice| s.layers.last().unwrap().z_top_mm;
        assert!(
            (top(&a) - top(&b)).abs() < 0.03,
            "{} vs {}",
            top(&a),
            top(&b)
        );
        // The same resin, within the stair steps of either.
        let ratio = b.cured_ml / a.cured_ml;
        assert!(
            (0.97..1.03).contains(&ratio),
            "{} vs {} ml",
            b.cured_ml,
            a.cured_ml
        );
        let mut below = 0.0;
        for layer in &b.layers {
            assert!((layer.z_top_mm - below - layer.thickness_mm).abs() < 1e-4);
            below = layer.z_top_mm;
            let want = variable.exposure_at(layer.index, layer.thickness_mm);
            assert!((layer.exposure_s - want).abs() < 1e-5);
        }
        // Thick layers up the block's walls and the dome's steep sides, the
        // layer height over its shallow top.
        let at = |z: f32| {
            b.layers
                .iter()
                .find(|l| l.z_top_mm >= z)
                .unwrap()
                .thickness_mm
        };
        assert!(at(4.0) > 0.09, "{}", at(4.0));
        assert!(at(8.0) > 0.09, "{}", at(8.0));
        assert!(at(13.9) <= 0.0501, "{}", at(13.9));
        // A thick layer gets more light than a thin one.
        let thick = b.layers.iter().find(|l| l.thickness_mm > 0.09).unwrap();
        assert!(thick.exposure_s > 2.0);
    }

    fn hollow_solid(mesh: crate::mesh::Mesh, wall: f32, bottom: f32, top: f32) -> Solid {
        let (min, max) = mesh.bounds().unwrap();
        Solid {
            vertices: mesh.vertices,
            indices: mesh.indices,
            hollow: Some(Hollow {
                wall_mm: wall,
                bottom_cap_mm: bottom,
                top_cap_mm: top,
                infill_spacing_mm: 0.0,
                infill_thickness_mm: 0.0,
                pattern: InfillPattern::None,
                z_min: min[2],
                z_max: max[2],
            }),
            negative: false,
            watertight: true,
            support: false,
        }
    }

    fn slice_binary(solid: Solid, layer_mm: f32) -> Slice {
        let settings = PrintSettings {
            layer_mm,
            anti_alias: 1,
            ..Default::default()
        };
        slice(Request {
            solids: &[solid],
            drains: &[],
            machine: tenth_mm_machine(),
            settings: &settings,
            cancel: None,
            progress: None,
        })
        .unwrap()
    }

    /// Compare each layer with the distance to the surface: pixels deeper
    /// than the wall are empty, shallower ones cured. `depth` is `None`
    /// outside the solid.
    fn check_wall(
        shell: &Slice,
        layer_mm: f32,
        wall: f32,
        z_range: (f32, f32),
        depth: impl Fn(f32, f32, f32) -> Option<f32>,
    ) -> (u32, u32) {
        let tol = 0.4;
        let (mut hollowed, mut kept) = (0, 0);
        for layer in &shell.layers {
            let z = (layer.index as f32 + 0.5) * layer_mm;
            if z <= z_range.0 || z >= z_range.1 {
                continue;
            }
            let px = decode_rle(&layer.rle, shell.width, shell.height).unwrap();
            for y in 0..shell.height {
                for x in 0..shell.width {
                    let (mx, my) = ((x as f32 + 0.5) * 0.1, (y as f32 + 0.5) * 0.1);
                    let Some(d) = depth(mx, my, z) else {
                        continue;
                    };
                    let lit = px[(y * shell.width + x) as usize] > 0;
                    if d > wall + tol {
                        assert!(!lit, "({mx}, {my}, {z}) is {d} mm deep and still cured");
                        hollowed += 1;
                    } else if d < wall - tol {
                        assert!(lit, "({mx}, {my}, {z}) is {d} mm deep and was hollowed");
                        kept += 1;
                    }
                }
            }
        }
        (hollowed, kept)
    }

    #[test]
    fn a_gently_sloped_roof_keeps_the_whole_wall() {
        // A block 40 x 20 mm whose roof climbs 10 degrees along X. Peeling
        // each layer sideways left that roof about 0.35 mm thick.
        let slope = 10f32.to_radians();
        let (x0, x1, y0, y1, h0) = (10.0f32, 50.0f32, 10.0f32, 30.0f32, 5.0f32);
        let h1 = h0 + (x1 - x0) * slope.tan();
        let vertices = vec![
            [x0, y0, 0.0],
            [x1, y0, 0.0],
            [x1, y1, 0.0],
            [x0, y1, 0.0],
            [x0, y0, h0],
            [x1, y0, h1],
            [x1, y1, h1],
            [x0, y1, h0],
        ];
        #[rustfmt::skip]
        let indices = vec![
            0, 2, 1, 0, 3, 2, // bottom
            4, 5, 6, 4, 6, 7, // roof
            0, 1, 5, 0, 5, 4, // front
            3, 7, 6, 3, 6, 2, // back
            0, 4, 7, 0, 7, 3, // left
            1, 2, 6, 1, 6, 5, // right
        ];
        let mesh = crate::mesh::Mesh { vertices, indices };
        let wall = 2.0;
        let shell = slice_binary(hollow_solid(mesh, wall, 0.5, 0.5), 0.1);
        let roof = |x: f32| h0 + (x - x0) * slope.tan();
        let (hollowed, kept) = check_wall(&shell, 0.1, wall, (0.5, h1 - 0.5), |x, y, z| {
            let inside = x > x0 && x < x1 && y > y0 && y < y1 && z < roof(x);
            inside.then(|| {
                let under_roof = (roof(x) - z) * slope.cos();
                (x - x0)
                    .min(x1 - x)
                    .min(y - y0)
                    .min(y1 - y)
                    .min(z)
                    .min(under_roof)
            })
        });
        assert!(hollowed > 100_000 && kept > 100_000, "{hollowed} {kept}");
    }

    #[test]
    fn a_hollow_sphere_has_a_concentric_cavity() {
        let (c, r, wall) = ([30.0f32, 20.0, 10.5], 10.0f32, 2.0f32);
        let mesh = crate::shapes::uv_sphere(c, r, 64, 128);
        let shell = slice_binary(hollow_solid(mesh, wall, 0.5, 0.5), 0.2);
        let (hollowed, kept) = check_wall(
            &shell,
            0.2,
            wall,
            (c[2] - r + 0.6, c[2] + r - 0.6),
            |x, y, z| {
                let d = r - ((x - c[0]).powi(2) + (y - c[1]).powi(2) + (z - c[2]).powi(2)).sqrt();
                // Facets sit up to 0.02 mm inside the true sphere.
                (d > 0.05).then_some(d)
            },
        );
        assert!(hollowed > 50_000 && kept > 50_000, "{hollowed} {kept}");
    }

    #[test]
    fn a_zero_bottom_cap_leaves_the_floor_open() {
        // The pixel at the middle of the block, on the layer holding `z_mm`.
        let centre = |shell: &Slice, z_mm: f32| {
            let layer = &shell.layers[(z_mm / 0.2) as usize];
            let px = decode_rle(&layer.rle, shell.width, shell.height).unwrap();
            px[(200 * shell.width + 300) as usize]
        };
        let block = || box_mesh([20.0, 10.0, 0.0], [40.0, 30.0, 10.0]);
        let open = slice_binary(hollow_solid(block(), 2.0, 0.0, 1.0), 0.2);
        assert_eq!(open.layers.len(), 50);
        assert_eq!(centre(&open, 0.1), 0, "the floor is open");
        assert_eq!(centre(&open, 5.0), 0);
        assert_eq!(centre(&open, 7.7), 0);
        assert!(centre(&open, 8.3) > 0, "the roof stays a wall thick");
        let closed = slice_binary(hollow_solid(block(), 2.0, 0.5, 1.0), 0.2);
        assert!(centre(&closed, 0.1) > 0);
        assert!(
            centre(&closed, 1.7) > 0,
            "the floor is a wall thick, not the 0.5 mm cap"
        );
        assert_eq!(centre(&closed, 2.3), 0);
        let open_top = slice_binary(hollow_solid(block(), 2.0, 1.0, 0.0), 0.2);
        assert_eq!(centre(&open_top, 9.9), 0, "the roof is open");
        assert!(centre(&open_top, 1.7) > 0);
    }

    #[test]
    fn heal_speckles_fills_noise_and_leaves_a_large_hole() {
        let mut pixels = vec![0u8; 48 * 48];
        for y in 8..40 {
            for x in 8..40 {
                let noisy = (15..28).contains(&x) && (15..28).contains(&y);
                pixels[(y * 48 + x) as usize] = if noisy {
                    if (x + y) % 3 == 0 { 0 } else { 40 }
                } else {
                    255
                };
            }
        }
        // A wide notch open to the right. Closing a couple of pixels must not pack it.
        for y in 20..30 {
            for x in 30..40 {
                pixels[(y * 48 + x) as usize] = 0;
            }
        }
        let mut img = Image {
            x0: 0,
            y0: 0,
            width: 48,
            height: 48,
            pixels,
        };
        heal_speckles(&mut img, 2);
        assert_eq!(img.get(20, 20), 255, "speckled interior stayed gray");
        assert_eq!(img.get(15, 15), 255, "a gap in the speckle stayed open");
        assert_eq!(img.get(34, 24), 0, "a wide notch was packed solid");
        assert_eq!(img.get(2, 2), 0, "the outside of the part was filled");
    }

    #[test]
    fn a_drained_hollow_is_not_sealed() {
        let hollow_box = || {
            let mesh = box_mesh([40.0, 40.0, 2.0], [60.0, 60.0, 12.0]);
            Solid {
                vertices: mesh.vertices,
                indices: mesh.indices,
                hollow: Some(Hollow {
                    wall_mm: 1.5,
                    bottom_cap_mm: 2.0,
                    top_cap_mm: 2.0,
                    infill_spacing_mm: 0.0,
                    infill_thickness_mm: 0.4,
                    pattern: InfillPattern::None,
                    z_min: 2.0,
                    z_max: 12.0,
                }),
                negative: false,
                watertight: true,
                support: false,
            }
        };
        let settings = PrintSettings {
            layer_mm: 0.2,
            anti_alias: 1,
            ..Default::default()
        };
        let slice_with = |drains: &[Drain]| {
            slice(Request {
                solids: &[hollow_box()],
                drains,
                machine: machine_no_flip(),
                settings: &settings,
                cancel: None,
                progress: None,
            })
            .unwrap()
        };
        let sealed = |slice: &Slice| slice.warnings.iter().any(|w| w.contains("interior pocket"));
        let shut = slice_with(&[]);
        assert!(sealed(&shut), "{:?}", shut.warnings);
        // A drain up through the floor, which stands clear of the bed.
        let drain = Drain {
            origin: [50.0, 50.0, 2.0],
            axis: [0.0, 0.0, 1.0],
            radius_mm: 1.5,
            inner_radius_mm: 0.0,
            extend_mm: 1.0,
            depth_mm: 3.0,
        };
        let drained = slice_with(&[drain]);
        assert!(!sealed(&drained), "{:?}", drained.warnings);
    }

    #[test]
    fn fill_voids_keeps_a_hollow_empty() {
        let mesh = box_mesh([40.0, 40.0, 0.0], [60.0, 60.0, 10.0]);
        let hollowed = Solid {
            vertices: mesh.vertices,
            indices: mesh.indices,
            hollow: Some(Hollow {
                wall_mm: 1.5,
                bottom_cap_mm: 2.0,
                top_cap_mm: 2.0,
                infill_spacing_mm: 0.0,
                infill_thickness_mm: 0.4,
                pattern: InfillPattern::None,
                z_min: 0.0,
                z_max: 10.0,
            }),
            negative: false,
            watertight: false,
            support: false,
        };
        let open = PrintSettings {
            layer_mm: 0.2,
            anti_alias: 1,
            fill_voids: false,
            ..Default::default()
        };
        let mut shut = open.clone();
        shut.fill_voids = true;
        let slice_of = |settings: &PrintSettings| {
            slice(Request {
                solids: std::slice::from_ref(&hollowed),
                drains: &[],
                machine: machine_no_flip(),
                settings,
                cancel: None,
                progress: None,
            })
            .unwrap()
        };
        let plain = slice_of(&open);
        let filled = slice_of(&shut);
        assert!(
            plain.sealed_layers > 0,
            "the cap should seal the hollow, sealed {} cavity {:.3} ml",
            plain.sealed_layers,
            plain.cavity_ml
        );
        assert!(
            filled.sealed_layers > 0,
            "the hollow should stay an empty pocket, sealed {} cavity {:.3} ml",
            filled.sealed_layers,
            filled.cavity_ml
        );
        let mid = |slice: &Slice| {
            slice
                .layers
                .iter()
                .find(|l| (l.z_top_mm - 5.0).abs() < 0.15)
                .map(|l| l.nonzero)
                .unwrap_or(0)
        };
        let plain_mid = mid(&plain);
        let filled_mid = mid(&filled);
        assert!(
            filled_mid < plain_mid + plain_mid / 5 + 200,
            "hollow was packed, filled {filled_mid} plain {plain_mid}"
        );
        assert!(
            filled_mid + 200 > plain_mid / 2,
            "shell collapsed, filled {filled_mid} plain {plain_mid}"
        );
    }

    fn generated(mesh: crate::mesh::Mesh) -> Solid {
        assert!(mesh.signed_volume_mm3() > 0.0, "test shell is inside out");
        Solid {
            vertices: mesh.vertices,
            indices: mesh.indices,
            hollow: None,
            negative: false,
            watertight: true,
            support: false,
        }
    }

    fn layer_at(slice: &Slice, z: f32) -> &Layer {
        slice
            .layers
            .iter()
            .find(|l| l.z_top_mm - l.thickness_mm <= z && z < l.z_top_mm)
            .unwrap()
    }

    #[test]
    fn overlapping_generated_shells_stay_solid() {
        // A pillar standing in a wider foot and a bar crossing the foot. The
        // even-odd fill punched every overlap out of a support forest.
        let mut mesh = box_mesh([0.0, 0.0, 0.0], [10.0, 10.0, 4.0]);
        mesh.append(&box_mesh([3.0, 3.0, 0.0], [7.0, 7.0, 8.0]));
        mesh.append(&box_mesh([5.0, 1.0, 1.0], [15.0, 4.0, 3.0]));
        let settings = PrintSettings {
            layer_mm: 0.5,
            anti_alias: 1,
            ..Default::default()
        };
        let machine = machine_no_flip();
        let sliced = slice(Request {
            solids: &[generated(mesh)],
            drains: &[],
            machine,
            settings: &settings,
            cancel: None,
            progress: None,
        })
        .unwrap();
        let px = machine.pixel_mm() * machine.pixel_mm_y();
        for (z, area) in [(2.1, 100.0 + 15.0), (6.1, 16.0)] {
            let got = layer_at(&sliced, z).nonzero as f32 * px;
            assert!(
                (got - area).abs() / area < 0.03,
                "z {z}: {got} mm² vs {area}"
            );
        }
        let islands: usize = sliced.layers.iter().map(|l| l.islands.len()).sum();
        assert_eq!(islands, 0);
    }

    #[test]
    fn a_reversed_inner_shell_is_a_hole_in_a_generated_solid() {
        let mut mesh = box_mesh([0.0, 0.0, 0.0], [10.0, 10.0, 4.0]);
        let mut inner = box_mesh([3.0, 3.0, 1.0], [7.0, 7.0, 3.0]);
        inner.flip_winding();
        mesh.append(&inner);
        let solid = Solid {
            vertices: mesh.vertices,
            indices: mesh.indices,
            hollow: None,
            negative: false,
            watertight: true,
            support: false,
        };
        let settings = PrintSettings {
            layer_mm: 0.5,
            anti_alias: 1,
            ..Default::default()
        };
        let machine = machine_no_flip();
        let sliced = slice(Request {
            solids: &[solid],
            drains: &[],
            machine,
            settings: &settings,
            cancel: None,
            progress: None,
        })
        .unwrap();
        let px = machine.pixel_mm() * machine.pixel_mm_y();
        let got = layer_at(&sliced, 2.1).nonzero as f32 * px;
        assert!((got - 84.0).abs() < 2.5, "{got} mm²");
        let got = layer_at(&sliced, 0.5).nonzero as f32 * px;
        assert!((got - 100.0).abs() < 2.5, "{got} mm²");
    }

    #[test]
    fn floating_block_is_an_island_and_a_bed_block_is_not() {
        let bed = box_mesh([0.0, 0.0, 0.0], [8.0, 8.0, 2.0]);
        let float = box_mesh([20.0, 0.0, 6.0], [28.0, 8.0, 9.0]);
        let mut mesh = bed;
        mesh.append(&float);
        let solid = Solid {
            vertices: mesh.vertices,
            indices: mesh.indices,
            hollow: None,
            negative: false,
            watertight: false,
            support: false,
        };
        let settings = PrintSettings {
            layer_mm: 1.0,
            anti_alias: 1,
            ..Default::default()
        };
        let slice = slice(Request {
            solids: &[solid],
            drains: &[],
            machine: machine_no_flip(),
            settings: &settings,
            cancel: None,
            progress: None,
        })
        .unwrap();
        assert!(slice.layers[0].islands.is_empty(), "bed layer flagged");
        let floating = slice
            .layers
            .iter()
            .find(|l| l.z_top_mm > 6.0 && l.nonzero > 0)
            .unwrap();
        assert!(
            !floating.islands.is_empty(),
            "floating block was not flagged, layer {}",
            floating.index
        );
    }

    #[test]
    fn stacked_boxes_keep_each_band_and_skip_the_gaps() {
        let mut vertices = Vec::new();
        let mut indices = Vec::new();
        // Layer height is clamped to 0.20 mm, so the gaps are wider than that.
        for i in 0..40 {
            let z0 = i as f32;
            let mesh = box_mesh([0.0, 0.0, z0], [10.0, 10.0, z0 + 0.4]);
            let base = vertices.len() as u32;
            vertices.extend(mesh.vertices);
            indices.extend(mesh.indices.into_iter().map(|idx| idx + base));
        }
        let solid = Solid {
            vertices,
            indices,
            hollow: None,
            negative: false,
            watertight: false,
            support: false,
        };
        let settings = PrintSettings {
            layer_mm: 0.2,
            anti_alias: 1,
            ..Default::default()
        };
        let slice = slice(Request {
            solids: &[solid],
            drains: &[],
            machine: machine_no_flip(),
            settings: &settings,
            cancel: None,
            progress: None,
        })
        .unwrap();
        let expected = (10.0_f32 / 0.046) * (10.0 / 0.046);
        let check = |index: u32, solid_band: bool| {
            let layer = slice
                .layers
                .iter()
                .find(|layer| layer.index == index)
                .unwrap_or_else(|| panic!("missing layer {index}"));
            if solid_band {
                let got = layer.nonzero as f32;
                assert!(
                    (got - expected).abs() / expected < 0.06,
                    "layer {index} nonzero {got} expected ~{expected}"
                );
            } else {
                assert_eq!(layer.nonzero, 0, "gap layer {index} has pixels");
            }
        };
        check(0, true);
        check(2, false);
        check(5, true);
        check(195, true);
    }

    #[test]
    fn rle_roundtrip_of_a_short_pattern() {
        let mut img = Image {
            x0: 0,
            y0: 0,
            width: 8,
            height: 2,
            pixels: vec![
                0, 255, 128, 128, 0, 0, 255, 17, 0, 0, 0, 0, 255, 255, 255, 0,
            ],
        };
        // encode_rle walks the full plate. Use a tiny fake by calling push through decode of encode.
        let (rle, nonzero, _) = encode_rle(&img, 8, 2);
        assert!(nonzero >= 6);
        let back = decode_rle(&rle, 8, 2).unwrap();
        for (a, b) in img.pixels.iter().zip(back.iter()) {
            assert_eq!(a >> 4, b >> 4, "nibble mismatch {a} vs {b}");
        }
        img.pixels[2] = 0;
    }

    #[test]
    fn large_layer_rle_roundtrips_a_block() {
        let width = 800i32;
        let height = 400i32;
        let mut pixels = vec![0u8; (width * height) as usize];
        for y in 40..120 {
            for x in 50..200 {
                pixels[(y * width + x) as usize] = 255;
            }
        }
        let img = Image {
            x0: 10,
            y0: 20,
            width,
            height,
            pixels,
        };
        let (rle, nonzero, _) = encode_rle(&img, 900, 500);
        assert_eq!(nonzero, 80 * 150);
        let back = decode_rle(&rle, 900, 500).unwrap();
        assert_eq!(back[60 * 900 + 60], 255);
        assert_eq!(back[0], 0);
        assert_eq!(back.iter().filter(|p| **p > 0).count(), nonzero as usize);
        let cropped = image_from_rle(&rle, 900, 500).unwrap();
        assert!(cropped.get(60, 60) > 0);
        assert_eq!(cropped.get(0, 0), 0);
    }

    #[test]
    fn rest_is_counted_once_in_the_time_estimate() {
        let mesh = box_mesh([10.0, 10.0, 0.0], [16.0, 16.0, 1.0]);
        let solid = Solid {
            vertices: mesh.vertices,
            indices: mesh.indices,
            hollow: None,
            negative: false,
            watertight: false,
            support: false,
        };
        let plain = PrintSettings {
            layer_mm: 0.5,
            anti_alias: 1,
            ..Default::default()
        };
        let mut rested = plain.clone();
        rested.rest_before_s = 1.0;
        rested.rest_after_lift_s = 0.5;
        let run = |settings: &PrintSettings| {
            slice(Request {
                solids: std::slice::from_ref(&solid),
                drains: &[],
                machine: machine_no_flip(),
                settings,
                cancel: None,
                progress: None,
            })
            .unwrap()
        };
        let a = run(&plain);
        let b = run(&rested);
        assert_eq!(a.layers.len(), b.layers.len());
        assert_eq!(a.layers[0].nonzero, b.layers[0].nonzero);
        let extra = (b.layers.len() as f32) * 1.5;
        let got = b.seconds as f32 - a.seconds as f32;
        assert!(
            (got - extra).abs() < 2.0,
            "rest added {got}s, expected about {extra}"
        );
    }

    #[test]
    fn bits_clear_forgets_only_the_pixels_that_were_set() {
        let mut bits = Bits::new(100, 40);
        let get = |bits: &Bits, x: i32, y: i32| bits.any_run(x, x + 1, y);
        bits.set_run(10, 11, 3);
        bits.set_run(90, 91, 20);
        assert!(get(&bits, 10, 3));
        assert!(get(&bits, 90, 20));
        assert!(!get(&bits, 11, 3) && !get(&bits, 9, 3));
        bits.clear();
        assert!(!get(&bits, 10, 3));
        assert!(!get(&bits, 90, 20));
        bits.set_run(4, 5, 4);
        assert!(get(&bits, 4, 4));
        assert!(!get(&bits, 10, 3));
        assert!(!get(&bits, 90, 20));
        bits.clear();
        assert!(!get(&bits, 4, 4));
        // A run across several words, clipped to the row.
        bits.set_run(-5, 300, 7);
        for x in 0..100 {
            assert!(get(&bits, x, 7), "{x}");
        }
        assert!(!get(&bits, 0, 8) && !get(&bits, 99, 6));
        assert!(bits.any_run(30, 230, 7) && !bits.any_run(30, 230, 8));
        bits.clear();
        assert!(!bits.any_run(0, 100, 7));
        bits.set_run(63, 65, 0);
        assert!(get(&bits, 63, 0) && get(&bits, 64, 0) && !get(&bits, 62, 0) && !get(&bits, 65, 0));
    }

    /// The span scans agree with a plain pixel walk on a busy picture.
    #[test]
    fn runs_and_regions_match_a_pixel_walk() {
        let (w, h) = (53usize, 31usize);
        let mut pixels = vec![0u8; w * h];
        let mut seed = 7u32;
        for p in pixels.iter_mut() {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            *p = match (seed >> 16) % 7 {
                0..=2 => 0,
                3 => 255,
                4 | 5 => 255,
                _ => (seed >> 8) as u8,
            };
        }
        let img = Image {
            x0: 5,
            y0: 9,
            width: w as i32,
            height: h as i32,
            pixels: pixels.clone(),
        };
        let spans = lit_spans(&img);
        for y in 0..h {
            let mut lit = vec![false; w];
            for &(x0, x1) in spans.row(y as i32) {
                for flag in &mut lit[x0 as usize..x1 as usize] {
                    *flag = true;
                }
            }
            for x in 0..w {
                assert_eq!(lit[x], pixels[y * w + x] > 0, "({x},{y})");
            }
        }
        let row = &pixels[..w];
        for from in 0..w {
            let walk = |f: &dyn Fn(u8) -> bool| (from..w).find(|&x| f(row[x])).unwrap_or(w);
            assert_eq!(next_lit(row, from), walk(&|p| p != 0));
            assert_eq!(next_dark(row, from), walk(&|p| p == 0));
            assert_eq!(next_unfull(row, from), walk(&|p| p != 255));
        }
        // Regions: label lit pixels with a flood fill and compare areas.
        let mut label = vec![usize::MAX; w * h];
        let mut areas = Vec::new();
        for start in 0..w * h {
            if pixels[start] == 0 || label[start] != usize::MAX {
                continue;
            }
            let id = areas.len();
            let mut stack = vec![start];
            label[start] = id;
            let mut area = 0u32;
            while let Some(i) = stack.pop() {
                area += 1;
                let (x, y) = (i % w, i / w);
                let mut near = Vec::new();
                if x > 0 {
                    near.push(i - 1);
                }
                if x + 1 < w {
                    near.push(i + 1);
                }
                if y > 0 {
                    near.push(i - w);
                }
                if y + 1 < h {
                    near.push(i + w);
                }
                for n in near {
                    if pixels[n] > 0 && label[n] == usize::MAX {
                        label[n] = id;
                        stack.push(n);
                    }
                }
            }
            areas.push(area);
        }
        let rows: Vec<&[(u32, u32)]> = (0..h as i32).map(|y| spans.row(y)).collect();
        let found: Vec<u32> = regions(&rows, &img, |_, _, _| false)
            .iter()
            .map(|r| r.area)
            .collect();
        assert_eq!(found, areas, "same regions in the same scan order");
    }

    #[test]
    fn pockets_and_islands_come_from_the_runs() {
        let machine = machine_no_flip();
        // A 12×12 ring, two pixels thick, around an 8×8 pocket; and a block
        // that the layer below already holds.
        let (w, h) = (40usize, 16usize);
        let mut pixels = vec![0u8; w * h];
        for y in 2..14 {
            for x in 2..14 {
                let edge = !(4..12).contains(&x) || !(4..12).contains(&y);
                if edge {
                    pixels[y * w + x] = 255;
                }
            }
        }
        for y in 4..10 {
            for x in 24..34 {
                pixels[y * w + x] = 255;
            }
        }
        let img = Image {
            x0: 100,
            y0: 50,
            width: w as i32,
            height: h as i32,
            pixels,
        };
        let spans = lit_spans(&img);
        let pockets = enclosed_centroids(&img, &spans);
        assert_eq!(pockets, vec![(100 + 7, 50 + 7, 64)]);
        let mut below = Bits::new(machine.res_x as usize, machine.res_y as usize);
        below.set_run(100 + 30, 100 + 31, 50 + 6);
        let islands = find_islands(&img, &spans, &below, machine, 1.0);
        assert_eq!(islands.len(), 1, "the ring floats; the block rests");
        assert_eq!(islands[0].area_px, 144 - 64);
        assert_eq!(islands[0].bbox, [102, 52, 113, 63]);
        let mut painted = Bits::new(machine.res_x as usize, machine.res_y as usize);
        paint_bits(&mut painted, &img, &spans);
        assert!(painted.any_run(102, 103, 52) && !painted.any_run(104, 112, 57));
        assert!(painted.any_run(124, 125, 54) && !painted.any_run(124, 125, 53));
    }

    #[test]
    fn a_hairline_gap_bonds_and_a_wider_one_does_not() {
        let machine = machine_no_flip();
        let (w, h) = (44usize, 12usize);
        let mut pixels = vec![0u8; w * h];
        let mut fill = |xs: std::ops::Range<usize>, ys: std::ops::Range<usize>| {
            for y in ys {
                for x in xs.clone() {
                    pixels[y * w + x] = 255;
                }
            }
        };
        // A wall the layer below holds, a patch one dark pixel beside it,
        // a patch three dark pixels further on, a patch whose corner
        // touches resin on the layer below, and one a pixel short of it.
        fill(2..10, 0..12);
        fill(11..18, 3..9);
        fill(21..28, 3..9);
        fill(33..37, 3..9);
        fill(39..43, 3..9);
        let img = Image {
            x0: 100,
            y0: 50,
            width: w as i32,
            height: h as i32,
            pixels,
        };
        let spans = lit_spans(&img);
        let mut below = Bits::new(machine.res_x as usize, machine.res_y as usize);
        below.set_run(100 + 2, 100 + 10, 50 + 6);
        below.set_run(100 + 32, 100 + 33, 50 + 2);
        below.set_run(100 + 38, 100 + 39, 50 + 10);
        let islands = find_islands(&img, &spans, &below, machine, 1.0);
        let boxes: Vec<[i32; 4]> = islands.iter().map(|i| i.bbox).collect();
        assert_eq!(
            boxes,
            vec![[121, 53, 127, 58], [139, 53, 142, 58]],
            "the patch three pixels out and the one short of the corner float"
        );
        assert_eq!(islands[0].area_px, 7 * 6);
    }

    #[test]
    fn island_contacts_keep_the_lowest_of_a_column() {
        let marks = island_contacts([(1.0, 1.0, 5.0), (1.1, 0.9, 2.0), (8.0, 8.0, 4.0)], 0.8);
        assert_eq!(marks.len(), 2);
        let low = marks.iter().find(|point| point.0 < 3.0).unwrap();
        assert!((low.2 - 2.0).abs() < 0.01, "lowest z {}", low.2);
        assert!(marks.windows(2).all(|pair| pair[0].2 <= pair[1].2));
    }

    #[test]
    fn fill_voids_keeps_a_modeled_hole_and_clears_a_speckle() {
        let mut pixels = vec![255u8; 48 * 48];
        for y in 14..34 {
            for x in 14..34 {
                pixels[(y * 48 + x) as usize] = 0;
            }
        }
        for y in 4..6 {
            for x in 4..6 {
                pixels[(y * 48 + x) as usize] = 0;
            }
        }
        // A slot wider than the two-pixel heal, like one gap in the line fan.
        for y in 36..44 {
            for x in 8..20 {
                pixels[(y * 48 + x) as usize] = 0;
            }
        }
        let mut img = Image {
            x0: 0,
            y0: 0,
            width: 48,
            height: 48,
            pixels,
        };
        heal_speckles(&mut img, 2);
        fill_pinholes(&mut img, 4);
        assert_eq!(img.get(24, 24), 0, "a modeled hole was packed solid");
        assert_eq!(img.get(13, 39), 0, "a line-fan gap was packed solid");
        assert_eq!(img.get(4, 4), 255, "a two-pixel speckle stayed open");
        assert_eq!(
            img.get(2, 2),
            255,
            "the solid around the speckle was erased"
        );
    }

    #[test]
    fn a_zoomed_out_preview_keeps_a_single_white_pixel() {
        let mut src = vec![0u8; 8 * 8];
        src[8 + 1] = 255;
        let mut out = Vec::new();
        preview_window(&src, 8, 8, 2, 2, [4.0, 4.0], 0.25, 1.0, &[], &mut out);
        assert_eq!(
            &out[0..4],
            &[255, 255, 255, 255],
            "the lone pixel was dropped"
        );
        assert_eq!(out[4], 0, "a texel past that pixel turned white");
    }

    #[test]
    fn a_one_to_one_preview_does_not_bleed_into_the_next_pixel() {
        let mut src = vec![0u8; 8 * 8];
        src[8 + 1] = 255;
        let mut out = Vec::new();
        preview_window(&src, 8, 8, 8, 8, [4.0, 4.0], 1.0, 1.0, &[], &mut out);
        let at = |x: u32, y: u32| out[((y * 8 + x) * 4) as usize];
        assert_eq!(at(1, 1), 255);
        assert_eq!(at(2, 1), 0);
        assert_eq!(at(1, 2), 0);
    }

    #[test]
    fn zooming_keeps_the_printer_pixel_under_the_pointer() {
        let center = [100.0, 80.0];
        let zoom = 0.5;
        let tx = 40.0;
        let ty = 70.0;
        for aspect in [1.0, 24.0 / 19.0, 10.5 / 31.5] {
            let src = source_at(center, zoom, aspect, 200, 100, tx, ty);
            let next = center_keeping(src, 2.0, aspect, 200, 100, tx, ty);
            let again = source_at(next, 2.0, aspect, 200, 100, tx, ty);
            assert!((again[0] - src[0]).abs() < 1e-3);
            assert!((again[1] - src[1]).abs() < 1e-3);
        }
        let parked = clamp_preview_center([-500.0, 4_000.0], 1.0, 1.0, 200, 100, 40, 20);
        assert!(parked[0] >= 20.0 && parked[0] <= 180.0);
        assert!(parked[1] >= 10.0 && parked[1] <= 90.0);
    }

    /// Growing or shrinking a layer reaches the same distance across and
    /// down, also on screens whose pixels are taller than wide.
    #[test]
    fn xy_offsets_reach_as_far_across_as_down() {
        let mut machine = Machine::photon_m3_max();
        (machine.res_x, machine.res_y) = (800, 700);
        (machine.pixel_um, machine.pixel_um_y) = (19.0, 24.0);
        (machine.size_x, machine.size_y) = (800.0 * 0.019, 700.0 * 0.024);
        // A lit block with dark pixels round it, as the rasterizer draws.
        let block = || {
            let (w, h, margin) = (640, 540, 20);
            let pixels = (0..w * h)
                .map(|i| {
                    let (x, y) = (i % w, i / w);
                    let inside =
                        (margin..w - margin).contains(&x) && (margin..h - margin).contains(&y);
                    if inside { 255 } else { 0 }
                })
                .collect();
            Image {
                x0: 80,
                y0: 80,
                width: w,
                height: h,
                pixels,
            }
        };
        // The lit box's size in millimetres, across and down.
        let size = |img: &Image| {
            let (mut x0, mut x1, mut y0, mut y1) = (i32::MAX, i32::MIN, i32::MAX, i32::MIN);
            for y in 0..img.height {
                for x in 0..img.width {
                    if img.pixels[(y * img.width + x) as usize] > 127 {
                        (x0, x1) = (x0.min(x), x1.max(x));
                        (y0, y1) = (y0.min(y), y1.max(y));
                    }
                }
            }
            ((x1 - x0 + 1) as f32 * 0.019, (y1 - y0 + 1) as f32 * 0.024)
        };
        let (w, h) = size(&block());
        for delta in [-0.3f32, -0.12, 0.12, 0.3] {
            let mut img = block();
            offset_image(&mut img, delta, machine, 1);
            let (nw, nh) = size(&img);
            let (moved_x, moved_y) = ((nw - w) * 0.5, (nh - h) * 0.5);
            // Within a pixel of the distance asked, both ways.
            assert!(
                (moved_x - delta).abs() <= 0.019 + 1e-4,
                "{delta}: {moved_x} across"
            );
            assert!(
                (moved_y - delta).abs() <= 0.024 + 1e-4,
                "{delta}: {moved_y} down"
            );
        }
        // Square pixels keep the 3-4 chamfer.
        let square = Steps::of(Machine::photon_m3_max());
        assert_eq!(square.across, square.down);
        assert!((square.corner as f32 / square.across as f32 - 4.0 / 3.0).abs() < 1e-3);
    }

    /// A round column sliced for a 12K screen, whose pixels are 19 µm wide
    /// and 24 µm tall, comes out round in the file and in the preview.
    #[test]
    fn round_stays_round_on_screens_with_tall_pixels() {
        let mut machine = Machine::photon_m3_max();
        (machine.res_x, machine.res_y) = (1200, 1000);
        (machine.pixel_um, machine.pixel_um_y) = (19.0, 24.0);
        (machine.size_x, machine.size_y) = (1200.0 * 0.019, 1000.0 * 0.024);
        (machine.rotate_180, machine.mirror_x, machine.mirror_y) = (false, false, false);
        let mut column = crate::solids::Shape::of(crate::solids::ShapeKind::Cylinder);
        column.size = glam::Vec3::new(10.0, 10.0, 2.0);
        let mut mesh = column.mesh();
        mesh.translate([machine.size_x * 0.5, machine.size_y * 0.5, 0.0]);
        let settings = PrintSettings {
            layer_mm: 0.05,
            anti_alias: 1,
            ..PrintSettings::default()
        };
        let solid = Solid {
            vertices: mesh.vertices,
            indices: mesh.indices,
            hollow: None,
            negative: false,
            watertight: true,
            support: false,
        };
        let slice = slice(Request {
            solids: &[solid],
            drains: &[],
            machine,
            settings: &settings,
            cancel: None,
            progress: None,
        })
        .expect("slices");
        let layer = &slice.layers[slice.layers.len() / 2];
        let gray = decode_rle(&layer.rle, slice.width, slice.height).unwrap();
        let (w, h) = (slice.width as usize, slice.height as usize);
        let lit = |x: usize, y: usize| gray[y * w + x] > 127;
        let span = |along_x: bool| {
            let (n, other) = if along_x { (w, h) } else { (h, w) };
            let mid = other / 2;
            (0..n)
                .filter(|&i| if along_x { lit(i, mid) } else { lit(mid, i) })
                .count()
        };
        // In the file: 10 mm across both ways, so fewer pixels down.
        let (across, down) = (span(true), span(false));
        let mm = |px: usize, um: f32| px as f32 * um / 1000.0;
        assert!((mm(across, 19.0) - 10.0).abs() < 0.1, "{across} px across");
        assert!((mm(down, 24.0) - 10.0).abs() < 0.1, "{down} px down");
        // On screen: as many screen pixels across as down.
        let aspect = pixel_aspect(machine);
        let (tw, th) = (300u32, 300u32);
        let zoom = preview_fit_zoom(slice.width, slice.height, tw, th, aspect);
        let mut out = Vec::new();
        let centre = [w as f32 * 0.5, h as f32 * 0.5];
        preview_window(
            &gray,
            slice.width,
            slice.height,
            tw,
            th,
            centre,
            zoom,
            aspect,
            &[],
            &mut out,
        );
        let shown = |x: u32, y: u32| out[((y * tw + x) * 4) as usize] > 127;
        let wide = (0..tw).filter(|&x| shown(x, th / 2)).count() as f32;
        let tall = (0..th).filter(|&y| shown(tw / 2, y)).count() as f32;
        assert!(
            (wide / tall - 1.0).abs() < 0.04,
            "{wide} wide and {tall} tall on screen"
        );
        // The whole plate still fits the window.
        assert!(w as f32 * zoom <= tw as f32 + 0.5);
        assert!(h as f32 * zoom * aspect <= th as f32 + 0.5);
    }
}
