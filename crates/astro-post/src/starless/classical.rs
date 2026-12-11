//! Classical (model-free) star removal: detect → mask → multiscale inpainting.
//!
//! 1. **Detection.** astro-stars PSF measurements (position, FWHM, peak, flux) plus *compact
//!    small-scale sources*: connected regions where starlet layers 1–3 of the luminance exceed
//!    `k·σ` that are small, round (moment axis ratio ≤ 2.5) and whose small-scale peak dominates
//!    the large-scale level there (so nebula texture, which is a small modulation of a bright
//!    level, is not taken for stars).
//! 2. **Mask radius.** For a star of PSF σ and effective peak `P` (the larger of the measured
//!    peak and `flux/(2πσ²)`, which recovers saturated cores) over noise `N`, a Gaussian profile
//!    falls to `N/2` at `σ·√(2 ln(2P/N))`. The radius is `mask_scale · max(1.5·FWHM,
//!    1.25·that, min_radius) + 1`, capped at `max_radius`: real PSFs (Moffat wings, halos) are
//!    wider than Gaussian, hence the 1.25.
//! 3. **Fill.** Each plane is filled by a weighted Gaussian pyramid (push-pull / normalized
//!    convolution: masked and non-finite pixels have weight 0) solved coarse-to-fine; at every
//!    level the unknown pixels relax towards the harmonic (Laplace) interpolant of their
//!    neighbours, partially known coarse pixels being anchored by their known fraction. This is
//!    a cascadic multigrid for the membrane fill: holes get the smoothest surface matching the
//!    surrounding nebula/background, so there are no dark holes and gradients run through.
//! 4. **Texture.** Gaussian noise of the plane's measured σ (× `noise`) is added inside the mask
//!    so filled areas don't look smoother than their surroundings, and the fill is feathered into
//!    the original over the outer quarter of each radius.

use std::sync::atomic::AtomicBool;

use astro_core::Image;
use astro_core::rng::Rng;
use rayon::prelude::*;

use super::{Progress, StarRemoveParams, StarRemover, check_cancel};
use crate::starlet::{estimate_noise, layer_noise_factor, starlet_forward};
use crate::util::{fill_non_finite, luminance, robust_location_scale};
use crate::{PostError, Result};

/// Model-free star removal.
#[derive(Clone, Debug)]
pub struct ClassicalRemover {
    pub mask_scale: f64,
    pub detection_sigma: f64,
    pub min_radius: f64,
    pub max_radius: f64,
    pub noise: f64,
    /// Seed of the synthetic noise (results are deterministic).
    pub seed: u64,
}

impl ClassicalRemover {
    pub fn from_params(p: &StarRemoveParams) -> Self {
        Self {
            mask_scale: p.mask_scale,
            detection_sigma: p.detection_sigma,
            min_radius: p.min_radius,
            max_radius: p.max_radius,
            noise: p.noise,
            seed: 0x0005_eed5,
        }
    }
}

impl Default for ClassicalRemover {
    fn default() -> Self {
        Self::from_params(&StarRemoveParams::default())
    }
}

/// A masked disc.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Disc {
    pub x: f64,
    pub y: f64,
    pub r: f64,
}

impl ClassicalRemover {
    fn radius(&self, r: f64, cap: f64) -> f64 {
        (self.mask_scale * r.max(self.min_radius) + 1.0).min(cap)
    }

    /// Stars to remove, as discs.
    pub fn find_stars(&self, img: &Image, cancel: &AtomicBool) -> Result<Vec<Disc>> {
        let (w, h) = (img.width(), img.height());
        let cap = self.max_radius.min(0.25 * w.min(h) as f64).max(self.min_radius.min(self.max_radius));
        let opts = astro_stars::DetectOptions {
            sigma: self.detection_sigma,
            border: 2,
            max_stars: 100_000,
            max_fwhm: 40.0,
            min_fwhm: 0.5,
            ..Default::default()
        };
        let det = astro_stars::detect(img, None, &opts);
        let noise = det.quality.noise.max(1e-12);
        let mut discs: Vec<Disc> = det
            .stars
            .iter()
            .filter(|s| s.x.is_finite() && s.y.is_finite() && s.fwhm.is_finite() && s.fwhm > 0.0)
            .map(|s| {
                let sigma = s.fwhm / astro_stars::FWHM_PER_SIGMA;
                let peak = f64::from(s.peak).max(s.flux / (std::f64::consts::TAU * sigma * sigma));
                let r_noise =
                    if peak > 0.5 * noise { 1.25 * sigma * (2.0 * (2.0 * peak / noise).ln()).sqrt() } else { 0.0 };
                Disc { x: s.x, y: s.y, r: self.radius((1.5 * s.fwhm).max(r_noise), cap) }
            })
            .collect();
        check_cancel(cancel)?;
        discs.extend(self.compact_sources(img, cap)?);
        Ok(discs)
    }

