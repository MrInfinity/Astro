//! Per-frame sharpness for lucky imaging.
//!
//! The frame's luminance is blurred lightly (σ ≈ 1 px, so pixel noise does not dominate) and the
//! energy of its Laplacian (or of its gradient) is averaged over the object: the pixels brighter
//! than `bg + 0.15·(p99.5 − bg)` inside the optional region of interest. Dividing by the squared
//! mean brightness of the same pixels makes the score insensitive to transparency changes
//! (thin cloud dims a frame but does not blur it). Turbulence spreads the point-spread function
//! and removes high spatial frequencies, so sharper frames score higher (the variance of the
//! Laplacian as a focus measure: Pech-Pacheco et al. 2000, ICPR).

use serde::{Deserialize, Serialize};

use crate::frame::{Plane, gaussian_blur, object_threshold};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QualityMetric {
    /// Mean squared Laplacian.
    #[default]
    Laplacian,
    /// Mean squared gradient magnitude (Tenengrad-like).
    Gradient,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct QualityOptions {
    pub metric: QualityMetric,
    /// Gaussian σ (pixels) applied before measuring.
    pub blur_sigma: f32,
    /// Region `[x, y, width, height]` in frame pixels; the whole frame when absent.
    pub roi: Option<[usize; 4]>,
}

impl Default for QualityOptions {
    fn default() -> Self {
        Self { metric: QualityMetric::Laplacian, blur_sigma: 1.0, roi: None }
    }
}

/// The clamped ROI as `(x0, y0, x1, y1)`.
pub fn roi_bounds(roi: Option<[usize; 4]>, w: usize, h: usize) -> (usize, usize, usize, usize) {
    match roi {
        Some([x, y, rw, rh]) if x < w && y < h && rw >= 4 && rh >= 4 => (x, y, (x + rw).min(w), (y + rh).min(h)),
        _ => (0, 0, w, h),
    }
}

#[inline]
fn energy(p: &Plane, x: usize, y: usize, metric: QualityMetric) -> f64 {
    let (xi, yi) = (x as isize, y as isize);
    let c = p.at_clamped(xi, yi);
    let (l, r) = (p.at_clamped(xi - 1, yi), p.at_clamped(xi + 1, yi));
    let (u, d) = (p.at_clamped(xi, yi - 1), p.at_clamped(xi, yi + 1));
    match metric {
        QualityMetric::Laplacian => f64::from(l + r + u + d - 4.0 * c).powi(2),
        QualityMetric::Gradient => f64::from(r - l).powi(2) / 4.0 + f64::from(d - u).powi(2) / 4.0,
    }
}

/// Sharpness score of a luminance frame (higher is sharper).
pub fn frame_quality(luma: &Plane, opts: &QualityOptions) -> f64 {
    let b = gaussian_blur(luma, opts.blur_sigma);
    let (x0, y0, x1, y1) = roi_bounds(opts.roi, b.width, b.height);
    let (_, thresh) = object_threshold(&b, 0.15);
    let (mut e, mut s, mut n) = (0f64, 0f64, 0usize);
    for y in y0.max(1)..y1.min(b.height - 1) {
        for x in x0.max(1)..x1.min(b.width - 1) {
            let v = b.at(x, y);
            if v > thresh {
                e += energy(&b, x, y, opts.metric);
                s += f64::from(v);
                n += 1;
            }
        }
    }
    if n < 16 {
        return 0.0;
    }
    let mean = s / n as f64;
    if mean <= 0.0 { 0.0 } else { (e / n as f64) / (mean * mean) }
}

/// Sharpness of a square patch of an already blurred plane, centred at `(cx, cy)`.
pub fn patch_quality(blurred: &Plane, cx: f32, cy: f32, size: usize, metric: QualityMetric) -> f64 {
    let half = (size / 2) as isize;
    let (cx, cy) = (cx.round() as isize, cy.round() as isize);
    let (mut e, mut s, mut n) = (0f64, 0f64, 0usize);
    for y in (cy - half).max(1)..(cy + half).min(blurred.height as isize - 1) {
        for x in (cx - half).max(1)..(cx + half).min(blurred.width as isize - 1) {
            e += energy(blurred, x as usize, y as usize, metric);
            s += f64::from(blurred.at(x as usize, y as usize));
            n += 1;
        }
    }
    if n == 0 || s <= 0.0 {
        return 0.0;
    }
    let mean = s / n as f64;
    (e / n as f64) / (mean * mean)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn disc(blur: f32, gain: f32) -> Plane {
        let mut p = Plane::new(64, 64);
        for y in 0..64 {
            for x in 0..64 {
                let r = ((x as f32 - 32.0).powi(2) + (y as f32 - 32.0).powi(2)).sqrt();
                let band = if r < 20.0 { 0.6 + 0.3 * ((y as f32) * 0.9).sin() } else { 0.02 };
                p.data[y * 64 + x] = band * gain;
            }
        }
        gaussian_blur(&p, blur)
    }

    #[test]
    fn sharper_scores_higher_and_brightness_does_not_matter() {
        let o = QualityOptions::default();
        let sharp = frame_quality(&disc(0.5, 1.0), &o);
        let soft = frame_quality(&disc(2.0, 1.0), &o);
        let dim = frame_quality(&disc(0.5, 0.4), &o);
        assert!(sharp > 2.0 * soft, "{sharp} vs {soft}");
        assert!((dim / sharp - 1.0).abs() < 0.01);
        let g = QualityOptions { metric: QualityMetric::Gradient, ..o };
        assert!(frame_quality(&disc(0.5, 1.0), &g) > frame_quality(&disc(2.0, 1.0), &g));
        assert_eq!(frame_quality(&Plane::new(64, 64), &QualityOptions::default()), 0.0);
    }
}
