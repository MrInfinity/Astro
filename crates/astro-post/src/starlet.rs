//! Isotropic undecimated wavelet transform ("starlet", à trous algorithm with the B3-spline
//! scaling function) and multiscale noise reduction.
//!
//! Starck, Murtagh & Fadili 2010, *Sparse Image and Signal Processing*, CUP, §3.5; Starck &
//! Murtagh 2006, *Astronomical Image and Data Analysis*, 2nd ed., §2.3 and §6.2.
//!
//! With `h = [1, 4, 6, 4, 1]/16` and `c₀ = image`, scale `j` smooths with `h` dilated by
//! `2^j` holes: `c_{j+1} = h_j ∗ c_j`, `w_{j+1} = c_j − c_{j+1}`. The image is exactly
//! `c_J + Σ w_j`. For Gaussian white noise of σ the noise in layer `j` is `σ·σ_j` with the
//! B3 coefficients [`B3_NOISE_SIGMA`]; σ itself is estimated from layer 1 as
//! `1.4826·MAD(w₁)/σ₁` (MAD of the finest scale is dominated by noise, not by structure).
//! Noise reduction thresholds each layer at `k_j·σ·σ_j` (soft or hard), blended per layer
//! with an `amount`, and an optional mask blends the result with the original.

use astro_core::Image;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::util::{blend_with_mask, fill_non_finite, restore_nan, robust_location_scale, separable_into};
use crate::{Result, invalid};

/// B3-spline smoothing kernel.
pub const B3_KERNEL: [f32; 5] = [1.0 / 16.0, 4.0 / 16.0, 6.0 / 16.0, 4.0 / 16.0, 1.0 / 16.0];

/// Standard deviation of unit white noise in starlet layers 1…7 (B3 spline, 2-D).
pub const B3_NOISE_SIGMA: [f64; 7] = [0.889, 0.200, 0.086, 0.041, 0.020, 0.010, 0.005];

/// Noise factor of layer `j` (0-based); beyond the tabulated layers it halves per scale.
pub fn layer_noise_factor(j: usize) -> f64 {
    if j < B3_NOISE_SIGMA.len() { B3_NOISE_SIGMA[j] } else { B3_NOISE_SIGMA[6] * 0.5f64.powi((j - 6) as i32) }
}

/// A starlet decomposition of one plane.
#[derive(Clone, Debug)]
pub struct Starlet {
    pub width: usize,
    pub height: usize,
    /// Detail layers `w₁ … w_J` (finest first).
    pub layers: Vec<Vec<f32>>,
    /// Smooth residual `c_J`.
    pub residual: Vec<f32>,
}

/// Forward transform with `n_layers` detail layers. Non-finite input samples must have been
/// replaced beforehand.
pub fn starlet_forward(plane: &[f32], width: usize, height: usize, n_layers: usize) -> Starlet {
    let n = width * height;
    let mut c = plane.to_vec();
    let mut next = vec![0f32; n];
    let mut tmp = vec![0f32; n];
    let mut layers = Vec::with_capacity(n_layers);
    for j in 0..n_layers {
        separable_into(&c, width, height, &B3_KERNEL, 1 << j, &mut tmp, &mut next);
        let w: Vec<f32> = c.par_iter().zip(next.par_iter()).map(|(a, b)| a - b).collect();
        layers.push(w);
        std::mem::swap(&mut c, &mut next);
    }
    Starlet { width, height, layers, residual: c }
}

impl Starlet {
    /// Inverse transform: `c_J + Σ w_j`.
    pub fn reconstruct(&self) -> Vec<f32> {
        let mut out = self.residual.clone();
        for w in &self.layers {
            out.par_iter_mut().zip(w.par_iter()).for_each(|(o, v)| *o += v);
        }
        out
    }
}

/// Parameters of `denoise.starlet@1`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StarletDenoiseParams {
    /// Number of detail layers (1–10).
    pub layers: usize,
    /// k of the k-σ threshold per layer (the last value repeats).
    pub thresholds: Vec<f64>,
    /// Noise-reduction amount per layer in [0, 1] (the last value repeats).
    pub amounts: Vec<f64>,
    /// Soft (shrink) instead of hard (keep-or-kill) thresholding.
    pub soft: bool,
    /// Noise σ of the image; estimated per channel from layer 1 when absent.
    pub noise_sigma: Option<f64>,
}

