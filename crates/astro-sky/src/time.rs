//! Time scales: Julian dates, TT − UTC (ΔT) and sidereal time.
//!
//! Conventions used throughout the crate:
//!
//! * A "JD" is a Julian date as `f64`. Unless a name says otherwise (`jd_tt`, `jde`) it is on the
//!   **UTC** scale, which is what clocks, cameras and the web UI use. UT1 − UTC (< 0.9 s) is
//!   ignored: planning precision does not need it.
//! * Dynamical time (TT, called TD/JDE by Meeus) is obtained with [`jd_tt_from_utc`] using
//!   [`tt_minus_utc`].
//! * Longitudes are **east-positive** (IAU convention). Meeus uses west-positive longitudes;
//!   the tests convert his examples explicitly.
//!
//! References: J. Meeus, *Astronomical Algorithms*, 2nd ed. (Willmann-Bell, 1998), ch. 7
//! (Julian day), ch. 10 (dynamical time) and ch. 12 (sidereal time); F. Espenak & J. Meeus,
//! *Five Millennium Canon of Solar Eclipses* (NASA/TP-2006-214141), §2.6 ΔT polynomials.

use crate::coords::{mean_obliquity_deg, nutation};
use crate::math::{cos_d, norm_deg};

/// Julian date of the J2000.0 epoch (2000 January 1.5 TT).
pub const J2000: f64 = 2_451_545.0;
/// Julian date of the Unix epoch (1970 January 1, 0h UTC).
pub const UNIX_EPOCH_JD: f64 = 2_440_587.5;
/// Days per Julian century.
pub const DAYS_PER_CENTURY: f64 = 36_525.0;
/// Seconds per day.
pub const SECONDS_PER_DAY: f64 = 86_400.0;

/// A calendar date with a fractional day, as returned by [`calendar_from_jd`].
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CalendarDate {
    /// Astronomical year numbering (year 0 = 1 BC).
    pub year: i32,
    /// Month 1–12.
    pub month: u32,
    /// Day of month including the fraction of the day (e.g. `4.81`).
    pub day: f64,
}

/// Julian date of a calendar date (Meeus eq. 7.1).
///
/// Dates from 1582 October 15 onwards are taken as Gregorian, earlier ones as Julian, exactly as
/// Meeus does. `day` may carry a fraction (`4.81` = 4th at 19:26:24).
pub fn julian_day(year: i32, month: u32, day: f64) -> f64 {
    let (mut y, mut m) = (f64::from(year), f64::from(month));
    if month <= 2 {
        y -= 1.0;
        m += 12.0;
    }
    let gregorian = (year, month, day) >= (1582, 10, 15.0);
    let b = if gregorian {
        let a = (y / 100.0).floor();
        2.0 - a + (a / 4.0).floor()
    } else {
        0.0
    };
    (365.25 * (y + 4716.0)).floor() + (30.6001 * (m + 1.0)).floor() + day + b - 1524.5
}

/// Julian date of a UTC calendar date and time of day.
pub fn jd_from_utc(year: i32, month: u32, day: u32, hour: u32, minute: u32, second: f64) -> f64 {
    let frac = (f64::from(hour) + f64::from(minute) / 60.0 + second / 3600.0) / 24.0;
    julian_day(year, month, f64::from(day) + frac)
}

/// Calendar date of a Julian date (Meeus ch. 7, "Calculation of the calendar date from the JD").
///
/// Valid for non-negative JD.
pub fn calendar_from_jd(jd: f64) -> CalendarDate {
    let jd5 = jd + 0.5;
    let z = jd5.floor();
    let f = jd5 - z;
    let a = if z < 2_299_161.0 {
        z
    } else {
        let alpha = ((z - 1_867_216.25) / 36_524.25).floor();
        z + 1.0 + alpha - (alpha / 4.0).floor()
    };
    let b = a + 1524.0;
    let c = ((b - 122.1) / 365.25).floor();
    let d = (365.25 * c).floor();
    let e = ((b - d) / 30.6001).floor();
    let day = b - d - (30.6001 * e).floor() + f;
    let month = if e < 14.0 { e - 1.0 } else { e - 13.0 };
    let year = if month > 2.0 { c - 4716.0 } else { c - 4715.0 };
    CalendarDate { year: year as i32, month: month as u32, day }
}

/// Julian date (UTC) of a [`jiff::Timestamp`].
///
/// Unix time has no leap seconds, which matches the convention that a UTC Julian date counts
/// 86 400 s per day.
pub fn jd_from_timestamp(ts: jiff::Timestamp) -> f64 {
    let secs = ts.as_second() as f64 + f64::from(ts.subsec_nanosecond()) * 1e-9;
    UNIX_EPOCH_JD + secs / SECONDS_PER_DAY
}

