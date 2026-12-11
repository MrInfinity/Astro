//! Coordinate systems and the corrections between catalog (J2000) and observed positions.
//!
//! Angles are in degrees. Conventions:
//!
//! * **Azimuth is measured from North through East** (0° = N, 90° = E), as in the web UI and
//!   in every planetarium program. Meeus measures azimuth from the South; conversions here
//!   add 180° to his formulas.
//! * **Hour angle** is measured westward from the meridian, normalized to `[-180°, 180°)`
//!   (negative = east of the meridian, object still rising).
//! * Longitudes are east-positive (see [`crate::time`]).
//!
//! References: J. Meeus, *Astronomical Algorithms*, 2nd ed. (1998): ch. 11 (geocentric site
//! coordinates), 13 (transformations), 14 (parallactic angle), 16 (refraction), 17 (angular
//! separation), 21 (precession, IAU 1976 rigorous method), 22 (nutation, IAU 1980 series),
//! 23 (apparent place), 40 (topocentric correction); G. G. Bennett, "The Calculation of
//! Astronomical Refraction in Marine Navigation", *J. Navigation* 35 (1982) 255;
//! T. Vincenty, *Survey Review* 23 (1975) 88 (robust separation formula).

use serde::{Deserialize, Serialize};

use crate::math::{ARCSEC, asin_d, atan2_d, cos_d, norm_deg, norm_deg_signed, sin_d, tan_d};
use crate::time::{J2000, julian_centuries};

/// Equatorial coordinates (right ascension and declination), degrees.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Equatorial {
    /// Right ascension, degrees `[0, 360)`.
    pub ra_deg: f64,
    /// Declination, degrees `[-90, 90]`.
    pub dec_deg: f64,
}

impl Equatorial {
    /// Create from degrees; the right ascension is normalized to `[0, 360)`.
    pub fn new(ra_deg: f64, dec_deg: f64) -> Self {
        Self { ra_deg: norm_deg(ra_deg), dec_deg }
    }

    /// Parse sexagesimal strings (`"05 35 17.3"` hours, `"-05 23 28"` degrees) using
    /// [`astro_core::angle`].
    pub fn parse(ra_hms: &str, dec_dms: &str) -> Option<Self> {
        Some(Self::new(astro_core::angle::parse_ra_hms(ra_hms)?, astro_core::angle::parse_dec_dms(dec_dms)?))
    }

    /// Format as `("HH MM SS.ss", "+DD MM SS.s")`.
    pub fn format(&self) -> (String, String) {
        (astro_core::angle::format_ra_hms(self.ra_deg), astro_core::angle::format_dec_dms(self.dec_deg))
    }
}

/// Horizontal coordinates. Azimuth from North through East.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Horizontal {
    /// Azimuth, degrees `[0, 360)`, 0° = North, 90° = East.
    pub az_deg: f64,
    /// Altitude above the horizon, degrees.
    pub alt_deg: f64,
}

/// Ecliptic coordinates, degrees.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Ecliptic {
    /// Ecliptic longitude `[0, 360)`.
    pub lon_deg: f64,
    /// Ecliptic latitude.
    pub lat_deg: f64,
}

// ---------------------------------------------------------------------------------------------
// Transformations (Meeus ch. 13)
// ---------------------------------------------------------------------------------------------

/// Local hour angle `H = LST − α`, normalized to `[-180, 180)` (positive = west of the meridian).
pub fn hour_angle_deg(lst_deg: f64, ra_deg: f64) -> f64 {
    norm_deg_signed(lst_deg - ra_deg)
}

/// Equatorial → horizontal (Meeus eqs. 13.5, 13.6), azimuth converted to North-based.
pub fn equatorial_to_horizontal(ha_deg: f64, dec_deg: f64, lat_deg: f64) -> Horizontal {
    let (sh, ch) = (sin_d(ha_deg), cos_d(ha_deg));
    let (sd, cd) = (sin_d(dec_deg), cos_d(dec_deg));
    let (sp, cp) = (sin_d(lat_deg), cos_d(lat_deg));
    // Meeus' azimuth A is measured from the South; A_north = A + 180°.
    // tan A = sin H / (cos H sin φ − tan δ cos φ), multiplied through by cos δ to stay finite at the poles.
    let az_south = atan2_d(sh * cd, ch * cd * sp - sd * cp);
    Horizontal { az_deg: norm_deg(az_south + 180.0), alt_deg: asin_d(sp * sd + cp * cd * ch) }
}

/// Horizontal → equatorial: returns `(hour_angle_deg, dec_deg)` (Meeus ch. 13, inverse formulas).
pub fn horizontal_to_equatorial(hz: Horizontal, lat_deg: f64) -> (f64, f64) {
    let a = hz.az_deg - 180.0; // South-based azimuth
    let (sa, ca) = (sin_d(a), cos_d(a));
    let (sp, cp) = (sin_d(lat_deg), cos_d(lat_deg));
    let (sh, ch) = (sin_d(hz.alt_deg), cos_d(hz.alt_deg));
    let ha = atan2_d(sa * ch, ca * ch * sp + sh * cp);
    let dec = asin_d(sp * sh - cp * ch * ca);
    (norm_deg_signed(ha), dec)
}

