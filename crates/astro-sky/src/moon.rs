//! Position and phase of the Moon.
//!
//! Position: Meeus ch. 47 (simplified ELP-2000/82 with the full Tables 47.A and 47.B), stated
//! accuracy ≈ 10″ in longitude and 4″ in latitude. Phase: Meeus ch. 48.

use serde::{Deserialize, Serialize};

use crate::coords::{
    Ecliptic, Equatorial, angular_separation_deg, ecliptic_to_equatorial, mean_obliquity_deg, nutation,
    position_angle_deg,
};
use crate::math::{asin_d, atan2_d, cos_d, norm_deg, sin_d};
use crate::sun::sun_position;
use crate::time::julian_centuries;

/// Kilometres per astronomical unit.
pub const AU_KM: f64 = 149_597_870.7;

/// Apparent geocentric position of the Moon.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MoonPosition {
    /// Apparent right ascension and declination (equinox of date), geocentric.
    pub equatorial: Equatorial,
    /// Apparent ecliptic coordinates (longitude includes nutation), geocentric.
    pub ecliptic: Ecliptic,
    /// Earth–Moon centre distance, km.
    pub distance_km: f64,
    /// Equatorial horizontal parallax π, degrees.
    pub parallax_deg: f64,
}

/// Periodic terms for longitude and distance (Meeus Table 47.A): multipliers of D, M, M′, F;
/// Σl coefficient (1e-6 degree), Σr coefficient (1e-3 km).
#[rustfmt::skip]
const LR_TERMS: [([i8; 4], f64, f64); 60] = [
    ([0, 0, 1, 0], 6_288_774.0, -20_905_355.0),
    ([2, 0, -1, 0], 1_274_027.0, -3_699_111.0),
    ([2, 0, 0, 0], 658_314.0, -2_955_968.0),
    ([0, 0, 2, 0], 213_618.0, -569_925.0),
    ([0, 1, 0, 0], -185_116.0, 48_888.0),
    ([0, 0, 0, 2], -114_332.0, -3_149.0),
    ([2, 0, -2, 0], 58_793.0, 246_158.0),
    ([2, -1, -1, 0], 57_066.0, -152_138.0),
    ([2, 0, 1, 0], 53_322.0, -170_733.0),
    ([2, -1, 0, 0], 45_758.0, -204_586.0),
    ([0, 1, -1, 0], -40_923.0, -129_620.0),
    ([1, 0, 0, 0], -34_720.0, 108_743.0),
    ([0, 1, 1, 0], -30_383.0, 104_755.0),
    ([2, 0, 0, -2], 15_327.0, 10_321.0),
    ([0, 0, 1, 2], -12_528.0, 0.0),
    ([0, 0, 1, -2], 10_980.0, 79_661.0),
    ([4, 0, -1, 0], 10_675.0, -34_782.0),
    ([0, 0, 3, 0], 10_034.0, -23_210.0),
    ([4, 0, -2, 0], 8_548.0, -21_636.0),
    ([2, 1, -1, 0], -7_888.0, 24_208.0),
    ([2, 1, 0, 0], -6_766.0, 30_824.0),
    ([1, 0, -1, 0], -5_163.0, -8_379.0),
    ([1, 1, 0, 0], 4_987.0, -16_675.0),
    ([2, -1, 1, 0], 4_036.0, -12_831.0),
    ([2, 0, 2, 0], 3_994.0, -10_445.0),
    ([4, 0, 0, 0], 3_861.0, -11_650.0),
    ([2, 0, -3, 0], 3_665.0, 14_403.0),
    ([0, 1, -2, 0], -2_689.0, -7_003.0),
    ([2, 0, -1, 2], -2_602.0, 0.0),
    ([2, -1, -2, 0], 2_390.0, 10_056.0),
    ([1, 0, 1, 0], -2_348.0, 6_322.0),
    ([2, -2, 0, 0], 2_236.0, -9_884.0),
    ([0, 1, 2, 0], -2_120.0, 5_751.0),
    ([0, 2, 0, 0], -2_069.0, 0.0),
    ([2, -2, -1, 0], 2_048.0, -4_950.0),
    ([2, 0, 1, -2], -1_773.0, 4_130.0),
    ([2, 0, 0, 2], -1_595.0, 0.0),
    ([4, -1, -1, 0], 1_215.0, -3_958.0),
    ([0, 0, 2, 2], -1_110.0, 0.0),
    ([3, 0, -1, 0], -892.0, 3_258.0),
    ([2, 1, 1, 0], -810.0, 2_616.0),
    ([4, -1, -2, 0], 759.0, -1_897.0),
    ([0, 2, -1, 0], -713.0, -2_117.0),
    ([2, 2, -1, 0], -700.0, 2_354.0),
    ([2, 1, -2, 0], 691.0, 0.0),
    ([2, -1, 0, -2], 596.0, 0.0),
    ([4, 0, 1, 0], 549.0, -1_423.0),
    ([0, 0, 4, 0], 537.0, -1_117.0),
    ([4, -1, 0, 0], 520.0, -1_571.0),
    ([1, 0, -2, 0], -487.0, -1_739.0),
    ([2, 1, 0, -2], -399.0, 0.0),
    ([0, 0, 2, -2], -381.0, -4_421.0),
    ([1, 1, 1, 0], 351.0, 0.0),
    ([3, 0, -2, 0], -340.0, 0.0),
    ([4, 0, -3, 0], 330.0, 0.0),
    ([2, -1, 2, 0], 327.0, 0.0),
    ([0, 2, 1, 0], -323.0, 1_165.0),
    ([1, 1, -1, 0], 299.0, 0.0),
    ([2, 0, 3, 0], 294.0, 0.0),
    ([2, 0, -1, -2], 0.0, 8_752.0),
];

