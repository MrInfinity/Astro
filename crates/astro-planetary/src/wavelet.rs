//! Registax-style wavelet sharpening on the à trous ("starlet") transform.
//!
//! The image is decomposed with the B3-spline starlet (`astro_post::starlet`, Starck, Murtagh &
//! Fadili 2010, §3.5): `I = c_J + Σ w_j`. Each detail layer is soft-thresholded at
//! `k_j·σ·σ_j` (σ the image noise estimated from layer 1, σ_j the B3 noise factor of layer j)
//! to keep noise out, then multiplied by its gain: `I' = c_J + Σ g_j · shrink(w_j)`. A gain of
//! 1 leaves a layer untouched; Registax's slider values (e.g. 1.8 for the finest layer) are gains
//! in this sense. Layer `j` holds structure around `2^j` pixels.

use astro_core::Image;
use astro_post::starlet::{estimate_noise, layer_noise_factor, starlet_forward};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::{PlanetaryError, Result};

/// Parameters of wavelet sharpening (also usable as a recipe node's params).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WaveletParams {
    /// Gain per layer, finest first (1 = unchanged). The number of entries is the number of
    /// layers (1–8).
    pub gains: Vec<f32>,
    /// Denoise threshold `k` per layer in noise σ (0 = off; the last value repeats).
    pub denoise: Vec<f32>,
}

impl Default for WaveletParams {
    fn default() -> Self {
        Self { gains: vec![1.8, 1.4, 1.1, 1.0, 1.0, 1.0], denoise: vec![1.0, 0.5, 0.0] }
    }
}

impl WaveletParams {
    /// No sharpening.
    pub fn identity() -> Self {
        Self { gains: vec![1.0], denoise: vec![0.0] }
    }

    /// Parse a comma-separated gain list such as `"1.8,1.4,1.1,1,1,1"`.
    pub fn parse_gains(s: &str) -> Result<Vec<f32>> {
        s.split(',')
            .map(|t| {
                t.trim()
                    .parse::<f32>()
                    .ok()
                    .filter(|v| v.is_finite() && (0.0..=20.0).contains(v))
                    .ok_or_else(|| PlanetaryError::Invalid(format!("invalid wavelet gain {t:?} (0–20)")))
            })
            .collect()
    }

    pub fn validate(&self) -> Result<()> {
        if self.gains.is_empty() || self.gains.len() > 8 {
            return Err(PlanetaryError::Invalid("wavelet sharpening takes 1–8 layer gains".into()));
        }
        if self.gains.iter().any(|g| !g.is_finite() || !(0.0..=20.0).contains(g)) {
            return Err(PlanetaryError::Invalid("wavelet gains must be in 0–20".into()));
        }
        if self.denoise.iter().any(|k| !k.is_finite() || !(0.0..=10.0).contains(k)) {
            return Err(PlanetaryError::Invalid("wavelet denoise thresholds must be in 0–10".into()));
        }
        Ok(())
    }

    pub fn is_identity(&self) -> bool {
        self.gains.iter().all(|&g| g == 1.0) && self.denoise.iter().all(|&k| k == 0.0)
    }
}

/// Sharpen one plane (non-finite samples are left as they are).
pub fn sharpen_plane(plane: &[f32], width: usize, height: usize, p: &WaveletParams) -> Vec<f32> {
    let bad: Vec<usize> = plane.iter().enumerate().filter(|(_, v)| !v.is_finite()).map(|(i, _)| i).collect();
    let mut src = plane.to_vec();
    if !bad.is_empty() {
        let fill = {
            let finite: Vec<f32> = plane.iter().copied().filter(|v| v.is_finite()).collect();
            if finite.is_empty() { 0.0 } else { finite.iter().sum::<f32>() / finite.len() as f32 }
        };
        for &i in &bad {
            src[i] = fill;
        }
    }
    let layers = p.gains.len();
    let sigma = if p.denoise.iter().any(|&k| k > 0.0) { estimate_noise(&src, width, height) } else { 0.0 };
    let s = starlet_forward(&src, width, height, layers);
    let mut out = s.residual;
    for (j, w) in s.layers.iter().enumerate() {
        let g = p.gains[j];
        let k = p.denoise.get(j).or(p.denoise.last()).copied().unwrap_or(0.0);
        let t = (f64::from(k) * sigma * layer_noise_factor(j)) as f32;
        out.par_iter_mut().zip(w.par_iter()).for_each(|(o, &v)| {
            let shrunk = if v.abs() <= t { 0.0 } else { v - t.copysign(v) };
            *o += g * shrunk;
        });
    }
    for &i in &bad {
        out[i] = plane[i];
    }
    out
}

