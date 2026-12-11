//! Deterministic synthetic frames: star field + sky + sensor model.
//!
//! Used by unit tests (known ground truth for star metrics and registration) and by the
//! simulated camera. The model is the standard CCD/CMOS signal chain
//! (Janesick, *Photon Transfer*, SPIE 2007):
//!
//! ```text
//! e⁻  = Poisson( QE·(stars + sky)·vignetting + dark·t + hot·t )
//! ADU = round( e⁻/gain + bias + N(0, read_noise/gain) ), clamped to [0, saturation]
//! ```
//!
//! Stars are Gaussian PSFs integrated over each pixel's area (pixel centres are at integer
//! coordinates). Tracking errors and dithers are modelled by averaging the PSF over a
//! pointing `path` sampled during the exposure, which produces trailing when the path moves.

use rayon::prelude::*;

use crate::rng::Rng;
use crate::{CfaPattern, Image, U16_SCALE};

/// One star in sensor pixel coordinates (at zero pointing offset).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SynthStar {
    pub x: f64,
    pub y: f64,
    /// Detected photo-electrons per second before QE and transparency.
    pub flux_e_per_s: f64,
}

/// Parameters for [`random_star_field`].
#[derive(Clone, Debug)]
pub struct StarFieldParams {
    /// Region covered, in pixels; usually larger than the sensor so dithers reveal new stars.
    pub x_range: (f64, f64),
    pub y_range: (f64, f64),
    pub count: usize,
    pub min_flux: f64,
    pub max_flux: f64,
    /// Power-law index of the flux distribution, dN/dF ∝ F^-alpha (alpha ≈ 2 gives many faint stars).
    pub alpha: f64,
    pub seed: u64,
}

impl StarFieldParams {
    /// A field covering `width × height` with a `margin` border.
    pub fn for_sensor(width: usize, height: usize, margin: f64, count: usize, seed: u64) -> Self {
        Self {
            x_range: (-margin, width as f64 + margin),
            y_range: (-margin, height as f64 + margin),
            count,
            min_flux: 20.0,
            max_flux: 200_000.0,
            alpha: 2.0,
            seed,
        }
    }
}

/// Uniformly placed stars with power-law fluxes (inverse-CDF sampling).
pub fn random_star_field(p: &StarFieldParams) -> Vec<SynthStar> {
    let mut rng = Rng::new(p.seed);
    let a1 = 1.0 - p.alpha;
    (0..p.count)
        .map(|_| {
            let u = rng.uniform();
            let flux = if a1.abs() < 1e-9 {
                p.min_flux * (p.max_flux / p.min_flux).powf(u)
            } else {
                (p.min_flux.powf(a1) + u * (p.max_flux.powf(a1) - p.min_flux.powf(a1))).powf(1.0 / a1)
            };
            SynthStar {
                x: rng.range(p.x_range.0, p.x_range.1),
                y: rng.range(p.y_range.0, p.y_range.1),
                flux_e_per_s: flux,
            }
        })
        .collect()
}

/// Sensor characteristics.
#[derive(Clone, Debug)]
pub struct SensorModel {
    pub width: usize,
    pub height: usize,
    pub cfa: Option<CfaPattern>,
    pub gain_e_per_adu: f64,
    pub read_noise_e: f64,
    pub bias_adu: f64,
    pub saturation_adu: f64,
    pub dark_current_e_per_s: f64,
    pub hot_pixel_fraction: f64,
    pub hot_pixel_e_per_s: f64,
    /// Relative quantum efficiency of the R, G, B filters (mono sensors use G).
    pub channel_qe: [f64; 3],
    /// Seed for fixed defects (hot pixels), independent of the per-exposure seed.
    pub defect_seed: u64,
}

impl SensorModel {
    /// Representative values for an unmodified 14-bit APS-C DSLR around ISO 800.
    /// These are plausible, not measured: replace with a photon-transfer measurement of a real camera.
    pub fn dslr_like(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            cfa: Some(CfaPattern::Rggb),
            gain_e_per_adu: 0.45,
            read_noise_e: 2.5,
            bias_adu: 600.0,
            saturation_adu: 16383.0,
            dark_current_e_per_s: 0.05,
            hot_pixel_fraction: 2e-5,
            hot_pixel_e_per_s: 30.0,
            channel_qe: [0.45, 0.6, 0.45],
            defect_seed: 0xD5600,
        }
    }

    /// Indices and rates of hot pixels, sorted by index.
    fn hot_pixels(&self) -> Vec<(usize, f64)> {
        let n = self.width * self.height;
        let count = (n as f64 * self.hot_pixel_fraction).round() as usize;
        let mut rng = Rng::new(self.defect_seed);
        let mut hot: Vec<(usize, f64)> = (0..count)
            .map(|_| ((rng.uniform() * n as f64) as usize, self.hot_pixel_e_per_s * rng.range(0.5, 2.0)))
            .collect();
        hot.sort_by_key(|h| h.0);
        hot
    }
}

