//! Model-agnostic driver for tile-based star-removal networks (StarNet-compatible I/O).
//!
//! The network sees stretched `[0, 1]` data. For linear input a [`ReversibleStretch`] is applied
//! first and inverted afterwards: an affine map of the full data range onto `[0, 1]` (no
//! clipping, so nothing is lost) followed by the midtones transfer function
//! `MTF(m, x) = (m − 1)x / ((2m − 1)x − m)` with `m` chosen so the median lands at 0.25.
//! `MTF(1 − m, ·)` is its exact inverse. The forward pass is
//! `starless = S⁻¹(net(S(x)))` per tile, blended by [`super::tiling::run_tiled`].
//!
//! The actual inference is a closure (`tensor, [n, a, b, c] shape → output samples`), so the
//! tiling, layout and normalization logic is tested without ONNX Runtime.

use std::sync::atomic::AtomicBool;

use astro_core::Image;
use rayon::prelude::*;

use super::tiling::run_tiled;
use super::{Layout, ModelOutput, Normalization, Progress, StretchMode};
use crate::util::{fill_non_finite, finite_sample, luminance, restore_nan};
use crate::{PostError, Result};

/// Resolved model I/O.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModelSpec {
    /// Spatial tile size.
    pub tile: usize,
    /// Channels the model takes (1 or 3).
    pub channels: usize,
    /// `Nchw` or `Nhwc` (never `Auto`).
    pub layout: Layout,
    pub normalization: Normalization,
    pub output: ModelOutput,
}

/// Midtones transfer function.
#[inline]
pub fn mtf(m: f64, x: f64) -> f64 {
    if x <= 0.0 {
        0.0
    } else if x >= 1.0 {
        1.0
    } else {
        (m - 1.0) * x / ((2.0 * m - 1.0) * x - m)
    }
}

/// Exactly invertible stretch for running models on linear data.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ReversibleStretch {
    pub lo: f64,
    pub scale: f64,
    pub m: f64,
}

impl ReversibleStretch {
    /// Median → 0.25 after mapping `[min(0, lo), max(1, hi)]` onto `[0, 1]`.
    pub fn for_image(img: &Image) -> Self {
        let s = finite_sample(img.data(), 2_000_000);
        let (mut lo, mut hi) = (0f64, 1f64);
        for &v in &s {
            lo = lo.min(f64::from(v));
            hi = hi.max(f64::from(v));
        }
        let scale = hi - lo;
        let mut l = finite_sample(&luminance(img), 1_000_000);
        let med =
            if l.is_empty() { 0.25 } else { (f64::from(astro_core::stats::median_in_place(&mut l)) - lo) / scale };
        let t = 0.25;
        let m = if med > 0.0 && med < t { med * (1.0 - t) / (med + t - 2.0 * t * med) } else { 0.5 };
        Self { lo, scale, m: m.clamp(1e-6, 0.5) }
    }

    pub fn forward(&self, x: f32) -> f32 {
        mtf(self.m, (f64::from(x) - self.lo) / self.scale) as f32
    }

    pub fn inverse(&self, y: f32) -> f32 {
        (mtf(1.0 - self.m, f64::from(y)) * self.scale + self.lo) as f32
    }
}

/// Median luminance below 0.08 ⇒ treat as linear.
pub fn looks_linear(img: &Image) -> bool {
    let mut l = finite_sample(&luminance(img), 1_000_000);
    if l.is_empty() {
        return true;
    }
    astro_core::stats::median_in_place(&mut l) < 0.08
}

