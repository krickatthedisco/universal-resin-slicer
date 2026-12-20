//! Pictures for lithophanes: read, turned, toned, and averaged down to the
//! samples a plate needs.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

/// Pictures are shrunk to this many pixels along their longer side as they
/// are read: more than a plate has samples, so each sample still averages
/// a few pixels.
const MAX_PICTURE: u32 = 4096;

/// A picture as gray levels, 0 black to 1 white, row by row from the top.
#[derive(Clone, Debug)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    gray: Vec<f32>,
    /// Original sRGB colour pixels (RGBA8 composited over white), kept when
    /// loaded from a colour image so printable colour backing pages can be built.
    rgba: Option<Vec<u8>>,
}

impl Picture {
    /// Reads a PNG, JPEG or other picture, turned the way the camera says.
    /// Transparent parts count as white: they let the light through. Big
    /// pictures are shrunk first.
    pub fn from_bytes(bytes: &[u8]) -> Result<Picture> {
        let image =
            crate::texture::open_picture(bytes).context("that is not a picture Amber can read")?;
        let image = if image.width().max(image.height()) > MAX_PICTURE {
            image.resize(
                MAX_PICTURE,
                MAX_PICTURE,
                image::imageops::FilterType::Triangle,
            )
        } else {
            image
        };
        let rgba8 = image.to_rgba8();
        let rgba = image.to_rgba32f();
        let (width, height) = rgba.dimensions();
        if width < 2 || height < 2 {
            bail!("the picture is too small: {width} × {height} pixels");
        }
        let gray = rgba
            .pixels()
            .map(|p| {
                let [r, g, b, a] = p.0;
                let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                (luma * a + (1.0 - a)).clamp(0.0, 1.0)
            })
            .collect();
        let mut color = Vec::with_capacity(width as usize * height as usize * 4);
        for px in rgba8.pixels() {
            let [r, g, b, a] = px.0;
            let alpha = f32::from(a) / 255.0;
            let blend = |c: u8| (f32::from(c) * alpha + 255.0 * (1.0 - alpha)).round() as u8;
            color.extend_from_slice(&[blend(r), blend(g), blend(b), 255]);
        }
        Ok(Picture {
            width,
            height,
            gray,
            rgba: Some(color),
        })
    }

    /// Reads a picture file.
    pub fn open(path: &std::path::Path) -> Result<Picture> {
        let bytes =
            std::fs::read(path).with_context(|| format!("could not read {}", path.display()))?;
        Picture::from_bytes(&bytes).with_context(|| format!("{}", path.display()))
    }

    /// A picture from gray levels, 0 black to 1 white, row by row from the
    /// top.
    pub fn from_gray(width: u32, height: u32, gray: Vec<f32>) -> Result<Picture> {
        if width < 2 || height < 2 || gray.len() != width as usize * height as usize {
            bail!("a picture needs at least 2 × 2 gray levels, one for each pixel");
        }
        Ok(Picture {
            width,
            height,
            gray: gray.into_iter().map(|g| g.clamp(0.0, 1.0)).collect(),
            rgba: None,
        })
    }

    /// A colour picture from RGBA8 bytes, row by row from the top.
    pub fn from_rgba(width: u32, height: u32, rgba: Vec<u8>) -> Result<Picture> {
        let pixels = width as usize * height as usize;
        if width < 2 || height < 2 || rgba.len() != pixels * 4 {
            bail!("a colour picture needs at least 2 × 2 RGBA pixels");
        }
        let mut gray = Vec::with_capacity(pixels);
        let mut color = Vec::with_capacity(pixels * 4);
        for chunk in rgba.as_chunks::<4>().0 {
            let (r, g, b, a) = (
                f32::from(chunk[0]) / 255.0,
                f32::from(chunk[1]) / 255.0,
                f32::from(chunk[2]) / 255.0,
                f32::from(chunk[3]) / 255.0,
            );
            let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
            gray.push((luma * a + (1.0 - a)).clamp(0.0, 1.0));
            let blend = |c: f32| ((c * a + (1.0 - a)) * 255.0).round().clamp(0.0, 255.0) as u8;
            color.extend_from_slice(&[blend(r), blend(g), blend(b), 255]);
        }
        Ok(Picture {
            width,
            height,
            gray,
            rgba: Some(color),
        })
    }

