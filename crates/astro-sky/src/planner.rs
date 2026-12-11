//! Exposure planning (DESIGN §9): image scale, field of view and the sky-limited sub-exposure.
//!
//! **Sky-limited sub length.** A sub is "sky-limited" when the shot noise of the sky background
//! swamps the read noise. Requiring the sky variance to be `C` times the read-noise variance
//! gives `t = C·RN² / F_sky` (popularized by R. Glover's *Deep Sky CMOS Imaging* presentation,
//! 2019; C ≈ 5–10, default 10 here, which keeps the total noise within `√(1 + 1/C) − 1 ≈ 4.9 %`
//! of the read-noise-free ideal). `F_sky` (e⁻/px/s) is best **measured** from a test frame; otherwise it is estimated
//! from the sky brightness (SQM) and the optics.
//!
//! **SQM estimate.** A surface brightness `S` mag/arcsec² delivers
//! `Φ₀·10^(−0.4·S)` photons s⁻¹ cm⁻² arcsec⁻², with Φ₀ ≈ 8.8·10⁵ photons s⁻¹ cm⁻² for a
//! 0-mag source over the Johnson V band (≈ 1000 photons s⁻¹ cm⁻² Å⁻¹ × 880 Å; Bessell 1979).
//! Per pixel the collected flux is that times the pixel solid angle (`scale²`) and the aperture
//! area `π·D²/4`. Because `scale ∝ p/f` and `D = f/N`, only pixel size and focal ratio remain:
//!
//! `F_sky = Φ₀·10^(−0.4·S) · 206.265²·π·p²/(400·N²) · QE · bandwidth` (p in µm, area in cm²)
//!
//! where `bandwidth` is the effective passband relative to V's 88 nm (≈ 1 for one colour channel
//! of an OSC/DSLR sensor, ≈ 3 for a luminance filter, ≈ 0.08 for a 7 nm Hα filter) and `QE` is
//! the end-to-end efficiency (sensor QE × optics/filter transmission). Expect ±30 %: measure when
//! possible.

use serde::{Deserialize, Serialize};

/// Photon flux of a 0-mag source over the V band, photons s⁻¹ cm⁻² (see module docs).
pub const V_ZERO_POINT_PHOTONS: f64 = 8.8e5;
/// Arcseconds per radian / 1000, so that `206.265 · µm / mm` gives ″/px.
const ARCSEC_PER_RAD_PER_1000: f64 = 206.264_806;

/// Errors from invalid planner inputs.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum PlannerError {
    /// An input that must be positive and finite was not.
    #[error("{0} must be positive and finite")]
    NotPositive(&'static str),
    /// The measured background is not above the bias level.
    #[error("measured background ({background_adu} ADU) is not above the bias ({bias_adu} ADU)")]
    BackgroundBelowBias {
        /// Background level.
        background_adu: f64,
        /// Bias (offset) level.
        bias_adu: f64,
    },
}

fn positive(v: f64, what: &'static str) -> Result<f64, PlannerError> {
    if v.is_finite() && v > 0.0 { Ok(v) } else { Err(PlannerError::NotPositive(what)) }
}

/// Image scale in arcseconds per pixel: `206.265 · pixel_µm / focal_mm`.
pub fn pixel_scale_arcsec(pixel_um: f64, focal_mm: f64) -> f64 {
    ARCSEC_PER_RAD_PER_1000 * pixel_um / focal_mm
}

/// Field of view of a sensor behind a lens/telescope.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct FieldOfView {
    /// Image scale, ″/px (at the centre).
    pub pixel_scale_arcsec: f64,
    /// Width (along the long side in pixels as given), degrees.
    pub width_deg: f64,
    /// Height, degrees.
    pub height_deg: f64,
    /// Diagonal, degrees.
    pub diagonal_deg: f64,
}

