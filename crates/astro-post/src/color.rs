//! Colour tools for RGB images (3 channels, linear unless stated otherwise).
//!
//! * **Background neutralization** — the per-channel medians of background pixels (luminance
//!   below `median + upper_sigma·σ`) are equalized by additive offsets (the approach of
//!   PixInsight BackgroundNeutralization / Siril "background neutralization").
//! * **Star white balance** — per-channel aperture photometry of detected unsaturated stars;
//!   channel gains make the median star colour neutral (white), applied about the background
//!   level so a neutral background stays neutral. A stand-in for photometric colour
//!   calibration against Gaia until plate solving is available.
//! * **Saturation** — chroma scaling in CIE L\*a\*b\* (CIE 15:2004) with linear sRGB/Rec. 709
//!   primaries and D65 white: L\* (lightness) is left untouched.
//! * **SCNR** — subtractive chromatic noise reduction of green: average-neutral
//!   `G' = min(G, (R+B)/2)` or maximum-neutral `G' = min(G, max(R, B))`, blended by `amount`
//!   (as documented for PixInsight SCNR).

use astro_core::Image;
use astro_core::stats::median_in_place;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::util::{finite_sample, luminance, robust_location_scale};
use crate::{PostError, Result, invalid};

fn require_rgb(img: &Image, op: &str) -> Result<()> {
    if img.channels() != 3 {
        return Err(PostError::InvalidInput(format!("{op} needs an RGB image, got {} channel(s)", img.channels())));
    }
    Ok(())
}

/// Parameters of `color.neutralize@1`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NeutralizeParams {
    /// Pixels whose luminance exceeds `median + upper_sigma·σ` are not background.
    pub upper_sigma: f32,
    /// Absolute upper luminance limit overriding `upper_sigma`.
    pub upper_limit: Option<f32>,
}

impl Default for NeutralizeParams {
    fn default() -> Self {
        Self { upper_sigma: 1.0, upper_limit: None }
    }
}

/// Per-channel medians of the background pixels.
pub fn background_medians(img: &Image, p: &NeutralizeParams) -> Result<[f32; 3]> {
    require_rgb(img, "color.neutralize@1")?;
    let lum = luminance(img);
    let (med, sigma) = robust_location_scale(&lum);
    let limit = p.upper_limit.unwrap_or(med + p.upper_sigma * sigma);
    let lower = med - 4.0 * sigma.max(0.0);
    let step = (lum.len() / 2_000_000).max(1);
    let idx: Vec<usize> =
        (0..lum.len()).step_by(step).filter(|&i| lum[i].is_finite() && lum[i] <= limit && lum[i] >= lower).collect();
    if idx.len() < 16 {
        return Err(PostError::Numerical("too few background pixels to neutralize".into()));
    }
    let mut out = [0f32; 3];
    for (c, o) in out.iter_mut().enumerate() {
        let pl = img.plane(c);
        let mut v: Vec<f32> = idx.iter().map(|&i| pl[i]).filter(|v| v.is_finite()).collect();
        *o = median_in_place(&mut v);
    }
    Ok(out)
}

/// Equalize the background medians (additive; the mean background level is kept).
pub fn neutralize_background(img: &Image, p: &NeutralizeParams) -> Result<Image> {
    let m = background_medians(img, p)?;
    let target = (m[0] + m[1] + m[2]) / 3.0;
    let mut out = img.clone();
    for (c, mc) in m.iter().enumerate() {
        let off = mc - target;
        out.plane_mut(c).par_iter_mut().for_each(|v| *v -= off);
    }
    Ok(out)
}

/// Parameters of `color.white_balance_stars@1`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StarWhiteBalanceParams {
    /// Detection threshold (σ).
    pub detection_sigma: f64,
    /// Use at most this many (brightest unsaturated) stars.
    pub max_stars: usize,
    /// Aperture radius in units of FWHM.
    pub aperture: f64,
    /// Stars with any pixel above this level are skipped.
    pub saturation: f32,
}

impl Default for StarWhiteBalanceParams {
    fn default() -> Self {
        Self { detection_sigma: 8.0, max_stars: 500, aperture: 2.0, saturation: 0.95 }
    }
}

