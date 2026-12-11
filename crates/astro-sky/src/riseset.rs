//! Rising, transit and setting; twilight.
//!
//! Two methods are provided:
//!
//! * [`rise_transit_set_meeus`]: the classical interpolation method of Meeus ch. 15, from three
//!   apparent positions at 0h TT on consecutive days. Kept for fidelity with the book.
//! * [`rise_transit_set`] and [`night_twilight`]: altitude-crossing search with exact positions
//!   at every step (bracketing on a 10-minute grid, then bisection to < 0.1 s). This is robust
//!   for the fast-moving Moon, for events near midnight and for high-latitude cases, and is
//!   what the visibility module uses.
//!
//! Altitudes compared against the standard altitudes h₀ below are **geometric** (airless,
//! geocentric) altitudes of the body's centre, as in Meeus ch. 15: h₀ absorbs refraction at the
//! horizon (34′), the semidiameter (Sun 16′) and, for the Moon, the parallax.
//! Circumpolar and never-rising cases are reported through [`DiurnalStatus`], never by panicking.

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::coords::{Equatorial, Horizontal, apparent_from_j2000, equatorial_to_horizontal, hour_angle_deg};
use crate::math::{asin_d, cos_d, interpolate3, norm_deg, norm_deg_signed, sin_d};
use crate::moon::moon_position;
use crate::site::Site;
use crate::sun::sun_position;
use crate::time::{
    SECONDS_PER_DAY, gast_deg, jd_from_date, jd_tt_from_utc, local_sidereal_time_deg, timestamp_from_jd, tt_minus_utc,
};

/// Standard altitude for sunrise/sunset: −0°50′ (refraction 34′ + semidiameter 16′).
pub const SUN_STANDARD_ALTITUDE_DEG: f64 = -0.8333;
/// Standard altitude for stars and planets: −0°34′ (refraction only).
pub const STAR_STANDARD_ALTITUDE_DEG: f64 = -0.5667;
/// Mean standard altitude for the Moon, +0.125° (Meeus ch. 15); see [`moon_standard_altitude_deg`].
pub const MOON_MEAN_STANDARD_ALTITUDE_DEG: f64 = 0.125;
/// Sun altitude at the end of civil twilight.
pub const CIVIL_TWILIGHT_DEG: f64 = -6.0;
/// Sun altitude at the end of nautical twilight.
pub const NAUTICAL_TWILIGHT_DEG: f64 = -12.0;
/// Sun altitude at the end of astronomical twilight.
pub const ASTRONOMICAL_TWILIGHT_DEG: f64 = -18.0;

/// Standard altitude of the Moon for a given horizontal parallax: `h₀ = 0.7275·π − 0°34′`
/// (Meeus ch. 15).
pub fn moon_standard_altitude_deg(parallax_deg: f64) -> f64 {
    0.7275 * parallax_deg - 0.5667
}

/// A body whose rising and setting can be computed.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Body {
    /// The Sun (standard altitude −0.8333°).
    Sun,
    /// The Moon (standard altitude from its parallax).
    Moon,
    /// A fixed object given by J2000 coordinates (standard altitude −0.5667°). Precession,
    /// nutation and aberration are applied for the date.
    Fixed {
        /// J2000.0 coordinates.
        j2000: Equatorial,
    },
}

impl Body {
    /// Apparent geocentric equatorial position at a TT Julian date.
    pub fn apparent_equatorial(&self, jd_tt: f64) -> Equatorial {
        match self {
            Body::Sun => sun_position(jd_tt).equatorial,
            Body::Moon => moon_position(jd_tt).equatorial,
            Body::Fixed { j2000 } => apparent_from_j2000(*j2000, jd_tt),
        }
    }

    /// Standard altitude h₀ at a TT Julian date.
    pub fn standard_altitude_deg(&self, jd_tt: f64) -> f64 {
        match self {
            Body::Sun => SUN_STANDARD_ALTITUDE_DEG,
            Body::Moon => moon_standard_altitude_deg(moon_position(jd_tt).parallax_deg),
            Body::Fixed { .. } => STAR_STANDARD_ALTITUDE_DEG,
        }
    }
}

