//! Pixel rejection on one stack of normalized values.
//!
//! - Sigma clipping: iterative, median centre, standard deviation scale.
//! - Winsorized sigma clipping: robust σ from Huber's winsorization (Huber 1981, *Robust
//!   Statistics*), as used by PixInsight and Siril.
//! - Linear fit clipping: fit a line to the sorted values and clip on the residuals, robust
//!   when large stacks have a skewed distribution (method described by J. Conejero, PixInsight).
//! - Generalized ESD (Rosner 1983, Technometrics 25, 165) for outliers on either side.
//! - Percentile and min/max as simple alternatives.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "method", rename_all = "snake_case")]
pub enum Rejection {
    None,
    /// Drop the `low` smallest and `high` largest values.
    MinMax {
        low: usize,
        high: usize,
    },
    /// Drop values below `median·(1 − low)` or above `median·(1 + high)`.
    Percentile {
        low: f32,
        high: f32,
    },
    Sigma {
        low: f32,
        high: f32,
    },
    Winsorized {
        low: f32,
        high: f32,
    },
    LinearFit {
        low: f32,
        high: f32,
    },
    /// Generalized extreme Studentized deviate: up to `max_outliers` (fraction of the stack)
    /// at significance `alpha`.
    Gesd {
        max_outliers: f32,
        alpha: f32,
    },
}

impl Default for Rejection {
    fn default() -> Self {
        Rejection::Winsorized { low: 3.0, high: 3.0 }
    }
}

impl Rejection {
    /// Recommended method for a stack of `n` frames (as in Siril's and PixInsight's guidance).
    pub fn auto(n: usize) -> Self {
        match n {
            0..=2 => Rejection::None,
            3..=5 => Rejection::Percentile { low: 0.2, high: 0.1 },
            6..=14 => Rejection::Sigma { low: 3.0, high: 3.0 },
            15..=29 => Rejection::Winsorized { low: 3.0, high: 3.0 },
            _ => Rejection::LinearFit { low: 5.0, high: 2.5 },
        }
    }
}

/// Values and weights of one pixel across frames; `keep[i]` is cleared for rejected samples.
pub struct PixelStack<'a> {
    pub values: &'a [f32],
    pub keep: &'a mut [bool],
    /// Scratch space, at least `values.len()` long.
    pub scratch: &'a mut Vec<f32>,
}

/// Counts of samples removed below and above the centre.
#[derive(Clone, Copy, Debug, Default)]
pub struct Rejected {
    pub low: u32,
    pub high: u32,
}

fn median_of(buf: &mut [f32]) -> f32 {
    let n = buf.len();
    let mid = n / 2;
    let (_, m, _) = buf.select_nth_unstable_by(mid, f32::total_cmp);
    let m = *m;
    if n % 2 == 1 {
        m
    } else {
        let lo = buf[..mid].iter().copied().fold(f32::MIN, f32::max);
        0.5 * (lo + m)
    }
}

fn kept(values: &[f32], keep: &[bool], out: &mut Vec<f32>) {
    out.clear();
    out.extend(values.iter().zip(keep).filter(|(_, k)| **k).map(|(v, _)| *v));
}

