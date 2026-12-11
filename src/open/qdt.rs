//! Emake3D Galaxy 1 `.qdt`: CRLF text with the layer height and screen in
//! its first line, then each layer as vertical runs of lit pixels in
//! `x,y,flag` lines, a tenth-size preview first. The runs are read as
//! [`crate::qdt`] lays them out; every second layer is mirrored left to
//! right. The format holds no gray, no times and no lifts: the printer
//! keeps those.

use super::{Parts, Pixels, Runs, base_settings, decode_all, steps_from_settings};
use crate::printer::PrintFormat;
use anyhow::{Context, Result, bail, ensure};

pub(super) fn recognizes(data: &[u8]) -> bool {
    data.starts_with(b"JieHe,")
}

pub(super) fn read(data: &[u8]) -> Result<Parts> {
    let text = std::str::from_utf8(data).context("the file is not text")?;
    let mut lines = text.lines().map(str::trim);
    let head: Vec<&str> = lines.next().unwrap_or_default().split(',').collect();
    ensure!(head.len() >= 4, "the first line is not a QDT header");
    let field = |k: usize| -> Result<u32> {
        head[k]
            .trim()
            .parse()
            .with_context(|| format!("the header's field {} is {:?}", k + 1, head[k]))
    };
    let (micron, height, width) = (field(1)?, field(2)?, field(3)?);
    super::chitu::check_screen(width, height, 1)?;
    // Each layer's coordinate lines, between `FB` and `FC`.
    let mut layers: Vec<Vec<&str>> = Vec::new();
    let mut current: Option<Vec<&str>> = None;
    for line in lines {
        match line {
            "FB" => current = Some(Vec::new()),
            "FC" => layers.push(current.take().context("a layer ends before it starts")?),
            "FD" => break,
            _ => {
                if let Some(layer) = current.as_mut() {
                    layer.push(line);
                }
            }
        }
    }
    ensure!(!layers.is_empty(), "the file holds no layers");
    let count = layers.len();
    let decoded = decode_all(&layers, |i, coords| {
        layer(coords, width, height, i % 2 == 1)
    })?;
    let mut s = base_settings();
    if micron > 0 {
        s.layer_mm = micron as f32 / 1000.0;
    }
    Ok(Parts {
        format: PrintFormat::Qdt,
        kind: "QDT".into(),
        printer: "Emake3D Galaxy 1".into(),
        size_mm: [0.0; 3],
        version: 0,
        settings: s.clone(),
        width,
        height,
        steps: steps_from_settings(&s, count),
        pixels: decoded,
        preview: None,
    })
}

/// One layer drawn from its runs. A run after one dark mark starts below
/// the last run's end by the mark's Y; after two, at the Y of the second.
fn layer(coords: &[&str], width: u32, height: u32, mirrored: bool) -> Result<Pixels> {
    let (w, h) = (width as usize, height as usize);
    let mut img = vec![0u8; w * h];
    let mut marks: Vec<(u32, u32)> = Vec::new();
    let mut end: Option<u32> = None;
    let mut first = true;
    let mut fits = true;
    for line in coords {
        let mut parts = line.split(',').map(|v| v.trim().parse::<u32>());
        let (Some(Ok(x)), Some(Ok(y)), Some(Ok(flag))) = (parts.next(), parts.next(), parts.next())
        else {
            bail!("{line:?} is not a coordinate line");
        };
        if flag == 0 {
            marks.push((x, y));
            continue;
        }
        let top = match (marks.as_slice(), end) {
            ([(_, y0)], _) if first => *y0,
            ([(_, gap)], Some(end)) => end.saturating_add(*gap),
            ([.., (_, y0)], _) if marks.len() >= 2 => *y0,
            _ => bail!("a run at {line:?} has no start"),
        };
        first = false;
        let bottom = top.saturating_add(y);
        end = Some(bottom);
        marks.clear();
        let column = if mirrored {
            (width + 1).checked_sub(x)
        } else {
            Some(x)
        };
        match column.filter(|&c| c < width) {
            Some(c) => {
                let rows = top as usize..=(bottom as usize).min(h - 1);
                fits &= bottom < height;
                for row in rows {
                    img[row * w + c as usize] = 255;
                }
            }
            None => fits = false,
        }
    }
    let mut runs = Runs::new(w * h);
    runs.push_image(&img);
    let mut px = runs.finish();
    px.fits &= fits;
    Ok(px)
}