/// Ecliptic → equatorial for obliquity `eps_deg` (Meeus eqs. 13.3, 13.4).
pub fn ecliptic_to_equatorial(ecl: Ecliptic, eps_deg: f64) -> Equatorial {
    let (sl, cl) = (sin_d(ecl.lon_deg), cos_d(ecl.lon_deg));
    let (sb, cb) = (sin_d(ecl.lat_deg), cos_d(ecl.lat_deg));
    let (se, ce) = (sin_d(eps_deg), cos_d(eps_deg));
    let ra = atan2_d(sl * ce * cb - sb * se, cl * cb);
    let dec = asin_d(sb * ce + cb * se * sl);
    Equatorial::new(ra, dec)
}

/// Equatorial → ecliptic for obliquity `eps_deg` (Meeus eqs. 13.1, 13.2).
pub fn equatorial_to_ecliptic(eq: Equatorial, eps_deg: f64) -> Ecliptic {
    let (sa, ca) = (sin_d(eq.ra_deg), cos_d(eq.ra_deg));
    let (sd, cd) = (sin_d(eq.dec_deg), cos_d(eq.dec_deg));
    let (se, ce) = (sin_d(eps_deg), cos_d(eps_deg));
    let lon = atan2_d(sa * ce * cd + sd * se, ca * cd);
    let lat = asin_d(sd * ce - cd * se * sa);
    Ecliptic { lon_deg: norm_deg(lon), lat_deg: lat }
}

// ---------------------------------------------------------------------------------------------
// Obliquity and nutation (Meeus ch. 22)
// ---------------------------------------------------------------------------------------------

/// Mean obliquity of the ecliptic ε₀ in degrees (IAU, Meeus eq. 22.2). `jde` is a TT Julian date.
pub fn mean_obliquity_deg(jde: f64) -> f64 {
    let t = julian_centuries(jde);
    (23.0 + 26.0 / 60.0) + (21.448 - t * (46.8150 + t * (0.00059 - t * 0.001813))) * ARCSEC
}

/// Nutation in longitude and obliquity, degrees.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Nutation {
    /// Nutation in longitude Δψ, degrees.
    pub dpsi_deg: f64,
    /// Nutation in obliquity Δε, degrees.
    pub deps_deg: f64,
}