    /// Compact, round, dominant small-scale sources that astro-stars rejects (saturated,
    /// blended, very faint stars, stars on bright nebulosity): local maxima of starlet layers
    /// 1–2 of the luminance above `k·σ`, whose half-maximum extents in the four axis
    /// directions are similar (round) and whose small-scale peak is at least a quarter of the
    /// smooth level above the background there (nebula texture is a small modulation of a
    /// bright level).
    fn compact_sources(&self, img: &Image, cap: f64) -> Result<Vec<Disc>> {
        let (w, h) = (img.width(), img.height());
        let mut lum = luminance(img);
        fill_non_finite(&mut lum);
        let levels = 2;
        let s = starlet_forward(&lum, w, h, levels);
        let sigma = f64::from(robust_location_scale(&s.layers[0]).1) / layer_noise_factor(0);
        if !sigma.is_finite() {
            return Ok(Vec::new());
        }
        let sum_sigma = (0..levels).map(|j| layer_noise_factor(j).powi(2)).sum::<f64>().sqrt() * sigma;
        let t = (self.detection_sigma * sum_sigma).max(1e-12) as f32;
        let bg = robust_location_scale(&s.residual).0;
        let detail: Vec<f32> = s.layers[0].par_iter().zip(s.layers[1].par_iter()).map(|(a, b)| a + b).collect();
        let d = &detail;
        let maxima: Vec<(usize, usize, f32)> = (1..h.saturating_sub(1))
            .into_par_iter()
            .flat_map_iter(|y| {
                (1..w - 1).filter_map(move |x| {
                    let i = y * w + x;
                    let v = d[i];
                    if v <= t {
                        return None;
                    }
                    let before = [d[i - w - 1], d[i - w], d[i - w + 1], d[i - 1]];
                    let after = [d[i + 1], d[i + w - 1], d[i + w], d[i + w + 1]];
                    (before.iter().all(|&m| v > m) && after.iter().all(|&m| v >= m)).then_some((x, y, v))
                })
            })
            .collect();
        let limit = cap.ceil() as usize;
        let noise = sigma.max(1e-12);
        let out = maxima
            .par_iter()
            .filter_map(|&(x, y, p)| {
                let half = 0.5 * p;
                let walk = |dx: isize, dy: isize| -> f64 {
                    let mut k = 0usize;
                    loop {
                        let (xx, yy) = (x as isize + dx * (k as isize + 1), y as isize + dy * (k as isize + 1));
                        if xx < 0 || yy < 0 || xx >= w as isize || yy >= h as isize || k >= limit {
                            break;
                        }
                        if d[yy as usize * w + xx as usize] < half {
                            break;
                        }
                        k += 1;
                    }
                    k as f64 + 0.5
                };
                let hw = [walk(1, 0), walk(-1, 0), walk(0, 1), walk(0, -1)];
                let (lo, hi) = hw.iter().fold((f64::INFINITY, 0f64), |a, &v| (a.0.min(v), a.1.max(v)));
                if hi > 3.0 * lo {
                    return None; // elongated: filament edge, not a star
                }
                let level = s.residual[y * w + x] - bg;
                if p < 0.25 * level {
                    return None;
                }
                let fwhm = hw.iter().sum::<f64>() / 2.0;
                let sig = fwhm / astro_stars::FWHM_PER_SIGMA;
                let peak = f64::from(p) / 0.7;
                let r_noise =
                    if peak > 0.5 * noise { 1.25 * sig * (2.0 * (2.0 * peak / noise).ln()).sqrt() } else { 0.0 };
                Some(Disc { x: x as f64, y: y as f64, r: self.radius((1.5 * fwhm).max(r_noise), cap) })
            })
            .collect();
        Ok(out)
    }
}