/// Periodic terms for latitude (Meeus Table 47.B): multipliers of D, M, M′, F; Σb coefficient
/// (1e-6 degree).
#[rustfmt::skip]
const B_TERMS: [([i8; 4], f64); 60] = [
    ([0, 0, 0, 1], 5_128_122.0),
    ([0, 0, 1, 1], 280_602.0),
    ([0, 0, 1, -1], 277_693.0),
    ([2, 0, 0, -1], 173_237.0),
    ([2, 0, -1, 1], 55_413.0),
    ([2, 0, -1, -1], 46_271.0),
    ([2, 0, 0, 1], 32_573.0),
    ([0, 0, 2, 1], 17_198.0),
    ([2, 0, 1, -1], 9_266.0),
    ([0, 0, 2, -1], 8_822.0),
    ([2, -1, 0, -1], 8_216.0),
    ([2, 0, -2, -1], 4_324.0),
    ([2, 0, 1, 1], 4_200.0),
    ([2, 1, 0, -1], -3_359.0),
    ([2, -1, -1, 1], 2_463.0),
    ([2, -1, 0, 1], 2_211.0),
    ([2, -1, -1, -1], 2_065.0),
    ([0, 1, -1, -1], -1_870.0),
    ([4, 0, -1, -1], 1_828.0),
    ([0, 1, 0, 1], -1_794.0),
    ([0, 0, 0, 3], -1_749.0),
    ([0, 1, -1, 1], -1_565.0),
    ([1, 0, 0, 1], -1_491.0),
    ([0, 1, 1, 1], -1_475.0),
    ([0, 1, 1, -1], -1_410.0),
    ([0, 1, 0, -1], -1_344.0),
    ([1, 0, 0, -1], -1_335.0),
    ([0, 0, 3, 1], 1_107.0),
    ([4, 0, 0, -1], 1_021.0),
    ([4, 0, -1, 1], 833.0),
    ([0, 0, 1, -3], 777.0),
    ([4, 0, -2, 1], 671.0),
    ([2, 0, 0, -3], 607.0),
    ([2, 0, 2, -1], 596.0),
    ([2, -1, 1, -1], 491.0),
    ([2, 0, -2, 1], -451.0),
    ([0, 0, 3, -1], 439.0),
    ([2, 0, 2, 1], 422.0),
    ([2, 0, -3, -1], 421.0),
    ([2, 1, -1, 1], -366.0),
    ([2, 1, 0, 1], -351.0),
    ([4, 0, 0, 1], 331.0),
    ([2, -1, 1, 1], 315.0),
    ([2, -2, 0, -1], 302.0),
    ([0, 0, 1, 3], -283.0),
    ([2, 1, 1, -1], -229.0),
    ([1, 1, 0, -1], 223.0),
    ([1, 1, 0, 1], 223.0),
    ([0, 1, -2, -1], -220.0),
    ([2, 1, -1, -1], -220.0),
    ([1, 0, 1, 1], -185.0),
    ([2, -1, -2, -1], 181.0),
    ([0, 1, 2, 1], -177.0),
    ([4, 0, -2, -1], 176.0),
    ([4, -1, -1, -1], 166.0),
    ([1, 0, 1, -1], -164.0),
    ([4, 0, 1, -1], 132.0),
    ([1, 0, -1, -1], -119.0),
    ([4, -1, 0, -1], 115.0),
    ([2, -2, 0, 1], 107.0),
];

