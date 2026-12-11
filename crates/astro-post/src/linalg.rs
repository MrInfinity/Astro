//! Small dense solvers in `f64`: Householder-QR least squares and LU with partial pivoting.
//!
//! Sizes here are modest (≤ 15 polynomial terms; ≤ a few thousand thin-plate centres), so
//! straightforward algorithms (Golub & Van Loan, *Matrix Computations*, 4th ed., §5.2 and
//! §3.4) are adequate; the LU trailing update is parallelized for large systems.

use rayon::prelude::*;

/// Least-squares solution of `A·X ≈ B` for a row-major `m × n` matrix `A` (m ≥ n) and
/// `k` right-hand sides (`B` row-major `m × k`). Returns `X` row-major `n × k`, or `None`
/// when `A` is (numerically) rank deficient.
pub(crate) fn lstsq(a: &[f64], m: usize, n: usize, b: &[f64], k: usize) -> Option<Vec<f64>> {
    assert_eq!(a.len(), m * n);
    assert_eq!(b.len(), m * k);
    if m < n {
        return None;
    }
    let mut a = a.to_vec();
    let mut b = b.to_vec();
    let scale = a.iter().fold(0.0f64, |s, v| s.max(v.abs())).max(f64::MIN_POSITIVE);
    let mut v = vec![0.0; m];
    for j in 0..n {
        let norm = (j..m).map(|i| a[i * n + j] * a[i * n + j]).sum::<f64>().sqrt();
        if norm <= 1e-12 * scale {
            return None;
        }
        let alpha = if a[j * n + j] > 0.0 { -norm } else { norm };
        for i in j..m {
            v[i] = a[i * n + j];
        }
        v[j] -= alpha;
        let vn2: f64 = (j..m).map(|i| v[i] * v[i]).sum();
        if vn2 == 0.0 {
            continue;
        }
        for c in j..n {
            let s: f64 = (j..m).map(|i| v[i] * a[i * n + c]).sum::<f64>() * 2.0 / vn2;
            for i in j..m {
                a[i * n + c] -= s * v[i];
            }
        }
        for c in 0..k {
            let s: f64 = (j..m).map(|i| v[i] * b[i * k + c]).sum::<f64>() * 2.0 / vn2;
            for i in j..m {
                b[i * k + c] -= s * v[i];
            }
        }
    }
    // Back substitution with the upper-triangular R (first n rows).
    let mut x = vec![0.0; n * k];
    for c in 0..k {
        for i in (0..n).rev() {
            let mut s = b[i * k + c];
            for jj in i + 1..n {
                s -= a[i * n + jj] * x[jj * k + c];
            }
            x[i * k + c] = s / a[i * n + i];
        }
    }
    Some(x)
}

/// Solve the square system `A·X = B` (`A` row-major `n × n`, `B` row-major `n × k`) by LU
/// decomposition with partial pivoting. Returns `None` for a singular matrix.
pub(crate) fn lu_solve(a: &[f64], n: usize, b: &[f64], k: usize) -> Option<Vec<f64>> {
    assert_eq!(a.len(), n * n);
    assert_eq!(b.len(), n * k);
    // Augmented matrix [A | B], width n + k; row operations act on both.
    let wd = n + k;
    let mut m = vec![0.0; n * wd];
    for i in 0..n {
        m[i * wd..i * wd + n].copy_from_slice(&a[i * n..(i + 1) * n]);
        m[i * wd + n..(i + 1) * wd].copy_from_slice(&b[i * k..(i + 1) * k]);
    }
    let scale = a.iter().fold(0.0f64, |s, v| s.max(v.abs())).max(f64::MIN_POSITIVE);
    for col in 0..n {
        let piv = (col..n).max_by(|&p, &q| m[p * wd + col].abs().total_cmp(&m[q * wd + col].abs()))?;
        if m[piv * wd + col].abs() <= 1e-14 * scale {
            return None;
        }
        if piv != col {
            for c in 0..wd {
                m.swap(col * wd + c, piv * wd + c);
            }
        }
        let (top, rest) = m.split_at_mut((col + 1) * wd);
        let prow = &top[col * wd..];
        let pv = prow[col];
        let update = |row: &mut [f64]| {
            let f = row[col] / pv;
            if f != 0.0 {
                for (r, p) in row[col..].iter_mut().zip(&prow[col..]) {
                    *r -= f * p;
                }
            }
        };
        if (n - col) * (wd - col) > 32_768 {
            rest.par_chunks_mut(wd).for_each(update);
        } else {
            rest.chunks_mut(wd).for_each(update);
        }
    }
    let mut x = vec![0.0; n * k];
    for c in 0..k {
        for i in (0..n).rev() {
            let mut s = m[i * wd + n + c];
            for j in i + 1..n {
                s -= m[i * wd + j] * x[j * k + c];
            }
            x[i * k + c] = s / m[i * wd + i];
        }
    }
    Some(x)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lstsq_recovers_exact_line() {
        // y = 2 + 3x, two RHS (second is y·2).
        let xs = [0.0, 1.0, 2.0, 3.0, 4.0];
        let a: Vec<f64> = xs.iter().flat_map(|&x| [1.0, x]).collect();
        let b: Vec<f64> = xs.iter().flat_map(|&x| [2.0 + 3.0 * x, 4.0 + 6.0 * x]).collect();
        let x = lstsq(&a, 5, 2, &b, 2).unwrap();
        for (got, want) in x.iter().zip([2.0, 4.0, 3.0, 6.0]) {
            assert!((got - want).abs() < 1e-12);
        }
        // Rank deficient: identical columns.
        assert!(lstsq(&[1.0, 1.0, 2.0, 2.0, 3.0, 3.0], 3, 2, &[1.0, 2.0, 3.0], 1).is_none());
    }

    #[test]
    fn lu_needs_pivoting() {
        // Zero leading entry forces a row swap; indefinite saddle-point style matrix.
        let a = [0.0, 1.0, 1.0, 1.0, 0.0, 1.0, 1.0, 1.0, 0.0];
        let want = [1.0, -2.0, 3.0];
        let b: Vec<f64> = (0..3).map(|i| (0..3).map(|j| a[i * 3 + j] * want[j]).sum()).collect();
        let x = lu_solve(&a, 3, &b, 1).unwrap();
        for (g, w) in x.iter().zip(want) {
            assert!((g - w).abs() < 1e-12);
        }
        assert!(lu_solve(&[1.0, 2.0, 2.0, 4.0], 2, &[1.0, 1.0], 1).is_none());
    }
}