/// Per-channel gains (mean 1) that make the median star white.
pub fn star_white_balance_factors(img: &Image, p: &StarWhiteBalanceParams) -> Result<[f64; 3]> {
    let op = "color.white_balance_stars@1";
    require_rgb(img, op)?;
    if !(p.aperture > 0.0) || p.max_stars == 0 {
        return Err(invalid(op, "aperture must be > 0 and max_stars ≥ 1"));
    }
    let opts =
        astro_stars::DetectOptions { sigma: p.detection_sigma, max_stars: p.max_stars * 2, ..Default::default() };
    let det = astro_stars::detect(img, None, &opts);
    let (w, h) = (img.width() as i64, img.height() as i64);
    let ratios: Vec<[f64; 3]> = det
        .stars
        .par_iter()
        .filter_map(|s| {
            let r = (p.aperture * s.fwhm).max(2.0);
            let (r_in, r_out) = (r + 2.0, r + 6.0);
            let ro = r_out.ceil() as i64;
            let (cx, cy) = (s.x.round() as i64, s.y.round() as i64);
            if cx - ro < 0 || cy - ro < 0 || cx + ro >= w || cy + ro >= h {
                return None;
            }
            let mut flux = [0f64; 3];
            for (c, f) in flux.iter_mut().enumerate() {
                let (mut inside, mut ann) = (Vec::new(), Vec::new());
                for y in cy - ro..=cy + ro {
                    for x in cx - ro..=cx + ro {
                        let v = img.get(x as usize, y as usize, c);
                        if !v.is_finite() {
                            return None;
                        }
                        let d = (x as f64 - s.x).hypot(y as f64 - s.y);
                        if d <= r {
                            if v >= p.saturation {
                                return None;
                            }
                            inside.push(v);
                        } else if (r_in..=r_out).contains(&d) {
                            ann.push(v);
                        }
                    }
                }
                let bg = f64::from(median_in_place(&mut ann));
                *f = inside.iter().map(|&v| f64::from(v) - bg).sum();
            }
            let mean = (flux[0] + flux[1] + flux[2]) / 3.0;
            (flux.iter().all(|f| *f > 0.0) && mean > 0.0).then(|| flux.map(|f| f / mean))
        })
        .take_any(p.max_stars)
        .collect();
    if ratios.len() < 5 {
        return Err(PostError::Numerical(format!("only {} usable stars for white balance", ratios.len())));
    }
    let mut k = [0f64; 3];
    for (c, kc) in k.iter_mut().enumerate() {
        let mut v: Vec<f32> = ratios.iter().map(|r| r[c] as f32).collect();
        *kc = 1.0 / f64::from(median_in_place(&mut v));
    }
    let mean = (k[0] + k[1] + k[2]) / 3.0;
    Ok(k.map(|v| v / mean))
}

/// White balance from the average star colour; returns the image and the gains used.
pub fn white_balance_stars(img: &Image, p: &StarWhiteBalanceParams) -> Result<(Image, [f64; 3])> {
    let k = star_white_balance_factors(img, p)?;
    let mut out = img.clone();
    for (c, kc) in k.iter().enumerate() {
        let bg = robust_location_scale(img.plane(c)).0;
        let kc = *kc as f32;
        out.plane_mut(c).par_iter_mut().for_each(|v| *v = bg + (*v - bg) * kc);
    }
    Ok((out, k))
}

// CIE L*a*b* with linear sRGB primaries, D65.
const RGB2XYZ: [[f32; 3]; 3] = [
    [0.412_456_4, 0.357_576_1, 0.180_437_5],
    [0.212_672_9, 0.715_152_2, 0.072_175],
    [0.019_333_9, 0.119_192, 0.950_304_1],
];
const XYZ2RGB: [[f32; 3]; 3] = [
    [3.240_454_2, -1.537_138_5, -0.498_531_4],
    [-0.969_266, 1.876_010_8, 0.041_556],
    [0.055_643_4, -0.204_025_9, 1.057_225_2],
];
const WHITE: [f32; 3] = [0.950_47, 1.0, 1.088_83];

fn lab_f(t: f32) -> f32 {
    const D: f32 = 6.0 / 29.0;
    if t > D * D * D { t.cbrt() } else { t / (3.0 * D * D) + 4.0 / 29.0 }
}

