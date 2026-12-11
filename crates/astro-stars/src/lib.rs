//! Star detection, PSF measurement and frame quality.
//!
//! Pipeline for one plane:
//! 1. **Background** — [`BackgroundMesh`] (SExtractor-style mesh; Bertin & Arnouts 1996).
//! 2. **Detection** — matched filter (Gaussian, σ = 1 px) on the background-subtracted plane,
//!    threshold at `k·σ_smoothed`, then 3×3 local maxima.
//! 3. **Measurement** — adaptive Gaussian-weighted moments (Bernstein & Jarvis 2002, AJ 123,
//!    583): iterate the weight to match the star, then correct the weighted covariance
//!    `M = (C⁻¹ + W⁻¹)⁻¹` back to the star's own covariance `C`. Exact for Gaussian PSFs and
//!    far less noise-sensitive than unweighted moments. FWHM, eccentricity and angle come from
//!    `C`; flux and half-flux radius from an aperture with a local-background annulus.
//!
//! CFA mosaics are measured on a 2×2 superpixel luminance; positions and sizes are reported in
//! full-resolution pixels.

pub mod background;

pub use background::BackgroundMesh;

use astro_core::stats::median_in_place;
use astro_core::{CfaPattern, Image};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

/// FWHM = 2·√(2 ln 2)·σ.
pub const FWHM_PER_SIGMA: f64 = 2.354_820_045_030_949;

/// One measured star. Coordinates are pixel centres (0-based, integer = pixel centre).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Star {
    pub x: f64,
    pub y: f64,
    /// Background-subtracted aperture flux (image units).
    pub flux: f64,
    /// Peak pixel value above background.
    pub peak: f32,
    /// Geometric-mean FWHM (px).
    pub fwhm: f64,
    /// Half-flux radius (px).
    pub hfr: f64,
    /// `√(1 − b²/a²)`: 0 for round stars.
    pub eccentricity: f64,
    /// Position angle of the major axis (radians, from +x towards +y).
    pub theta: f64,
    /// Background-limited SNR of the aperture flux.
    pub snr: f64,
    pub saturated: bool,
}

/// Detection settings.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct DetectOptions {
    /// Detection threshold in units of the smoothed background σ.
    pub sigma: f64,
    /// Ignore candidates this close to the edge (px).
    pub border: usize,
    /// Keep at most this many stars (brightest first).
    pub max_stars: usize,
    /// Reject sources narrower than this (hot pixels, cosmic rays).
    pub min_fwhm: f64,
    /// Reject sources wider than this (galaxies, nebula knots, blends).
    pub max_fwhm: f64,
    /// Pixel value at or above which a star counts as saturated (image units).
    pub saturation: Option<f32>,
    /// Background mesh tile (px); 0 chooses automatically.
    pub mesh_tile: usize,
}

impl Default for DetectOptions {
    fn default() -> Self {
        Self { sigma: 5.0, border: 8, max_stars: 3000, min_fwhm: 0.9, max_fwhm: 25.0, saturation: None, mesh_tile: 0 }
    }
}

/// Summary of a frame for grading and weighting.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FrameQuality {
    pub stars: usize,
    /// Median FWHM of unsaturated stars (px, full resolution).
    pub fwhm: f64,
    pub hfr: f64,
    pub eccentricity: f64,
    /// Median background (image units).
    pub background: f64,
    /// Median background σ (image units).
    pub noise: f64,
    /// Median star SNR.
    pub snr: f64,
    /// `stars / FWHM²`, a simple higher-is-better score used to pick the reference frame.
    pub score: f64,
}

/// Result of a detection pass.
#[derive(Clone, Debug)]
pub struct Detection {
    pub stars: Vec<Star>,
    pub quality: FrameQuality,
}