/// IAU 1980 nutation series (Meeus Table 22.A): multipliers of D, M, M′, F, Ω, then
/// Δψ = (a + b·T)·sin(arg), Δε = (c + d·T)·cos(arg), coefficients in units of 0.0001″.
#[rustfmt::skip]
const NUTATION_TERMS: [([i8; 5], [f64; 4]); 63] = [
    ([ 0, 0, 0, 0, 1], [-171996.0, -174.2, 92025.0,  8.9]),
    ([-2, 0, 0, 2, 2], [ -13187.0,   -1.6,  5736.0, -3.1]),
    ([ 0, 0, 0, 2, 2], [  -2274.0,   -0.2,   977.0, -0.5]),
    ([ 0, 0, 0, 0, 2], [   2062.0,    0.2,  -895.0,  0.5]),
    ([ 0, 1, 0, 0, 0], [   1426.0,   -3.4,    54.0, -0.1]),
    ([ 0, 0, 1, 0, 0], [    712.0,    0.1,    -7.0,  0.0]),
    ([-2, 1, 0, 2, 2], [   -517.0,    1.2,   224.0, -0.6]),
    ([ 0, 0, 0, 2, 1], [   -386.0,   -0.4,   200.0,  0.0]),
    ([ 0, 0, 1, 2, 2], [   -301.0,    0.0,   129.0, -0.1]),
    ([-2,-1, 0, 2, 2], [    217.0,   -0.5,   -95.0,  0.3]),
    ([-2, 0, 1, 0, 0], [   -158.0,    0.0,     0.0,  0.0]),
    ([-2, 0, 0, 2, 1], [    129.0,    0.1,   -70.0,  0.0]),
    ([ 0, 0,-1, 2, 2], [    123.0,    0.0,   -53.0,  0.0]),
    ([ 2, 0, 0, 0, 0], [     63.0,    0.0,     0.0,  0.0]),
    ([ 0, 0, 1, 0, 1], [     63.0,    0.1,   -33.0,  0.0]),
    ([ 2, 0,-1, 2, 2], [    -59.0,    0.0,    26.0,  0.0]),
    ([ 0, 0,-1, 0, 1], [    -58.0,   -0.1,    32.0,  0.0]),
    ([ 0, 0, 1, 2, 1], [    -51.0,    0.0,    27.0,  0.0]),
    ([-2, 0, 2, 0, 0], [     48.0,    0.0,     0.0,  0.0]),
    ([ 0, 0,-2, 2, 1], [     46.0,    0.0,   -24.0,  0.0]),
    ([ 2, 0, 0, 2, 2], [    -38.0,    0.0,    16.0,  0.0]),
    ([ 0, 0, 2, 2, 2], [    -31.0,    0.0,    13.0,  0.0]),
    ([ 0, 0, 2, 0, 0], [     29.0,    0.0,     0.0,  0.0]),
    ([-2, 0, 1, 2, 2], [     29.0,    0.0,   -12.0,  0.0]),
    ([ 0, 0, 0, 2, 0], [     26.0,    0.0,     0.0,  0.0]),
    ([-2, 0, 0, 2, 0], [    -22.0,    0.0,     0.0,  0.0]),
    ([ 0, 0,-1, 2, 1], [     21.0,    0.0,   -10.0,  0.0]),
    ([ 0, 2, 0, 0, 0], [     17.0,   -0.1,     0.0,  0.0]),
    ([ 2, 0,-1, 0, 1], [     16.0,    0.0,    -8.0,  0.0]),
    ([-2, 2, 0, 2, 2], [    -16.0,    0.1,     7.0,  0.0]),
    ([ 0, 1, 0, 0, 1], [    -15.0,    0.0,     9.0,  0.0]),
    ([-2, 0, 1, 0, 1], [    -13.0,    0.0,     7.0,  0.0]),
    ([ 0,-1, 0, 0, 1], [    -12.0,    0.0,     6.0,  0.0]),
    ([ 0, 0, 2,-2, 0], [     11.0,    0.0,     0.0,  0.0]),
    ([ 2, 0,-1, 2, 1], [    -10.0,    0.0,     5.0,  0.0]),
    ([ 2, 0, 1, 2, 2], [     -8.0,    0.0,     3.0,  0.0]),
    ([ 0, 1, 0, 2, 2], [      7.0,    0.0,    -3.0,  0.0]),
    ([-2, 1, 1, 0, 0], [     -7.0,    0.0,     0.0,  0.0]),
    ([ 0,-1, 0, 2, 2], [     -7.0,    0.0,     3.0,  0.0]),
    ([ 2, 0, 0, 2, 1], [     -7.0,    0.0,     3.0,  0.0]),
    ([ 2, 0, 1, 0, 0], [      6.0,    0.0,     0.0,  0.0]),
    ([-2, 0, 2, 2, 2], [      6.0,    0.0,    -3.0,  0.0]),
    ([-2, 0, 1, 2, 1], [      6.0,    0.0,    -3.0,  0.0]),
    ([ 2, 0,-2, 0, 1], [     -6.0,    0.0,     3.0,  0.0]),
    ([ 2, 0, 0, 0, 1], [     -6.0,    0.0,     3.0,  0.0]),
    ([ 0,-1, 1, 0, 0], [      5.0,    0.0,     0.0,  0.0]),
    ([-2,-1, 0, 2, 1], [     -5.0,    0.0,     3.0,  0.0]),
    ([-2, 0, 0, 0, 1], [     -5.0,    0.0,     3.0,  0.0]),
    ([ 0, 0, 2, 2, 1], [     -5.0,    0.0,     3.0,  0.0]),
    ([-2, 0, 2, 0, 1], [      4.0,    0.0,     0.0,  0.0]),
    ([-2, 1, 0, 2, 1], [      4.0,    0.0,     0.0,  0.0]),
    ([ 0, 0, 1,-2, 0], [      4.0,    0.0,     0.0,  0.0]),
    ([-1, 0, 1, 0, 0], [     -4.0,    0.0,     0.0,  0.0]),
    ([-2, 1, 0, 0, 0], [     -4.0,    0.0,     0.0,  0.0]),
    ([ 1, 0, 0, 0, 0], [     -4.0,    0.0,     0.0,  0.0]),
    ([ 0, 0, 1, 2, 0], [      3.0,    0.0,     0.0,  0.0]),
    ([ 0, 0,-2, 2, 2], [     -3.0,    0.0,     0.0,  0.0]),
    ([-1,-1, 1, 0, 0], [     -3.0,    0.0,     0.0,  0.0]),
    ([ 0, 1, 1, 0, 0], [     -3.0,    0.0,     0.0,  0.0]),
    ([ 0,-1, 1, 2, 2], [     -3.0,    0.0,     0.0,  0.0]),
    ([ 2,-1,-1, 2, 2], [     -3.0,    0.0,     0.0,  0.0]),
    ([ 0, 0, 3, 2, 2], [     -3.0,    0.0,     0.0,  0.0]),
    ([ 2,-1, 0, 2, 2], [     -3.0,    0.0,     0.0,  0.0]),
];

/// Nutation Δψ, Δε for a TT Julian date (IAU 1980 theory, Meeus ch. 22 with Table 22.A).
///
/// Accuracy ≈ 0.001″ relative to the full series (the book's stated precision for this table
/// is 0.0003″ in Δψ and 0.0001″ in Δε for the full table).
pub fn nutation(jde: f64) -> Nutation {
    let t = julian_centuries(jde);
    let poly = |c0: f64, c1: f64, c2: f64, c3_div: f64| c0 + t * (c1 + t * (c2 + t / c3_div));
    // Fundamental arguments (Meeus ch. 22, p. 144), degrees.
    let d = poly(297.850_36, 445_267.111_480, -0.001_914_2, 189_474.0);
    let m = poly(357.527_72, 35_999.050_340, -0.000_160_3, -300_000.0);
    let mp = poly(134.962_98, 477_198.867_398, 0.008_697_2, 56_250.0);
    let f = poly(93.271_91, 483_202.017_538, -0.003_682_5, 327_270.0);
    let om = poly(125.044_52, -1_934.136_261, 0.002_070_8, 450_000.0);
    let args = [d, m, mp, f, om];
    let (mut dpsi, mut deps) = (0.0, 0.0);
    for (mult, [a, b, c, dd]) in NUTATION_TERMS {
        let arg: f64 = mult.iter().zip(args).map(|(&k, x)| f64::from(k) * x).sum();
        let arg = arg.to_radians();
        dpsi += (a + b * t) * arg.sin();
        deps += (c + dd * t) * arg.cos();
    }
    Nutation { dpsi_deg: dpsi * 1e-4 * ARCSEC, deps_deg: deps * 1e-4 * ARCSEC }
}

/// True obliquity ε = ε₀ + Δε, degrees.
pub fn true_obliquity_deg(jde: f64) -> f64 {
    mean_obliquity_deg(jde) + nutation(jde).deps_deg
}