    /// The picture's RGBA8 pixels (original colour when available, else gray).
    pub fn color_rgba(&self) -> Vec<u8> {
        if let Some(rgba) = &self.rgba {
            return rgba.clone();
        }
        let mut out = Vec::with_capacity(self.gray.len() * 4);
        for &g in &self.gray {
            let v = (g * 255.0).round().clamp(0.0, 255.0) as u8;
            out.extend_from_slice(&[v, v, v, 255]);
        }
        out
    }

    /// Width over height.
    pub fn aspect(&self) -> f32 {
        self.width as f32 / self.height as f32
    }

    /// The gray level at `u` across and `v` down, both 0 to 1, blended from
    /// the four nearest pixels.
    pub fn at(&self, u: f32, v: f32) -> f32 {
        let (w, h) = (self.width as usize, self.height as usize);
        let x = (u.clamp(0.0, 1.0) * w as f32 - 0.5).clamp(0.0, (w - 1) as f32);
        let y = (v.clamp(0.0, 1.0) * h as f32 - 0.5).clamp(0.0, (h - 1) as f32);
        let (x0, y0) = (x.floor() as usize, y.floor() as usize);
        let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
        let (fx, fy) = (x - x0 as f32, y - y0 as f32);
        let px = |x: usize, y: usize| self.gray[y * w + x];
        let top = px(x0, y0) * (1.0 - fx) + px(x1, y0) * fx;
        let bottom = px(x0, y1) * (1.0 - fx) + px(x1, y1) * fx;
        top * (1.0 - fy) + bottom * fy
    }

    /// The picture averaged down to at most `width` × `height` pixels, each
    /// new pixel the mean of the ones it covers; `None` when it is no bigger
    /// than that already.
    pub(super) fn shrunk(&self, width: u32, height: u32) -> Option<Picture> {
        let (w, h) = (width.clamp(2, self.width), height.clamp(2, self.height));
        if w == self.width && h == self.height {
            return None;
        }
        // For each new pixel, the old ones it covers and how much of each.
        let spans = |new: u32, old: u32| -> Vec<Vec<(usize, f32)>> {
            let scale = old as f32 / new as f32;
            (0..new)
                .map(|n| {
                    let (lo, hi) = (n as f32 * scale, (n + 1) as f32 * scale);
                    let last = (hi.ceil() as usize).min(old as usize);
                    (lo.floor() as usize..last)
                        .map(|p| {
                            let cover = hi.min(p as f32 + 1.0) - lo.max(p as f32);
                            (p, cover.max(0.0) / scale)
                        })
                        .collect()
                })
                .collect()
        };
        let (xs, ys) = (spans(w, self.width), spans(h, self.height));
        let stride = self.width as usize;
        let gray = ys
            .iter()
            .flat_map(|row| {
                xs.iter().map(move |column| {
                    row.iter()
                        .map(|&(y, wy)| {
                            let line = &self.gray[y * stride..];
                            wy * column.iter().map(|&(x, wx)| wx * line[x]).sum::<f32>()
                        })
                        .sum::<f32>()
                        .clamp(0.0, 1.0)
                })
            })
            .collect();
        Some(Picture {
            width: w,
            height: h,
            gray,
            rgba: None,
        })
    }

    /// The picture at most `side` pixels across, as gray bytes for the
    /// screen.
    pub fn thumbnail(&self, side: u32) -> ([usize; 2], Vec<u8>) {
        let k = (side as f32 / self.width.max(self.height) as f32).min(1.0);
        let fit = |n: u32| ((n as f32 * k).round() as u32).max(2);
        let small = self.shrunk(fit(self.width), fit(self.height));
        let p = small.as_ref().unwrap_or(self);
        let bytes = p.gray.iter().map(|&g| (g * 255.0).round() as u8).collect();
        ([p.width as usize, p.height as usize], bytes)
    }

