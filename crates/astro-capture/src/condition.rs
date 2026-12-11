//! Pluggable conditions, triggers and sky information.
//!
//! * [`Condition`]: a predicate over the sequencer's situation (frame counts, time, target
//!   altitude, Sun altitude). Used for preconditions and target-loop ends. Built from
//!   [`ConditionSpec`]s by a [`ConditionRegistry`], where plugins can register more kinds.
//! * [`Trigger`]: runs after every light frame of a target block and may ask the sequencer
//!   to act (dither, pause). The built-in [`DitherEveryN`] implements the dither policy.
//! * [`SkyProvider`]: altitudes for conditions. `astro-sky` will provide accurate ephemerides;
//!   this crate ships [`SiteSky`] (simple geometric model, good to a fraction of a degree),
//!   [`FixedSky`] (settable values for tests) and [`NoSky`].

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jiff::Timestamp;

use crate::sequence::{ConditionSpec, DitherSpec};

// ------------------------------------------------------------------ sky

/// Source of altitudes for conditions. Implementations must be cheap (called before frames).
pub trait SkyProvider: Send + Sync {
    /// Altitude (degrees, refraction ignored) of J2000 `ra_deg`/`dec_deg` at `at`;
    /// `None` when unknown (no site configured).
    fn altitude_deg(&self, ra_deg: f64, dec_deg: f64, at: Timestamp) -> Option<f64>;
    /// Altitude of the Sun's centre (degrees) at `at`.
    fn sun_altitude_deg(&self, at: Timestamp) -> Option<f64>;
}

/// Knows nothing: altitude conditions evaluate to "unknown".
#[derive(Clone, Copy, Debug, Default)]
pub struct NoSky;

impl SkyProvider for NoSky {
    fn altitude_deg(&self, _: f64, _: f64, _: Timestamp) -> Option<f64> {
        None
    }
    fn sun_altitude_deg(&self, _: Timestamp) -> Option<f64> {
        None
    }
}

/// Fixed, settable altitudes (for tests and demos).
#[derive(Debug, Default)]
pub struct FixedSky {
    target: Mutex<Option<f64>>,
    sun: Mutex<Option<f64>>,
}

impl FixedSky {
    pub fn new(target_alt_deg: Option<f64>, sun_alt_deg: Option<f64>) -> Self {
        Self { target: Mutex::new(target_alt_deg), sun: Mutex::new(sun_alt_deg) }
    }
    pub fn set_target_altitude(&self, deg: Option<f64>) {
        *self.target.lock().unwrap_or_else(|e| e.into_inner()) = deg;
    }
    pub fn set_sun_altitude(&self, deg: Option<f64>) {
        *self.sun.lock().unwrap_or_else(|e| e.into_inner()) = deg;
    }
}

