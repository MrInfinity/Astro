//! A minimal 8-bit RGB canvas with anti-aliased strokes and bitmap text.

use astro_core::Image;
use astro_core::preview::Preview;

use crate::font;
use crate::{PublishError, Result};

/// An RGB colour.
pub type Rgb = [u8; 3];

/// Interleaved 8-bit sRGB raster.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Canvas {
    /// Width in pixels.
    pub width: usize,
    /// Height in pixels.
    pub height: usize,
    /// `width × height × 3` bytes, row-major.
    pub rgb: Vec<u8>,
}

impl Canvas {
    /// A canvas filled with `bg`.
    pub fn new(width: usize, height: usize, bg: Rgb) -> Self {
        let mut rgb = Vec::with_capacity(width * height * 3);
        for _ in 0..width * height {
            rgb.extend_from_slice(&bg);
        }
        Self { width, height, rgb }
    }

    /// Quantize a display-referred image (values in [0, 1], 1 or 3 channels) to 8-bit.
    pub fn from_image(img: &Image) -> Result<Self> {
        let c = img.channels();
        if c != 1 && c != 3 {
            return Err(PublishError::Invalid(format!("cannot render {c}-channel images")));
        }
        let n = img.plane_len();
        let mut rgb = vec![0u8; n * 3];
        for ch in 0..3 {
            let plane = img.plane(ch.min(c - 1));
            for (i, v) in plane.iter().enumerate() {
                rgb[i * 3 + ch] = to_u8(*v);
            }
        }
        Ok(Self { width: img.width(), height: img.height(), rgb })
    }

    /// Convert to a planar `[0, 1]` RGB image (for the PNG encoder in `astro-io`).
    pub fn to_image(&self) -> Image {
        let n = self.width * self.height;
        let mut data = vec![0f32; n * 3];
        for i in 0..n {
            for c in 0..3 {
                data[c * n + i] = f32::from(self.rgb[i * 3 + c]) / 255.0;
            }
        }
        Image::from_planar(self.width, self.height, 3, data).expect("consistent dimensions")
    }

    /// Encode as baseline JPEG.
    pub fn encode_jpeg(&self, quality: u8) -> Result<Vec<u8>> {
        let p = Preview { width: self.width, height: self.height, rgb: self.rgb.clone() };
        Ok(astro_io::export::encode_jpeg(&p, quality)?)
    }

    /// Encode as 8-bit PNG.
    pub fn encode_png(&self) -> Result<Vec<u8>> {
        Ok(astro_io::export::encode_png(&self.to_image(), astro_io::export::ExportDepth::U8)?)
    }

    /// The pixel at `(x, y)`.
    pub fn get(&self, x: usize, y: usize) -> Rgb {
        let i = (y * self.width + x) * 3;
        [self.rgb[i], self.rgb[i + 1], self.rgb[i + 2]]
    }

    /// Blend `color` over the pixel at `(x, y)` with coverage `alpha` in [0, 1].
    pub fn blend(&mut self, x: i64, y: i64, color: Rgb, alpha: f32) {
        if x < 0 || y < 0 || x >= self.width as i64 || y >= self.height as i64 || alpha <= 0.0 {
            return;
        }
        let a = alpha.min(1.0);
        let i = (y as usize * self.width + x as usize) * 3;
        for c in 0..3 {
            let d = f32::from(self.rgb[i + c]);
            self.rgb[i + c] = (d + (f32::from(color[c]) - d) * a).round() as u8;
        }
    }

    /// Fill an axis-aligned rectangle, blending with `alpha`.
    pub fn fill_rect(&mut self, x: i64, y: i64, w: i64, h: i64, color: Rgb, alpha: f32) {
        let (x0, y0) = (x.max(0), y.max(0));
        let (x1, y1) = ((x + w).min(self.width as i64), (y + h).min(self.height as i64));
        for yy in y0..y1 {
            for xx in x0..x1 {
                self.blend(xx, yy, color, alpha);
            }
        }
    }

