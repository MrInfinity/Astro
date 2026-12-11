//! Live frame analysis and auto-reject (design §4.2).
//!
//! Every light frame is measured with `astro-stars` (background mesh, detection, PSF moments)
//! and judged against a **rolling baseline**: the median of the last N accepted frames of the
//! same target block. Rules are relative (`HFR > 1.3 × baseline`, `stars < 0.5 × baseline`,
//! background change) plus absolute (eccentricity, minimum star count). Rejected frames are
//! flagged in their sidecar and events; the file is always kept.

use std::collections::VecDeque;

use astro_core::stats::median_in_place;
use astro_core::{CfaPattern, FrameKind, Image, U16_SCALE};
use astro_stars::{DetectOptions, FrameQuality};
use serde::{Deserialize, Serialize};

/// Auto-reject configuration; every rule can be switched off with `null`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RejectRules {
    /// When false, frames are still measured and flagged reasons reported, but all are accepted.
    pub enabled: bool,
    /// Number of recent accepted frames in the rolling baseline.
    pub baseline_frames: usize,
    /// Relative rules apply only once the baseline has this many frames.
    pub min_baseline: usize,
    /// Reject when HFR exceeds this multiple of the baseline HFR (focus drift, dew, seeing).
    pub max_hfr_ratio: Option<f64>,
    /// Reject when the star count falls below this fraction of the baseline (clouds).
    pub min_star_ratio: Option<f64>,
    /// Absolute eccentricity limit (trailing, wind).
    pub max_eccentricity: Option<f64>,
    /// Reject when the sky level (background above the camera pedestal) differs from the
    /// baseline by more than this fraction, either way (clouds, moonrise, headlights).
    pub max_background_change: Option<f64>,
    /// Absolute minimum star count.
    pub min_stars: Option<usize>,
    /// Reject frames during which PHD2 lost the guide star.
    pub reject_on_guide_loss: bool,
}

impl Default for RejectRules {
    fn default() -> Self {
        Self {
            enabled: true,
            baseline_frames: 10,
            min_baseline: 3,
            max_hfr_ratio: Some(1.3),
            min_star_ratio: Some(0.5),
            max_eccentricity: Some(0.6),
            max_background_change: Some(0.5),
            min_stars: None,
            reject_on_guide_loss: true,
        }
    }
}

impl RejectRules {
    pub fn validate(&self) -> Result<(), String> {
        let positive = |name: &str, v: Option<f64>| match v {
            Some(v) if !(v > 0.0 && v.is_finite()) => Err(format!("{name} must be positive")),
            _ => Ok(()),
        };
        positive("max_hfr_ratio", self.max_hfr_ratio)?;
        positive("min_star_ratio", self.min_star_ratio)?;
        positive("max_eccentricity", self.max_eccentricity)?;
        positive("max_background_change", self.max_background_change)?;
        if self.baseline_frames == 0 {
            return Err("baseline_frames must be at least 1".into());
        }
        if self.min_baseline > self.baseline_frames {
            return Err("min_baseline cannot exceed baseline_frames".into());
        }
        Ok(())
    }
}

/// Measurements of one frame.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FrameAnalysis {
    /// Star metrics (light frames only).
    pub quality: Option<FrameQuality>,
    /// Median of the frame in 16-bit ADU (flat exposure check, dark sanity).
    pub median_adu: f64,
    /// Sky level above the camera pedestal, in 16-bit ADU (light frames only).
    pub sky_adu: Option<f64>,
    /// Wall-clock analysis time.
    pub elapsed_ms: f64,
}

