//! Robust per-plane statistics.

use serde::Serialize;

/// Summary statistics of a set of samples (non-finite values ignored).
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Stats {
    pub count: usize,
    pub min: f32,
    pub max: f32,
    pub mean: f64,
    pub stddev: f64,
    pub median: f32,
    /// Median absolute deviation from the median (unscaled).
    pub mad: f32,
}

/// Consistency constant turning a MAD into a Gaussian sigma estimate (1/Φ⁻¹(3/4)).
pub const MAD_TO_SIGMA: f64 = 1.482_602_218_505_602;

impl Stats {
    /// Robust noise estimate: `1.4826 · MAD`.
    pub fn sigma_mad(&self) -> f64 {
        f64::from(self.mad) * MAD_TO_SIGMA
    }
}

/// Median of `values` (reorders the slice). Even counts average the two middle values.
pub fn median_in_place(values: &mut [f32]) -> f32 {
    let n = values.len();
    if n == 0 {
        return f32::NAN;
    }
    let cmp = |a: &f32, b: &f32| a.total_cmp(b);
    let (lower, mid, _) = values.select_nth_unstable_by(n / 2, cmp);
    let mid = *mid;
    if n % 2 == 1 {
        mid
    } else {
        let below = lower.iter().copied().max_by(cmp).expect("n >= 2");
        ((f64::from(below) + f64::from(mid)) / 2.0) as f32
    }
}

/// Compute [`Stats`] over `data`.
pub fn stats(data: &[f32]) -> Stats {
    let mut finite: Vec<f32> = data.iter().copied().filter(|v| v.is_finite()).collect();
    let count = finite.len();
    if count == 0 {
        return Stats {
            count,
            min: f32::NAN,
            max: f32::NAN,
            mean: f64::NAN,
            stddev: f64::NAN,
            median: f32::NAN,
            mad: f32::NAN,
        };
    }
    let (mut min, mut max, mut sum) = (f32::INFINITY, f32::NEG_INFINITY, 0.0f64);
    for &v in &finite {
        min = min.min(v);
        max = max.max(v);
        sum += f64::from(v);
    }
    let mean = sum / count as f64;
    let var = finite.iter().map(|&v| (f64::from(v) - mean).powi(2)).sum::<f64>() / count as f64;
    let median = median_in_place(&mut finite);
    for v in &mut finite {
        *v = (*v - median).abs();
    }
    let mad = median_in_place(&mut finite);
    Stats { count, min, max, mean, stddev: var.sqrt(), median, mad }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_known_values() {
        let s = stats(&[1.0, 2.0, 3.0, 4.0, 100.0, f32::NAN]);
        assert_eq!(s.count, 5);
        assert_eq!((s.min, s.max), (1.0, 100.0));
        assert_eq!(s.median, 3.0);
        assert!((s.mean - 22.0).abs() < 1e-12);
        // |x - 3| = 2,1,0,1,97 -> median 1
        assert_eq!(s.mad, 1.0);
    }

    #[test]
    fn even_count_median() {
        assert_eq!(median_in_place(&mut [4.0, 1.0, 3.0, 2.0]), 2.5);
        assert!(median_in_place(&mut []).is_nan());
    }

    #[test]
    fn gaussian_sigma_from_mad() {
        let mut rng = crate::rng::Rng::new(7);
        let data: Vec<f32> = (0..200_000).map(|_| (10.0 + 2.0 * rng.gaussian()) as f32).collect();
        let s = stats(&data);
        assert!((s.sigma_mad() - 2.0).abs() < 0.03, "sigma_mad = {}", s.sigma_mad());
        assert!((s.stddev - 2.0).abs() < 0.03);
        assert!((f64::from(s.median) - 10.0).abs() < 0.03);
    }
}
