//! Small dense linear solver.

/// Solve `A·X = B` for `X` by Gaussian elimination with partial pivoting. `a` is `n × n` and
/// `b` is `n × k`, both row-major. `None` if `A` is (numerically) singular.
pub(crate) fn solve(mut a: Vec<f64>, mut b: Vec<f64>, n: usize, k: usize) -> Option<Vec<f64>> {
    if a.len() != n * n || b.len() != n * k {
        return None;
    }
    let scale = a.iter().fold(0.0f64, |m, v| m.max(v.abs()));
    if scale <= 0.0 || !scale.is_finite() {
        return None;
    }
    for col in 0..n {
        let piv = (col..n).max_by(|&i, &j| a[i * n + col].abs().total_cmp(&a[j * n + col].abs()))?;
        if a[piv * n + col].abs() <= scale * 1e-14 {
            return None;
        }
        if piv != col {
            for c in 0..n {
                a.swap(piv * n + c, col * n + c);
            }
            for c in 0..k {
                b.swap(piv * k + c, col * k + c);
            }
        }
        let d = a[col * n + col];
        for r in col + 1..n {
            let f = a[r * n + col] / d;
            if f == 0.0 {
                continue;
            }
            for c in col..n {
                a[r * n + c] -= f * a[col * n + c];
            }
            for c in 0..k {
                b[r * k + c] -= f * b[col * k + c];
            }
        }
    }
    let mut x = vec![0.0; n * k];
    for r in (0..n).rev() {
        for c in 0..k {
            let mut s = b[r * k + c];
            for j in r + 1..n {
                s -= a[r * n + j] * x[j * k + c];
            }
            x[r * k + c] = s / a[r * n + r];
        }
    }
    x.iter().all(|v| v.is_finite()).then_some(x)
}

#[cfg(test)]
mod tests {
    #[test]
    fn solves_and_detects_singular() {
        let x = super::solve(vec![2.0, 1.0, 1.0, 3.0], vec![3.0, 5.0], 2, 1).unwrap();
        assert!((x[0] - 0.8).abs() < 1e-12 && (x[1] - 1.4).abs() < 1e-12);
        assert!(super::solve(vec![1.0, 2.0, 2.0, 4.0], vec![1.0, 2.0], 2, 1).is_none());
    }
}
