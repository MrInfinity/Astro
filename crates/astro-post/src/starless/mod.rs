//! Star removal, star layers and recombination.
//!
//! A [`StarRemover`] turns an image into a *starless* image. Two backends exist:
//!
//! * [`classical::ClassicalRemover`] (always available, no model): detects stars (astro-stars
//!   PSF fits plus compact small-scale starlet sources), masks each one with a radius grown from
//!   its FWHM and peak until the profile sinks below the noise, and fills the holes by a
//!   coarse-to-fine weighted pyramid ("push-pull") followed by harmonic (Laplace) relaxation at
//!   every scale, then adds synthetic noise matching the local noise level. Works on linear or
//!   stretched data, mono or RGB.
//! * `onnx::OnnxRemover` (cargo feature `onnx`): a user-supplied StarNet-compatible ONNX model
//!   run through ONNX Runtime (loaded dynamically from a user-supplied library), tiled with
//!   overlap and cosine-blended seams ([`tiling`], [`model`]). Linear input is stretched with an
//!   exactly invertible transform before the model and un-stretched afterwards
//!   ([`model::ReversibleStretch`]).
//!
//! The stars-only layer is `original − starless` ([`StarsMode::Add`], for linear data) or the
//! screen "unblend" `1 − (1 − original)/(1 − starless)` ([`StarsMode::Screen`], for stretched
//! data). [`recombine`] inverts either exactly (up to clamping) at `amount = 1`, and
//! [`reduce_stars`] shrinks the star layer (profile sharpening around each local maximum)
//! before recombination.

pub mod classical;
pub mod model;
#[cfg(feature = "onnx")]
pub mod onnx;
pub mod tiling;

use std::sync::atomic::{AtomicBool, Ordering};

use astro_core::Image;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::util::reflect;
use crate::{PostError, Result, invalid};

/// Progress callback: fraction done in `[0, 1]`.
pub type Progress<'a> = &'a (dyn Fn(f64) + Sync);

/// A star-removal backend.
pub trait StarRemover: Send + Sync {
    /// Short backend name for logs.
    fn name(&self) -> &'static str;
    /// The starless image (same size and channel count as `img`). Non-finite input samples stay
    /// non-finite. Returns [`PostError::Cancelled`] when `cancel` becomes true.
    fn remove(&self, img: &Image, progress: Progress<'_>, cancel: &AtomicBool) -> Result<Image>;
}

pub(crate) fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) { Err(PostError::Cancelled) } else { Ok(()) }
}

/// Which backend `stars.remove@1` uses.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
    /// Detection + masking + multiscale inpainting; no model needed.
    #[default]
    Classical,
    /// A StarNet-compatible ONNX model (needs the `onnx` build feature, onnxruntime and a model).
    Onnx,
}

/// How a star layer relates to the starless and original images.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StarsMode {
    /// `stars = original − starless`, `original = starless + stars` (linear data).
    #[default]
    Add,
    /// `stars = 1 − (1 − original)/(1 − starless)`, `original = 1 − (1 − starless)(1 − stars)`
    /// (stretched data in `[0, 1]`).
    Screen,
}

/// Value range the model expects.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Normalization {
    /// `[0, 1]`.
    #[default]
    ZeroOne,
    /// `[-1, 1]` (`2x − 1`).
    MinusOneOne,
}

/// Tensor layout of the model input/output.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Layout {
    /// From the model's declared input shape (`[1, H, W, C]` with C ∈ {1, 3} ⇒ NHWC).
    #[default]
    Auto,
    Nchw,
    Nhwc,
}

/// What the model outputs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModelOutput {
    /// The starless tile.
    #[default]
    Starless,
    /// The stars-only tile (`starless = input − output`).
    Stars,
}

/// Whether the model input is stretched first.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StretchMode {
    /// Stretch when the image looks linear (median luminance below 0.08).
    #[default]
    Auto,
    Always,
    Never,
}

