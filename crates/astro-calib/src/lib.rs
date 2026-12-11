//! Calibration of raw frames: masters, bias/dark subtraction with optional dark scaling, flat
//! division, cosmetic correction and debayering.
//!
//! ```text
//! light' = (light − bias − k·(dark − bias)) / (flat / ⟨flat⟩)
//! ```
//! `k = 1` unless dark optimization is enabled, in which case `k` minimizes the noise of the
//! result on a central crop (the usual dark-optimization approach: thermal signal and hot pixels
//! scale with exposure and temperature, so the best-fitting dark scale removes the most of it).
//! Without a bias master the dark is subtracted whole (`k` then cannot be applied), and without
//! any dark or bias the camera's black level is subtracted as a pedestal.

pub mod cosmetic;
pub mod debayer;

pub use cosmetic::{CosmeticOptions, DefectMap};
pub use debayer::{DebayerMethod, debayer};

use astro_core::stats::median_in_place;
use astro_core::{CfaPattern, FrameKind, Image};
use astro_stack::noise::wavelet_noise;
use astro_stack::{Normalization, Rejection};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

/// How flats are normalized before division.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlatNormalization {
    /// Divide by the median of the whole flat: keeps the flat's colour (later colour calibration
    /// removes any cast).
    #[default]
    Global,
    /// Divide each CFA channel by its own median ("equalize CFA"): no colour cast from the panel.
    PerChannel,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct CalibrationOptions {
    pub dark_optimize: bool,
    pub flat_normalization: FlatNormalization,
    /// Black level to subtract when there is neither a bias nor a dark (image units).
    pub pedestal: f32,
    pub cosmetic: Option<CosmeticOptions>,
}

impl Default for CalibrationOptions {
    fn default() -> Self {
        Self {
            dark_optimize: false,
            flat_normalization: FlatNormalization::default(),
            pedestal: 0.0,
            cosmetic: Some(CosmeticOptions::default()),
        }
    }
}

/// Masters ready to apply. The flat must already be calibrated (bias or dark-flat removed).
#[derive(Default)]
pub struct Masters<'a> {
    pub bias: Option<&'a Image>,
    pub dark: Option<&'a Image>,
    pub flat: Option<&'a Image>,
    /// Pixels to repair in every frame (from the master dark and flat).
    pub defects: Option<&'a DefectMap>,
}

/// What calibration did to one frame.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CalibrationReport {
    pub dark_scale: Option<f64>,
    pub defects_repaired: usize,
    pub isolated_repaired: usize,
}

/// Integration settings used for each master kind (rejection and normalization).
pub fn master_settings(kind: FrameKind, n: usize) -> (Normalization, Rejection) {
    let rejection = if n >= 6 { Rejection::Winsorized { low: 3.0, high: 3.0 } } else { Rejection::auto(n) };
    let norm = match kind {
        FrameKind::Flat => Normalization::Multiplicative,
        _ => Normalization::None,
    };
    (norm, rejection)
}

fn check(img: &Image, other: &Image, what: &str) -> Result<(), String> {
    if img.width() != other.width() || img.height() != other.height() {
        return Err(format!(
            "{what} is {}×{} but the frame is {}×{}",
            other.width(),
            other.height(),
            img.width(),
            img.height()
        ));
    }
    Ok(())
}

/// Calibrate a single-channel frame (CFA mosaic or mono) in place.
pub fn calibrate(
    img: &mut Image,
    cfa: Option<CfaPattern>,
    masters: &Masters<'_>,
    opts: &CalibrationOptions,
) -> Result<CalibrationReport, String> {
    if img.channels() != 1 {
        return Err("calibration expects a single-channel (raw or mono) frame".into());
    }
    for (m, name) in [(masters.bias, "master bias"), (masters.dark, "master dark"), (masters.flat, "master flat")] {
        if let Some(m) = m {
            check(img, m, name)?;
        }
    }
    let mut report = CalibrationReport::default();

    let p = img.plane_mut(0);
    match (masters.bias, masters.dark) {
        (Some(b), Some(d)) => {
            let k = if opts.dark_optimize {
                let k = optimize_dark_scale(p, b.plane(0), d.plane(0), b.width(), b.height(), cfa);
                report.dark_scale = Some(k);
                k as f32
            } else {
                1.0
            };
            let (bp, dp) = (b.plane(0), d.plane(0));
            p.par_iter_mut().enumerate().for_each(|(i, v)| *v -= bp[i] + k * (dp[i] - bp[i]));
        }
        (None, Some(d)) => {
            let dp = d.plane(0);
            p.par_iter_mut().zip(dp.par_iter()).for_each(|(v, dv)| *v -= dv);
        }
        (Some(b), None) => {
            let bp = b.plane(0);
            p.par_iter_mut().zip(bp.par_iter()).for_each(|(v, bv)| *v -= bv);
        }
        (None, None) => {
            if opts.pedestal != 0.0 {
                p.par_iter_mut().for_each(|v| *v -= opts.pedestal);
            }
        }
    }

    if let Some(f) = masters.flat {
        let norms = flat_norms(f, cfa, opts.flat_normalization);
        let (w, fp) = (f.width(), f.plane(0));
        p.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
            for (x, v) in row.iter_mut().enumerate() {
                let c = cfa.map_or(0, |pat| pat.channel_at(x, y));
                let f = fp[y * w + x] / norms[c];
                // Leave pixels with a dead flat alone; cosmetic correction handles them.
                if f > 0.05 {
                    *v /= f;
                }
            }
        });
    }

    if let Some(d) = masters.defects {
        report.defects_repaired = cosmetic::repair(img, cfa, d);
    }
    if let Some(c) = &opts.cosmetic
        && c.auto_sigma > 0.0
    {
        let noise = channel_noise(img, cfa) as f32;
        let iso = cosmetic::detect_isolated(img, cfa, c.auto_sigma, noise);
        report.isolated_repaired = cosmetic::repair(img, cfa, &iso);
    }
    Ok(report)
}