/// Detect and measure stars on one plane.
pub fn detect_plane(plane: &[f32], width: usize, height: usize, opts: &DetectOptions) -> Detection {
    let mesh = if opts.mesh_tile == 0 {
        BackgroundMesh::auto(plane, width, height)
    } else {
        BackgroundMesh::estimate(plane, width, height, opts.mesh_tile)
    };
    let mut residual = mesh.render();
    residual.par_iter_mut().zip(plane.par_iter()).for_each(|(r, p)| *r = p - *r);
    let smooth = gaussian_smooth(&residual, width, height);
    // Noise of the smoothed image for white noise: σ·√Σk² with the 2-D kernel = outer(k, k).
    let k2: f64 = KERNEL.iter().map(|k| k * k).sum::<f64>();
    let smooth_factor = k2 as f32; // (Σk²)² for 2-D, then √ → Σk²

    let border = opts.border.max(2);
    let mut candidates: Vec<(usize, usize, f32)> = (border..height.saturating_sub(border))
        .into_par_iter()
        .flat_map_iter(|y| {
            let smooth = &smooth;
            let mesh = &mesh;
            (border..width.saturating_sub(border)).filter_map(move |x| {
                let v = smooth[y * width + x];
                // Floor of ~0.07 ADU so noiseless (synthetic) frames still detect.
                let thr = (opts.sigma as f32 * mesh.noise_at(x as f64, y as f64) * smooth_factor).max(1e-6);
                if v <= thr {
                    return None;
                }
                // Strict on one side, non-strict on the other, so plateaus yield one maximum.
                let i = y * width + x;
                let n = [
                    smooth[i - width - 1],
                    smooth[i - width],
                    smooth[i - width + 1],
                    smooth[i - 1],
                    smooth[i + 1],
                    smooth[i + width - 1],
                    smooth[i + width],
                    smooth[i + width + 1],
                ];
                let ok = n[..4].iter().all(|&m| v > m) && n[4..].iter().all(|&m| v >= m);
                ok.then_some((x, y, v))
            })
        })
        .collect();
    candidates.sort_by(|a, b| b.2.total_cmp(&a.2));
    candidates.truncate(opts.max_stars * 3);

    let noise_med = mesh.median_noise();
    let mut stars: Vec<Star> = candidates
        .par_iter()
        .filter_map(|&(x, y, _)| measure(plane, &residual, width, height, x, y, &mesh, opts))
        .collect();
    stars.sort_by(|a, b| b.flux.total_cmp(&a.flux));
    dedupe(&mut stars, 2.0);
    stars.truncate(opts.max_stars);

    let quality = summarize(&stars, f64::from(mesh.median_background()), f64::from(noise_med));
    Detection { stars, quality }
}

/// Detect on an image: mono planes directly, RGB on the channel mean, CFA mosaics on 2×2 bins.
pub fn detect(image: &Image, cfa: Option<CfaPattern>, opts: &DetectOptions) -> Detection {
    let (w, h) = (image.width(), image.height());
    if image.channels() == 1 && cfa.is_some() {
        let (bw, bh) = (w / 2, h / 2);
        let p = image.plane(0);
        let binned: Vec<f32> = (0..bw * bh)
            .into_par_iter()
            .map(|i| {
                let (x, y) = (2 * (i % bw), 2 * (i / bw));
                0.25 * (p[y * w + x] + p[y * w + x + 1] + p[(y + 1) * w + x] + p[(y + 1) * w + x + 1])
            })
            .collect();
        let mut o = opts.clone();
        o.border = opts.border.div_ceil(2);
        o.min_fwhm = opts.min_fwhm / 2.0;
        o.max_fwhm = opts.max_fwhm / 2.0;
        let mut d = detect_plane(&binned, bw, bh, &o);
        for s in &mut d.stars {
            // Superpixel (i, j) covers full-res pixels 2i..2i+1, centred at 2i + 0.5.
            s.x = 2.0 * s.x + 0.5;
            s.y = 2.0 * s.y + 0.5;
            s.fwhm *= 2.0;
            s.hfr *= 2.0;
            s.flux *= 4.0;
        }
        d.quality = summarize(&d.stars, d.quality.background, d.quality.noise);
        return d;
    }
    if image.channels() == 1 {
        return detect_plane(image.plane(0), w, h, opts);
    }
    let n = image.channels() as f32;
    let mut lum = vec![0f32; w * h];
    for plane in image.planes() {
        lum.par_iter_mut().zip(plane.par_iter()).for_each(|(l, p)| *l += p / n);
    }
    detect_plane(&lum, w, h, opts)
}

