//! Position of the Sun (Meeus ch. 25, "low accuracy" method: ≈ 0.01° — about 1 s of time in
//! rise/set and twilight computations, far below what planning needs).

use serde::{Deserialize, Serialize};

use crate::coords::{Ecliptic, Equatorial, ecliptic_to_equatorial, mean_obliquity_deg};
use crate::math::{cos_d, norm_deg, sin_d};
use crate::time::julian_centuries;

/// Apparent geocentric position of the Sun.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SunPosition {
    /// Apparent right ascension and declination (equinox of date).
    pub equatorial: Equatorial,
    /// Apparent ecliptic longitude λ (latitude taken as 0), degrees.
    pub apparent_longitude_deg: f64,
    /// Geometric (true) longitude ☉ referred to the mean equinox of date, degrees.
    pub true_longitude_deg: f64,
    /// Earth–Sun distance, astronomical units.
    pub distance_au: f64,
}

struct SunTerms {
    true_lon: f64,
    distance_au: f64,
    omega: f64,
}

fn sun_terms(t: f64) -> SunTerms {
    let l0 = 280.466_46 + t * (36_000.769_83 + 0.000_303_2 * t);
    let m = 357.529_11 + t * (35_999.050_29 - 0.000_153_7 * t);
    let e = 0.016_708_634 - t * (0.000_042_037 + 0.000_000_126_7 * t);
    let c = (1.914_602 - t * (0.004_817 + 0.000_014 * t)) * sin_d(m)
        + (0.019_993 - 0.000_101 * t) * sin_d(2.0 * m)
        + 0.000_289 * sin_d(3.0 * m);
    let true_lon = norm_deg(l0 + c);
    let nu = m + c;
    let distance_au = 1.000_001_018 * (1.0 - e * e) / (1.0 + e * cos_d(nu));
    SunTerms { true_lon, distance_au, omega: 125.04 - 1_934.136 * t }
}

/// Geometric longitude ☉ of the Sun (mean equinox of date), degrees — used by the aberration
/// correction (Meeus eq. 23.3).
pub fn sun_true_longitude_deg(jde: f64) -> f64 {
    sun_terms(julian_centuries(jde)).true_lon
}

/// Apparent position of the Sun at a TT Julian date (Meeus ch. 25, eqs. 25.2–25.8).
pub fn sun_position(jde: f64) -> SunPosition {
    let t = julian_centuries(jde);
    let s = sun_terms(t);
    // Apparent longitude: correct for nutation and aberration (Meeus p. 164).
    let lambda = norm_deg(s.true_lon - 0.005_69 - 0.004_78 * sin_d(s.omega));
    // Obliquity corrected with the dominant nutation term (eq. 25.8).
    let eps = mean_obliquity_deg(jde) + 0.002_56 * cos_d(s.omega);
    let equatorial = ecliptic_to_equatorial(Ecliptic { lon_deg: lambda, lat_deg: 0.0 }, eps);
    SunPosition {
        equatorial,
        apparent_longitude_deg: lambda,
        true_longitude_deg: s.true_lon,
        distance_au: s.distance_au,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meeus_example_25a() {
        // 1992 October 13.0 TD: ☉ = 199.90988°, R = 0.99766 AU, λ = 199.90895°,
        // α = 198.38083° (13h13m31.4s), δ = −7.78507° (−7°47′06″).
        let p = sun_position(2_448_908.5);
        assert!((p.true_longitude_deg - 199.909_88).abs() < 1e-5, "{p:?}");
        assert!((p.distance_au - 0.997_66).abs() < 1e-5, "{p:?}");
        assert!((p.apparent_longitude_deg - 199.908_95).abs() < 1e-5, "{p:?}");
        assert!((p.equatorial.ra_deg - 198.380_83).abs() < 1e-5, "{p:?}");
        assert!((p.equatorial.dec_deg + 7.785_07).abs() < 1e-5, "{p:?}");
    }
}