/// Field of view for a sensor of `width_px × height_px` pixels of `pixel_um` at `focal_mm`.
/// Angular extents use the exact rectilinear projection `2·atan(size / 2f)`.
pub fn field_of_view(width_px: u32, height_px: u32, pixel_um: f64, focal_mm: f64) -> FieldOfView {
    let extent = |px: f64| 2.0 * (px * pixel_um * 1e-3 / (2.0 * focal_mm)).atan().to_degrees();
    let (w, h) = (f64::from(width_px), f64::from(height_px));
    FieldOfView {
        pixel_scale_arcsec: pixel_scale_arcsec(pixel_um, focal_mm),
        width_deg: extent(w),
        height_deg: extent(h),
        diagonal_deg: extent(w.hypot(h)),
    }
}

/// Approximate zenith sky brightness (mag/arcsec², V) for a Bortle class 1–9: mid-points of the
/// commonly quoted SQM ranges (Bortle 2001 classes as mapped by e.g. the Unihedron/Clear Sky
/// Chart tables). Classes outside 1–9 are clamped.
pub fn sqm_from_bortle(bortle: u8) -> f64 {
    const TABLE: [f64; 9] = [21.85, 21.6, 21.4, 20.85, 19.75, 18.8, 18.25, 17.8, 17.3];
    TABLE[usize::from(bortle.clamp(1, 9)) - 1]
}

/// How the sky background flux is obtained.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SkyBackground {
    /// Measured on a test frame: median background and bias (offset) in ADU, exposure time and
    /// gain in e⁻/ADU at the ISO/gain used.
    Measured {
        /// Median background level of the light frame, ADU.
        background_adu: f64,
        /// Bias / black level, ADU.
        bias_adu: f64,
        /// Exposure time, s.
        exposure_s: f64,
        /// Gain, e⁻/ADU.
        gain_e_per_adu: f64,
    },
    /// Estimated from the sky brightness and the optics (see module docs).
    Sqm {
        /// Sky brightness, mag/arcsec².
        sqm_mag_arcsec2: f64,
        /// Focal ratio N.
        focal_ratio: f64,
        /// Pixel size, µm.
        pixel_um: f64,
        /// End-to-end quantum efficiency, 0…1.
        qe: f64,
        /// Passband relative to the V band (88 nm).
        bandwidth_factor: f64,
    },
}

impl SkyBackground {
    /// Sky flux in e⁻/px/s.
    pub fn flux_e_per_px_s(&self) -> Result<f64, PlannerError> {
        match *self {
            SkyBackground::Measured { background_adu, bias_adu, exposure_s, gain_e_per_adu } => {
                positive(exposure_s, "exposure_s")?;
                positive(gain_e_per_adu, "gain_e_per_adu")?;
                if !background_adu.is_finite() || bias_adu.is_nan() || background_adu <= bias_adu {
                    return Err(PlannerError::BackgroundBelowBias { background_adu, bias_adu });
                }
                Ok((background_adu - bias_adu) * gain_e_per_adu / exposure_s)
            }
            SkyBackground::Sqm { sqm_mag_arcsec2, focal_ratio, pixel_um, qe, bandwidth_factor } => {
                positive(sqm_mag_arcsec2, "sqm_mag_arcsec2")?;
                let n = positive(focal_ratio, "focal_ratio")?;
                let p = positive(pixel_um, "pixel_um")?;
                let qe = positive(qe, "qe")?;
                let bw = positive(bandwidth_factor, "bandwidth_factor")?;
                let per_arcsec2_cm2 = V_ZERO_POINT_PHOTONS * 10f64.powf(-0.4 * sqm_mag_arcsec2);
                let geom = ARCSEC_PER_RAD_PER_1000.powi(2) * std::f64::consts::PI * p * p / (400.0 * n * n);
                Ok(per_arcsec2_cm2 * geom * qe * bw)
            }
        }
    }
}

