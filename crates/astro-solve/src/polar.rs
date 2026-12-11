//! Three-point polar alignment for an RA-only tracker (DESIGN §4.5).
//!
//! 1. Solve three frames taken at different RA-axis angles (the user turns the RA axis ~30°
//!    between them; the tracking motor may run).
//! 2. Convert each solved centre to the horizontal frame at its own sidereal time and add
//!    refraction (Bennett 1982, J. Navigation 35, 255) to get the physical pointing direction.
//! 3. The three directions lie on a circle around the mount's RA axis: its normal is the axis.
//! 4. Compare with the (refracted or true) celestial pole → altitude and azimuth errors.
//!
//! Live refinement: while the user turns the alt/az knobs, each new solve is compared with where
//! the last pointing *would* be without adjustment (rotated about the old axis by the sidereal
//! motion when tracking); the knob rotation that explains the difference is applied to the axis.
//! This is the approach of three-point polar alignment tools such as NINA's TPPA plugin.

use serde::{Deserialize, Serialize};

/// One solved frame: centre (apparent RA/Dec of date, degrees) and local sidereal time (hours).
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct PolarPoint {
    pub ra_deg: f64,
    pub dec_deg: f64,
    pub lst_hours: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PoleTarget {
    /// Align to where the pole appears (lifted by refraction): better tracking near the pole.
    #[default]
    Refracted,
    True,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PolarError {
    /// Physical RA-axis direction.
    pub axis_alt_deg: f64,
    pub axis_az_deg: f64,
    /// Positive: the axis points too high.
    pub alt_error_arcmin: f64,
    /// Positive: the axis points east of the pole (on-sky arcminutes).
    pub az_error_arcmin: f64,
    pub total_arcmin: f64,
    /// Largest RA rotation between the measured points (degrees); below ~15° the fit is weak.
    pub rotation_span_deg: f64,
    pub instructions: Vec<String>,
}

type V3 = [f64; 3];

fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn cross(a: V3, b: V3) -> V3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}
fn dot(a: V3, b: V3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn norm(a: V3) -> V3 {
    let l = dot(a, a).sqrt();
    [a[0] / l, a[1] / l, a[2] / l]
}

/// Horizontal unit vector (x north, y east, z up) from altitude/azimuth (az from north via east).
fn from_altaz(alt: f64, az: f64) -> V3 {
    let (a, z) = (alt.to_radians(), az.to_radians());
    [a.cos() * z.cos(), a.cos() * z.sin(), a.sin()]
}

fn to_altaz(v: V3) -> (f64, f64) {
    (v[2].clamp(-1.0, 1.0).asin().to_degrees(), v[1].atan2(v[0]).to_degrees().rem_euclid(360.0))
}

/// Equatorial → horizontal (degrees), Meeus ch. 13 with azimuth measured from north.
pub fn equatorial_to_horizontal(ra: f64, dec: f64, lat: f64, lst_hours: f64) -> (f64, f64) {
    let h = (lst_hours * 15.0 - ra).to_radians();
    let (d, p) = (dec.to_radians(), lat.to_radians());
    let alt = (p.sin() * d.sin() + p.cos() * d.cos() * h.cos()).asin();
    let az = (-d.cos() * h.sin()).atan2(d.sin() * p.cos() - d.cos() * h.cos() * p.sin());
    (alt.to_degrees(), az.to_degrees().rem_euclid(360.0))
}

/// Refraction (degrees) to add to a true altitude, Saemundsson 1986 (inverse of Bennett).
pub fn refraction(true_alt_deg: f64) -> f64 {
    let h = true_alt_deg.max(-1.0);
    1.02 / (h + 10.3 / (h + 5.11)).to_radians().tan() / 60.0
}

fn physical(p: &PolarPoint, lat: f64) -> V3 {
    let (alt, az) = equatorial_to_horizontal(p.ra_deg, p.dec_deg, lat, p.lst_hours);
    from_altaz(alt + refraction(alt), az)
}

fn pole_altaz(lat: f64, target: PoleTarget) -> (f64, f64) {
    let alt = lat.abs();
    let alt = match target {
        PoleTarget::Refracted => alt + refraction(alt),
        PoleTarget::True => alt,
    };
    (alt, if lat >= 0.0 { 0.0 } else { 180.0 })
}

fn describe(axis: V3, lat: f64, target: PoleTarget, span: f64) -> PolarError {
    let (alt, az) = to_altaz(axis);
    let (palt, paz) = pole_altaz(lat, target);
    let alt_err = (alt - palt) * 60.0;
    let mut daz = (az - paz).rem_euclid(360.0);
    if daz > 180.0 {
        daz -= 360.0;
    }
    let az_err = daz * alt.to_radians().cos() * 60.0;
    let mut instructions = Vec::new();
    if alt_err.abs() >= 0.5 {
        instructions.push(format!(
            "{} the altitude by {:.1}′",
            if alt_err > 0.0 { "Lower" } else { "Raise" },
            alt_err.abs()
        ));
    }
    if az_err.abs() >= 0.5 {
        instructions.push(format!(
            "Turn azimuth {} by {:.1}′",
            if az_err > 0.0 { "west" } else { "east" },
            az_err.abs()
        ));
    }
    if instructions.is_empty() {
        instructions.push("Polar alignment within 0.5′".into());
    }
    if span < 15.0 {
        instructions.push(format!("Only {span:.0}° of RA rotation: rotate further for a reliable result"));
    }
    PolarError {
        axis_alt_deg: alt,
        axis_az_deg: az,
        alt_error_arcmin: alt_err,
        az_error_arcmin: az_err,
        total_arcmin: alt_err.hypot(az_err),
        rotation_span_deg: span,
        instructions,
    }
}

/// Fit the RA axis through three solved points.
pub fn three_point(points: [PolarPoint; 3], lat_deg: f64, target: PoleTarget) -> Result<PolarError, String> {
    let p: Vec<V3> = points.iter().map(|pt| physical(pt, lat_deg)).collect();
    let n = cross(sub(p[1], p[0]), sub(p[2], p[0]));
    if dot(n, n).sqrt() < 1e-9 {
        return Err("the three points are (nearly) identical or collinear: rotate the RA axis between frames".into());
    }
    let mut axis = norm(n);
    // Point the axis at the visible pole.
    let (palt, paz) = pole_altaz(lat_deg, target);
    if dot(axis, from_altaz(palt, paz)) < 0.0 {
        axis = [-axis[0], -axis[1], -axis[2]];
    }
    // Rotation span: angle between projections of the points onto the plane ⟂ axis.
    let proj = |v: V3| norm(sub(v, [axis[0] * dot(v, axis), axis[1] * dot(v, axis), axis[2] * dot(v, axis)]));
    let q: Vec<V3> = p.iter().map(|v| proj(*v)).collect();
    let ang = |a: V3, b: V3| dot(a, b).clamp(-1.0, 1.0).acos().to_degrees();
    let span = ang(q[0], q[1]).max(ang(q[1], q[2])).max(ang(q[0], q[2]));
    Ok(describe(axis, lat_deg, target, span))
}

/// Rotate `v` about unit axis `k` by `angle` radians (Rodrigues).
fn rotate(v: V3, k: V3, angle: f64) -> V3 {
    let (s, c) = angle.sin_cos();
    let kxv = cross(k, v);
    let kd = dot(k, v) * (1.0 - c);
    [v[0] * c + kxv[0] * s + k[0] * kd, v[1] * c + kxv[1] * s + k[1] * kd, v[2] * c + kxv[2] * s + k[2] * kd]
}

/// Knob adjustment: altitude (about the east–west axis) then azimuth (about the zenith).
fn adjust(v: V3, dalt: f64, daz: f64) -> V3 {
    rotate(rotate(v, [0.0, 1.0, 0.0], -dalt), [0.0, 0.0, 1.0], daz)
}

/// Update the error after the user adjusted the mount. `last` is the previous solve (taken
/// before the adjustment), `now` the new one; `tracking` says whether the RA motor ran between.
pub fn refine(
    previous: &PolarError,
    last: PolarPoint,
    now: PolarPoint,
    lat_deg: f64,
    target: PoleTarget,
    tracking: bool,
) -> PolarError {
    let axis = from_altaz(previous.axis_alt_deg, previous.axis_az_deg);
    let mut predicted = physical(&last, lat_deg);
    if tracking {
        // Sidereal rotation about the axis since the last frame (counter-clockwise seen from
        // the north celestial pole means westward motion: negative about the outward axis in N).
        let dt_h = (now.lst_hours - last.lst_hours).rem_euclid(24.0);
        let ang = (dt_h * 15.0).to_radians() * if lat_deg >= 0.0 { -1.0 } else { 1.0 };
        predicted = rotate(predicted, axis, ang);
    }
    let observed = physical(&now, lat_deg);
    // Solve for (Δalt, Δaz) mapping predicted → observed with a few Newton steps.
    let (mut a, mut z) = (0.0f64, 0.0f64);
    for _ in 0..20 {
        let f = sub(adjust(predicted, a, z), observed);
        let h = 1e-7;
        let fa = sub(adjust(predicted, a + h, z), adjust(predicted, a - h, z)).map(|x| x / (2.0 * h));
        let fz = sub(adjust(predicted, a, z + h), adjust(predicted, a, z - h)).map(|x| x / (2.0 * h));
        // Least squares on the 3 components (2 unknowns).
        let (aa, az_, zz) = (dot(fa, fa), dot(fa, fz), dot(fz, fz));
        let (ba, bz) = (dot(fa, f), dot(fz, f));
        let det = aa * zz - az_ * az_;
        if det.abs() < 1e-18 {
            break;
        }
        let da = (zz * ba - az_ * bz) / det;
        let dz = (aa * bz - az_ * ba) / det;
        a -= da;
        z -= dz;
        if da.abs() + dz.abs() < 1e-12 {
            break;
        }
    }
    describe(adjust(axis, a, z), lat_deg, target, previous.rotation_span_deg)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Simulate a mount whose RA axis is at (alt, az); return the solved centre for a camera at
    /// angle `theta` around the axis, observed at sidereal time `lst`.
    fn observe(axis_alt: f64, axis_az: f64, offset_deg: f64, theta: f64, lst: f64, lat: f64) -> PolarPoint {
        let axis = from_altaz(axis_alt, axis_az);
        // A direction `offset_deg` away from the axis, rotated by theta about it.
        let mut start = from_altaz(axis_alt - offset_deg, axis_az);
        start = rotate(start, axis, theta.to_radians());
        let (alt_phys, az) = to_altaz(start);
        // Remove refraction to get the true position, then horizontal → equatorial.
        let mut alt = alt_phys;
        for _ in 0..5 {
            alt = alt_phys - refraction(alt);
        }
        let (a, z, p) = (alt.to_radians(), az.to_radians(), lat.to_radians());
        let dec = (p.sin() * a.sin() + p.cos() * a.cos() * z.cos()).asin();
        let h = (-z.sin() * a.cos()).atan2(a.sin() * p.cos() - a.cos() * z.cos() * p.sin());
        PolarPoint {
            ra_deg: (lst * 15.0 - h.to_degrees()).rem_euclid(360.0),
            dec_deg: dec.to_degrees(),
            lst_hours: lst,
        }
    }

    /// End to end with a real plate solver: frames of the real sky (from the installed ASTAP
    /// database) at three RA-axis angles of a misaligned mount, solved by ASTAP, converted from
    /// J2000 to apparent place, fed to the three-point fit. Runs only when `ASTAP_EXE` and
    /// `ASTAP_DB` are set.
    #[test]
    fn real_solves_recover_misalignment() {
        use crate::solver::{AstapSolver, PlateSolver, SolveHint};
        use crate::stardb::StarDatabase;
        use astro_core::synth::{ExposureSpec, Illumination, SensorModel, SkyModel, SynthStar, render};
        use astro_sky::Equatorial;
        use astro_sky::coords::{apparent_from_j2000, j2000_from_apparent};
        use astro_sky::time::{jd_from_utc, jd_tt_from_utc, local_sidereal_time_deg};
        let (Ok(exe), Ok(dbdir)) = (std::env::var("ASTAP_EXE"), std::env::var("ASTAP_DB")) else { return };
        let db = StarDatabase::open(std::path::Path::new(&dbdir)).unwrap();
        let solver = AstapSolver { executable: exe.into(), database: Some(dbdir.clone().into()), timeout_s: 60 };
        let dir = tempfile::tempdir().unwrap();
        let (lat, lon) = (40.0, -80.0);
        let (palt, _) = pole_altaz(lat, PoleTarget::Refracted);
        let (axis_alt, axis_az) = (palt + 20.0 / 60.0, 30.0 / 60.0);
        let (w, h, scale) = (1500usize, 1000usize, 3.21);
        let (cx, cy) = ((w as f64 - 1.0) / 2.0, (h as f64 - 1.0) / 2.0);
        let mut points = Vec::new();
        for (i, theta) in [0.0f64, 30.0, 60.0].into_iter().enumerate() {
            let jd = jd_from_utc(2026, 12, 10, 3, 2 * i as u32, 0.0);
            let (jd_tt, lst) = (jd_tt_from_utc(jd), local_sidereal_time_deg(jd, lon) / 15.0);
            let app = observe(axis_alt, axis_az, 30.0, theta, lst, lat);
            let j2000 = j2000_from_apparent(Equatorial::new(app.ra_deg, app.dec_deg), jd_tt);
            // Render the real sky there, camera rotated with the RA axis.
            let wcs = crate::Wcs::simple(j2000.ra_deg, j2000.dec_deg, cx, cy, scale, 15.0 + theta);
            let stars: Vec<SynthStar> = db
                .cone(j2000.ra_deg, j2000.dec_deg, 1.0, 14.0)
                .unwrap()
                .iter()
                .filter_map(|s| {
                    let (x, y) = wcs.sky_to_pixel(s.ra_deg, s.dec_deg)?;
                    (x > -10.0 && y > -10.0 && x < w as f64 + 10.0 && y < h as f64 + 10.0).then(|| SynthStar {
                        x,
                        y,
                        flux_e_per_s: 1.0e7 * 10f64.powf(-0.4 * s.mag),
                    })
                })
                .collect();
            let mut sensor = SensorModel::dslr_like(w, h);
            sensor.cfa = None;
            let exp = ExposureSpec {
                exposure_s: 30.0,
                path: vec![(0.0, 0.0)],
                illumination: Illumination::Sky,
                seed: i as u64 + 1,
                noise: true,
            };
            let img = render(&sensor, &SkyModel { psf_fwhm_px: 2.8, ..SkyModel::default() }, &stars, &exp);
            let path = dir.path().join(format!("pa{i}.fits"));
            let opts = astro_io::WriteOptions {
                format: astro_io::SampleFormat::U16,
                compression: astro_io::Compression::None,
            };
            astro_io::write(&path, &img, &astro_core::Header::new(), &opts).unwrap();
            // Hint 0.5° off, as from a rough pointing.
            let hint = SolveHint {
                ra_deg: Some(j2000.ra_deg + 0.5),
                dec_deg: Some(j2000.dec_deg - 0.3),
                fov_height_deg: Some(h as f64 * scale / 3600.0),
                ..SolveHint::default()
            };
            let sol = solver.solve(&path, w, h, &hint, &std::sync::atomic::AtomicBool::new(false)).unwrap();
            let (ra, dec) = sol.wcs.pixel_to_sky(cx, cy);
            let sep = crate::wcs::separation((ra, dec), (j2000.ra_deg, j2000.dec_deg)) * 3600.0;
            assert!(sep < 2.0, "frame {i}: solved centre {sep:.2}\" from truth");
            let back = apparent_from_j2000(Equatorial::new(ra, dec), jd_tt);
            points.push(PolarPoint { ra_deg: back.ra_deg, dec_deg: back.dec_deg, lst_hours: lst });
        }
        let e = three_point([points[0], points[1], points[2]], lat, PoleTarget::Refracted).unwrap();
        assert!((e.alt_error_arcmin - 20.0).abs() < 0.2, "{e:?}");
        let expect_az = 30.0 * axis_alt.to_radians().cos();
        assert!((e.az_error_arcmin - expect_az).abs() < 0.2, "{e:?}");
        eprintln!(
            "real-solve polar alignment: alt {:.3}′ az {:.3}′ (truth 20′ / {expect_az:.3}′)",
            e.alt_error_arcmin, e.az_error_arcmin
        );
    }

    #[test]
    fn recovers_known_misalignment() {
        let lat = 42.0;
        let (palt, _) = pole_altaz(lat, PoleTarget::Refracted);
        // Axis 20′ too high and 30′ (in azimuth angle) east.
        let (axis_alt, axis_az) = (palt + 20.0 / 60.0, 30.0 / 60.0);
        let pts = [
            observe(axis_alt, axis_az, 30.0, 0.0, 5.0, lat),
            observe(axis_alt, axis_az, 30.0, 30.0, 5.02, lat),
            observe(axis_alt, axis_az, 30.0, 60.0, 5.04, lat),
        ];
        let e = three_point(pts, lat, PoleTarget::Refracted).unwrap();
        assert!((e.alt_error_arcmin - 20.0).abs() < 0.05, "{e:?}");
        let expect_az = 30.0 * axis_alt.to_radians().cos();
        assert!((e.az_error_arcmin - expect_az).abs() < 0.05, "{e:?}");
        assert!((e.rotation_span_deg - 60.0).abs() < 0.5);
        assert!(e.instructions[0].starts_with("Lower"));
        assert!(e.instructions[1].contains("west"));
    }

    #[test]
    fn refinement_tracks_knob_moves() {
        let lat = 42.0;
        let (palt, _) = pole_altaz(lat, PoleTarget::Refracted);
        let (axis_alt, axis_az) = (palt + 0.3, 0.4);
        let pts = [
            observe(axis_alt, axis_az, 30.0, 0.0, 5.0, lat),
            observe(axis_alt, axis_az, 30.0, 35.0, 5.02, lat),
            observe(axis_alt, axis_az, 30.0, 70.0, 5.04, lat),
        ];
        let e = three_point(pts, lat, PoleTarget::Refracted).unwrap();
        // The user fixes most of it (mount now at palt + 0.05, az 0.1); tracking off.
        let after = observe_after(axis_alt, axis_az, palt + 0.05, 0.1, 30.0, 70.0, 5.06, lat);
        let r = refine(&e, pts[2], after, lat, PoleTarget::Refracted, false);
        assert!((r.alt_error_arcmin - 3.0).abs() < 0.2, "{r:?}");
        assert!((r.az_error_arcmin - 6.0 * (palt + 0.05).to_radians().cos()).abs() < 0.3, "{r:?}");
    }

    /// The camera that was at angle `theta` around the old axis, after the whole mount was
    /// adjusted so its axis now points at (new_alt, new_az).
    fn observe_after(
        old_alt: f64,
        old_az: f64,
        new_alt: f64,
        new_az: f64,
        offset: f64,
        theta: f64,
        lst: f64,
        lat: f64,
    ) -> PolarPoint {
        let cam = rotate(from_altaz(old_alt - offset, old_az), from_altaz(old_alt, old_az), theta.to_radians());
        let moved = adjust(cam, (new_alt - old_alt).to_radians(), (new_az - old_az).to_radians());
        let (alt_phys, az) = to_altaz(moved);
        let mut alt = alt_phys;
        for _ in 0..5 {
            alt = alt_phys - refraction(alt);
        }
        let (a, z, p) = (alt.to_radians(), az.to_radians(), lat.to_radians());
        let dec = (p.sin() * a.sin() + p.cos() * a.cos() * z.cos()).asin();
        let h = (-z.sin() * a.cos()).atan2(a.sin() * p.cos() - a.cos() * z.cos() * p.sin());
        PolarPoint {
            ra_deg: (lst * 15.0 - h.to_degrees()).rem_euclid(360.0),
            dec_deg: dec.to_degrees(),
            lst_hours: lst,
        }
    }

    #[test]
    fn degenerate_points_error() {
        let p = PolarPoint { ra_deg: 10.0, dec_deg: 80.0, lst_hours: 1.0 };
        assert!(three_point([p, p, p], 40.0, PoleTarget::True).is_err());
    }
}
