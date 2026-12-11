//! Synthetic planetary video: a Jupiter-like disc (oblate, limb-darkened, belts and zones,
//! a red spot and fine texture) seen through simulated turbulence, written to SER.
//!
//! Each frame gets an image-wide tip/tilt (a slow drift plus random jitter), a smooth random
//! local displacement field (a few random sinusoids, mimicking anisoplanatic warping) and a
//! Gaussian blur whose σ varies from frame to frame (the seeing), then shot noise and read
//! noise. Everything is deterministic for a seed, and the per-frame truth is returned so tests
//! can check that frame ranking, alignment and stacking work.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use astro_core::rng::Rng;
use astro_core::{CfaPattern, Image};
use serde::{Deserialize, Serialize};

use crate::frame::{Plane, gaussian_blur};
use crate::ser::{ColorId, SerWriter, TICKS_AT_UNIX_EPOCH, new_header};
use crate::{PlanetaryError, Result};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SimParams {
    pub width: usize,
    pub height: usize,
    pub frames: usize,
    /// Equatorial radius in pixels.
    pub radius: f32,
    /// 8 or 16 (written as 12-bit data in 16-bit samples).
    pub bit_depth: u32,
    /// Bayer pattern for a colour camera; mono when absent.
    pub cfa: Option<CfaPattern>,
    pub seed: u64,
    /// RMS image-wide jitter per frame (pixels).
    pub tilt_sigma: f32,
    /// Total drift over the video (pixels, x and y).
    pub drift: (f32, f32),
    /// Amplitude of local warps (pixels).
    pub warp: f32,
    /// Typical wavelength of local warps (pixels).
    pub warp_scale: f32,
    /// Seeing blur σ range (pixels): each frame draws from `[min, max]`.
    pub blur_min: f32,
    pub blur_max: f32,
    /// Electrons at the brightest point of the disc.
    pub peak_electrons: f32,
    pub read_noise: f32,
    pub fps: f64,
}

impl Default for SimParams {
    fn default() -> Self {
        Self {
            width: 320,
            height: 240,
            frames: 300,
            radius: 80.0,
            bit_depth: 8,
            cfa: None,
            seed: 1,
            tilt_sigma: 3.0,
            drift: (25.0, -12.0),
            warp: 1.0,
            warp_scale: 40.0,
            blur_min: 0.6,
            blur_max: 3.0,
            peak_electrons: 2000.0,
            read_noise: 3.0,
            fps: 100.0,
        }
    }
}

/// What was done to one frame.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct SimFrameTruth {
    /// Image-wide displacement of the planet centre from the frame centre.
    pub dx: f32,
    pub dy: f32,
    /// Mean local warp over the disc (part of the frame's apparent shift).
    pub warp_dx: f32,
    pub warp_dy: f32,
    pub blur_sigma: f32,
}

/// Linear colour of the planet in R, G, B.
const TINT: [f32; 3] = [1.0, 0.86, 0.66];
const OBLATENESS: f32 = 0.935;

/// Surface brightness at `(u, v)` pixels from the planet centre (`0..≈1`), anti-aliased limb.
pub fn planet(u: f32, v: f32, radius: f32) -> f32 {
    let (x, y) = (u / radius, v / (radius * OBLATENESS));
    let rr = (x * x + y * y).sqrt();
    let edge = ((1.0 - rr) * radius + 0.5).clamp(0.0, 1.0);
    if edge <= 0.0 {
        return 0.0;
    }
    let mu = (1.0 - rr.min(1.0).powi(2)).max(0.0).sqrt();
    let limb = 1.0 - 0.55 * (1.0 - mu);
    let lat = y;
    let mut a = 0.78 + 0.16 * (lat * std::f32::consts::PI * 4.6 + 0.4).sin() + 0.06 * (lat * 37.0).sin();
    // Turbulent texture along the belts.
    a += 0.05 * (x * 23.0 + 6.0 * (lat * 9.0).sin()).sin() * (lat * 29.0).cos();
    a += 0.03 * (x * 51.0 - lat * 17.0).sin();
    // Red spot.
    let (gx, gy) = ((x - 0.3) / 0.16, (y + 0.36) / 0.08);
    let g = gx * gx + gy * gy;
    if g < 1.0 {
        a -= 0.22 * (1.0 - g);
    } else if g < 1.6 {
        a += 0.08 * (1.6 - g) / 0.6;
    }
    (a * limb).max(0.0) * edge
}

