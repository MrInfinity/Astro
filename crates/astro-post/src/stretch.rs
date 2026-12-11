//! Intensity transformations: midtones transfer (MTF/AutoSTF), colour-preserving arcsinh,
//! Generalized Hyperbolic Stretch, monotone curves and levels.
//!
//! All are point-wise: NaN passes through, inputs are clamped to `[0, 1]` before the curve.
//!
//! * **MTF / AutoSTF** reuse [`astro_core::stretch`] (PixInsight HistogramTransformation
//!   definitions).
//! * **Arcsinh** — Lupton, Blanton, Fekete et al. 2004, PASP 116, 133: every channel of a pixel
//!   is multiplied by `f(I)/I` with `I` the channel mean, so colour ratios are preserved;
//!   `f(x) = asinh(βx)/asinh(β)` here (normalized so `1 → 1`), and pixels pushed beyond 1 are
//!   scaled back as a whole (hue-preserving clipping, Lupton et al. §3.2).
//! * **GHS** — Generalized Hyperbolic Stretch (Payne & Cranfield, "GHS" documentation and
//!   equations, ghsastro.co.uk, 2021). The base transform `T(x)` (`x ≥ 0` measured from the
//!   symmetry point) belongs to the generalized hyperbolic family selected by the local
//!   intensity `b`:
//!   - `b = −1`: `T = ln(1 + Dx)` (logarithmic)
//!   - `b < 0, b ≠ −1`: `T = (1 − (1 − bDx)^((b+1)/b)) / (b+1)` (integral forms)
//!   - `b = 0`: `T = 1 − e^(−Dx)` (exponential)
//!   - `b > 0`: `T = 1 − (1 + bDx)^(−1/b)` (hyperbolic; `b = 1` harmonic)
//!
//!   all with `T(0) = 0`, `T'(0) = D`. The stretch is `T(x − SP)` on `[SP, HP]`, the point
//!   reflection `−T(SP − x)` on `[LP, SP)`, and straight lines with matching slope below `LP`
//!   (shadow protection) and above `HP` (highlight protection); the result is normalized so
//!   `0 → 0`, `1 → 1`. Because `T' > 0` everywhere the curve is C¹ and strictly increasing.
//!   `D` is given as `ln(D + 1)` as in the GHS user interface, i.e. the internal factor is
//!   `e^D − 1`.
//! * **Curves** — monotone piecewise cubic Hermite interpolation (Fritsch & Carlson 1980,
//!   SIAM J. Numer. Anal. 17, 238).
//! * **Levels** — black/white point, gamma, output range.

use astro_core::Image;
use astro_core::stretch::{StfParams, auto_stf};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::util::{REC709, finite_sample, map_pixels};
use crate::{Result, invalid};

// ---------------------------------------------------------------------------------------------
// MTF / AutoSTF

/// Parameters of `stretch.mtf@1`: a histogram transformation applied to every channel.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MtfParams {
    pub shadows: f32,
    pub midtones: f32,
    pub highlights: f32,
}

impl Default for MtfParams {
    fn default() -> Self {
        Self { shadows: 0.0, midtones: 0.5, highlights: 1.0 }
    }
}

/// Midtones transfer function with shadows/highlights clipping.
pub fn mtf_stretch(img: &Image, p: &MtfParams) -> Result<Image> {
    let op = "stretch.mtf@1";
    if !(0.0..1.0).contains(&p.midtones) || p.midtones <= 0.0 {
        return Err(invalid(op, "midtones must be in (0, 1)"));
    }
    if !(p.shadows >= 0.0 && p.shadows < p.highlights && p.highlights <= 1.0) {
        return Err(invalid(op, "need 0 ≤ shadows < highlights ≤ 1"));
    }
    let stf = StfParams { shadows: p.shadows, midtones: p.midtones, highlights: p.highlights };
    Ok(map_pixels(img, |x| if x.is_nan() { x } else { stf.apply(x) }))
}

/// Parameters of `stretch.autostf@1`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AutoStfParams {
    /// Target median after the stretch.
    pub target_background: f32,
    /// Shadows clipping point in MAD-σ units relative to the median (negative).
    pub shadows_clipping: f32,
    /// One transformation for all channels (from the channel-averaged statistics) instead of
    /// one per channel (which also neutralizes the background colour).
    pub linked: bool,
}

