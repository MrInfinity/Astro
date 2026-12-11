//! Least-squares transform fitting from point correspondences.

use astro_core::geom::Transform;

use crate::TransformModel;

/// Least-squares fit of a transform of type `model` that maps `src_pts[i]` onto `dst_pts[i]`.
///
/// Minimises `Σ |T(src_i) − dst_i|²` by solving the normal equations of the linear model.
/// Source coordinates are first centred and scaled to unit RMS radius (Hartley 1997,
/// "In defense of the eight-point algorithm", IEEE PAMI 19, 580), which keeps the `Poly2`
/// system well conditioned for multi-thousand-pixel coordinates; the coefficients are then
/// expanded back to raw pixel coordinates.
///
/// Returns `None` when the slices differ in length, hold too few pairs (affine needs ≥ 3,
/// `Poly2` ≥ 6), contain non-finite values, or are degenerate (e.g. collinear points).
pub fn fit_transform(src_pts: &[(f64, f64)], dst_pts: &[(f64, f64)], model: TransformModel) -> Option<Transform> {
    if src_pts.len() != dst_pts.len() {
        return None;
    }
    match model {
        TransformModel::Affine => {
            let (norm, [ax, ay]) = fit_normalized::<3>(src_pts, dst_pts)?;
            let (p, u0, v0) = (norm.p, norm.u0, norm.v0);
            let lin = |a: [f64; 3]| [a[0] + a[1] * u0 + a[2] * v0, a[1] * p, a[2] * p];
            let (x, y) = (lin(ax), lin(ay));
            Some(Transform::Affine([x[0], x[1], x[2], y[0], y[1], y[2]]))
        }
        TransformModel::Poly2 => {
            let (norm, [ax, ay]) = fit_normalized::<6>(src_pts, dst_pts)?;
            let (p, u0, v0) = (norm.p, norm.u0, norm.v0);
            // u = p·x + u0, v = p·y + v0; expand a0 + a1 u + a2 v + a3 u² + a4 uv + a5 v².
            let quad = |a: [f64; 6]| {
                [
                    a[0] + a[1] * u0 + a[2] * v0 + a[3] * u0 * u0 + a[4] * u0 * v0 + a[5] * v0 * v0,
                    p * (a[1] + 2.0 * a[3] * u0 + a[4] * v0),
                    p * (a[2] + a[4] * u0 + 2.0 * a[5] * v0),
                    p * p * a[3],
                    p * p * a[4],
                    p * p * a[5],
                ]
            };
            let (x, y) = (quad(ax), quad(ay));
            Some(Transform::Poly2([x[0], x[1], x[2], x[3], x[4], x[5], y[0], y[1], y[2], y[3], y[4], y[5]]))
        }
    }
}

/// Least-squares similarity (rotation, uniform scale, translation; no reflection) mapping
/// `src` onto `dst`, in closed form (Umeyama 1991, IEEE PAMI 13, 376, without the reflection
/// case). Needs at least two distinct source points.
pub(crate) fn fit_similarity(src: &[(f64, f64)], dst: &[(f64, f64)]) -> Option<Transform> {
    let n = src.len();
    if n < 2 || dst.len() != n {
        return None;
    }
    let inv_n = 1.0 / n as f64;
    let (sx, sy) = src.iter().fold((0.0, 0.0), |a, p| (a.0 + p.0, a.1 + p.1));
    let (dx, dy) = dst.iter().fold((0.0, 0.0), |a, p| (a.0 + p.0, a.1 + p.1));
    let (sx, sy, dx, dy) = (sx * inv_n, sy * inv_n, dx * inv_n, dy * inv_n);
    let (mut ss, mut a, mut b) = (0.0, 0.0, 0.0);
    for (s, d) in src.iter().zip(dst) {
        let (xs, ys, xd, yd) = (s.0 - sx, s.1 - sy, d.0 - dx, d.1 - dy);
        ss += xs * xs + ys * ys;
        a += xs * xd + ys * yd;
        b += xs * yd - ys * xd;
    }
    if ss.is_nan() || ss <= 1e-12 || !a.is_finite() || !b.is_finite() {
        return None;
    }
    let (a, b) = (a / ss, b / ss);
    // x' = a·x − b·y + tx, y' = b·x + a·y + ty.
    Some(Transform::Affine([dx - a * sx + b * sy, a, -b, dy - b * sx - a * sy, b, a]))
}

/// Maps raw coordinates to centred, unit-RMS-radius ones: `u = p·x + u0`, `v = p·y + v0`.
struct Normalizer {
    p: f64,
    u0: f64,
    v0: f64,
}

impl Normalizer {
    fn new(pts: &[(f64, f64)]) -> Option<Self> {
        let inv_n = 1.0 / pts.len() as f64;
        let (mx, my) = pts.iter().fold((0.0, 0.0), |a, p| (a.0 + p.0 * inv_n, a.1 + p.1 * inv_n));
        let r2 = pts.iter().map(|p| (p.0 - mx).powi(2) + (p.1 - my).powi(2)).sum::<f64>() * inv_n;
        let rms = r2.sqrt();
        if !rms.is_finite() || rms <= 1e-9 {
            return None;
        }
        let p = 1.0 / rms;
        Some(Self { p, u0: -mx * p, v0: -my * p })
    }
}