/// Sharpen every channel of an image.
pub fn sharpen(img: &Image, p: &WaveletParams) -> Result<Image> {
    p.validate()?;
    let (w, h) = (img.width(), img.height());
    if w < 8 || h < 8 {
        return Err(PlanetaryError::Invalid("image too small to sharpen".into()));
    }
    let mut data = Vec::with_capacity(img.data().len());
    for c in 0..img.channels() {
        data.extend(sharpen_plane(img.plane(c), w, h, p));
    }
    Image::from_planar(w, h, img.channels(), data).map_err(|e| PlanetaryError::Invalid(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_image() -> Image {
        let (w, h) = (64, 48);
        let data = (0..w * h)
            .map(|i| {
                let (x, y) = ((i % w) as f32, (i / w) as f32);
                0.5 + 0.2 * (x * 0.3).sin() * (y * 0.2).cos()
                    + if (x as usize / 8 + y as usize / 8).is_multiple_of(2) { 0.1 } else { 0.0 }
            })
            .collect();
        Image::from_planar(w, h, 1, data).unwrap()
    }

    #[test]
    fn identity_reconstructs_and_gain_boosts_detail() {
        let img = test_image();
        let same = sharpen(&img, &WaveletParams { gains: vec![1.0; 5], denoise: vec![0.0] }).unwrap();
        for (a, b) in same.data().iter().zip(img.data()) {
            assert!((a - b).abs() < 1e-4);
        }
        let sharp = sharpen(&img, &WaveletParams { gains: vec![2.0, 1.5], denoise: vec![0.0] }).unwrap();
        let energy = |im: &Image| {
            let p = im.plane(0);
            (1..p.len()).map(|i| (p[i] - p[i - 1]).powi(2)).sum::<f32>()
        };
        assert!(energy(&sharp) > 1.5 * energy(&img));
        // Mean level is preserved.
        let mean = |im: &Image| im.data().iter().sum::<f32>() / im.data().len() as f32;
        assert!((mean(&sharp) - mean(&img)).abs() < 1e-3);
    }

    #[test]
    fn parse_and_validate() {
        assert_eq!(WaveletParams::parse_gains("1.8, 1.4,1").unwrap(), vec![1.8, 1.4, 1.0]);
        assert!(WaveletParams::parse_gains("1.8,x").is_err());
        assert!(WaveletParams::parse_gains("-1").is_err());
        assert!(sharpen(&test_image(), &WaveletParams { gains: vec![], denoise: vec![] }).is_err());
        assert!(WaveletParams::identity().is_identity());
    }

    #[test]
    fn denoise_reduces_noise_on_flat_field() {
        let mut rng = astro_core::rng::Rng::new(3);
        let data: Vec<f32> = (0..64 * 64).map(|_| 0.5 + 0.01 * rng.gaussian() as f32).collect();
        let img = Image::from_planar(64, 64, 1, data).unwrap();
        let p = WaveletParams { gains: vec![1.0, 1.0], denoise: vec![3.0] };
        let out = sharpen(&img, &p).unwrap();
        let sd = |v: &[f32]| {
            let m = v.iter().sum::<f32>() / v.len() as f32;
            (v.iter().map(|x| (x - m).powi(2)).sum::<f32>() / v.len() as f32).sqrt()
        };
        assert!(sd(out.data()) < 0.7 * sd(img.data()));
    }
}