/// Upper bound on the sub length from tracking.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TrackingLimit {
    /// No tracking constraint.
    None,
    /// Unguided: drift (e.g. periodic error or polar-misalignment Dec drift, see
    /// [`crate::polar`]) of `drift_arcsec_per_s` with at most `max_trail_px` of trailing.
    Unguided {
        /// Drift rate, ″/s.
        drift_arcsec_per_s: f64,
        /// Allowed trailing, pixels (≈ 1 px for round stars).
        max_trail_px: f64,
        /// Image scale, ″/px.
        pixel_scale_arcsec: f64,
    },
    /// Guided: a user-set maximum.
    Guided {
        /// Maximum sub length, s.
        max_exposure_s: f64,
    },
}

impl TrackingLimit {
    /// Maximum exposure in seconds, `None` if unconstrained.
    pub fn max_exposure_s(&self) -> Result<Option<f64>, PlannerError> {
        match *self {
            TrackingLimit::None => Ok(None),
            TrackingLimit::Unguided { drift_arcsec_per_s, max_trail_px, pixel_scale_arcsec } => {
                let trail =
                    positive(max_trail_px, "max_trail_px")? * positive(pixel_scale_arcsec, "pixel_scale_arcsec")?;
                let drift = drift_arcsec_per_s.abs();
                Ok(if drift > 0.0 { Some(trail / drift) } else { None })
            }
            TrackingLimit::Guided { max_exposure_s } => Ok(Some(positive(max_exposure_s, "max_exposure_s")?)),
        }
    }
}

/// Inputs to [`plan_exposure`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ExposureInput {
    /// Sky background.
    pub sky: SkyBackground,
    /// Read noise at the chosen ISO/gain, e⁻ RMS.
    pub read_noise_e: f64,
    /// Swamp factor C (default 10).
    #[serde(default = "default_swamp")]
    pub swamp_factor: f64,
    /// Tracking constraint.
    pub tracking: TrackingLimit,
}

fn default_swamp() -> f64 {
    10.0
}

/// What determined the recommended sub length.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LimitedBy {
    /// The sky-limited criterion.
    SkyNoise,
    /// The tracking limit is shorter than the sky-limited length.
    Tracking,
}

/// Result of [`plan_exposure`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ExposurePlan {
    /// Sky flux, e⁻/px/s.
    pub sky_flux_e_per_px_s: f64,
    /// Sky-limited sub length `C·RN²/F_sky`, s.
    pub sky_limited_s: f64,
    /// Tracking limit, s (`None` if unconstrained).
    pub tracking_limit_s: Option<f64>,
    /// `min(sky-limited, tracking limit)`, s.
    pub recommended_s: f64,
    /// `recommended_s` rounded down to a conventional value (… 30, 45, 60, 90, 120, 180 …), s.
    pub suggested_s: f64,
    /// Which constraint won.
    pub limited_by: LimitedBy,
    /// Sky background collected in one suggested sub, e⁻/px.
    pub sky_e_per_sub: f64,
    /// Noise increase over a read-noise-free sub at the suggested length, percent:
    /// `(√(1 + RN²/(F·t)) − 1)·100`.
    pub read_noise_penalty_pct: f64,
}

const NICE_EXPOSURES: [f64; 28] = [
    1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 8.0, 10.0, 15.0, 20.0, 25.0, 30.0, 40.0, 45.0, 60.0, 75.0, 90.0, 120.0, 150.0, 180.0,
    240.0, 300.0, 360.0, 420.0, 480.0, 600.0, 900.0, 1200.0,
];

/// Round an exposure down to a conventional value (values under 1 s are rounded to 0.1 s).
pub fn nice_exposure_s(t: f64) -> f64 {
    if t < 1.0 {
        return ((t * 10.0).floor() / 10.0).max(0.1);
    }
    NICE_EXPOSURES.iter().copied().take_while(|&n| n <= t).last().unwrap_or(1.0)
}

