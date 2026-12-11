//! Synthetic nightscape sequences with known truth, for tests and `astro sim nightscape`.
//!
//! A pinhole camera on a fixed tripod looks at a starfield that rotates about the celestial
//! pole (a direction above the frame) at the sidereal rate, optionally sped up. Stars are
//! Gaussian PSFs integrated over pixels and trailed over the exposure. Below a jagged
//! "mountain" horizon a dark, finely textured foreground hides the sky. The sky has a light
//! dome toward the horizon and vignetting. The sensor adds Poisson and read noise, a bias
//! (black level) and quantization; output is a Bayer (RGGB) or mono mosaic.
//!
//! Disturbances: a satellite trail (sky only) in one frame and a moving light (a headlamp) on
//! the foreground in another.

use std::path::{Path, PathBuf};

use astro_core::rng::Rng;
use astro_core::synth::{erf, fwhm_to_sigma};
use astro_core::{CfaPattern, FrameKind, FrameMeta, Header, Image, U16_SCALE};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::mask::HorizonPolyline;

/// Sidereal rotation rate (rad/s).
pub const SIDEREAL_RAD_S: f64 = 7.292_115e-5;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct SceneParams {
    pub width: usize,
    pub height: usize,
    pub frames: usize,
    pub bayer: bool,
    /// Focal length in pixels (14 mm on APS-C at 6000 px ≈ 3570 px).
    pub focal_px: f64,
    pub exposure_s: f64,
    /// Time between frame starts.
    pub interval_s: f64,
    /// Multiplier on the sidereal rate (to exaggerate motion in short tests).
    pub speedup: f64,
    /// Image position of the celestial pole (usually above the frame).
    pub pole: (f64, f64),
    pub stars: usize,
    pub fwhm_px: f64,
    /// Sky background, e⁻/px/s at the top of the frame.
    pub sky_e_per_s: f64,
    /// Foreground brightness relative to the sky.
    pub ground_level: f64,
    pub satellite_frame: Option<usize>,
    pub light_frame: Option<usize>,
    pub seed: u64,
}

impl Default for SceneParams {
    fn default() -> Self {
        Self::new(1200, 800, 20)
    }
}

impl SceneParams {
    /// A 14 mm-like wide view of `w × h` with `n` frames, 15 s every 20 s.
    pub fn new(w: usize, h: usize, n: usize) -> Self {
        Self {
            width: w,
            height: h,
            frames: n,
            bayer: true,
            focal_px: w as f64 * 14.0 / 23.5,
            exposure_s: 15.0,
            interval_s: 20.0,
            speedup: 1.0,
            pole: (0.3 * w as f64, -0.9 * h as f64),
            stars: w * h / 300,
            fwhm_px: 3.0,
            sky_e_per_s: 8.0,
            ground_level: 0.25,
            satellite_frame: (n >= 3).then_some(n / 3),
            light_frame: (n >= 3).then_some(2 * n / 3),
            seed: 7,
        }
    }

    /// True horizon edge per column (pixel `y` is sky when `y < edge`).
    pub fn horizon(&self) -> Vec<f32> {
        let (w, h) = (self.width as f64, self.height as f64);
        (0..self.width)
            .map(|x| {
                let u = x as f64 / w;
                let mut y = h
                    * (0.64
                        + 0.07 * (std::f64::consts::TAU * 1.3 * u + 0.4).sin()
                        + 0.035 * (std::f64::consts::TAU * 4.1 * u + 1.1).sin());
                // A peak.
                let peak = 0.16 * h * (1.0 - ((u - 0.7).abs() / 0.07)).max(0.0);
                y -= peak;
                y as f32
            })
            .collect()
    }

    pub fn horizon_polyline(&self) -> HorizonPolyline {
        HorizonPolyline::from_line(&self.horizon(), self.width, self.height, 128)
    }

    /// Position of the moving light (frame `light_frame`).
    pub fn light_position(&self) -> (f64, f64) {
        let x = 0.25 * self.width as f64;
        let edge = f64::from(self.horizon()[x as usize]);
        (x, edge + 0.5 * (self.height as f64 - edge))
    }

