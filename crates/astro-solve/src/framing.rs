//! Framing for a manual (no-GoTo) tracker: where the camera points versus where it should,
//! expressed as moves the user can make by hand.

use serde::{Deserialize, Serialize};

use crate::wcs::{WcsSummary, position_angle, separation};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FramingOffset {
    /// Total angular distance (degrees).
    pub distance_deg: f64,
    /// Move along RA: positive = east (degrees on the sky, i.e. scaled by cos δ).
    pub east_deg: f64,
    /// Move along Dec: positive = north (degrees).
    pub north_deg: f64,
    /// Camera rotation needed: positive = rotate the image clockwise on screen (degrees).
    pub rotate_deg: f64,
    pub within_tolerance: bool,
    /// Human-readable instructions.
    pub instructions: Vec<String>,
}

/// Offset from the solved pointing to the target centre and rotation.
pub fn offset(
    current: &WcsSummary,
    target_ra: f64,
    target_dec: f64,
    target_rotation_deg: Option<f64>,
    tolerance_arcmin: f64,
) -> FramingOffset {
    let distance = separation((current.ra_deg, current.dec_deg), (target_ra, target_dec));
    let pa = position_angle(current.ra_deg, current.dec_deg, target_ra, target_dec).to_radians();
    let east = distance * pa.sin();
    let north = distance * pa.cos();
    let rotate = target_rotation_deg.map_or(0.0, |r| {
        let d = (r - current.rotation_deg).rem_euclid(360.0);
        if d > 180.0 { d - 360.0 } else { d }
    });
    let tol = tolerance_arcmin / 60.0;
    let mut instructions = Vec::new();
    let fmt = |v: f64| if v.abs() >= 1.0 { format!("{:.2}°", v.abs()) } else { format!("{:.1}′", v.abs() * 60.0) };
    if east.abs() > tol / 2.0 {
        instructions.push(format!("Move {} {} in RA", fmt(east), if east > 0.0 { "east" } else { "west" }));
    }
    if north.abs() > tol / 2.0 {
        instructions.push(format!("Move {} {} in Dec", fmt(north), if north > 0.0 { "north" } else { "south" }));
    }
    if target_rotation_deg.is_some() && rotate.abs() > 1.0 {
        instructions.push(format!(
            "Rotate the camera {:.0}° {}",
            rotate.abs(),
            if rotate > 0.0 { "clockwise" } else { "counter-clockwise" }
        ));
    }
    let within = distance <= tol && (target_rotation_deg.is_none() || rotate.abs() <= 2.0);
    if within {
        instructions.push("On target".into());
    }
    FramingOffset {
        distance_deg: distance,
        east_deg: east,
        north_deg: north,
        rotate_deg: rotate,
        within_tolerance: within,
        instructions,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(ra: f64, dec: f64, rot: f64) -> WcsSummary {
        WcsSummary {
            ra_deg: ra,
            dec_deg: dec,
            scale_arcsec: 3.2,
            rotation_deg: rot,
            flipped: false,
            width_deg: 5.3,
            height_deg: 3.6,
        }
    }

    #[test]
    fn east_north_and_rotation() {
        let o = offset(&at(83.0, -5.0, 10.0), 84.0, -4.5, Some(30.0), 5.0);
        assert!(o.east_deg > 0.9 && o.east_deg < 1.0, "{}", o.east_deg); // 1° RA × cos(5°)
        assert!((o.north_deg - 0.5).abs() < 0.01);
        assert!((o.rotate_deg - 20.0).abs() < 1e-9);
        assert_eq!(o.instructions.len(), 3);
        assert!(!o.within_tolerance);
        let done = offset(&at(84.0, -4.5, 30.5), 84.0, -4.5, Some(30.0), 5.0);
        assert!(done.within_tolerance && done.instructions == vec!["On target".to_string()]);
    }
}