fn summarize(stars: &[Star], background: f64, noise: f64) -> FrameQuality {
    let good: Vec<&Star> = stars.iter().filter(|s| !s.saturated).collect();
    let med = |f: &dyn Fn(&Star) -> f64| -> f64 {
        let mut v: Vec<f32> = good.iter().map(|s| f(s) as f32).collect();
        if v.is_empty() { 0.0 } else { f64::from(median_in_place(&mut v)) }
    };
    let fwhm = med(&|s| s.fwhm);
    FrameQuality {
        stars: stars.len(),
        fwhm,
        hfr: med(&|s| s.hfr),
        eccentricity: med(&|s| s.eccentricity),
        background,
        noise,
        snr: med(&|s| s.snr),
        score: if fwhm > 0.0 { stars.len() as f64 / (fwhm * fwhm) } else { 0.0 },
    }
}

/// Drop fainter stars within `radius` of a brighter one (input sorted by flux, descending).
fn dedupe(stars: &mut Vec<Star>, radius: f64) {
    let r2 = radius * radius;
    let mut keep: Vec<Star> = Vec::with_capacity(stars.len());
    // Grid hash for O(n) neighbour checks.
    let cell = radius.max(1.0);
    let mut grid: std::collections::HashMap<(i64, i64), Vec<usize>> = std::collections::HashMap::new();
    for s in stars.iter() {
        let (cx, cy) = ((s.x / cell).floor() as i64, (s.y / cell).floor() as i64);
        let near = (-1..=1).any(|dx| {
            (-1..=1).any(|dy| {
                grid.get(&(cx + dx, cy + dy)).is_some_and(|ids| {
                    ids.iter().any(|&k| {
                        let o = &keep[k];
                        (o.x - s.x).powi(2) + (o.y - s.y).powi(2) < r2
                    })
                })
            })
        });
        if !near {
            grid.entry((cx, cy)).or_default().push(keep.len());
            keep.push(*s);
        }
    }
    *stars = keep;
}

const KERNEL: [f64; 5] = gaussian_kernel();

/// Normalized 5-tap Gaussian, σ = 1 px.
const fn gaussian_kernel() -> [f64; 5] {
    // exp(-x²/2) for x = 0, 1, 2, normalized; written out because `exp` is not const.
    let e1 = 0.606_530_659_712_633_4;
    let e2 = 0.135_335_283_236_612_7;
    let sum = 1.0 + 2.0 * e1 + 2.0 * e2;
    [e2 / sum, e1 / sum, 1.0 / sum, e1 / sum, e2 / sum]
}

fn gaussian_smooth(src: &[f32], w: usize, h: usize) -> Vec<f32> {
    let k = KERNEL.map(|v| v as f32);
    let mut tmp = vec![0f32; w * h];
    tmp.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        let s = &src[y * w..(y + 1) * w];
        for (x, o) in row.iter_mut().enumerate() {
            let mut acc = 0.0;
            for (j, kv) in k.iter().enumerate() {
                let xx = (x as isize + j as isize - 2).clamp(0, w as isize - 1) as usize;
                acc += kv * s[xx];
            }
            *o = acc;
        }
    });
    let mut out = vec![0f32; w * h];
    out.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        for (j, kv) in k.iter().enumerate() {
            let yy = (y as isize + j as isize - 2).clamp(0, h as isize - 1) as usize;
            let r = &tmp[yy * w..(yy + 1) * w];
            for (o, v) in row.iter_mut().zip(r) {
                *o += kv * v;
            }
        }
    });
    out
}

