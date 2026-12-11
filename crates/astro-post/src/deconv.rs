//! Richardson–Lucy deconvolution.
//!
//! The multiplicative EM update for Poisson data (Richardson 1972, JOSA 62, 55; Lucy 1974,
//! AJ 79, 745):
//!
//! ```text
//! o_{k+1} = o_k · Pᵀ ∗ ( i / (P ∗ o_k) )
//! ```
//!
//! optionally regularized by total variation (Dey et al. 2006, *Microsc. Res. Tech.* 69, 260):
//!
//! ```text
//! o_{k+1} = o_k / (1 − λ·div(∇o_k / |∇o_k|)) · Pᵀ ∗ ( i / (P ∗ o_k) )
//! ```
//!
//! which suppresses noise amplification in flat regions (λ ≈ 0.002 is typical).
//!
//! **PSF.** Gaussian (separable convolution) or Moffat (`(1 + r²/α²)^−β`, direct 2-D
//! convolution with a kernel truncated at 10⁻³ of the peak), pixel-integrated by 3×3
//! super-sampling. Both are symmetric, so `Pᵀ = P`. When no FWHM is given it is measured as
//! the median FWHM of stars detected by `astro_stars`.
//!
//! **Deringing.** Ringing appears as dark halos around stars, i.e. values below anything in
//! the original neighbourhood. After every iteration each pixel is clamped from below to the
//! local minimum of the input within `dering_radius` (≈ FWHM) — a local-support constraint in
//! the spirit of the deringing used by PixInsight and Siril. Optionally a star mask blends the
//! original back over the stars (`star_protection`).
//!
//! The update is positive-definite, so data are shifted to be strictly positive first and the
//! shift is removed afterwards. NaN pixels are filled for the iterations and restored.

use astro_core::Image;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::util::{
    convolve2d_into, fill_non_finite, luminance, min_filter, restore_nan, robust_location_scale, separable_into,
};
use crate::{PostError, Result, invalid};

/// PSF family.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PsfKind {
    #[default]
    Gaussian,
    Moffat,
}

/// What is deconvolved.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DeconvTarget {
    /// Rec. 709 luminance; channels are scaled by the luminance ratio (colour preserved).
    #[default]
    Luminance,
    /// Every channel independently.
    Channels,
}

/// Parameters of `deconvolve.rl@1`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DeconvParams {
    pub psf: PsfKind,
    /// PSF FWHM in pixels; measured from the stars when absent.
    pub fwhm: Option<f64>,
    /// Moffat β.
    pub beta: f64,
    /// Number of RL iterations.
    pub iterations: usize,
    /// Total-variation weight λ (0 disables).
    pub regularization: f64,
    /// Clamp each pixel from below to the local minimum of the input.
    pub deringing: bool,
    /// Radius of the deringing neighbourhood (px); defaults to the FWHM.
    pub dering_radius: Option<f64>,
    /// Blend the original back inside a star mask by this amount (0 = off).
    pub star_protection: f32,
    pub target: DeconvTarget,
}

impl Default for DeconvParams {
    fn default() -> Self {
        Self {
            psf: PsfKind::Gaussian,
            fwhm: None,
            beta: 4.0,
            iterations: 20,
            regularization: 0.002,
            deringing: true,
            dering_radius: None,
            star_protection: 0.0,
            target: DeconvTarget::Luminance,
        }
    }
}

/// A normalized, symmetric PSF.
#[derive(Clone, Debug)]
pub enum Psf {
    /// Separable: 1-D taps applied along x then y.
    Separable(Vec<f32>),
    /// Square `(2r+1)²` kernel, row-major.
    Kernel2d { kernel: Vec<f32>, radius: usize },
}

/// Pixel-integrated Gaussian PSF of the given FWHM.
pub fn gaussian_psf(fwhm: f64) -> Psf {
    Psf::Separable(crate::util::gaussian_kernel(fwhm / astro_stars::FWHM_PER_SIGMA))
}

/// Pixel-integrated Moffat PSF `(1 + r²/α²)^−β` with the given FWHM, truncated at 10⁻³ of
/// the peak (at most 30 px radius).
pub fn moffat_psf(fwhm: f64, beta: f64) -> Psf {
    let alpha = fwhm / (2.0 * (2f64.powf(1.0 / beta) - 1.0).sqrt());
    let radius = ((alpha * (1e3f64.powf(1.0 / beta) - 1.0).sqrt()).ceil() as usize).clamp(1, 30);
    let k = 2 * radius + 1;
    let mut kernel = vec![0f32; k * k];
    let mut sum = 0.0f64;
    for y in 0..k {
        for x in 0..k {
            let mut acc = 0.0;
            for sy in 0..3 {
                for sx in 0..3 {
                    let dx = x as f64 - radius as f64 + (sx as f64 - 1.0) / 3.0;
                    let dy = y as f64 - radius as f64 + (sy as f64 - 1.0) / 3.0;
                    acc += (1.0 + (dx * dx + dy * dy) / (alpha * alpha)).powf(-beta);
                }
            }
            kernel[y * k + x] = acc as f32;
            sum += acc;
        }
    }
    kernel.iter_mut().for_each(|v| *v = (f64::from(*v) / sum) as f32);
    Psf::Kernel2d { kernel, radius }
}

