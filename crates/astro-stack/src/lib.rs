//! Image integration: normalization, pixel rejection, weighting, and drizzle.
//!
//! [`integrate`] streams row blocks from any [`FrameSource`], so memory stays bounded by
//! `IntegrationOptions::memory_mb` however many frames are stacked. Missing samples (NaN, e.g.
//! outside a registered frame's footprint) are ignored per pixel.

pub mod drizzle;
pub mod noise;
pub mod rejection;
pub mod source;

pub use drizzle::{Drizzle, DrizzleOptions};
pub use noise::FrameStats;
pub use rejection::Rejection;
pub use source::{CacheSource, FrameSource, MemorySource};

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use astro_core::Image;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Debug, thiserror::Error)]
pub enum StackError {
    #[error("{0}: {1}")]
    Io(PathBuf, std::io::Error),
    #[error("read failed: {0}")]
    Read(#[from] std::io::Error),
    #[error("{0}")]
    Mismatch(String),
    #[error("no frames to integrate")]
    Empty,
    #[error("cancelled")]
    Cancelled,
}

pub type Result<T, E = StackError> = std::result::Result<T, E>;

/// How frames are matched to the reference before rejection and averaging.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Normalization {
    /// Bias and dark masters.
    None,
    /// Match the median (background level).
    Additive,
    /// Match the median by scaling (flats).
    Multiplicative,
    /// Match median and dispersion: `(v − mᵢ)·(s_ref/sᵢ) + m_ref` (lights).
    #[default]
    AdditiveScaling,
}

/// Frame weights.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Weighting {
    Equal,
    /// Inverse variance of the normalized frame noise (Starck & Murtagh 1998 noise estimate).
    #[default]
    Noise,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct IntegrationOptions {
    pub normalization: Normalization,
    pub rejection: Rejection,
    pub weighting: Weighting,
    /// Frame whose statistics the others are normalized to.
    pub reference: usize,
    /// Budget for the row-block buffer.
    pub memory_mb: usize,
}

impl Default for IntegrationOptions {
    fn default() -> Self {
        Self {
            normalization: Normalization::default(),
            rejection: Rejection::default(),
            weighting: Weighting::default(),
            reference: 0,
            memory_mb: 1024,
        }
    }
}

/// Integration result.
#[derive(Clone, Debug)]
pub struct Integration {
    pub image: Image,
    /// Normalized weight of each frame (mean over channels; sums to 1).
    pub weights: Vec<f64>,
    /// Fraction of samples rejected below / above, per channel.
    pub rejected_low: Vec<f64>,
    pub rejected_high: Vec<f64>,
    /// Per-frame, per-channel `(offset, scale)` with `normalized = v·scale + offset`.
    pub normalization: Vec<Vec<(f64, f64)>>,
}

/// Per-frame linear normalization `v·a + b` for each channel.
pub fn normalization_coefficients(stats: &[FrameStats], mode: Normalization, reference: usize) -> Vec<Vec<(f64, f64)>> {
    let r = &stats[reference.min(stats.len().saturating_sub(1))];
    stats
        .iter()
        .map(|s| {
            (0..s.location.len())
                .map(|c| {
                    let (m, sc) = (s.location[c], s.scale[c]);
                    let (mr, scr) = (r.location[c], r.scale[c]);
                    match mode {
                        Normalization::None => (1.0, 0.0),
                        Normalization::Additive => (1.0, mr - m),
                        Normalization::Multiplicative => {
                            if m.abs() > 0.0 {
                                (mr / m, 0.0)
                            } else {
                                (1.0, 0.0)
                            }
                        }
                        Normalization::AdditiveScaling => {
                            let k = if sc > 0.0 { scr / sc } else { 1.0 };
                            (k, mr - m * k)
                        }
                    }
                })
                .collect()
        })
        .collect()
}

/// Per-frame, per-channel weights (not yet normalized).
pub fn frame_weights(
    stats: &[FrameStats],
    coeffs: &[Vec<(f64, f64)>],
    mode: Weighting,
    extra: Option<&[f64]>,
) -> Vec<Vec<f64>> {
    stats
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let e = extra.and_then(|x| x.get(i)).copied().unwrap_or(1.0);
            (0..s.noise.len())
                .map(|c| match mode {
                    Weighting::Equal => e,
                    Weighting::Noise => {
                        let n = s.noise[c] * coeffs[i][c].0.abs();
                        if n > 0.0 { e / (n * n) } else { e }
                    }
                })
                .collect()
        })
        .collect()
}