fn lab_finv(t: f32) -> f32 {
    const D: f32 = 6.0 / 29.0;
    if t > D { t * t * t } else { 3.0 * D * D * (t - 4.0 / 29.0) }
}

fn mul(m: &[[f32; 3]; 3], v: [f32; 3]) -> [f32; 3] {
    [0, 1, 2].map(|r| m[r][0] * v[0] + m[r][1] * v[1] + m[r][2] * v[2])
}

/// Linear RGB → CIE L\*a\*b\* (D65).
pub fn rgb_to_lab(rgb: [f32; 3]) -> [f32; 3] {
    let xyz = mul(&RGB2XYZ, rgb);
    let f = [0, 1, 2].map(|i| lab_f(xyz[i] / WHITE[i]));
    [116.0 * f[1] - 16.0, 500.0 * (f[0] - f[1]), 200.0 * (f[1] - f[2])]
}

/// CIE L\*a\*b\* (D65) → linear RGB.
pub fn lab_to_rgb(lab: [f32; 3]) -> [f32; 3] {
    let fy = (lab[0] + 16.0) / 116.0;
    let f = [fy + lab[1] / 500.0, fy, fy - lab[2] / 200.0];
    let xyz = [0, 1, 2].map(|i| lab_finv(f[i]) * WHITE[i]);
    mul(&XYZ2RGB, xyz)
}

/// Parameters of `color.saturation@1`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SaturationParams {
    /// Chroma multiplier: 1 = unchanged, 0 = greyscale, > 1 more saturated.
    pub amount: f32,
}

impl Default for SaturationParams {
    fn default() -> Self {
        Self { amount: 1.2 }
    }
}

/// Lightness-preserving saturation: scale a\* and b\* in CIE L\*a\*b\*. Negative results
/// (out of gamut) are clipped to 0.
pub fn saturation(img: &Image, p: &SaturationParams) -> Result<Image> {
    let op = "color.saturation@1";
    require_rgb(img, op)?;
    if !(0.0..=10.0).contains(&p.amount) {
        return Err(invalid(op, "amount must be in [0, 10]"));
    }
    let n = img.plane_len();
    let (r, g, b) = (img.plane(0), img.plane(1), img.plane(2));
    let px: Vec<[f32; 3]> = (0..n)
        .into_par_iter()
        .map(|i| {
            let c = [r[i], g[i], b[i]];
            if c.iter().any(|v| !v.is_finite()) {
                return c;
            }
            let lab = rgb_to_lab(c);
            lab_to_rgb([lab[0], lab[1] * p.amount, lab[2] * p.amount]).map(|v| v.max(0.0))
        })
        .collect();
    let mut out = img.clone();
    for c in 0..3 {
        out.plane_mut(c).par_iter_mut().zip(px.par_iter()).for_each(|(o, v)| *o = v[c]);
    }
    Ok(out)
}

/// SCNR protection method.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScnrMethod {
    #[default]
    AverageNeutral,
    MaximumNeutral,
}

/// Parameters of `color.scnr@1`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ScnrParams {
    pub method: ScnrMethod,
    /// Blend amount in [0, 1].
    pub amount: f32,
}

impl Default for ScnrParams {
    fn default() -> Self {
        Self { method: ScnrMethod::AverageNeutral, amount: 1.0 }
    }
}

/// Remove a green cast (SCNR).
pub fn scnr(img: &Image, p: &ScnrParams) -> Result<Image> {
    let op = "color.scnr@1";
    require_rgb(img, op)?;
    if !(0.0..=1.0).contains(&p.amount) {
        return Err(invalid(op, "amount must be in [0, 1]"));
    }
    let mut out = img.clone();
    let (r, b) = (img.plane(0), img.plane(2));
    out.plane_mut(1).par_iter_mut().enumerate().for_each(|(i, g)| {
        let m = match p.method {
            ScnrMethod::AverageNeutral => 0.5 * (r[i] + b[i]),
            ScnrMethod::MaximumNeutral => r[i].max(b[i]),
        };
        if g.is_finite() && m.is_finite() && *g > m {
            *g = *g * (1.0 - p.amount) + m * p.amount;
        }
    });
    Ok(out)
}