    /// The darkest and lightest levels once the outer hundredth at each end
    /// is set aside.
    fn levels(&self) -> (f32, f32) {
        let mut counts = [0usize; 256];
        for &g in &self.gray {
            counts[(g * 255.0).round() as usize] += 1;
        }
        let cut = self.gray.len() / 100;
        let find = |order: &mut dyn Iterator<Item = usize>| {
            let mut seen = 0;
            for level in order {
                seen += counts[level];
                if seen > cut {
                    return level as f32 / 255.0;
                }
            }
            0.5
        };
        let lo = find(&mut (0..256));
        let hi = find(&mut (0..256).rev());
        if hi - lo < 0.05 { (0.0, 1.0) } else { (lo, hi) }
    }

    /// The picture turned, mirrored and toned as `tone` says.
    pub fn toned(&self, tone: &Tone) -> Picture {
        let t = tone.sanitized();
        let (w, h) = (self.width as usize, self.height as usize);
        let quarter = t.turn % 4;
        let (nw, nh) = if quarter % 2 == 1 { (h, w) } else { (w, h) };
        let (auto_lo, auto_hi) = if t.auto_levels {
            self.levels()
        } else {
            (0.0, 1.0)
        };
        let span = (auto_hi - auto_lo).max(1e-3);
        let lo = auto_lo + t.black_point * span;
        let hi = (auto_lo + t.white_point * span).max(lo + 0.02);
        let mut gray: Vec<f32> = (0..nw * nh)
            .map(|n| {
                let (mut x, mut y) = (n % nw, n / nw);
                if t.mirror {
                    x = nw - 1 - x;
                }
                if t.flip_v {
                    y = nh - 1 - y;
                }
                let (sx, sy) = match quarter {
                    1 => (y, h - 1 - x),
                    2 => (w - 1 - x, h - 1 - y),
                    3 => (w - 1 - y, x),
                    _ => (x, y),
                };
                t.curve(self.gray[sy * w + sx], lo, hi)
            })
            .collect();
        if t.blur_px > 0.05 {
            gray = gaussian_blur(&gray, nw, nh, t.blur_px);
        }
        if t.sharpen > 0.01 {
            let soft = gaussian_blur(&gray, nw, nh, 1.2);
            for (g, s) in gray.iter_mut().zip(soft.iter()) {
                *g = (*g + (*g - *s) * t.sharpen).clamp(0.0, 1.0);
            }
        }
        Picture {
            width: nw as u32,
            height: nh as u32,
            gray,
            rgba: None,
        }
    }
}

/// How a picture is turned and toned before it becomes a plate.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tone {
    /// Lighter above 0, darker below, from −1 to 1.
    pub brightness: f32,
    /// More contrast above 0, less below, from −1 to 1.
    pub contrast: f32,
    /// Above 1 lightens the middle grays, below 1 darkens them.
    pub gamma: f32,
    /// Stretch the picture's own darkest and lightest to black and white.
    pub auto_levels: bool,
    /// Flip left for right.
    pub mirror: bool,
    /// Flip top for bottom.
    pub flip_v: bool,
    /// Quarter turns clockwise.
    pub turn: u8,
    /// Black clipping level (0..=0.6).
    pub black_point: f32,
    /// White clipping level (0.4..=1.0).
    pub white_point: f32,
    /// Gaussian smoothing radius in pixels (0 = off).
    pub blur_px: f32,
    /// Unsharp mask sharpening amount (0 = off).
    pub sharpen: f32,
}

impl Default for Tone {
    fn default() -> Self {
        Tone {
            brightness: 0.0,
            contrast: 0.0,
            gamma: 1.0,
            auto_levels: false,
            mirror: false,
            flip_v: false,
            turn: 0,
            black_point: 0.0,
            white_point: 1.0,
            blur_px: 0.0,
            sharpen: 0.0,
        }
    }
}