/// Apply `method` in place. At least three samples (or the input size, if smaller) survive.
pub fn reject(method: Rejection, s: PixelStack<'_>) -> Rejected {
    let PixelStack { values, keep, scratch } = s;
    let n = values.len();
    let mut r = Rejected::default();
    let min_keep = n.min(3);
    let clip = |keep: &mut [bool], lo: f32, hi: f32, r: &mut Rejected| -> bool {
        let mut changed = false;
        let mut remaining = keep.iter().filter(|k| **k).count();
        for (i, v) in values.iter().enumerate() {
            if !keep[i] || remaining <= min_keep {
                continue;
            }
            if *v < lo {
                keep[i] = false;
                r.low += 1;
                remaining -= 1;
                changed = true;
            } else if *v > hi {
                keep[i] = false;
                r.high += 1;
                remaining -= 1;
                changed = true;
            }
        }
        changed
    };

    match method {
        Rejection::None => {}
        Rejection::MinMax { low, high } => {
            if low + high + min_keep <= n {
                let mut idx: Vec<usize> = (0..n).collect();
                idx.sort_by(|&a, &b| values[a].total_cmp(&values[b]));
                for &i in &idx[..low] {
                    keep[i] = false;
                }
                for &i in &idx[n - high..] {
                    keep[i] = false;
                }
                r.low = low as u32;
                r.high = high as u32;
            }
        }
        Rejection::Percentile { low, high } => {
            kept(values, keep, scratch);
            let m = median_of(scratch);
            clip(keep, m - m.abs() * low, m + m.abs() * high, &mut r);
        }
        Rejection::Sigma { low, high } => loop {
            kept(values, keep, scratch);
            if scratch.len() <= min_keep {
                break;
            }
            let m = median_of(scratch);
            let mean = scratch.iter().map(|v| f64::from(*v)).sum::<f64>() / scratch.len() as f64;
            let var = scratch.iter().map(|v| (f64::from(*v) - mean).powi(2)).sum::<f64>() / scratch.len() as f64;
            let sd = var.sqrt() as f32;
            if sd <= 0.0 || !clip(keep, m - low * sd, m + high * sd, &mut r) {
                break;
            }
        },
        Rejection::Winsorized { low, high } => loop {
            kept(values, keep, scratch);
            if scratch.len() <= min_keep {
                break;
            }
            let (m, sd) = winsorized_sigma(scratch);
            if sd <= 0.0 || !clip(keep, m - low * sd, m + high * sd, &mut r) {
                break;
            }
        },
        Rejection::LinearFit { low, high } => loop {
            kept(values, keep, scratch);
            let k = scratch.len();
            if k <= min_keep.max(3) {
                break;
            }
            scratch.sort_by(f32::total_cmp);
            // Least-squares line through (i, sorted_i).
            let kf = k as f64;
            let (mut sx, mut sy, mut sxx, mut sxy) = (0.0, 0.0, 0.0, 0.0);
            for (i, v) in scratch.iter().enumerate() {
                let (x, y) = (i as f64, f64::from(*v));
                sx += x;
                sy += y;
                sxx += x * x;
                sxy += x * y;
            }
            let b = (kf * sxy - sx * sy) / (kf * sxx - sx * sx);
            let a = (sy - b * sx) / kf;
            let sd =
                scratch.iter().enumerate().map(|(i, v)| (f64::from(*v) - (a + b * i as f64)).abs()).sum::<f64>() / kf;
            if sd <= 0.0 {
                break;
            }
            // Each sample is compared with the line at its own rank.
            let mut changed = false;
            let mut order: Vec<usize> = (0..n).filter(|&i| keep[i]).collect();
            order.sort_by(|&x, &y| values[x].total_cmp(&values[y]));
            let mut remaining = order.len();
            for (rank, &i) in order.iter().enumerate() {
                if remaining <= min_keep {
                    break;
                }
                let resid = f64::from(values[i]) - (a + b * rank as f64);
                if resid < -f64::from(low) * sd {
                    keep[i] = false;
                    r.low += 1;
                    remaining -= 1;
                    changed = true;
                } else if resid > f64::from(high) * sd {
                    keep[i] = false;
                    r.high += 1;
                    remaining -= 1;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        },
        Rejection::Gesd { max_outliers, alpha } => {
            let max_r = ((n as f32 * max_outliers).floor() as usize).min(n.saturating_sub(min_keep));
            let mut removed: Vec<(usize, bool)> = Vec::new();
            let mut last_significant = 0;
            let mut active: Vec<usize> = (0..n).collect();
            for step in 1..=max_r {
                let m = active.len() as f64;
                let mean = active.iter().map(|&i| f64::from(values[i])).sum::<f64>() / m;
                let sd =
                    (active.iter().map(|&i| (f64::from(values[i]) - mean).powi(2)).sum::<f64>() / (m - 1.0)).sqrt();
                if sd <= 0.0 {
                    break;
                }
                let (pos, &idx) = active
                    .iter()
                    .enumerate()
                    .max_by(|a, b| {
                        (f64::from(values[*a.1]) - mean).abs().total_cmp(&(f64::from(values[*b.1]) - mean).abs())
                    })
                    .expect("non-empty");
                let stat = (f64::from(values[idx]) - mean).abs() / sd;
                let crit = gesd_critical(n, step, f64::from(alpha));
                removed.push((idx, f64::from(values[idx]) < mean));
                active.swap_remove(pos);
                if stat > crit {
                    last_significant = step;
                }
            }
            for &(idx, is_low) in &removed[..last_significant] {
                keep[idx] = false;
                if is_low {
                    r.low += 1;
                } else {
                    r.high += 1;
                }
            }
        }
    }
    r
}

/// Median and winsorized σ (Huber): clamp to `m ± 1.5σ`, re-estimate, iterate.
fn winsorized_sigma(buf: &mut [f32]) -> (f32, f32) {
    let m = median_of(buf);
    let n = buf.len() as f64;
    let sd0 = |b: &[f32]| {
        let mean = b.iter().map(|v| f64::from(*v)).sum::<f64>() / n;
        (b.iter().map(|v| (f64::from(*v) - mean).powi(2)).sum::<f64>() / n).sqrt()
    };
    let orig: Vec<f32> = buf.to_vec();
    let mut sd = sd0(buf);
    for _ in 0..20 {
        let (lo, hi) = (f64::from(m) - 1.5 * sd, f64::from(m) + 1.5 * sd);
        let w: Vec<f32> = orig.iter().map(|v| (f64::from(*v)).clamp(lo, hi) as f32).collect();
        // 1.134 makes the winsorized σ consistent with σ for a Gaussian at c = 1.5.
        let next = 1.134 * sd0(&w);
        if (next - sd).abs() <= 5e-4 * sd {
            sd = next;
            break;
        }
        sd = next;
    }
    (m, sd as f32)
}

/// GESD critical value λ_i (Rosner 1983) with Student-t quantile from a Cornish-Fisher style
/// approximation (Hill 1970) accurate to ~1e-3 for ν ≥ 3.
fn gesd_critical(n: usize, i: usize, alpha: f64) -> f64 {
    let n = n as f64;
    let i = i as f64;
    let p = 1.0 - alpha / (2.0 * (n - i + 1.0));
    let nu = n - i - 1.0;
    let t = student_t_quantile(p, nu.max(1.0));
    (n - i) * t / ((n - i - 1.0 + t * t) * (n - i + 1.0)).sqrt()
}

fn normal_quantile(p: f64) -> f64 {
    // Acklam's rational approximation (|ε| < 1.2e-9).
    let a = [
        -3.969683028665376e1,
        2.209460984245205e2,
        -2.759285104469687e2,
        1.38357751867269e2,
        -3.066479806614716e1,
        2.506628277459239,
    ];
    let b =
        [-5.447609879822406e1, 1.615858368580409e2, -1.556989798598866e2, 6.680131188771972e1, -1.328068155288572e1];
    let c = [
        -7.784894002430293e-3,
        -3.223964580411365e-1,
        -2.400758277161838,
        -2.549732539343734,
        4.374664141464968,
        2.938163982698783,
    ];
    let d = [7.784695709041462e-3, 3.224671290700398e-1, 2.445134137142996, 3.754408661907416];
    let pl = 0.02425;
    if p < pl {
        let q = (-2.0 * p.ln()).sqrt();
        (((((c[0] * q + c[1]) * q + c[2]) * q + c[3]) * q + c[4]) * q + c[5])
            / ((((d[0] * q + d[1]) * q + d[2]) * q + d[3]) * q + 1.0)
    } else if p <= 1.0 - pl {
        let q = p - 0.5;
        let r = q * q;
        (((((a[0] * r + a[1]) * r + a[2]) * r + a[3]) * r + a[4]) * r + a[5]) * q
            / (((((b[0] * r + b[1]) * r + b[2]) * r + b[3]) * r + b[4]) * r + 1.0)
    } else {
        -normal_quantile(1.0 - p)
    }
}

fn student_t_quantile(p: f64, nu: f64) -> f64 {
    // Hill (1970) / Abramowitz & Stegun 26.7.5 expansion in 1/ν.
    let z = normal_quantile(p);
    let z3 = z.powi(3);
    let z5 = z.powi(5);
    let z7 = z.powi(7);
    let z9 = z.powi(9);
    z + (z3 + z) / (4.0 * nu)
        + (5.0 * z5 + 16.0 * z3 + 3.0 * z) / (96.0 * nu * nu)
        + (3.0 * z7 + 19.0 * z5 + 17.0 * z3 - 15.0 * z) / (384.0 * nu.powi(3))
        + (79.0 * z9 + 776.0 * z7 + 1482.0 * z5 - 1920.0 * z3 - 945.0 * z) / (92160.0 * nu.powi(4))
}

#[cfg(test)]
mod tests {
    use super::*;
    use astro_core::rng::Rng;

    fn run(method: Rejection, values: &[f32]) -> (Vec<bool>, Rejected) {
        let mut keep = vec![true; values.len()];
        let mut scratch = Vec::new();
        let r = reject(method, PixelStack { values, keep: &mut keep, scratch: &mut scratch });
        (keep, r)
    }

    fn stack_with_outliers(n: usize) -> Vec<f32> {
        let mut rng = Rng::new(11);
        let mut v: Vec<f32> = (0..n).map(|_| (100.0 + 2.0 * rng.gaussian()) as f32).collect();
        v[3] = 400.0; // satellite
        v[7] = 20.0; // dead / cloud
        v
    }

    #[test]
    fn every_method_removes_gross_outliers() {
        let v = stack_with_outliers(24);
        for m in [
            Rejection::Sigma { low: 3.0, high: 3.0 },
            Rejection::Winsorized { low: 3.0, high: 3.0 },
            Rejection::LinearFit { low: 3.0, high: 3.0 },
            Rejection::Gesd { max_outliers: 0.3, alpha: 0.05 },
            Rejection::Percentile { low: 0.2, high: 0.2 },
        ] {
            let (keep, r) = run(m, &v);
            assert!(!keep[3] && !keep[7], "{m:?}");
            assert!(r.high >= 1 && r.low >= 1, "{m:?}");
            let lost = keep.iter().filter(|k| !**k).count();
            assert!(lost <= 4, "{m:?} rejected {lost}");
        }
        let (keep, r) = run(Rejection::MinMax { low: 1, high: 1 }, &v);
        assert!(!keep[3] && !keep[7] && r.low == 1 && r.high == 1);
    }

    #[test]
    fn clean_gaussian_stacks_lose_few_samples() {
        let mut rng = Rng::new(5);
        let mut total = 0;
        for _ in 0..200 {
            let v: Vec<f32> = (0..30).map(|_| rng.gaussian() as f32).collect();
            let (keep, _) = run(Rejection::Winsorized { low: 3.0, high: 3.0 }, &v);
            total += keep.iter().filter(|k| !**k).count();
        }
        // 3σ two-sided: ~0.27 % of 6000 samples ≈ 16.
        assert!(total < 60, "{total}");
    }

    #[test]
    fn gesd_matches_rosner_example() {
        // Rosner (1983) example data: 54 values, 3 outliers at α = 0.05.
        let v: [f32; 54] = [
            -0.25, 0.68, 0.94, 1.15, 1.20, 1.26, 1.26, 1.34, 1.38, 1.43, 1.49, 1.49, 1.55, 1.56, 1.58, 1.65, 1.69,
            1.70, 1.76, 1.77, 1.81, 1.91, 1.94, 1.96, 1.99, 2.06, 2.09, 2.10, 2.14, 2.15, 2.23, 2.24, 2.26, 2.35, 2.37,
            2.40, 2.47, 2.54, 2.62, 2.64, 2.90, 2.92, 2.92, 2.93, 3.21, 3.26, 3.30, 3.59, 3.68, 4.30, 4.64, 5.34, 5.42,
            6.01,
        ];
        let (keep, r) = run(Rejection::Gesd { max_outliers: 10.0 / 54.0, alpha: 0.05 }, &v);
        assert_eq!(r.low + r.high, 3);
        assert!(!keep[51] && !keep[52] && !keep[53]);
    }

    #[test]
    fn t_quantile_close_to_tables() {
        assert!((student_t_quantile(0.975, 10.0) - 2.228).abs() < 2e-3);
        assert!((student_t_quantile(0.995, 30.0) - 2.750).abs() < 2e-3);
    }
}