/// The ideal (no seeing, no noise) mono image with the planet at the frame centre, peak ≈ 1.
pub fn render_truth(p: &SimParams) -> Image {
    let (cx, cy) = (p.width as f32 / 2.0, p.height as f32 / 2.0);
    let data = (0..p.width * p.height)
        .map(|i| planet((i % p.width) as f32 - cx, (i / p.width) as f32 - cy, p.radius))
        .collect();
    Image::from_planar(p.width, p.height, 1, data).expect("sizes match")
}

struct Warp {
    waves: Vec<(f32, f32, f32, f32, f32)>, // kx, ky, phase, ax, ay
}

impl Warp {
    fn new(rng: &mut Rng, amp: f32, scale: f32) -> Self {
        let waves = (0..4)
            .map(|_| {
                let ang = rng.range(0.0, std::f64::consts::TAU) as f32;
                let k = std::f32::consts::TAU / (scale * rng.range(0.7, 1.4) as f32);
                (
                    k * ang.cos(),
                    k * ang.sin(),
                    rng.range(0.0, std::f64::consts::TAU) as f32,
                    amp * 0.5 * rng.gaussian() as f32,
                    amp * 0.5 * rng.gaussian() as f32,
                )
            })
            .collect();
        Self { waves }
    }

    fn at(&self, x: f32, y: f32) -> (f32, f32) {
        self.waves.iter().fold((0.0, 0.0), |(sx, sy), &(kx, ky, ph, ax, ay)| {
            let s = (kx * x + ky * y + ph).sin();
            (sx + ax * s, sy + ay * s)
        })
    }
}

/// Render frame `k` as the camera would record it (values in [0, 1]; one plane, a mosaic when
/// `cfa` is set).
pub fn render_frame(p: &SimParams, k: usize) -> (Image, SimFrameTruth) {
    let mut rng = Rng::with_stream(p.seed, k as u64 + 1);
    let t = if p.frames > 1 { k as f32 / (p.frames - 1) as f32 - 0.5 } else { 0.0 };
    let dx = p.drift.0 * t + p.tilt_sigma * rng.gaussian() as f32;
    let dy = p.drift.1 * t + p.tilt_sigma * rng.gaussian() as f32;
    let blur = p.blur_min + (p.blur_max - p.blur_min) * rng.uniform() as f32;
    let warp = Warp::new(&mut rng, p.warp, p.warp_scale);
    let (w, h) = (p.width, p.height);
    let (cx, cy) = (w as f32 / 2.0 + dx, h as f32 / 2.0 + dy);
    let mut ideal = Plane::new(w, h);
    let (mut swx, mut swy, mut sw) = (0f64, 0f64, 0f64);
    for y in 0..h {
        for x in 0..w {
            let (wx, wy) = warp.at(x as f32, y as f32);
            let v = planet(x as f32 - cx - wx, y as f32 - cy - wy, p.radius);
            ideal.data[y * w + x] = v;
            swx += f64::from(v * wx);
            swy += f64::from(v * wy);
            sw += f64::from(v);
        }
    }
    let (warp_dx, warp_dy) = if sw > 0.0 { ((swx / sw) as f32, (swy / sw) as f32) } else { (0.0, 0.0) };
    let blurred = gaussian_blur(&ideal, blur);
    let full = if p.bit_depth > 8 { 4095.0 / 65535.0 } else { 1.0 };
    // Map the peak to ~85 % of the ADC range; 0.02 sky background.
    let gain = 0.85 * full / p.peak_electrons;
    let data = (0..w * h)
        .map(|i| {
            let tint = p.cfa.map_or(1.0, |c| TINT[c.channel_at(i % w, i / w)]);
            let e = (blurred.data[i] * tint + 0.02) * p.peak_electrons;
            let e = rng.poisson(f64::from(e.max(0.0))) as f32 + p.read_noise * rng.gaussian() as f32;
            (e * gain).clamp(0.0, full)
        })
        .collect();
    (
        Image::from_planar(w, h, 1, data).expect("sizes match"),
        SimFrameTruth { dx, dy, warp_dx, warp_dy, blur_sigma: blur },
    )
}