#[inline]
fn smoothstep(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Blend weight of the fill (1 inside, feathered over the outer quarter, 0 outside).
pub fn paint_discs(discs: &[Disc], w: usize, h: usize) -> Vec<f32> {
    let mut by_y: Vec<Disc> = discs.to_vec();
    by_y.sort_by(|a, b| (a.y - a.r).total_cmp(&(b.y - b.r)));
    let mut alpha = vec![0f32; w * h];
    alpha.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        let yf = y as f64;
        for d in by_y.iter().take_while(|d| d.y - d.r <= yf).filter(|d| d.y + d.r >= yf) {
            let dy = yf - d.y;
            let half = (d.r * d.r - dy * dy).max(0.0).sqrt();
            let x0 = (d.x - half).floor().max(0.0) as usize;
            let x1 = (((d.x + half).ceil().max(0.0)) as usize + 1).min(w);
            let edge = (0.25 * d.r).max(1.5);
            for (x, v) in row.iter_mut().enumerate().take(x1).skip(x0) {
                let dist = (x as f64 - d.x).hypot(dy);
                if dist < d.r {
                    *v = v.max(smoothstep(((d.r - dist) / edge) as f32));
                }
            }
        }
    });
    alpha
}

/// One pyramid level: premultiplied values and weights.
struct Level {
    w: usize,
    h: usize,
    /// Σ k·v·m over the footprint, normalized by Σ k.
    v: Vec<f32>,
    /// Σ k·m normalized by Σ k: the known fraction in `[0, 1]`.
    m: Vec<f32>,
}

fn downsample(l: &Level) -> Level {
    let (w2, h2) = (l.w.div_ceil(2), l.h.div_ceil(2));
    const K: [f32; 3] = [0.25, 0.5, 0.25];
    let mut v = vec![0f32; w2 * h2];
    let mut m = vec![0f32; w2 * h2];
    v.par_chunks_mut(w2).zip(m.par_chunks_mut(w2)).enumerate().for_each(|(y2, (vr, mr))| {
        for x2 in 0..w2 {
            let (mut sv, mut sm, mut sk) = (0f32, 0f32, 0f32);
            for (dy, ky) in K.iter().enumerate() {
                let y = (2 * y2 + dy) as isize - 1;
                if y < 0 || y >= l.h as isize {
                    continue;
                }
                for (dx, kx) in K.iter().enumerate() {
                    let x = (2 * x2 + dx) as isize - 1;
                    if x < 0 || x >= l.w as isize {
                        continue;
                    }
                    let i = y as usize * l.w + x as usize;
                    let k = ky * kx;
                    sv += k * l.v[i];
                    sm += k * l.m[i];
                    sk += k;
                }
            }
            vr[x2] = sv / sk;
            mr[x2] = sm / sk;
        }
    });
    Level { w: w2, h: h2, v, m }
}

/// Bilinear upsampling of a coarse plane (`cw × ch`) to `w × h`; coarse pixel X sits at 2X.
fn upsample(c: &[f32], cw: usize, ch: usize, w: usize, h: usize) -> Vec<f32> {
    let mut out = vec![0f32; w * h];
    out.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        let fy = (y as f32 / 2.0).min((ch - 1) as f32);
        let y0 = fy.floor() as usize;
        let y1 = (y0 + 1).min(ch - 1);
        let ty = fy - y0 as f32;
        for (x, o) in row.iter_mut().enumerate() {
            let fx = (x as f32 / 2.0).min((cw - 1) as f32);
            let x0 = fx.floor() as usize;
            let x1 = (x0 + 1).min(cw - 1);
            let tx = fx - x0 as f32;
            let a = c[y0 * cw + x0] * (1.0 - tx) + c[y0 * cw + x1] * tx;
            let b = c[y1 * cw + x0] * (1.0 - tx) + c[y1 * cw + x1] * tx;
            *o = a * (1.0 - ty) + b * ty;
        }
    });
    out
}

