//! Target visibility over a night: altitude/azimuth curves, transit, darkness, the Moon and
//! "imaging windows" (DESIGN §9). All output structs are serde-serializable for the web UI;
//! timestamps serialize as RFC 3339 UTC strings.
//!
//! Model: the target's J2000 coordinates are turned into the apparent place of date once per
//! night (precession, nutation, aberration — the change over one night is < 0.1″). Target and
//! Moon altitudes are *apparent* (refracted, using the site's atmosphere) because they are
//! compared with what the observer sees: the horizon profile and the minimum altitude. The
//! Moon is topocentric (Meeus ch. 40; parallax up to 1°). Sun altitudes are geometric, the
//! convention for twilight definitions.

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::coords::{
    Equatorial, Horizontal, airmass, angular_separation_deg, apparent_altitude_deg, apparent_from_j2000,
    equatorial_to_horizontal, hour_angle_deg, topocentric_equatorial,
};
use crate::moon::{PhaseName, moon_phase, moon_position};
use crate::riseset::{
    ASTRONOMICAL_TWILIGHT_DEG, Body, CIVIL_TWILIGHT_DEG, NAUTICAL_TWILIGHT_DEG, NightTwilight, SunBelow,
    find_crossings, geometric_horizontal, night_twilight, night_window, rise_transit_set_between,
};
use crate::site::Site;
use crate::sun::sun_position;
use crate::time::{jd_from_timestamp, jd_tt_from_utc, local_sidereal_time_deg, timestamp_from_jd};

/// Apparent (refracted) altitude and azimuth of a J2000 target for a site at an instant.
/// Convenience for sequencer conditions such as "target altitude > 30°".
pub fn target_horizontal(j2000: Equatorial, site: &Site, t: Timestamp) -> Horizontal {
    let jd = jd_from_timestamp(t);
    let app = apparent_from_j2000(j2000, jd_tt_from_utc(jd));
    let mut hz = geometric_horizontal(app, jd, site);
    hz.alt_deg = apparent_altitude_deg(hz.alt_deg, site.atmosphere());
    hz
}

/// Topocentric apparent (refracted) horizontal position of the Moon, its topocentric
/// equatorial position, and its geocentric apparent position.
pub fn moon_horizontal(site: &Site, jd_utc: f64) -> (Horizontal, Equatorial) {
    let pos = moon_position(jd_tt_from_utc(jd_utc));
    let lst = local_sidereal_time_deg(jd_utc, site.lon_deg);
    let ha = hour_angle_deg(lst, pos.equatorial.ra_deg);
    let topo = topocentric_equatorial(pos.equatorial, ha, pos.parallax_deg, site.lat_deg, site.elevation_m);
    let mut hz = equatorial_to_horizontal(hour_angle_deg(lst, topo.ra_deg), topo.dec_deg, site.lat_deg);
    hz.alt_deg = apparent_altitude_deg(hz.alt_deg, site.atmosphere());
    (hz, topo)
}

/// Which twilight limit counts as "dark".
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "sun_alt_deg", rename_all = "snake_case")]
pub enum Darkness {
    /// Sun below −18° (default for deep-sky imaging).
    Astronomical,
    /// Sun below −12° (often acceptable under urban skies or for narrowband).
    Nautical,
    /// Sun below −6°.
    Civil,
    /// Sun below a custom altitude, degrees.
    Custom(f64),
}

impl Darkness {
    /// Sun altitude threshold, degrees.
    pub fn sun_altitude_deg(&self) -> f64 {
        match *self {
            Darkness::Astronomical => ASTRONOMICAL_TWILIGHT_DEG,
            Darkness::Nautical => NAUTICAL_TWILIGHT_DEG,
            Darkness::Civil => CIVIL_TWILIGHT_DEG,
            Darkness::Custom(h) => h,
        }
    }
}

/// Options for [`night_visibility`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VisibilityOptions {
    /// Sampling step of the curves, minutes (default 5).
    pub step_minutes: f64,
    /// Minimum apparent altitude for imaging, degrees, in addition to the horizon profile
    /// (default 30°, roughly airmass 2).
    pub min_altitude_deg: f64,
    /// Darkness definition (default astronomical).
    pub darkness: Darkness,
    /// If set, time when the Moon is above the horizon *and* closer than this to the target is
    /// excluded from the imaging windows (default `None`: the Moon is reported, not enforced).
    pub moon_min_separation_deg: Option<f64>,
}

impl Default for VisibilityOptions {
    fn default() -> Self {
        Self {
            step_minutes: 5.0,
            min_altitude_deg: 30.0,
            darkness: Darkness::Astronomical,
            moon_min_separation_deg: None,
        }
    }
}

