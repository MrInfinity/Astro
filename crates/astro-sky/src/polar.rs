//! Polar-misalignment effects for an RA-only tracker (e.g. Sky-Watcher Star Adventurer):
//! declination drift, residual RA drift and field rotation (DESIGN §4.5).
//!
//! **Model.** A tracker turns the camera about its mount axis **a** at the sidereal rate ω while
//! the sky turns about the true pole **p**. To first order in the small misalignment
//! **e** = **a** − **p**, the sky moves in the camera frame as a rigid rotation with angular
//! velocity ω·**e**. Writing **e** in the hour-angle frame (x̂ toward H = 0 on the equator, ŷ
//! toward the east point, ẑ = pole) as `e = (Δalt, Δaz·cos φ, 0)`, a star at hour angle H and
//! declination δ (unit vector **s**) has
//!
//! * velocity ω·**e**×**s**, whose components are
//!   - Dec drift: `dδ/dt = −ω·(Δalt·sin H + Δaz·cos φ·cos H)`
//!   - RA drift (on the sky, eastward): `ω·sin δ·(Δaz·cos φ·sin H − Δalt·cos H)`
//! * field rotation about the line of sight ω·(**e**·**s**):
//!   - unguided: `ω·cos δ·(Δalt·cos H − Δaz·cos φ·sin H)`
//!   - guided (the guider cancels the drift of the guide star; the RA correction about **a**
//!     adds a rotation): `ω·(Δalt·cos H − Δaz·cos φ·sin H) / cos δ`.
//!
//! These are the standard drift-alignment relations (meridian star → azimuth error only; star
//! low in the east → altitude error only; 1′ of error gives at most ≈ 0.26″/min of Dec drift),
//! cf. F. Barrett, *Determining Polar Axis Alignment Accuracy* (2008), which gives the same
//! small-angle drift and field-rotation relations. The derivation above is checked numerically
//! against exact rotations in the tests.
//!
//! Sign conventions: `az_error_arcmin > 0` = mount axis points **east** of the true pole;
//! `alt_error_arcmin > 0` = axis points **above** the pole. Hour angle is positive west.
//! Positive Dec drift = the star moves north in the frame. Positive field rotation = the star
//! field turns **clockwise** as seen by the observer in a non-mirrored view (north up, east
//! left). Northern hemisphere only (the frame is built on the north celestial pole).

use serde::{Deserialize, Serialize};

use crate::coords::{Atmosphere, refraction_saemundsson_arcmin};
use crate::math::{cos_d, sin_d};

/// Sidereal rotation rate of the Earth, rad/s.
pub const SIDEREAL_RATE_RAD_PER_S: f64 = 7.292_115_9e-5;
const RAD_TO_ARCSEC: f64 = 206_264.806_247;

/// Polar-axis misalignment.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PolarError {
    /// Azimuth error, arcminutes (positive = axis east of the pole).
    pub az_error_arcmin: f64,
    /// Altitude error, arcminutes (positive = axis above the pole).
    pub alt_error_arcmin: f64,
}

impl PolarError {
    /// Total angular misalignment, arcminutes (`√(Δalt² + (Δaz·cos φ)²)`).
    pub fn total_arcmin(&self, lat_deg: f64) -> f64 {
        self.alt_error_arcmin.hypot(self.az_error_arcmin * cos_d(lat_deg))
    }
}

/// Whether the guider corrects the drift.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Guiding {
    /// Unguided tracking.
    Unguided,
    /// The guide star is held fixed (RA guiding on an RA-only tracker leaves the Dec drift, but
    /// Dec corrections — about an axis perpendicular to the line of sight — add no rotation, so
    /// the field-rotation figure is the same).
    Guided,
}

/// Drift and field rotation caused by a polar misalignment, for one target position.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PolarDrift {
    /// Declination drift, ″/min (positive = northward).
    pub dec_drift_arcsec_per_min: f64,
    /// RA drift on the sky, ″/min (positive = eastward). With RA guiding this is corrected.
    pub ra_drift_arcsec_per_min: f64,
    /// Total drift on the sky (unguided), ″/min.
    pub total_drift_arcsec_per_min: f64,
    /// Field rotation rate, degrees per hour (positive = clockwise, see module docs).
    pub field_rotation_deg_per_hour: f64,
    /// Arc travelled because of field rotation at `radius_arcsec` from the frame centre, ″/min.
    pub rotation_arcsec_per_min_at_radius: f64,
    /// The radius used, ″.
    pub radius_arcsec: f64,
}