/// Relax the free pixels (`m < 1`) towards `m·known + (1 − m)·mean4(f)` (Jacobi).
fn relax(f: &mut [f32], l: &Level, free: &[usize], iterations: usize) {
    let (w, h) = (l.w, l.h);
    for _ in 0..iterations {
        let fr = &*f;
        let new: Vec<f32> = free
            .par_iter()
            .map(|&i| {
                let (x, y) = (i % w, i / w);
                let (mut s, mut n) = (0f32, 0f32);
                if x > 0 {
                    s += fr[i - 1];
                    n += 1.0;
                }
                if x + 1 < w {
                    s += fr[i + 1];
                    n += 1.0;
                }
                if y > 0 {
                    s += fr[i - w];
                    n += 1.0;
                }
                if y + 1 < h {
                    s += fr[i + w];
                    n += 1.0;
                }
                let mean = if n > 0.0 { s / n } else { fr[i] };
                let m = l.m[i];
                if m > 1e-6 { m * (l.v[i] / m) + (1.0 - m) * mean } else { mean }
            })
            .collect();
        for (&i, v) in free.iter().zip(new) {
            f[i] = v;
        }
    }
}

/// Fill the samples with `known[i] == false` from their surroundings (membrane interpolation,
/// solved coarse-to-fine). Known samples are returned unchanged. Needs at least one known sample.
pub fn inpaint(values: &[f32], known: &[bool], w: usize, h: usize, cancel: &AtomicBool) -> Result<Vec<f32>> {
    let n = w * h;
    if values.len() != n || known.len() != n || n == 0 {
        return Err(PostError::InvalidInput("inpaint: plane size mismatch".into()));
    }
    if !known.iter().any(|k| *k) {
        return Ok(values.to_vec());
    }
    let mut levels = vec![Level {
        w,
        h,
        v: values.par_iter().zip(known.par_iter()).map(|(&v, &k)| if k { v } else { 0.0 }).collect(),
        m: known.par_iter().map(|&k| if k { 1.0 } else { 0.0 }).collect(),
    }];
    // Coarsen until every pixel of a level sees some known data.
    loop {
        let last = &levels[levels.len() - 1];
        if last.m.iter().all(|&m| m > 1e-4) || last.w.max(last.h) <= 2 {
            break;
        }
        let next = downsample(last);
        levels.push(next);
    }
    check_cancel(cancel)?;
    let top = &levels[levels.len() - 1];
    let fallback = {
        let (sv, sm) =
            top.v.iter().zip(&top.m).fold((0f64, 0f64), |a, (&v, &m)| (a.0 + f64::from(v), a.1 + f64::from(m)));
        if sm > 0.0 { (sv / sm) as f32 } else { 0.0 }
    };
    let mut f: Vec<f32> = top.v.iter().zip(&top.m).map(|(&v, &m)| if m > 1e-4 { v / m } else { fallback }).collect();
    for li in (0..levels.len()).rev() {
        let l = &levels[li];
        if li + 1 < levels.len() {
            let c = &levels[li + 1];
            let up = upsample(&f, c.w, c.h, l.w, l.h);
            f = up
                .par_iter()
                .zip(l.v.par_iter().zip(l.m.par_iter()))
                .map(|(&u, (&v, &m))| if m > 1e-6 { v + (1.0 - m) * u } else { u })
                .collect();
        }
        let free: Vec<usize> = l.m.par_iter().enumerate().filter(|(_, m)| **m < 0.999).map(|(i, _)| i).collect();
        relax(&mut f, l, &free, if li == 0 { 24 } else { 10 });
        check_cancel(cancel)?;
    }
    // Known samples exactly as given.
    f.par_iter_mut().zip(values.par_iter().zip(known.par_iter())).for_each(|(o, (&v, &k))| {
        if k {
            *o = v;
        }
    });
    Ok(f)
}

/// A connected region of masked pixels with its bounding box (`x0..x1`, `y0..y1`).
#[derive(Clone, Debug)]
pub struct HoleComponent {
    pub pixels: Vec<usize>,
    pub x0: usize,
    pub x1: usize,
    pub y0: usize,
    pub y1: usize,
}

