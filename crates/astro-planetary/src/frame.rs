//! Single-plane helpers: luminance, blur, interpolation, statistics.

use astro_core::{CfaPattern, Image};
use rayon::prelude::*;

/// A single `f32` plane.
#[derive(Clone, Debug, PartialEq)]
pub struct Plane {
    pub width: usize,
    pub height: usize,
    pub data: Vec<f32>,
}

impl Plane {
    pub fn new(width: usize, height: usize) -> Self {
        Self { width, height, data: vec![0.0; width * height] }
    }

    pub fn from_image_channel(img: &Image, c: usize) -> Self {
        Self { width: img.width(), height: img.height(), data: img.plane(c).to_vec() }
    }

    #[inline]
    pub fn at(&self, x: usize, y: usize) -> f32 {
        self.data[y * self.width + x]
    }

    /// Clamp-to-edge read.
    #[inline]
    pub fn at_clamped(&self, x: isize, y: isize) -> f32 {
        let x = x.clamp(0, self.width as isize - 1) as usize;
        let y = y.clamp(0, self.height as isize - 1) as usize;
        self.data[y * self.width + x]
    }

    /// Catmull-Rom bicubic sample at `(x, y)` (pixel centres at integers). `None` outside.
    #[inline]
    pub fn sample_bicubic(&self, x: f32, y: f32) -> Option<f32> {
        if !(x >= 0.0 && y >= 0.0 && x <= (self.width - 1) as f32 && y <= (self.height - 1) as f32) {
            return None;
        }
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let (xi, yi) = (x0 as isize, y0 as isize);
        let wx = cubic_weights(fx);
        let wy = cubic_weights(fy);
        let mut acc = 0.0;
        for (j, wyj) in wy.iter().enumerate() {
            let yy = yi - 1 + j as isize;
            let mut row = 0.0;
            for (i, wxi) in wx.iter().enumerate() {
                row += wxi * self.at_clamped(xi - 1 + i as isize, yy);
            }
            acc += wyj * row;
        }
        Some(acc)
    }

    /// Bilinear sample, clamped at the edges.
    #[inline]
    pub fn sample_bilinear(&self, x: f32, y: f32) -> f32 {
        let x = x.clamp(0.0, (self.width - 1) as f32);
        let y = y.clamp(0.0, (self.height - 1) as f32);
        let (x0, y0) = (x.floor() as usize, y.floor() as usize);
        let (x1, y1) = ((x0 + 1).min(self.width - 1), (y0 + 1).min(self.height - 1));
        let (fx, fy) = (x - x0 as f32, y - y0 as f32);
        let a = self.at(x0, y0) * (1.0 - fx) + self.at(x1, y0) * fx;
        let b = self.at(x0, y1) * (1.0 - fx) + self.at(x1, y1) * fx;
        a * (1.0 - fy) + b * fy
    }

    /// 2×2 block average.
    pub fn bin2(&self) -> Plane {
        let (w, h) = (self.width / 2, self.height / 2);
        let mut out = Plane::new(w.max(1), h.max(1));
        for y in 0..h {
            for x in 0..w {
                let s = self.at(2 * x, 2 * y)
                    + self.at(2 * x + 1, 2 * y)
                    + self.at(2 * x, 2 * y + 1)
                    + self.at(2 * x + 1, 2 * y + 1);
                out.data[y * w + x] = s * 0.25;
            }
        }
        out
    }

    /// Mean of finite values.
    pub fn mean(&self) -> f32 {
        let s: f64 = self.data.iter().filter(|v| v.is_finite()).map(|&v| f64::from(v)).sum();
        (s / self.data.len().max(1) as f64) as f32
    }
}

/// Catmull-Rom weights for the 4 taps around a fractional offset `t ∈ [0, 1)`.
#[inline]
fn cubic_weights(t: f32) -> [f32; 4] {
    let t2 = t * t;
    let t3 = t2 * t;
    [-0.5 * t3 + t2 - 0.5 * t, 1.5 * t3 - 2.5 * t2 + 1.0, -1.5 * t3 + 2.0 * t2 + 0.5 * t, 0.5 * t3 - 0.5 * t2]
}

/// Full-resolution luminance: channel mean for colour, a 2×2 box filter for a Bayer mosaic
/// (every 2×2 window holds one R, two G and one B, so the result has no CFA pattern), the
/// plane itself for mono.
pub fn luma(img: &Image, cfa: Option<CfaPattern>) -> Plane {
    let (w, h) = (img.width(), img.height());
    if img.channels() >= 3 {
        let (r, g, b) = (img.plane(0), img.plane(1), img.plane(2));
        let data = (0..w * h).map(|i| (r[i] + g[i] + b[i]) / 3.0).collect();
        return Plane { width: w, height: h, data };
    }
    let p = img.plane(0);
    if cfa.is_none() || w < 2 || h < 2 {
        return Plane { width: w, height: h, data: p.to_vec() };
    }
    let mut out = vec![0f32; w * h];
    out.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        let y1 = if y + 1 < h { y + 1 } else { y - 1 };
        for (x, o) in row.iter_mut().enumerate() {
            let x1 = if x + 1 < w { x + 1 } else { x - 1 };
            *o = 0.25 * (p[y * w + x] + p[y * w + x1] + p[y1 * w + x] + p[y1 * w + x1]);
        }
    });
    Plane { width: w, height: h, data: out }
}

