//! Resampling an image onto another pixel grid through a geometric transform.

use std::f64::consts::PI;
use std::sync::OnceLock;

use astro_core::Image;
use astro_core::geom::Transform;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

/// Interpolation kernel for [`resample`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Interpolation {
    /// Nearest source pixel. Preserves values exactly (masks, hot-pixel maps); jagged.
    Nearest,
    /// 2×2 linear interpolation. No overshoot, but smooths noise and blurs stars.
    Bilinear,
    /// 4×4 cubic convolution, Keys (1981, IEEE Trans. ASSP 29, 1153) with `a = −0.5`.
    Bicubic,
    /// 6×6 Lanczos-3 windowed sinc (Duchon 1979, J. Appl. Meteorology 18, 1016), with
    /// anti-ringing clamping (see [`resample`]). Best preserves star profiles and noise.
    #[default]
    Lanczos3,
}

/// Resample `src` onto a `out_w × out_h` reference grid: output pixel `(u, v)` takes `src` at
/// `from_ref(u, v)`, for every channel.
///
/// * Values are interpolated, not flux-scaled: surface brightness is preserved (a constant
///   image stays constant) and total flux changes by the transform's area scale, as in
///   PixInsight's StarAlignment and Siril.
/// * Output pixels whose source position lies more than half a pixel outside `src` are NaN.
/// * Non-finite source samples are treated as missing: kernel weights are renormalised over
///   the finite samples, so a NaN never spreads beyond the kernel support. If the remaining
///   signed weight falls below half the kernel's total (only far, partly negative lobes left),
///   the sample uses absolute weights instead, a positive average of what is available. With no
///   finite sample in the support the result is NaN. Kernel taps beyond the image border
///   replicate the edge pixel.
/// * **Lanczos-3 clamping.** The windowed sinc rings (overshoots and undershoots by up to ~13%
///   of a step) next to sharp features such as undersampled stars, which shows up as dark halos
///   after stacking. The interpolated value is therefore clamped to the `[min, max]` of the 2×2
///   source pixels surrounding the sample point (the bilinear footprint, as in the
///   "anti-ringing" of libplacebo/mpv). This removes ringing completely; the cost is that a
///   smooth maximum lying between pixels is flattened to the brightest of its four neighbours
///   (a relative error ≈ (kΔ)²/8 for spatial frequency k, i.e. < 0.5% for features wider than
///   ~4 px) — chosen over PixInsight's threshold-based clamp because it needs no data-scale
///   dependent parameter. Bicubic is not clamped.
///
/// Rows are processed in parallel with rayon.
///
/// # Panics
/// If `out_w` or `out_h` is zero.
pub fn resample(src: &Image, from_ref: &Transform, out_w: usize, out_h: usize, interp: Interpolation) -> Image {
    let mut out = Image::new(out_w, out_h, src.channels());
    let lut = lanczos_table();
    for c in 0..src.channels() {
        let plane = Plane { data: src.plane(c), w: src.width(), h: src.height() };
        out.plane_mut(c).par_chunks_mut(out_w).enumerate().for_each(|(v, row)| {
            for (u, px) in row.iter_mut().enumerate() {
                let (x, y) = from_ref.apply(u as f64, v as f64);
                *px = plane.sample(x, y, interp, lut);
            }
        });
    }
    out
}

/// Samples per unit of the tabulated Lanczos kernel. Linear interpolation in the table is
/// accurate to ~1e-7, far below `f32` image precision.
const LUT_RES: usize = 4096;

/// Lanczos-3 kernel `L(t) = sinc(t)·sinc(t/3)` tabulated on `t ∈ [0, 3]` (plus one guard entry).
/// Integer `t` are stored exactly (1, 0, 0, 0), so integer shifts reproduce the source exactly.
fn lanczos_table() -> &'static [f32] {
    static TABLE: OnceLock<Vec<f32>> = OnceLock::new();
    TABLE.get_or_init(|| {
        (0..=3 * LUT_RES + 1)
            .map(|i| {
                if i == 0 {
                    1.0
                } else if i % LUT_RES == 0 || i >= 3 * LUT_RES {
                    0.0
                } else {
                    let pt = PI * i as f64 / LUT_RES as f64;
                    (3.0 * pt.sin() * (pt / 3.0).sin() / (pt * pt)) as f32
                }
            })
            .collect()
    })
}