/// Geometric (airless, geocentric) horizontal position of an apparent equatorial position.
pub fn geometric_horizontal(eq: Equatorial, jd_utc: f64, site: &Site) -> Horizontal {
    let lst = local_sidereal_time_deg(jd_utc, site.lon_deg);
    equatorial_to_horizontal(hour_angle_deg(lst, eq.ra_deg), eq.dec_deg, site.lat_deg)
}

/// Whether a body rises and sets on a given day.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiurnalStatus {
    /// The body crosses the standard altitude (it may still lack a rise or set on a particular
    /// day, e.g. the Moon, whose events drift ~50 min per day).
    RisesAndSets,
    /// The body stays above the standard altitude all day.
    Circumpolar,
    /// The body stays below the standard altitude all day.
    NeverRises,
}

/// Rise, transit and set within one day.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RiseTransitSet {
    /// Whether the body rises and sets.
    pub status: DiurnalStatus,
    /// Rising time (first upward crossing of h₀ in the day), if any.
    pub rise: Option<Timestamp>,
    /// Upper transit (meridian crossing), if it happens within the day.
    pub transit: Option<Timestamp>,
    /// Geometric altitude at transit, degrees.
    pub transit_altitude_deg: Option<f64>,
    /// Setting time (first downward crossing of h₀ in the day), if any.
    pub set: Option<Timestamp>,
}

/// A crossing found by [`find_crossings`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Crossing {
    /// UTC Julian date of the crossing.
    pub jd: f64,
    /// `true` when the function goes from negative to non-negative.
    pub rising: bool,
}

/// Find the sign changes of `f` on `[start, end]` (bracketing on a grid of `step` days, then
/// bisection to ~1e-6 day ≈ 0.09 s). Crossings closer together than `step` may be missed, so use
/// a step shorter than the fastest feature (10 minutes is ample for altitude curves).
pub fn find_crossings(f: impl Fn(f64) -> f64, start: f64, end: f64, step: f64) -> Vec<Crossing> {
    let mut out = Vec::new();
    if end <= start || step <= 0.0 {
        return out;
    }
    let n = ((end - start) / step).ceil().max(1.0) as usize;
    let mut t0 = start;
    let mut f0 = f(t0);
    for i in 1..=n {
        let t1 = if i == n { end } else { start + i as f64 * step };
        let f1 = f(t1);
        if (f0 < 0.0) != (f1 < 0.0) {
            let rising = f0 < 0.0;
            let (mut a, mut b) = (t0, t1);
            while b - a > 1e-6 {
                let mid = 0.5 * (a + b);
                if (f(mid) < 0.0) == (f0 < 0.0) { a = mid } else { b = mid }
            }
            out.push(Crossing { jd: 0.5 * (a + b), rising });
        }
        t0 = t1;
        f0 = f1;
    }
    out
}

/// Upper transits of a body (hour angle crossing 0 from east to west) in `[start, end]`.
fn find_transits(body: &Body, site: &Site, start: f64, end: f64) -> Vec<f64> {
    let ha = |jd: f64| {
        let eq = body.apparent_equatorial(jd_tt_from_utc(jd));
        hour_angle_deg(local_sidereal_time_deg(jd, site.lon_deg), eq.ra_deg)
    };
    // The hour angle also jumps from +180 to −180 at lower culmination; keep only the zero
    // crossings (both sides within ±90°).
    let step = 1.0 / 144.0;
    find_crossings(ha, start, end, step)
        .into_iter()
        .filter(|c| c.rising && ha(c.jd - step).abs() < 90.0 && ha(c.jd + step).abs() < 90.0)
        .map(|c| c.jd)
        .collect()
}

/// Geometric altitude of the body minus its standard altitude.
fn altitude_above_standard(body: &Body, site: &Site, jd_utc: f64) -> f64 {
    let jd_tt = jd_tt_from_utc(jd_utc);
    let eq = body.apparent_equatorial(jd_tt);
    geometric_horizontal(eq, jd_utc, site).alt_deg - body.standard_altitude_deg(jd_tt)
}