/// [`jiff::Timestamp`] of a Julian date (UTC), rounded to the millisecond.
///
/// JDs outside jiff's supported range (years −9999…9999) are clamped to that range.
pub fn timestamp_from_jd(jd: f64) -> jiff::Timestamp {
    let ms = ((jd - UNIX_EPOCH_JD) * SECONDS_PER_DAY * 1000.0).round();
    let ms = ms.clamp(jiff::Timestamp::MIN.as_millisecond() as f64, jiff::Timestamp::MAX.as_millisecond() as f64);
    jiff::Timestamp::from_millisecond(ms as i64).unwrap_or(jiff::Timestamp::UNIX_EPOCH)
}

/// Julian date (UTC) of 0h UTC on a civil date.
pub fn jd_from_date(date: jiff::civil::Date) -> f64 {
    julian_day(i32::from(date.year()), date.month() as u32, f64::from(date.day()))
}

/// Julian centuries since J2000.0 (`T` in Meeus). Pass a TT Julian date for dynamical theories.
pub fn julian_centuries(jd: f64) -> f64 {
    (jd - J2000) / DAYS_PER_CENTURY
}

/// TAI − UTC steps: (year, month, TAI − UTC in seconds) effective from the 1st of that month, 0h UTC.
/// Source: IERS Bulletin C (latest leap second 2016 December 31).
const LEAP_SECONDS: [(i32, u32, f64); 28] = [
    (1972, 1, 10.0),
    (1972, 7, 11.0),
    (1973, 1, 12.0),
    (1974, 1, 13.0),
    (1975, 1, 14.0),
    (1976, 1, 15.0),
    (1977, 1, 16.0),
    (1978, 1, 17.0),
    (1979, 1, 18.0),
    (1980, 1, 19.0),
    (1981, 7, 20.0),
    (1982, 7, 21.0),
    (1983, 7, 22.0),
    (1985, 7, 23.0),
    (1988, 1, 24.0),
    (1990, 1, 25.0),
    (1991, 1, 26.0),
    (1992, 7, 27.0),
    (1993, 7, 28.0),
    (1994, 7, 29.0),
    (1996, 1, 30.0),
    (1997, 7, 31.0),
    (1999, 1, 32.0),
    (2006, 1, 33.0),
    (2009, 1, 34.0),
    (2012, 7, 35.0),
    (2015, 7, 36.0),
    (2017, 1, 37.0),
];

/// TAI − UTC in seconds for a UTC Julian date, or `None` before 1972 (when UTC had no integer
/// leap seconds). Dates after the last tabulated leap second keep its value (37 s): no leap
/// second has been announced since 2017 and the CGPM (2022, Resolution 4) decided to stop
/// inserting them by 2035.
pub fn tai_minus_utc(jd_utc: f64) -> Option<f64> {
    LEAP_SECONDS.iter().rev().find(|&&(y, m, _)| jd_utc >= julian_day(y, m, 1.0)).map(|&(_, _, s)| s)
}

/// TT − UTC in seconds ("ΔT" as needed to convert a UTC instant to dynamical time).
///
/// * From 1972: `32.184 s + (TAI − UTC)` from the leap-second table — exact, and constant into
///   the future (see [`tai_minus_utc`]).
/// * Before 1972: UTC ≈ UT, so the Espenak & Meeus ΔT polynomials ([`delta_t_espenak_meeus`]) are used.
pub fn tt_minus_utc(jd_utc: f64) -> f64 {
    match tai_minus_utc(jd_utc) {
        Some(leap) => 32.184 + leap,
        None => delta_t_espenak_meeus(decimal_year(jd_utc)),
    }
}

/// Convert a UTC Julian date to TT (Meeus's JDE).
pub fn jd_tt_from_utc(jd_utc: f64) -> f64 {
    jd_utc + tt_minus_utc(jd_utc) / SECONDS_PER_DAY
}

/// Decimal year of a Julian date (`2000.0` = 2000 January 1.0), as used by the ΔT polynomials.
pub fn decimal_year(jd: f64) -> f64 {
    2000.0 + (jd - 2_451_544.5) / 365.2425
}