/// Sky and optics.
#[derive(Clone, Debug)]
pub struct SkyModel {
    /// Sky background in photo-electrons per pixel per second (before QE).
    pub sky_e_per_s: f64,
    /// Fractional linear gradient across the full width and height (light pollution).
    pub gradient: (f64, f64),
    /// Fractional illumination drop at the corners (quadratic falloff).
    pub vignetting: f64,
    pub psf_fwhm_px: f64,
    /// 1 = clear; clouds reduce stars and sky alike.
    pub transparency: f64,
}

impl Default for SkyModel {
    fn default() -> Self {
        Self { sky_e_per_s: 15.0, gradient: (0.15, 0.05), vignetting: 0.25, psf_fwhm_px: 3.0, transparency: 1.0 }
    }
}

/// What reaches the sensor.
#[derive(Clone, Debug, PartialEq)]
pub enum Illumination {
    /// Stars and sky (light frame).
    Sky,
    /// Shutter closed (dark; with zero exposure, a bias).
    Dark,
    /// Uniform panel, `level_e` photo-electrons per pixel at the optical centre (flat).
    Flat { level_e: f64 },
}

/// One exposure.
#[derive(Clone, Debug)]
pub struct ExposureSpec {
    pub exposure_s: f64,
    /// Pointing offsets (pixels) sampled uniformly over the exposure. Empty means `[(0, 0)]`.
    pub path: Vec<(f64, f64)>,
    pub illumination: Illumination,
    pub seed: u64,
    /// When false, return the expected ADU values without shot/read noise or quantization.
    pub noise: bool,
}

impl ExposureSpec {
    pub fn light(exposure_s: f64, seed: u64) -> Self {
        Self { exposure_s, path: Vec::new(), illumination: Illumination::Sky, seed, noise: true }
    }
}

/// Error function, Abramowitz & Stegun 7.1.26 (|error| < 1.5e-7).
pub fn erf(x: f64) -> f64 {
    let sign = if x < 0.0 { -1.0 } else { 1.0 };
    let x = x.abs();
    let t = 1.0 / (1.0 + 0.327_591_1 * x);
    let poly =
        ((((1.061_405_429 * t - 1.453_152_027) * t + 1.421_413_741) * t - 0.284_496_736) * t + 0.254_829_592) * t;
    sign * (1.0 - poly * (-x * x).exp())
}

/// Fraction of a 1-D Gaussian (σ) falling in the pixel whose centre is `d` from the mean.
fn pixel_fraction(d: f64, sigma: f64) -> f64 {
    let k = 1.0 / (sigma * std::f64::consts::SQRT_2);
    0.5 * (erf((d + 0.5) * k) - erf((d - 0.5) * k))
}

/// FWHM → σ for a Gaussian.
pub fn fwhm_to_sigma(fwhm: f64) -> f64 {
    fwhm / (2.0 * (2.0 * std::f64::consts::LN_2).sqrt())
}