/// One point of the night curves.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct VisibilitySample {
    /// Instant (UTC).
    pub time: Timestamp,
    /// Apparent (refracted) altitude of the target, degrees.
    pub alt_deg: f64,
    /// Azimuth of the target, degrees from North through East.
    pub az_deg: f64,
    /// Airmass (`None` below the horizon).
    pub airmass: Option<f64>,
    /// Minimum usable altitude at the target's azimuth: max(horizon profile, min altitude).
    pub limit_alt_deg: f64,
    /// Geometric altitude of the Sun, degrees.
    pub sun_alt_deg: f64,
    /// Sun below the darkness threshold.
    pub dark: bool,
    /// Apparent topocentric altitude of the Moon, degrees.
    pub moon_alt_deg: f64,
    /// Target–Moon separation (topocentric), degrees.
    pub moon_separation_deg: f64,
    /// Dark, target above its limit and (if configured) far enough from the Moon.
    pub imageable: bool,
}

/// Upper transit of the target during the night window.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Transit {
    /// Instant of the meridian crossing.
    pub time: Timestamp,
    /// Apparent altitude at transit, degrees.
    pub alt_deg: f64,
    /// Whether the transit happens while it is dark.
    pub in_darkness: bool,
}

/// A contiguous span of time.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TimeWindow {
    /// Start (UTC).
    pub start: Timestamp,
    /// End (UTC).
    pub end: Timestamp,
    /// Length, hours.
    pub hours: f64,
}

/// A window suitable for imaging the target.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ImagingWindow {
    /// Time span.
    #[serde(flatten)]
    pub window: TimeWindow,
    /// Highest target altitude inside the window, degrees.
    pub max_alt_deg: f64,
    /// Fraction of the window (by samples) with the Moon above the horizon, 0…1.
    pub moon_up_fraction: f64,
    /// Smallest Moon separation inside the window, degrees.
    pub min_moon_separation_deg: f64,
}

/// The Moon over the night.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MoonNight {
    /// Illuminated fraction at local mean midnight.
    pub illuminated_fraction: f64,
    /// Phase name at local mean midnight.
    pub phase: PhaseName,
    /// Moonrise within the noon-to-noon window, if any.
    pub rise: Option<Timestamp>,
    /// Moonset within the noon-to-noon window, if any.
    pub set: Option<Timestamp>,
    /// Hours with the Moon above the horizon while it is dark.
    pub hours_up_in_darkness: f64,
    /// Smallest target–Moon separation over the sampled night, degrees.
    pub min_separation_deg: f64,
    /// Largest target–Moon separation over the sampled night, degrees.
    pub max_separation_deg: f64,
}

/// Everything the planner UI needs for one target on one night.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NightVisibility {
    /// J2000 coordinates of the target.
    pub target_j2000: Equatorial,
    /// Apparent coordinates of date (at local midnight).
    pub target_apparent: Equatorial,
    /// Options used.
    pub options: VisibilityOptions,
    /// Sunset, twilight and sunrise.
    pub twilight: NightTwilight,
    /// Dark interval according to `options.darkness`.
    pub darkness: SunBelow,
    /// Upper transit within the noon-to-noon window (may be in daylight).
    pub transit: Option<Transit>,
    /// Highest apparent altitude reached while dark, degrees (`None` if there is no darkness).
    pub max_alt_in_darkness_deg: Option<f64>,
    /// Hours that are dark with the target above max(horizon profile, min altitude), ignoring
    /// the Moon.
    pub hours_above_limit_in_darkness: f64,
    /// Total hours of the imaging windows.
    pub imaging_hours: f64,
    /// Imaging windows (darkness ∧ altitude ∧ optional Moon constraint), boundaries refined to
    /// about a second.
    pub imaging_windows: Vec<ImagingWindow>,
    /// The Moon over the night.
    pub moon: MoonNight,
    /// Curves sampled every `options.step_minutes` from sunset to sunrise (or across the
    /// noon-to-noon window when the Sun does not set or does not rise).
    pub samples: Vec<VisibilitySample>,
}

/// State of the sky at one instant, shared by sampling and window refinement.
struct Evaluator<'a> {
    site: &'a Site,
    target: Equatorial,
    options: VisibilityOptions,
}