impl SkyProvider for FixedSky {
    fn altitude_deg(&self, _: f64, _: f64, _: Timestamp) -> Option<f64> {
        *self.target.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn sun_altitude_deg(&self, _: Timestamp) -> Option<f64> {
        *self.sun.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Simple geometric sky for a site: GMST (Meeus, *Astronomical Algorithms* eq. 12.4) and the
/// low-precision Sun of the *Astronomical Almanac* (≈0.01°). No precession, nutation or
/// refraction, so altitudes are good to a few tenths of a degree — enough for limits and
/// twilight, not for pointing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SiteSky {
    pub lat_deg: f64,
    /// East positive.
    pub lon_deg: f64,
}

/// Julian Date of a timestamp.
pub fn julian_date(t: Timestamp) -> f64 {
    t.as_millisecond() as f64 / 86_400_000.0 + 2_440_587.5
}

impl SiteSky {
    /// Local sidereal time in degrees.
    pub fn local_sidereal_deg(&self, at: Timestamp) -> f64 {
        let d = julian_date(at) - 2_451_545.0;
        let tc = d / 36_525.0;
        let gmst = 280.460_618_37 + 360.985_647_366_29 * d + 0.000_387_933 * tc * tc - tc * tc * tc / 38_710_000.0;
        (gmst + self.lon_deg).rem_euclid(360.0)
    }

    fn altitude(&self, ra_deg: f64, dec_deg: f64, at: Timestamp) -> f64 {
        let h = (self.local_sidereal_deg(at) - ra_deg).to_radians();
        let (lat, dec) = (self.lat_deg.to_radians(), dec_deg.to_radians());
        (lat.sin() * dec.sin() + lat.cos() * dec.cos() * h.cos()).clamp(-1.0, 1.0).asin().to_degrees()
    }

    /// Apparent RA/Dec of the Sun (degrees), low precision.
    pub fn sun_ra_dec(at: Timestamp) -> (f64, f64) {
        let n = julian_date(at) - 2_451_545.0;
        let l = (280.460 + 0.985_647_4 * n).rem_euclid(360.0);
        let g = (357.528 + 0.985_600_3 * n).rem_euclid(360.0).to_radians();
        let lambda = (l + 1.915 * g.sin() + 0.020 * (2.0 * g).sin()).to_radians();
        let eps = (23.439 - 0.000_000_4 * n).to_radians();
        let ra = (eps.cos() * lambda.sin()).atan2(lambda.cos()).to_degrees().rem_euclid(360.0);
        let dec = (eps.sin() * lambda.sin()).asin().to_degrees();
        (ra, dec)
    }
}

impl SkyProvider for SiteSky {
    fn altitude_deg(&self, ra_deg: f64, dec_deg: f64, at: Timestamp) -> Option<f64> {
        Some(self.altitude(ra_deg, dec_deg, at))
    }
    fn sun_altitude_deg(&self, at: Timestamp) -> Option<f64> {
        let (ra, dec) = Self::sun_ra_dec(at);
        Some(self.altitude(ra, dec, at))
    }
}

// ------------------------------------------------------------ conditions

/// What a condition can see.
pub struct ConditionContext<'a> {
    pub now: Timestamp,
    pub sky: &'a dyn SkyProvider,
    /// Coordinates of the current (or, for preconditions, the first) target.
    pub target: Option<(f64, f64)>,
    pub block_elapsed: Duration,
    pub frames_accepted: u32,
    pub frames_total: u32,
    /// Mean wall-clock seconds per frame so far in this block (for ETAs).
    pub mean_frame_s: Option<f64>,
}

/// Result of evaluating a condition.
#[derive(Clone, Debug, PartialEq)]
pub enum ConditionStatus {
    Met,
    NotMet,
    /// Cannot be decided (e.g. no site for an altitude); the sequencer logs it and treats a
    /// precondition as met and a loop end as not met.
    Unknown(String),
}

/// A predicate over the sequencer's situation.
pub trait Condition: Send + Sync + fmt::Debug {
    /// Human-readable description ("60 accepted frames", "target below 30°").
    fn describe(&self) -> String;
    fn evaluate(&self, ctx: &ConditionContext<'_>) -> ConditionStatus;
    /// Estimated remaining time until the condition is met, if it can tell.
    fn eta(&self, _ctx: &ConditionContext<'_>) -> Option<Duration> {
        None
    }
    /// Total number of frames this condition stands for, if it is a frame count.
    fn frame_goal(&self) -> Option<u32> {
        None
    }
}

fn met(b: bool) -> ConditionStatus {
    if b { ConditionStatus::Met } else { ConditionStatus::NotMet }
}

/// `n` frames in this block.
#[derive(Clone, Debug)]
pub struct CountCondition {
    pub n: u32,
    pub include_rejected: bool,
}

impl CountCondition {
    fn done(&self, ctx: &ConditionContext<'_>) -> u32 {
        if self.include_rejected { ctx.frames_total } else { ctx.frames_accepted }
    }
}

impl Condition for CountCondition {
    fn describe(&self) -> String {
        if self.include_rejected { format!("{} frames", self.n) } else { format!("{} accepted frames", self.n) }
    }
    fn evaluate(&self, ctx: &ConditionContext<'_>) -> ConditionStatus {
        met(self.done(ctx) >= self.n)
    }
    fn eta(&self, ctx: &ConditionContext<'_>) -> Option<Duration> {
        let left = self.n.saturating_sub(self.done(ctx));
        ctx.mean_frame_s.map(|s| Duration::from_secs_f64(s * f64::from(left)))
    }
    fn frame_goal(&self) -> Option<u32> {
        Some(self.n)
    }
}

/// Seconds since the block started.
#[derive(Clone, Debug)]
pub struct DurationCondition {
    pub seconds: f64,
}

impl Condition for DurationCondition {
    fn describe(&self) -> String {
        format!("{} s elapsed", self.seconds)
    }
    fn evaluate(&self, ctx: &ConditionContext<'_>) -> ConditionStatus {
        met(ctx.block_elapsed.as_secs_f64() >= self.seconds)
    }
    fn eta(&self, ctx: &ConditionContext<'_>) -> Option<Duration> {
        Some(Duration::from_secs_f64((self.seconds - ctx.block_elapsed.as_secs_f64()).max(0.0)))
    }
}

/// At or after a UTC instant.
#[derive(Clone, Debug)]
pub struct TimeCondition {
    pub utc: Timestamp,
}

impl Condition for TimeCondition {
    fn describe(&self) -> String {
        format!("time ≥ {}", self.utc)
    }
    fn evaluate(&self, ctx: &ConditionContext<'_>) -> ConditionStatus {
        met(ctx.now >= self.utc)
    }
    fn eta(&self, ctx: &ConditionContext<'_>) -> Option<Duration> {
        let ms = self.utc.as_millisecond() - ctx.now.as_millisecond();
        Some(Duration::from_millis(ms.max(0) as u64))
    }
}

/// Which body an altitude condition is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Body {
    Target,
    Sun,
}

/// Altitude of the target or the Sun compared to a limit.
#[derive(Clone, Debug)]
pub struct AltitudeCondition {
    pub body: Body,
    pub deg: f64,
    /// `true`: met when above the limit; `false`: met when below.
    pub above: bool,
}

impl Condition for AltitudeCondition {
    fn describe(&self) -> String {
        let who = if self.body == Body::Sun { "Sun" } else { "target" };
        format!("{who} {} {}°", if self.above { "above" } else { "below" }, self.deg)
    }
    fn evaluate(&self, ctx: &ConditionContext<'_>) -> ConditionStatus {
        let alt = match self.body {
            Body::Sun => ctx.sky.sun_altitude_deg(ctx.now),
            Body::Target => match ctx.target {
                Some((ra, dec)) => ctx.sky.altitude_deg(ra, dec, ctx.now),
                None => return ConditionStatus::Unknown("no target coordinates".into()),
            },
        };
        match alt {
            None => ConditionStatus::Unknown("sky provider has no site".into()),
            Some(a) => met(if self.above { a > self.deg } else { a < self.deg }),
        }
    }
}

/// Never met.
#[derive(Clone, Debug)]
pub struct Forever;

impl Condition for Forever {
    fn describe(&self) -> String {
        "forever".into()
    }
    fn evaluate(&self, _: &ConditionContext<'_>) -> ConditionStatus {
        ConditionStatus::NotMet
    }
}

/// Factory for a plugin condition: receives the spec's `params`.
pub type ConditionFactory = Arc<dyn Fn(&serde_json::Value) -> Result<Box<dyn Condition>, String> + Send + Sync>;

/// Builds [`Condition`]s from specs; plugins register `custom` kinds by name.
#[derive(Clone, Default)]
pub struct ConditionRegistry {
    custom: HashMap<String, ConditionFactory>,
}

impl fmt::Debug for ConditionRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConditionRegistry").field("custom", &self.custom.keys().collect::<Vec<_>>()).finish()
    }
}

