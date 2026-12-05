//! Preview pictures for print files. Printers show these in their file list.

/// Fit the slice's gray picture into `dw`×`dh`, keeping its aspect, and tint
/// it amber on a dark ground so the model reads clearly on a small screen.
pub fn fit_rgb(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<[u8; 3]> {
    let ground = [24.0f32, 26.0, 30.0];
    let amber = [255.0f32, 176.0, 48.0];
    let valid = sw > 0 && sh > 0 && src.len() >= (sw * sh) as usize;
    let scale = (dw as f32 / sw.max(1) as f32).min(dh as f32 / sh.max(1) as f32);
    let (fw, fh) = (sw as f32 * scale, sh as f32 * scale);
    let (ox, oy) = ((dw as f32 - fw) * 0.5, (dh as f32 - fh) * 0.5);
    let sample = |x: f32, y: f32| -> f32 {
        if !valid || x < -0.5 || y < -0.5 || x > sw as f32 - 0.5 || y > sh as f32 - 0.5 {
            return 0.0;
        }
        let x = x.clamp(0.0, (sw - 1) as f32);
        let y = y.clamp(0.0, (sh - 1) as f32);
        let (x0, y0) = (x.floor() as u32, y.floor() as u32);
        let (x1, y1) = ((x0 + 1).min(sw - 1), (y0 + 1).min(sh - 1));
        let (fx, fy) = (x - x0 as f32, y - y0 as f32);
        let at = |x: u32, y: u32| src[(y * sw + x) as usize] as f32;
        let top = at(x0, y0) * (1.0 - fx) + at(x1, y0) * fx;
        let bottom = at(x0, y1) * (1.0 - fx) + at(x1, y1) * fx;
        top * (1.0 - fy) + bottom * fy
    };
    let mut out = Vec::with_capacity((dw * dh) as usize);
    for y in 0..dh {
        for x in 0..dw {
            let sx = (x as f32 + 0.5 - ox) / scale - 0.5;
            let sy = (y as f32 + 0.5 - oy) / scale - 0.5;
            let t = sample(sx, sy) / 255.0;
            let c = |i: usize| (ground[i] + (amber[i] - ground[i]) * t).round() as u8;
            out.push([c(0), c(1), c(2)]);
        }
    }
    out
}

/// 5 bits red, 6 green, 5 blue.
pub fn rgb565([r, g, b]: [u8; 3]) -> u16 {
    ((r as u16 >> 3) << 11) | ((g as u16 >> 2) << 5) | (b as u16 >> 3)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wide_picture_is_letterboxed_into_a_square() {
        let mut src = vec![255u8; 40 * 20];
        src[0] = 255;
        let out = fit_rgb(&src, 40, 20, 20, 20);
        // Top row is ground, middle row is model.
        assert_eq!(out[0], [24, 26, 30]);
        assert_eq!(out[10 * 20 + 10], [255, 176, 48]);
    }

    #[test]
    fn rgb565_packs_channels_high_to_low() {
        assert_eq!(rgb565([255, 0, 0]), 0xF800);
        assert_eq!(rgb565([0, 255, 0]), 0x07E0);
        assert_eq!(rgb565([0, 0, 255]), 0x001F);
    }
}