/// Rise, transit and set of `body` during the **UTC** day `date` (0h–24h UTC), by crossing
/// search with exact positions. For a local-night view use [`night_twilight`] and
/// [`crate::visibility`].
pub fn rise_transit_set(body: Body, date: jiff::civil::Date, site: &Site) -> RiseTransitSet {
    let jd0 = jd_from_date(date);
    rise_transit_set_between(body, site, jd0, jd0 + 1.0)
}

/// Rise, transit and set of `body` within an arbitrary UTC Julian-date interval.
pub fn rise_transit_set_between(body: Body, site: &Site, start_jd: f64, end_jd: f64) -> RiseTransitSet {
    let crossings = find_crossings(|jd| altitude_above_standard(&body, site, jd), start_jd, end_jd, 1.0 / 144.0);
    let rise = crossings.iter().find(|c| c.rising).map(|c| timestamp_from_jd(c.jd));
    let set = crossings.iter().find(|c| !c.rising).map(|c| timestamp_from_jd(c.jd));
    let transit_jd = find_transits(&body, site, start_jd, end_jd).first().copied();
    let transit_altitude_deg = transit_jd.map(|jd| {
        let eq = body.apparent_equatorial(jd_tt_from_utc(jd));
        geometric_horizontal(eq, jd, site).alt_deg
    });
    let status = if !crossings.is_empty() {
        DiurnalStatus::RisesAndSets
    } else if altitude_above_standard(&body, site, 0.5 * (start_jd + end_jd)) >= 0.0 {
        DiurnalStatus::Circumpolar
    } else {
        DiurnalStatus::NeverRises
    };
    RiseTransitSet { status, rise, transit: transit_jd.map(timestamp_from_jd), transit_altitude_deg, set }
}

// ---------------------------------------------------------------------------------------------
// Meeus ch. 15 interpolation method
// ---------------------------------------------------------------------------------------------

/// Inputs of the Meeus ch. 15 method.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MeeusRtsInput {
    /// Apparent positions at 0h TT on day D−1, D and D+1.
    pub positions: [Equatorial; 3],
    /// Apparent sidereal time at Greenwich at 0h UT on day D, degrees.
    pub theta0_deg: f64,
    /// ΔT = TT − UT, seconds.
    pub delta_t_s: f64,
    /// Observer latitude, degrees.
    pub lat_deg: f64,
    /// Observer longitude, degrees **east** positive (Meeus uses west positive).
    pub lon_east_deg: f64,
    /// Standard altitude h₀, degrees.
    pub h0_deg: f64,
}

/// Result of the Meeus ch. 15 method: times as fractions of day D (UT); a value slightly outside
/// `[0, 1)` after refinement means the event falls on the adjacent day, as in the book.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MeeusRts {
    /// Rise/set status from the cos H₀ criterion.
    pub status: DiurnalStatus,
    /// Transit m₀.
    pub transit: f64,
    /// Rising m₁ (`None` if circumpolar / never rises).
    pub rise: Option<f64>,
    /// Setting m₂ (`None` if circumpolar / never rises).
    pub set: Option<f64>,
}

