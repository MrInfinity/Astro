//! Sky registration for wide-angle frames from a fixed tripod.
//!
//! 1. **Coarse match.** Without a prediction, [`astro_register::register`] (triangle
//!    asterisms + RANSAC) finds an affine approximation, with a match tolerance scaled to the
//!    image size: across a wide field the sky motion is far from affine, so the default 2 px
//!    tolerance of the deep-sky pipeline finds too few consistent pairs.
//! 2. **Homography.** Pairs are re-collected as mutual nearest neighbours around the current
//!    prediction with a shrinking tolerance, and a homography is fitted to them (with robust
//!    trimming of outliers) at each step.
//! 3. **Distortion grid.** The remaining residuals (lens distortion, refraction) are modelled by
//!    a smoothing thin-plate spline whose smoothing is chosen by 5-fold cross-validation; it is
//!    kept only if it clearly lowers the residuals.
//!
//! Pairs that do not move although the model says the sky moved there by more than 2 px are
//! dropped as static sources (hot pixels, lights on the ground that leaked into the sky mask).

use astro_core::geom::Transform;
use astro_register::{MatchOptions, TransformModel};
use astro_stars::Star;
use serde::{Deserialize, Serialize};

use crate::warp::{Homography, ResidualGrid, Tps, WarpModel};

/// Settings for [`align`].
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct AlignOptions {
    /// Coarse match tolerance in pixels; `None` scales it to the image diagonal (0.25 %,
    /// 3–25 px).
    pub coarse_tolerance_px: Option<f64>,
    /// Tolerance of the final pair collection.
    pub final_tolerance_px: f64,
    /// Minimum matched pairs.
    pub min_inliers: usize,
    /// Fit a thin-plate distortion grid on top of the homography.
    pub distortion_grid: bool,
}

impl Default for AlignOptions {
    fn default() -> Self {
        Self { coarse_tolerance_px: None, final_tolerance_px: 2.5, min_inliers: 12, distortion_grid: true }
    }
}

impl AlignOptions {
    pub fn coarse_tolerance(&self, w: usize, h: usize) -> f64 {
        self.coarse_tolerance_px
            .filter(|t| t.is_finite() && *t > 0.0)
            .unwrap_or_else(|| (0.0025 * ((w * w + h * h) as f64).sqrt()).clamp(3.0, 25.0))
    }
}

/// Result of [`align`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SkyAlignment {
    /// Reference pixel → frame pixel.
    pub model: WarpModel,
    pub inliers: usize,
    /// RMS residual of the pairs under the homography alone (frame pixels).
    pub rms_homography_px: f64,
    /// RMS residual under the final model (with the grid, when kept).
    pub rms_px: f64,
    /// Pairs dropped because they did not move with the sky.
    pub static_rejected: usize,
    /// Sky rotation at the image centre, frame relative to reference (degrees).
    pub rotation_deg: f64,
    /// Sky shift at the image centre (pixels).
    pub shift_px: f64,
}

fn affine_to_homography(t: &Transform) -> Option<Homography> {
    match t {
        Transform::Affine(c) => Some(Homography([c[1], c[2], c[0], c[4], c[5], c[3], 0.0, 0.0, 1.0])),
        Transform::Poly2(_) => None,
    }
}

/// Uniform bucket grid over points for radius queries.
struct Buckets {
    cell: f64,
    nx: usize,
    ny: usize,
    cells: Vec<Vec<u32>>,
}

impl Buckets {
    fn new(pts: &[(f64, f64)], cell: f64, w: usize, h: usize) -> Self {
        let cell = cell.max(1.0);
        let nx = (w as f64 / cell).ceil() as usize + 3;
        let ny = (h as f64 / cell).ceil() as usize + 3;
        let mut cells = vec![Vec::new(); nx * ny];
        for (i, p) in pts.iter().enumerate() {
            if let Some(c) = Self::index(cell, nx, ny, p.0, p.1) {
                cells[c].push(i as u32);
            }
        }
        Self { cell, nx, ny, cells }
    }
    fn index(cell: f64, nx: usize, ny: usize, x: f64, y: f64) -> Option<usize> {
        let (cx, cy) = ((x / cell).floor() + 1.0, (y / cell).floor() + 1.0);
        (cx >= 0.0 && cy >= 0.0 && (cx as usize) < nx && (cy as usize) < ny).then(|| cy as usize * nx + cx as usize)
    }
    /// Nearest point within `r` (r ≤ cell).
    fn nearest(&self, pts: &[(f64, f64)], x: f64, y: f64, r: f64) -> Option<(usize, f64)> {
        let (cx, cy) = ((x / self.cell).floor() as isize + 1, (y / self.cell).floor() as isize + 1);
        let mut best: Option<(usize, f64)> = None;
        for dy in -1..=1 {
            for dx in -1..=1 {
                let (gx, gy) = (cx + dx, cy + dy);
                if gx < 0 || gy < 0 || gx as usize >= self.nx || gy as usize >= self.ny {
                    continue;
                }
                for &i in &self.cells[gy as usize * self.nx + gx as usize] {
                    let p = pts[i as usize];
                    let d2 = (p.0 - x).powi(2) + (p.1 - y).powi(2);
                    if d2 <= r * r && best.is_none_or(|b| d2 < b.1) {
                        best = Some((i as usize, d2));
                    }
                }
            }
        }
        best
    }
}

