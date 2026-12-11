//! Shared helpers: boundary handling, separable and direct 2-D convolution, NaN filling,
//! luminance, robust statistics on (sub-sampled) planes and mask blending.

use astro_core::Image;
use astro_core::stats::{MAD_TO_SIGMA, median_in_place};
use rayon::prelude::*;

/// Rec. 709 / sRGB luminance weights for linear RGB.
pub(crate) const REC709: [f32; 3] = [0.2126, 0.7152, 0.0722];

/// Symmetric ("mirror without repeating the edge") boundary index for `i` in a line of `n`.
#[inline]
pub(crate) fn reflect(i: isize, n: usize) -> usize {
    if n == 1 {
        return 0;
    }
    let n = n as isize;
    let period = 2 * (n - 1);
    let mut m = i.rem_euclid(period);
    if m >= n {
        m = period - m;
    }
    m as usize
}

/// Separable convolution of a `w × h` plane with a symmetric odd-length `kernel` whose taps
/// are `step` pixels apart (à trous holes when `step > 1`). Mirror boundaries.
/// `tmp` and `dst` must each hold `w·h` samples.
pub(crate) fn separable_into(
    src: &[f32],
    w: usize,
    h: usize,
    kernel: &[f32],
    step: usize,
    tmp: &mut [f32],
    dst: &mut [f32],
) {
    debug_assert!(kernel.len() % 2 == 1);
    let r = (kernel.len() / 2) as isize;
    let s = step as isize;
    // Horizontal pass on a mirrored, padded copy of each row (vectorizable inner loop).
    tmp.par_chunks_mut(w).zip(src.par_chunks(w)).for_each_init(Vec::new, |pad, (out, row)| {
        let pw = w + 2 * (r * s) as usize;
        pad.clear();
        pad.extend((0..pw as isize).map(|i| row[reflect(i - r * s, w)]));
        out.fill(0.0);
        for (j, &k) in kernel.iter().enumerate() {
            let off = j * step;
            for (o, &v) in out.iter_mut().zip(&pad[off..off + w]) {
                *o += k * v;
            }
        }
    });
    // Vertical pass: each output row is a weighted sum of whole rows.
    let tmp = &*tmp;
    dst.par_chunks_mut(w).enumerate().for_each(|(y, out)| {
        out.fill(0.0);
        for (j, &k) in kernel.iter().enumerate() {
            let yy = reflect(y as isize + (j as isize - r) * s, h);
            for (o, &v) in out.iter_mut().zip(&tmp[yy * w..(yy + 1) * w]) {
                *o += k * v;
            }
        }
    });
}

/// Convenience wrapper around [`separable_into`] allocating the output.
pub(crate) fn separable(src: &[f32], w: usize, h: usize, kernel: &[f32], step: usize) -> Vec<f32> {
    let mut tmp = vec![0f32; w * h];
    let mut dst = vec![0f32; w * h];
    separable_into(src, w, h, kernel, step, &mut tmp, &mut dst);
    dst
}

/// Direct 2-D convolution with a square `(2r+1)²` kernel (row-major). Mirror boundaries.
/// `pad` is scratch space reused between calls.
pub(crate) fn convolve2d_into(
    src: &[f32],
    w: usize,
    h: usize,
    kernel: &[f32],
    r: usize,
    pad: &mut Vec<f32>,
    dst: &mut [f32],
) {
    let k = 2 * r + 1;
    debug_assert_eq!(kernel.len(), k * k);
    let (pw, ph) = (w + 2 * r, h + 2 * r);
    pad.resize(pw * ph, 0.0);
    pad.par_chunks_mut(pw).enumerate().for_each(|(py, prow)| {
        let sy = reflect(py as isize - r as isize, h);
        let row = &src[sy * w..(sy + 1) * w];
        for (px, p) in prow.iter_mut().enumerate() {
            *p = row[reflect(px as isize - r as isize, w)];
        }
    });
    let pad = &*pad;
    dst.par_chunks_mut(w).enumerate().for_each(|(y, out)| {
        out.fill(0.0);
        for ky in 0..k {
            let prow = &pad[(y + ky) * pw..(y + ky + 1) * pw];
            for kx in 0..k {
                let kv = kernel[ky * k + kx];
                if kv == 0.0 {
                    continue;
                }
                for (o, &v) in out.iter_mut().zip(&prow[kx..kx + w]) {
                    *o += kv * v;
                }
            }
        }
    });
}