impl ConditionRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a `{"type": "custom", "name": <name>, "params": …}` condition.
    pub fn register(&mut self, name: impl Into<String>, factory: ConditionFactory) {
        self.custom.insert(name.into(), factory);
    }

    pub fn build(&self, spec: &ConditionSpec) -> Result<Box<dyn Condition>, String> {
        Ok(match spec {
            ConditionSpec::Count { n, include_rejected } => {
                Box::new(CountCondition { n: *n, include_rejected: *include_rejected })
            }
            ConditionSpec::Duration { seconds } => Box::new(DurationCondition { seconds: *seconds }),
            ConditionSpec::AltitudeBelow { deg } => {
                Box::new(AltitudeCondition { body: Body::Target, deg: *deg, above: false })
            }
            ConditionSpec::AltitudeAbove { deg } => {
                Box::new(AltitudeCondition { body: Body::Target, deg: *deg, above: true })
            }
            ConditionSpec::SunBelow { deg } => Box::new(AltitudeCondition { body: Body::Sun, deg: *deg, above: false }),
            ConditionSpec::SunAbove { deg } => Box::new(AltitudeCondition { body: Body::Sun, deg: *deg, above: true }),
            ConditionSpec::Time { utc } => Box::new(TimeCondition { utc: *utc }),
            ConditionSpec::Forever => Box::new(Forever),
            ConditionSpec::Custom { name, params } => {
                let f = self.custom.get(name).ok_or_else(|| format!("unknown custom condition {name:?}"))?;
                f(params)?
            }
        })
    }
}

