//! Small angle helpers shared by the modules (degrees in, degrees out).

/// Normalize an angle to `[0, 360)`.
pub(crate) fn norm_deg(x: f64) -> f64 {
    let r = x.rem_euclid(360.0);
    // rem_euclid can return 360.0 for tiny negative inputs because of rounding.
    if r >= 360.0 { 0.0 } else { r }
}

/// Normalize an angle to `[-180, 180)`.
pub(crate) fn norm_deg_signed(x: f64) -> f64 {
    let r = norm_deg(x);
    if r >= 180.0 { r - 360.0 } else { r }
}

pub(crate) fn sin_d(x: f64) -> f64 {
    x.to_radians().sin()
}

pub(crate) fn cos_d(x: f64) -> f64 {
    x.to_radians().cos()
}

pub(crate) fn tan_d(x: f64) -> f64 {
    x.to_radians().tan()
}

/// `asin` in degrees with the argument clamped to `[-1, 1]` (rounding can push it slightly out).
pub(crate) fn asin_d(x: f64) -> f64 {
    x.clamp(-1.0, 1.0).asin().to_degrees()
}

pub(crate) fn atan2_d(y: f64, x: f64) -> f64 {
    y.atan2(x).to_degrees()
}

/// Seconds of arc to degrees.
pub(crate) const ARCSEC: f64 = 1.0 / 3600.0;

/// Quadratic (three-point) interpolation, Meeus eq. 3.3: `y = y2 + n/2·(a + b + n·c)` for
/// tabular values `y1, y2, y3` at equally spaced arguments and interpolating factor `n`
/// (`n = 0` at `y2`).
pub(crate) fn interpolate3(y1: f64, y2: f64, y3: f64, n: f64) -> f64 {
    let a = y2 - y1;
    let b = y3 - y2;
    let c = b - a;
    y2 + n / 2.0 * (a + b + n * c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalization() {
        assert_eq!(norm_deg(-1e-18), 0.0);
        assert_eq!(norm_deg(725.0), 5.0);
        assert_eq!(norm_deg_signed(190.0), -170.0);
        assert_eq!(norm_deg_signed(-180.0), -180.0);
    }

    #[test]
    fn meeus_example_3a() {
        // Distance of Mars (AU) tabulated for 1992 Nov 9, 10, 11; interpolate to Nov 10 at 4h21m TD.
        let n = (4.0 + 21.0 / 60.0) / 24.0;
        let y = interpolate3(0.884_226, 0.877_366, 0.870_531, n);
        assert!((y - 0.876_125).abs() < 1e-6, "{y}");
    }
}