/// ΔT = TT − UT1 in seconds from the polynomial expressions of Espenak & Meeus (2006),
/// valid −1999 … +3000 (outside, the long-term parabola `−20 + 32·u²` is used).
///
/// For 1972 onwards prefer [`tt_minus_utc`], which is exact for UTC inputs; these polynomials
/// are for historical dates and for UT1-based work.
pub fn delta_t_espenak_meeus(year: f64) -> f64 {
    let y = year;
    let long_term = |y: f64| {
        let u = (y - 1820.0) / 100.0;
        -20.0 + 32.0 * u * u
    };
    let poly = |t: f64, c: &[f64]| c.iter().rev().fold(0.0, |acc, &k| acc * t + k);
    if y < -500.0 {
        long_term(y)
    } else if y < 500.0 {
        poly(y / 100.0, &[10583.6, -1014.41, 33.78311, -5.952053, -0.1798452, 0.022174192, 0.0090316521])
    } else if y < 1600.0 {
        poly((y - 1000.0) / 100.0, &[1574.2, -556.01, 71.23472, 0.319781, -0.8503463, -0.005050998, 0.0083572073])
    } else if y < 1700.0 {
        poly(y - 1600.0, &[120.0, -0.9808, -0.01532, 1.0 / 7129.0])
    } else if y < 1800.0 {
        poly(y - 1700.0, &[8.83, 0.1603, -0.0059285, 0.00013336, -1.0 / 1_174_000.0])
    } else if y < 1860.0 {
        poly(
            y - 1800.0,
            &[13.72, -0.332447, 0.0068612, 0.0041116, -0.00037436, 0.0000121272, -0.0000001699, 0.000000000875],
        )
    } else if y < 1900.0 {
        poly(y - 1860.0, &[7.62, 0.5737, -0.251754, 0.01680668, -0.0004473624, 1.0 / 233_174.0])
    } else if y < 1920.0 {
        poly(y - 1900.0, &[-2.79, 1.494119, -0.0598939, 0.0061966, -0.000197])
    } else if y < 1941.0 {
        poly(y - 1920.0, &[21.20, 0.84493, -0.076100, 0.0020936])
    } else if y < 1961.0 {
        poly(y - 1950.0, &[29.07, 0.407, -1.0 / 233.0, 1.0 / 2547.0])
    } else if y < 1986.0 {
        poly(y - 1975.0, &[45.45, 1.067, -1.0 / 260.0, -1.0 / 718.0])
    } else if y < 2005.0 {
        poly(y - 2000.0, &[63.86, 0.3345, -0.060374, 0.0017275, 0.000651814, 0.00002373599])
    } else if y < 2050.0 {
        poly(y - 2000.0, &[62.92, 0.32217, 0.005589])
    } else if y < 2150.0 {
        long_term(y) - 0.5628 * (2150.0 - y)
    } else {
        long_term(y)
    }
}

/// Greenwich mean sidereal time in degrees `[0, 360)` (IAU 1982 expression, Meeus eq. 12.4).
///
/// `jd_ut` is a UT Julian date (UTC is used as UT1).
pub fn gmst_deg(jd_ut: f64) -> f64 {
    let t = julian_centuries(jd_ut);
    norm_deg(280.460_618_37 + 360.985_647_366_29 * (jd_ut - J2000) + t * t * (0.000_387_933 - t / 38_710_000.0))
}

/// Equation of the equinoxes `Δψ·cos ε` in degrees (Meeus ch. 12), for a UTC Julian date.
pub fn equation_of_equinoxes_deg(jd_ut: f64) -> f64 {
    let jde = jd_tt_from_utc(jd_ut);
    let n = nutation(jde);
    n.dpsi_deg * cos_d(mean_obliquity_deg(jde) + n.deps_deg)
}

/// Greenwich apparent sidereal time in degrees `[0, 360)` (Meeus ch. 12): GMST corrected for
/// nutation in right ascension.
pub fn gast_deg(jd_ut: f64) -> f64 {
    norm_deg(gmst_deg(jd_ut) + equation_of_equinoxes_deg(jd_ut))
}

/// Local apparent sidereal time in degrees `[0, 360)` for an **east-positive** longitude.
pub fn local_sidereal_time_deg(jd_ut: f64, lon_east_deg: f64) -> f64 {
    norm_deg(gast_deg(jd_ut) + lon_east_deg)
}