/// Intermediate sums of Meeus ch. 47 (exposed for verification against Example 47.a).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MoonSums {
    /// Σl in 1e-6 degree (including the additive terms).
    pub sigma_l: f64,
    /// Σb in 1e-6 degree (including the additive terms).
    pub sigma_b: f64,
    /// Σr in 1e-3 km.
    pub sigma_r: f64,
    /// Mean longitude L′, degrees.
    pub mean_longitude_deg: f64,
}

/// Periodic-term sums Σl, Σb, Σr for a TT Julian date (Meeus ch. 47).
pub fn moon_sums(jde: f64) -> MoonSums {
    let t = julian_centuries(jde);
    let (t2, t3, t4) = (t * t, t * t * t, t * t * t * t);
    // Fundamental arguments (Meeus eqs. 47.1–47.5).
    let lp = norm_deg(218.316_447_7 + 481_267.881_234_21 * t - 0.001_578_6 * t2 + t3 / 538_841.0 - t4 / 65_194_000.0);
    let d = norm_deg(297.850_192_1 + 445_267.111_403_4 * t - 0.001_881_9 * t2 + t3 / 545_868.0 - t4 / 113_065_000.0);
    let m = norm_deg(357.529_109_2 + 35_999.050_290_9 * t - 0.000_153_6 * t2 + t3 / 24_490_000.0);
    let mp = norm_deg(134.963_396_4 + 477_198.867_505_5 * t + 0.008_741_4 * t2 + t3 / 69_699.0 - t4 / 14_712_000.0);
    let f = norm_deg(93.272_095_0 + 483_202.017_523_3 * t - 0.003_653_9 * t2 - t3 / 3_526_000.0 + t4 / 863_310_000.0);
    let a1 = 119.75 + 131.849 * t;
    let a2 = 53.09 + 479_264.290 * t;
    let a3 = 313.45 + 481_266.484 * t;
    // Eccentricity factor for terms containing M (eq. 47.6).
    let e = 1.0 - t * (0.002_516 + 0.000_007_4 * t);
    let e_factor = |mult_m: i8| match mult_m.abs() {
        1 => e,
        2 => e * e,
        _ => 1.0,
    };
    let arg = |k: [i8; 4]| f64::from(k[0]) * d + f64::from(k[1]) * m + f64::from(k[2]) * mp + f64::from(k[3]) * f;

    let (mut sl, mut sr, mut sb) = (0.0, 0.0, 0.0);
    for (k, cl, cr) in LR_TERMS {
        let a = arg(k);
        let ef = e_factor(k[1]);
        sl += cl * ef * sin_d(a);
        sr += cr * ef * cos_d(a);
    }
    for (k, cb) in B_TERMS {
        sb += cb * e_factor(k[1]) * sin_d(arg(k));
    }
    // Additive terms (Venus, Jupiter and flattening of the Earth).
    sl += 3958.0 * sin_d(a1) + 1962.0 * sin_d(lp - f) + 318.0 * sin_d(a2);
    sb += -2235.0 * sin_d(lp)
        + 382.0 * sin_d(a3)
        + 175.0 * sin_d(a1 - f)
        + 175.0 * sin_d(a1 + f)
        + 127.0 * sin_d(lp - mp)
        - 115.0 * sin_d(lp + mp);
    MoonSums { sigma_l: sl, sigma_b: sb, sigma_r: sr, mean_longitude_deg: lp }
}