/// Write the video to `path`, calling `progress(done, total)`; returns the per-frame truth.
pub fn write_ser(
    path: &Path,
    p: &SimParams,
    mut progress: impl FnMut(usize, usize),
    cancel: &AtomicBool,
) -> Result<Vec<SimFrameTruth>> {
    if p.width < 32 || p.height < 32 || p.width > 8192 || p.height > 8192 || p.frames == 0 {
        return Err(PlanetaryError::Invalid("simulation needs 32–8192 px frames and at least one frame".into()));
    }
    if p.bit_depth != 8 && p.bit_depth != 16 {
        return Err(PlanetaryError::Invalid("bit depth must be 8 or 16".into()));
    }
    let color = p.cfa.map_or(ColorId::Mono, ColorId::Bayer);
    let mut hd = new_header(p.width, p.height, color, if p.bit_depth > 8 { 12 } else { 8 });
    hd.instrument = "astro-app simulator".into();
    hd.telescope = "synthetic".into();
    let start = TICKS_AT_UNIX_EPOCH + 1_798_761_600 * 10_000_000; // 2027-01-01T00:00:00Z
    hd.date_time = start;
    hd.date_time_utc = start;
    let mut w = SerWriter::create(path, hd)?;
    let mut truth = Vec::with_capacity(p.frames);
    let mut stamps = Vec::with_capacity(p.frames);
    let chunk = rayon::current_num_threads().max(1) * 2;
    let mut k = 0;
    while k < p.frames {
        if cancel.load(Ordering::Relaxed) {
            return Err(PlanetaryError::Cancelled);
        }
        let end = (k + chunk).min(p.frames);
        let rendered: Vec<(Image, SimFrameTruth)> = {
            use rayon::prelude::*;
            (k..end).into_par_iter().map(|i| render_frame(p, i)).collect()
        };
        // Samples are already clamped to the 8-bit or 12-bit range.
        for (i, (img, t)) in rendered.into_iter().enumerate() {
            w.write_frame(&img)?;
            truth.push(t);
            stamps.push(start + ((k + i) as f64 * 1e7 / p.fps.max(0.001)) as i64);
        }
        k = end;
        progress(k, p.frames);
    }
    w.finish(Some(&stamps))?;
    Ok(truth)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ser::{Endianness, SerReader};

    #[test]
    fn writes_a_readable_video() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("jup.ser");
        let p = SimParams { width: 96, height: 64, frames: 5, radius: 24.0, bit_depth: 16, ..Default::default() };
        let truth = write_ser(&path, &p, |_, _| {}, &AtomicBool::new(false)).unwrap();
        assert_eq!(truth.len(), 5);
        let r = SerReader::open(&path, Endianness::Auto).unwrap();
        assert_eq!((r.len(), r.header().width, r.header().bit_depth), (5, 96, 12));
        assert_eq!(r.timestamps().map(|t| t.len()), Some(5));
        let f = r.read_frame(0).unwrap();
        let max = f.data().iter().fold(0f32, |a, &b| a.max(b));
        assert!(max > 0.03 && max <= 4095.0 / 65535.0 + 1e-6, "{max}");
        let truth_img = render_truth(&p);
        assert!(truth_img.data().iter().fold(0f32, |a, &b| a.max(b)) > 0.8);
        assert!(write_ser(&path, &SimParams { frames: 0, ..p }, |_, _| {}, &AtomicBool::new(false)).is_err());
    }
}