    /// Satellite trail endpoints (frame `satellite_frame`).
    pub fn satellite_line(&self) -> ((f64, f64), (f64, f64)) {
        let (w, h) = (self.width as f64, self.height as f64);
        ((0.0, 0.08 * h), (w, 0.42 * h))
    }

    fn cfa(&self) -> Option<CfaPattern> {
        self.bayer.then_some(CfaPattern::Rggb)
    }
}

const GAIN: f64 = 0.5; // e⁻/ADU
const BIAS: f64 = 600.0;
const READ: f64 = 3.0;
const SAT: f64 = 16383.0;

fn hash(ix: i64, iy: i64, seed: u64) -> f64 {
    let mut z =
        (ix as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (iy as u64).wrapping_mul(0xC2B2_AE3D_27D4_EB4F) ^ seed;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^= z >> 31;
    (z >> 11) as f64 / (1u64 << 53) as f64
}

fn value_noise(x: f64, y: f64, cell: f64, seed: u64) -> f64 {
    let (gx, gy) = (x / cell, y / cell);
    let (ix, iy) = (gx.floor() as i64, gy.floor() as i64);
    let (fx, fy) = (gx - gx.floor(), gy - gy.floor());
    let s = |t: f64| t * t * (3.0 - 2.0 * t);
    let (sx, sy) = (s(fx), s(fy));
    let a = hash(ix, iy, seed) * (1.0 - sx) + hash(ix + 1, iy, seed) * sx;
    let b = hash(ix, iy + 1, seed) * (1.0 - sx) + hash(ix + 1, iy + 1, seed) * sx;
    a * (1.0 - sy) + b * sy
}

/// Foreground texture factor (0.3..1.7) with detail at 3–24 px.
pub fn ground_texture(x: f64, y: f64, seed: u64) -> f64 {
    let v = 0.5 * value_noise(x, y, 24.0, seed)
        + 0.3 * value_noise(x, y, 8.0, seed + 1)
        + 0.2 * value_noise(x, y, 3.0, seed + 2);
    0.3 + 1.4 * v
}

#[derive(Clone, Copy)]
struct Star3 {
    d: [f64; 3],
    flux: f64,
}

fn rotate(v: [f64; 3], axis: [f64; 3], angle: f64) -> [f64; 3] {
    let (s, c) = angle.sin_cos();
    let dot = v[0] * axis[0] + v[1] * axis[1] + v[2] * axis[2];
    let cross = [axis[1] * v[2] - axis[2] * v[1], axis[2] * v[0] - axis[0] * v[2], axis[0] * v[1] - axis[1] * v[0]];
    [0, 1, 2].map(|i| v[i] * c + cross[i] * s + axis[i] * dot * (1.0 - c))
}

/// The scene: stars on the sphere and the projection.
pub struct Scene {
    pub params: SceneParams,
    stars: Vec<Star3>,
    axis: [f64; 3],
    horizon: Vec<f32>,
}

impl Scene {
    pub fn new(p: &SceneParams) -> Self {
        let (cx, cy) = ((p.width as f64 - 1.0) / 2.0, (p.height as f64 - 1.0) / 2.0);
        let f = p.focal_px;
        let unproject = |x: f64, y: f64| {
            let v = [(x - cx) / f, (y - cy) / f, 1.0];
            let n = (v[0] * v[0] + v[1] * v[1] + 1.0).sqrt();
            [v[0] / n, v[1] / n, v[2] / n]
        };
        let axis = unproject(p.pole.0, p.pole.1);
        let mut rng = Rng::new(p.seed);
        let margin = 0.25 * p.width.max(p.height) as f64;
        let (fmin, fmax, alpha) = (150.0f64, 150_000.0f64, 2.0f64);
        let a1 = 1.0 - alpha;
        let stars = (0..p.stars)
            .map(|_| {
                let x = rng.range(-margin, p.width as f64 + margin);
                let y = rng.range(-margin, p.height as f64 + margin);
                let u = rng.uniform();
                let flux = (fmin.powf(a1) + u * (fmax.powf(a1) - fmin.powf(a1))).powf(1.0 / a1);
                Star3 { d: unproject(x, y), flux }
            })
            .collect();
        Self { params: p.clone(), stars, axis, horizon: p.horizon() }
    }

    fn project(&self, d: [f64; 3]) -> Option<(f64, f64)> {
        let p = &self.params;
        if d[2] <= 1e-6 {
            return None;
        }
        let (cx, cy) = ((p.width as f64 - 1.0) / 2.0, (p.height as f64 - 1.0) / 2.0);
        Some((cx + p.focal_px * d[0] / d[2], cy + p.focal_px * d[1] / d[2]))
    }

    /// Rotation angle of the sky at time `t` (s) after the first frame started.
    fn angle(&self, t: f64) -> f64 {
        // Measured relative to the middle of the sequence so the middle frame is "unrotated".
        let mid =
            0.5 * (self.params.frames.saturating_sub(1)) as f64 * self.params.interval_s + 0.5 * self.params.exposure_s;
        (t - mid) * SIDEREAL_RAD_S * self.params.speedup
    }

    /// Image position of star `i` at mid-exposure of frame `k`.
    pub fn star_position(&self, i: usize, k: usize) -> Option<(f64, f64)> {
        let p = &self.params;
        let t = k as f64 * p.interval_s + 0.5 * p.exposure_s;
        self.project(rotate(self.stars.get(i)?.d, self.axis, self.angle(t)))
    }

    pub fn star_count(&self) -> usize {
        self.stars.len()
    }

    /// Expected photo-electrons per pixel (before QE), sky and ground, for frame `k`.
    pub fn photons(&self, k: usize, disturbances: bool) -> Vec<f64> {
        let p = &self.params;
        let (w, h) = (p.width, p.height);
        let t = p.exposure_s;
        let mut sky_signal = vec![0f64; w * h];
        // Stars, trailed over 5 sub-steps.
        let sigma = fwhm_to_sigma(p.fwhm_px);
        let radius = (4.0 * sigma).ceil() + 1.0;
        let pf = |d: f64| {
            0.5 * (erf((d + 0.5) / (sigma * std::f64::consts::SQRT_2))
                - erf((d - 0.5) / (sigma * std::f64::consts::SQRT_2)))
        };
        let steps = 5;
        for s in &self.stars {
            for j in 0..steps {
                let tt = k as f64 * p.interval_s + (j as f64 + 0.5) / steps as f64 * t;
                let Some((cx, cy)) = self.project(rotate(s.d, self.axis, self.angle(tt))) else { continue };
                if cx < -radius || cy < -radius || cx > w as f64 + radius || cy > h as f64 + radius {
                    continue;
                }
                let e = s.flux * t / steps as f64;
                let (x0, x1) = ((cx - radius).floor().max(0.0) as usize, ((cx + radius).ceil() as usize).min(w - 1));
                let (y0, y1) = ((cy - radius).floor().max(0.0) as usize, ((cy + radius).ceil() as usize).min(h - 1));
                for y in y0..=y1 {
                    let wy = pf(y as f64 - cy) * e;
                    for x in x0..=x1 {
                        sky_signal[y * w + x] += wy * pf(x as f64 - cx);
                    }
                }
            }
        }
        if disturbances && p.satellite_frame == Some(k) {
            let ((ax, ay), (bx, by)) = p.satellite_line();
            let (dx, dy) = (bx - ax, by - ay);
            let len = (dx * dx + dy * dy).sqrt();
            for y in 0..h {
                for x in 0..w {
                    let d = ((x as f64 - ax) * dy - (y as f64 - ay) * dx).abs() / len;
                    if d < 4.0 {
                        sky_signal[y * w + x] += 2500.0 * (-0.5 * d * d / 1.0).exp();
                    }
                }
            }
        }
        let light = (disturbances && p.light_frame == Some(k)).then(|| p.light_position());
        let seed = p.seed;
        let mut out = vec![0f64; w * h];
        out.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
            let fy = y as f64 / h as f64 - 0.5;
            for (x, o) in row.iter_mut().enumerate() {
                let fx = x as f64 / w as f64 - 0.5;
                let vignette = 1.0 - 0.2 * (fx * fx + fy * fy) / 0.5;
                // Light dome toward the horizon and toward the right.
                let sky = p.sky_e_per_s * t * (1.0 + 0.8 * (y as f64 / h as f64).powi(2) + 0.15 * fx);
                let cov = (y as f64 + 0.5 - f64::from(self.horizon[x])).clamp(0.0, 1.0);
                let ground = p.ground_level * p.sky_e_per_s * t * ground_texture(x as f64, y as f64, seed);
                let mut v = (1.0 - cov) * (sky + sky_signal[y * w + x]) + cov * ground;
                if let Some((lx, ly)) = light {
                    let r2 = (x as f64 - lx).powi(2) + (y as f64 - ly).powi(2);
                    v += cov * 4000.0 * (-0.5 * r2 / (2.5 * 2.5)).exp();
                }
                *o = v * vignette;
            }
        });
        out
    }

    /// Frame `k` as the camera records it (normalized ADU, 1.0 = 65535). Without `noise`, the
    /// expected value.
    pub fn render(&self, k: usize, noise: bool, disturbances: bool) -> Image {
        let p = &self.params;
        let (w, h) = (p.width, p.height);
        let ph = self.photons(k, disturbances);
        let cfa = p.cfa();
        let qe = [0.45, 0.6, 0.45];
        let mut data = vec![0f32; w * h];
        data.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
            let mut rng = Rng::with_stream(p.seed ^ 0xABCD ^ ((k as u64) << 32), y as u64);
            for (x, o) in row.iter_mut().enumerate() {
                let q = match cfa {
                    Some(c) => qe[c.channel_at(x, y)],
                    None => qe[1],
                };
                let e = ph[y * w + x] * q + 0.02 * p.exposure_s;
                let adu = if noise {
                    (rng.poisson(e) / GAIN + BIAS + rng.gaussian() * READ / GAIN).round()
                } else {
                    e / GAIN + BIAS
                };
                *o = (adu.clamp(0.0, SAT) / f64::from(U16_SCALE)) as f32;
            }
        });
        Image::from_planar(w, h, 1, data).expect("sized")
    }

    pub fn meta(&self) -> FrameMeta {
        FrameMeta {
            object: Some("SIM NIGHTSCAPE".into()),
            kind: Some(FrameKind::Light),
            exposure_s: Some(self.params.exposure_s),
            iso: Some(1600),
            cfa: self.params.cfa(),
            instrument: Some("astro-app simulator".into()),
            black_level_adu: Some(BIAS),
            white_level_adu: Some(SAT),
            ..Default::default()
        }
    }

    /// Black level in normalized units.
    pub fn black_level(&self) -> f32 {
        (BIAS / f64::from(U16_SCALE)) as f32
    }
}