impl Evaluator<'_> {
    fn sample(&self, jd: f64) -> VisibilitySample {
        let site = self.site;
        let atm = site.atmosphere();
        let mut hz = geometric_horizontal(self.target, jd, site);
        hz.alt_deg = apparent_altitude_deg(hz.alt_deg, atm);
        let sun_alt = geometric_horizontal(sun_position(jd_tt_from_utc(jd)).equatorial, jd, site).alt_deg;
        let (moon_hz, moon_topo) = moon_horizontal(site, jd);
        let sep = angular_separation_deg(self.target, moon_topo);
        let limit = site.horizon.min_altitude_deg(hz.az_deg).max(self.options.min_altitude_deg);
        let dark = sun_alt < self.options.darkness.sun_altitude_deg();
        let moon_ok = match self.options.moon_min_separation_deg {
            Some(min_sep) => moon_hz.alt_deg < 0.0 || sep >= min_sep,
            None => true,
        };
        VisibilitySample {
            time: timestamp_from_jd(jd),
            alt_deg: hz.alt_deg,
            az_deg: hz.az_deg,
            airmass: airmass(hz.alt_deg),
            limit_alt_deg: limit,
            sun_alt_deg: sun_alt,
            dark,
            moon_alt_deg: moon_hz.alt_deg,
            moon_separation_deg: sep,
            imageable: dark && hz.alt_deg >= limit && moon_ok,
        }
    }

    /// Maximal runs of `pred` over the samples, with boundaries refined by bisection.
    fn windows(
        &self,
        jds: &[f64],
        samples: &[VisibilitySample],
        pred: impl Fn(&VisibilitySample) -> bool,
    ) -> Vec<(f64, f64)> {
        let refine = |mut lo: f64, mut hi: f64, lo_state: bool| {
            // Invariant: pred(lo) == lo_state, pred(hi) != lo_state.
            while hi - lo > 1e-5 {
                let mid = 0.5 * (lo + hi);
                if pred(&self.sample(mid)) == lo_state { lo = mid } else { hi = mid }
            }
            0.5 * (lo + hi)
        };
        let mut out = Vec::new();
        let mut start: Option<f64> = None;
        for i in 0..samples.len() {
            let on = pred(&samples[i]);
            match (start, on) {
                (None, true) => {
                    start = Some(if i == 0 { jds[0] } else { refine(jds[i - 1], jds[i], false) });
                }
                (Some(s), false) => {
                    out.push((s, refine(jds[i - 1], jds[i], true)));
                    start = None;
                }
                _ => {}
            }
        }
        if let Some(s) = start {
            out.push((s, *jds.last().unwrap_or(&s)));
        }
        out
    }
}

fn window(s: f64, e: f64) -> TimeWindow {
    TimeWindow { start: timestamp_from_jd(s), end: timestamp_from_jd(e), hours: (e - s) * 24.0 }
}