/// Drift and field rotation for a target at hour angle `ha_deg`, declination `dec_deg`, from
/// latitude `lat_deg`, for a field point `radius_arcsec` from the centre (e.g. half the frame
/// diagonal for the corners).
pub fn polar_drift(
    error: PolarError,
    ha_deg: f64,
    dec_deg: f64,
    lat_deg: f64,
    radius_arcsec: f64,
    guiding: Guiding,
) -> PolarDrift {
    let w = SIDEREAL_RATE_RAD_PER_S;
    let ex = (error.alt_error_arcmin / 60.0).to_radians();
    let ey = (error.az_error_arcmin / 60.0).to_radians() * cos_d(lat_deg);
    let (sh, ch) = (sin_d(ha_deg), cos_d(ha_deg));
    let (sd, cd) = (sin_d(dec_deg), cos_d(dec_deg));
    let per_min = |rad_per_s: f64| rad_per_s * RAD_TO_ARCSEC * 60.0;
    let dec = -w * (ex * sh + ey * ch);
    let ra = w * sd * (ey * sh - ex * ch);
    let k = ex * ch - ey * sh;
    let rot = match guiding {
        Guiding::Unguided => w * cd * k,
        Guiding::Guided => w * k / cd.max(1e-6),
    };
    PolarDrift {
        dec_drift_arcsec_per_min: per_min(dec),
        ra_drift_arcsec_per_min: per_min(ra),
        total_drift_arcsec_per_min: per_min(dec.hypot(ra)),
        field_rotation_deg_per_hour: rot.to_degrees() * 3600.0,
        rotation_arcsec_per_min_at_radius: rot * radius_arcsec * 60.0,
        radius_arcsec,
    }
}

/// Apparent (refracted) altitude of the celestial pole at latitude `lat_deg`: the point a
/// polar-alignment routine should aim the axis at when it works from refracted positions.
pub fn refracted_pole_altitude_deg(lat_deg: f64, atm: Atmosphere) -> f64 {
    lat_deg + refraction_saemundsson_arcmin(lat_deg, atm) / 60.0
}

#[cfg(test)]
mod tests {
    use super::*;

    type V3 = [f64; 3];

    fn rotate(v: V3, axis: V3, angle: f64) -> V3 {
        // Rodrigues' formula (axis must be a unit vector).
        let (s, c) = angle.sin_cos();
        let d = axis[0] * v[0] + axis[1] * v[1] + axis[2] * v[2];
        let x = [axis[1] * v[2] - axis[2] * v[1], axis[2] * v[0] - axis[0] * v[2], axis[0] * v[1] - axis[1] * v[0]];
        std::array::from_fn(|i| v[i] * c + x[i] * s + axis[i] * d * (1.0 - c))
    }

    fn star(ha: f64, dec: f64) -> V3 {
        [cos_d(dec) * cos_d(ha), -cos_d(dec) * sin_d(ha), sin_d(dec)]
    }

    /// Mount axis from exact rotations: tilt the pole toward the zenith by Δalt, then turn it
    /// about the zenith toward the east by Δaz.
    fn mount_axis(err: PolarError, lat: f64) -> V3 {
        let tilt = rotate([0.0, 0.0, 1.0], [0.0, 1.0, 0.0], (err.alt_error_arcmin / 60.0).to_radians());
        let zenith = [cos_d(lat), 0.0, sin_d(lat)];
        rotate(tilt, zenith, -(err.az_error_arcmin / 60.0).to_radians())
    }

    /// Star position in the camera frame after `t` seconds: sky turns west about the pole, the
    /// tracker turns the camera west about its axis.
    fn camera_view(s: V3, axis: V3, t: f64) -> V3 {
        let th = SIDEREAL_RATE_RAD_PER_S * t;
        rotate(rotate(s, [0.0, 0.0, 1.0], -th), axis, th)
    }