impl Default for StarletDenoiseParams {
    fn default() -> Self {
        Self { layers: 4, thresholds: vec![3.0, 2.5, 2.0, 1.5], amounts: vec![1.0], soft: true, noise_sigma: None }
    }
}

fn per_layer(v: &[f64], j: usize, default: f64) -> f64 {
    v.get(j).or(v.last()).copied().unwrap_or(default)
}

/// Estimate the per-pixel Gaussian noise σ of a plane from its first starlet layer.
pub fn estimate_noise(plane: &[f32], width: usize, height: usize) -> f64 {
    let mut p = plane.to_vec();
    fill_non_finite(&mut p);
    let mut tmp = vec![0f32; p.len()];
    let mut c1 = vec![0f32; p.len()];
    separable_into(&p, width, height, &B3_KERNEL, 1, &mut tmp, &mut c1);
    let w1: Vec<f32> = p.iter().zip(&c1).map(|(a, b)| a - b).collect();
    f64::from(robust_location_scale(&w1).1) / B3_NOISE_SIGMA[0]
}

/// Denoise one plane in place (non-finite samples preserved).
fn denoise_plane(plane: &mut [f32], width: usize, height: usize, p: &StarletDenoiseParams) {
    let bad = fill_non_finite(plane);
    let n = plane.len();
    let mut c = plane.to_vec();
    let mut next = vec![0f32; n];
    let mut tmp = vec![0f32; n];
    let mut out = vec![0f32; n];
    let mut sigma = p.noise_sigma.unwrap_or(f64::NAN);
    for j in 0..p.layers {
        separable_into(&c, width, height, &B3_KERNEL, 1 << j, &mut tmp, &mut next);
        // w_j into tmp.
        tmp.par_iter_mut().zip(c.par_iter().zip(next.par_iter())).for_each(|(w, (a, b))| *w = a - b);
        if j == 0 && sigma.is_nan() {
            sigma = f64::from(robust_location_scale(&tmp).1) / B3_NOISE_SIGMA[0];
        }
        let t = (per_layer(&p.thresholds, j, 3.0) * sigma * layer_noise_factor(j)) as f32;
        let a = per_layer(&p.amounts, j, 1.0).clamp(0.0, 1.0) as f32;
        let soft = p.soft;
        out.par_iter_mut().zip(tmp.par_iter()).for_each(|(o, &w)| {
            let th = if w.abs() <= t {
                0.0
            } else if soft {
                w - t.copysign(w)
            } else {
                w
            };
            *o += w + a * (th - w);
        });
        std::mem::swap(&mut c, &mut next);
    }
    plane.par_iter_mut().zip(out.par_iter().zip(c.par_iter())).for_each(|(v, (o, r))| *v = o + r);
    restore_nan(plane, &bad);
}