/// Median of the finite samples of each channel (diagnostics).
pub fn channel_medians(img: &Image) -> Vec<f32> {
    img.planes().map(|p| median_in_place(&mut finite_sample(p, 4_000_000))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rgb_field(gains: [f32; 3], bg: [f32; 3]) -> Image {
        let (mono, _) = crate::deconv::tests::star_field(240, 180, 3.5, 0.0005, 21);
        let mut data = Vec::new();
        for c in 0..3 {
            data.extend(mono.data().iter().map(|v| bg[c] + (v - 0.05) * gains[c]));
        }
        Image::from_planar(240, 180, 3, data).unwrap()
    }

    #[test]
    fn neutralize_equalizes_background() {
        let img = rgb_field([1.0, 1.0, 1.0], [0.06, 0.09, 0.04]);
        let out = neutralize_background(&img, &NeutralizeParams::default()).unwrap();
        let m = channel_medians(&out);
        assert!((m[0] - m[1]).abs() < 2e-4 && (m[1] - m[2]).abs() < 2e-4, "{m:?}");
        assert!(((m[0] + m[1] + m[2]) / 3.0 - (0.06 + 0.09 + 0.04) / 3.0).abs() < 1e-3);
    }

    #[test]
    fn star_white_balance_recovers_gains() {
        let gains = [1.3f32, 1.0, 0.6];
        let img = rgb_field(gains, [0.05, 0.05, 0.05]);
        let (out, k) = white_balance_stars(&img, &StarWhiteBalanceParams::default()).unwrap();
        // k ∝ 1/gain.
        for c in 0..3 {
            let want = (1.0 / f64::from(gains[c])) / ((1.0 / 1.3 + 1.0 + 1.0 / 0.6) / 3.0);
            assert!((k[c] - want).abs() < 0.02, "channel {c}: {} vs {want}", k[c]);
        }
        let bg = channel_medians(&out);
        assert!((bg[0] - bg[2]).abs() < 1e-3);
        assert!(saturation(&Image::new(4, 4, 1), &SaturationParams::default()).is_err());
    }

    #[test]
    fn saturation_keeps_lightness() {
        let img = Image::from_planar(2, 1, 3, vec![0.3, 0.2, 0.1, 0.1, 0.25, 0.5]).unwrap();
        let out = saturation(&img, &SaturationParams { amount: 1.5 }).unwrap();
        for x in 0..2 {
            let a = rgb_to_lab([img.get(x, 0, 0), img.get(x, 0, 1), img.get(x, 0, 2)]);
            let b = rgb_to_lab([out.get(x, 0, 0), out.get(x, 0, 1), out.get(x, 0, 2)]);
            assert!((a[0] - b[0]).abs() < 1e-2, "L* {} vs {}", a[0], b[0]);
            assert!((b[1].hypot(b[2]) / a[1].hypot(a[2]) - 1.5).abs() < 1e-2);
        }
        let grey = saturation(&img, &SaturationParams { amount: 0.0 }).unwrap();
        assert!((grey.get(0, 0, 0) - grey.get(0, 0, 2)).abs() < 1e-4);
        let rt = lab_to_rgb(rgb_to_lab([0.2, 0.4, 0.6]));
        assert!((rt[0] - 0.2).abs() < 1e-4 && (rt[2] - 0.6).abs() < 1e-4);
    }

    #[test]
    fn scnr_removes_green_excess_only() {
        let img = Image::from_planar(2, 1, 3, vec![0.2, 0.5, 0.6, 0.3, 0.2, 0.3]).unwrap();
        // Planar: R = [0.2, 0.5], G = [0.6, 0.3], B = [0.2, 0.3].
        let out = scnr(&img, &ScnrParams::default()).unwrap();
        assert!((out.get(0, 0, 1) - 0.2).abs() < 1e-6); // (0.2 + 0.2) / 2
        assert_eq!(out.get(1, 0, 1), 0.3); // below the neutral level (0.4): untouched
        let half = scnr(&img, &ScnrParams { method: ScnrMethod::MaximumNeutral, amount: 0.5 }).unwrap();
        assert!((half.get(0, 0, 1) - 0.4).abs() < 1e-6);
        assert_eq!(half.get(1, 0, 1), 0.3);
        assert_eq!(half.get(0, 0, 0), 0.2);
    }
}