impl Tone {
    pub fn sanitized(&self) -> Tone {
        let finite = |v: f32, fallback: f32| if v.is_finite() { v } else { fallback };
        let black_point = finite(self.black_point, 0.0).clamp(0.0, 0.6);
        let white_point = finite(self.white_point, 1.0).clamp((black_point + 0.05).min(0.95), 1.0);
        Tone {
            brightness: finite(self.brightness, 0.0).clamp(-1.0, 1.0),
            contrast: finite(self.contrast, 0.0).clamp(-0.95, 0.95),
            gamma: finite(self.gamma, 1.0).clamp(0.2, 5.0),
            auto_levels: self.auto_levels,
            mirror: self.mirror,
            flip_v: self.flip_v,
            turn: self.turn % 4,
            black_point,
            white_point,
            blur_px: finite(self.blur_px, 0.0).clamp(0.0, 5.0),
            sharpen: finite(self.sharpen, 0.0).clamp(0.0, 2.0),
        }
    }

    /// The same, turned `quarters` more quarter turns clockwise.
    pub fn turned(&self, quarters: u8) -> Tone {
        Tone {
            turn: (self.turn % 4 + quarters % 4) % 4,
            ..*self
        }
    }

    fn curve(&self, g: f32, lo: f32, hi: f32) -> f32 {
        let g = (g - lo) / (hi - lo).max(1e-3) + self.brightness;
        let k = (1.0 + self.contrast) / (1.0 - self.contrast);
        let g = ((g - 0.5) * k + 0.5).clamp(0.0, 1.0);
        g.powf(1.0 / self.gamma)
    }
}