struct Pairs {
    r: Vec<(f64, f64)>,
    f: Vec<(f64, f64)>,
    statics: usize,
}

/// Mutual nearest neighbours between predicted reference stars and frame stars.
fn collect(
    rp: &[(f64, f64)],
    fp: &[(f64, f64)],
    fb: &Buckets,
    rb_pred: &Buckets,
    pred: &[(f64, f64)],
    tol: f64,
) -> Pairs {
    let mut out = Pairs { r: Vec::new(), f: Vec::new(), statics: 0 };
    for (i, &p) in pred.iter().enumerate() {
        let Some((j, _)) = fb.nearest(fp, p.0, p.1, tol) else { continue };
        let Some((back, _)) = rb_pred.nearest(pred, fp[j].0, fp[j].1, tol) else { continue };
        if back != i {
            continue;
        }
        let (r, f) = (rp[i], fp[j]);
        let moved = ((p.0 - r.0).powi(2) + (p.1 - r.1).powi(2)).sqrt();
        let still = ((f.0 - r.0).powi(2) + (f.1 - r.1).powi(2)).sqrt();
        if moved > 2.0 && still < 0.5 {
            out.statics += 1;
            continue;
        }
        out.r.push(r);
        out.f.push(f);
    }
    out
}

fn residuals(model: &WarpModel, r: &[(f64, f64)], f: &[(f64, f64)]) -> Vec<f64> {
    r.iter()
        .zip(f)
        .map(|(a, b)| {
            let p = model.map(a.0, a.1);
            ((p.0 - b.0).powi(2) + (p.1 - b.1).powi(2)).sqrt()
        })
        .collect()
}

fn rms(v: &[f64]) -> f64 {
    if v.is_empty() { 0.0 } else { (v.iter().map(|x| x * x).sum::<f64>() / v.len() as f64).sqrt() }
}

fn median(v: &[f64]) -> f64 {
    let mut s = v.to_vec();
    s.sort_by(f64::total_cmp);
    if s.is_empty() { 0.0 } else { s[s.len() / 2] }
}

/// Fit a homography and drop pairs beyond max(3σ, `floor`) (σ from the median residual), twice.
fn robust_homography(r: &mut Vec<(f64, f64)>, f: &mut Vec<(f64, f64)>, floor: f64) -> Option<Homography> {
    let mut h = Homography::fit(r, f)?;
    for _ in 0..2 {
        let m = WarpModel { homography: h, grid: None };
        let res = residuals(&m, r, f);
        // Median distance of a 2-D Gaussian is 1.18σ.
        let sigma = median(&res) / 1.1774;
        let lim = (3.0 * sigma).max(floor);
        let keep: Vec<bool> = res.iter().map(|&e| e <= lim).collect();
        if keep.iter().all(|&k| k) {
            break;
        }
        let mut i = 0;
        r.retain(|_| {
            i += 1;
            keep[i - 1]
        });
        let mut i = 0;
        f.retain(|_| {
            i += 1;
            keep[i - 1]
        });
        h = Homography::fit(r, f)?;
    }
    Some(h)
}

/// Spread at most `max` points evenly over the image (round-robin over 12×12 cells).
fn thin(idx: &mut Vec<usize>, pts: &[(f64, f64)], w: usize, h: usize, max: usize) {
    if idx.len() <= max {
        return;
    }
    let g = 12usize;
    let mut cells: Vec<Vec<usize>> = vec![Vec::new(); g * g];
    for &i in idx.iter() {
        let (x, y) = pts[i];
        let cx = ((x / w as f64 * g as f64) as usize).min(g - 1);
        let cy = ((y / h as f64 * g as f64) as usize).min(g - 1);
        cells[cy * g + cx].push(i);
    }
    let mut out = Vec::with_capacity(max);
    let mut round = 0;
    while out.len() < max {
        let mut any = false;
        for c in &cells {
            if let Some(&i) = c.get(round) {
                out.push(i);
                any = true;
                if out.len() == max {
                    break;
                }
            }
        }
        if !any {
            break;
        }
        round += 1;
    }
    *idx = out;
}