/// Render one frame. Output is a single-channel image (a CFA mosaic when `sensor.cfa` is set)
/// normalized so that 1.0 = 65535 ADU.
pub fn render(sensor: &SensorModel, sky: &SkyModel, stars: &[SynthStar], exp: &ExposureSpec) -> Image {
    let (w, h) = (sensor.width, sensor.height);
    let mut buf = vec![0f32; w * h];

    if exp.illumination == Illumination::Sky {
        add_stars(&mut buf, w, h, sky, stars, exp);
    }

    let hot = sensor.hot_pixels();
    let t = exp.exposure_s;
    buf.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        let mut rng = Rng::with_stream(exp.seed, y as u64);
        let row_start = y * w;
        let first_hot = hot.partition_point(|hp| hp.0 < row_start);
        let mut hot_iter = hot[first_hot..].iter().take_while(|hp| hp.0 < row_start + w).peekable();
        let fy = y as f64 / h as f64 - 0.5;
        for (x, px) in row.iter_mut().enumerate() {
            let fx = x as f64 / w as f64 - 0.5;
            let vignette = 1.0 - sky.vignetting * (fx * fx + fy * fy) / 0.5;
            let photons = match exp.illumination {
                Illumination::Sky => {
                    let sky_e =
                        sky.sky_e_per_s * t * sky.transparency * (1.0 + sky.gradient.0 * fx + sky.gradient.1 * fy);
                    (f64::from(*px) + sky_e) * vignette
                }
                Illumination::Flat { level_e } => level_e * vignette,
                Illumination::Dark => 0.0,
            };
            let qe = match sensor.cfa {
                Some(cfa) => sensor.channel_qe[cfa.channel_at(x, y)],
                None => sensor.channel_qe[1],
            };
            let mut electrons = photons * qe + sensor.dark_current_e_per_s * t;
            while let Some(&&(idx, rate)) = hot_iter.peek() {
                if idx > row_start + x {
                    break;
                }
                if idx == row_start + x {
                    electrons += rate * t;
                }
                hot_iter.next();
            }
            let adu = if exp.noise {
                let e = rng.poisson(electrons);
                (e / sensor.gain_e_per_adu
                    + sensor.bias_adu
                    + rng.gaussian() * sensor.read_noise_e / sensor.gain_e_per_adu)
                    .round()
            } else {
                electrons / sensor.gain_e_per_adu + sensor.bias_adu
            };
            *px = (adu.clamp(0.0, sensor.saturation_adu) / f64::from(U16_SCALE)) as f32;
        }
    });

    Image::from_planar(w, h, 1, buf).expect("buffer sized from dimensions")
}