// ---------------------------------------------------------------------------------------------
// Precession, proper motion, nutation and aberration in RA/Dec (Meeus ch. 21, 23)
// ---------------------------------------------------------------------------------------------

/// Rigorous precession of mean equatorial coordinates from epoch `jd0_tt` to `jd_tt`
/// (IAU 1976 angles ζ, z, θ; Meeus eqs. 21.2–21.4). Accurate to well below 0.1″ within a
/// few centuries of J2000, which is far below what planning or plate-solve hints need.
///
/// The IAU 2006 (Capitaine et al. 2003) precession differs from this by < 0.1″ over
/// 1900–2100, so the older, well-tested Meeus formulation is used.
pub fn precess(eq: Equatorial, jd0_tt: f64, jd_tt: f64) -> Equatorial {
    let big_t = julian_centuries(jd0_tt);
    let t = (jd_tt - jd0_tt) / 36_525.0;
    let a1 = 2306.2181 + big_t * (1.39656 - 0.000139 * big_t);
    let zeta = (a1 * t + (0.30188 - 0.000344 * big_t) * t * t + 0.017998 * t * t * t) * ARCSEC;
    let z = (a1 * t + (1.09468 + 0.000066 * big_t) * t * t + 0.018203 * t * t * t) * ARCSEC;
    let theta = ((2004.3109 - big_t * (0.85330 + 0.000217 * big_t)) * t
        - (0.42665 + 0.000217 * big_t) * t * t
        - 0.041833 * t * t * t)
        * ARCSEC;
    let (sd0, cd0) = (sin_d(eq.dec_deg), cos_d(eq.dec_deg));
    let (sth, cth) = (sin_d(theta), cos_d(theta));
    let ra_z = eq.ra_deg + zeta;
    let a = cd0 * sin_d(ra_z);
    let b = cth * cd0 * cos_d(ra_z) - sth * sd0;
    let c = sth * cd0 * cos_d(ra_z) + cth * sd0;
    // Near the pole asin(C) loses precision; use the hypotenuse of A, B instead (Meeus p. 135).
    let dec = if c.abs() > 0.99 { c.signum() * a.hypot(b).acos().to_degrees() } else { asin_d(c) };
    Equatorial::new(atan2_d(a, b) + z, dec)
}

/// Precess J2000.0 mean coordinates to the mean equator and equinox of `jd_tt`.
pub fn precess_from_j2000(eq: Equatorial, jd_tt: f64) -> Equatorial {
    precess(eq, J2000, jd_tt)
}

/// Apply linear proper motion over `years` (Julian years).
///
/// `pm_ra_cosdec_mas` is μα·cos δ in milliarcseconds per year (the Hipparcos/Gaia convention),
/// `pm_dec_mas` is μδ in mas/yr. Sufficient for the centuries-scale spans relevant here
/// (Meeus ch. 21 applies proper motion the same way, linearly in α and δ).
pub fn apply_proper_motion(eq: Equatorial, pm_ra_cosdec_mas: f64, pm_dec_mas: f64, years: f64) -> Equatorial {
    let cd = cos_d(eq.dec_deg).max(1e-9);
    let dra = pm_ra_cosdec_mas / cd * years / 3_600_000.0;
    let ddec = pm_dec_mas * years / 3_600_000.0;
    Equatorial::new(eq.ra_deg + dra, (eq.dec_deg + ddec).clamp(-90.0, 90.0))
}

/// Corrections (Δα, Δδ) in degrees for nutation (Meeus eq. 23.1). `eq` is the mean place of
/// date. Not usable within ~1′ of the poles (tan δ diverges); there it is clamped.
pub fn nutation_in_equatorial(eq: Equatorial, jde: f64) -> (f64, f64) {
    let n = nutation(jde);
    let eps = mean_obliquity_deg(jde) + n.deps_deg;
    let (sa, ca) = (sin_d(eq.ra_deg), cos_d(eq.ra_deg));
    let td = tan_d(eq.dec_deg.clamp(-89.99, 89.99));
    let (se, ce) = (sin_d(eps), cos_d(eps));
    let dra = (ce + se * sa * td) * n.dpsi_deg - ca * td * n.deps_deg;
    let ddec = se * ca * n.dpsi_deg + sa * n.deps_deg;
    (dra, ddec)
}

/// Annual aberration corrections (Δα, Δδ) in degrees (Meeus eq. 23.3, including the
/// e-terms from the eccentricity of Earth's orbit). Precision ≈ 0.01″ — ample for the
/// purposes here (Meeus notes the Ron–Vondrák expression is only needed for < 0.01″ work).
pub fn aberration_in_equatorial(eq: Equatorial, jde: f64) -> (f64, f64) {
    let t = julian_centuries(jde);
    let kappa = 20.495_52 * ARCSEC;
    let e = 0.016_708_634 - t * (0.000_042_037 + 0.000_000_126_7 * t);
    let pi = 102.937_35 + t * (1.719_46 + 0.000_46 * t);
    let sun = crate::sun::sun_true_longitude_deg(jde);
    let eps = true_obliquity_deg(jde);
    let (sa, ca) = (sin_d(eq.ra_deg), cos_d(eq.ra_deg));
    let dec = eq.dec_deg.clamp(-89.99, 89.99);
    let (sd, cd) = (sin_d(dec), cos_d(dec));
    let (ce, te) = (cos_d(eps), tan_d(eps));
    let (ss, cs) = (sin_d(sun), cos_d(sun));
    let (sp, cp) = (sin_d(pi), cos_d(pi));
    let dra = (-kappa * (ca * cs * ce + sa * ss) + e * kappa * (ca * cp * ce + sa * sp)) / cd;
    let ddec = -kappa * (cs * ce * (te * cd - sa * sd) + ca * sd * ss)
        + e * kappa * (cp * ce * (te * cd - sa * sd) + ca * sd * sp);
    (dra, ddec)
}