/// 4-connected components of `alpha > 0`.
pub fn hole_components(alpha: &[f32], w: usize, h: usize) -> Vec<HoleComponent> {
    let mut seen: Vec<bool> = alpha.par_iter().map(|&a| a <= 0.0).collect();
    let mut out = Vec::new();
    let mut stack = Vec::new();
    for start in 0..w * h {
        if seen[start] {
            continue;
        }
        seen[start] = true;
        stack.push(start);
        let mut c = HoleComponent { pixels: Vec::new(), x0: usize::MAX, x1: 0, y0: usize::MAX, y1: 0 };
        while let Some(i) = stack.pop() {
            let (x, y) = (i % w, i / w);
            c.pixels.push(i);
            c.x0 = c.x0.min(x);
            c.x1 = c.x1.max(x + 1);
            c.y0 = c.y0.min(y);
            c.y1 = c.y1.max(y + 1);
            let mut push = |j: usize| {
                if !seen[j] {
                    seen[j] = true;
                    stack.push(j);
                }
            };
            if x > 0 {
                push(i - 1);
            }
            if x + 1 < w {
                push(i + 1);
            }
            if y > 0 {
                push(i - w);
            }
            if y + 1 < h {
                push(i + w);
            }
        }
        out.push(c);
    }
    out
}

/// Robust least-squares quadratic surface `[1, u, v, u², uv, v²]` through `(u, v, value)`.
fn fit_quadratic(pts: &[(f64, f64, f64)]) -> Option<[f64; 6]> {
    let basis = |u: f64, v: f64| [1.0, u, v, u * u, u * v, v * v];
    let solve = |use_pt: &dyn Fn(usize) -> bool| -> Option<[f64; 6]> {
        let mut a = [0f64; 36];
        let mut b = [0f64; 6];
        let mut n = 0;
        for (k, &(u, v, z)) in pts.iter().enumerate() {
            if !use_pt(k) {
                continue;
            }
            n += 1;
            let f = basis(u, v);
            for i in 0..6 {
                b[i] += f[i] * z;
                for j in 0..6 {
                    a[i * 6 + j] += f[i] * f[j];
                }
            }
        }
        if n < 12 {
            return None;
        }
        let x = crate::linalg::lu_solve(&a, 6, &b, 1)?;
        let mut c = [0f64; 6];
        c.copy_from_slice(&x[..6]);
        c.iter().all(|v| v.is_finite()).then_some(c)
    };
    let c0 = solve(&|_| true)?;
    let eval = |c: &[f64; 6], u: f64, v: f64| basis(u, v).iter().zip(c).map(|(f, c)| f * c).sum::<f64>();
    let mut res: Vec<f32> = pts.iter().map(|&(u, v, z)| (z - eval(&c0, u, v)).abs() as f32).collect();
    let mut sorted = res.clone();
    let mad = f64::from(astro_core::stats::median_in_place(&mut sorted)) * astro_core::stats::MAD_TO_SIGMA;
    let lim = (3.0 * mad).max(1e-12) as f32;
    res.iter_mut().for_each(|r| *r = if *r <= lim { 1.0 } else { 0.0 });
    solve(&|k| res[k] > 0.0).or(Some(c0))
}