/// Local mean sidereal time in degrees `[0, 360)` for an east-positive longitude.
pub fn local_mean_sidereal_time_deg(jd_ut: f64, lon_east_deg: f64) -> f64 {
    norm_deg(gmst_deg(jd_ut) + lon_east_deg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meeus_example_7a_7b_7c() {
        // 7.a: 1957 October 4.81 (Sputnik 1) -> JD 2436116.31.
        assert!((julian_day(1957, 10, 4.81) - 2_436_116.31).abs() < 1e-9);
        // 7.b: 333 January 27.5 (Julian calendar) -> JD 1842713.0.
        assert!((julian_day(333, 1, 27.5) - 1_842_713.0).abs() < 1e-9);
        // Table on p. 62.
        assert_eq!(julian_day(2000, 1, 1.5), J2000);
        assert_eq!(julian_day(1987, 6, 19.5), 2_446_966.0);
        assert_eq!(julian_day(1600, 12, 31.0), 2_305_812.5);
        assert_eq!(julian_day(-1000, 7, 12.5), 1_356_001.0);
        assert_eq!(julian_day(-4712, 1, 1.5), 0.0);
        // 7.c: JD 2436116.31 -> 1957 October 4.81.
        let c = calendar_from_jd(2_436_116.31);
        assert_eq!((c.year, c.month), (1957, 10));
        assert!((c.day - 4.81).abs() < 1e-6);
        // Julian-calendar dates round-trip: 1842713.0 -> 333 January 27.5.
        let c = calendar_from_jd(1_842_713.0);
        assert_eq!((c.year, c.month), (333, 1));
        assert!((c.day - 27.5).abs() < 1e-9);
    }

    #[test]
    fn timestamp_round_trip() {
        let ts: jiff::Timestamp = "2026-12-10T21:35:12.345Z".parse().unwrap();
        let jd = jd_from_timestamp(ts);
        assert!((jd - jd_from_utc(2026, 12, 10, 21, 35, 12.345)).abs() < 1e-9);
        assert_eq!(timestamp_from_jd(jd), ts);
        assert_eq!(jd_from_timestamp(jiff::Timestamp::UNIX_EPOCH), UNIX_EPOCH_JD);
        let date = jiff::civil::date(2026, 12, 10);
        assert_eq!(jd_from_date(date), 2_461_384.5);
    }

    #[test]
    fn tt_minus_utc_values() {
        // Meeus Example 15.a uses ΔT = 56 s for 1988 March 20 (TAI−UTC = 24 s).
        assert!((tt_minus_utc(julian_day(1988, 3, 20.0)) - 56.184).abs() < 1e-9);
        assert_eq!(tt_minus_utc(julian_day(2016, 12, 31.9)), 32.184 + 36.0);
        assert_eq!(tt_minus_utc(julian_day(2017, 1, 1.0)), 32.184 + 37.0);
        assert_eq!(tt_minus_utc(julian_day(2026, 12, 10.0)), 69.184);
        assert_eq!(tai_minus_utc(julian_day(1971, 12, 31.0)), None);
    }

    #[test]
    fn espenak_meeus_delta_t() {
        // Published table values (Espenak & Meeus 2006): 1900 ≈ −2.8 s, 1950 ≈ 29.1 s,
        // 2000 ≈ 63.8 s; Meeus Example 10.a gives ΔT ≈ 48 s for 1977 February.
        assert!((delta_t_espenak_meeus(1900.0) + 2.79).abs() < 0.01);
        assert!((delta_t_espenak_meeus(1950.0) - 29.07).abs() < 0.01);
        assert!((delta_t_espenak_meeus(2000.0) - 63.86).abs() < 0.01);
        assert!((delta_t_espenak_meeus(1977.13) - 47.6).abs() < 1.0);
        // Continuity at the 2005 boundary (both pieces give ≈ 64.7 s).
        assert!((delta_t_espenak_meeus(2004.9999) - delta_t_espenak_meeus(2005.0)).abs() < 0.2);
        // Pre-1972 UTC uses the polynomial.
        assert!((tt_minus_utc(julian_day(1950, 1, 1.0)) - 29.07).abs() < 0.05);
    }

    #[test]
    fn meeus_example_12a_12b() {
        // 12.a: 1987 April 10, 0h UT: mean 13h10m46.3668s, apparent 13h10m46.1351s.
        let jd = 2_446_895.5;
        let mean_s = gmst_deg(jd) / 15.0 * 3600.0;
        assert!((mean_s - (13.0 * 3600.0 + 10.0 * 60.0 + 46.3668)).abs() < 1e-3, "{mean_s}");
        let app_s = gast_deg(jd) / 15.0 * 3600.0;
        // The book quotes 0.0001 s; our truncated nutation series is good to ~0.001 s here.
        assert!((app_s - (13.0 * 3600.0 + 10.0 * 60.0 + 46.1351)).abs() < 2e-3, "{app_s}");
        // 12.b: 1987 April 10, 19h21m00s UT: 128.7378734° = 8h34m57.0896s.
        let jd = jd_from_utc(1987, 4, 10, 19, 21, 0.0);
        assert!((gmst_deg(jd) - 128.737_873_4).abs() < 1e-6, "{}", gmst_deg(jd));
        // Local sidereal time with an east longitude.
        assert!((local_mean_sidereal_time_deg(jd, -77.0) - (128.737_873_4 - 77.0)).abs() < 1e-6);
    }
}