/// Apparent place of date from J2000.0 mean coordinates (ICRS ≈ FK5 J2000 at this precision):
/// precession, then nutation, then annual aberration (Meeus ch. 23). Proper motion, if any,
/// must be applied first with [`apply_proper_motion`]. Geocentric: for the Moon use
/// [`topocentric_equatorial`] as well.
pub fn apparent_from_j2000(eq: Equatorial, jd_tt: f64) -> Equatorial {
    let mean = precess_from_j2000(eq, jd_tt);
    let (dra_n, ddec_n) = nutation_in_equatorial(mean, jd_tt);
    let (dra_a, ddec_a) = aberration_in_equatorial(mean, jd_tt);
    Equatorial::new(mean.ra_deg + dra_n + dra_a, (mean.dec_deg + ddec_n + ddec_a).clamp(-90.0, 90.0))
}

/// Inverse of [`apparent_from_j2000`] (e.g. to turn a plate solution of date into J2000),
/// solved by fixed-point iteration to < 1 mas.
pub fn j2000_from_apparent(apparent: Equatorial, jd_tt: f64) -> Equatorial {
    let mut guess = precess(apparent, jd_tt, J2000);
    for _ in 0..4 {
        let fwd = apparent_from_j2000(guess, jd_tt);
        guess = Equatorial::new(
            guess.ra_deg + norm_deg_signed(apparent.ra_deg - fwd.ra_deg),
            (guess.dec_deg + apparent.dec_deg - fwd.dec_deg).clamp(-90.0, 90.0),
        );
    }
    guess
}

// ---------------------------------------------------------------------------------------------
// Refraction (Meeus ch. 16)
// ---------------------------------------------------------------------------------------------

/// Atmospheric conditions for refraction.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Atmosphere {
    /// Pressure at the site, hPa (mbar).
    pub pressure_hpa: f64,
    /// Air temperature, °C.
    pub temperature_c: f64,
}

impl Default for Atmosphere {
    /// Meeus' standard conditions: 1010 hPa, 10 °C.
    fn default() -> Self {
        Self { pressure_hpa: 1010.0, temperature_c: 10.0 }
    }
}

impl Atmosphere {
    /// Scale factor `(P/1010)·(283/(273+T))` applied to the standard refraction (Meeus ch. 16).
    pub fn factor(&self) -> f64 {
        (self.pressure_hpa / 1010.0) * (283.0 / (273.0 + self.temperature_c))
    }

    /// Standard pressure for an elevation (barometric formula, scale height 8.4 km) at 10 °C.
    pub fn standard_at_elevation(elevation_m: f64) -> Self {
        Self { pressure_hpa: 1010.0 * (-elevation_m / 8_400.0).exp(), temperature_c: 10.0 }
    }
}

/// Lowest altitude (degrees) at which the refraction formulas are evaluated; below it the value
/// at this altitude is used (the formulas are only meaningful down to about −1°).
const REFRACTION_MIN_ALT: f64 = -1.0;

/// Refraction in **arcminutes** for an *apparent* (observed) altitude, Bennett (1982),
/// Meeus eq. 16.4, with Meeus' small correction that makes it vanish at the zenith.
/// Accuracy 0.07′ for altitudes 0–90°.
pub fn refraction_bennett_arcmin(apparent_alt_deg: f64, atm: Atmosphere) -> f64 {
    let h0 = apparent_alt_deg.max(REFRACTION_MIN_ALT);
    let r = 1.0 / tan_d(h0 + 7.31 / (h0 + 4.4));
    let r = r - 0.06 * sin_d(14.7 * r + 13.0);
    r.max(0.0) * atm.factor()
}

/// Refraction in **arcminutes** for a *true* (geometric) altitude, Sæmundsson (1986),
/// Meeus eq. 16.5 — consistent with Bennett's formula to 4″.
pub fn refraction_saemundsson_arcmin(true_alt_deg: f64, atm: Atmosphere) -> f64 {
    let h = true_alt_deg.max(REFRACTION_MIN_ALT);
    let r = 1.02 / tan_d(h + 10.3 / (h + 5.11));
    // Same zenith correction as for Bennett's formula (keeps R ≥ 0 near 90°).
    (r + 0.0019279).max(0.0) * atm.factor()
}

/// Apparent altitude of an object at true altitude `true_alt_deg`.
pub fn apparent_altitude_deg(true_alt_deg: f64, atm: Atmosphere) -> f64 {
    true_alt_deg + refraction_saemundsson_arcmin(true_alt_deg, atm) / 60.0
}

/// True altitude of an object observed at `apparent_alt_deg`.
pub fn true_altitude_deg(apparent_alt_deg: f64, atm: Atmosphere) -> f64 {
    apparent_alt_deg - refraction_bennett_arcmin(apparent_alt_deg, atm) / 60.0
}