/// Normalized, pixel-integrated 1-D Gaussian of standard deviation `sigma` (radius ⌈4σ⌉).
pub(crate) fn gaussian_kernel(sigma: f64) -> Vec<f32> {
    let sigma = sigma.max(0.05);
    let r = (4.0 * sigma).ceil().max(1.0) as i64;
    let k = 1.0 / (sigma * std::f64::consts::SQRT_2);
    let taps: Vec<f64> = (-r..=r)
        .map(|i| {
            let d = i as f64;
            0.5 * (astro_core::synth::erf((d + 0.5) * k) - astro_core::synth::erf((d - 0.5) * k))
        })
        .collect();
    let sum: f64 = taps.iter().sum();
    taps.iter().map(|v| (v / sum) as f32).collect()
}

/// Gaussian blur of one plane (σ in pixels); σ ≤ 0 returns a copy.
pub(crate) fn gaussian_blur(src: &[f32], w: usize, h: usize, sigma: f64) -> Vec<f32> {
    if sigma <= 0.0 {
        return src.to_vec();
    }
    separable(src, w, h, &gaussian_kernel(sigma), 1)
}

/// Replace non-finite samples by the median of the finite ones; returns their indices so they
/// can be restored to NaN. An all-NaN plane is filled with zeros.
pub(crate) fn fill_non_finite(plane: &mut [f32]) -> Vec<usize> {
    let bad: Vec<usize> = plane.par_iter().enumerate().filter(|(_, v)| !v.is_finite()).map(|(i, _)| i).collect();
    if bad.is_empty() {
        return bad;
    }
    let fill = robust_location_scale(plane).0;
    let fill = if fill.is_finite() { fill } else { 0.0 };
    for &i in &bad {
        plane[i] = fill;
    }
    bad
}

/// Set the given indices back to NaN.
pub(crate) fn restore_nan(plane: &mut [f32], bad: &[usize]) {
    for &i in bad {
        plane[i] = f32::NAN;
    }
}

/// Finite samples of `plane`, regularly sub-sampled to at most about `max` values.
pub(crate) fn finite_sample(plane: &[f32], max: usize) -> Vec<f32> {
    let step = plane.len().div_ceil(max.max(1)).max(1);
    plane.iter().step_by(step).copied().filter(|v| v.is_finite()).collect()
}

/// Median and MAD-σ of the finite samples of a plane (sub-sampled to ~4 M values).
pub(crate) fn robust_location_scale(plane: &[f32]) -> (f32, f32) {
    let mut v = finite_sample(plane, 4_000_000);
    if v.is_empty() {
        return (f32::NAN, f32::NAN);
    }
    let med = median_in_place(&mut v);
    for x in &mut v {
        *x = (*x - med).abs();
    }
    let mad = median_in_place(&mut v);
    (med, (f64::from(mad) * MAD_TO_SIGMA) as f32)
}

/// Luminance plane: the plane itself for mono, Rec. 709 weights for RGB, the mean otherwise.
pub(crate) fn luminance(img: &Image) -> Vec<f32> {
    let n = img.plane_len();
    match img.channels() {
        1 => img.plane(0).to_vec(),
        3 => {
            let (r, g, b) = (img.plane(0), img.plane(1), img.plane(2));
            let mut out = vec![0f32; n];
            out.par_iter_mut().enumerate().for_each(|(i, o)| {
                *o = REC709[0] * r[i] + REC709[1] * g[i] + REC709[2] * b[i];
            });
            out
        }
        c => {
            let mut out = vec![0f32; n];
            for p in img.planes() {
                out.par_iter_mut().zip(p.par_iter()).for_each(|(o, v)| *o += v / c as f32);
            }
            out
        }
    }
}

/// Mask value for pixel `i` of channel `c` (a one-channel mask applies to every channel).
#[inline]
pub(crate) fn mask_at(mask: &Image, c: usize, i: usize) -> f32 {
    let ch = if mask.channels() == 1 { 0 } else { c.min(mask.channels() - 1) };
    let m = mask.plane(ch)[i];
    if m.is_finite() { m.clamp(0.0, 1.0) } else { 0.0 }
}

/// Check that `mask` matches `img` in size and has 1 or `img.channels()` channels.
pub(crate) fn check_mask(img: &Image, mask: &Image) -> crate::Result<()> {
    if mask.width() != img.width() || mask.height() != img.height() {
        return Err(crate::PostError::InvalidInput(format!(
            "mask is {}x{}, image is {}x{}",
            mask.width(),
            mask.height(),
            img.width(),
            img.height()
        )));
    }
    if mask.channels() != 1 && mask.channels() != img.channels() {
        return Err(crate::PostError::InvalidInput(format!(
            "mask has {} channels, image has {}",
            mask.channels(),
            img.channels()
        )));
    }
    Ok(())
}