/// Normalization divisor for each channel index (R/G/B for CFA, index 0 for mono).
fn flat_norms(flat: &Image, cfa: Option<CfaPattern>, mode: FlatNormalization) -> [f32; 3] {
    let (w, p) = (flat.width(), flat.plane(0));
    let step = (p.len() / 2_000_000).max(1);
    let mut all = Vec::new();
    let mut per: [Vec<f32>; 3] = Default::default();
    for i in (0..p.len()).step_by(step) {
        all.push(p[i]);
        if let Some(pat) = cfa {
            per[pat.channel_at(i % w, i / w)].push(p[i]);
        }
    }
    let global = median_in_place(&mut all).max(1e-9);
    match (mode, cfa) {
        (FlatNormalization::PerChannel, Some(_)) => {
            per.map(|mut v| if v.is_empty() { global } else { median_in_place(&mut v).max(1e-9) })
        }
        _ => [global; 3],
    }
}

/// Noise σ of a frame: the green CFA sub-plane (or the whole plane for mono).
pub fn channel_noise(img: &Image, cfa: Option<CfaPattern>) -> f64 {
    let (w, h, p) = (img.width(), img.height(), img.plane(0));
    match cfa {
        None => wavelet_noise(p, w, h),
        Some(pat) => {
            let (ox, oy) = if pat.channel_at(0, 0) == 1 { (0, 0) } else { (1, 0) };
            let (sw, sh) = ((w - ox) / 2, (h - oy) / 2);
            let sub: Vec<f32> = (0..sw * sh).map(|i| p[(oy + 2 * (i / sw)) * w + ox + 2 * (i % sw)]).collect();
            wavelet_noise(&sub, sw, sh)
        }
    }
}

/// Dark scale `k` in [0, 2] minimizing the noise of `light − bias − k·(dark − bias)` on a central
/// crop, by golden-section search.
pub fn optimize_dark_scale(
    light: &[f32],
    bias: &[f32],
    dark: &[f32],
    w: usize,
    h: usize,
    cfa: Option<CfaPattern>,
) -> f64 {
    let (cw, ch) = (w.min(1024) & !1, h.min(1024) & !1);
    let (x0, y0) = (((w - cw) / 2) & !1, ((h - ch) / 2) & !1);
    let crop = |src: &[f32]| -> Vec<f32> {
        (0..ch).flat_map(|y| src[(y0 + y) * w + x0..(y0 + y) * w + x0 + cw].to_vec()).collect()
    };
    let (l, b, d) = (crop(light), crop(bias), crop(dark));
    // Saturated dark pixels say nothing about the right scale (their thermal signal is clipped),
    // so they contribute a k-independent residual instead of biasing k upwards.
    let dmax = d.iter().copied().fold(f32::MIN, f32::max);
    let saturated: Vec<bool> = d.iter().map(|v| *v >= 0.995 * dmax).collect();
    let noise_at = |k: f64| {
        let k = k as f32;
        let v: Vec<f32> =
            (0..l.len()).map(|i| if saturated[i] { 0.0 } else { l[i] - b[i] - k * (d[i] - b[i]) }).collect();
        let img = Image::from_planar(cw, ch, 1, v).expect("sized");
        // Do not let the isolated outliers we are trying to remove get clipped away: plain σ of
        // the first wavelet scale reacts to hot pixels, which is what we want here.
        let sub = |ox: usize, oy: usize| -> Vec<f32> {
            let (sw, sh) = (cw / 2, ch / 2);
            (0..sw * sh).map(|i| img.plane(0)[(oy + 2 * (i / sw)) * cw + ox + 2 * (i % sw)]).collect()
        };
        match cfa {
            None => plain_detail_sigma(img.plane(0), cw, ch),
            Some(_) => {
                let (sw, sh) = (cw / 2, ch / 2);
                [(0, 0), (1, 0), (0, 1), (1, 1)]
                    .iter()
                    .map(|&(ox, oy)| plain_detail_sigma(&sub(ox, oy), sw, sh))
                    .sum::<f64>()
            }
        }
    };
    let (mut a, mut bnd) = (0.0f64, 2.0f64);
    let g = (5f64.sqrt() - 1.0) / 2.0;
    let (mut c, mut dd) = (bnd - g * (bnd - a), a + g * (bnd - a));
    let (mut fc, mut fd) = (noise_at(c), noise_at(dd));
    for _ in 0..40 {
        if (bnd - a).abs() < 1e-3 {
            break;
        }
        if fc < fd {
            bnd = dd;
            dd = c;
            fd = fc;
            c = bnd - g * (bnd - a);
            fc = noise_at(c);
        } else {
            a = c;
            c = dd;
            fc = fd;
            dd = a + g * (bnd - a);
            fd = noise_at(dd);
        }
    }
    (a + bnd) / 2.0
}

