//! Masks: luminance range masks, star masks and mask algebra.
//!
//! Masks are single-channel images in `[0, 1]` (1 = fully affected) and always finite. A
//! mask attached to a recipe node blends `input·(1 − m) + output·m`.

use astro_core::Image;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::starlet::{layer_noise_factor, starlet_forward};
use crate::util::{fill_non_finite, gaussian_blur, luminance, robust_location_scale};
use crate::{PostError, Result, invalid};

#[inline]
fn smoothstep(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn mono(w: usize, h: usize, data: Vec<f32>) -> Image {
    Image::from_planar(w, h, 1, data).expect("plane sized from the image")
}

/// Parameters of `mask.luminance@1`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LuminanceMaskParams {
    /// Lower end of the selected luminance range.
    pub low: f32,
    /// Upper end of the selected luminance range.
    pub high: f32,
    /// Width of the smooth transition outside `[low, high]`.
    pub fuzziness: f32,
    /// Gaussian blur σ (px) applied to the mask.
    pub blur: f64,
    pub invert: bool,
}

impl Default for LuminanceMaskParams {
    fn default() -> Self {
        Self { low: 0.0, high: 1.0, fuzziness: 0.05, blur: 0.0, invert: false }
    }
}

/// Range mask on the (Rec. 709) luminance: 1 inside `[low, high]`, smooth-step ramps of
/// width `fuzziness` outside, optional blur and inversion.
pub fn luminance_mask(img: &Image, p: &LuminanceMaskParams) -> Result<Image> {
    let op = "mask.luminance@1";
    if !(p.low <= p.high) || !(p.fuzziness >= 0.0) || !(p.blur >= 0.0) {
        return Err(invalid(op, "need low ≤ high, fuzziness ≥ 0, blur ≥ 0"));
    }
    let lum = luminance(img);
    let f = p.fuzziness;
    let mut m: Vec<f32> = lum
        .par_iter()
        .map(|&l| {
            if !l.is_finite() {
                0.0
            } else if l < p.low {
                if f > 0.0 { smoothstep(1.0 - (p.low - l) / f) } else { 0.0 }
            } else if l > p.high {
                if f > 0.0 { smoothstep(1.0 - (l - p.high) / f) } else { 0.0 }
            } else {
                1.0
            }
        })
        .collect();
    if p.blur > 0.0 {
        m = gaussian_blur(&m, img.width(), img.height(), p.blur);
    }
    if p.invert {
        m.par_iter_mut().for_each(|v| *v = 1.0 - *v);
    }
    m.par_iter_mut().for_each(|v| *v = v.clamp(0.0, 1.0));
    Ok(mono(img.width(), img.height(), m))
}

/// How a star mask is built.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StarMaskMode {
    /// Soft discs around detected stars.
    #[default]
    Stars,
    /// Significant positive small-scale starlet structure.
    Starlet,
}

/// Parameters of `mask.stars@1`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StarMaskParams {
    pub mode: StarMaskMode,
    /// Disc radius in units of the star's FWHM.
    pub scale: f64,
    /// Fraction of the radius used for the soft edge.
    pub softness: f64,
    /// Minimum disc radius (px).
    pub min_radius: f64,
    /// Radius growth per decade of flux above the median star (halos of bright stars).
    pub flux_growth: f64,
    /// Detection threshold (σ) for `stars` mode.
    pub detection_sigma: f64,
    /// Starlet layers summed in `starlet` mode.
    pub layers: usize,
    /// k-σ significance threshold in `starlet` mode.
    pub threshold: f64,
    /// Final Gaussian blur σ (px).
    pub blur: f64,
}

impl Default for StarMaskParams {
    fn default() -> Self {
        Self {
            mode: StarMaskMode::Stars,
            scale: 1.5,
            softness: 0.5,
            min_radius: 2.0,
            flux_growth: 0.5,
            detection_sigma: 5.0,
            layers: 2,
            threshold: 3.0,
            blur: 0.0,
        }
    }
}

/// Star mask (one channel, `[0, 1]`).
pub fn star_mask(img: &Image, p: &StarMaskParams) -> Result<Image> {
    let op = "mask.stars@1";
    if !(p.scale > 0.0) || !(0.0..=1.0).contains(&p.softness) || !(p.min_radius >= 0.0) || !(p.blur >= 0.0) {
        return Err(invalid(op, "need scale > 0, softness in [0, 1], min_radius ≥ 0, blur ≥ 0"));
    }
    if !(1..=8).contains(&p.layers) || !(p.threshold > 0.0) || !(p.detection_sigma > 0.0) {
        return Err(invalid(op, "need layers in 1..=8 and positive thresholds"));
    }
    let (w, h) = (img.width(), img.height());
    let mut m = vec![0f32; w * h];
    match p.mode {
        StarMaskMode::Stars => {
            let opts = astro_stars::DetectOptions { sigma: p.detection_sigma, ..Default::default() };
            let stars = astro_stars::detect(img, None, &opts).stars;
            let mut fl: Vec<f32> = stars.iter().map(|s| s.flux as f32).collect();
            let med = f64::from(astro_core::stats::median_in_place(&mut fl)).max(1e-12);
            // Paint rows in parallel: each row checks the stars whose discs reach it.
            let discs: Vec<(f64, f64, f64)> = stars
                .iter()
                .map(|s| {
                    let grow = (1.0 + p.flux_growth * (s.flux.max(1e-12) / med).log10()).max(0.5);
                    (s.x, s.y, (p.scale * s.fwhm * grow).max(p.min_radius))
                })
                .collect();
            m.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
                let yf = y as f64;
                for &(sx, sy, r) in discs.iter().filter(|d| (d.1 - yf).abs() <= d.2) {
                    let inner = r * (1.0 - p.softness);
                    let x0 = (sx - r).floor().max(0.0) as usize;
                    let x1 = ((sx + r).ceil() as usize + 1).min(w);
                    for (x, v) in row.iter_mut().enumerate().take(x1).skip(x0) {
                        let d = (x as f64 - sx).hypot(yf - sy);
                        let val = if d <= inner {
                            1.0
                        } else if d < r {
                            smoothstep(((r - d) / (r - inner).max(1e-9)) as f32)
                        } else {
                            0.0
                        };
                        *v = v.max(val);
                    }
                }
            });
        }
        StarMaskMode::Starlet => {
            let mut lum = luminance(img);
            fill_non_finite(&mut lum);
            let s = starlet_forward(&lum, w, h, p.layers);
            let sigma = f64::from(robust_location_scale(&s.layers[0]).1) / layer_noise_factor(0);
            let sum_sigma = (0..p.layers).map(|j| layer_noise_factor(j).powi(2)).sum::<f64>().sqrt() * sigma;
            let t = (p.threshold * sum_sigma) as f32;
            m.par_iter_mut().enumerate().for_each(|(i, v)| {
                let d: f32 = s.layers.iter().map(|l| l[i]).sum();
                *v = if d > t { smoothstep((d / t - 1.0).min(1.0) * 2.0) } else { 0.0 };
            });
        }
    }
    if p.blur > 0.0 {
        m = gaussian_blur(&m, w, h, p.blur);
    }
    m.par_iter_mut().for_each(|v| *v = v.clamp(0.0, 1.0));
    Ok(mono(w, h, m))
}