/// Parameters of `stars.remove@1`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StarRemoveParams {
    pub backend: Backend,
    /// How the auxiliary `stars` output is computed (use the same mode in `stars.recombine@1`).
    pub stars_mode: StarsMode,
    // ---- classical
    /// Multiplier of every star's mask radius (> 1 = more generous, catches more halo).
    pub mask_scale: f64,
    /// Detection threshold (σ).
    pub detection_sigma: f64,
    /// Smallest mask radius (px).
    pub min_radius: f64,
    /// Largest mask radius (px).
    pub max_radius: f64,
    /// Synthetic noise added to filled areas, in units of the measured noise (0 = smooth fill).
    pub noise: f64,
    // ---- onnx
    /// Model file (default: env `ASTRO_STARNET_MODEL`).
    pub model: Option<String>,
    /// ONNX Runtime library (default: env `ASTRO_ONNXRUNTIME`, else `onnxruntime.dll` on the
    /// library search path).
    pub runtime: Option<String>,
    /// Tile size for models with a dynamic spatial size (fixed-size models use their own).
    pub tile: usize,
    /// Overlap margin on each tile side (px); tiles advance by `tile − 2·overlap`.
    pub overlap: usize,
    pub normalization: Normalization,
    pub layout: Layout,
    pub output: ModelOutput,
    pub stretch: StretchMode,
}

impl Default for StarRemoveParams {
    fn default() -> Self {
        Self {
            backend: Backend::Classical,
            stars_mode: StarsMode::Add,
            mask_scale: 1.0,
            detection_sigma: 4.0,
            min_radius: 3.0,
            max_radius: 150.0,
            noise: 1.0,
            model: None,
            runtime: None,
            tile: 256,
            overlap: 32,
            normalization: Normalization::ZeroOne,
            layout: Layout::Auto,
            output: ModelOutput::Starless,
            stretch: StretchMode::Auto,
        }
    }
}

impl StarRemoveParams {
    fn validate(&self) -> Result<()> {
        let op = "stars.remove@1";
        if !(self.mask_scale > 0.0 && self.mask_scale <= 10.0) {
            return Err(invalid(op, "mask_scale must be in (0, 10]"));
        }
        if !(self.detection_sigma >= 1.0 && self.detection_sigma <= 100.0) {
            return Err(invalid(op, "detection_sigma must be in [1, 100]"));
        }
        if !(self.min_radius >= 0.0 && self.min_radius <= self.max_radius && self.max_radius <= 2000.0) {
            return Err(invalid(op, "need 0 ≤ min_radius ≤ max_radius ≤ 2000"));
        }
        if !(self.noise >= 0.0 && self.noise <= 10.0) {
            return Err(invalid(op, "noise must be in [0, 10]"));
        }
        if !(16..=4096).contains(&self.tile) || 2 * self.overlap >= self.tile {
            return Err(invalid(op, "tile must be in 16..=4096 and overlap < tile/2"));
        }
        Ok(())
    }
}

/// The backend described by `p`.
pub fn remover_for(p: &StarRemoveParams) -> Result<Box<dyn StarRemover>> {
    p.validate()?;
    match p.backend {
        Backend::Classical => Ok(Box::new(classical::ClassicalRemover::from_params(p))),
        #[cfg(feature = "onnx")]
        Backend::Onnx => Ok(Box::new(onnx::OnnxRemover::from_params(p)?)),
        #[cfg(not(feature = "onnx"))]
        Backend::Onnx => Err(invalid(
            "stars.remove@1",
            "this build has no ONNX support (rebuild with `--features onnx`) — use backend \"classical\"",
        )),
    }
}

/// Starless image and star layer.
#[derive(Clone, Debug)]
pub struct StarRemoval {
    pub starless: Image,
    pub stars: Image,
}

/// Run the configured backend and derive the star layer.
pub fn remove_stars(
    img: &Image,
    p: &StarRemoveParams,
    progress: Progress<'_>,
    cancel: &AtomicBool,
) -> Result<StarRemoval> {
    let r = remover_for(p)?;
    let starless = r.remove(img, progress, cancel)?;
    let stars = stars_layer(img, &starless, p.stars_mode)?;
    progress(1.0);
    Ok(StarRemoval { starless, stars })
}

fn same_shape(a: &Image, b: &Image, what: &str) -> Result<()> {
    if a.width() != b.width() || a.height() != b.height() || a.channels() != b.channels() {
        return Err(PostError::InvalidInput(format!(
            "{what}: images differ in size ({}x{}x{} vs {}x{}x{})",
            a.width(),
            a.height(),
            a.channels(),
            b.width(),
            b.height(),
            b.channels()
        )));
    }
    Ok(())
}