/// Standard deviation of `v − smooth(v)` (3×3 box), without clipping.
fn plain_detail_sigma(v: &[f32], w: usize, h: usize) -> f64 {
    let mut ss = 0f64;
    let mut n = 0usize;
    for y in 1..h - 1 {
        for x in 1..w - 1 {
            let mut s = 0f32;
            for dy in 0..3 {
                for dx in 0..3 {
                    s += v[(y + dy - 1) * w + x + dx - 1];
                }
            }
            let d = f64::from(v[y * w + x] - s / 9.0);
            ss += d * d;
            n += 1;
        }
    }
    (ss / n.max(1) as f64).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;
    use astro_core::synth::{ExposureSpec, Illumination, SensorModel, SkyModel, render};

    fn sensor() -> SensorModel {
        SensorModel { hot_pixel_fraction: 2e-3, dark_current_e_per_s: 0.05, ..SensorModel::dslr_like(256, 192) }
    }

    fn frame(illum: Illumination, exp: f64, seed: u64, noise: bool) -> Image {
        let sky = SkyModel { vignetting: 0.3, gradient: (0.0, 0.0), ..Default::default() };
        let spec = ExposureSpec { exposure_s: exp, path: vec![], illumination: illum, seed, noise };
        render(&sensor(), &sky, &[], &spec)
    }

    #[test]
    fn removes_bias_dark_vignetting_and_hot_pixels() {
        let cfa = sensor().cfa;
        let bias = frame(Illumination::Dark, 0.0, 1, false);
        let dark = frame(Illumination::Dark, 120.0, 2, false);
        let mut flat = frame(Illumination::Flat { level_e: 4000.0 }, 1.0, 3, false);
        for (f, b) in flat.data_mut().iter_mut().zip(bias.data()) {
            *f -= b;
        }
        let mut light = frame(Illumination::Sky, 120.0, 4, true);
        let defects = cosmetic::hot_from_dark(&dark, cfa, 5.0);
        let masters = Masters { bias: Some(&bias), dark: Some(&dark), flat: Some(&flat), defects: Some(&defects) };
        let opts = CalibrationOptions { flat_normalization: FlatNormalization::PerChannel, ..Default::default() };
        let rep = calibrate(&mut light, cfa, &masters, &opts).unwrap();
        assert!(rep.defects_repaired > 0);
        // After calibration the sky is flat: corners match the centre within noise, per channel.
        let pat = cfa.unwrap();
        let mean_in = |x0: usize, y0: usize, c: usize| {
            let mut v = Vec::new();
            for y in y0..y0 + 32 {
                for x in x0..x0 + 32 {
                    if pat.channel_at(x, y) == c {
                        v.push(light.get(x, y, 0));
                    }
                }
            }
            v.iter().sum::<f32>() / v.len() as f32
        };
        for c in 0..3 {
            let centre = mean_in(112, 80, c);
            for (x0, y0) in [(0, 0), (224, 0), (0, 160), (224, 160)] {
                let corner = mean_in(x0, y0, c);
                assert!(
                    (corner - centre).abs() < 0.08 * centre.abs().max(1e-4) + 3e-4,
                    "c{c} {x0},{y0}: {corner} vs {centre}"
                );
            }
        }
    }

    #[test]
    fn dark_optimization_finds_scale() {
        let cfa = sensor().cfa;
        let bias = frame(Illumination::Dark, 0.0, 1, false);
        // Master dark from 300 s; the light is 120 s → optimal k = 0.4.
        let dark = frame(Illumination::Dark, 300.0, 2, false);
        let light = frame(Illumination::Dark, 120.0, 5, true);
        let k = optimize_dark_scale(light.plane(0), bias.plane(0), dark.plane(0), 256, 192, cfa);
        assert!((k - 0.4).abs() < 0.05, "{k}");
    }

    #[test]
    fn rejects_size_mismatch() {
        let mut light = Image::new(10, 10, 1);
        let bias = Image::new(12, 10, 1);
        let err =
            calibrate(&mut light, None, &Masters { bias: Some(&bias), ..Default::default() }, &Default::default());
        assert!(err.unwrap_err().contains("12×10"));
    }
}