/// Apparent geocentric position of the Moon at a TT Julian date (Meeus ch. 47).
pub fn moon_position(jde: f64) -> MoonPosition {
    let s = moon_sums(jde);
    let lon = s.mean_longitude_deg + s.sigma_l / 1e6;
    let lat = s.sigma_b / 1e6;
    let distance_km = 385_000.56 + s.sigma_r / 1000.0;
    let n = nutation(jde);
    let ecliptic = Ecliptic { lon_deg: norm_deg(lon + n.dpsi_deg), lat_deg: lat };
    let eps = mean_obliquity_deg(jde) + n.deps_deg;
    let equatorial = ecliptic_to_equatorial(ecliptic, eps);
    let parallax_deg = asin_d(crate::coords::EARTH_EQUATORIAL_RADIUS_KM / distance_km);
    MoonPosition { equatorial, ecliptic, distance_km, parallax_deg }
}

/// Conventional name of the lunar phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PhaseName {
    /// Within about one day of new Moon.
    NewMoon,
    /// Waxing, less than half lit.
    WaxingCrescent,
    /// Near 90° elongation, waxing.
    FirstQuarter,
    /// Waxing, more than half lit.
    WaxingGibbous,
    /// Near 180° elongation.
    FullMoon,
    /// Waning, more than half lit.
    WaningGibbous,
    /// Near 270° elongation.
    LastQuarter,
    /// Waning, less than half lit.
    WaningCrescent,
}

/// Illumination state of the Moon.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MoonPhase {
    /// Illuminated fraction of the disk `k`, 0…1 (Meeus eq. 48.1).
    pub illuminated_fraction: f64,
    /// Phase angle i (Sun–Moon–Earth), degrees (Meeus eq. 48.3).
    pub phase_angle_deg: f64,
    /// Geocentric elongation of the Moon from the Sun ψ, degrees 0…180 (Meeus eq. 48.2).
    pub elongation_deg: f64,
    /// Difference of apparent ecliptic longitudes Moon − Sun, degrees `[0, 360)`:
    /// 0 = new, 90 = first quarter, 180 = full, 270 = last quarter.
    pub phase_longitude_deg: f64,
    /// `true` between new and full Moon.
    pub waxing: bool,
    /// Position angle of the bright limb's midpoint χ, degrees from North through East (eq. 48.5).
    pub bright_limb_angle_deg: f64,
    /// Conventional phase name (quarter phases span ±1 day around the exact instant).
    pub name: PhaseName,
}