/// Measure the source whose smoothed peak is at `(px, py)`.
fn measure(
    plane: &[f32],
    residual: &[f32],
    w: usize,
    h: usize,
    px: usize,
    py: usize,
    mesh: &BackgroundMesh,
    opts: &DetectOptions,
) -> Option<Star> {
    let at = |x: i64, y: i64| -> Option<f32> {
        (x >= 0 && y >= 0 && (x as usize) < w && (y as usize) < h).then(|| residual[y as usize * w + x as usize])
    };

    // Adaptive moments. Weight covariance W starts isotropic at 1.5 px.
    let (mut cx, mut cy) = (px as f64, py as f64);
    let (mut wxx, mut wxy, mut wyy): (f64, f64, f64) = (2.25, 0.0, 2.25);
    let mut cov = None;
    for _ in 0..30 {
        let det_w = wxx * wyy - wxy * wxy;
        if det_w <= 1e-6 {
            return None;
        }
        let (iwxx, iwxy, iwyy) = (wyy / det_w, -wxy / det_w, wxx / det_w);
        let r = (3.5 * wxx.max(wyy).sqrt()).clamp(3.0, 30.0);
        let ri = r.ceil() as i64;
        let (mut s0, mut sx, mut sy, mut sxx, mut sxy, mut syy) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
        for y in (cy.round() as i64 - ri)..=(cy.round() as i64 + ri) {
            for x in (cx.round() as i64 - ri)..=(cx.round() as i64 + ri) {
                let Some(v) = at(x, y) else { continue };
                let (dx, dy) = (x as f64 - cx, y as f64 - cy);
                let q = dx * dx * iwxx + 2.0 * dx * dy * iwxy + dy * dy * iwyy;
                if q > 16.0 {
                    continue;
                }
                let wv = (-0.5 * q).exp() * f64::from(v);
                s0 += wv;
                sx += wv * dx;
                sy += wv * dy;
                sxx += wv * dx * dx;
                sxy += wv * dx * dy;
                syy += wv * dy * dy;
            }
        }
        if s0 <= 0.0 {
            return None;
        }
        let (mx, my) = (sx / s0, sy / s0);
        let (mxx, mxy, myy) = (sxx / s0 - mx * mx, sxy / s0 - mx * my, syy / s0 - my * my);
        cx += mx;
        cy += my;
        // C = (M⁻¹ − W⁻¹)⁻¹
        let det_m = mxx * myy - mxy * mxy;
        if det_m <= 1e-9 {
            return None;
        }
        let (a, b, d) = (myy / det_m - iwxx, -mxy / det_m - iwxy, mxx / det_m - iwyy);
        let det_c_inv = a * d - b * b;
        if a <= 0.0 || det_c_inv <= 1e-12 {
            // Narrower than the weight can resolve: a hot pixel or cosmic ray.
            return None;
        }
        let (cxx, cxy, cyy) = (d / det_c_inv, -b / det_c_inv, a / det_c_inv);
        if (cx - px as f64).abs() > 3.0 || (cy - py as f64).abs() > 3.0 || cxx > 400.0 || cyy > 400.0 {
            return None;
        }
        let converged = (cxx - wxx).abs() < 1e-3 * wxx && (cyy - wyy).abs() < 1e-3 * wyy && mx.abs() + my.abs() < 1e-3;
        (wxx, wxy, wyy) = (cxx, cxy, cyy);
        cov = Some((cxx, cxy, cyy));
        if converged {
            break;
        }
    }
    let (cxx, cxy, cyy) = cov?;

    // Remove the pixel's own box (variance 1/12 per axis) so FWHM refers to the optical PSF.
    let (pxx, pyy) = ((cxx - 1.0 / 12.0).max(1e-3), (cyy - 1.0 / 12.0).max(1e-3));
    let tr = pxx + pyy;
    let disc = (((pxx - pyy) / 2.0).powi(2) + cxy * cxy).sqrt();
    let (l1, l2) = (tr / 2.0 + disc, (tr / 2.0 - disc).max(1e-6));
    let fwhm = FWHM_PER_SIGMA * (l1 * l2).sqrt().sqrt();
    if fwhm < opts.min_fwhm || fwhm > opts.max_fwhm {
        return None;
    }
    let eccentricity = (1.0 - l2 / l1).max(0.0).sqrt();
    let theta = 0.5 * (2.0 * cxy).atan2(pxx - pyy);

    // Aperture photometry with a local background annulus.
    let r_ap = (1.5 * fwhm).max(3.0);
    let (r_in, r_out) = (r_ap + 2.0, r_ap + 6.0);
    let ro = r_out.ceil() as i64;
    let (icx, icy) = (cx.round() as i64, cy.round() as i64);
    let mut annulus = Vec::new();
    let mut inside: Vec<(f64, f64)> = Vec::new();
    let mut peak = f32::MIN;
    let mut raw_peak = f32::MIN;
    for y in icy - ro..=icy + ro {
        for x in icx - ro..=icx + ro {
            let Some(v) = at(x, y) else { continue };
            let r = ((x as f64 - cx).powi(2) + (y as f64 - cy).powi(2)).sqrt();
            if r <= r_ap {
                inside.push((r, f64::from(v)));
                peak = peak.max(v);
                raw_peak = raw_peak.max(plane[y as usize * w + x as usize]);
            } else if (r_in..=r_out).contains(&r) {
                annulus.push(v);
            }
        }
    }
    let local_bg = if annulus.len() >= 8 { f64::from(median_in_place(&mut annulus)) } else { 0.0 };
    let flux: f64 = inside.iter().map(|&(_, v)| v - local_bg).sum();
    if flux <= 0.0 || inside.is_empty() {
        return None;
    }
    inside.sort_by(|a, b| a.0.total_cmp(&b.0));
    let half = flux / 2.0;
    let mut acc = 0.0;
    let mut hfr = r_ap;
    let mut prev_r = 0.0;
    for &(r, v) in &inside {
        let next = acc + (v - local_bg);
        if next >= half {
            let f = if next > acc { (half - acc) / (next - acc) } else { 0.0 };
            hfr = prev_r + f * (r - prev_r);
            break;
        }
        acc = next;
        prev_r = r;
    }
    let sigma_bg = f64::from(mesh.noise_at(cx, cy));
    let snr = if sigma_bg > 0.0 { flux / (sigma_bg * (inside.len() as f64).sqrt()) } else { 0.0 };
    let saturated = opts.saturation.is_some_and(|s| raw_peak >= s);
    Some(Star { x: cx, y: cy, flux, peak: peak - local_bg as f32, fwhm, hfr, eccentricity, theta, snr, saturated })
}