/// Fill each hole component from its surroundings: a robust quadratic surface fitted to the
/// known pixels of the component's bounding box grown by a ring (half the equivalent radius,
/// at least 3 px) carries the local nebula curvature; the fit residuals are filled
/// harmonically ([`inpaint`]) so the fill meets the boundary continuously; the result is
/// clamped to the range of the ring values. Components without enough known pixels keep the
/// `global` fill.
pub fn fill_components(
    plane: &[f32],
    known: &[bool],
    comps: &[HoleComponent],
    mut global: Vec<f32>,
    w: usize,
    cancel: &AtomicBool,
) -> Result<Vec<f32>> {
    let h = plane.len() / w.max(1);
    let fills: Vec<Option<Vec<f32>>> = comps
        .par_iter()
        .map(|c| -> Result<Option<Vec<f32>>> {
            check_cancel(cancel)?;
            let r_eq = (c.pixels.len() as f64 / std::f64::consts::PI).sqrt();
            let ring = (0.5 * r_eq).ceil().max(3.0) as usize;
            let (x0, y0) = (c.x0.saturating_sub(ring), c.y0.saturating_sub(ring));
            let (x1, y1) = ((c.x1 + ring).min(w), (c.y1 + ring).min(h));
            let (bw, bh) = (x1 - x0, y1 - y0);
            let (cx, cy) = (0.5 * (x0 + x1) as f64, 0.5 * (y0 + y1) as f64);
            let sc = 0.5 * bw.max(bh) as f64;
            let mut vals = vec![0f32; bw * bh];
            let mut kn = vec![false; bw * bh];
            let mut pts = Vec::new();
            let (mut vmin, mut vmax) = (f32::INFINITY, f32::NEG_INFINITY);
            for ly in 0..bh {
                for lx in 0..bw {
                    let g = (y0 + ly) * w + x0 + lx;
                    if known[g] {
                        let v = plane[g];
                        vals[ly * bw + lx] = v;
                        kn[ly * bw + lx] = true;
                        vmin = vmin.min(v);
                        vmax = vmax.max(v);
                        pts.push((((x0 + lx) as f64 - cx) / sc, ((y0 + ly) as f64 - cy) / sc, f64::from(v)));
                    }
                }
            }
            let Some(q) = fit_quadratic(&pts) else { return Ok(None) };
            let qv = |x: usize, y: usize| -> f32 {
                let (u, v) = ((x as f64 - cx) / sc, (y as f64 - cy) / sc);
                (q[0] + q[1] * u + q[2] * v + q[3] * u * u + q[4] * u * v + q[5] * v * v) as f32
            };
            for ly in 0..bh {
                for lx in 0..bw {
                    if kn[ly * bw + lx] {
                        vals[ly * bw + lx] -= qv(x0 + lx, y0 + ly);
                    }
                }
            }
            let res = inpaint(&vals, &kn, bw, bh, cancel)?;
            Ok(Some(
                c.pixels
                    .iter()
                    .map(|&g| {
                        let (x, y) = (g % w, g / w);
                        (qv(x, y) + res[(y - y0) * bw + x - x0]).clamp(vmin, vmax)
                    })
                    .collect(),
            ))
        })
        .collect::<Result<_>>()?;
    for (c, f) in comps.iter().zip(fills) {
        if let Some(f) = f {
            for (&g, v) in c.pixels.iter().zip(f) {
                global[g] = v;
            }
        }
    }
    Ok(global)
}