/// Starlet k-σ noise reduction; with a `mask`, `result = img·(1 − m) + nr·m`.
pub fn denoise(img: &Image, p: &StarletDenoiseParams, mask: Option<&Image>) -> Result<Image> {
    let op = "denoise.starlet@1";
    if !(1..=10).contains(&p.layers) {
        return Err(invalid(op, "layers must be 1..=10"));
    }
    if p.thresholds.iter().any(|k| !(*k >= 0.0)) || p.amounts.iter().any(|a| !(0.0..=1.0).contains(a)) {
        return Err(invalid(op, "thresholds must be ≥ 0 and amounts in [0, 1]"));
    }
    if p.noise_sigma.is_some_and(|s| !(s >= 0.0)) {
        return Err(invalid(op, "noise_sigma must be ≥ 0"));
    }
    let (w, h) = (img.width(), img.height());
    let mut out = img.clone();
    for c in 0..img.channels() {
        denoise_plane(out.plane_mut(c), w, h, p);
    }
    if let Some(m) = mask {
        blend_with_mask(img, &mut out, m)?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use astro_core::rng::Rng;

    fn clean_scene(w: usize, h: usize) -> Vec<f32> {
        let mut v = vec![0.1f32; w * h];
        let mut rng = Rng::new(9);
        // Soft blobs (nebula) and point sources (stars).
        let mut blobs: Vec<(f64, f64, f64, f64)> = Vec::new();
        for i in 0..72 {
            let (x, y) = (rng.range(0.0, w as f64), rng.range(0.0, h as f64));
            blobs.push(if i < 12 {
                (x, y, rng.range(6.0, 25.0), rng.range(0.02, 0.1))
            } else {
                (x, y, 1.3, rng.range(0.05, 0.6))
            });
        }
        for (i, p) in v.iter_mut().enumerate() {
            let (x, y) = ((i % w) as f64, (i / w) as f64);
            for &(bx, by, s, a) in &blobs {
                let r2 = (x - bx).powi(2) + (y - by).powi(2);
                if r2 < 25.0 * s * s {
                    *p += (a * (-r2 / (2.0 * s * s)).exp()) as f32;
                }
            }
        }
        v
    }

    fn psnr(a: &[f32], b: &[f32]) -> f64 {
        let mse = a.iter().zip(b).map(|(x, y)| f64::from(x - y).powi(2)).sum::<f64>() / a.len() as f64;
        10.0 * (1.0 / mse).log10()
    }

    #[test]
    fn exact_reconstruction() {
        let (w, h) = (97, 64);
        let mut rng = Rng::new(1);
        let p: Vec<f32> = (0..w * h).map(|_| rng.uniform() as f32).collect();
        let s = starlet_forward(&p, w, h, 6);
        assert_eq!(s.layers.len(), 6);
        let r = s.reconstruct();
        for (a, b) in p.iter().zip(&r) {
            assert!((a - b).abs() < 1e-5);
        }
        // No thresholding ⇒ identity.
        let img = Image::from_planar(w, h, 1, p.clone()).unwrap();
        let id = denoise(&img, &StarletDenoiseParams { amounts: vec![0.0], ..Default::default() }, None).unwrap();
        for (a, b) in p.iter().zip(id.data()) {
            assert!((a - b).abs() < 1e-5);
        }
    }

    #[test]
    fn noise_factors_match_simulation() {
        let (w, h) = (256, 256);
        let mut rng = Rng::new(2);
        let p: Vec<f32> = (0..w * h).map(|_| rng.gaussian() as f32).collect();
        let s = starlet_forward(&p, w, h, 3);
        for (j, layer) in s.layers.iter().enumerate() {
            let sd = (layer.iter().map(|v| f64::from(*v).powi(2)).sum::<f64>() / layer.len() as f64).sqrt();
            assert!((sd / B3_NOISE_SIGMA[j] - 1.0).abs() < 0.08, "layer {j}: {sd}");
        }
        assert!((estimate_noise(&p, w, h) - 1.0).abs() < 0.03);
    }

    #[test]
    fn denoising_improves_psnr_and_respects_mask() {
        let (w, h) = (256, 192);
        let clean = clean_scene(w, h);
        let mut rng = Rng::new(3);
        let mut noisy = clean.clone();
        noisy.iter_mut().for_each(|v| *v += (0.01 * rng.gaussian()) as f32);
        noisy[5] = f32::NAN;
        let img = Image::from_planar(w, h, 1, noisy.clone()).unwrap();
        let out = denoise(&img, &StarletDenoiseParams::default(), None).unwrap();
        assert!(out.data()[5].is_nan());
        let mask_nan = |v: &[f32]| -> Vec<f32> { v.iter().map(|x| if x.is_nan() { 0.1 } else { *x }).collect() };
        let before = psnr(&mask_nan(&noisy), &clean);
        let after = psnr(&mask_nan(out.data()), &clean);
        assert!(after > before + 3.0, "PSNR {before:.1} → {after:.1} dB");
        // Zero mask: untouched.
        let zero = Image::new(w, h, 1);
        let masked = denoise(&img, &StarletDenoiseParams::default(), Some(&zero)).unwrap();
        assert_eq!(masked.data()[100..200], img.data()[100..200]);
    }
}