/// Relative airmass (Pickering 2002, good to the horizon) for an apparent altitude.
/// Returns `None` below the horizon.
pub fn airmass(apparent_alt_deg: f64) -> Option<f64> {
    (apparent_alt_deg > 0.0).then(|| {
        let h = apparent_alt_deg;
        1.0 / sin_d(h + 244.0 / (165.0 + 47.0 * h.powf(1.1)))
    })
}

// ---------------------------------------------------------------------------------------------
// Angles between objects (Meeus ch. 14, 17, 48)
// ---------------------------------------------------------------------------------------------

/// Angular separation in degrees, robust at all distances (Vincenty's formula, the form used
/// by astropy; Meeus ch. 17 discusses the precision loss of the plain cosine formula).
pub fn angular_separation_deg(a: Equatorial, b: Equatorial) -> f64 {
    let dra = b.ra_deg - a.ra_deg;
    let (s1, c1) = (sin_d(a.dec_deg), cos_d(a.dec_deg));
    let (s2, c2) = (sin_d(b.dec_deg), cos_d(b.dec_deg));
    let (sd, cd) = (sin_d(dra), cos_d(dra));
    let num1 = c2 * sd;
    let num2 = c1 * s2 - s1 * c2 * cd;
    atan2_d(num1.hypot(num2), s1 * s2 + c1 * c2 * cd)
}

/// Position angle of `to` as seen from `from`, degrees `[0, 360)` measured from North through
/// East (Meeus eq. 48.5 form, used there for the Moon's bright limb).
pub fn position_angle_deg(from: Equatorial, to: Equatorial) -> f64 {
    let dra = to.ra_deg - from.ra_deg;
    let y = cos_d(to.dec_deg) * sin_d(dra);
    let x = sin_d(to.dec_deg) * cos_d(from.dec_deg) - cos_d(to.dec_deg) * sin_d(from.dec_deg) * cos_d(dra);
    norm_deg(atan2_d(y, x))
}

/// Parallactic angle q in degrees (Meeus eq. 14.1): the angle at the object between the
/// direction to the celestial pole and to the zenith; negative east of the meridian.
/// Undefined at the zenith (returns 0 there).
pub fn parallactic_angle_deg(ha_deg: f64, dec_deg: f64, lat_deg: f64) -> f64 {
    let y = sin_d(ha_deg);
    let x = tan_d(lat_deg) * cos_d(dec_deg) - sin_d(dec_deg) * cos_d(ha_deg);
    if y.abs() < 1e-15 && x.abs() < 1e-15 { 0.0 } else { atan2_d(y, x) }
}

// ---------------------------------------------------------------------------------------------
// Observer on the geoid and topocentric positions (Meeus ch. 11, 40)
// ---------------------------------------------------------------------------------------------

/// Equatorial radius of the Earth used by Meeus (IAU 1976), km.
pub const EARTH_EQUATORIAL_RADIUS_KM: f64 = 6378.14;

/// `(ρ·sin φ′, ρ·cos φ′)`: the observer's geocentric position in Earth equatorial radii
/// (Meeus ch. 11, flattening 1/298.257) for geodetic latitude and height above sea level.
pub fn geocentric_site_terms(lat_deg: f64, height_m: f64) -> (f64, f64) {
    const B_OVER_A: f64 = 0.996_647_19;
    let u = (B_OVER_A * tan_d(lat_deg)).atan();
    let h = height_m / 6_378_140.0;
    (B_OVER_A * u.sin() + h * sin_d(lat_deg), u.cos() + h * cos_d(lat_deg))
}