/// Rise, transit and set by the interpolation method of Meeus ch. 15 (eqs. 15.1–15.2 and the
/// corrections Δm), iterated to convergence.
pub fn rise_transit_set_meeus(inp: &MeeusRtsInput) -> MeeusRts {
    let [p1, p2, p3] = inp.positions;
    // Unwrap right ascensions around α₂ so the interpolation does not jump at 0h/24h.
    let a2 = p2.ra_deg;
    let a1 = a2 + norm_deg_signed(p1.ra_deg - a2);
    let a3 = a2 + norm_deg_signed(p3.ra_deg - a2);
    let (sp, cp) = (sin_d(inp.lat_deg), cos_d(inp.lat_deg));
    let cos_h0 = (sin_d(inp.h0_deg) - sp * sin_d(p2.dec_deg)) / (cp * cos_d(p2.dec_deg));
    let m0 = norm_deg(a2 - inp.lon_east_deg - inp.theta0_deg) / 360.0;

    let refine = |mut m: f64, event: i8| {
        for _ in 0..20 {
            let theta = inp.theta0_deg + 360.985_647 * m;
            let n = m + inp.delta_t_s / SECONDS_PER_DAY;
            let ra = interpolate3(a1, a2, a3, n);
            let dec = interpolate3(p1.dec_deg, p2.dec_deg, p3.dec_deg, n);
            let h_angle = norm_deg_signed(theta + inp.lon_east_deg - ra);
            let dm = if event == 0 {
                -h_angle / 360.0
            } else {
                let alt = asin_d(sp * sin_d(dec) + cp * cos_d(dec) * cos_d(h_angle));
                (alt - inp.h0_deg) / (360.0 * cos_d(dec) * cp * sin_d(h_angle))
            };
            m += dm;
            if dm.abs() < 1e-8 {
                break;
            }
        }
        m
    };

    let transit = refine(m0, 0);
    if cos_h0 < -1.0 {
        return MeeusRts { status: DiurnalStatus::Circumpolar, transit, rise: None, set: None };
    }
    if cos_h0 > 1.0 {
        return MeeusRts { status: DiurnalStatus::NeverRises, transit, rise: None, set: None };
    }
    let h0 = cos_h0.acos().to_degrees();
    let wrap = |m: f64| m.rem_euclid(1.0);
    let rise = refine(wrap(m0 - h0 / 360.0), -1);
    let set = refine(wrap(m0 + h0 / 360.0), 1);
    MeeusRts { status: DiurnalStatus::RisesAndSets, transit, rise: Some(rise), set: Some(set) }
}

/// Meeus ch. 15 for a body on the **UTC** date `date`: computes Θ₀, ΔT and the three apparent
/// positions, then calls [`rise_transit_set_meeus`]. Returns UTC Julian dates of the events.
pub fn rise_transit_set_meeus_for(body: Body, date: jiff::civil::Date, site: &Site) -> MeeusRts {
    let jd0 = jd_from_date(date);
    let positions = [-1.0, 0.0, 1.0].map(|d| body.apparent_equatorial(jd0 + d));
    let inp = MeeusRtsInput {
        positions,
        theta0_deg: gast_deg(jd0),
        delta_t_s: tt_minus_utc(jd0),
        lat_deg: site.lat_deg,
        lon_east_deg: site.lon_deg,
        h0_deg: body.standard_altitude_deg(jd0),
    };
    let r = rise_transit_set_meeus(&inp);
    MeeusRts { transit: jd0 + r.transit, rise: r.rise.map(|m| jd0 + m), set: r.set.map(|m| jd0 + m), ..r }
}

// ---------------------------------------------------------------------------------------------
// Twilight
// ---------------------------------------------------------------------------------------------

/// The part of a night during which the Sun is below some altitude.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SunBelow {
    /// The Sun goes below the altitude at `start` (dusk) and comes back at `end` (dawn).
    /// In polar regions an end of the interval may be clipped to the night window.
    Interval {
        /// Dusk: the Sun sinks below the altitude.
        start: Timestamp,
        /// Dawn: the Sun rises above the altitude.
        end: Timestamp,
    },
    /// The Sun stays below the altitude for the whole window (polar night).
    AlwaysBelow,
    /// The Sun never gets that low (e.g. no astronomical darkness in summer at 50°N+).
    NeverBelow,
}

impl SunBelow {
    /// `(start, end)` if this is an interval.
    pub fn interval(&self) -> Option<(Timestamp, Timestamp)> {
        match *self {
            SunBelow::Interval { start, end } => Some((start, end)),
            _ => None,
        }
    }

    /// Length in hours (24 for `AlwaysBelow`).
    pub fn hours(&self) -> f64 {
        match *self {
            SunBelow::Interval { start, end } => (end.as_millisecond() - start.as_millisecond()) as f64 / 3.6e6,
            SunBelow::AlwaysBelow => 24.0,
            SunBelow::NeverBelow => 0.0,
        }
    }
}

/// Sunset, twilight and sunrise for one night.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NightTwilight {
    /// The civil date of the evening (at the site).
    pub date: jiff::civil::Date,
    /// Start of the search window: local mean noon of `date`.
    pub window_start: Timestamp,
    /// End of the search window: local mean noon of the next day.
    pub window_end: Timestamp,
    /// Sun below −0.8333°: sunset → sunrise.
    pub sun_down: SunBelow,
    /// Sun below −6°: end/start of civil twilight.
    pub civil: SunBelow,
    /// Sun below −12°: end/start of nautical twilight.
    pub nautical: SunBelow,
    /// Sun below −18°: astronomical darkness.
    pub astronomical: SunBelow,
    /// Moon illumination at local mean midnight.
    pub moon_illuminated_fraction: f64,
}