// -------------------------------------------------------------- triggers

/// What a trigger sees after a frame.
#[derive(Clone, Debug)]
pub struct TriggerContext {
    pub frames_accepted: u32,
    pub frames_total: u32,
    pub last_accepted: bool,
    /// The sequencer is guiding (dithers are possible).
    pub guided: bool,
}

/// What a trigger asks the sequencer to do.
#[derive(Clone, Debug, PartialEq)]
pub enum TriggerAction {
    Dither(DitherSpec),
    Pause { reason: String },
    Log(String),
}

/// Runs after every light frame of a target block (except the last one).
pub trait Trigger: Send + Sync + fmt::Debug {
    fn describe(&self) -> String;
    fn after_frame(&mut self, ctx: &TriggerContext) -> Option<TriggerAction>;
}

/// Dither after every `every_n`-th accepted frame.
#[derive(Clone, Debug)]
pub struct DitherEveryN {
    pub every_n: u32,
    pub spec: DitherSpec,
}

impl Trigger for DitherEveryN {
    fn describe(&self) -> String {
        format!("dither {} px every {} frames", self.spec.amount_px, self.every_n)
    }
    /// Fires whether or not guiding is active; the sequencer skips (and logs) dithers when
    /// unguided.
    fn after_frame(&mut self, ctx: &TriggerContext) -> Option<TriggerAction> {
        let due = ctx.last_accepted && self.every_n > 0 && ctx.frames_accepted.is_multiple_of(self.every_n);
        due.then(|| TriggerAction::Dither(self.spec.clone()))
    }
}