/// Run a star-removal network over `img` (any channel count) and return the starless image.
/// `run(tensor, shape)` performs one inference on a batch-1 tensor of the given shape (in the
/// model's layout) and returns the output samples in the same layout, with 1 or `spec.channels`
/// channels.
pub fn run_model<F>(
    img: &Image,
    spec: &ModelSpec,
    overlap: usize,
    stretch: StretchMode,
    mut run: F,
    progress: Progress<'_>,
    cancel: &AtomicBool,
) -> Result<Image>
where
    F: FnMut(&[f32], [usize; 4]) -> Result<Vec<f32>>,
{
    if !(spec.channels == 1 || spec.channels == 3) || spec.layout == Layout::Auto {
        return Err(PostError::InvalidInput(format!("unsupported model input: {} channels", spec.channels)));
    }
    if spec.tile < 8 || 2 * overlap >= spec.tile {
        return Err(PostError::InvalidInput(format!("tile {} too small for overlap {overlap}", spec.tile)));
    }
    let (w, h, c) = (img.width(), img.height(), img.channels());
    let st = match stretch {
        StretchMode::Always => true,
        StretchMode::Never => false,
        StretchMode::Auto => looks_linear(img),
    }
    .then(|| ReversibleStretch::for_image(img));

    // Working copy: NaN filled, stretched, clamped to [0, 1].
    let mut work = img.clone();
    let mut bad = Vec::with_capacity(c);
    for ch in 0..c {
        bad.push(fill_non_finite(work.plane_mut(ch)));
    }
    work.data_mut().par_iter_mut().for_each(|v| {
        let s = if let Some(st) = &st { st.forward(*v) } else { *v };
        *v = s.clamp(0.0, 1.0);
    });

    // Channel groups: the whole image for 3→3 and 1→1; each plane for a mono model on colour.
    let groups: Vec<Image> = if c == spec.channels || (c == 1 && spec.channels == 3) {
        vec![work]
    } else if spec.channels == 1 {
        (0..c).map(|ch| Image::from_planar(w, h, 1, work.plane(ch).to_vec())).collect::<Result<_, _>>()?
    } else {
        return Err(PostError::InvalidInput(format!(
            "a {}-channel model can't process a {c}-channel image",
            spec.channels
        )));
    };

    let tile = spec.tile;
    let tt = tile * tile;
    let mc = spec.channels;
    let shape = match spec.layout {
        Layout::Nhwc => [1, tile, tile, mc],
        _ => [1, mc, tile, tile],
    };
    let (scale, offset) = match spec.normalization {
        Normalization::ZeroOne => (1.0f32, 0.0f32),
        Normalization::MinusOneOne => (2.0, -1.0),
    };
    let n_groups = groups.len();
    let mut outs = Vec::with_capacity(n_groups);
    for (gi, g) in groups.iter().enumerate() {
        let gc = g.channels();
        let sub = |f: f64| progress((gi as f64 + f) / n_groups as f64);
        let mut tensor = vec![0f32; mc * tt];
        let out = run_tiled(
            g,
            tile,
            overlap,
            |t: &[f32]| {
                // Planar tile (gc channels) → model tensor (mc channels).
                for mch in 0..mc {
                    let src = &t[mch.min(gc - 1) * tt..][..tt];
                    for (p, &v) in src.iter().enumerate() {
                        let idx = match spec.layout {
                            Layout::Nhwc => p * mc + mch,
                            _ => mch * tt + p,
                        };
                        tensor[idx] = v * scale + offset;
                    }
                }
                let y = run(&tensor, shape)?;
                let oc = if y.len() == mc * tt {
                    mc
                } else if y.len() == tt {
                    1
                } else {
                    return Err(PostError::Numerical(format!(
                        "model returned {} values for a {tile}x{tile}x{mc} tile",
                        y.len()
                    )));
                };
                let at = |ch: usize, p: usize| -> f32 {
                    let v = match spec.layout {
                        Layout::Nhwc => y[p * oc + ch],
                        _ => y[ch * tt + p],
                    };
                    let v = (v - offset) / scale;
                    if v.is_finite() { v } else { 0.0 }
                };
                // Model output → gc planar channels.
                let mut o = vec![0f32; gc * tt];
                for gch in 0..gc {
                    for p in 0..tt {
                        let v = if gc == 1 && oc == 3 {
                            (at(0, p) + at(1, p) + at(2, p)) / 3.0
                        } else {
                            at(gch.min(oc - 1), p)
                        };
                        let input = t[gch * tt + p];
                        let starless = match spec.output {
                            ModelOutput::Starless => v,
                            ModelOutput::Stars => input - v,
                        };
                        o[gch * tt + p] = starless.clamp(0.0, 1.0);
                    }
                }
                Ok(o)
            },
            &sub,
            cancel,
        )?;
        outs.push(out);
    }
    let mut result = if outs.len() == 1 {
        outs.pop().expect("one group")
    } else {
        let mut data = Vec::with_capacity(w * h * c);
        for o in &outs {
            data.extend_from_slice(o.plane(0));
        }
        Image::from_planar(w, h, c, data)?
    };
    if let Some(st) = &st {
        result.data_mut().par_iter_mut().for_each(|v| *v = st.inverse(*v));
    }
    for (ch, b) in bad.iter().enumerate() {
        restore_nan(result.plane_mut(ch), b);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use astro_core::rng::Rng;

    fn noop(_: f64) {}

    #[test]
    fn stretch_is_invertible() {
        let mut rng = Rng::new(4);
        let data: Vec<f32> = (0..10_000).map(|_| (0.01 + 0.003 * rng.gaussian()) as f32).collect();
        let img = Image::from_planar(100, 100, 1, data).unwrap();
        let st = ReversibleStretch::for_image(&img);
        assert!(st.m < 0.1, "m = {}", st.m);
        assert!(st.lo < 0.0);
        let med = st.forward(0.01);
        assert!((med - 0.25).abs() < 0.03, "median → {med}");
        for &x in img.data() {
            let y = st.forward(x);
            assert!((0.0..=1.0).contains(&y));
            assert!((st.inverse(y) - x).abs() < 2e-6, "{x}");
        }
        assert!(looks_linear(&img));
    }

    fn image(c: usize, seed: u64, level: f64) -> Image {
        let mut rng = Rng::new(seed);
        let (w, h) = (150, 110);
        Image::from_planar(w, h, c, (0..w * h * c).map(|_| (level + 0.01 * rng.uniform()) as f32).collect()).unwrap()
    }

    #[test]
    fn identity_model_round_trips_all_layouts() {
        for (c, mc) in [(1, 1), (1, 3), (3, 3), (3, 1)] {
            for layout in [Layout::Nchw, Layout::Nhwc] {
                for normalization in [Normalization::ZeroOne, Normalization::MinusOneOne] {
                    for (stretch, level) in [(StretchMode::Auto, 0.02), (StretchMode::Never, 0.3)] {
                        let img = image(c, 1, level);
                        let spec =
                            ModelSpec { tile: 64, channels: mc, layout, normalization, output: ModelOutput::Starless };
                        let mut calls = 0;
                        let out = run_model(
                            &img,
                            &spec,
                            8,
                            stretch,
                            |t, shape| {
                                calls += 1;
                                assert_eq!(t.len(), shape.iter().product::<usize>());
                                Ok(t.to_vec())
                            },
                            &noop,
                            &AtomicBool::new(false),
                        )
                        .unwrap();
                        assert!(calls > 0);
                        for (a, b) in out.data().iter().zip(img.data()) {
                            assert!((a - b).abs() < 1e-5, "{c}->{mc} {layout:?} {normalization:?}: {a} vs {b}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn stars_output_and_layout_are_honoured() {
        // A "model" that predicts a constant star layer of 0.1 (in normalized units) in NHWC.
        let img = image(3, 2, 0.4);
        let spec = ModelSpec {
            tile: 32,
            channels: 3,
            layout: Layout::Nhwc,
            normalization: Normalization::ZeroOne,
            output: ModelOutput::Stars,
        };
        let out = run_model(
            &img,
            &spec,
            4,
            StretchMode::Never,
            |t, _| Ok(vec![0.1; t.len()]),
            &noop,
            &AtomicBool::new(false),
        )
        .unwrap();
        for (a, b) in out.data().iter().zip(img.data()) {
            assert!((a - (b - 0.1)).abs() < 1e-5);
        }
        // Channel-specific output in NHWC lands in the right planes.
        let spec = ModelSpec { output: ModelOutput::Starless, ..spec };
        let out = run_model(
            &img,
            &spec,
            4,
            StretchMode::Never,
            |t, _| Ok((0..t.len()).map(|i| (i % 3) as f32 * 0.25).collect()),
            &noop,
            &AtomicBool::new(false),
        )
        .unwrap();
        for ch in 0..3 {
            assert!(out.plane(ch).iter().all(|v| (v - ch as f32 * 0.25).abs() < 1e-5));
        }
        // Wrong output size is an error, NaN survives.
        assert!(
            run_model(&img, &spec, 4, StretchMode::Never, |_, _| Ok(vec![0.0; 5]), &noop, &AtomicBool::new(false))
                .is_err()
        );
        let mut nan = img.clone();
        nan.plane_mut(1)[7] = f32::NAN;
        let out = run_model(&nan, &spec, 4, StretchMode::Never, |t, _| Ok(t.to_vec()), &noop, &AtomicBool::new(false))
            .unwrap();
        assert!(out.plane(1)[7].is_nan());
    }
}