/// Reusable convolution scratch.
struct Convolver<'a> {
    psf: &'a Psf,
    w: usize,
    h: usize,
    tmp: Vec<f32>,
    pad: Vec<f32>,
}

impl Convolver<'_> {
    fn apply(&mut self, src: &[f32], dst: &mut [f32]) {
        match self.psf {
            Psf::Separable(k) => separable_into(src, self.w, self.h, k, 1, &mut self.tmp, dst),
            Psf::Kernel2d { kernel, radius } => {
                convolve2d_into(src, self.w, self.h, kernel, *radius, &mut self.pad, dst)
            }
        }
    }
}

/// Total-variation divergence term `div(∇o/|∇o|)` (forward gradient, backward divergence).
fn tv_divergence(o: &[f32], w: usize, h: usize, eps: f32, nx: &mut [f32], ny: &mut [f32], div: &mut [f32]) {
    nx.par_chunks_mut(w).zip(ny.par_chunks_mut(w)).enumerate().for_each(|(y, (rx, ry))| {
        let row = &o[y * w..(y + 1) * w];
        let below = if y + 1 < h { &o[(y + 1) * w..(y + 2) * w] } else { row };
        for x in 0..w {
            let gx = if x + 1 < w { row[x + 1] - row[x] } else { 0.0 };
            let gy = below[x] - row[x];
            let n = (gx * gx + gy * gy + eps * eps).sqrt();
            rx[x] = gx / n;
            ry[x] = gy / n;
        }
    });
    let (nx, ny) = (&*nx, &*ny);
    div.par_chunks_mut(w).enumerate().for_each(|(y, d)| {
        for (x, dv) in d.iter_mut().enumerate() {
            let i = y * w + x;
            let dxv = nx[i] - if x > 0 { nx[i - 1] } else { 0.0 };
            let dyv = ny[i] - if y > 0 { ny[i - w] } else { 0.0 };
            *dv = dxv + dyv;
        }
    });
}

/// Richardson–Lucy on one plane. `observed` must be finite. `lower` (same size) is an
/// optional per-pixel lower bound applied after every iteration (in the same units).
pub fn richardson_lucy_plane(
    observed: &[f32],
    w: usize,
    h: usize,
    psf: &Psf,
    iterations: usize,
    tv_lambda: f64,
    lower: Option<&[f32]>,
) -> Vec<f32> {
    let n = w * h;
    // Shift to strictly positive values.
    let min = observed.par_iter().copied().reduce(|| f32::INFINITY, f32::min);
    let (_, sigma) = robust_location_scale(observed);
    let floor = (sigma.max(1e-6) * 0.1).max(1e-6);
    let shift = floor - min.min(0.0);
    let obs: Vec<f32> = observed.par_iter().map(|v| v + shift).collect();
    let lower: Option<Vec<f32>> = lower.map(|l| l.par_iter().map(|v| v + shift).collect());
    let mut o = obs.clone();
    let mut conv = Convolver { psf, w, h, tmp: vec![0f32; n], pad: Vec::new() };
    let mut est = vec![0f32; n];
    let mut corr = vec![0f32; n];
    let (mut nx, mut ny, mut div) = (vec![0f32; n], vec![0f32; n], vec![0f32; n]);
    let lambda = tv_lambda as f32;
    let eps = sigma.max(1e-6);
    for _ in 0..iterations {
        conv.apply(&o, &mut est);
        est.par_iter_mut().zip(obs.par_iter()).for_each(|(e, i)| *e = i / e.max(1e-12));
        conv.apply(&est, &mut corr);
        if lambda > 0.0 {
            tv_divergence(&o, w, h, eps, &mut nx, &mut ny, &mut div);
            o.par_iter_mut().zip(corr.par_iter().zip(div.par_iter())).for_each(|(v, (c, d))| {
                *v *= c / (1.0 - lambda * d).max(0.1);
            });
        } else {
            o.par_iter_mut().zip(corr.par_iter()).for_each(|(v, c)| *v *= c);
        }
        if let Some(l) = &lower {
            o.par_iter_mut().zip(l.par_iter()).for_each(|(v, l)| *v = v.max(*l));
        }
    }
    o.par_iter_mut().for_each(|v| *v -= shift);
    o
}

