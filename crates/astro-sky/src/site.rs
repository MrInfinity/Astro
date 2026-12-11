//! Observing site: geographic position, local horizon profile and atmosphere.

use serde::{Deserialize, Serialize};

use crate::coords::Atmosphere;
use crate::math::norm_deg;

/// An observing site.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Site {
    /// Geodetic latitude, degrees (north positive).
    pub lat_deg: f64,
    /// Longitude, degrees, **east positive** (e.g. −75 for Philadelphia).
    pub lon_deg: f64,
    /// Height above sea level, metres.
    #[serde(default)]
    pub elevation_m: f64,
    /// Local horizon / obstruction profile (trees, buildings). Empty = flat horizon at 0°.
    #[serde(default)]
    pub horizon: HorizonProfile,
    /// Atmosphere for refraction. `None` = standard pressure for the elevation at 10 °C.
    #[serde(default)]
    pub atmosphere: Option<Atmosphere>,
}

impl Site {
    /// A site with a flat horizon and standard atmosphere.
    pub fn new(lat_deg: f64, lon_deg: f64, elevation_m: f64) -> Self {
        Self { lat_deg, lon_deg, elevation_m, horizon: HorizonProfile::default(), atmosphere: None }
    }

    /// Builder-style horizon profile.
    pub fn with_horizon(mut self, horizon: HorizonProfile) -> Self {
        self.horizon = horizon;
        self
    }

    /// The atmosphere used for refraction at this site.
    pub fn atmosphere(&self) -> Atmosphere {
        self.atmosphere.unwrap_or_else(|| Atmosphere::standard_at_elevation(self.elevation_m))
    }
}

/// Minimum usable altitude as a function of azimuth, linearly interpolated between points and
/// wrapping around North. Serialized as an array of `[az_deg, min_alt_deg]` pairs.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(from = "Vec<(f64, f64)>", into = "Vec<(f64, f64)>")]
pub struct HorizonProfile {
    /// Points sorted by azimuth in `[0, 360)`.
    points: Vec<(f64, f64)>,
}

impl HorizonProfile {
    /// Build from `(azimuth_deg, min_altitude_deg)` points in any order (azimuth from North
    /// through East). Non-finite points are dropped; duplicate azimuths keep the last value.
    pub fn new(points: Vec<(f64, f64)>) -> Self {
        let mut pts: Vec<(f64, f64)> =
            points.into_iter().filter(|(a, h)| a.is_finite() && h.is_finite()).map(|(a, h)| (norm_deg(a), h)).collect();
        pts.sort_by(|a, b| a.0.total_cmp(&b.0));
        pts.dedup_by(|later, earlier| {
            if later.0 == earlier.0 {
                earlier.1 = later.1;
                true
            } else {
                false
            }
        });
        Self { points: pts }
    }

    /// The profile points, sorted by azimuth.
    pub fn points(&self) -> &[(f64, f64)] {
        &self.points
    }

    /// `true` if no points were given (flat horizon at 0°).
    pub fn is_empty(&self) -> bool {
        self.points.is_empty()
    }

    /// Minimum altitude at an azimuth (degrees). A flat 0° horizon when the profile is empty.
    pub fn min_altitude_deg(&self, az_deg: f64) -> f64 {
        let pts = &self.points;
        match pts.len() {
            0 => 0.0,
            1 => pts[0].1,
            n => {
                let az = norm_deg(az_deg);
                // First point with azimuth > az; the segment is (i−1, i) with wrap-around.
                let i = pts.partition_point(|p| p.0 <= az);
                let (a, b) = if i == 0 || i == n { (pts[n - 1], pts[0]) } else { (pts[i - 1], pts[i]) };
                let span = norm_deg(b.0 - a.0);
                if span == 0.0 {
                    return a.1;
                }
                let frac = norm_deg(az - a.0) / span;
                a.1 + frac * (b.1 - a.1)
            }
        }
    }
}

impl From<Vec<(f64, f64)>> for HorizonProfile {
    fn from(points: Vec<(f64, f64)>) -> Self {
        Self::new(points)
    }
}

impl From<HorizonProfile> for Vec<(f64, f64)> {
    fn from(h: HorizonProfile) -> Self {
        h.points
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn horizon_interpolation_wraps() {
        let h = HorizonProfile::new(vec![(90.0, 10.0), (270.0, 30.0), (0.0, 20.0), (-10.0, 20.0)]);
        assert_eq!(h.points().len(), 4);
        assert_eq!(h.points()[3], (350.0, 20.0));
        assert!((h.min_altitude_deg(45.0) - 15.0).abs() < 1e-12);
        assert!((h.min_altitude_deg(180.0) - 20.0).abs() < 1e-12);
        assert!((h.min_altitude_deg(310.0) - 25.0).abs() < 1e-12);
        assert!((h.min_altitude_deg(355.0) - 20.0).abs() < 1e-12);
        assert!((h.min_altitude_deg(360.0) - 20.0).abs() < 1e-12);
        // Wrap-around segment between the last and first points.
        let h = HorizonProfile::new(vec![(10.0, 0.0), (350.0, 20.0)]);
        assert!((h.min_altitude_deg(0.0) - 10.0).abs() < 1e-12);
        assert!((h.min_altitude_deg(180.0) - 10.0).abs() < 1e-12);
        assert_eq!(HorizonProfile::default().min_altitude_deg(123.0), 0.0);
    }

    #[test]
    fn serde_as_pairs() {
        let site = Site::new(40.0, -75.0, 50.0).with_horizon(HorizonProfile::new(vec![(180.0, 15.0), (0.0, 5.0)]));
        let json = serde_json::to_string(&site).unwrap();
        assert!(json.contains("\"horizon\":[[0.0,5.0],[180.0,15.0]]"), "{json}");
        let back: Site = serde_json::from_str(&json).unwrap();
        assert_eq!(back, site);
        let minimal: Site = serde_json::from_str(r#"{"lat_deg":51.5,"lon_deg":0.0}"#).unwrap();
        assert!(minimal.horizon.is_empty());
        assert!((minimal.atmosphere().pressure_hpa - 1010.0).abs() < 1e-9);
    }
}