#[inline]
fn lanczos(lut: &[f32], t: f64) -> f32 {
    let s = t.abs() * LUT_RES as f64;
    let i = s as usize;
    if i >= 3 * LUT_RES {
        return 0.0;
    }
    let frac = (s - i as f64) as f32;
    lut[i] + frac * (lut[i + 1] - lut[i])
}

/// Keys cubic convolution kernel with `a = −0.5`.
#[inline]
fn keys(t: f64) -> f32 {
    const A: f64 = -0.5;
    let t = t.abs();
    let w = if t <= 1.0 {
        ((A + 2.0) * t - (A + 3.0)) * t * t + 1.0
    } else if t < 2.0 {
        ((A * t - 5.0 * A) * t + 8.0 * A) * t - 4.0 * A
    } else {
        0.0
    };
    w as f32
}

/// One channel of the source image.
struct Plane<'a> {
    data: &'a [f32],
    w: usize,
    h: usize,
}

impl Plane<'_> {
    #[inline]
    fn sample(&self, x: f64, y: f64, interp: Interpolation, lut: &[f32]) -> f32 {
        let (wf, hf) = (self.w as f64, self.h as f64);
        // Negated test so NaN coordinates also land outside.
        if !(x >= -0.5 && x <= wf - 0.5 && y >= -0.5 && y <= hf - 0.5) {
            return f32::NAN;
        }
        match interp {
            Interpolation::Nearest => {
                let ix = (x.round().max(0.0) as usize).min(self.w - 1);
                let iy = (y.round().max(0.0) as usize).min(self.h - 1);
                self.data[iy * self.w + ix]
            }
            Interpolation::Bilinear => self.convolve::<2>(x, y, |f| [(1.0 - f) as f32, f as f32], false),
            Interpolation::Bicubic => {
                self.convolve::<4>(x, y, |f| [keys(1.0 + f), keys(f), keys(1.0 - f), keys(2.0 - f)], false)
            }
            Interpolation::Lanczos3 => self.convolve::<6>(
                x,
                y,
                |f| {
                    [
                        lanczos(lut, 2.0 + f),
                        lanczos(lut, 1.0 + f),
                        lanczos(lut, f),
                        lanczos(lut, 1.0 - f),
                        lanczos(lut, 2.0 - f),
                        lanczos(lut, 3.0 - f),
                    ]
                },
                true,
            ),
        }
    }

    /// Separable `N × N` convolution around `(x, y)`. `kernel(f)` returns the weights of taps
    /// `floor(x) − (N/2 − 1) .. floor(x) + N/2` for fractional offset `f = x − floor(x)`.
    #[inline(always)]
    fn convolve<const N: usize>(&self, x: f64, y: f64, kernel: impl Fn(f64) -> [f32; N], clamp: bool) -> f32 {
        let (xf, yf) = (x.floor(), y.floor());
        let (wx, wy) = (kernel(x - xf), kernel(y - yf));
        let half = (N / 2 - 1) as isize;
        let (sx, sy) = (xf as isize - half, yf as isize - half);
        let total = wx.iter().sum::<f32>() * wy.iter().sum::<f32>();

        let interior = sx >= 0 && sy >= 0 && sx as usize + N <= self.w && sy as usize + N <= self.h;
        let mut value = f32::NAN;
        if interior {
            // Fast path: a non-finite sum means some sample was not finite.
            let (sx, sy) = (sx as usize, sy as usize);
            let mut acc = 0f32;
            for (j, &wyj) in wy.iter().enumerate() {
                let row = &self.data[(sy + j) * self.w + sx..][..N];
                let mut r = 0f32;
                for (&wxi, &s) in wx.iter().zip(row) {
                    r += wxi * s;
                }
                acc += wyj * r;
            }
            value = acc / total;
        }
        if !value.is_finite() {
            value = self.convolve_missing(sx, sy, &wx, &wy, total);
        }
        if clamp && value.is_finite() {
            value = self.clamp_to_neighbours(xf, yf, value);
        }
        value
    }

    /// Slow path: border taps replicate the edge, non-finite samples are skipped.
    #[cold]
    fn convolve_missing<const N: usize>(&self, sx: isize, sy: isize, wx: &[f32; N], wy: &[f32; N], total: f32) -> f32 {
        let (mut s, mut ws, mut sa, mut wa) = (0f64, 0f64, 0f64, 0f64);
        for (j, &wyj) in wy.iter().enumerate() {
            let yy = (sy + j as isize).clamp(0, self.h as isize - 1) as usize;
            for (i, &wxi) in wx.iter().enumerate() {
                let xx = (sx + i as isize).clamp(0, self.w as isize - 1) as usize;
                let v = self.data[yy * self.w + xx];
                if !v.is_finite() {
                    continue;
                }
                let wgt = f64::from(wxi) * f64::from(wyj);
                s += wgt * f64::from(v);
                ws += wgt;
                sa += wgt.abs() * f64::from(v);
                wa += wgt.abs();
            }
        }
        if ws >= 0.5 * f64::from(total) {
            (s / ws) as f32
        } else if wa > 0.0 {
            (sa / wa) as f32
        } else {
            f32::NAN
        }
    }

    /// Clamp `value` to the range of the finite 2×2 source pixels around the sample point.
    #[inline]
    fn clamp_to_neighbours(&self, xf: f64, yf: f64, value: f32) -> f32 {
        let x0 = (xf.max(0.0) as usize).min(self.w - 1);
        let y0 = (yf.max(0.0) as usize).min(self.h - 1);
        let (x1, y1) = ((x0 + 1).min(self.w - 1), (y0 + 1).min(self.h - 1));
        let (mut lo, mut hi) = (f32::INFINITY, f32::NEG_INFINITY);
        for (xx, yy) in [(x0, y0), (x1, y0), (x0, y1), (x1, y1)] {
            let v = self.data[yy * self.w + xx];
            if v.is_finite() {
                lo = lo.min(v);
                hi = hi.max(v);
            }
        }
        if lo <= hi { value.clamp(lo, hi) } else { value }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use astro_core::rng::Rng;

    const ALL: [Interpolation; 4] =
        [Interpolation::Nearest, Interpolation::Bilinear, Interpolation::Bicubic, Interpolation::Lanczos3];

    fn random_image(w: usize, h: usize, c: usize, seed: u64) -> Image {
        let mut rng = Rng::new(seed);
        Image::from_planar(w, h, c, (0..w * h * c).map(|_| rng.uniform() as f32).collect()).unwrap()
    }

    fn smooth(x: f64, y: f64) -> f64 {
        0.5 + 0.2 * (0.11 * x + 0.3).sin() * (0.07 * y - 0.2).cos() + 0.001 * x
    }

    fn smooth_image(w: usize, h: usize) -> Image {
        let data = (0..h).flat_map(|y| (0..w).map(move |x| smooth(x as f64, y as f64) as f32)).collect();
        Image::from_planar(w, h, 1, data).unwrap()
    }

    #[test]
    fn kernels_are_partitions_of_unity_and_interpolating() {
        let lut = lanczos_table();
        assert_eq!(lanczos(lut, 0.0), 1.0);
        for t in [1.0, 2.0, 3.0, 3.5, -1.0] {
            assert_eq!(lanczos(lut, t), 0.0);
        }
        let exact = |t: f64| 3.0 * (PI * t).sin() * (PI * t / 3.0).sin() / (PI * t).powi(2);
        for t in [0.1, 0.5, 1.37, 2.9] {
            assert!((f64::from(lanczos(lut, t)) - exact(t)).abs() < 1e-6);
        }
        for f in [0.0, 0.25, 0.5, 0.9] {
            let k: f32 = [keys(1.0 + f), keys(f), keys(1.0 - f), keys(2.0 - f)].iter().sum();
            assert!((k - 1.0).abs() < 1e-6);
        }
        assert_eq!((keys(0.0), keys(1.0), keys(2.0)), (1.0, 0.0, 0.0));
    }

    #[test]
    fn identity_reproduces_image() {
        let src = random_image(37, 23, 3, 1);
        for interp in ALL {
            let out = resample(&src, &Transform::IDENTITY, 37, 23, interp);
            assert_eq!(out, src, "{interp:?}");
        }
    }

    #[test]
    fn integer_shift_is_exact_and_nan_outside() {
        let src = random_image(40, 30, 1, 2);
        // Output (u, v) takes src at (u + 3, v − 2).
        let out = resample(&src, &Transform::translation(3.0, -2.0), 40, 30, Interpolation::Lanczos3);
        for v in 0..30 {
            for u in 0..40 {
                let got = out.get(u, v, 0);
                if u + 3 < 40 && v >= 2 {
                    assert_eq!(got, src.get(u + 3, v - 2, 0), "({u}, {v})");
                } else {
                    assert!(got.is_nan(), "({u}, {v}) = {got}");
                }
            }
        }
    }

    #[test]
    fn footprint_edge_is_half_a_pixel() {
        let src = Image::from_planar(4, 4, 1, vec![1.0; 16]).unwrap();
        for interp in ALL {
            // x = u − 0.5: u = 0 maps to −0.5 (inside), shifting a hair more is outside.
            let out = resample(&src, &Transform::translation(-0.5, 0.0), 4, 4, interp);
            assert!((out.get(0, 1, 0) - 1.0).abs() < 1e-6, "{interp:?}");
            let out = resample(&src, &Transform::translation(-0.5001, 0.0), 4, 4, interp);
            assert!(out.get(0, 1, 0).is_nan(), "{interp:?}");
            assert!((out.get(1, 1, 0) - 1.0).abs() < 1e-6, "{interp:?}");
        }
    }

    #[test]
    fn subpixel_shift_of_smooth_image() {
        let (w, h) = (96, 80);
        let src = smooth_image(w, h);
        let t = Transform::similarity(1.0, 0.0, 0.37, -0.61);
        // Error bounds: Lanczos is limited by its anti-ringing clamp at the extrema, bicubic by
        // its O(h³) accuracy, bilinear by O(h²).
        for (interp, tol) in
            [(Interpolation::Lanczos3, 1.5e-3), (Interpolation::Bicubic, 1.5e-3), (Interpolation::Bilinear, 4e-3)]
        {
            let out = resample(&src, &t, w, h, interp);
            let mut worst: f64 = 0.0;
            let mut rms = 0.0;
            let mut n = 0.0;
            for v in 4..h - 4 {
                for u in 4..w - 4 {
                    let (x, y) = t.apply(u as f64, v as f64);
                    let e = (f64::from(out.get(u, v, 0)) - smooth(x, y)).abs();
                    worst = worst.max(e);
                    rms += e * e;
                    n += 1.0;
                }
            }
            let rms = (rms / n).sqrt();
            assert!(worst < tol, "{interp:?}: max error {worst}");
            if interp == Interpolation::Lanczos3 {
                assert!(rms < 2e-4, "Lanczos rms error {rms}");
            }
        }
    }

    #[test]
    fn constant_image_is_preserved_under_rotation() {
        let src = Image::from_planar(50, 40, 2, vec![0.37; 4000]).unwrap();
        let t = Transform::similarity(1.02, 0.4, 8.0, -6.0);
        for interp in ALL {
            let out = resample(&src, &t, 60, 45, interp);
            let mut finite = 0;
            for &v in out.data() {
                if v.is_finite() {
                    assert!((v - 0.37).abs() < 1e-6, "{interp:?}: {v}");
                    finite += 1;
                }
            }
            assert!(finite > 2000, "{interp:?}: {finite} finite pixels");
        }
    }

    #[test]
    fn nan_does_not_spread_beyond_support() {
        let mut src = smooth_image(30, 30);
        src.set(15, 15, 0, f32::NAN);
        let t = Transform::translation(0.4, 0.3);
        for interp in ALL {
            let out = resample(&src, &t, 30, 30, interp);
            for v in 0..29 {
                for u in 0..29 {
                    let got = out.get(u, v, 0);
                    if interp == Interpolation::Nearest && (u, v) == (15, 15) {
                        assert!(got.is_nan());
                    } else {
                        assert!(got.is_finite(), "{interp:?} ({u}, {v})");
                        // Renormalised values stay close to the smooth truth.
                        let (x, y) = t.apply(u as f64, v as f64);
                        assert!((f64::from(got) - smooth(x, y)).abs() < 0.03, "{interp:?} ({u}, {v}) = {got}");
                    }
                }
            }
        }
        // A fully missing neighbourhood stays NaN; an isolated NaN at an integer sample point too.
        let nan = Image::from_planar(8, 8, 1, vec![f32::NAN; 64]).unwrap();
        assert!(resample(&nan, &t, 8, 8, Interpolation::Lanczos3).data().iter().all(|v| v.is_nan()));
        let out = resample(&src, &Transform::IDENTITY, 30, 30, Interpolation::Lanczos3);
        assert!(out.get(15, 15, 0).is_nan() && out.get(16, 15, 0).is_finite());
    }

    #[test]
    fn lanczos_clamp_suppresses_ringing() {
        // Bright point source on a flat background, shifted by half a pixel.
        let mut src = Image::from_planar(21, 21, 1, vec![0.1; 441]).unwrap();
        src.set(10, 10, 0, 1.0);
        let t = Transform::translation(0.5, 0.5);
        let lanczos = resample(&src, &t, 21, 21, Interpolation::Lanczos3);
        let bicubic = resample(&src, &t, 21, 21, Interpolation::Bicubic);
        let min = |img: &Image| img.data().iter().copied().filter(|v| v.is_finite()).fold(f32::INFINITY, f32::min);
        assert!(min(&bicubic) < 0.099, "bicubic should ring: {}", min(&bicubic));
        assert!(min(&lanczos) >= 0.1 - 1e-6, "lanczos undershoot {}", min(&lanczos));
        // A single hot pixel is the worst case: clamping removes the negative lobes, adding
        // flux. For a realistically sampled star (FWHM 2.4 px) the flux is kept to < 1%.
        let excess = |img: &Image| img.data().iter().filter(|v| v.is_finite()).map(|v| f64::from(v - 0.1)).sum::<f64>();
        let mut star = Image::from_planar(31, 31, 1, vec![0.1; 961]).unwrap();
        for y in 0..31 {
            for x in 0..31 {
                let r2 = (x as f64 - 15.2).powi(2) + (y as f64 - 14.7).powi(2);
                star.set(x, y, 0, (0.1 + 0.9 * (-r2 / 2.0).exp()) as f32);
            }
        }
        let before = excess(&star);
        for t in [Transform::translation(0.5, 0.5), Transform::similarity(1.0, 0.3, 4.1, -3.6)] {
            let after = excess(&resample(&star, &t, 31, 31, Interpolation::Lanczos3));
            assert!((after / before - 1.0).abs() < 0.01, "flux {after} vs {before}");
        }
    }

    #[test]
    fn serde_names() {
        assert_eq!(serde_json::to_string(&Interpolation::Lanczos3).unwrap(), r#""lanczos3""#);
        assert_eq!(Interpolation::default(), Interpolation::Lanczos3);
    }
}