impl Default for AutoStfParams {
    fn default() -> Self {
        Self {
            target_background: astro_core::stretch::AUTO_STF_TARGET_BG,
            shadows_clipping: astro_core::stretch::AUTO_STF_SHADOWS_SIGMA,
            linked: true,
        }
    }
}

/// Compute the AutoSTF transformation for each channel (identical entries when linked).
pub fn auto_stf_params(img: &Image, p: &AutoStfParams) -> Vec<StfParams> {
    let stats: Vec<astro_core::Stats> =
        img.planes().map(|pl| astro_core::stats::stats(&finite_sample(pl, 4_000_000))).collect();
    if p.linked {
        let n = stats.len() as f32;
        let mut avg = stats[0];
        avg.median = stats.iter().map(|s| s.median).sum::<f32>() / n;
        avg.mad = stats.iter().map(|s| s.mad).sum::<f32>() / n;
        vec![auto_stf(&avg, p.target_background, p.shadows_clipping); stats.len()]
    } else {
        stats.iter().map(|s| auto_stf(s, p.target_background, p.shadows_clipping)).collect()
    }
}

/// Automatic screen-transfer stretch (PixInsight AutoSTF definition).
pub fn auto_stf_stretch(img: &Image, p: &AutoStfParams) -> Result<Image> {
    if !(p.target_background > 0.0 && p.target_background < 1.0) {
        return Err(invalid("stretch.autostf@1", "target_background must be in (0, 1)"));
    }
    let stf = auto_stf_params(img, p);
    let mut out = img.clone();
    for (c, s) in stf.iter().enumerate() {
        out.plane_mut(c).par_iter_mut().for_each(|v| {
            if !v.is_nan() {
                *v = s.apply(*v);
            }
        });
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// Arcsinh

/// Parameters of `stretch.arcsinh@1`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ArcsinhParams {
    /// Stretch factor β (Lupton's softening): `f(x) = asinh(βx)/asinh(β)`.
    pub stretch: f32,
    /// Subtracted (and the range renormalized) before stretching.
    pub black_point: f32,
    /// Scale pixels that would exceed 1 back as a whole instead of clipping channels.
    pub protect_highlights: bool,
}

impl Default for ArcsinhParams {
    fn default() -> Self {
        Self { stretch: 100.0, black_point: 0.0, protect_highlights: true }
    }
}

/// Colour-preserving arcsinh stretch (Lupton et al. 2004).
pub fn arcsinh_stretch(img: &Image, p: &ArcsinhParams) -> Result<Image> {
    let op = "stretch.arcsinh@1";
    if !(p.stretch > 0.0) {
        return Err(invalid(op, "stretch must be > 0"));
    }
    if !(0.0..1.0).contains(&p.black_point) {
        return Err(invalid(op, "black_point must be in [0, 1)"));
    }
    let beta = p.stretch;
    let norm = beta.asinh();
    let (bp, range) = (p.black_point, 1.0 - p.black_point);
    let nc = img.channels();
    let mut out = img.clone();
    let n = img.plane_len();
    let src = img.data();
    // Per-pixel multiplier (NaN marks pixels left untouched), then one pass per plane.
    let norm_px = |c: usize, i: usize| ((src[c * n + i] - bp) / range).max(0.0);
    let mult: Vec<f32> = (0..n)
        .into_par_iter()
        .map(|i| {
            let (mut sum, mut mx, mut nan) = (0f32, 0f32, false);
            for c in 0..nc {
                let v = norm_px(c, i);
                nan |= v.is_nan();
                sum += v;
                mx = mx.max(v);
            }
            if nan {
                return f32::NAN;
            }
            let inten = sum / nc as f32;
            let k = if inten > 0.0 { (beta * inten).asinh() / norm / inten } else { beta / norm };
            if p.protect_highlights && mx * k > 1.0 { k / (mx * k) } else { k }
        })
        .collect();
    for c in 0..nc {
        out.plane_mut(c).par_iter_mut().enumerate().for_each(|(i, o)| {
            let m = mult[i];
            if !m.is_nan() {
                *o = (norm_px(c, i) * m).min(1.0);
            }
        });
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// GHS

/// How a stretch is applied to colour images.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ColorMode {
    /// The curve is applied to every channel independently.
    #[default]
    Independent,
    /// The curve is applied to the Rec. 709 luminance and every channel is scaled by the same
    /// ratio (hue and saturation preserved; out-of-range pixels scaled back as a whole).
    Luminance,
}

/// Parameters of `stretch.ghs@1` (names as in the GHS documentation / DESIGN recipe example).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GhsParams {
    /// Stretch factor, given as `ln(D + 1)` (0 = identity).
    #[serde(rename = "D", alias = "d")]
    pub d: f64,
    /// Local intensity `b` (−5 … 15).
    #[serde(rename = "b")]
    pub b: f64,
    /// Symmetry point: the level of maximum contrast.
    #[serde(rename = "SP", alias = "sp")]
    pub sp: f64,
    /// Protect shadows: linear below this level (0 ≤ LP ≤ SP).
    #[serde(rename = "LP", alias = "lp")]
    pub lp: f64,
    /// Protect highlights: linear above this level (SP ≤ HP ≤ 1).
    #[serde(rename = "HP", alias = "hp")]
    pub hp: f64,
    pub color: ColorMode,
}

impl Default for GhsParams {
    fn default() -> Self {
        Self { d: 5.0, b: 0.0, sp: 0.0, lp: 0.0, hp: 1.0, color: ColorMode::Independent }
    }
}

/// A prepared GHS transfer function.
#[derive(Clone, Debug)]
pub struct Ghs {
    d: f64,
    b: f64,
    sp: f64,
    lp: f64,
    hp: f64,
    f0: f64,
    f1: f64,
    identity: bool,
}

impl Ghs {
    /// Validate parameters and precompute the normalization.
    pub fn new(p: &GhsParams) -> Result<Self> {
        let op = "stretch.ghs@1";
        if !(p.d >= 0.0 && p.d <= 30.0) {
            return Err(invalid(op, "D (ln(D+1)) must be in [0, 30]"));
        }
        if !(-5.0..=15.0).contains(&p.b) {
            return Err(invalid(op, "b must be in [-5, 15]"));
        }
        if !(0.0 <= p.lp && p.lp <= p.sp && p.sp <= p.hp && p.hp <= 1.0) {
            return Err(invalid(op, "need 0 ≤ LP ≤ SP ≤ HP ≤ 1"));
        }
        let d = p.d.exp_m1();
        let mut g = Self { d, b: p.b, sp: p.sp, lp: p.lp, hp: p.hp, f0: 0.0, f1: 1.0, identity: d < 1e-9 };
        if !g.identity {
            g.f0 = g.raw(0.0);
            g.f1 = g.raw(1.0);
            if !(g.f1 - g.f0 > 0.0) {
                g.identity = true;
            }
        }
        Ok(g)
    }

    /// Base transform `T(x)`, `x ≥ 0`.
    fn t(&self, x: f64) -> f64 {
        let (d, b) = (self.d, self.b);
        if (b + 1.0).abs() < 1e-9 {
            (d * x).ln_1p()
        } else if b.abs() < 1e-9 {
            -(-d * x).exp_m1()
        } else if b < 0.0 {
            (1.0 - (1.0 - b * d * x).powf((b + 1.0) / b)) / (b + 1.0)
        } else {
            1.0 - (1.0 + b * d * x).powf(-1.0 / b)
        }
    }

    /// Derivative `T'(x)`.
    fn dt(&self, x: f64) -> f64 {
        let (d, b) = (self.d, self.b);
        if (b + 1.0).abs() < 1e-9 {
            d / (1.0 + d * x)
        } else if b.abs() < 1e-9 {
            d * (-d * x).exp()
        } else if b < 0.0 {
            d * (1.0 - b * d * x).powf(1.0 / b)
        } else {
            d * (1.0 + b * d * x).powf(-(1.0 + b) / b)
        }
    }

    /// Un-normalized piecewise curve.
    fn raw(&self, x: f64) -> f64 {
        if x < self.lp {
            let a = self.sp - self.lp;
            -self.t(a) + self.dt(a) * (x - self.lp)
        } else if x < self.sp {
            -self.t(self.sp - x)
        } else if x <= self.hp {
            self.t(x - self.sp)
        } else {
            let a = self.hp - self.sp;
            self.t(a) + self.dt(a) * (x - self.hp)
        }
    }

    /// Transfer function on `[0, 1]` (input clamped; NaN passes through).
    pub fn eval(&self, x: f64) -> f64 {
        if x.is_nan() || self.identity {
            return x;
        }
        let x = x.clamp(0.0, 1.0);
        ((self.raw(x) - self.f0) / (self.f1 - self.f0)).clamp(0.0, 1.0)
    }
}

/// Apply a curve per channel or through luminance (see [`ColorMode`]).
fn apply_curve(img: &Image, mode: ColorMode, f: impl Fn(f32) -> f32 + Sync) -> Image {
    if mode == ColorMode::Independent || img.channels() != 3 {
        return map_pixels(img, |x| if x.is_nan() { x } else { f(x) });
    }
    let mut out = img.clone();
    let n = img.plane_len();
    let (r, g, b) = (img.plane(0), img.plane(1), img.plane(2));
    let rgb: Vec<[f32; 3]> = (0..n)
        .into_par_iter()
        .map(|i| {
            let px = [r[i], g[i], b[i]];
            if px.iter().any(|v| v.is_nan()) {
                return px;
            }
            let l = REC709[0] * px[0] + REC709[1] * px[1] + REC709[2] * px[2];
            if l <= 1e-7 {
                return px.map(|v| f(v.max(0.0)));
            }
            let k = f(l.min(1.0)) / l;
            let mut o = px.map(|v| (v * k).max(0.0));
            let mx = o[0].max(o[1]).max(o[2]);
            if mx > 1.0 {
                o = o.map(|v| v / mx);
            }
            o
        })
        .collect();
    for c in 0..3 {
        out.plane_mut(c).par_iter_mut().zip(rgb.par_iter()).for_each(|(o, px)| *o = px[c]);
    }
    out
}

/// Generalized Hyperbolic Stretch.
pub fn ghs_stretch(img: &Image, p: &GhsParams) -> Result<Image> {
    let g = Ghs::new(p)?;
    Ok(apply_curve(img, p.color, |x| g.eval(f64::from(x)) as f32))
}

// ---------------------------------------------------------------------------------------------
// Curves

/// Monotone piecewise cubic Hermite interpolant (Fritsch & Carlson 1980).
#[derive(Clone, Debug)]
pub struct MonotoneCubic {
    x: Vec<f64>,
    y: Vec<f64>,
    m: Vec<f64>,
}

impl MonotoneCubic {
    /// Build from control points with strictly increasing `x`. `None` if fewer than two
    /// points or `x` is not strictly increasing / not finite.
    pub fn new(points: &[[f64; 2]]) -> Option<Self> {
        let n = points.len();
        if n < 2 || points.iter().any(|p| !p[0].is_finite() || !p[1].is_finite()) {
            return None;
        }
        if points.windows(2).any(|w| w[1][0] <= w[0][0]) {
            return None;
        }
        let x: Vec<f64> = points.iter().map(|p| p[0]).collect();
        let y: Vec<f64> = points.iter().map(|p| p[1]).collect();
        let d: Vec<f64> = (0..n - 1).map(|k| (y[k + 1] - y[k]) / (x[k + 1] - x[k])).collect();
        let mut m = vec![0.0; n];
        m[0] = d[0];
        m[n - 1] = d[n - 2];
        for k in 1..n - 1 {
            m[k] = if d[k - 1] * d[k] <= 0.0 { 0.0 } else { 0.5 * (d[k - 1] + d[k]) };
        }
        for k in 0..n - 1 {
            if d[k] == 0.0 {
                m[k] = 0.0;
                m[k + 1] = 0.0;
                continue;
            }
            let (a, b) = (m[k] / d[k], m[k + 1] / d[k]);
            let s = a * a + b * b;
            if s > 9.0 {
                let tau = 3.0 / s.sqrt();
                m[k] = tau * a * d[k];
                m[k + 1] = tau * b * d[k];
            }
        }
        Some(Self { x, y, m })
    }

    /// Evaluate; constant extrapolation outside the control points.
    pub fn eval(&self, t: f64) -> f64 {
        let n = self.x.len();
        if t <= self.x[0] {
            return self.y[0];
        }
        if t >= self.x[n - 1] {
            return self.y[n - 1];
        }
        let k = self.x.partition_point(|&v| v <= t).saturating_sub(1).min(n - 2);
        let h = self.x[k + 1] - self.x[k];
        let s = (t - self.x[k]) / h;
        let (s2, s3) = (s * s, s * s * s);
        let h00 = 2.0 * s3 - 3.0 * s2 + 1.0;
        let h10 = s3 - 2.0 * s2 + s;
        let h01 = -2.0 * s3 + 3.0 * s2;
        let h11 = s3 - s2;
        h00 * self.y[k] + h10 * h * self.m[k] + h01 * self.y[k + 1] + h11 * h * self.m[k + 1]
    }
}

/// Which channels a curve acts on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CurveChannel {
    /// Every channel independently.
    #[default]
    Rgb,
    Red,
    Green,
    Blue,
    /// Luminance, channels scaled by the same ratio.
    Luminance,
}