impl StarRemover for ClassicalRemover {
    fn name(&self) -> &'static str {
        "classical"
    }

    fn remove(&self, img: &Image, progress: Progress<'_>, cancel: &AtomicBool) -> Result<Image> {
        let (w, h, c) = (img.width(), img.height(), img.channels());
        if w < 16 || h < 16 {
            return Err(PostError::InvalidInput(format!("image too small for star removal ({w}x{h})")));
        }
        progress(0.0);
        let discs = self.find_stars(img, cancel)?;
        check_cancel(cancel)?;
        progress(0.25);
        let alpha = paint_discs(&discs, w, h);
        let comps = hole_components(&alpha, w, h);
        let mut out = img.clone();
        for ch in 0..c {
            let plane = img.plane(ch);
            let known: Vec<bool> =
                plane.par_iter().zip(alpha.par_iter()).map(|(v, &a)| v.is_finite() && a <= 0.0).collect();
            let global = inpaint(plane, &known, w, h, cancel)?;
            let fill = fill_components(plane, &known, &comps, global, w, cancel)?;
            let mut filled_nan = plane.to_vec();
            fill_non_finite(&mut filled_nan);
            let sigma = (estimate_noise(&filled_nan, w, h) * self.noise) as f32;
            let sigma = if sigma.is_finite() { sigma } else { 0.0 };
            let seed = self.seed ^ (ch as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
            out.plane_mut(ch).par_chunks_mut(w).enumerate().for_each(|(y, row)| {
                let mut rng = Rng::with_stream(seed, y as u64);
                for (x, o) in row.iter_mut().enumerate() {
                    let i = y * w + x;
                    let a = alpha[i];
                    if a > 0.0 && o.is_finite() {
                        let fv = fill[i] + if sigma > 0.0 { sigma * rng.gaussian() as f32 } else { 0.0 };
                        *o = *o * (1.0 - a) + fv * a;
                    }
                }
            });
            check_cancel(cancel)?;
            progress(0.25 + 0.75 * (ch + 1) as f64 / c as f64);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::scene;
    use super::super::{StarRemoveParams, remove_stars};
    use super::*;

    #[test]
    fn inpaint_reproduces_plane_and_harmonic_fill() {
        let (w, h) = (90, 70);
        let plane: Vec<f32> = (0..w * h).map(|i| 0.1 + 0.002 * (i % w) as f32 + 0.001 * (i / w) as f32).collect();
        let mut known = vec![true; w * h];
        for y in 20..50 {
            for x in 30..60 {
                known[y * w + x] = false;
            }
        }
        let f = inpaint(&plane, &known, w, h, &AtomicBool::new(false)).unwrap();
        let err = plane.iter().zip(&f).map(|(a, b)| (a - b).abs()).fold(0f32, f32::max);
        assert!(err < 2e-3, "linear ramp error {err}");
        // Cancel stops.
        assert!(matches!(inpaint(&plane, &known, w, h, &AtomicBool::new(true)), Err(PostError::Cancelled)));
    }

    fn rms(v: &[f64]) -> f64 {
        (v.iter().map(|x| x * x).sum::<f64>() / v.len().max(1) as f64).sqrt()
    }

    fn correlation(a: &[f64], b: &[f64]) -> f64 {
        let n = a.len() as f64;
        let (ma, mb) = (a.iter().sum::<f64>() / n, b.iter().sum::<f64>() / n);
        let cov: f64 = a.iter().zip(b).map(|(x, y)| (x - ma) * (y - mb)).sum();
        let va: f64 = a.iter().map(|x| (x - ma).powi(2)).sum();
        let vb: f64 = b.iter().map(|y| (y - mb).powi(2)).sum();
        cov / (va * vb).sqrt()
    }

    fn check_scene(channels: usize, stretched: bool) {
        let (w, h) = (320, 240);
        let noise = 0.002;
        let mut sc = scene(w, h, channels, 3.2, noise, 11 + channels as u64);
        let mut noise_eff = noise;
        if stretched {
            // A monotone stretch of both truth and observation (gamma 0.5), like a stretched image.
            for im in [&mut sc.truth, &mut sc.observed] {
                im.data_mut().iter_mut().for_each(|v| *v = v.max(0.0).sqrt());
            }
            // Noise after the stretch at the typical level ≈ σ / (2√bg).
            noise_eff = noise / (2.0 * 0.04f64.sqrt());
        }
        let p = StarRemoveParams { noise: 0.0, ..Default::default() };
        let r = remove_stars(&sc.observed, &p, &|_| {}, &AtomicBool::new(false)).unwrap();
        let s = &r.starless;
        for c in 0..channels {
            // Residual at star positions (5×5 core) against the noise-free truth.
            let mut res = Vec::new();
            for &(sx, sy, _) in &sc.stars {
                for dy in -2i64..=2 {
                    for dx in -2i64..=2 {
                        let (x, y) = ((sx.round() as i64 + dx) as usize, (sy.round() as i64 + dy) as usize);
                        res.push(f64::from(s.get(x, y, c) - sc.truth.get(x, y, c)));
                    }
                }
            }
            let rr = rms(&res);
            assert!(rr < 2.0 * noise_eff, "ch {c}: residual RMS {rr:.5} vs noise {noise_eff:.5}");
            // No dark holes: no systematic darkening, and no pixel far below the truth (the worst
            // case is a star right on the crest of the narrow σ = 6 px filament, which a smooth
            // fill rounds off slightly).
            let mean = res.iter().sum::<f64>() / res.len() as f64;
            assert!(mean.abs() < noise_eff, "ch {c}: mean core residual {mean:.5}");
            let worst = res.iter().copied().fold(f64::INFINITY, f64::min);
            assert!(worst > -7.0 * noise_eff, "ch {c}: hole {worst:.5}");
            // Nebula structure preserved: correlation with truth over the image (subsampled).
            let a: Vec<f64> = (0..w * h).step_by(7).map(|i| f64::from(s.plane(c)[i])).collect();
            let b: Vec<f64> = (0..w * h).step_by(7).map(|i| f64::from(sc.truth.plane(c)[i])).collect();
            let corr = correlation(&a, &b);
            assert!(corr > 0.97, "ch {c}: correlation {corr:.4}");
            let a0: Vec<f64> = (0..w * h).step_by(7).map(|i| f64::from(sc.observed.plane(c)[i])).collect();
            assert!(corr > correlation(&a0, &b), "removal did not bring the image closer to the truth");
        }
        // Stars visible before, gone after: detection count.
        let det = |im: &Image| astro_stars::detect(im, None, &astro_stars::DetectOptions::default()).stars.len();
        let (n0, n1) = (det(&sc.observed), det(s));
        assert!(n1 * 10 <= n0.max(1), "stars {n0} → {n1}");
    }

    #[test]
    fn removes_stars_mono_linear() {
        check_scene(1, false);
    }

    #[test]
    fn removes_stars_rgb_linear() {
        check_scene(3, false);
    }

    #[test]
    fn removes_stars_mono_stretched() {
        check_scene(1, true);
    }

    #[test]
    fn noise_texture_and_nan_preserved() {
        let mut sc = scene(200, 150, 1, 3.0, 0.002, 21);
        sc.observed.plane_mut(0)[5] = f32::NAN;
        let r = remove_stars(&sc.observed, &StarRemoveParams::default(), &|_| {}, &AtomicBool::new(false)).unwrap();
        assert!(r.starless.plane(0)[5].is_nan());
        // With texture, the filled areas carry noise of about the right size.
        let alpha = paint_discs(
            &ClassicalRemover::default().find_stars(&sc.observed, &AtomicBool::new(false)).unwrap(),
            200,
            150,
        );
        let res: Vec<f64> = (0..200 * 150)
            .filter(|&i| alpha[i] >= 1.0)
            .map(|i| f64::from(r.starless.plane(0)[i] - sc.truth.plane(0)[i]))
            .collect();
        let rr = rms(&res);
        assert!(rr > 0.6 * sc.noise && rr < 2.0 * sc.noise, "textured residual {rr}");
    }

    /// Timing on a 24 MP RGB frame: `cargo test -p astro-post --release -- --ignored perf_24mp --nocapture`.
    #[test]
    #[ignore]
    fn perf_24mp() {
        let (w, h) = (6000, 4000);
        let mut rng = Rng::new(1);
        let mut img = Image::new(w, h, 3);
        for c in 0..3 {
            let p = img.plane_mut(c);
            for (i, v) in p.iter_mut().enumerate() {
                *v = 0.02 + 0.01 * (i % w) as f32 / w as f32 + (0.002 * rng.gaussian()) as f32;
            }
            let mut srng = Rng::new(2);
            for _ in 0..4000 {
                let (sx, sy, a) =
                    (srng.range(10.0, w as f64 - 10.0), srng.range(10.0, h as f64 - 10.0), srng.range(0.02, 0.8));
                for y in (sy as usize - 8)..(sy as usize + 8) {
                    for x in (sx as usize - 8)..(sx as usize + 8) {
                        let r2 = (x as f64 - sx).powi(2) + (y as f64 - sy).powi(2);
                        p[y * w + x] += (a * (-r2 / 3.6).exp()) as f32;
                    }
                }
            }
        }
        let t = std::time::Instant::now();
        let r = ClassicalRemover::default();
        let d = r.find_stars(&img, &AtomicBool::new(false)).unwrap();
        eprintln!("detect: {:.2} s, {} discs", t.elapsed().as_secs_f64(), d.len());
        let t = std::time::Instant::now();
        let _ = r.remove(&img, &|_| {}, &AtomicBool::new(false)).unwrap();
        eprintln!("full removal: {:.2} s", t.elapsed().as_secs_f64());
    }
}