/// Fit the distortion grid on residuals `d` at `p`, choosing the smoothing by 5-fold
/// cross-validation. Returns the grid and its cross-validated RMS.
fn fit_grid(p: &[(f64, f64)], d: &[(f64, f64)], w: usize, h: usize) -> Option<(ResidualGrid, f64)> {
    let scale = w.max(h) as f64;
    let mut idx: Vec<usize> = (0..p.len()).collect();
    thin(&mut idx, p, w, h, 300);
    let (p, d): (Vec<_>, Vec<_>) = idx.iter().map(|&i| (p[i], d[i])).unzip();
    let n = p.len();
    if n < 30 {
        return None;
    }
    let base_cv = rms(&d.iter().map(|v| (v.0 * v.0 + v.1 * v.1).sqrt()).collect::<Vec<_>>());
    let mut best: Option<(f64, f64)> = None;
    for lambda in [1e-5, 1e-4, 1e-3, 1e-2, 1e-1] {
        let mut errs = Vec::with_capacity(n);
        for fold in 0..5 {
            let (mut tp, mut td) = (Vec::new(), Vec::new());
            for i in (0..n).filter(|i| i % 5 != fold) {
                tp.push(p[i]);
                td.push(d[i]);
            }
            let Some(t) = Tps::fit(&tp, &td, scale, lambda) else { continue };
            for i in (0..n).filter(|i| i % 5 == fold) {
                let e = t.eval(p[i].0, p[i].1);
                errs.push(((e.0 - d[i].0).powi(2) + (e.1 - d[i].1).powi(2)).sqrt());
            }
        }
        if errs.len() == n {
            let cv = rms(&errs);
            if best.is_none_or(|b| cv < b.1) {
                best = Some((lambda, cv));
            }
        }
    }
    let (lambda, cv) = best?;
    if cv > 0.9 * base_cv {
        return None;
    }
    Some((ResidualGrid::fit_tps(&p, &d, w, h, lambda)?, cv))
}