/// Accumulate star photo-electrons (before QE and vignetting) into `buf`.
fn add_stars(buf: &mut [f32], w: usize, h: usize, sky: &SkyModel, stars: &[SynthStar], exp: &ExposureSpec) {
    let sigma = fwhm_to_sigma(sky.psf_fwhm_px);
    let radius = (4.5 * sigma).ceil() + 1.0;
    let default_path = [(0.0, 0.0)];
    let path: &[(f64, f64)] = if exp.path.is_empty() { &default_path } else { &exp.path };
    let samples = path.len() as f64;
    for star in stars {
        let per_sample = star.flux_e_per_s * exp.exposure_s * sky.transparency / samples;
        for &(dx, dy) in path {
            let (cx, cy) = (star.x + dx, star.y + dy);
            let (x0, x1) = ((cx - radius).floor().max(0.0), (cx + radius).ceil().min(w as f64 - 1.0));
            let (y0, y1) = ((cy - radius).floor().max(0.0), (cy + radius).ceil().min(h as f64 - 1.0));
            if x0 > x1 || y0 > y1 {
                continue;
            }
            let (x0, x1, y0, y1) = (x0 as usize, x1 as usize, y0 as usize, y1 as usize);
            let wx: Vec<f64> = (x0..=x1).map(|x| pixel_fraction(x as f64 - cx, sigma)).collect();
            for y in y0..=y1 {
                let wy = pixel_fraction(y as f64 - cy, sigma) * per_sample;
                let row = &mut buf[y * w + x0..=y * w + x1];
                for (px, fx) in row.iter_mut().zip(&wx) {
                    *px += (wy * fx) as f32;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stats::stats;

    fn quiet_sensor(w: usize, h: usize) -> SensorModel {
        SensorModel {
            cfa: None,
            channel_qe: [1.0; 3],
            hot_pixel_fraction: 0.0,
            dark_current_e_per_s: 0.0,
            gain_e_per_adu: 1.0,
            saturation_adu: 65535.0,
            ..SensorModel::dslr_like(w, h)
        }
    }

    fn flat_sky() -> SkyModel {
        SkyModel { sky_e_per_s: 0.0, gradient: (0.0, 0.0), vignetting: 0.0, psf_fwhm_px: 3.0, transparency: 1.0 }
    }

    #[test]
    fn erf_reference_values() {
        // erf(0.5) = 0.5204998778, erf(1) = 0.8427007929, erf(2) = 0.9953222650
        for (x, v) in [(0.0, 0.0), (0.5, 0.520_499_877_8), (1.0, 0.842_700_792_9), (2.0, 0.995_322_265_0)] {
            assert!((erf(x) - v).abs() < 2e-7);
            assert!((erf(-x) + v).abs() < 2e-7);
        }
    }

    /// Noise-free star: flux is conserved and the centroid/second moment match the input.
    #[test]
    fn star_flux_centroid_and_width() {
        let sensor = quiet_sensor(64, 64);
        let star = SynthStar { x: 31.3, y: 30.7, flux_e_per_s: 1000.0 };
        let exp = ExposureSpec { noise: false, ..ExposureSpec::light(10.0, 1) };
        let img = render(&sensor, &flat_sky(), &[star], &exp);
        let bias = sensor.bias_adu / f64::from(U16_SCALE);
        let (mut sum, mut sx, mut sy) = (0.0, 0.0, 0.0);
        for y in 0..64 {
            for x in 0..64 {
                let v = f64::from(img.get(x, y, 0)) - bias;
                sum += v;
                sx += v * x as f64;
                sy += v * y as f64;
            }
        }
        let (cx, cy) = (sx / sum, sy / sum);
        let mut var = 0.0;
        for y in 0..64 {
            for x in 0..64 {
                let v = f64::from(img.get(x, y, 0)) - bias;
                var += v * ((x as f64 - cx).powi(2) + (y as f64 - cy).powi(2)) / 2.0;
            }
        }
        let var = var / sum;
        let electrons = sum * f64::from(U16_SCALE);
        assert!((electrons - 10_000.0).abs() < 1.0, "flux {electrons}");
        assert!((cx - 31.3).abs() < 1e-3 && (cy - 30.7).abs() < 1e-3, "centroid {cx},{cy}");
        // Pixel integration adds 1/12 px² of variance to the PSF.
        let expected = fwhm_to_sigma(3.0).powi(2) + 1.0 / 12.0;
        assert!((var - expected).abs() < 0.01, "variance {var} vs {expected}");
    }

    #[test]
    fn bias_frame_level_and_noise() {
        let sensor = SensorModel { hot_pixel_fraction: 0.0, ..SensorModel::dslr_like(256, 256) };
        let exp = ExposureSpec { exposure_s: 0.0, illumination: Illumination::Dark, ..ExposureSpec::light(0.0, 5) };
        let s = stats(render(&sensor, &SkyModel::default(), &[], &exp).data());
        let scale = f64::from(U16_SCALE);
        assert!((f64::from(s.median) * scale - 600.0).abs() <= 1.0);
        let expected_sigma = sensor.read_noise_e / sensor.gain_e_per_adu;
        assert!((s.stddev * scale - expected_sigma).abs() / expected_sigma < 0.05, "sigma {}", s.stddev * scale);
    }

    #[test]
    fn deterministic_and_seed_sensitive() {
        let sensor = SensorModel::dslr_like(96, 64);
        let stars = random_star_field(&StarFieldParams::for_sensor(96, 64, 10.0, 30, 3));
        let a = render(&sensor, &SkyModel::default(), &stars, &ExposureSpec::light(30.0, 9));
        let b = render(&sensor, &SkyModel::default(), &stars, &ExposureSpec::light(30.0, 9));
        let c = render(&sensor, &SkyModel::default(), &stars, &ExposureSpec::light(30.0, 10));
        assert_eq!(a, b);
        assert_ne!(a, c);
    }

    #[test]
    fn trailing_spreads_flux_along_path() {
        let sensor = quiet_sensor(80, 40);
        let star = SynthStar { x: 20.0, y: 20.0, flux_e_per_s: 1000.0 };
        let path: Vec<(f64, f64)> = (0..41).map(|i| (i as f64, 0.0)).collect();
        let exp = ExposureSpec { path, noise: false, ..ExposureSpec::light(1.0, 1) };
        let img = render(&sensor, &flat_sky(), &[star], &exp);
        let bias = (sensor.bias_adu / f64::from(U16_SCALE)) as f32;
        // Middle of the trail is lit, far beyond its end is not.
        assert!(img.get(40, 20, 0) - bias > 1e-5);
        assert!((img.get(70, 20, 0) - bias).abs() < 1e-9);
    }

    #[test]
    fn hot_pixels_scale_with_exposure() {
        let sensor = SensorModel { hot_pixel_fraction: 1e-3, ..quiet_sensor(100, 100) };
        let exp = |t| ExposureSpec { exposure_s: t, illumination: Illumination::Dark, ..ExposureSpec::light(t, 1) };
        let short = stats(render(&sensor, &flat_sky(), &[], &exp(1.0)).data());
        let long = stats(render(&sensor, &flat_sky(), &[], &exp(300.0)).data());
        assert!(long.max > short.max * 1.05);
    }

    #[test]
    fn power_law_fluxes_within_bounds() {
        let stars = random_star_field(&StarFieldParams::for_sensor(100, 100, 0.0, 2000, 11));
        assert!(stars.iter().all(|s| (20.0..=200_000.0).contains(&s.flux_e_per_s)));
        let faint = stars.iter().filter(|s| s.flux_e_per_s < 200.0).count();
        assert!(faint > 1500, "alpha = 2 should give mostly faint stars, got {faint}");
    }
}
