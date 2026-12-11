//! Display stretches.
//!
//! The midtones transfer function and the automatic screen-transfer parameters follow the
//! definitions published in the PixInsight reference documentation (HistogramTransformation
//! and the AutoSTF script): shadows clipped at `median + C·σ_MAD` with `C = −2.8`, midtones
//! chosen so the median lands at a target background of 0.25.

use crate::Stats;
use crate::stats::MAD_TO_SIGMA;

/// Midtones transfer function: maps 0→0, `m`→0.5, 1→1.
#[inline]
pub fn mtf(m: f32, x: f32) -> f32 {
    if x <= 0.0 {
        0.0
    } else if x >= 1.0 {
        1.0
    } else if (x - m).abs() < f32::EPSILON {
        0.5
    } else {
        ((m - 1.0) * x) / ((2.0 * m - 1.0) * x - m)
    }
}

/// Shadows / midtones / highlights of a histogram transformation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StfParams {
    pub shadows: f32,
    pub midtones: f32,
    pub highlights: f32,
}

impl StfParams {
    pub const IDENTITY: Self = Self { shadows: 0.0, midtones: 0.5, highlights: 1.0 };

    #[inline]
    pub fn apply(&self, x: f32) -> f32 {
        let range = (self.highlights - self.shadows).max(f32::EPSILON);
        mtf(self.midtones, ((x - self.shadows) / range).clamp(0.0, 1.0))
    }
}

/// Default AutoSTF constants.
pub const AUTO_STF_SHADOWS_SIGMA: f32 = -2.8;
pub const AUTO_STF_TARGET_BG: f32 = 0.25;

/// Automatic stretch for linear data with a dark background.
pub fn auto_stf(stats: &Stats, target_bg: f32, shadows_sigma: f32) -> StfParams {
    let sigma = (f64::from(stats.mad) * MAD_TO_SIGMA) as f32;
    let shadows = (stats.median + shadows_sigma * sigma).clamp(0.0, 1.0);
    let x0 = ((stats.median - shadows) / (1.0 - shadows)).clamp(0.0, 1.0);
    // mtf(m, x0) = target  ⇔  m = mtf(target, x0)
    let midtones = if x0 <= 0.0 { 0.5 } else { mtf(target_bg, x0) };
    StfParams { shadows, midtones, highlights: 1.0 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stats::stats;

    #[test]
    fn mtf_fixed_points() {
        for m in [0.05, 0.25, 0.5, 0.9] {
            assert_eq!(mtf(m, 0.0), 0.0);
            assert_eq!(mtf(m, 1.0), 1.0);
            assert!((mtf(m, m) - 0.5).abs() < 1e-6);
        }
        assert!((mtf(0.5, 0.3) - 0.3).abs() < 1e-6, "m = 0.5 is the identity");
    }

    #[test]
    fn auto_stf_puts_median_at_target() {
        let mut rng = crate::rng::Rng::new(3);
        let data: Vec<f32> = (0..50_000).map(|_| (0.01 + 0.001 * rng.gaussian()) as f32).collect();
        let s = stats(&data);
        let p = auto_stf(&s, AUTO_STF_TARGET_BG, AUTO_STF_SHADOWS_SIGMA);
        assert!((p.apply(s.median) - AUTO_STF_TARGET_BG).abs() < 1e-3);
        assert!(p.shadows < s.median);
    }
}