/// Result of [`richardson_lucy`].
#[derive(Clone, Debug)]
pub struct DeconvOutput {
    pub image: Image,
    /// FWHM used (px), given or measured.
    pub fwhm: f64,
}

/// Measure the median stellar FWHM of an image (px).
pub fn measure_fwhm(img: &Image) -> Result<f64> {
    let d = astro_stars::detect(img, None, &astro_stars::DetectOptions::default());
    if d.stars.len() < 3 || !(d.quality.fwhm > 0.0) {
        return Err(PostError::Numerical(format!(
            "cannot estimate the PSF: {} stars detected; give `fwhm` explicitly",
            d.stars.len()
        )));
    }
    Ok(d.quality.fwhm)
}

/// Richardson–Lucy deconvolution of an image.
pub fn richardson_lucy(img: &Image, p: &DeconvParams) -> Result<DeconvOutput> {
    let op = "deconvolve.rl@1";
    if p.iterations > 500 {
        return Err(invalid(op, "iterations must be ≤ 500"));
    }
    if !(p.regularization >= 0.0 && p.regularization < 0.1) {
        return Err(invalid(op, "regularization must be in [0, 0.1)"));
    }
    if !(p.beta > 1.0 && p.beta <= 20.0) {
        return Err(invalid(op, "beta must be in (1, 20]"));
    }
    if !(0.0..=1.0).contains(&p.star_protection) {
        return Err(invalid(op, "star_protection must be in [0, 1]"));
    }
    let fwhm = match p.fwhm {
        Some(f) if f > 0.0 && f <= 50.0 => f,
        Some(_) => return Err(invalid(op, "fwhm must be in (0, 50]")),
        None => measure_fwhm(img)?,
    };
    let psf = match p.psf {
        PsfKind::Gaussian => gaussian_psf(fwhm),
        PsfKind::Moffat => moffat_psf(fwhm, p.beta),
    };
    let (w, h) = (img.width(), img.height());
    let radius = p.dering_radius.unwrap_or(fwhm).max(0.0).round() as usize;
    let run = |plane: &[f32]| -> Vec<f32> {
        let mut obs = plane.to_vec();
        let bad = fill_non_finite(&mut obs);
        let lower = p.deringing.then(|| min_filter(&obs, w, h, radius.max(1)));
        let mut out = richardson_lucy_plane(&obs, w, h, &psf, p.iterations, p.regularization, lower.as_deref());
        restore_nan(&mut out, &bad);
        out
    };
    let mut out = img.clone();
    match (p.target, img.channels()) {
        (DeconvTarget::Luminance, nc) if nc > 1 => {
            let lum = luminance(img);
            let dl = run(&lum);
            for c in 0..nc {
                out.plane_mut(c).par_iter_mut().enumerate().for_each(|(i, v)| {
                    let (l0, l1) = (lum[i], dl[i]);
                    if !v.is_finite() || !l1.is_finite() {
                        return;
                    }
                    *v = if l0 > 1e-6 { *v * (l1 / l0) } else { *v + (l1 - l0) };
                });
            }
        }
        _ => {
            for c in 0..img.channels() {
                let r = run(img.plane(c));
                out.plane_mut(c).copy_from_slice(&r);
            }
        }
    }
    if p.star_protection > 0.0 {
        let mask = crate::masks::star_mask(img, &crate::masks::StarMaskParams::default())?;
        let a = p.star_protection;
        for c in 0..img.channels() {
            let orig = img.plane(c);
            let m = mask.plane(0);
            out.plane_mut(c).par_iter_mut().enumerate().for_each(|(i, v)| {
                let k = a * m[i];
                *v = *v * (1.0 - k) + orig[i] * k;
            });
        }
    }
    Ok(DeconvOutput { image: out, fwhm })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use astro_core::rng::Rng;

    /// Star field rendered with Gaussian PSF of `fwhm` on a flat background, plus noise.
    pub(crate) fn star_field(w: usize, h: usize, fwhm: f64, noise: f64, seed: u64) -> (Image, Vec<(f64, f64, f32)>) {
        let mut rng = Rng::new(seed);
        let s2 = 2.0 * (fwhm / astro_stars::FWHM_PER_SIGMA).powi(2);
        let mut stars: Vec<(f64, f64, f32)> = Vec::new();
        for _ in 0..2000 {
            let (x, y) = (rng.range(20.0, w as f64 - 20.0), rng.range(20.0, h as f64 - 20.0));
            if stars.len() < 60 && stars.iter().all(|s| (s.0 - x).hypot(s.1 - y) > 30.0) {
                stars.push((x, y, rng.range(0.05, 0.5) as f32));
            }
        }
        let mut data = vec![0.05f32; w * h];
        for (i, v) in data.iter_mut().enumerate() {
            let (x, y) = ((i % w) as f64, (i / w) as f64);
            for &(sx, sy, a) in &stars {
                let r2 = (x - sx).powi(2) + (y - sy).powi(2);
                if r2 < 400.0 {
                    *v += a * (-r2 / s2).exp() as f32;
                }
            }
            *v += (noise * rng.gaussian()) as f32;
        }
        (Image::from_planar(w, h, 1, data).unwrap(), stars)
    }

    #[test]
    fn rl_sharpens_without_ringing() {
        let (w, h) = (320, 256);
        // Intrinsic FWHM 2.5 px blurred by a 4 px Gaussian ⇒ observed √(2.5² + 4²) ≈ 4.7 px.
        let (img, stars) = star_field(w, h, (2.5f64.powi(2) + 16.0).sqrt(), 0.0005, 4);
        let before = measure_fwhm(&img).unwrap();
        let p = DeconvParams { fwhm: Some(4.0), iterations: 40, ..Default::default() };
        let out = richardson_lucy(&img, &p).unwrap();
        let after = measure_fwhm(&out.image).unwrap();
        assert!(after < 0.8 * before, "FWHM {before:.2} → {after:.2}");
        // Ringing: azimuthal profile around each star must not dip below background by > 1 % of peak.
        let bg = 0.05f32;
        for &(sx, sy, _) in &stars {
            let peak = (-2..=2)
                .flat_map(|dy| (-2..=2).map(move |dx| (dx, dy)))
                .map(|(dx, dy)| out.image.get((sx.round() as i64 + dx) as usize, (sy.round() as i64 + dy) as usize, 0))
                .fold(f32::MIN, f32::max)
                - bg;
            let mut ring = [(0.0f32, 0usize); 16];
            for dy in -15i64..=15 {
                for dx in -15i64..=15 {
                    let (x, y) = (sx.round() as i64 + dx, sy.round() as i64 + dy);
                    let r = ((x as f64 - sx).powi(2) + (y as f64 - sy).powi(2)).sqrt() as usize;
                    if (2..16).contains(&r) {
                        ring[r].0 += out.image.get(x as usize, y as usize, 0) - bg;
                        ring[r].1 += 1;
                    }
                }
            }
            for (r, (s, n)) in ring.iter().enumerate().skip(2) {
                let m = s / *n as f32;
                assert!(m > -0.01 * peak, "ring at r={r} around ({sx:.0},{sy:.0}): {m} vs peak {peak}");
            }
        }
    }

    #[test]
    fn moffat_kernel_and_identity_iterations() {
        let Psf::Kernel2d { kernel, radius } = moffat_psf(3.0, 4.0) else { panic!() };
        assert!((kernel.iter().sum::<f32>() - 1.0).abs() < 1e-5);
        let k = 2 * radius + 1;
        // Half maximum at ~1.5 px from the centre.
        let c = kernel[radius * k + radius];
        let at = |d: usize| kernel[radius * k + radius + d];
        assert!(at(1) > 0.5 * c && at(2) < 0.5 * c);
        // A flat image is a fixed point of RL.
        let flat = vec![0.2f32; 40 * 30];
        let out = richardson_lucy_plane(&flat, 40, 30, &moffat_psf(3.0, 4.0), 5, 0.002, None);
        assert!(out.iter().all(|v| (v - 0.2).abs() < 1e-4));
    }

    #[test]
    fn rgb_luminance_mode_keeps_colour_and_nan() {
        let (mono, _) = star_field(128, 96, 4.0, 0.0002, 8);
        let mut data = Vec::new();
        for k in [1.0f32, 0.8, 0.6] {
            data.extend(mono.data().iter().map(|v| v * k));
        }
        let mut rgb = Image::from_planar(128, 96, 3, data).unwrap();
        rgb.set(3, 3, 1, f32::NAN);
        let out =
            richardson_lucy(&rgb, &DeconvParams { fwhm: Some(3.0), iterations: 10, ..Default::default() }).unwrap();
        assert!(out.image.get(3, 3, 1).is_nan());
        let i = 50 * 128 + 60;
        let (r, b) = (out.image.plane(0)[i], out.image.plane(2)[i]);
        assert!((b / r - 0.6).abs() < 1e-3);
    }
}