#[cfg(test)]
mod tests {
    use super::*;
    use astro_core::synth::{ExposureSpec, SensorModel, SkyModel, SynthStar, render};

    fn mono_sensor(w: usize, h: usize) -> SensorModel {
        SensorModel { cfa: None, channel_qe: [1.0; 3], hot_pixel_fraction: 0.0, ..SensorModel::dslr_like(w, h) }
    }

    fn grid_stars(w: usize, h: usize, step: f64, flux: f64) -> Vec<SynthStar> {
        let mut v = Vec::new();
        let mut y = step;
        let mut k = 0.0;
        while y < h as f64 - step / 2.0 {
            let mut x = step;
            while x < w as f64 - step / 2.0 {
                // Sub-pixel offsets that vary across the grid.
                v.push(SynthStar { x: x + 0.37 * k % 1.0, y: y + 0.61 * k % 1.0, flux_e_per_s: flux });
                k += 1.0;
                x += step;
            }
            y += step;
        }
        v
    }

    #[test]
    fn fwhm_hfr_and_positions_on_noiseless_gaussians() {
        let (w, h) = (400, 300);
        for fwhm in [2.0, 3.0, 5.0] {
            let sky = SkyModel {
                psf_fwhm_px: fwhm,
                sky_e_per_s: 2.0,
                vignetting: 0.0,
                gradient: (0.0, 0.0),
                ..Default::default()
            };
            let stars = grid_stars(w, h, 40.0, 200.0);
            let mut exp = ExposureSpec::light(60.0, 1);
            exp.noise = false;
            let img = render(&mono_sensor(w, h), &sky, &stars, &exp);
            let d = detect(&img, None, &DetectOptions::default());
            assert_eq!(d.stars.len(), stars.len(), "fwhm {fwhm}");
            assert!((d.quality.fwhm - fwhm).abs() < 0.05 * fwhm, "fwhm {fwhm}: got {}", d.quality.fwhm);
            // Half-flux radius of a Gaussian is FWHM/2.
            assert!((d.quality.hfr - fwhm / 2.0).abs() < 0.1 * fwhm, "hfr for {fwhm}: {}", d.quality.hfr);
            // Eccentricity magnifies tiny asymmetries: 0.15 is an axis ratio of 0.989.
            assert!(d.quality.eccentricity < 0.15, "{}", d.quality.eccentricity);
            for s in &d.stars {
                let t = stars.iter().min_by(|a, b| {
                    ((a.x - s.x).powi(2) + (a.y - s.y).powi(2)).total_cmp(&((b.x - s.x).powi(2) + (b.y - s.y).powi(2)))
                });
                let t = t.unwrap();
                assert!((t.x - s.x).abs() < 0.02 && (t.y - s.y).abs() < 0.02, "{t:?} vs {s:?}");
            }
        }
    }