    /// Anti-aliased line segment of the given stroke width.
    pub fn line(&mut self, a: (f64, f64), b: (f64, f64), width: f64, color: Rgb) {
        let half = (width / 2.0).max(0.5);
        let pad = half + 1.0;
        let x0 = (a.0.min(b.0) - pad).floor().max(0.0) as i64;
        let y0 = (a.1.min(b.1) - pad).floor().max(0.0) as i64;
        let x1 = (a.0.max(b.0) + pad).ceil().min(self.width as f64 - 1.0) as i64;
        let y1 = (a.1.max(b.1) + pad).ceil().min(self.height as f64 - 1.0) as i64;
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let len2 = dx * dx + dy * dy;
        for y in y0..=y1 {
            for x in x0..=x1 {
                let (px, py) = (x as f64, y as f64);
                let t = if len2 > 0.0 { (((px - a.0) * dx + (py - a.1) * dy) / len2).clamp(0.0, 1.0) } else { 0.0 };
                let (cx, cy) = (a.0 + t * dx, a.1 + t * dy);
                let d = ((px - cx).powi(2) + (py - cy).powi(2)).sqrt();
                let cov = (half + 0.5 - d).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend(x, y, color, cov as f32);
                }
            }
        }
    }

    /// Polyline through `points` (closed when `close` is set).
    pub fn polyline(&mut self, points: &[(f64, f64)], close: bool, width: f64, color: Rgb) {
        for w in points.windows(2) {
            self.line(w[0], w[1], width, color);
        }
        if close && points.len() > 2 {
            self.line(points[points.len() - 1], points[0], width, color);
        }
    }

    /// Draw `text` (sanitized to the bitmap font) with its top-left corner at `(x, y)`.
    pub fn text(&mut self, text: &str, x: i64, y: i64, scale: usize, color: Rgb) {
        let s = font::sanitize(text);
        font::for_each_pixel(&s, x, y, scale, |px, py| self.blend(px, py, color, 1.0));
    }

    /// Draw text with a dark drop shadow for legibility over an image.
    pub fn text_shadowed(&mut self, text: &str, x: i64, y: i64, scale: usize, color: Rgb) {
        let off = (scale as i64 / 2).max(1);
        self.text(text, x + off, y + off, scale, [0, 0, 0]);
        self.text(text, x, y, scale, color);
    }
}

fn to_u8(v: f32) -> u8 {
    if v.is_finite() { (v.clamp(0.0, 1.0) * 255.0).round() as u8 } else { 0 }
}

/// Points along an ellipse centred at `c` with semi-axes `rx`, `ry`, rotated by `angle_rad`
/// (from the +x axis towards +y, i.e. clockwise on screen).
pub fn ellipse_points(c: (f64, f64), rx: f64, ry: f64, angle_rad: f64) -> Vec<(f64, f64)> {
    let perimeter = std::f64::consts::PI * (3.0 * (rx + ry) - ((3.0 * rx + ry) * (rx + 3.0 * ry)).sqrt());
    let n = ((perimeter / 4.0).ceil() as usize).clamp(24, 720);
    let (s, co) = angle_rad.sin_cos();
    (0..n)
        .map(|i| {
            let t = i as f64 / n as f64 * std::f64::consts::TAU;
            let (ex, ey) = (rx * t.cos(), ry * t.sin());
            (c.0 + ex * co - ey * s, c.1 + ex * s + ey * co)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draws_lines_and_text() {
        let mut c = Canvas::new(64, 32, [0, 0, 0]);
        c.line((2.0, 2.0), (60.0, 2.0), 2.0, [255, 0, 0]);
        assert_eq!(c.get(30, 2), [255, 0, 0]);
        assert_eq!(c.get(30, 20), [0, 0, 0]);
        c.text("Hi", 4, 10, 2, [255, 255, 255]);
        let lit = c.rgb.chunks(3).filter(|p| p == &[255, 255, 255]).count();
        assert!(lit > 20);
        let pts = ellipse_points((32.0, 16.0), 10.0, 5.0, 0.0);
        assert!(pts.len() >= 24);
        assert!(pts.iter().all(|p| (p.0 - 32.0).abs() <= 10.0 + 1e-9 && (p.1 - 16.0).abs() <= 5.0 + 1e-9));
    }
}