/// Fits `dst.x` and `dst.y` independently to the first `N` monomials of
/// `[1, u, v, u², uv, v²]` in normalised source coordinates.
fn fit_normalized<const N: usize>(src: &[(f64, f64)], dst: &[(f64, f64)]) -> Option<(Normalizer, [[f64; N]; 2])> {
    if src.len() < N || src.iter().chain(dst).any(|p| !p.0.is_finite() || !p.1.is_finite()) {
        return None;
    }
    let norm = Normalizer::new(src)?;
    let mut ata = [[0.0; N]; N];
    let mut atb = [[0.0; N]; 2];
    for (s, d) in src.iter().zip(dst) {
        let (u, v) = (norm.p * s.0 + norm.u0, norm.p * s.1 + norm.v0);
        let full = [1.0, u, v, u * u, u * v, v * v];
        let b: [f64; N] = std::array::from_fn(|i| full[i]);
        for i in 0..N {
            for j in i..N {
                ata[i][j] += b[i] * b[j];
            }
            atb[0][i] += b[i] * d.0;
            atb[1][i] += b[i] * d.1;
        }
    }
    for i in 0..N {
        for j in 0..i {
            ata[i][j] = ata[j][i];
        }
    }
    let sol = solve_spd(ata, atb)?;
    Some((norm, sol))
}

/// Solves `A·x = b` for two right-hand sides by Cholesky decomposition of the symmetric
/// positive-definite normal matrix `A`. Returns `None` if `A` is (numerically) singular.
fn solve_spd<const N: usize>(a: [[f64; N]; N], b: [[f64; N]; 2]) -> Option<[[f64; N]; 2]> {
    let scale = (0..N).map(|i| a[i][i]).fold(0.0, f64::max);
    if scale.is_nan() || scale <= 0.0 {
        return None;
    }
    let mut l = [[0.0; N]; N];
    for i in 0..N {
        for j in 0..=i {
            let s = a[i][j] - (0..j).map(|k| l[i][k] * l[j][k]).sum::<f64>();
            if i == j {
                if s.is_nan() || s <= 1e-10 * scale {
                    return None;
                }
                l[i][i] = s.sqrt();
            } else {
                l[i][j] = s / l[j][j];
            }
        }
    }
    let mut out = [[0.0; N]; 2];
    for (rhs, x) in b.iter().zip(out.iter_mut()) {
        // Forward substitution L·z = b, then back substitution Lᵀ·x = z.
        let mut z = [0.0; N];
        for i in 0..N {
            z[i] = (rhs[i] - (0..i).map(|k| l[i][k] * z[k]).sum::<f64>()) / l[i][i];
        }
        for i in (0..N).rev() {
            x[i] = (z[i] - (i + 1..N).map(|k| l[k][i] * x[k]).sum::<f64>()) / l[i][i];
        }
    }
    out.iter().flatten().all(|v| v.is_finite()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grid_points() -> Vec<(f64, f64)> {
        (0..7).flat_map(|i| (0..5).map(move |j| (i as f64 * 700.0 + 13.0, j as f64 * 900.0 + 5.0))).collect()
    }

    fn assert_same(a: &Transform, b: &Transform, pts: &[(f64, f64)], tol: f64) {
        for p in pts {
            let (pa, pb) = (a.apply(p.0, p.1), b.apply(p.0, p.1));
            assert!((pa.0 - pb.0).abs() < tol && (pa.1 - pb.1).abs() < tol, "{pa:?} vs {pb:?} at {p:?}");
        }
    }

    #[test]
    fn affine_exact_recovery() {
        let truth = Transform::Affine([12.0, 1.001, -0.02, -40.0, 0.021, 0.998]);
        let src = grid_points();
        let dst: Vec<_> = src.iter().map(|p| truth.apply(p.0, p.1)).collect();
        let fit = fit_transform(&src, &dst, TransformModel::Affine).unwrap();
        let (Transform::Affine(a), Transform::Affine(b)) = (fit, truth) else { panic!("model") };
        for (x, y) in a.iter().zip(&b) {
            assert!((x - y).abs() < 1e-9, "{a:?} vs {b:?}");
        }
    }

    #[test]
    fn poly2_exact_recovery_on_large_coordinates() {
        let truth = Transform::Poly2([3.0, 1.0002, 0.001, 2e-7, -1e-7, 3e-7, -5.0, -0.001, 0.9997, -1e-7, 2e-7, 1e-7]);
        let src = grid_points();
        let dst: Vec<_> = src.iter().map(|p| truth.apply(p.0, p.1)).collect();
        let fit = fit_transform(&src, &dst, TransformModel::Poly2).unwrap();
        assert!(matches!(fit, Transform::Poly2(_)));
        assert_same(&fit, &truth, &src, 1e-7);
    }

    #[test]
    fn similarity_closed_form() {
        let truth = Transform::similarity(1.03, 2.5, 100.0, -50.0);
        let src = [(0.0, 0.0), (100.0, 10.0), (30.0, 80.0)];
        let dst: Vec<_> = src.iter().map(|p| truth.apply(p.0, p.1)).collect();
        assert_same(&fit_similarity(&src, &dst).unwrap(), &truth, &src, 1e-9);
        assert!(fit_similarity(&src[..1], &dst[..1]).is_none());
    }

    #[test]
    fn degenerate_inputs_are_rejected() {
        let line: Vec<(f64, f64)> = (0..10).map(|i| (i as f64, 2.0 * i as f64)).collect();
        assert!(fit_transform(&line, &line, TransformModel::Affine).is_none());
        let few = [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0), (2.0, 0.5)];
        assert!(fit_transform(&few, &few, TransformModel::Poly2).is_none());
        assert!(fit_transform(&few[..2], &few[..2], TransformModel::Affine).is_none());
        assert!(fit_transform(&few, &few[..4], TransformModel::Affine).is_none());
        let id = fit_transform(&few[..3], &few[..3], TransformModel::Affine).unwrap();
        assert_same(&id, &Transform::IDENTITY, &few, 1e-12);
        let mut bad = few.to_vec();
        bad[0].0 = f64::NAN;
        assert!(fit_transform(&bad, &few, TransformModel::Affine).is_none());
    }
}
