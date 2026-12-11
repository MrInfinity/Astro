//! High-quality downscaling: separable Lanczos-3 or area (box) resampling, optionally in
//! linear light.

use astro_core::Image;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

/// Resampling kernel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResampleFilter {
    /// Lanczos windowed sinc, a = 3 (sharp; output is clamped to [0, 1]).
    #[default]
    Lanczos3,
    /// Area averaging (box filter scaled to the reduction factor; never rings).
    Area,
}

impl ResampleFilter {
    fn support(self) -> f64 {
        match self {
            Self::Lanczos3 => 3.0,
            Self::Area => 0.5,
        }
    }

    fn weight(self, x: f64) -> f64 {
        match self {
            Self::Lanczos3 => {
                let x = x.abs();
                if x < 1e-12 {
                    1.0
                } else if x >= 3.0 {
                    0.0
                } else {
                    let px = std::f64::consts::PI * x;
                    3.0 * px.sin() * (px / 3.0).sin() / (px * px)
                }
            }
            Self::Area => {
                // Box of unit width with fractional coverage at the edges handled by sampling
                // at pixel centres; a tiny epsilon keeps exact halves symmetric.
                if x.abs() <= 0.5 + 1e-9 { 1.0 } else { 0.0 }
            }
        }
    }
}

/// Output size that fits `long_edge` on the longer side, keeping the aspect ratio and never
/// upscaling.
pub fn fit_long_edge(width: usize, height: usize, long_edge: usize) -> (usize, usize) {
    let long = width.max(height);
    if long <= long_edge || long == 0 {
        return (width, height);
    }
    let s = long_edge as f64 / long as f64;
    let w = ((width as f64 * s).round() as usize).clamp(1, long_edge);
    let h = ((height as f64 * s).round() as usize).clamp(1, long_edge);
    (w, h)
}

/// One output sample: first source index and its weights.
struct Taps {
    start: usize,
    weights: Vec<f32>,
}

fn taps(src: usize, dst: usize, filter: ResampleFilter) -> Vec<Taps> {
    let ratio = src as f64 / dst as f64;
    let scale = ratio.max(1.0);
    let support = filter.support() * scale;
    (0..dst)
        .map(|i| {
            let center = (i as f64 + 0.5) * ratio - 0.5;
            let lo = ((center - support).floor() as i64 + 1).max(0) as usize;
            let hi = ((center + support).ceil() as i64).min(src as i64 - 1).max(lo as i64) as usize;
            let mut w: Vec<f64> = (lo..=hi).map(|j| filter.weight((j as f64 - center) / scale)).collect();
            let sum: f64 = w.iter().sum();
            if sum.abs() < 1e-12 {
                // Degenerate (can only happen for Area with odd alignments): nearest sample.
                w.iter_mut().for_each(|v| *v = 0.0);
                let nearest = (center.round().max(0.0) as usize).clamp(lo, hi);
                w[nearest - lo] = 1.0;
            } else {
                w.iter_mut().for_each(|v| *v /= sum);
            }
            Taps { start: lo, weights: w.into_iter().map(|v| v as f32).collect() }
        })
        .collect()
}

fn srgb_to_linear(v: f32) -> f32 {
    let v = v.clamp(0.0, 1.0);
    if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
}

fn linear_to_srgb(v: f32) -> f32 {
    let v = v.clamp(0.0, 1.0);
    if v <= 0.003_130_8 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 }
}

/// Resample `img` to exactly `width × height`. When `linear_light` is set the (sRGB-encoded,
/// display-referred) samples are linearized before filtering and re-encoded afterwards, which
/// keeps small bright stars from dimming. Output is clamped to [0, 1].
pub fn resize(img: &Image, width: usize, height: usize, filter: ResampleFilter, linear_light: bool) -> Image {
    let (sw, sh) = (img.width(), img.height());
    let (width, height) = (width.max(1), height.max(1));
    let xt = taps(sw, width, filter);
    let yt = taps(sh, height, filter);
    let mut out = Image::new(width, height, img.channels());
    for c in 0..img.channels() {
        let src: Vec<f32> = if linear_light {
            img.plane(c).par_iter().map(|&v| srgb_to_linear(if v.is_finite() { v } else { 0.0 })).collect()
        } else {
            img.plane(c).iter().map(|&v| if v.is_finite() { v } else { 0.0 }).collect()
        };
        // Horizontal pass: sh rows × width.
        let mut tmp = vec![0f32; sh * width];
        tmp.par_chunks_mut(width).enumerate().for_each(|(y, row)| {
            let s = &src[y * sw..(y + 1) * sw];
            for (o, t) in row.iter_mut().zip(&xt) {
                *o = t.weights.iter().enumerate().map(|(k, w)| w * s[t.start + k]).sum();
            }
        });
        // Vertical pass.
        out.plane_mut(c).par_chunks_mut(width).enumerate().for_each(|(y, row)| {
            let t = &yt[y];
            for (x, o) in row.iter_mut().enumerate() {
                let v: f32 = t.weights.iter().enumerate().map(|(k, w)| w * tmp[(t.start + k) * width + x]).sum();
                *o = if linear_light { linear_to_srgb(v) } else { v.clamp(0.0, 1.0) };
            }
        });
    }
    out
}

/// Downscale so the long edge is at most `long_edge` (returns a copy when already small enough).
pub fn resize_long_edge(img: &Image, long_edge: usize, filter: ResampleFilter, linear_light: bool) -> Image {
    let (w, h) = fit_long_edge(img.width(), img.height(), long_edge);
    if (w, h) == (img.width(), img.height()) {
        return img.clone();
    }
    resize(img, w, h, filter, linear_light)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_sizes() {
        assert_eq!(fit_long_edge(6000, 4000, 2048), (2048, 1365));
        assert_eq!(fit_long_edge(4000, 6000, 4096), (2731, 4096));
        assert_eq!(fit_long_edge(1000, 800, 2048), (1000, 800));
        assert_eq!(fit_long_edge(5000, 1, 100), (100, 1));
    }

    #[test]
    fn resize_preserves_flat_fields_and_sizes() {
        let img = Image::from_planar(300, 200, 3, vec![0.5; 300 * 200 * 3]).unwrap();
        for f in [ResampleFilter::Lanczos3, ResampleFilter::Area] {
            for lin in [false, true] {
                let r = resize_long_edge(&img, 128, f, lin);
                assert_eq!((r.width(), r.height(), r.channels()), (128, 85, 3));
                assert!(r.data().iter().all(|v| (v - 0.5).abs() < 1e-3), "{f:?} {lin}");
            }
        }
        // Never upscales.
        let same = resize_long_edge(&img, 4096, ResampleFilter::Lanczos3, true);
        assert_eq!((same.width(), same.height()), (300, 200));
    }

    #[test]
    fn area_downscale_averages() {
        // A 4×1 image [0, 1, 0, 1] halves to [0.5, 0.5].
        let img = Image::from_planar(4, 1, 1, vec![0.0, 1.0, 0.0, 1.0]).unwrap();
        let r = resize(&img, 2, 1, ResampleFilter::Area, false);
        assert!(r.data().iter().all(|v| (v - 0.5).abs() < 1e-6), "{:?}", r.data());
    }
}