/// Integrate all frames of `src`. `stats[i]` describes frame `i`; `extra_weights` multiplies the
/// computed weights (e.g. from a quality score). `progress` receives 0..1.
pub fn integrate(
    src: &dyn FrameSource,
    stats: &[FrameStats],
    opts: &IntegrationOptions,
    extra_weights: Option<&[f64]>,
    progress: &(dyn Fn(f64) + Sync),
    cancel: &AtomicBool,
) -> Result<Integration> {
    let n = src.len();
    if n == 0 {
        return Err(StackError::Empty);
    }
    if stats.len() != n {
        return Err(StackError::Mismatch(format!("{} frames but {} stats", n, stats.len())));
    }
    let (w, h, ch) = (src.width(), src.height(), src.channels());
    let coeffs = normalization_coefficients(stats, opts.normalization, opts.reference);
    let raw_w = frame_weights(stats, &coeffs, opts.weighting, extra_weights);

    let bytes_per_row = n * w * 4;
    let block = ((opts.memory_mb.max(16) << 20) / bytes_per_row.max(1)).clamp(1, h.max(1));
    let blocks_per_channel = h.div_ceil(block);
    let total_blocks = (blocks_per_channel * ch).max(1);

    let mut out = Image::new(w, h, ch);
    let mut rej_low = vec![0u64; ch];
    let mut rej_high = vec![0u64; ch];
    let mut buf = vec![0f32; n * block * w];
    let mut done = 0;

    for c in 0..ch {
        let weights: Vec<f32> = raw_w.iter().map(|fw| fw[c] as f32).collect();
        let norm: Vec<(f32, f32)> = coeffs.iter().map(|fc| (fc[c].0 as f32, fc[c].1 as f32)).collect();
        for y0 in (0..h).step_by(block) {
            if cancel.load(Ordering::Relaxed) {
                return Err(StackError::Cancelled);
            }
            let rows = block.min(h - y0);
            let span = rows * w;
            buf[..n * span].par_chunks_mut(span).enumerate().try_for_each(|(f, chunk)| {
                src.read_rows(f, c, y0, rows, chunk)?;
                let (a, b) = norm[f];
                if a != 1.0 || b != 0.0 {
                    for v in chunk.iter_mut() {
                        *v = *v * a + b;
                    }
                }
                Ok::<_, std::io::Error>(())
            })?;

            let block_buf = &buf[..n * span];
            let plane = &mut out.plane_mut(c)[y0 * w..(y0 + rows) * w];
            let (lo, hi) = plane
                .par_chunks_mut(w)
                .enumerate()
                .map_init(
                    || (Vec::with_capacity(n), Vec::with_capacity(n), Vec::with_capacity(n), Vec::with_capacity(n)),
                    |(vals, wts, keep, scratch), (r, row)| {
                        let (mut lo, mut hi) = (0u64, 0u64);
                        for (x, o) in row.iter_mut().enumerate() {
                            vals.clear();
                            wts.clear();
                            for f in 0..n {
                                let v = block_buf[f * span + r * w + x];
                                if v.is_finite() {
                                    vals.push(v);
                                    wts.push(weights[f]);
                                }
                            }
                            if vals.is_empty() {
                                *o = f32::NAN;
                                continue;
                            }
                            keep.clear();
                            keep.resize(vals.len(), true);
                            let rj = rejection::reject(
                                opts.rejection,
                                rejection::PixelStack { values: vals, keep, scratch },
                            );
                            lo += u64::from(rj.low);
                            hi += u64::from(rj.high);
                            let (mut sum, mut sw) = (0f64, 0f64);
                            for ((v, wt), k) in vals.iter().zip(wts.iter()).zip(keep.iter()) {
                                if *k {
                                    sum += f64::from(*v) * f64::from(*wt);
                                    sw += f64::from(*wt);
                                }
                            }
                            *o = if sw > 0.0 { (sum / sw) as f32 } else { f32::NAN };
                        }
                        (lo, hi)
                    },
                )
                .reduce(|| (0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
            rej_low[c] += lo;
            rej_high[c] += hi;
            done += 1;
            progress(done as f64 / total_blocks as f64);
        }
    }

    let samples = (n * w * h) as f64;
    let mean_w: Vec<f64> = raw_w.iter().map(|fw| fw.iter().sum::<f64>() / fw.len().max(1) as f64).collect();
    let total: f64 = mean_w.iter().sum();
    Ok(Integration {
        image: out,
        weights: mean_w.iter().map(|v| if total > 0.0 { v / total } else { 1.0 / n as f64 }).collect(),
        rejected_low: rej_low.iter().map(|v| *v as f64 / samples).collect(),
        rejected_high: rej_high.iter().map(|v| *v as f64 / samples).collect(),
        normalization: coeffs,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use astro_core::rng::Rng;

    fn frames(n: usize, w: usize, h: usize) -> Vec<Image> {
        (0..n)
            .map(|i| {
                let mut rng = Rng::new(i as u64 + 1);
                let offset = 0.01 * i as f32; // sky level varies frame to frame
                let noise = if i % 2 == 0 { 0.01 } else { 0.02 };
                let data = (0..w * h)
                    .map(|p| {
                        // Mostly sky, as in real lights, with a bright patch on the right.
                        let signal = if (p % w) >= w - w / 8 { 0.3 } else { 0.1 };
                        signal + offset + (noise * rng.gaussian()) as f32
                    })
                    .collect();
                Image::from_planar(w, h, 1, data).unwrap()
            })
            .collect()
    }

    #[test]
    fn removes_satellite_and_normalizes() {
        let (w, h) = (64, 48);
        let mut fr = frames(20, w, h);
        for x in 0..w {
            fr[5].set(x, 20, 0, 5.0); // a satellite trail
        }
        let stats: Vec<FrameStats> = fr.iter().map(FrameStats::compute).collect();
        let src = MemorySource::new(&fr).unwrap();
        // Frames differ in noise at equal signal, so match background level only.
        let opts = IntegrationOptions { memory_mb: 16, normalization: Normalization::Additive, ..Default::default() };
        let res = integrate(&src, &stats, &opts, None, &|_| {}, &AtomicBool::new(false)).unwrap();
        let img = &res.image;
        let trail_row: f32 = (0..w).map(|x| img.get(x, 20, 0)).sum::<f32>() / w as f32;
        let other_row: f32 = (0..w).map(|x| img.get(x, 10, 0)).sum::<f32>() / w as f32;
        assert!((trail_row - other_row).abs() < 0.01, "{trail_row} vs {other_row}");
        // Reference is frame 0: offset 0.
        assert!((img.get(5, 5, 0) - 0.1).abs() < 0.02 && (img.get(60, 5, 0) - 0.3).abs() < 0.02);
        // Low-noise frames get ~4× the weight of noisy ones.
        assert!(res.weights[0] / res.weights[1] > 3.0, "{:?}", &res.weights[..2]);
        assert!(res.rejected_high[0] > 0.0);
    }

    #[test]
    fn scaling_compensates_transparency() {
        // Frame 1 has 70 % transparency (signal and its noise scaled) and more sky glow.
        let (w, h) = (80, 60);
        let make = |seed: u64, t: f32, sky: f32| {
            let mut rng = Rng::new(seed);
            let data = (0..w * h)
                .map(|p| {
                    let signal = if (p % w) >= w - w / 8 { 0.2 } else { 0.0 };
                    t * (0.1 + signal + (0.01 * rng.gaussian()) as f32) + sky
                })
                .collect();
            Image::from_planar(w, h, 1, data).unwrap()
        };
        let fr = vec![make(1, 1.0, 0.0), make(2, 0.7, 0.05), make(3, 1.0, 0.0)];
        let stats: Vec<FrameStats> = fr.iter().map(FrameStats::compute).collect();
        let coeffs = normalization_coefficients(&stats, Normalization::AdditiveScaling, 0);
        assert!((coeffs[1][0].0 - 1.0 / 0.7).abs() < 0.08, "{:?}", coeffs[1]);
        let opts = IntegrationOptions { rejection: Rejection::None, ..Default::default() };
        let res =
            integrate(&MemorySource::new(&fr).unwrap(), &stats, &opts, None, &|_| {}, &AtomicBool::new(false)).unwrap();
        let bright: f32 = (0..h).map(|y| res.image.get(w - 2, y, 0)).sum::<f32>() / h as f32;
        assert!((bright - 0.3).abs() < 0.01, "{bright}");
    }

    #[test]
    fn missing_samples_and_cancel() {
        let (w, h) = (16, 16);
        let mut fr = frames(5, w, h);
        for f in &mut fr {
            f.set(0, 0, 0, f32::NAN);
        }
        let stats: Vec<FrameStats> = fr.iter().map(FrameStats::compute).collect();
        let src = MemorySource::new(&fr).unwrap();
        let res =
            integrate(&src, &stats, &IntegrationOptions::default(), None, &|_| {}, &AtomicBool::new(false)).unwrap();
        assert!(res.image.get(0, 0, 0).is_nan());
        assert!(res.image.get(1, 0, 0).is_finite());
        let err = integrate(&src, &stats, &IntegrationOptions::default(), None, &|_| {}, &AtomicBool::new(true));
        assert!(matches!(err, Err(StackError::Cancelled)));
    }

    #[test]
    fn cache_source_matches_memory() {
        let dir = tempfile::tempdir().unwrap();
        let fr = frames(6, 40, 30);
        let paths: Vec<PathBuf> = fr
            .iter()
            .enumerate()
            .map(|(i, f)| {
                let p = dir.path().join(format!("{i}.f32"));
                source::write_cache(&p, f).unwrap();
                p
            })
            .collect();
        assert_eq!(source::read_cache(&paths[2]).unwrap().data(), fr[2].data());
        let stats: Vec<FrameStats> = fr.iter().map(FrameStats::compute).collect();
        let opts = IntegrationOptions { memory_mb: 16, ..Default::default() };
        let a =
            integrate(&MemorySource::new(&fr).unwrap(), &stats, &opts, None, &|_| {}, &AtomicBool::new(false)).unwrap();
        let b = integrate(&CacheSource::open(&paths).unwrap(), &stats, &opts, None, &|_| {}, &AtomicBool::new(false))
            .unwrap();
        assert_eq!(a.image.data(), b.image.data());
    }
}