/// Stars-only layer from the original and starless images.
pub fn stars_layer(original: &Image, starless: &Image, mode: StarsMode) -> Result<Image> {
    same_shape(original, starless, "star layer")?;
    let mut out = original.clone();
    out.data_mut().par_iter_mut().zip(starless.data().par_iter()).for_each(|(o, &s)| {
        *o = match mode {
            StarsMode::Add => *o - s,
            StarsMode::Screen => {
                if !(o.is_finite() && s.is_finite()) {
                    f32::NAN
                } else if 1.0 - s <= 1e-6 {
                    0.0
                } else {
                    (1.0 - (1.0 - *o) / (1.0 - s)).clamp(0.0, 1.0)
                }
            }
        }
    });
    Ok(out)
}

/// Parameters of `stars.recombine@1`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RecombineParams {
    pub mode: StarsMode,
    /// Star intensity (1 = as removed).
    pub amount: f64,
    /// Star size (1 = unchanged; < 1 applies [`reduce_stars`] first).
    pub size: f64,
    /// Neighbourhood radius (px) for star reduction.
    pub radius: usize,
}

impl Default for RecombineParams {
    fn default() -> Self {
        Self { mode: StarsMode::Add, amount: 1.0, size: 1.0, radius: 8 }
    }
}

/// Parameters of `stars.reduce@1`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ReduceParams {
    /// Remaining star size as a fraction of the original FWHM, in `(0, 1]`.
    pub size: f64,
    /// Intensity multiplier.
    pub amount: f64,
    /// Neighbourhood radius (px) in which each star's peak is found; ~2–3× the largest FWHM.
    pub radius: usize,
}

impl Default for ReduceParams {
    fn default() -> Self {
        Self { size: 0.7, amount: 1.0, radius: 8 }
    }
}

/// Combine a starless image and a star layer.
pub fn recombine(starless: &Image, stars: &Image, p: &RecombineParams) -> Result<Image> {
    let op = "stars.recombine@1";
    if !(p.amount >= 0.0 && p.amount <= 4.0) || !(p.size > 0.0 && p.size <= 1.0) || !(1..=100).contains(&p.radius) {
        return Err(invalid(op, "need amount in [0, 4], size in (0, 1], radius in 1..=100"));
    }
    same_shape(starless, stars, "recombination")?;
    let reduced;
    let stars = if p.size < 1.0 {
        reduced = reduce_stars(stars, &ReduceParams { size: p.size, amount: 1.0, radius: p.radius })?;
        &reduced
    } else {
        stars
    };
    let a = p.amount as f32;
    let mut out = starless.clone();
    out.data_mut().par_iter_mut().zip(stars.data().par_iter()).for_each(|(s, &t)| {
        *s = match p.mode {
            StarsMode::Add => *s + a * t,
            StarsMode::Screen => 1.0 - (1.0 - *s) * (1.0 - (a * t).clamp(0.0, 1.0)),
        }
    });
    Ok(out)
}

/// Max filter (square window of half-size `r`, mirror boundaries).
fn max_filter(src: &[f32], w: usize, h: usize, r: usize) -> Vec<f32> {
    let ri = r as isize;
    let mut tmp = vec![0f32; w * h];
    tmp.par_chunks_mut(w).zip(src.par_chunks(w)).for_each(|(out, row)| {
        for (x, o) in out.iter_mut().enumerate() {
            let mut m = f32::NEG_INFINITY;
            for d in -ri..=ri {
                m = m.max(row[reflect(x as isize + d, w)]);
            }
            *o = m;
        }
    });
    let mut dst = vec![0f32; w * h];
    let tmp = &tmp;
    dst.par_chunks_mut(w).enumerate().for_each(|(y, out)| {
        out.fill(f32::NEG_INFINITY);
        for d in -ri..=ri {
            let yy = reflect(y as isize + d, h);
            for (o, &v) in out.iter_mut().zip(&tmp[yy * w..(yy + 1) * w]) {
                *o = o.max(v);
            }
        }
    });
    dst
}