/// `original·(1 − m) + processed·m`, written into `processed`. NaN in either image stays NaN.
pub(crate) fn blend_with_mask(original: &Image, processed: &mut Image, mask: &Image) -> crate::Result<()> {
    check_mask(original, mask)?;
    for c in 0..original.channels() {
        let o = original.plane(c);
        processed.plane_mut(c).par_iter_mut().enumerate().for_each(|(i, p)| {
            let m = mask_at(mask, c, i);
            *p = o[i] * (1.0 - m) + *p * m;
        });
    }
    Ok(())
}

/// Apply a point-wise transfer function to every sample (NaN handling is up to `f`).
pub(crate) fn map_pixels(img: &Image, f: impl Fn(f32) -> f32 + Sync) -> Image {
    let mut out = img.clone();
    out.data_mut().par_iter_mut().for_each(|v| *v = f(*v));
    out
}

/// Separable grey-scale erosion (running minimum over a `(2r+1)²` square). Mirror boundaries.
pub(crate) fn min_filter(src: &[f32], w: usize, h: usize, r: usize) -> Vec<f32> {
    if r == 0 {
        return src.to_vec();
    }
    let ri = r as isize;
    let mut tmp = vec![0f32; w * h];
    tmp.par_chunks_mut(w).zip(src.par_chunks(w)).for_each(|(out, row)| {
        for (x, o) in out.iter_mut().enumerate() {
            let mut m = f32::INFINITY;
            for d in -ri..=ri {
                m = m.min(row[reflect(x as isize + d, w)]);
            }
            *o = m;
        }
    });
    let mut dst = vec![0f32; w * h];
    let tmp = &tmp;
    dst.par_chunks_mut(w).enumerate().for_each(|(y, out)| {
        out.fill(f32::INFINITY);
        for d in -ri..=ri {
            let yy = reflect(y as isize + d, h);
            for (o, &v) in out.iter_mut().zip(&tmp[yy * w..(yy + 1) * w]) {
                *o = o.min(v);
            }
        }
    });
    dst
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reflect_indices() {
        let got: Vec<usize> = (-3..8).map(|i| reflect(i, 5)).collect();
        assert_eq!(got, vec![3, 2, 1, 0, 1, 2, 3, 4, 3, 2, 1]);
        assert_eq!(reflect(-7, 1), 0);
        // Far outside still lands inside.
        assert!(reflect(1000, 3) < 3);
    }

    #[test]
    fn convolution_preserves_constant_and_matches_direct() {
        let (w, h) = (17, 11);
        let src: Vec<f32> = (0..w * h).map(|i| ((i * 37) % 23) as f32).collect();
        let k = gaussian_kernel(1.3);
        let sep = separable(&src, w, h, &k, 1);
        let r = k.len() / 2;
        let k2: Vec<f32> = (0..k.len() * k.len()).map(|i| k[i / k.len()] * k[i % k.len()]).collect();
        let mut direct = vec![0f32; w * h];
        convolve2d_into(&src, w, h, &k2, r, &mut Vec::new(), &mut direct);
        for (a, b) in sep.iter().zip(&direct) {
            assert!((a - b).abs() < 1e-3, "{a} vs {b}");
        }
        let flat = separable(&[2.5; 64], 8, 8, &k, 2);
        assert!(flat.iter().all(|v| (v - 2.5).abs() < 1e-5));
        assert!((k.iter().sum::<f32>() - 1.0).abs() < 1e-6);
    }

    #[test]
    fn nan_fill_and_restore() {
        let mut p = vec![1.0, f32::NAN, 3.0, f32::INFINITY, 2.0];
        let bad = fill_non_finite(&mut p);
        assert_eq!(bad, vec![1, 3]);
        assert_eq!(p, vec![1.0, 2.0, 3.0, 2.0, 2.0]);
        restore_nan(&mut p, &bad);
        assert!(p[1].is_nan() && p[3].is_nan());
    }

    #[test]
    fn erosion() {
        let src = vec![5.0, 5.0, 1.0, 5.0, 5.0, 5.0];
        let out = min_filter(&src, 6, 1, 1);
        assert_eq!(out, vec![5.0, 1.0, 1.0, 1.0, 5.0, 5.0]);
    }
}