/// Phase of the Moon at a TT Julian date (Meeus ch. 48, first method, with the positions from
/// [`sun_position`] and [`moon_position`]).
pub fn moon_phase(jde: f64) -> MoonPhase {
    let sun = sun_position(jde);
    let moon = moon_position(jde);
    let psi = angular_separation_deg(sun.equatorial, moon.equatorial);
    let r_km = sun.distance_au * AU_KM;
    let i = atan2_d(r_km * sin_d(psi), moon.distance_km - r_km * cos_d(psi));
    let k = (1.0 + cos_d(i)) / 2.0;
    let phase_lon = norm_deg(moon.ecliptic.lon_deg - sun.apparent_longitude_deg);
    // ±12.2° of phase longitude ≈ ±1 day of lunar motion relative to the Sun.
    const HALF_WIDTH: f64 = 12.2;
    let near = |target: f64| crate::math::norm_deg_signed(phase_lon - target).abs() < HALF_WIDTH;
    let name = if near(0.0) {
        PhaseName::NewMoon
    } else if near(90.0) {
        PhaseName::FirstQuarter
    } else if near(180.0) {
        PhaseName::FullMoon
    } else if near(270.0) {
        PhaseName::LastQuarter
    } else if phase_lon < 90.0 {
        PhaseName::WaxingCrescent
    } else if phase_lon < 180.0 {
        PhaseName::WaxingGibbous
    } else if phase_lon < 270.0 {
        PhaseName::WaningGibbous
    } else {
        PhaseName::WaningCrescent
    };
    MoonPhase {
        illuminated_fraction: k,
        phase_angle_deg: i,
        elongation_deg: psi,
        phase_longitude_deg: phase_lon,
        waxing: phase_lon < 180.0,
        bright_limb_angle_deg: position_angle_deg(moon.equatorial, sun.equatorial),
        name,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meeus_example_47a() {
        // 1992 April 12, 0h TD.
        let jde = 2_448_724.5;
        let s = moon_sums(jde);
        // Book: Σl = −1127527, Σb = −3229126, Σr = −16590875; L′ = 134.290182°.
        assert!((s.sigma_l + 1_127_527.0).abs() < 2.0, "{s:?}");
        assert!((s.sigma_b + 3_229_126.0).abs() < 2.0, "{s:?}");
        assert!((s.sigma_r + 16_590_875.0).abs() < 2.0, "{s:?}");
        assert!((s.mean_longitude_deg - 134.290_182).abs() < 1e-6);
        let p = moon_position(jde);
        // λ = 133.167265° (apparent), β = −3.229126°, Δ = 368409.7 km, π = 0.991990°,
        // α = 134.688470°, δ = +13.768368°.
        assert!((p.ecliptic.lon_deg - 133.167_265).abs() < 2e-6, "{p:?}");
        assert!((p.ecliptic.lat_deg + 3.229_126).abs() < 2e-6, "{p:?}");
        assert!((p.distance_km - 368_409.7).abs() < 0.1, "{p:?}");
        assert!((p.parallax_deg - 0.991_990).abs() < 2e-6, "{p:?}");
        assert!((p.equatorial.ra_deg - 134.688_470).abs() < 1e-5, "{p:?}");
        assert!((p.equatorial.dec_deg - 13.768_368).abs() < 1e-5, "{p:?}");
    }

    #[test]
    fn meeus_example_48a() {
        // 1992 April 12, 0h TD: k = 0.6786 (i = 69.0756°), bright limb χ = 285.0°, waxing.
        // The elongation from the book's printed Sun and Moon positions is ψ = 110.793°.
        let ph = moon_phase(2_448_724.5);
        assert!((ph.illuminated_fraction - 0.6786).abs() < 0.0005, "{ph:?}");
        assert!((ph.phase_angle_deg - 69.0756).abs() < 0.02, "{ph:?}");
        assert!((ph.elongation_deg - 110.793).abs() < 0.005, "{ph:?}");
        assert!((ph.bright_limb_angle_deg - 285.0).abs() < 0.1, "{ph:?}");
        assert!(ph.waxing);
        assert_eq!(ph.name, PhaseName::WaxingGibbous);
    }

    #[test]
    fn usno_phase_2026_12_10() {
        // USNO: New Moon 2026 Dec 9 00:52 UT; 2 % illuminated on Dec 10 (waxing crescent).
        let jd = crate::time::jd_from_utc(2026, 12, 9, 0, 52, 0.0);
        let at_new = moon_phase(crate::time::jd_tt_from_utc(jd));
        assert!(at_new.phase_longitude_deg.min(360.0 - at_new.phase_longitude_deg) < 0.05, "{at_new:?}");
        assert_eq!(at_new.name, PhaseName::NewMoon);
        let jd = crate::time::jd_from_utc(2026, 12, 10, 12, 0, 0.0);
        let ph = moon_phase(crate::time::jd_tt_from_utc(jd));
        assert!((0.01..0.04).contains(&ph.illuminated_fraction) && ph.waxing, "{ph:?}");
    }
}