/// Separable Gaussian blur over a grayscale buffer.
fn gaussian_blur(src: &[f32], w: usize, h: usize, sigma: f32) -> Vec<f32> {
    let radius = (sigma * 2.5).ceil().clamp(1.0, 12.0) as isize;
    let inv2s2 = 1.0 / (2.0 * sigma * sigma);
    let mut kernel = Vec::with_capacity((2 * radius + 1) as usize);
    let mut sum = 0.0f32;
    for d in -radius..=radius {
        let w = (-((d * d) as f32) * inv2s2).exp();
        kernel.push(w);
        sum += w;
    }
    for w in &mut kernel {
        *w /= sum;
    }
    let mut tmp = vec![0.0f32; w * h];
    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let mut acc = 0.0f32;
            for (k, &kw) in kernel.iter().enumerate() {
                let sx = (x as isize + k as isize - radius).clamp(0, w as isize - 1) as usize;
                acc += src[row + sx] * kw;
            }
            tmp[row + x] = acc;
        }
    }
    let mut out = vec![0.0f32; w * h];
    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let mut acc = 0.0f32;
            for (k, &kw) in kernel.iter().enumerate() {
                let sy = (y as isize + k as isize - radius).clamp(0, h as isize - 1) as usize;
                acc += tmp[sy * w + x] * kw;
            }
            out[row + x] = acc.clamp(0.0, 1.0);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 3 wide and 2 high: black, gray, white on top; white below.
    fn sample() -> Picture {
        Picture::from_gray(3, 2, vec![0.0, 0.5, 1.0, 1.0, 1.0, 1.0]).unwrap()
    }

    #[test]
    fn turns_and_mirrors_move_the_pixels() {
        let p = sample();
        let at = |p: &Picture, x: usize, y: usize| p.gray[y * p.width as usize + x];
        let quarter = p.toned(&Tone {
            turn: 1,
            ..Tone::default()
        });
        assert_eq!((quarter.width, quarter.height), (2, 3));
        // Turned clockwise, the top row runs down the right side.
        assert_eq!(at(&quarter, 1, 0), 0.0);
        assert_eq!(at(&quarter, 1, 2), 1.0);
        assert_eq!(at(&quarter, 0, 0), 1.0);
        let half = p.toned(&Tone {
            turn: 2,
            ..Tone::default()
        });
        assert_eq!(at(&half, 2, 1), 0.0);
        let back = p.toned(&Tone {
            turn: 3,
            ..Tone::default()
        });
        assert_eq!((back.width, back.height), (2, 3));
        assert_eq!(at(&back, 0, 2), 0.0);
        let mirrored = p.toned(&Tone {
            mirror: true,
            ..Tone::default()
        });
        assert_eq!(at(&mirrored, 2, 0), 0.0);
        assert_eq!(at(&mirrored, 0, 0), 1.0);
    }

    #[test]
    fn tone_lightens_darkens_and_stretches() {
        let p = Picture::from_gray(4, 2, vec![0.2, 0.4, 0.6, 0.8, 0.2, 0.4, 0.6, 0.8]).unwrap();
        let plain = p.toned(&Tone::default());
        assert!((plain.gray[1] - 0.4).abs() < 1e-6);
        let lighter = p.toned(&Tone {
            brightness: 0.1,
            ..Tone::default()
        });
        assert!((lighter.gray[1] - 0.5).abs() < 1e-5);
        let punchy = p.toned(&Tone {
            contrast: 0.5,
            ..Tone::default()
        });
        assert!(punchy.gray[0] < 0.2 && punchy.gray[3] > 0.8);
        let stretched = p.toned(&Tone {
            auto_levels: true,
            ..Tone::default()
        });
        assert!(stretched.gray[0] < 0.01 && stretched.gray[3] > 0.99);
        let bright_middle = p.toned(&Tone {
            gamma: 2.0,
            ..Tone::default()
        });
        assert!(bright_middle.gray[1] > 0.6);
    }

    #[test]
    fn pictures_read_from_files_with_transparency_as_white() {
        let mut png = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut png, 4, 2);
            encoder.set_color(png::ColorType::Rgba);
            let mut writer = encoder.write_header().unwrap();
            #[rustfmt::skip]
            let data = [
                0, 0, 0, 255,   255, 255, 255, 255,   0, 0, 0, 0,   128, 128, 128, 255,
                0, 0, 0, 255,   255, 255, 255, 255,   0, 0, 0, 0,   128, 128, 128, 255,
            ];
            writer.write_image_data(&data).unwrap();
        }
        let p = Picture::from_bytes(&png).unwrap();
        assert_eq!((p.width, p.height), (4, 2));
        assert!(p.gray[0] < 0.01);
        assert!(p.gray[1] > 0.99);
        assert!(p.gray[2] > 0.99, "transparent counts as white");
        assert!((p.gray[3] - 0.5).abs() < 0.02);
        let (size, bytes) = p.thumbnail(256);
        assert_eq!(size, [4, 2]);
        assert_eq!(bytes[0], 0);
        assert!(Picture::from_bytes(b"not a picture").is_err());
    }

    #[test]
    fn photos_stand_the_way_the_camera_says() {
        use image::ImageEncoder;
        // A JPEG 8 wide and 4 high, dark on the left, that its camera says
        // to turn a quarter clockwise (orientation 6).
        let pixels: Vec<u8> = (0..4)
            .flat_map(|_| (0..8).map(|x| if x < 4 { 0 } else { 255 }))
            .collect();
        #[rustfmt::skip]
        let exif = vec![
            b'M', b'M', 0, 42, 0, 0, 0, 8,
            0, 1,
            0x01, 0x12, 0, 3, 0, 0, 0, 1, 0, 6, 0, 0,
            0, 0, 0, 0,
        ];
        let mut jpeg = Vec::new();
        let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 95);
        encoder.set_exif_metadata(exif).unwrap();
        encoder
            .write_image(&pixels, 8, 4, image::ExtendedColorType::L8)
            .unwrap();
        let p = Picture::from_bytes(&jpeg).unwrap();
        assert_eq!((p.width, p.height), (4, 8), "turned upright");
        // Turned a quarter clockwise, the dark left side is now the top.
        assert!(p.at(0.5, 0.1) < 0.2 && p.at(0.5, 0.9) > 0.8);
    }
}