/// UTC Julian dates of the local-mean-noon window for the evening of `date` at a longitude.
pub fn night_window(date: jiff::civil::Date, lon_east_deg: f64) -> (f64, f64) {
    let noon = jd_from_date(date) + 0.5 - lon_east_deg / 360.0;
    (noon, noon + 1.0)
}

fn sun_below(alt: &impl Fn(f64) -> f64, threshold: f64, start: f64, end: f64, midnight: f64) -> SunBelow {
    let f = |jd: f64| threshold - alt(jd); // ≥ 0 while the Sun is below the threshold
    let crossings = find_crossings(f, start, end, 1.0 / 144.0);
    if crossings.is_empty() {
        return if f(midnight) >= 0.0 { SunBelow::AlwaysBelow } else { SunBelow::NeverBelow };
    }
    // Build the below-threshold intervals and pick the one around midnight (else the longest).
    let mut intervals = Vec::new();
    let mut open = if f(start) >= 0.0 { Some(start) } else { None };
    for c in &crossings {
        match (c.rising, open) {
            (true, None) => open = Some(c.jd),
            (false, Some(s)) => {
                intervals.push((s, c.jd));
                open = None;
            }
            _ => {}
        }
    }
    if let Some(s) = open {
        intervals.push((s, end));
    }
    let best = intervals
        .iter()
        .copied()
        .find(|&(s, e)| s <= midnight && midnight <= e)
        .or_else(|| intervals.iter().copied().max_by(|a, b| (a.1 - a.0).total_cmp(&(b.1 - b.0))));
    match best {
        Some((s, e)) => SunBelow::Interval { start: timestamp_from_jd(s), end: timestamp_from_jd(e) },
        None => SunBelow::NeverBelow,
    }
}