    #[test]
    fn noisy_frame_and_hot_pixels() {
        let (w, h) = (600, 400);
        let sensor =
            SensorModel { cfa: None, channel_qe: [1.0; 3], hot_pixel_fraction: 1e-3, ..SensorModel::dslr_like(w, h) };
        let sky = SkyModel { psf_fwhm_px: 3.0, ..Default::default() };
        let stars = grid_stars(w, h, 50.0, 120.0);
        let img = render(&sensor, &sky, &stars, &ExposureSpec::light(120.0, 4));
        let d = detect(&img, None, &DetectOptions::default());
        // Every grid star found, and hot pixels rejected as too sharp.
        assert!(d.stars.len() >= stars.len() * 95 / 100, "{} of {}", d.stars.len(), stars.len());
        assert!(d.stars.len() <= stars.len() + 3, "{} spurious", d.stars.len() - stars.len());
        assert!((d.quality.fwhm - 3.0).abs() < 0.3, "{}", d.quality.fwhm);
        assert!(d.quality.snr > 10.0);
    }

    #[test]
    fn elongated_stars_report_eccentricity() {
        let (w, h) = (300, 200);
        let sky = SkyModel {
            psf_fwhm_px: 2.5,
            sky_e_per_s: 1.0,
            vignetting: 0.0,
            gradient: (0.0, 0.0),
            ..Default::default()
        };
        let stars = grid_stars(w, h, 50.0, 300.0);
        let mut exp = ExposureSpec::light(60.0, 3);
        exp.noise = false;
        exp.path = (0..16).map(|i| (i as f64 * 4.0 / 15.0, 0.0)).collect(); // 4 px trail along x
        let d = detect(&render(&mono_sensor(w, h), &sky, &stars, &exp), None, &DetectOptions::default());
        assert!(d.quality.eccentricity > 0.6, "{}", d.quality.eccentricity);
        assert!(d.stars.iter().all(|s| s.theta.abs() < 0.1 || (s.theta.abs() - std::f64::consts::PI).abs() < 0.1));
    }

    #[test]
    fn cfa_detection_reports_full_resolution() {
        let (w, h) = (600, 400);
        let sensor = SensorModel { hot_pixel_fraction: 0.0, ..SensorModel::dslr_like(w, h) };
        let sky = SkyModel { psf_fwhm_px: 4.0, ..Default::default() };
        let stars = grid_stars(w, h, 60.0, 400.0);
        let img = render(&sensor, &sky, &stars, &ExposureSpec::light(60.0, 9));
        let d = detect(&img, sensor.cfa, &DetectOptions::default());
        assert!(d.stars.len() >= stars.len() * 9 / 10, "{}", d.stars.len());
        // Binning a 4 px PSF by 2 adds the superpixel box; still close at full resolution.
        assert!((d.quality.fwhm - 4.0).abs() < 0.6, "{}", d.quality.fwhm);
        let s = d.stars[0];
        let t = stars
            .iter()
            .min_by(|a, b| ((a.x - s.x).hypot(a.y - s.y)).total_cmp(&(b.x - s.x).hypot(b.y - s.y)))
            .unwrap();
        assert!((t.x - s.x).hypot(t.y - s.y) < 0.2, "{t:?} {s:?}");
    }
}