/// Topocentric equatorial coordinates from geocentric ones (Meeus eqs. 40.2, 40.3).
///
/// `ha_deg` is the geocentric local hour angle, `parallax_deg` the equatorial horizontal
/// parallax (for the Moon from [`crate::moon::MoonPosition::parallax_deg`]; for a body at
/// distance Δ AU, `asin(sin 8.794″ / Δ)`).
pub fn topocentric_equatorial(
    eq: Equatorial,
    ha_deg: f64,
    parallax_deg: f64,
    lat_deg: f64,
    height_m: f64,
) -> Equatorial {
    let (rs, rc) = geocentric_site_terms(lat_deg, height_m);
    let sp = sin_d(parallax_deg);
    let (sh, ch) = (sin_d(ha_deg), cos_d(ha_deg));
    let (sd, cd) = (sin_d(eq.dec_deg), cos_d(eq.dec_deg));
    let denom = cd - rc * sp * ch;
    let dra = atan2_d(-rc * sp * sh, denom);
    let dec = atan2_d((sd - rs * sp) * cos_d(dra), denom);
    Equatorial::new(eq.ra_deg + dra, dec)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dms(d: f64, m: f64, s: f64) -> f64 {
        d.signum() * (d.abs() + m / 60.0 + s / 3600.0)
    }

    fn hms(h: f64, m: f64, s: f64) -> f64 {
        15.0 * (h + m / 60.0 + s / 3600.0)
    }

    #[test]
    fn meeus_example_13a_ecliptic() {
        // Pollux: α = 7h45m18.946s, δ = +28°01′34.26″, ε = 23.4392911°
        // -> λ = 113.215630°, β = +6.684170°.
        let eq = Equatorial::new(hms(7.0, 45.0, 18.946), dms(28.0, 1.0, 34.26));
        let ecl = equatorial_to_ecliptic(eq, 23.439_291_1);
        assert!((ecl.lon_deg - 113.215_630).abs() < 1e-6, "{ecl:?}");
        assert!((ecl.lat_deg - 6.684_170).abs() < 1e-6, "{ecl:?}");
        let back = ecliptic_to_equatorial(ecl, 23.439_291_1);
        assert!((back.ra_deg - eq.ra_deg).abs() < 1e-9 && (back.dec_deg - eq.dec_deg).abs() < 1e-9);
    }

    #[test]
    fn meeus_example_13b_horizontal() {
        // Venus at the US Naval Observatory, 1987 April 10, 19h21m00s UT.
        // α = 23h09m16.641s, δ = −6°43′11.61″, φ = +38°55′17″, L = 77°03′56″ W.
        // Apparent sidereal time at Greenwich 8h34m56.853s -> H = 64.352133°,
        // A = 68.0337° (from South), h = 15.1249°.
        let ra = hms(23.0, 9.0, 16.641);
        let dec = dms(-6.0, 43.0, 11.61);
        let lat = dms(38.0, 55.0, 17.0);
        let lon_east = -dms(77.0, 3.0, 56.0);
        let lst = hms(8.0, 34.0, 56.853) + lon_east;
        let ha = hour_angle_deg(lst, ra);
        // The book prints H = 64.352133°; its rounded printed inputs give 64.351994° (0.5″ apart).
        assert!((ha - 64.352_133).abs() < 2e-4, "{ha}");
        // Transform with the book's H.
        let hz = equatorial_to_horizontal(64.352_133, dec, lat);
        assert!((hz.az_deg - (68.0337 + 180.0)).abs() < 5e-5, "{hz:?}");
        assert!((hz.alt_deg - 15.1249).abs() < 5e-5, "{hz:?}");
        let (ha2, dec2) = horizontal_to_equatorial(hz, lat);
        assert!((ha2 - 64.352_133).abs() < 1e-9 && (dec2 - dec).abs() < 1e-9);
        // Also with the time functions (Meeus example 12.b instant).
        let jd = crate::time::jd_from_utc(1987, 4, 10, 19, 21, 0.0);
        let lst2 = crate::time::local_sidereal_time_deg(jd, lon_east);
        assert!((lst2 - lst).abs() < 0.002 / 3600.0 * 15.0 + 1e-6, "{lst2} vs {lst}");
    }

    #[test]
    fn meeus_example_22a_nutation() {
        // 1987 April 10, 0h TD: Δψ = −3.788″, Δε = +9.443″, ε₀ = 23°26′27.407″, ε = 23°26′36.850″.
        let jde = 2_446_895.5;
        let n = nutation(jde);
        assert!((n.dpsi_deg / ARCSEC + 3.788).abs() < 0.001, "{}", n.dpsi_deg / ARCSEC);
        assert!((n.deps_deg / ARCSEC - 9.443).abs() < 0.001, "{}", n.deps_deg / ARCSEC);
        assert!((mean_obliquity_deg(jde) - dms(23.0, 26.0, 27.407)).abs() / ARCSEC < 0.001);
        assert!((true_obliquity_deg(jde) - dms(23.0, 26.0, 36.850)).abs() / ARCSEC < 0.002);
    }

    /// θ Persei J2000 with proper motion applied to 2028 Nov 13.19 TD (Meeus examples 21.b, 23.a).
    fn theta_persei_mean_2028() -> (Equatorial, f64) {
        let jd = 2_462_088.69;
        let eq = Equatorial::new(hms(2.0, 44.0, 11.986), dms(49.0, 13.0, 42.48));
        // μα = +0.03425 s/yr (of RA), μδ = −0.0895″/yr.
        let pm_ra_cosdec_mas = 0.034_25 * 15.0 * 1000.0 * cos_d(eq.dec_deg);
        let years = (jd - J2000) / 365.25;
        (apply_proper_motion(eq, pm_ra_cosdec_mas, -89.5, years), jd)
    }

    #[test]
    fn meeus_example_21b_precession() {
        // Result: α = 2h46m11.331s = 41.547214°, δ = +49°20′54.54″ = 49.348483°.
        let (eq, jd) = theta_persei_mean_2028();
        let p = precess_from_j2000(eq, jd);
        assert!((p.ra_deg - 41.547_214).abs() < 2e-6, "{p:?}");
        assert!((p.dec_deg - 49.348_483).abs() < 2e-6, "{p:?}");
        // Round trip back to J2000.
        let back = precess(p, jd, J2000);
        assert!(angular_separation_deg(back, eq) < 1e-9);
    }

    #[test]
    fn meeus_example_23a_apparent_place() {
        // Nutation Δα₁ = +15.843″, Δδ₁ = +6.218″; aberration Δα₂ = +30.045″, Δδ₂ = +6.697″;
        // apparent α = 2h46m14.390s = 41.5599646°, δ = +49°21′07.45″ = 49.3520685°.
        let (eq, jd) = theta_persei_mean_2028();
        let mean = precess_from_j2000(eq, jd);
        let (dra1, ddec1) = nutation_in_equatorial(mean, jd);
        assert!((dra1 / ARCSEC - 15.843).abs() < 0.005, "{}", dra1 / ARCSEC);
        assert!((ddec1 / ARCSEC - 6.218).abs() < 0.005, "{}", ddec1 / ARCSEC);
        let (dra2, ddec2) = aberration_in_equatorial(mean, jd);
        assert!((dra2 / ARCSEC - 30.045).abs() < 0.01, "{}", dra2 / ARCSEC);
        assert!((ddec2 / ARCSEC - 6.697).abs() < 0.01, "{}", ddec2 / ARCSEC);
        let app = apparent_from_j2000(eq, jd);
        assert!((app.ra_deg - 41.559_964_6).abs() / ARCSEC < 0.02, "{app:?}");
        assert!((app.dec_deg - 49.352_068_5).abs() / ARCSEC < 0.02, "{app:?}");
        let back = j2000_from_apparent(app, jd);
        assert!(angular_separation_deg(back, eq) / ARCSEC < 0.001);
    }

    #[test]
    fn meeus_example_17a_separation() {
        // Arcturus–Spica: 32.7930°.
        let arcturus = Equatorial::new(213.9154, 19.1825);
        let spica = Equatorial::new(201.2983, -11.1614);
        assert!((angular_separation_deg(arcturus, spica) - 32.7930).abs() < 1e-4);
        // Robust for tiny and antipodal separations.
        let a = Equatorial::new(10.0, 20.0);
        let b = Equatorial::new(10.0, 20.0 + 1e-9);
        assert!((angular_separation_deg(a, b) - 1e-9).abs() < 1e-14);
        let c = Equatorial::new(190.0, -20.0);
        assert!((angular_separation_deg(a, c) - 180.0).abs() < 1e-9);
    }

    #[test]
    fn position_and_parallactic_angles() {
        let o = Equatorial::new(100.0, 10.0);
        assert!(position_angle_deg(o, Equatorial::new(100.0, 11.0)).abs() < 1e-9);
        assert!((position_angle_deg(o, Equatorial::new(101.0, 10.0)) - 90.0).abs() < 0.1);
        assert!((position_angle_deg(o, Equatorial::new(99.0, 10.0)) - 270.0).abs() < 0.1);
        // Meeus Example 48.a: position angle of the Moon's bright limb χ = 285.0°.
        let sun = Equatorial::new(20.6579, 8.6964);
        let moon = Equatorial::new(134.6885, 13.7684);
        assert!((position_angle_deg(moon, sun) - 285.0).abs() < 0.05);
        // Parallactic angle: 0 on the meridian, antisymmetric in H, 90° at the pole-zenith limit.
        assert_eq!(parallactic_angle_deg(0.0, 20.0, 45.0), 0.0);
        let q = parallactic_angle_deg(30.0, 20.0, 45.0);
        assert!(q > 0.0 && (q + parallactic_angle_deg(-30.0, 20.0, 45.0)).abs() < 1e-12);
        // On the equator, an object on the celestial equator east of the meridian has q = −90°.
        assert!((parallactic_angle_deg(-45.0, 0.0, 0.0) + 90.0).abs() < 1e-9);
    }

    #[test]
    fn refraction() {
        let atm = Atmosphere::default();
        // Horizon refraction ≈ 34.5′ (Bennett), ≈ 0′ at the zenith, ≈ 58″ at 45°.
        assert!((refraction_bennett_arcmin(0.0, atm) - 34.5).abs() < 0.1);
        assert!(refraction_bennett_arcmin(90.0, atm).abs() < 0.01);
        assert!((refraction_bennett_arcmin(45.0, atm) - 0.97).abs() < 0.02);
        // Sæmundsson is consistent with Bennett to a few arcseconds (Meeus ch. 16).
        for h0 in [0.0, 0.5, 2.0, 5.0, 10.0, 30.0, 60.0, 89.0] {
            let h = true_altitude_deg(h0, atm);
            let back = apparent_altitude_deg(h, atm);
            assert!((back - h0).abs() * 3600.0 < 8.0, "{h0}: {back}");
        }
        // Low pressure (high site) reduces refraction.
        assert!(Atmosphere::standard_at_elevation(2000.0).factor() < 0.8);
        // Continuous and finite well below the horizon.
        assert!(refraction_saemundsson_arcmin(-10.0, atm).is_finite());
        assert!((airmass(90.0).unwrap() - 1.0).abs() < 1e-3);
        assert!((airmass(30.0).unwrap() - 2.0).abs() < 0.01);
        assert_eq!(airmass(-1.0), None);
    }

    #[test]
    fn meeus_example_11a_and_40a_topocentric() {
        // Palomar: φ = 33°21′22″, H = 1706 m -> ρ sin φ′ = 0.546861, ρ cos φ′ = 0.836339.
        let lat = dms(33.0, 21.0, 22.0);
        let (rs, rc) = geocentric_site_terms(lat, 1706.0);
        assert!((rs - 0.546_861).abs() < 1e-6, "{rs}");
        assert!((rc - 0.836_339).abs() < 1e-6, "{rc}");
        // Mars 2003 August 28, 3h17m00s UT: α = 339.530208°, δ = −15.771083°, π = 23.592″,
        // H = 288.7958° -> α′ = 22h38m08.54s, δ′ = −15°46′30.0″.
        let eq = Equatorial::new(339.530_208, -15.771_083);
        let topo = topocentric_equatorial(eq, 288.7958, 23.592 * ARCSEC, lat, 1706.0);
        assert!((topo.ra_deg - hms(22.0, 38.0, 8.54)).abs() / ARCSEC < 0.15, "{:?}", topo.format());
        assert!((topo.dec_deg - dms(-15.0, 46.0, 30.0)).abs() / ARCSEC < 0.5, "{:?}", topo.format());
    }

    #[test]
    fn parse_and_format() {
        let m42 = Equatorial::parse("05 35 17.3", "-05 23 28").unwrap();
        assert!((m42.ra_deg - 83.822_083).abs() < 1e-5);
        assert_eq!(m42.format(), ("05 35 17.30".to_string(), "-05 23 28.0".to_string()));
    }
}