/// Plan the sub-exposure length (DESIGN §9).
pub fn plan_exposure(input: &ExposureInput) -> Result<ExposurePlan, PlannerError> {
    let flux = input.sky.flux_e_per_px_s()?;
    let rn = positive(input.read_noise_e, "read_noise_e")?;
    let c = positive(input.swamp_factor, "swamp_factor")?;
    let sky_limited = c * rn * rn / flux;
    let tracking = input.tracking.max_exposure_s()?;
    let (recommended, limited_by) = match tracking {
        Some(t) if t < sky_limited => (t, LimitedBy::Tracking),
        _ => (sky_limited, LimitedBy::SkyNoise),
    };
    let suggested = nice_exposure_s(recommended);
    let sky_e = flux * suggested;
    Ok(ExposurePlan {
        sky_flux_e_per_px_s: flux,
        sky_limited_s: sky_limited,
        tracking_limit_s: tracking,
        recommended_s: recommended,
        suggested_s: suggested,
        limited_by,
        sky_e_per_sub: sky_e,
        read_noise_penalty_pct: ((1.0 + rn * rn / sky_e).sqrt() - 1.0) * 100.0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn d5600_on_redcat51() {
        // Nikon D5600: 6000×4000, 3.89 µm; RedCat 51: 250 mm f/4.9.
        let fov = field_of_view(6000, 4000, 3.89, 250.0);
        assert!((fov.pixel_scale_arcsec - 3.21).abs() < 0.005, "{fov:?}");
        assert!((fov.width_deg - 5.35).abs() < 0.01, "{fov:?}");
        assert!((fov.height_deg - 3.57).abs() < 0.01, "{fov:?}");
        assert!((fov.diagonal_deg - 6.43).abs() < 0.01, "{fov:?}");
        assert!((pixel_scale_arcsec(3.89, 250.0) - 3.209_48).abs() < 1e-5);
    }

    #[test]
    fn measured_sky_flux_and_sky_limit() {
        // 1500 ADU background over a 600 ADU bias in 60 s at 0.5 e⁻/ADU -> 7.5 e⁻/px/s.
        let sky =
            SkyBackground::Measured { background_adu: 1500.0, bias_adu: 600.0, exposure_s: 60.0, gain_e_per_adu: 0.5 };
        assert!((sky.flux_e_per_px_s().unwrap() - 7.5).abs() < 1e-12);
        let plan =
            plan_exposure(&ExposureInput { sky, read_noise_e: 3.0, swamp_factor: 10.0, tracking: TrackingLimit::None })
                .unwrap();
        assert!((plan.sky_limited_s - 12.0).abs() < 1e-12);
        assert_eq!(plan.suggested_s, 10.0);
        assert_eq!(plan.limited_by, LimitedBy::SkyNoise);
        // At exactly t = C·RN²/F the penalty is √(1 + 1/C) − 1 ≈ 4.88 %.
        let exact = plan_exposure(&ExposureInput {
            sky: SkyBackground::Measured {
                background_adu: 1000.0,
                bias_adu: 0.0,
                exposure_s: 100.0,
                gain_e_per_adu: 1.0,
            },
            read_noise_e: 1.0,
            swamp_factor: 10.0,
            tracking: TrackingLimit::None,
        })
        .unwrap();
        assert_eq!((exact.sky_limited_s, exact.suggested_s), (1.0, 1.0));
        assert!((exact.read_noise_penalty_pct - 4.880_9).abs() < 1e-3);
        let bad =
            SkyBackground::Measured { background_adu: 500.0, bias_adu: 600.0, exposure_s: 60.0, gain_e_per_adu: 0.5 };
        assert!(matches!(bad.flux_e_per_px_s(), Err(PlannerError::BackgroundBelowBias { .. })));
    }

    #[test]
    fn sqm_estimate_scaling() {
        let sky = |sqm: f64, n: f64, p: f64| {
            SkyBackground::Sqm { sqm_mag_arcsec2: sqm, focal_ratio: n, pixel_um: p, qe: 0.5, bandwidth_factor: 1.0 }
                .flux_e_per_px_s()
                .unwrap()
        };
        // Bortle 8 (SQM ≈ 17.8) at f/4.9 with 3.89 µm pixels: several e⁻/px/s.
        let city = sky(sqm_from_bortle(8), 4.9, 3.89);
        assert!((5.0..10.0).contains(&city), "{city}");
        // Hand calculation: 8.8e5·10^(−7.12)·206.265²·π·3.89²/(400·4.9²)·0.5.
        let expected = 8.8e5 * 10f64.powf(-7.12) * 206.264_806f64.powi(2) * std::f64::consts::PI * 3.89 * 3.89
            / (400.0 * 4.9 * 4.9)
            * 0.5;
        assert!((city - expected).abs() < 1e-9);
        // 2.5 mag darker sky = 10× less flux; f/2.45 = 4× more; 2× pixel = 4× more.
        assert!((sky(20.3, 4.9, 3.89) / city - 0.1).abs() < 1e-9);
        assert!((sky(17.8, 2.45, 3.89) / city - 4.0).abs() < 1e-9);
        assert!((sky(17.8, 4.9, 7.78) / city - 4.0).abs() < 1e-9);
        assert!(matches!(
            SkyBackground::Sqm {
                sqm_mag_arcsec2: 18.0,
                focal_ratio: 0.0,
                pixel_um: 3.89,
                qe: 0.5,
                bandwidth_factor: 1.0
            }
            .flux_e_per_px_s(),
            Err(PlannerError::NotPositive("focal_ratio"))
        ));
    }

    #[test]
    fn tracking_caps_the_sub() {
        // Dark site: sky-limited sub is long; unguided drift of 0.05″/s at 3.21″/px with 1 px
        // of allowed trailing caps it at ≈ 64 s.
        let sky = SkyBackground::Sqm {
            sqm_mag_arcsec2: 21.5,
            focal_ratio: 4.9,
            pixel_um: 3.89,
            qe: 0.5,
            bandwidth_factor: 1.0,
        };
        let tracking =
            TrackingLimit::Unguided { drift_arcsec_per_s: 0.05, max_trail_px: 1.0, pixel_scale_arcsec: 3.21 };
        let plan = plan_exposure(&ExposureInput { sky, read_noise_e: 3.0, swamp_factor: 10.0, tracking }).unwrap();
        assert!(plan.sky_limited_s > 200.0, "{plan:?}");
        assert!((plan.tracking_limit_s.unwrap() - 64.2).abs() < 1e-9);
        assert_eq!(plan.limited_by, LimitedBy::Tracking);
        assert_eq!(plan.suggested_s, 60.0);
        assert!(plan.read_noise_penalty_pct > 5.0);
        let guided = TrackingLimit::Guided { max_exposure_s: 300.0 };
        let plan =
            plan_exposure(&ExposureInput { sky, read_noise_e: 3.0, swamp_factor: 10.0, tracking: guided }).unwrap();
        assert_eq!(plan.limited_by, LimitedBy::Tracking);
        assert_eq!(plan.suggested_s, 300.0);
        // JSON shape for the UI.
        let json =
            serde_json::to_string(&ExposureInput { sky, read_noise_e: 3.0, swamp_factor: 10.0, tracking }).unwrap();
        assert!(json.contains("\"kind\":\"sqm\"") && json.contains("\"kind\":\"unguided\""), "{json}");
    }

    #[test]
    fn nice_values() {
        assert_eq!(nice_exposure_s(0.47), 0.4);
        assert_eq!(nice_exposure_s(0.01), 0.1);
        assert_eq!(nice_exposure_s(59.9), 45.0);
        assert_eq!(nice_exposure_s(60.0), 60.0);
        assert_eq!(nice_exposure_s(1e6), 1200.0);
    }
}