/// Parameters of `curves@1`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CurvesParams {
    /// Control points `[x, y]` in `[0, 1]`, strictly increasing in `x`.
    pub points: Vec<[f64; 2]>,
    pub channel: CurveChannel,
}

impl Default for CurvesParams {
    fn default() -> Self {
        Self { points: vec![[0.0, 0.0], [1.0, 1.0]], channel: CurveChannel::Rgb }
    }
}

/// Monotone-cubic curves transformation.
pub fn curves(img: &Image, p: &CurvesParams) -> Result<Image> {
    let op = "curves@1";
    if p.points.iter().flatten().any(|v| !(0.0..=1.0).contains(v)) {
        return Err(invalid(op, "curve points must lie in [0, 1]"));
    }
    let curve =
        MonotoneCubic::new(&p.points).ok_or_else(|| invalid(op, "need ≥ 2 points with strictly increasing x"))?;
    // 64k-entry table with linear interpolation: exact to ~1e-9 for smooth curves.
    const N: usize = 65_536;
    let lut: Vec<f32> = (0..=N).map(|i| curve.eval(i as f64 / N as f64).clamp(0.0, 1.0) as f32).collect();
    let f = |x: f32| {
        let t = x.clamp(0.0, 1.0) * N as f32;
        let i = (t as usize).min(N - 1);
        let fr = t - i as f32;
        lut[i] + (lut[i + 1] - lut[i]) * fr
    };
    let ch = match p.channel {
        CurveChannel::Rgb => return Ok(apply_curve(img, ColorMode::Independent, f)),
        CurveChannel::Luminance => return Ok(apply_curve(img, ColorMode::Luminance, f)),
        CurveChannel::Red => 0,
        CurveChannel::Green => 1,
        CurveChannel::Blue => 2,
    };
    if ch >= img.channels() {
        return Err(crate::PostError::InvalidInput(format!(
            "curve channel {ch} on a {}-channel image",
            img.channels()
        )));
    }
    let mut out = img.clone();
    out.plane_mut(ch).par_iter_mut().for_each(|v| {
        if !v.is_nan() {
            *v = f(*v);
        }
    });
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// Levels

/// Parameters of `levels@1`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LevelsParams {
    /// Input black point (maps to `out_black`).
    pub black: f32,
    /// Input white point (maps to `out_white`).
    pub white: f32,
    /// Gamma: output = input^(1/gamma); > 1 brightens midtones.
    pub gamma: f32,
    pub out_black: f32,
    pub out_white: f32,
}