/// Factory for extra triggers attached to every target block.
pub type TriggerFactory = Arc<dyn Fn(&crate::sequence::TargetBlock) -> Option<Box<dyn Trigger>> + Send + Sync>;

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx<'a>(sky: &'a dyn SkyProvider, accepted: u32, total: u32) -> ConditionContext<'a> {
        ConditionContext {
            now: "2026-12-20T03:00:00Z".parse().unwrap(),
            sky,
            target: Some((83.8, -5.4)),
            block_elapsed: Duration::from_secs(100),
            frames_accepted: accepted,
            frames_total: total,
            mean_frame_s: Some(10.0),
        }
    }

    #[test]
    fn builtin_conditions() {
        let reg = ConditionRegistry::new();
        let sky = FixedSky::new(Some(20.0), Some(-30.0));
        let c = reg.build(&ConditionSpec::Count { n: 5, include_rejected: false }).unwrap();
        assert_eq!(c.evaluate(&ctx(&sky, 4, 9)), ConditionStatus::NotMet);
        assert_eq!(c.eta(&ctx(&sky, 4, 9)), Some(Duration::from_secs(10)));
        assert_eq!(c.frame_goal(), Some(5));
        let c = reg.build(&ConditionSpec::Count { n: 5, include_rejected: true }).unwrap();
        assert_eq!(c.evaluate(&ctx(&sky, 4, 9)), ConditionStatus::Met);
        let c = reg.build(&ConditionSpec::Duration { seconds: 60.0 }).unwrap();
        assert_eq!(c.evaluate(&ctx(&sky, 0, 0)), ConditionStatus::Met);
        let c = reg.build(&ConditionSpec::AltitudeBelow { deg: 30.0 }).unwrap();
        assert_eq!(c.evaluate(&ctx(&sky, 0, 0)), ConditionStatus::Met);
        let c = reg.build(&ConditionSpec::SunBelow { deg: -18.0 }).unwrap();
        assert_eq!(c.evaluate(&ctx(&sky, 0, 0)), ConditionStatus::Met);
        let c = reg.build(&ConditionSpec::Time { utc: "2026-12-20T04:00:00Z".parse().unwrap() }).unwrap();
        assert_eq!(c.evaluate(&ctx(&sky, 0, 0)), ConditionStatus::NotMet);
        assert_eq!(c.eta(&ctx(&sky, 0, 0)), Some(Duration::from_secs(3600)));
        assert_eq!(reg.build(&ConditionSpec::Forever).unwrap().evaluate(&ctx(&sky, 0, 0)), ConditionStatus::NotMet);
        let c = reg.build(&ConditionSpec::AltitudeAbove { deg: 10.0 }).unwrap();
        assert!(matches!(c.evaluate(&ctx(&NoSky, 0, 0)), ConditionStatus::Unknown(_)));
    }

    #[derive(Debug)]
    struct Even;
    impl Condition for Even {
        fn describe(&self) -> String {
            "even".into()
        }
        fn evaluate(&self, ctx: &ConditionContext<'_>) -> ConditionStatus {
            met(ctx.frames_total.is_multiple_of(2))
        }
    }

    #[test]
    fn custom_conditions_come_from_the_registry() {
        let mut reg = ConditionRegistry::new();
        let spec = ConditionSpec::Custom { name: "even".into(), params: serde_json::Value::Null };
        assert!(reg.build(&spec).is_err());
        reg.register("even", Arc::new(|_| Ok(Box::new(Even))));
        assert_eq!(reg.build(&spec).unwrap().evaluate(&ctx(&NoSky, 0, 4)), ConditionStatus::Met);
    }

    #[test]
    fn dither_trigger_fires_every_n_accepted() {
        let spec = DitherSpec { amount_px: 3.0, ra_only: None, settle: Default::default() };
        let mut t = DitherEveryN { every_n: 2, spec };
        let fire = |t: &mut DitherEveryN, accepted, last_accepted, guided| {
            t.after_frame(&TriggerContext { frames_accepted: accepted, frames_total: accepted, last_accepted, guided })
                .is_some()
        };
        assert!(!fire(&mut t, 1, true, true));
        assert!(fire(&mut t, 2, true, true));
        assert!(!fire(&mut t, 2, false, true), "a rejected frame does not count");
        assert!(fire(&mut t, 4, true, false), "the sequencer, not the trigger, skips unguided dithers");
    }

    #[test]
    fn site_sky_reference_values() {
        // Polaris stands at about the site latitude.
        let sky = SiteSky { lat_deg: 45.0, lon_deg: -75.0 };
        let t: Timestamp = "2026-12-20T03:00:00Z".parse().unwrap();
        let polaris = sky.altitude_deg(37.95, 89.26, t).unwrap();
        assert!((polaris - 45.0).abs() < 1.0, "{polaris}");
        // GMST at J2000.0 is 280.46°.
        let j2000: Timestamp = "2000-01-01T12:00:00Z".parse().unwrap();
        let lst = SiteSky { lat_deg: 0.0, lon_deg: 0.0 }.local_sidereal_deg(j2000);
        assert!((lst - 280.460_618_37).abs() < 1e-6, "{lst}");
        // June solstice: Sun near +23.44° declination; local noon on the equator → altitude ≈ 66.6°.
        let solstice: Timestamp = "2026-06-21T12:00:00Z".parse().unwrap();
        let (_, dec) = SiteSky::sun_ra_dec(solstice);
        assert!((dec - 23.44).abs() < 0.05, "{dec}");
        let noon = SiteSky { lat_deg: 0.0, lon_deg: 0.0 }.sun_altitude_deg(solstice).unwrap();
        assert!((noon - 66.56).abs() < 1.0, "{noon}");
        // Midnight on the equator: well below the horizon.
        let midnight: Timestamp = "2026-06-21T00:00:00Z".parse().unwrap();
        assert!(SiteSky { lat_deg: 0.0, lon_deg: 0.0 }.sun_altitude_deg(midnight).unwrap() < -60.0);
    }
}