/// Measure a frame: star detection for lights, plain statistics for calibration frames.
/// `pedestal` is the camera black level in normalized units (subtracted for `sky_adu`).
pub fn analyze_frame(
    image: &Image,
    cfa: Option<CfaPattern>,
    kind: FrameKind,
    pedestal: f64,
    opts: &DetectOptions,
) -> FrameAnalysis {
    let start = std::time::Instant::now();
    let scale = f64::from(U16_SCALE);
    let median_adu = sampled_median(image.data()) * scale;
    let (quality, sky_adu) = if kind == FrameKind::Light {
        let d = astro_stars::detect(image, cfa, opts);
        let sky = (d.quality.background - pedestal) * scale;
        let mut q = d.quality;
        if let Some(e) = robust_eccentricity(&d.stars) {
            q.eccentricity = e;
        }
        (Some(q), Some(sky))
    } else {
        (None, None)
    };
    FrameAnalysis { quality, median_adu, sky_adu, elapsed_ms: start.elapsed().as_secs_f64() * 1e3 }
}

/// Stars at or above this SNR measure their shape reliably.
pub const SHAPE_MIN_SNR: f64 = 20.0;

/// Median eccentricity of unsaturated stars with SNR ≥ [`SHAPE_MIN_SNR`], when there are at
/// least three. Second moments of faint stars are noise-dominated and bias eccentricity
/// upwards (a round star at SNR 8 often measures 0.5–0.6), which would make an absolute
/// trailing limit such as 0.6 fire on clean frames.
pub fn robust_eccentricity(stars: &[astro_stars::Star]) -> Option<f64> {
    let v: Vec<f64> = stars.iter().filter(|s| !s.saturated && s.snr >= SHAPE_MIN_SNR).map(|s| s.eccentricity).collect();
    (v.len() >= 3).then(|| median(v))
}

/// Median of at most ~1 M evenly strided samples (exact for small frames).
fn sampled_median(data: &[f32]) -> f64 {
    let step = (data.len() / 1_000_000).max(1);
    let mut v: Vec<f32> = data.iter().step_by(step).copied().filter(|x| x.is_finite()).collect();
    if v.is_empty() { 0.0 } else { f64::from(median_in_place(&mut v)) }
}

/// Why a frame was flagged.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "rule", rename_all = "snake_case")]
pub enum RejectReason {
    NoStars,
    TooFewStars { stars: usize, min: usize },
    HfrHigh { hfr: f64, baseline: f64, limit_ratio: f64 },
    FewStars { stars: usize, baseline: f64, limit_ratio: f64 },
    Elongated { eccentricity: f64, limit: f64 },
    BackgroundJump { sky_adu: f64, baseline_adu: f64, change: f64, limit: f64 },
    GuideStarLost,
}

impl RejectReason {
    /// The reason suggests clouds (star count or background jump).
    pub fn suggests_clouds(&self) -> bool {
        matches!(self, Self::FewStars { .. } | Self::BackgroundJump { .. } | Self::NoStars)
    }
}

impl std::fmt::Display for RejectReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoStars => write!(f, "no stars detected"),
            Self::TooFewStars { stars, min } => write!(f, "{stars} stars < minimum {min}"),
            Self::HfrHigh { hfr, baseline, limit_ratio } => {
                write!(f, "HFR {hfr:.2} px > {limit_ratio} × baseline {baseline:.2} px")
            }
            Self::FewStars { stars, baseline, limit_ratio } => {
                write!(f, "{stars} stars < {limit_ratio} × baseline {baseline:.0}")
            }
            Self::Elongated { eccentricity, limit } => write!(f, "eccentricity {eccentricity:.2} > {limit}"),
            Self::BackgroundJump { sky_adu, baseline_adu, change, limit } => write!(
                f,
                "sky background {sky_adu:.0} ADU vs baseline {baseline_adu:.0} ADU ({:+.0}% > ±{:.0}%)",
                change * 100.0,
                limit * 100.0
            ),
            Self::GuideStarLost => write!(f, "guide star lost during exposure"),
        }
    }
}

/// Outcome of judging one frame.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Verdict {
    pub accepted: bool,
    /// Every rule the frame broke (also filled when rejection is disabled).
    pub reasons: Vec<RejectReason>,
}

impl Verdict {
    pub fn accept() -> Self {
        Self { accepted: true, reasons: Vec::new() }
    }