/// Register a frame's sky stars to the reference's. `initial` is a reference → frame
/// prediction (e.g. chained through a neighbouring frame); without it a coarse triangle match
/// is made first.
pub fn align(
    reference: &[Star],
    frame: &[Star],
    w: usize,
    h: usize,
    opts: &AlignOptions,
    initial: Option<Homography>,
) -> Result<SkyAlignment, String> {
    let min_pairs = opts.min_inliers.max(6);
    if reference.len() < min_pairs || frame.len() < min_pairs {
        return Err(format!("too few sky stars ({} reference, {} frame)", reference.len(), frame.len()));
    }
    let coarse = opts.coarse_tolerance(w, h);
    let start = match initial {
        Some(hm) => hm,
        None => {
            let mo =
                MatchOptions { max_stars: 80, model: TransformModel::Affine, tolerance_px: coarse, min_inliers: 8 };
            let reg = astro_register::register(reference, frame, &mo).map_err(|e| e.to_string())?;
            affine_to_homography(&reg.from_ref).ok_or("coarse match gave no invertible transform")?
        }
    };
    let rp: Vec<(f64, f64)> = reference.iter().map(|s| (s.x, s.y)).collect();
    let fp: Vec<(f64, f64)> = frame.iter().map(|s| (s.x, s.y)).collect();
    let fin = opts.final_tolerance_px.max(0.5);
    let schedule = [coarse, (coarse / 2.0).max(fin), (coarse / 4.0).max(fin), fin];
    let mut model = WarpModel { homography: start, grid: None };
    let mut statics = 0;
    let mut pairs = Pairs { r: Vec::new(), f: Vec::new(), statics: 0 };
    let run = |model: &WarpModel, tol: f64| {
        let pred: Vec<(f64, f64)> = rp.iter().map(|p| model.map(p.0, p.1)).collect();
        let fb = Buckets::new(&fp, tol, w, h);
        let pb = Buckets::new(&pred, tol, w, h);
        collect(&rp, &fp, &fb, &pb, &pred, tol)
    };
    for &tol in &schedule {
        pairs = run(&model, tol);
        statics = pairs.statics;
        if pairs.r.len() < min_pairs {
            return Err(format!("only {} star pairs within {tol:.1} px", pairs.r.len()));
        }
        let h_new = robust_homography(&mut pairs.r, &mut pairs.f, fin).ok_or("homography fit failed")?;
        model = WarpModel { homography: h_new, grid: None };
    }
    let rms_h = rms(&residuals(&model, &pairs.r, &pairs.f));
    if opts.distortion_grid {
        for _ in 0..2 {
            let hm = model.homography;
            let d: Vec<(f64, f64)> = pairs
                .r
                .iter()
                .zip(&pairs.f)
                .map(|(a, b)| {
                    let p = hm.apply(a.0, a.1);
                    (b.0 - p.0, b.1 - p.1)
                })
                .collect();
            let Some((grid, _)) = fit_grid(&pairs.r, &d, w, h) else { break };
            let candidate = WarpModel { homography: hm, grid: Some(grid) };
            let mut p2 = run(&candidate, fin);
            if p2.r.len() < pairs.r.len() {
                // Keep the larger pair set from the homography stage but still use the grid.
                p2 = Pairs { r: pairs.r.clone(), f: pairs.f.clone(), statics: pairs.statics };
            }
            if rms(&residuals(&candidate, &p2.r, &p2.f)) < 0.85 * rms(&residuals(&model, &p2.r, &p2.f)) {
                statics = p2.statics;
                pairs = p2;
                if let Some(hm2) = Homography::fit(&pairs.r, &pairs.f) {
                    model = WarpModel { homography: hm2, grid: candidate.grid };
                    // Re-fit the grid around the refreshed homography on the next round.
                } else {
                    model = candidate;
                }
            } else {
                break;
            }
        }
    }
    // Drop a grid that does not help on the final pairs.
    if model.grid.is_some() {
        let plain = WarpModel { homography: model.homography, grid: None };
        if rms(&residuals(&model, &pairs.r, &pairs.f)) >= 0.95 * rms(&residuals(&plain, &pairs.r, &pairs.f)) {
            model.grid = None;
        }
    }
    let rms_final = rms(&residuals(&model, &pairs.r, &pairs.f));
    let (cx, cy) = (w as f64 / 2.0, h as f64 / 2.0);
    let (rot, _, (sx, sy)) = model.homography.describe_at(cx, cy);
    Ok(SkyAlignment {
        model,
        inliers: pairs.r.len(),
        rms_homography_px: rms_h,
        rms_px: rms_final,
        static_rejected: statics,
        rotation_deg: rot,
        shift_px: (sx * sx + sy * sy).sqrt(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn star(x: f64, y: f64, flux: f64) -> Star {
        Star { x, y, flux, peak: 0.0, fwhm: 3.0, hfr: 1.5, eccentricity: 0.1, theta: 0.0, snr: 50.0, saturated: false }
    }

    #[test]
    fn recovers_projective_motion_with_outliers_and_statics() {
        let (w, h) = (1200usize, 800usize);
        let truth = Homography([0.9990, -0.030, 25.0, 0.031, 0.9985, -12.0, 2.0e-6, -1.5e-6, 1.0]);
        let mut rs = Vec::new();
        let mut fs = Vec::new();
        for i in 0..400 {
            let (x, y) = ((i * 7919 % 1180) as f64 + 10.0, (i * 104_729 % 780) as f64 + 10.0);
            let flux = 1000.0 + ((i * 31) % 977) as f64 * 50.0;
            rs.push(star(x, y, flux));
            let (u, v) = truth.apply(x, y);
            // Barrel distortion difference + centroid noise.
            let (du, dv) = ((u - 600.0) / 600.0, (v - 400.0) / 600.0);
            let r2 = du * du + dv * dv;
            let n = ((i * 13 % 7) as f64 - 3.0) * 0.03;
            if (0.0..w as f64).contains(&u) && (0.0..h as f64).contains(&v) {
                fs.push(star(u + 1.5 * du * r2 + n, v + 1.5 * dv * r2 - n, flux));
            }
        }
        // Static sources: same position in both.
        for k in 0..15 {
            let (x, y) = (100.0 + 70.0 * k as f64, 650.0);
            rs.push(star(x, y, 500.0));
            fs.push(star(x, y, 500.0));
        }
        let a = align(&rs, &fs, w, h, &AlignOptions::default(), None).unwrap();
        assert!(a.inliers > 300, "inliers {}", a.inliers);
        assert!(a.rms_px < 0.15, "rms {} (homography {})", a.rms_px, a.rms_homography_px);
        assert!(a.model.grid.is_some());
        assert!(a.rms_homography_px > a.rms_px);
        let (u, v) = a.model.map(600.0, 400.0);
        let (tu, tv) = truth.apply(600.0, 400.0);
        assert!((u - tu).abs() < 0.2 && (v - tv).abs() < 0.2);
    }

    #[test]
    fn too_few_stars_is_an_error() {
        let rs: Vec<Star> = (0..5).map(|i| star(i as f64 * 10.0, 5.0, 100.0)).collect();
        assert!(align(&rs, &rs, 100, 100, &AlignOptions::default(), None).is_err());
    }
}