/// `1 − m`.
pub fn invert(mask: &Image) -> Image {
    crate::util::map_pixels(mask, |v| if v.is_finite() { (1.0 - v).clamp(0.0, 1.0) } else { 0.0 })
}

/// Gaussian blur of every channel of a mask.
pub fn blur(mask: &Image, sigma: f64) -> Image {
    let mut out = mask.clone();
    for c in 0..mask.channels() {
        let b = gaussian_blur(mask.plane(c), mask.width(), mask.height(), sigma);
        out.plane_mut(c).copy_from_slice(&b);
    }
    out
}

/// How two masks are combined.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CombineMode {
    /// Intersection.
    Min,
    /// Union.
    #[default]
    Max,
    Multiply,
    /// Clamped sum.
    Add,
    /// Clamped `a − b`.
    Subtract,
}

/// Combine two equally sized masks (one channel each, or equal channel counts).
pub fn combine(a: &Image, b: &Image, mode: CombineMode) -> Result<Image> {
    if a.width() != b.width() || a.height() != b.height() || a.channels() != b.channels() {
        return Err(PostError::InvalidInput("masks to combine must have equal dimensions".into()));
    }
    let mut out = a.clone();
    out.data_mut().par_iter_mut().zip(b.data().par_iter()).for_each(|(x, &y)| {
        let x0 = if x.is_finite() { *x } else { 0.0 };
        let y = if y.is_finite() { y } else { 0.0 };
        *x = match mode {
            CombineMode::Min => x0.min(y),
            CombineMode::Max => x0.max(y),
            CombineMode::Multiply => x0 * y,
            CombineMode::Add => x0 + y,
            CombineMode::Subtract => x0 - y,
        }
        .clamp(0.0, 1.0);
    });
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn luminance_range_with_fuzz() {
        let img = Image::from_planar(5, 1, 1, vec![0.0, 0.15, 0.5, 0.95, f32::NAN]).unwrap();
        let m =
            luminance_mask(&img, &LuminanceMaskParams { low: 0.2, high: 0.8, fuzziness: 0.1, ..Default::default() })
                .unwrap();
        let d = m.data();
        assert_eq!(d[0], 0.0);
        assert!(d[1] > 0.0 && d[1] < 1.0);
        assert_eq!(d[2], 1.0);
        assert_eq!(d[3], 0.0);
        assert_eq!(d[4], 0.0);
        let inv = invert(&m);
        assert_eq!(inv.data()[2], 0.0);
    }

    #[test]
    fn star_masks_cover_stars() {
        let (img, stars) = crate::deconv::tests::star_field(200, 160, 3.5, 0.0005, 3);
        for mode in [StarMaskMode::Stars, StarMaskMode::Starlet] {
            let m = star_mask(&img, &StarMaskParams { mode, ..Default::default() }).unwrap();
            assert_eq!(m.channels(), 1);
            let covered = stars.iter().filter(|s| m.get(s.0.round() as usize, s.1.round() as usize, 0) > 0.9).count();
            assert!(covered as f64 >= 0.9 * stars.len() as f64, "{mode:?}: {covered}/{}", stars.len());
            let frac = m.data().iter().filter(|v| **v > 0.5).count() as f64 / m.data().len() as f64;
            assert!(frac < 0.15, "{mode:?}: mask covers {frac}");
        }
    }

    #[test]
    fn combine_modes() {
        let a = Image::from_planar(2, 1, 1, vec![0.2, 0.9]).unwrap();
        let b = Image::from_planar(2, 1, 1, vec![0.5, 0.5]).unwrap();
        assert_eq!(combine(&a, &b, CombineMode::Max).unwrap().data(), &[0.5, 0.9]);
        assert_eq!(combine(&a, &b, CombineMode::Min).unwrap().data(), &[0.2, 0.5]);
        assert_eq!(combine(&a, &b, CombineMode::Add).unwrap().data(), &[0.7, 1.0]);
        assert!(combine(&a, &Image::new(3, 1, 1), CombineMode::Max).is_err());
        let bl = blur(&a, 1.0);
        assert!(bl.data()[0] > 0.2 && bl.data()[1] < 0.9);
    }
}