/// Separable Gaussian blur (clamp-to-edge). `sigma ≤ 0` returns a copy.
pub fn gaussian_blur(p: &Plane, sigma: f32) -> Plane {
    if sigma <= 0.0 {
        return p.clone();
    }
    let r = (3.0 * sigma).ceil() as isize;
    let k: Vec<f32> = (-r..=r).map(|i| (-(i * i) as f32 / (2.0 * sigma * sigma)).exp()).collect();
    let s: f32 = k.iter().sum();
    let k: Vec<f32> = k.iter().map(|v| v / s).collect();
    let (w, h) = (p.width, p.height);
    let mut tmp = vec![0f32; w * h];
    tmp.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        for (x, o) in row.iter_mut().enumerate() {
            let mut acc = 0.0;
            for (i, kv) in k.iter().enumerate() {
                acc += kv * p.at_clamped(x as isize + i as isize - r, y as isize);
            }
            *o = acc;
        }
    });
    let t = Plane { width: w, height: h, data: tmp };
    let mut out = vec![0f32; w * h];
    out.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        for (x, o) in row.iter_mut().enumerate() {
            let mut acc = 0.0;
            for (i, kv) in k.iter().enumerate() {
                acc += kv * t.at_clamped(x as isize, y as isize + i as isize - r);
            }
            *o = acc;
        }
    });
    Plane { width: w, height: h, data: out }
}

/// Value at quantile `q ∈ [0, 1]` of a subsample (at most ~200k values) of finite samples.
pub fn quantile(v: &[f32], q: f64) -> f32 {
    let step = (v.len() / 200_000).max(1);
    let mut s: Vec<f32> = v.iter().step_by(step).copied().filter(|x| x.is_finite()).collect();
    if s.is_empty() {
        return 0.0;
    }
    let k = ((s.len() - 1) as f64 * q.clamp(0.0, 1.0)).round() as usize;
    let (_, m, _) = s.select_nth_unstable_by(k, f32::total_cmp);
    *m
}

/// Background level and a "signal" threshold: `bg + frac·(p99.5 − bg)` with `bg` the
/// 5th percentile.
pub fn object_threshold(p: &Plane, frac: f32) -> (f32, f32) {
    let bg = quantile(&p.data, 0.05);
    let hi = quantile(&p.data, 0.995);
    (bg, bg + frac * (hi - bg))
}

/// Intensity-weighted centroid of the pixels above `thresh` (weights `v − thresh`).
pub fn centroid(p: &Plane, thresh: f32) -> Option<(f64, f64)> {
    let (mut sw, mut sx, mut sy) = (0f64, 0f64, 0f64);
    for y in 0..p.height {
        for x in 0..p.width {
            let v = p.at(x, y) - thresh;
            if v > 0.0 {
                let v = f64::from(v);
                sw += v;
                sx += v * x as f64;
                sy += v * y as f64;
            }
        }
    }
    (sw > 0.0).then(|| (sx / sw, sy / sw))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bicubic_reproduces_linear_ramp() {
        let mut p = Plane::new(8, 8);
        for y in 0..8 {
            for x in 0..8 {
                p.data[y * 8 + x] = 2.0 * x as f32 + 3.0 * y as f32;
            }
        }
        let v = p.sample_bicubic(3.25, 4.5).unwrap();
        assert!((v - (6.5 + 13.5)).abs() < 1e-4);
        assert!(p.sample_bicubic(-0.5, 1.0).is_none());
        assert!((p.sample_bilinear(3.25, 4.5) - 20.0).abs() < 1e-4);
    }

    #[test]
    fn blur_keeps_mean_and_bayer_luma_is_flat() {
        let mut p = Plane::new(16, 16);
        p.data[8 * 16 + 8] = 1.0;
        let b = gaussian_blur(&p, 1.5);
        assert!((b.data.iter().sum::<f32>() - 1.0).abs() < 1e-3);
        // A uniform grey seen through an RGGB filter with R=0.2, G=0.6, B=1.0.
        let cfa = CfaPattern::Rggb;
        let data = (0..64).map(|i| [0.2, 0.6, 1.0][cfa.channel_at(i % 8, i / 8)]).collect();
        let img = Image::from_planar(8, 8, 1, data).unwrap();
        let l = luma(&img, Some(cfa));
        assert!(l.data.iter().all(|v| (v - 0.6).abs() < 1e-6));
    }

    #[test]
    fn centroid_of_blob() {
        let mut p = Plane::new(20, 20);
        for y in 0..20 {
            for x in 0..20 {
                let d2 = (x as f32 - 12.0).powi(2) + (y as f32 - 7.0).powi(2);
                p.data[y * 20 + x] = (-d2 / 8.0).exp();
            }
        }
        let (cx, cy) = centroid(&p, 0.05).unwrap();
        assert!((cx - 12.0).abs() < 1e-3 && (cy - 7.0).abs() < 1e-3);
    }
}
