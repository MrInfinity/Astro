//! Plane transforms between image coordinates (pixel centres at integer positions).
//!
//! Registration fits these from star correspondences; resampling and drizzle evaluate them.

use serde::{Deserialize, Serialize};

/// A mapping `(x, y) → (x', y')`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "model", content = "coefficients", rename_all = "snake_case")]
pub enum Transform {
    /// `x' = c0 + c1·x + c2·y`, `y' = c3 + c4·x + c5·y`.
    Affine([f64; 6]),
    /// Second-order polynomial: `x' = c0 + c1·x + c2·y + c3·x² + c4·x·y + c5·y²`, and
    /// `y'` likewise with `c6..c11`. Absorbs mild field distortion between frames.
    Poly2([f64; 12]),
}

impl Transform {
    pub const IDENTITY: Transform = Transform::Affine([0.0, 1.0, 0.0, 0.0, 0.0, 1.0]);

    /// Rotation by `angle` radians about the origin, uniform `scale`, then translation.
    pub fn similarity(scale: f64, angle: f64, tx: f64, ty: f64) -> Self {
        let (s, c) = angle.sin_cos();
        Transform::Affine([tx, scale * c, -scale * s, ty, scale * s, scale * c])
    }

    pub fn translation(tx: f64, ty: f64) -> Self {
        Transform::Affine([tx, 1.0, 0.0, ty, 0.0, 1.0])
    }

    #[inline]
    pub fn apply(&self, x: f64, y: f64) -> (f64, f64) {
        match self {
            Transform::Affine(c) => (c[0] + c[1] * x + c[2] * y, c[3] + c[4] * x + c[5] * y),
            Transform::Poly2(c) => {
                let (xx, xy, yy) = (x * x, x * y, y * y);
                (
                    c[0] + c[1] * x + c[2] * y + c[3] * xx + c[4] * xy + c[5] * yy,
                    c[6] + c[7] * x + c[8] * y + c[9] * xx + c[10] * xy + c[11] * yy,
                )
            }
        }
    }

    /// Jacobian `[[∂x'/∂x, ∂x'/∂y], [∂y'/∂x, ∂y'/∂y]]` at `(x, y)`.
    pub fn jacobian(&self, x: f64, y: f64) -> [[f64; 2]; 2] {
        match self {
            Transform::Affine(c) => [[c[1], c[2]], [c[4], c[5]]],
            Transform::Poly2(c) => [
                [c[1] + 2.0 * c[3] * x + c[4] * y, c[2] + c[4] * x + 2.0 * c[5] * y],
                [c[7] + 2.0 * c[9] * x + c[10] * y, c[8] + c[10] * x + 2.0 * c[11] * y],
            ],
        }
    }

    /// Local area scale factor `|det J|` at `(x, y)`.
    pub fn area_scale(&self, x: f64, y: f64) -> f64 {
        let j = self.jacobian(x, y);
        (j[0][0] * j[1][1] - j[0][1] * j[1][0]).abs()
    }

    /// Exact inverse of an affine transform; `None` for a polynomial or a singular matrix.
    pub fn inverse(&self) -> Option<Transform> {
        let Transform::Affine(c) = self else { return None };
        let det = c[1] * c[5] - c[2] * c[4];
        if det.abs() < 1e-12 {
            return None;
        }
        let (a, b, d, e) = (c[5] / det, -c[2] / det, -c[4] / det, c[1] / det);
        Some(Transform::Affine([-(a * c[0] + b * c[3]), a, b, -(d * c[0] + e * c[3]), d, e]))
    }

    /// `self ∘ first`: apply `first`, then `self`. Only affine ∘ affine is closed.
    pub fn after(&self, first: &Transform) -> Option<Transform> {
        let (Transform::Affine(a), Transform::Affine(b)) = (self, first) else { return None };
        Some(Transform::Affine([
            a[0] + a[1] * b[0] + a[2] * b[3],
            a[1] * b[1] + a[2] * b[4],
            a[1] * b[2] + a[2] * b[5],
            a[3] + a[4] * b[0] + a[5] * b[3],
            a[4] * b[1] + a[5] * b[4],
            a[4] * b[2] + a[5] * b[5],
        ]))
    }

    /// Mean scale, rotation (degrees) and translation of the linear part at `(x, y)`, for reports.
    pub fn describe_at(&self, x: f64, y: f64) -> TransformSummary {
        let j = self.jacobian(x, y);
        let (px, py) = self.apply(x, y);
        TransformSummary {
            scale: self.area_scale(x, y).sqrt(),
            rotation_deg: j[1][0].atan2(j[0][0]).to_degrees(),
            shift_x: px - x,
            shift_y: py - y,
        }
    }
}

impl Default for Transform {
    fn default() -> Self {
        Self::IDENTITY
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct TransformSummary {
    pub scale: f64,
    pub rotation_deg: f64,
    pub shift_x: f64,
    pub shift_y: f64,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: (f64, f64), b: (f64, f64)) -> bool {
        (a.0 - b.0).abs() < 1e-9 && (a.1 - b.1).abs() < 1e-9
    }

    #[test]
    fn inverse_and_compose() {
        let t = Transform::similarity(1.02, 0.3, 12.5, -7.0);
        let inv = t.inverse().unwrap();
        let p = t.apply(100.0, 40.0);
        assert!(close(inv.apply(p.0, p.1), (100.0, 40.0)));
        let id = inv.after(&t).unwrap();
        assert!(close(id.apply(3.0, 9.0), (3.0, 9.0)));
        assert!((t.area_scale(0.0, 0.0) - 1.02f64.powi(2)).abs() < 1e-12);
        let s = t.describe_at(0.0, 0.0);
        assert!((s.rotation_deg - 0.3f64.to_degrees()).abs() < 1e-9);
    }

    #[test]
    fn poly_jacobian_matches_finite_difference() {
        let t = Transform::Poly2([1.0, 1.01, 0.02, 1e-5, -2e-5, 3e-6, -2.0, -0.01, 0.99, 4e-6, 1e-5, -1e-5]);
        let (x, y, h) = (300.0, 200.0, 1e-3);
        let j = t.jacobian(x, y);
        let dx = (t.apply(x + h, y).0 - t.apply(x - h, y).0) / (2.0 * h);
        let dy = (t.apply(x, y + h).1 - t.apply(x, y - h).1) / (2.0 * h);
        assert!((j[0][0] - dx).abs() < 1e-6 && (j[1][1] - dy).abs() < 1e-6);
        assert!(t.inverse().is_none());
    }

    #[test]
    fn serde_shape() {
        let s = serde_json::to_string(&Transform::translation(1.0, 2.0)).unwrap();
        assert_eq!(s, r#"{"model":"affine","coefficients":[1.0,1.0,0.0,2.0,0.0,1.0]}"#);
    }
}