/// Ground truth written next to simulated frames.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SceneTruth {
    pub params: SceneParams,
    pub horizon: HorizonPolyline,
    pub satellite_line: ((f64, f64), (f64, f64)),
    pub light_position: (f64, f64),
}

/// Write `lights/L_###.fits` (16-bit) plus `horizon_truth.json` and `truth.json` into `dir`.
pub fn write_scene(
    dir: &Path,
    p: &SceneParams,
    mut progress: impl FnMut(usize, usize),
) -> std::io::Result<Vec<PathBuf>> {
    let lights = dir.join("lights");
    std::fs::create_dir_all(&lights)?;
    let scene = Scene::new(p);
    let mut header = Header::new();
    scene.meta().write_to(&mut header);
    let opts = astro_io::WriteOptions { format: astro_io::SampleFormat::U16, compression: astro_io::Compression::None };
    let mut paths = Vec::new();
    for k in 0..p.frames {
        let img = scene.render(k, true, true);
        let path = lights.join(format!("L_{k:03}.fits"));
        astro_io::write(&path, &img, &header, &opts).map_err(std::io::Error::other)?;
        paths.push(path);
        progress(k + 1, p.frames);
    }
    let truth = SceneTruth {
        params: p.clone(),
        horizon: p.horizon_polyline(),
        satellite_line: p.satellite_line(),
        light_position: p.light_position(),
    };
    std::fs::write(dir.join("horizon_truth.json"), serde_json::to_vec_pretty(&truth.horizon)?)?;
    std::fs::write(dir.join("truth.json"), serde_json::to_vec_pretty(&truth)?)?;
    Ok(paths)
}