impl Default for LevelsParams {
    fn default() -> Self {
        Self { black: 0.0, white: 1.0, gamma: 1.0, out_black: 0.0, out_white: 1.0 }
    }
}

/// Levels: `out_black + (out_white − out_black) · clamp((x − black)/(white − black))^(1/γ)`.
pub fn levels(img: &Image, p: &LevelsParams) -> Result<Image> {
    let op = "levels@1";
    if !(p.black >= 0.0 && p.black < p.white && p.white <= 1.0) {
        return Err(invalid(op, "need 0 ≤ black < white ≤ 1"));
    }
    if !(p.gamma > 0.0 && p.gamma.is_finite()) {
        return Err(invalid(op, "gamma must be > 0"));
    }
    if !((0.0..=1.0).contains(&p.out_black) && (0.0..=1.0).contains(&p.out_white)) {
        return Err(invalid(op, "output range must lie in [0, 1]"));
    }
    let inv = 1.0 / p.gamma;
    let range = p.white - p.black;
    Ok(map_pixels(img, |x| {
        if x.is_nan() {
            return x;
        }
        let t = ((x - p.black) / range).clamp(0.0, 1.0);
        let t = if p.gamma == 1.0 { t } else { t.powf(inv) };
        p.out_black + (p.out_white - p.out_black) * t
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_b() -> Vec<f64> {
        vec![-5.0, -2.0, -1.0, -0.5, -1e-12, 0.0, 0.5, 1.0, 2.0, 7.0, 15.0]
    }

    #[test]
    fn ghs_endpoints_and_monotonic() {
        for b in all_b() {
            for d in [0.0, 0.5, 2.0, 5.0, 10.0] {
                for (lp, sp, hp) in
                    [(0.0, 0.0, 1.0), (0.0, 0.1, 1.0), (0.05, 0.2, 0.8), (0.3, 0.3, 0.3), (0.0, 1.0, 1.0)]
                {
                    let g = Ghs::new(&GhsParams { d, b, sp, lp, hp, color: ColorMode::Independent }).unwrap();
                    assert!(g.eval(0.0).abs() < 1e-12, "b={b} d={d}");
                    assert!((g.eval(1.0) - 1.0).abs() < 1e-12, "b={b} d={d}");
                    let mut prev = -1.0;
                    for i in 0..=2000 {
                        let y = g.eval(i as f64 / 2000.0);
                        assert!(y >= prev, "not monotone at b={b} d={d} x={}", i as f64 / 2000.0);
                        prev = y;
                    }
                }
            }
        }
    }

    #[test]
    fn ghs_continuous_at_knots() {
        let eps = 1e-9;
        for b in all_b() {
            let g = Ghs::new(&GhsParams { d: 4.0, b, sp: 0.25, lp: 0.1, hp: 0.7, ..Default::default() }).unwrap();
            for knot in [0.1, 0.25, 0.7] {
                let (l, r) = (g.eval(knot - eps), g.eval(knot + eps));
                assert!((l - r).abs() < 1e-6, "value jump at {knot}, b={b}");
                // C¹: one-sided slopes agree.
                let h = 1e-5;
                let sl = (g.eval(knot) - g.eval(knot - h)) / h;
                let sr = (g.eval(knot + h) - g.eval(knot)) / h;
                assert!((sl - sr).abs() < 1e-2 * sl.abs().max(1.0), "slope jump at {knot}, b={b}: {sl} vs {sr}");
            }
        }
    }

    #[test]
    fn ghs_family_is_continuous_in_b_and_stretches() {
        let at = |b: f64| Ghs::new(&GhsParams { d: 3.0, b, ..Default::default() }).unwrap().eval(0.05);
        assert!((at(-1.0) - at(-1.0 + 1e-7)).abs() < 1e-5);
        assert!((at(0.0) - at(1e-7)).abs() < 1e-5);
        assert!((at(0.0) - at(-1e-7)).abs() < 1e-5);
        // A real stretch lifts faint values for every member of the family.
        for b in all_b() {
            assert!(at(b) > 0.06, "b={b}: {}", at(b));
        }
        // D = 0 is the identity.
        let id = Ghs::new(&GhsParams { d: 0.0, ..Default::default() }).unwrap();
        assert_eq!(id.eval(0.37), 0.37);
        assert!(Ghs::new(&GhsParams { lp: 0.5, sp: 0.2, ..Default::default() }).is_err());
    }

    #[test]
    fn ghs_params_use_documented_names() {
        let p: GhsParams = serde_json::from_value(serde_json::json!({"D": 6.0, "b": 2.0, "SP": 0.02})).unwrap();
        assert_eq!((p.d, p.b, p.sp, p.hp), (6.0, 2.0, 0.02, 1.0));
        assert!(serde_json::from_value::<GhsParams>(serde_json::json!({"Q": 1})).is_err());
    }

    #[test]
    fn monotone_cubic_preserves_monotonicity() {
        let c = MonotoneCubic::new(&[[0.0, 0.0], [0.1, 0.5], [0.2, 0.52], [1.0, 1.0]]).unwrap();
        let mut prev = -1.0;
        for i in 0..=1000 {
            let y = c.eval(i as f64 / 1000.0);
            assert!(y >= prev - 1e-12);
            prev = y;
        }
        assert!((c.eval(0.1) - 0.5).abs() < 1e-12);
        assert!(MonotoneCubic::new(&[[0.5, 0.0], [0.5, 1.0]]).is_none());
        // Flat segment stays flat (no overshoot).
        let f = MonotoneCubic::new(&[[0.0, 0.0], [0.3, 0.5], [0.6, 0.5], [1.0, 1.0]]).unwrap();
        assert!((f.eval(0.45) - 0.5).abs() < 1e-12);
    }

    #[test]
    fn arcsinh_preserves_colour_ratios() {
        let img = Image::from_planar(2, 1, 3, vec![0.02, 0.5, 0.01, 0.4, 0.005, 0.3]).unwrap();
        let out = arcsinh_stretch(&img, &ArcsinhParams::default()).unwrap();
        let r0 = img.get(0, 0, 0) / img.get(0, 0, 1);
        let r1 = out.get(0, 0, 0) / out.get(0, 0, 1);
        assert!((r0 - r1).abs() < 1e-5);
        assert!(out.get(0, 0, 1) > img.get(0, 0, 1), "faint pixel is brightened");
        // Bright pixel saturates as a whole, ratios intact.
        let r0 = img.get(1, 0, 0) / img.get(1, 0, 2);
        let r1 = out.get(1, 0, 0) / out.get(1, 0, 2);
        assert!((r0 - r1).abs() < 1e-4 && out.data().iter().all(|v| *v <= 1.0));
    }

    #[test]
    fn levels_mtf_curves_and_nan() {
        let img = Image::from_planar(4, 1, 1, vec![0.0, 0.25, 1.0, f32::NAN]).unwrap();
        let l = levels(&img, &LevelsParams { black: 0.25, white: 0.75, gamma: 2.0, ..Default::default() }).unwrap();
        assert_eq!(&l.data()[..3], &[0.0, 0.0, 1.0]);
        assert!(l.data()[3].is_nan());
        let m = mtf_stretch(&img, &MtfParams { midtones: 0.25, ..Default::default() }).unwrap();
        assert!((m.data()[1] - 0.5).abs() < 1e-6 && m.data()[3].is_nan());
        let c = curves(&img, &CurvesParams { points: vec![[0.0, 0.0], [0.25, 0.5], [1.0, 1.0]], ..Default::default() })
            .unwrap();
        assert!((c.data()[1] - 0.5).abs() < 1e-4 && c.data()[3].is_nan());
        assert!(levels(&img, &LevelsParams { black: 0.8, white: 0.2, ..Default::default() }).is_err());
    }

    #[test]
    fn auto_stf_targets_background() {
        let mut rng = astro_core::rng::Rng::new(5);
        let data: Vec<f32> =
            (0..3 * 10_000).map(|i| (0.01 * (1 + i / 10_000) as f64 + 0.001 * rng.gaussian()) as f32).collect();
        let img = Image::from_planar(100, 100, 3, data).unwrap();
        let unlinked = auto_stf_stretch(&img, &AutoStfParams { linked: false, ..Default::default() }).unwrap();
        for c in 0..3 {
            let med = astro_core::stats::stats(unlinked.plane(c)).median;
            assert!((med - 0.25).abs() < 0.01, "channel {c}: {med}");
        }
        let linked = auto_stf_params(&img, &AutoStfParams::default());
        assert!(linked.windows(2).all(|w| w[0] == w[1]));
    }
}
