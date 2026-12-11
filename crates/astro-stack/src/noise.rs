//! Per-frame statistics used for normalization and weighting.
//!
//! Noise is measured on the first scale of the à trous (starlet) wavelet transform with a B3
//! spline kernel, with iterative 3σ clipping so stars and nebulae do not bias it. For white
//! Gaussian noise the first-scale coefficients have σ₁ = 0.889·σ (Starck & Murtagh 1998,
//! PASP 110, 193; Starck, Murtagh & Fadili 2010, §6).

use astro_core::Image;
use astro_core::stats::{MAD_TO_SIGMA, median_in_place};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

/// σ of white noise on the first B3-spline à trous scale, relative to the image σ.
const B3_SCALE1_NOISE: f64 = 0.889;

/// Location, scale and noise for each channel of one frame.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FrameStats {
    /// Median (ignores NaN).
    pub location: Vec<f64>,
    /// Robust dispersion: MAD × 1.4826.
    pub scale: Vec<f64>,
    /// Wavelet noise σ.
    pub noise: Vec<f64>,
}

impl FrameStats {
    pub fn compute(image: &Image) -> Self {
        let (w, h) = (image.width(), image.height());
        let per: Vec<(f64, f64, f64)> = image
            .planes()
            .collect::<Vec<_>>()
            .par_iter()
            .map(|p| {
                let (loc, scale) = location_scale(p);
                (loc, scale, wavelet_noise(p, w, h))
            })
            .collect();
        Self {
            location: per.iter().map(|v| v.0).collect(),
            scale: per.iter().map(|v| v.1).collect(),
            noise: per.iter().map(|v| v.2).collect(),
        }
    }
}

/// Median and MAD-σ of the finite samples, on a subsample of at most ~1M values.
pub fn location_scale(plane: &[f32]) -> (f64, f64) {
    let step = (plane.len() / 1_000_000).max(1);
    let mut v: Vec<f32> = plane.iter().step_by(step).copied().filter(|x| x.is_finite()).collect();
    if v.is_empty() {
        return (0.0, 0.0);
    }
    let med = median_in_place(&mut v);
    for x in &mut v {
        *x = (*x - med).abs();
    }
    let mad = median_in_place(&mut v);
    (f64::from(med), f64::from(mad) * MAD_TO_SIGMA)
}

/// Gaussian noise σ of a plane from its first wavelet scale (NaN treated as missing).
pub fn wavelet_noise(plane: &[f32], w: usize, h: usize) -> f64 {
    if w < 5 || h < 5 {
        return 0.0;
    }
    let k = [1.0f32 / 16.0, 4.0 / 16.0, 6.0 / 16.0, 4.0 / 16.0, 1.0 / 16.0];
    let clean = |v: f32| if v.is_finite() { v } else { 0.0 };
    let mut tmp = vec![0f32; w * h];
    tmp.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        let src = &plane[y * w..(y + 1) * w];
        for (x, o) in row.iter_mut().enumerate() {
            *o = (0..5).map(|j| k[j] * clean(src[(x + j).clamp(2, w + 1) - 2])).sum();
        }
    });
    // Collect first-scale coefficients away from the border and from missing data.
    let coeffs: Vec<f32> = (2..h - 2)
        .into_par_iter()
        .flat_map_iter(|y| {
            let tmp = &tmp;
            (2..w - 2).filter_map(move |x| {
                let v = plane[y * w + x];
                if !v.is_finite() {
                    return None;
                }
                let s: f32 = (0..5).map(|j| k[j] * tmp[(y + j - 2) * w + x]).sum();
                Some(v - s)
            })
        })
        .collect();
    if coeffs.is_empty() {
        return 0.0;
    }
    // Iterative 3σ clipping around zero mean (Starck & Murtagh's k-sigma noise estimate).
    let mut sigma = {
        let mut a: Vec<f32> = coeffs.iter().step_by((coeffs.len() / 500_000).max(1)).map(|c| c.abs()).collect();
        f64::from(median_in_place(&mut a)) * MAD_TO_SIGMA
    };
    for _ in 0..10 {
        if sigma <= 0.0 {
            break;
        }
        let lim = 3.0 * sigma;
        let (n, ss) = coeffs
            .par_iter()
            .filter(|c| f64::from(c.abs()) <= lim)
            .fold(|| (0usize, 0f64), |(n, s), &c| (n + 1, s + f64::from(c) * f64::from(c)))
            .reduce(|| (0, 0.0), |a, b| (a.0 + b.0, a.1 + b.1));
        if n < 10 {
            break;
        }
        let next = (ss / n as f64).sqrt();
        // A clipped Gaussian at 3σ has 0.9733 of the full variance: undo that bias.
        let next = next / 0.986_6;
        if (next - sigma).abs() <= 1e-4 * sigma {
            sigma = next;
            break;
        }
        sigma = next;
    }
    sigma / B3_SCALE1_NOISE
}

#[cfg(test)]
mod tests {
    use super::*;
    use astro_core::rng::Rng;

    #[test]
    fn wavelet_noise_recovers_sigma_under_structure() {
        let (w, h) = (300, 200);
        let mut rng = Rng::new(3);
        let plane: Vec<f32> = (0..w * h)
            .map(|i| {
                let (x, y) = ((i % w) as f64, (i / w) as f64);
                // Smooth structure that a plain stddev would count as noise.
                let s = 0.2 + 0.1 * (x / 40.0).sin() * (y / 30.0).cos();
                (s + 0.01 * rng.gaussian()) as f32
            })
            .collect();
        let sigma = wavelet_noise(&plane, w, h);
        assert!((sigma - 0.01).abs() < 0.0005, "{sigma}");
        let (loc, scale) = location_scale(&plane);
        assert!((loc - 0.2).abs() < 0.01 && scale > 0.05);
    }
}