    /// All reasons joined with `"; "`, or `None` when there are none.
    pub fn reason_text(&self) -> Option<String> {
        (!self.reasons.is_empty()).then(|| self.reasons.iter().map(ToString::to_string).collect::<Vec<_>>().join("; "))
    }
}

/// Median metrics of recent accepted frames.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Baseline {
    pub hfr: f64,
    pub stars: f64,
    pub eccentricity: f64,
    pub sky_adu: f64,
    pub frames: usize,
}

/// Rolling baseline over the last `capacity` accepted frames.
#[derive(Clone, Debug)]
pub struct RollingBaseline {
    capacity: usize,
    entries: VecDeque<Baseline>,
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    let n = v.len();
    if n == 0 {
        f64::NAN
    } else if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    }
}

impl RollingBaseline {
    pub fn new(capacity: usize) -> Self {
        Self { capacity: capacity.max(1), entries: VecDeque::new() }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Add an accepted frame.
    pub fn push(&mut self, q: &FrameQuality, sky_adu: f64) {
        if self.entries.len() == self.capacity {
            self.entries.pop_front();
        }
        self.entries.push_back(Baseline {
            hfr: q.hfr,
            stars: q.stars as f64,
            eccentricity: q.eccentricity,
            sky_adu,
            frames: 1,
        });
    }

    /// Medians of the stored frames, or `None` when empty.
    pub fn current(&self) -> Option<Baseline> {
        if self.entries.is_empty() {
            return None;
        }
        let col = |f: fn(&Baseline) -> f64| median(self.entries.iter().map(f).collect());
        Some(Baseline {
            hfr: col(|b| b.hfr),
            stars: col(|b| b.stars),
            eccentricity: col(|b| b.eccentricity),
            sky_adu: col(|b| b.sky_adu),
            frames: self.entries.len(),
        })
    }
}

/// Judge a light frame. `baseline` is used only when it holds at least `rules.min_baseline` frames.
pub fn judge(
    rules: &RejectRules,
    quality: &FrameQuality,
    sky_adu: f64,
    baseline: Option<&Baseline>,
    guide_star_lost: bool,
) -> Verdict {
    let mut reasons = Vec::new();
    if quality.stars == 0 {
        reasons.push(RejectReason::NoStars);
    }
    if let Some(min) = rules.min_stars
        && quality.stars < min
        && quality.stars > 0
    {
        reasons.push(RejectReason::TooFewStars { stars: quality.stars, min });
    }
    if let Some(limit) = rules.max_eccentricity
        && quality.stars > 0
        && quality.eccentricity > limit
    {
        reasons.push(RejectReason::Elongated { eccentricity: quality.eccentricity, limit });
    }
    if guide_star_lost && rules.reject_on_guide_loss {
        reasons.push(RejectReason::GuideStarLost);
    }
    if let Some(b) = baseline.filter(|b| b.frames >= rules.min_baseline.max(1)) {
        if let Some(ratio) = rules.max_hfr_ratio
            && quality.stars > 0
            && b.hfr > 0.0
            && quality.hfr > ratio * b.hfr
        {
            reasons.push(RejectReason::HfrHigh { hfr: quality.hfr, baseline: b.hfr, limit_ratio: ratio });
        }
        if let Some(ratio) = rules.min_star_ratio
            && quality.stars > 0
            && (quality.stars as f64) < ratio * b.stars
        {
            reasons.push(RejectReason::FewStars { stars: quality.stars, baseline: b.stars, limit_ratio: ratio });
        }
        if let Some(limit) = rules.max_background_change
            && b.sky_adu.abs() > 1e-9
        {
            let change = (sky_adu - b.sky_adu) / b.sky_adu.abs();
            if change.abs() > limit {
                reasons.push(RejectReason::BackgroundJump { sky_adu, baseline_adu: b.sky_adu, change, limit });
            }
        }
    }
    Verdict { accepted: !rules.enabled || reasons.is_empty(), reasons }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(stars: usize, hfr: f64, ecc: f64) -> FrameQuality {
        FrameQuality { stars, hfr, fwhm: hfr * 2.0, eccentricity: ecc, ..FrameQuality::default() }
    }

    fn baseline_of(frames: &[(usize, f64, f64)]) -> RollingBaseline {
        let mut b = RollingBaseline::new(5);
        for &(s, h, sky) in frames {
            b.push(&q(s, h, 0.2), sky);
        }
        b
    }

    #[test]
    fn baseline_is_rolling_median() {
        let b = baseline_of(&[(100, 2.0, 1000.0), (90, 2.2, 1100.0), (500, 9.0, 1.0), (110, 2.1, 1050.0)]);
        let m = b.current().unwrap();
        assert_eq!((m.frames, m.stars), (4, 105.0));
        assert!((m.hfr - 2.15).abs() < 1e-12);
        let mut b = b;
        for _ in 0..5 {
            b.push(&q(10, 1.0, 0.1), 5.0);
        }
        assert_eq!(b.len(), 5);
        assert_eq!(b.current().unwrap().stars, 10.0);
    }

    #[test]
    fn relative_rules_need_enough_baseline() {
        let rules = RejectRules::default();
        let small = baseline_of(&[(100, 2.0, 1000.0), (100, 2.0, 1000.0)]).current().unwrap();
        assert!(judge(&rules, &q(10, 5.0, 0.2), 100.0, Some(&small), false).accepted);
        let full = baseline_of(&[(100, 2.0, 1000.0); 3]).current().unwrap();
        let v = judge(&rules, &q(10, 5.0, 0.2), 100.0, Some(&full), false);
        assert!(!v.accepted);
        assert!(v.reasons.iter().any(|r| matches!(r, RejectReason::HfrHigh { .. })));
        assert!(v.reasons.iter().any(|r| matches!(r, RejectReason::FewStars { .. })));
        assert!(v.reasons.iter().any(|r| matches!(r, RejectReason::BackgroundJump { .. })));
        assert!(v.reasons.iter().all(|r| !matches!(r, RejectReason::HfrHigh { .. }) || !r.suggests_clouds()));
        assert!(v.reason_text().unwrap().contains("HFR 5.00 px > 1.3 × baseline 2.00 px"));
    }

    #[test]
    fn good_frame_is_accepted_and_absolute_rules_apply_without_baseline() {
        let rules = RejectRules::default();
        let full = baseline_of(&[(100, 2.0, 1000.0); 5]).current().unwrap();
        assert_eq!(judge(&rules, &q(95, 2.1, 0.3), 1050.0, Some(&full), false), Verdict::accept());
        let v = judge(&rules, &q(95, 2.1, 0.75), 1050.0, None, true);
        assert_eq!(v.reasons.len(), 2, "{v:?}");
        assert!(!judge(&rules, &q(0, 0.0, 0.0), 0.0, None, false).accepted);
    }

    #[test]
    fn disabled_rules_flag_but_accept() {
        let rules = RejectRules { enabled: false, ..RejectRules::default() };
        let v = judge(&rules, &q(5, 2.0, 0.9), 0.0, None, false);
        assert!(v.accepted && !v.reasons.is_empty());
    }

    #[test]
    fn rule_validation() {
        assert!(RejectRules::default().validate().is_ok());
        assert!(RejectRules { max_hfr_ratio: Some(0.0), ..RejectRules::default() }.validate().is_err());
        assert!(RejectRules { min_baseline: 20, ..RejectRules::default() }.validate().is_err());
    }

    #[test]
    fn analysis_of_calibration_frame_is_statistics_only() {
        let img = Image::from_planar(4, 4, 1, vec![1000.0 / U16_SCALE; 16]).unwrap();
        let a = analyze_frame(&img, None, FrameKind::Dark, 0.0, &DetectOptions::default());
        assert!(a.quality.is_none() && a.sky_adu.is_none());
        assert!((a.median_adu - 1000.0).abs() < 0.01);
    }
}