/// Sunset, civil/nautical/astronomical twilight and sunrise for the night starting on the
/// evening of `date` (local civil date at the site), searched from local mean noon to the next
/// local mean noon (longitude-based, so no time-zone database is needed).
pub fn night_twilight(date: jiff::civil::Date, site: &Site) -> NightTwilight {
    let (start, end) = night_window(date, site.lon_deg);
    let midnight = 0.5 * (start + end);
    let alt = |jd: f64| geometric_horizontal(sun_position(jd_tt_from_utc(jd)).equatorial, jd, site).alt_deg;
    NightTwilight {
        date,
        window_start: timestamp_from_jd(start),
        window_end: timestamp_from_jd(end),
        sun_down: sun_below(&alt, SUN_STANDARD_ALTITUDE_DEG, start, end, midnight),
        civil: sun_below(&alt, CIVIL_TWILIGHT_DEG, start, end, midnight),
        nautical: sun_below(&alt, NAUTICAL_TWILIGHT_DEG, start, end, midnight),
        astronomical: sun_below(&alt, ASTRONOMICAL_TWILIGHT_DEG, start, end, midnight),
        moon_illuminated_fraction: crate::moon::moon_phase(jd_tt_from_utc(midnight)).illuminated_fraction,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::jd_from_timestamp;

    fn ts(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    /// |a − b| in minutes.
    fn minutes(a: Timestamp, b: Timestamp) -> f64 {
        (a.as_millisecond() - b.as_millisecond()).abs() as f64 / 60_000.0
    }

    #[test]
    fn meeus_example_15a_venus_boston() {
        // Venus, Boston (φ = 42.3333° N, L = 71.0833° W), 1988 March 20; Θ₀ = 177.74208°,
        // ΔT = 56 s, h₀ = −0.5667°. Book: rising m₁ = 0.51766 (12h25m UT), transit
        // m₀ = 0.81980 (19h41m), setting m₂ = 0.12130 (2h55m).
        let inp = MeeusRtsInput {
            positions: [
                Equatorial::new(40.680_21, 18.047_61),
                Equatorial::new(41.731_29, 18.440_92),
                Equatorial::new(42.782_04, 18.827_42),
            ],
            theta0_deg: 177.742_08,
            delta_t_s: 56.0,
            lat_deg: 42.3333,
            lon_east_deg: -71.0833,
            h0_deg: STAR_STANDARD_ALTITUDE_DEG,
        };
        let r = rise_transit_set_meeus(&inp);
        assert_eq!(r.status, DiurnalStatus::RisesAndSets);
        assert!((r.transit - 0.819_80).abs() < 1e-4, "{r:?}");
        assert!((r.rise.unwrap() - 0.517_66).abs() < 1e-4, "{r:?}");
        assert!((r.set.unwrap() - 0.121_30).abs() < 1e-4, "{r:?}");
        let hm = |m: f64| ((m * 1440.0).round() as i64 / 60, (m * 1440.0).round() as i64 % 60);
        assert_eq!(hm(r.rise.unwrap()), (12, 25));
        assert_eq!(hm(r.transit), (19, 41));
        assert_eq!(hm(r.set.unwrap()), (2, 55));
    }

    #[test]
    fn meeus_circumpolar_and_never_rises() {
        let mk = |dec: f64| MeeusRtsInput {
            positions: [Equatorial::new(10.0, dec); 3],
            theta0_deg: 0.0,
            delta_t_s: 69.0,
            lat_deg: 50.0,
            lon_east_deg: 0.0,
            h0_deg: STAR_STANDARD_ALTITUDE_DEG,
        };
        let r = rise_transit_set_meeus(&mk(80.0));
        assert_eq!((r.status, r.rise, r.set), (DiurnalStatus::Circumpolar, None, None));
        let r = rise_transit_set_meeus(&mk(-60.0));
        assert_eq!(r.status, DiurnalStatus::NeverRises);
    }

    /// USNO reference (aa.usno.navy.mil, API v4.0.1), times rounded to the minute.
    #[test]
    fn sun_and_moon_vs_usno_philadelphia_2026_12_10() {
        let site = Site::new(40.0, -75.0, 0.0);
        let date = jiff::civil::date(2026, 12, 10);
        let sun = rise_transit_set(Body::Sun, date, &site);
        assert_eq!(sun.status, DiurnalStatus::RisesAndSets);
        assert!(minutes(sun.rise.unwrap(), ts("2026-12-10T12:11:00Z")) < 1.0, "{sun:?}");
        assert!(minutes(sun.transit.unwrap(), ts("2026-12-10T16:53:00Z")) < 1.0, "{sun:?}");
        assert!(minutes(sun.set.unwrap(), ts("2026-12-10T21:35:00Z")) < 1.0, "{sun:?}");
        let moon = rise_transit_set(Body::Moon, date, &site);
        assert!(minutes(moon.rise.unwrap(), ts("2026-12-10T13:48:00Z")) < 1.5, "{moon:?}");
        assert!(minutes(moon.transit.unwrap(), ts("2026-12-10T18:15:00Z")) < 1.5, "{moon:?}");
        assert!(minutes(moon.set.unwrap(), ts("2026-12-10T22:45:00Z")) < 1.5, "{moon:?}");
        // Civil twilight from the night view.
        let night = night_twilight(date, &site);
        let (sunset, _) = night.sun_down.interval().unwrap();
        assert!(minutes(sunset, ts("2026-12-10T21:35:00Z")) < 1.0, "{night:?}");
        let (civil_dusk, _) = night.civil.interval().unwrap();
        assert!(minutes(civil_dusk, ts("2026-12-10T22:05:00Z")) < 1.0, "{night:?}");
        // Darkness gets longer with the threshold, and is nested.
        assert!(night.sun_down.hours() > night.civil.hours());
        assert!(night.nautical.hours() > night.astronomical.hours() && night.astronomical.hours() > 10.0);
        assert!(night.moon_illuminated_fraction < 0.05);
    }

    #[test]
    fn sun_and_moon_vs_usno_london_2026_06_21() {
        let site = Site::new(51.5, 0.0, 0.0);
        let date = jiff::civil::date(2026, 6, 21);
        let sun = rise_transit_set(Body::Sun, date, &site);
        assert!(minutes(sun.rise.unwrap(), ts("2026-06-21T03:43:00Z")) < 1.0, "{sun:?}");
        assert!(minutes(sun.transit.unwrap(), ts("2026-06-21T12:02:00Z")) < 1.0, "{sun:?}");
        assert!(minutes(sun.set.unwrap(), ts("2026-06-21T20:21:00Z")) < 1.0, "{sun:?}");
        let moon = rise_transit_set(Body::Moon, date, &site);
        assert!(minutes(moon.rise.unwrap(), ts("2026-06-21T11:40:00Z")) < 1.5, "{moon:?}");
        assert!(minutes(moon.transit.unwrap(), ts("2026-06-21T17:51:00Z")) < 1.5, "{moon:?}");
        assert!(minutes(moon.set.unwrap(), ts("2026-06-21T23:45:00Z")) < 1.5, "{moon:?}");
        let night = night_twilight(date, &site);
        let (civil_dusk, civil_dawn) = night.civil.interval().unwrap();
        assert!(minutes(civil_dusk, ts("2026-06-21T21:09:00Z")) < 1.0, "{night:?}");
        // USNO gives 02:55 for June 21; June 22 is within a minute of it.
        assert!(minutes(civil_dawn, ts("2026-06-22T02:55:00Z")) < 1.5, "{night:?}");
        // At 51.5° N around the solstice the Sun only reaches about −15°: no astronomical night.
        assert_eq!(night.astronomical, SunBelow::NeverBelow);
        assert!(night.nautical.interval().is_some());
    }

    #[test]
    fn meeus_method_agrees_with_crossing_search() {
        let site = Site::new(40.0, -75.0, 0.0);
        let date = jiff::civil::date(2026, 12, 10);
        let m = rise_transit_set_meeus_for(Body::Sun, date, &site);
        let c = rise_transit_set(Body::Sun, date, &site);
        let d = |jd: f64, t: Timestamp| (jd - jd_from_timestamp(t)).abs() * 1440.0;
        assert!(d(m.rise.unwrap(), c.rise.unwrap()) < 0.2, "{m:?} {c:?}");
        assert!(d(m.set.unwrap(), c.set.unwrap()) < 0.2, "{m:?} {c:?}");
        assert!(d(m.transit, c.transit.unwrap()) < 0.2, "{m:?} {c:?}");
    }

    #[test]
    fn polar_cases_do_not_panic() {
        // Tromsø: midnight Sun in June, polar night in December.
        let site = Site::new(69.65, 18.96, 0.0);
        let summer = rise_transit_set(Body::Sun, jiff::civil::date(2026, 6, 21), &site);
        assert_eq!((summer.status, summer.rise, summer.set), (DiurnalStatus::Circumpolar, None, None));
        assert!(summer.transit.is_some());
        let winter = rise_transit_set(Body::Sun, jiff::civil::date(2026, 12, 21), &site);
        assert_eq!(winter.status, DiurnalStatus::NeverRises);
        let n = night_twilight(jiff::civil::date(2026, 6, 21), &site);
        assert_eq!(n.sun_down, SunBelow::NeverBelow);
        let n = night_twilight(jiff::civil::date(2026, 12, 21), &site);
        assert_eq!(n.sun_down, SunBelow::AlwaysBelow);
        assert!(n.civil.interval().is_some() || n.civil == SunBelow::AlwaysBelow);
        // Polaris never sets at 40° N; Canopus (δ ≈ −52.7°) never rises there.
        let site = Site::new(40.0, -75.0, 0.0);
        let date = jiff::civil::date(2026, 12, 10);
        let polaris = Body::Fixed { j2000: Equatorial::new(37.954_56, 89.264_11) };
        assert_eq!(rise_transit_set(polaris, date, &site).status, DiurnalStatus::Circumpolar);
        let canopus = Body::Fixed { j2000: Equatorial::new(95.987_96, -52.695_66) };
        let r = rise_transit_set(canopus, date, &site);
        assert_eq!(r.status, DiurnalStatus::NeverRises);
        assert!(r.transit_altitude_deg.unwrap() < 0.0);
    }
}