/// Visibility of a target (J2000 coordinates) from `site` during the night that starts on the
/// evening of the local civil date `date`.
pub fn night_visibility(
    target_j2000: Equatorial,
    site: &Site,
    date: jiff::civil::Date,
    options: VisibilityOptions,
) -> NightVisibility {
    let twilight = night_twilight(date, site);
    let (win_start, win_end) = night_window(date, site.lon_deg);
    let midnight = 0.5 * (win_start + win_end);
    let target = apparent_from_j2000(target_j2000, jd_tt_from_utc(midnight));
    let darkness = match options.darkness {
        Darkness::Astronomical => twilight.astronomical,
        Darkness::Nautical => twilight.nautical,
        Darkness::Civil => twilight.civil,
        Darkness::Custom(h) => {
            let alt = |jd: f64| geometric_horizontal(sun_position(jd_tt_from_utc(jd)).equatorial, jd, site).alt_deg;
            let c = find_crossings(|jd| h - alt(jd), win_start, win_end, 1.0 / 144.0);
            match (c.iter().find(|c| c.rising), c.iter().rev().find(|c| !c.rising)) {
                (Some(a), Some(b)) if a.jd < b.jd => {
                    SunBelow::Interval { start: timestamp_from_jd(a.jd), end: timestamp_from_jd(b.jd) }
                }
                _ if alt(midnight) < h => SunBelow::AlwaysBelow,
                _ => SunBelow::NeverBelow,
            }
        }
    };

    // Sampling range: sunset → sunrise when both exist, else the whole window.
    let (s0, s1) = match twilight.sun_down {
        SunBelow::Interval { start, end } => (jd_from_timestamp(start), jd_from_timestamp(end)),
        _ => (win_start, win_end),
    };
    let step = options.step_minutes.max(0.5) / 1440.0;
    let n = ((s1 - s0) / step).ceil().max(1.0) as usize;
    let jds: Vec<f64> = (0..=n).map(|i| if i == n { s1 } else { s0 + i as f64 * step }).collect();
    let eval = Evaluator { site, target, options };
    let samples: Vec<VisibilitySample> = jds.iter().map(|&jd| eval.sample(jd)).collect();

    // Transit (HA = 0) inside the noon-to-noon window.
    let ha = |jd: f64| hour_angle_deg(local_sidereal_time_deg(jd, site.lon_deg), target.ra_deg);
    let transit = find_crossings(ha, win_start, win_end, 1.0 / 144.0)
        .into_iter()
        .find(|c| c.rising && ha(c.jd + 0.01).abs() < 90.0)
        .map(|c| {
            let s = eval.sample(c.jd);
            Transit { time: s.time, alt_deg: s.alt_deg, in_darkness: s.dark }
        });

    let dark_samples = samples.iter().filter(|s| s.dark);
    let max_alt_in_darkness_deg = dark_samples.clone().map(|s| s.alt_deg).reduce(f64::max).map(|m| {
        // The culmination may fall between samples: use the transit altitude if it is dark.
        match transit {
            Some(t) if t.in_darkness => m.max(t.alt_deg),
            _ => m,
        }
    });

    let above = eval.windows(&jds, &samples, |s| s.dark && s.alt_deg >= s.limit_alt_deg);
    let hours_above_limit_in_darkness = above.iter().map(|(s, e)| (e - s) * 24.0).sum();
    let imaging = eval.windows(&jds, &samples, |s| s.imageable);
    let imaging_windows: Vec<ImagingWindow> = imaging
        .iter()
        .map(|&(s, e)| {
            let ts0 = timestamp_from_jd(s);
            let ts1 = timestamp_from_jd(e);
            let inside: Vec<&VisibilitySample> = samples.iter().filter(|x| x.time >= ts0 && x.time <= ts1).collect();
            let edge = [eval.sample(s), eval.sample(e)];
            let all = inside.iter().copied().chain(edge.iter());
            let max_alt = all.clone().map(|x| x.alt_deg).fold(f64::NEG_INFINITY, f64::max);
            let max_alt = match transit {
                Some(t) if t.time >= ts0 && t.time <= ts1 => max_alt.max(t.alt_deg),
                _ => max_alt,
            };
            let min_sep = all.map(|x| x.moon_separation_deg).fold(f64::INFINITY, f64::min);
            let moon_up = if inside.is_empty() {
                f64::from(u8::from(edge[0].moon_alt_deg > 0.0))
            } else {
                inside.iter().filter(|x| x.moon_alt_deg > 0.0).count() as f64 / inside.len() as f64
            };
            ImagingWindow {
                window: window(s, e),
                max_alt_deg: max_alt,
                moon_up_fraction: moon_up,
                min_moon_separation_deg: min_sep,
            }
        })
        .collect();
    let imaging_hours = imaging_windows.iter().map(|w| w.window.hours).sum();

    let moon_events = rise_transit_set_between(Body::Moon, site, win_start, win_end);
    let phase = moon_phase(jd_tt_from_utc(midnight));
    let moon_up_dark = eval.windows(&jds, &samples, |s| s.dark && s.moon_alt_deg > 0.0);
    let seps = samples.iter().map(|s| s.moon_separation_deg);
    let moon = MoonNight {
        illuminated_fraction: phase.illuminated_fraction,
        phase: phase.name,
        rise: moon_events.rise,
        set: moon_events.set,
        hours_up_in_darkness: moon_up_dark.iter().map(|(s, e)| (e - s) * 24.0).sum(),
        min_separation_deg: seps.clone().fold(f64::INFINITY, f64::min),
        max_separation_deg: seps.fold(f64::NEG_INFINITY, f64::max),
    };

    NightVisibility {
        target_j2000,
        target_apparent: target,
        options,
        twilight,
        darkness,
        transit,
        max_alt_in_darkness_deg,
        hours_above_limit_in_darkness,
        imaging_hours,
        imaging_windows,
        moon,
        samples,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::site::HorizonProfile;

    fn m42() -> Equatorial {
        Equatorial::parse("05 35 17.3", "-05 23 28").unwrap()
    }

    #[test]
    fn m42_from_philadelphia_in_december() {
        let site = Site::new(40.0, -75.0, 50.0);
        let date = jiff::civil::date(2026, 12, 10);
        let v = night_visibility(m42(), &site, date, VisibilityOptions::default());
        // Samples span sunset → sunrise every 5 minutes.
        let (sunset, sunrise) = v.twilight.sun_down.interval().unwrap();
        assert_eq!(v.samples.first().unwrap().time, sunset);
        assert_eq!(v.samples.last().unwrap().time, sunrise);
        let night_h = v.twilight.sun_down.hours();
        assert!((v.samples.len() as f64 - (night_h * 12.0).ceil() - 1.0).abs() <= 1.0);
        // Transit: altitude 90 − 40 − 5.39 ≈ 44.6° (+ refraction), around local sidereal
        // midnight; in darkness in December.
        let t = v.transit.unwrap();
        assert!((t.alt_deg - 44.62).abs() < 0.1, "{t:?}");
        assert!(t.in_darkness);
        // Transit when LST = α: check against the sidereal-time function.
        let lst = local_sidereal_time_deg(jd_from_timestamp(t.time), site.lon_deg);
        assert!(crate::math::norm_deg_signed(lst - v.target_apparent.ra_deg).abs() < 1e-3);
        assert!((v.max_alt_in_darkness_deg.unwrap() - t.alt_deg).abs() < 1e-6);
        // One imaging window around the transit, ≈ 5–6 h above 30°.
        assert_eq!(v.imaging_windows.len(), 1, "{:?}", v.imaging_windows);
        let w = v.imaging_windows[0];
        assert!(w.window.start < t.time && t.time < w.window.end);
        assert!((4.5..7.0).contains(&w.window.hours), "{w:?}");
        assert!((v.hours_above_limit_in_darkness - v.imaging_hours).abs() < 1e-9);
        // Window boundaries are where the altitude crosses 30°.
        let edge = target_horizontal(m42(), &site, w.window.start);
        assert!((edge.alt_deg - 30.0).abs() < 0.01, "{edge:?}");
        // Thin crescent Moon two days after new.
        assert!(v.moon.illuminated_fraction < 0.05);
        assert!(v.moon.min_separation_deg > 60.0);
        // Serializes for the UI.
        let json = serde_json::to_string(&v).unwrap();
        assert!(json.contains("\"imaging_windows\":[{\"start\":\""), "{}", &json[..200]);
    }

    #[test]
    fn horizon_profile_and_moon_constraint() {
        let site = Site::new(40.0, -75.0, 50.0);
        let date = jiff::civil::date(2026, 12, 10);
        let base = night_visibility(m42(), &site, date, VisibilityOptions::default());
        // A wall to the south-west cuts the window after transit.
        let walled = site.clone().with_horizon(HorizonProfile::new(vec![(0.0, 0.0), (190.0, 50.0), (350.0, 0.0)]));
        let v = night_visibility(m42(), &walled, date, VisibilityOptions::default());
        assert!(v.imaging_hours < base.imaging_hours - 0.5, "{} vs {}", v.imaging_hours, base.imaging_hours);
        // Near full Moon (2026-12-24) with a 90° separation requirement M42 loses time.
        let full = jiff::civil::date(2026, 12, 23);
        let opts = VisibilityOptions { moon_min_separation_deg: Some(90.0), ..Default::default() };
        let free = night_visibility(m42(), &site, full, VisibilityOptions::default());
        let constrained = night_visibility(m42(), &site, full, opts);
        assert!(free.moon.illuminated_fraction > 0.9);
        assert!(constrained.imaging_hours < free.imaging_hours, "{constrained:?}");
        assert!(
            constrained.imaging_windows.iter().all(|w| w.min_moon_separation_deg >= 89.9 || w.moon_up_fraction < 1.0)
        );
        assert_eq!(constrained.hours_above_limit_in_darkness, free.hours_above_limit_in_darkness);
    }

    #[test]
    fn no_astronomical_darkness_in_june_at_london() {
        let site = Site::new(51.5, 0.0, 0.0);
        let v = night_visibility(m42(), &site, jiff::civil::date(2026, 6, 21), VisibilityOptions::default());
        assert_eq!(v.darkness, SunBelow::NeverBelow);
        assert!(v.imaging_windows.is_empty());
        assert_eq!(v.max_alt_in_darkness_deg, None);
        // With nautical darkness a circumpolar target (Polaris area, δ = 86°) is imageable.
        let opts = VisibilityOptions { darkness: Darkness::Nautical, ..Default::default() };
        let v = night_visibility(Equatorial::new(30.0, 86.0), &site, jiff::civil::date(2026, 6, 21), opts);
        assert_eq!(v.imaging_windows.len(), 1);
        let custom = VisibilityOptions { darkness: Darkness::Custom(-12.0), ..Default::default() };
        let vc = night_visibility(Equatorial::new(30.0, 86.0), &site, jiff::civil::date(2026, 6, 21), custom);
        assert!((vc.imaging_hours - v.imaging_hours).abs() < 1e-3);
    }
}