    #[test]
    fn matches_exact_rotation() {
        let lat = 45.0;
        // Short interval so second-order terms (∝ ω·t) stay negligible; rates scaled to per minute/hour.
        let t = 10.0;
        for (az, alt) in [(10.0, 0.0), (0.0, 10.0), (-7.0, 4.0)] {
            let err = PolarError { az_error_arcmin: az, alt_error_arcmin: alt };
            let axis = mount_axis(err, lat);
            // The formulas are first order in the misalignment |e|: allow 0.5 % of the drift
            // scale ω·|e| (second-order terms, e.g. from building the axis with finite rotations).
            let scale_drift = err.total_arcmin(lat) * 0.2625; // ″/min
            let scale_rot = 15.041 * (err.total_arcmin(lat) / 60.0).to_radians(); // °/h
            for (ha, dec) in [(0.0, 0.0), (-60.0, 20.0), (45.0, 60.0), (-120.0, -10.0)] {
                let d = polar_drift(err, ha, dec, lat, 3600.0, Guiding::Unguided);
                let s0 = star(ha, dec);
                let s1 = camera_view(s0, axis, t);
                let dec1 = s1[2].asin().to_degrees();
                let dec_drift = (dec1 - dec) * 3600.0 * 60.0 / t; // ″/min
                assert!(
                    (dec_drift - d.dec_drift_arcsec_per_min).abs() < 5e-3 * scale_drift,
                    "{az},{alt} H={ha} δ={dec}: {dec_drift} vs {d:?}"
                );
                // Field rotation: turn of a 1° offset vector about the line of sight.
                let north = [-sin_d(dec) * cos_d(ha), sin_d(dec) * sin_d(ha), cos_d(dec)];
                let p0: V3 = std::array::from_fn(|i| s0[i] + 0.017_452 * north[i]);
                let p1 = camera_view(p0, axis, t);
                let v0: V3 = std::array::from_fn(|i| p0[i] - s0[i]);
                let v1: V3 = std::array::from_fn(|i| p1[i] - s1[i]);
                let cross =
                    [v0[1] * v1[2] - v0[2] * v1[1], v0[2] * v1[0] - v0[0] * v1[2], v0[0] * v1[1] - v0[1] * v1[0]];
                let dot: f64 = (0..3).map(|i| v0[i] * v1[i]).sum();
                let sin_a: f64 = (0..3).map(|i| cross[i] * s0[i]).sum();
                let angle = sin_a.atan2(dot).to_degrees() * 3600.0 / t; // per hour
                assert!(
                    (angle - d.field_rotation_deg_per_hour).abs() < 5e-3 * scale_rot,
                    "{az},{alt} H={ha} δ={dec}: {angle} vs {}",
                    d.field_rotation_deg_per_hour
                );
            }
        }
    }

    #[test]
    fn drift_alignment_rules_of_thumb() {
        // Meridian star on the equator: Dec drift from the azimuth error only;
        // 1′ of error at the equator-equivalent gives ≈ 0.262″/min.
        let lat = 0.0;
        let d = polar_drift(
            PolarError { az_error_arcmin: 1.0, alt_error_arcmin: 0.0 },
            0.0,
            0.0,
            lat,
            0.0,
            Guiding::Unguided,
        );
        assert!((d.dec_drift_arcsec_per_min.abs() - 0.2625).abs() < 1e-3, "{d:?}");
        let d = polar_drift(
            PolarError { az_error_arcmin: 0.0, alt_error_arcmin: 5.0 },
            0.0,
            0.0,
            45.0,
            0.0,
            Guiding::Unguided,
        );
        assert!(d.dec_drift_arcsec_per_min.abs() < 1e-12);
        // Star in the east (H = −90°): altitude error only.
        let d = polar_drift(
            PolarError { az_error_arcmin: 5.0, alt_error_arcmin: 0.0 },
            -90.0,
            0.0,
            45.0,
            0.0,
            Guiding::Unguided,
        );
        assert!(d.dec_drift_arcsec_per_min.abs() < 1e-12);
        // Guided rotation = unguided / cos²δ.
        let e = PolarError { az_error_arcmin: 10.0, alt_error_arcmin: 5.0 };
        let u = polar_drift(e, 30.0, 60.0, 50.0, 1000.0, Guiding::Unguided);
        let g = polar_drift(e, 30.0, 60.0, 50.0, 1000.0, Guiding::Guided);
        assert!((g.field_rotation_deg_per_hour * 0.25 - u.field_rotation_deg_per_hour).abs() < 1e-12);
        assert!((e.total_arcmin(60.0) - 7.0711).abs() < 1e-4);
    }

    #[test]
    fn redcat_corner_example() {
        // RedCat 51 + D5600: half-diagonal ≈ 3.21″ × 3606 px ≈ 11 575″. 15′ of azimuth error,
        // target on the meridian at δ = +40° from 50° N: Dec drift ≈ 15·0.2625·cos 50° ≈ 2.5″/min
        // (≈ 0.8 px/min); the corner rotation is far smaller (≈ 0.08″/min at H = 3h).
        let e = PolarError { az_error_arcmin: 15.0, alt_error_arcmin: 0.0 };
        let d = polar_drift(e, 0.0, 40.0, 50.0, 11_575.0, Guiding::Unguided);
        assert!((d.dec_drift_arcsec_per_min.abs() - 15.0 * 0.2625 * cos_d(50.0)).abs() < 0.01, "{d:?}");
        assert!(d.field_rotation_deg_per_hour.abs() < 1e-9, "no rotation on the meridian from az error");
        let d = polar_drift(e, 45.0, 40.0, 50.0, 11_575.0, Guiding::Unguided);
        assert!((d.rotation_arcsec_per_min_at_radius + 0.077).abs() < 0.003, "{d:?}");
        // Refracted pole sits ≈ 0.8′ above the true pole at 50° (Sæmundsson: 0.85′, Bennett: 0.81′).
        let lift = (refracted_pole_altitude_deg(50.0, Atmosphere::default()) - 50.0) * 60.0;
        assert!((lift - 0.83).abs() < 0.04, "{lift}");
    }
}