/// Shrink the stars of a star layer. Around each star the profile `v` is replaced by
/// `peak·(v/peak)^γ` with `γ = 1/size²` (`peak` = local maximum of the luminance within
/// `radius`): a Gaussian of FWHM `F` becomes one of FWHM `size·F` with the same peak, so faint
/// stars survive (unlike erosion). Colour ratios are kept; negative samples (noise) are only
/// scaled by `amount`.
pub fn reduce_stars(stars: &Image, p: &ReduceParams) -> Result<Image> {
    let op = "stars.reduce@1";
    if !(p.size > 0.0 && p.size <= 1.0) || !(p.amount >= 0.0 && p.amount <= 4.0) || !(1..=100).contains(&p.radius) {
        return Err(invalid(op, "need size in (0, 1], amount in [0, 4], radius in 1..=100"));
    }
    let (w, h, c) = (stars.width(), stars.height(), stars.channels());
    let n = w * h;
    let mut lum = vec![0f32; n];
    for pl in stars.planes() {
        lum.par_iter_mut().zip(pl.par_iter()).for_each(|(l, &v)| {
            if v.is_finite() {
                *l += v.max(0.0) / c as f32;
            }
        });
    }
    let peak = max_filter(&lum, w, h, p.radius);
    let g1 = (1.0 / (p.size * p.size) - 1.0) as f32;
    let a = p.amount as f32;
    let factor: Vec<f32> = lum
        .par_iter()
        .zip(peak.par_iter())
        .map(|(&l, &m)| if l > 0.0 && m > 0.0 { a * (l / m).min(1.0).powf(g1) } else { a })
        .collect();
    let mut out = stars.clone();
    for ch in 0..c {
        out.plane_mut(ch).par_iter_mut().zip(factor.par_iter()).for_each(|(v, &f)| {
            *v = if *v > 0.0 { *v * f } else { *v * a };
        });
    }
    Ok(out)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use astro_core::rng::Rng;

    /// Smooth nebula + gradient (the star-free truth), Gaussian stars, and noise.
    pub(crate) struct Scene {
        pub truth: Image,
        pub observed: Image,
        pub stars: Vec<(f64, f64, f64)>,
        pub noise: f64,
    }

    pub(crate) fn nebula(x: f64, y: f64, w: f64, h: f64) -> f64 {
        let gx = x / w;
        let gy = y / h;
        let blob =
            |cx: f64, cy: f64, s: f64, a: f64| a * (-((x - cx).powi(2) + (y - cy).powi(2)) / (2.0 * s * s)).exp();
        // Filament: a ridge along a sine curve.
        let ridge_y = 0.55 * h + 18.0 * (x / 40.0).sin();
        let ridge = 0.05 * (-((y - ridge_y).powi(2)) / (2.0 * 6.0f64.powi(2))).exp();
        0.02 + 0.01 * gx + 0.006 * gy + blob(0.3 * w, 0.35 * h, 45.0, 0.08) + blob(0.7 * w, 0.6 * h, 30.0, 0.05) + ridge
    }

    pub(crate) fn scene(w: usize, h: usize, channels: usize, fwhm: f64, noise: f64, seed: u64) -> Scene {
        let mut rng = Rng::new(seed);
        let s2 = 2.0 * (fwhm / astro_stars::FWHM_PER_SIGMA).powi(2);
        let mut stars: Vec<(f64, f64, f64)> = Vec::new();
        for _ in 0..4000 {
            let (x, y) = (rng.range(12.0, w as f64 - 12.0), rng.range(12.0, h as f64 - 12.0));
            if stars.len() < 70 && stars.iter().all(|s| (s.0 - x).hypot(s.1 - y) > 16.0) {
                // Log-uniform peaks from 10σ to ~0.6.
                let peak = (10.0 * noise) * (0.6 / (10.0 * noise)).powf(rng.uniform());
                stars.push((x, y, peak));
            }
        }
        let tint = [1.0, 0.8, 0.6];
        let mut truth = Image::new(w, h, channels);
        let mut observed = Image::new(w, h, channels);
        for (c, &tint_c) in tint.iter().cycle().take(channels).enumerate() {
            let tc = if channels == 3 { tint_c } else { 1.0 };
            for y in 0..h {
                for x in 0..w {
                    let (xf, yf) = (x as f64, y as f64);
                    let t = nebula(xf, yf, w as f64, h as f64) * tc;
                    let mut v = t;
                    for &(sx, sy, a) in &stars {
                        let r2 = (xf - sx).powi(2) + (yf - sy).powi(2);
                        if r2 < 30.0 * s2 {
                            v += a * (-r2 / s2).exp();
                        }
                    }
                    v += noise * rng.gaussian();
                    truth.set(x, y, c, t as f32);
                    observed.set(x, y, c, v as f32);
                }
            }
        }
        Scene { truth, observed, stars, noise }
    }

    #[test]
    fn add_mode_recombination_is_exact() {
        let sc = scene(160, 120, 3, 3.0, 0.002, 1);
        let p = StarRemoveParams::default();
        let r = remove_stars(&sc.observed, &p, &|_| {}, &AtomicBool::new(false)).unwrap();
        let back = recombine(&r.starless, &r.stars, &RecombineParams::default()).unwrap();
        for (a, b) in back.data().iter().zip(sc.observed.data()) {
            assert!((a - b).abs() < 1e-6, "{a} vs {b}");
        }
    }

    #[test]
    fn screen_mode_round_trip() {
        let mut rng = Rng::new(5);
        let n = 64 * 64;
        let starless: Vec<f32> = (0..n).map(|_| rng.range(0.0, 0.9) as f32).collect();
        let stars: Vec<f32> = (0..n).map(|_| rng.range(0.0, 1.0) as f32).collect();
        let s = Image::from_planar(64, 64, 1, starless).unwrap();
        let t = Image::from_planar(64, 64, 1, stars).unwrap();
        let p = RecombineParams { mode: StarsMode::Screen, ..Default::default() };
        let orig = recombine(&s, &t, &p).unwrap();
        let t2 = stars_layer(&orig, &s, StarsMode::Screen).unwrap();
        for (a, b) in t2.data().iter().zip(t.data()) {
            assert!((a - b).abs() < 1e-4, "{a} vs {b}");
        }
        let back = recombine(&s, &t2, &p).unwrap();
        for (a, b) in back.data().iter().zip(orig.data()) {
            assert!((a - b).abs() < 1e-5);
        }
        // Half amount gives something between starless and original.
        let half = recombine(&s, &t, &RecombineParams { amount: 0.5, ..p }).unwrap();
        for ((h, o), l) in half.data().iter().zip(orig.data()).zip(s.data()) {
            assert!(*h >= l - 1e-6 && *h <= o + 1e-6);
        }
        assert!(recombine(&s, &Image::new(3, 3, 1), &RecombineParams::default()).is_err());
    }

    #[test]
    fn reduction_shrinks_fwhm_and_flux() {
        // Star layer: Gaussian stars on zero with a little noise.
        let (w, h) = (200, 160);
        let mut rng = Rng::new(7);
        let fwhm = 4.0;
        let s2 = 2.0 * (fwhm / astro_stars::FWHM_PER_SIGMA).powi(2);
        let mut data = vec![0f32; w * h];
        let mut pos = Vec::new();
        for gy in 0..5 {
            for gx in 0..6 {
                pos.push((
                    20.0 + 32.0 * gx as f64 + rng.range(-3.0, 3.0),
                    20.0 + 30.0 * gy as f64 + rng.range(-3.0, 3.0),
                ));
            }
        }
        for (i, v) in data.iter_mut().enumerate() {
            let (x, y) = ((i % w) as f64, (i / w) as f64);
            for &(sx, sy) in &pos {
                *v += (0.3 * (-((x - sx).powi(2) + (y - sy).powi(2)) / s2).exp()) as f32;
            }
            *v += (0.0005 * rng.gaussian()) as f32;
        }
        let img = Image::from_planar(w, h, 1, data).unwrap();
        let measure = |im: &Image| {
            let d = astro_stars::detect(im, None, &astro_stars::DetectOptions::default());
            let mut f: Vec<f32> = d.stars.iter().map(|s| s.flux as f32).collect();
            (d.stars.len(), d.quality.fwhm, f64::from(astro_core::stats::median_in_place(&mut f)))
        };
        let (n0, f0, fl0) = measure(&img);
        let red = reduce_stars(&img, &ReduceParams { size: 0.6, amount: 1.0, radius: 8 }).unwrap();
        let (n1, f1, fl1) = measure(&red);
        assert!(n1 >= n0 * 9 / 10, "stars lost: {n0} → {n1}");
        assert!((f1 / f0 - 0.6).abs() < 0.12, "FWHM {f0:.2} → {f1:.2}");
        assert!(fl1 < 0.5 * fl0, "flux {fl0} → {fl1}");
        let dim = reduce_stars(&img, &ReduceParams { size: 1.0, amount: 0.5, radius: 8 }).unwrap();
        assert!((dim.data()[1234] - 0.5 * img.data()[1234]).abs() < 1e-7);
        assert!(reduce_stars(&img, &ReduceParams { size: 0.0, ..Default::default() }).is_err());
    }

    #[test]
    fn onnx_backend_without_feature_is_a_clean_error() {
        let p = StarRemoveParams { backend: Backend::Onnx, model: Some("nope.onnx".into()), ..Default::default() };
        let img = Image::new(32, 32, 1);
        let r = remove_stars(&img, &p, &|_| {}, &AtomicBool::new(false));
        assert!(r.is_err());
    }
}
