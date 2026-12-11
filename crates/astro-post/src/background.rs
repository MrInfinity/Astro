//! Gradient (sky background) extraction.
//!
//! The approach follows the automatic/dynamic background extraction family used by
//! PixInsight ABE/DBE, Siril and GraXpert:
//!
//! 1. **Samples.** A `grid × grid` lattice spanning the image from border to border; each
//!    sample box is one lattice spacing wide (half boxes at the borders). In each box and
//!    channel a plane is fitted robustly (iterative κσ clipping of the residuals, starting from
//!    the median), which removes stars and hot pixels and makes the estimate insensitive to the
//!    gradient inside the box. The sample value is the clipped median of the plane-detrended
//!    samples at the box centre; its dispersion (MAD σ of the detrended samples) measures
//!    small-scale structure. Boxes with < 50 % finite pixels, with dispersion above
//!    `max_dispersion ×` the median dispersion, or inside user `exclude` circles are rejected.
//!    User `samples` are always used.
//! 2. **Robust rejection** (always with the polynomial of `degree`, which is too stiff to bend
//!    into extended objects, while a flexible spline would follow them). The polynomial is
//!    fitted to the candidate samples jointly for every channel; residuals are scaled by their
//!    MAD σ (floored at the statistical error of a box median, 5 % of the pixel noise and
//!    0.1 % of the background's range), and samples beyond `+tolerance·σ` (stars, nebulae,
//!    galaxies — emission is positive, so the bright side is clipped harder) or
//!    `−shadow_tolerance·σ` (dark nebulae) in any channel are dropped. Rejected clusters of
//!    ≥ 2 adjacent cells are grown by `grow` cells to catch faint halos. Fit and rejection
//!    alternate with tolerances relaxed ×8, ×4, ×2 in the first iterations (cores go first, so
//!    an early fit leaning towards an object cannot evict good samples), then at the requested
//!    values until the sample set is stable; samples may return.
//! 3. **Surface.** Either the least-squares 2-D polynomial `Σ c_ij u^i v^j` (`i + j ≤ degree`,
//!    coordinates normalized to [−1, 1] per axis, solved by Householder QR), or a smoothing
//!    thin-plate spline `f(p) = a₀ + a₁u + a₂v + Σ w_i φ(|p − p_i|)`, `φ(r) = r² ln r`,
//!    minimizing `(1/n) Σ (z_i − f(p_i))² + λ J₂(f)` (Duchon 1977, *Constructive Theory of
//!    Functions of Several Variables*, LNM 571; Wahba 1990, *Spline Models for Observational
//!    Data*, SIAM, ch. 2): `[[K + nλI, P], [Pᵀ, 0]]·[w; a] = [z; 0]`, with coordinates scaled
//!    isotropically so the long side spans [−1, 1]. Rejected lattice cells enter the spline as
//!    pseudo-samples carrying the robust polynomial's prediction, so object holes and empty
//!    corners are bridged by the low-order trend instead of free extrapolation. The spline is
//!    evaluated on a coarse node grid and interpolated with Catmull–Rom cubics.
//! 4. **Correction.** `subtract`: `img − model + median(model)` (keeps the sky level, removes
//!    the gradient); `divide`: `img · median(model) / model` (vignetting / multiplicative).
//!
//! NaN pixels stay NaN in the corrected image; the model is defined everywhere.

use astro_core::Image;
use astro_core::stats::{MAD_TO_SIGMA, median_in_place};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::linalg::{lstsq, lu_solve};
use crate::util::robust_location_scale;
use crate::{PostError, Result};

/// How the model is removed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Correction {
    /// `img − model + median(model)`: additive light pollution / airglow.
    #[default]
    Subtract,
    /// `img · median(model) / model`: multiplicative (vignetting, residual flat errors).
    Divide,
}

/// Surface family fitted to the samples.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Surface {
    /// 2-D polynomial of total degree [`BackgroundParams::degree`].
    Polynomial,
    /// Smoothing thin-plate spline with regularization [`BackgroundParams::smoothing`].
    ThinPlate,
}

/// A user-placed sample or exclusion circle (pixel coordinates, 0-based pixel centres).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SamplePoint {
    pub x: f64,
    pub y: f64,
    /// Half-size of the sample box / radius of the exclusion circle (px). Defaults to half a
    /// grid cell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub radius: Option<f64>,
}

/// Parameters of `background.poly@1` / `background.rbf@1`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BackgroundParams {
    /// Sample grid: `grid × grid` cells (4–64).
    pub grid: usize,
    /// Polynomial degree (1–4); used by the polynomial surface.
    pub degree: usize,
    /// Thin-plate regularization λ (Wahba's λ in coordinates where the long side spans
    /// [−1, 1]). 0 interpolates the samples; 1e-6 follows structure of ~10 % of the image
    /// width, 1e-4 (default) ~40 %, 1e-2 is nearly quadratic.
    pub smoothing: f64,
    /// Reject cells brighter than the surface by more than this many residual σ.
    pub tolerance: f64,
    /// Reject cells darker than the surface by more than this many residual σ.
    pub shadow_tolerance: f64,
    /// Reject cells whose detrended dispersion exceeds this multiple of the median dispersion.
    pub max_dispersion: f64,
    /// κ of the per-cell κσ clipping.
    pub clip_sigma: f64,
    /// Subtract or divide.
    pub correction: Correction,
    /// Extra samples that are always used.
    pub samples: Vec<SamplePoint>,
    /// Circles in which grid cells are never used (cell centre inside the circle).
    pub exclude: Vec<SamplePoint>,
    /// Grow rejected extended objects (≥ 2 adjacent rejected cells) by this many cells.
    pub grow: usize,
    /// Maximum fit/reject iterations.
    pub max_iterations: usize,
}

impl Default for BackgroundParams {
    fn default() -> Self {
        Self {
            grid: 16,
            degree: 3,
            smoothing: 1e-4,
            tolerance: 3.0,
            shadow_tolerance: 4.0,
            max_dispersion: 3.0,
            clip_sigma: 2.5,
            correction: Correction::Subtract,
            samples: Vec::new(),
            exclude: Vec::new(),
            grow: 1,
            max_iterations: 15,
        }
    }
}

/// One background sample after rejection.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BackgroundSample {
    pub x: f64,
    pub y: f64,
    /// Detrended clipped median per channel.
    pub values: Vec<f32>,
    /// Used by the final fit.
    pub accepted: bool,
    /// User-supplied (never rejected).
    pub forced: bool,
}

/// Result of [`extract_background`].
#[derive(Clone, Debug)]
pub struct BackgroundOutput {
    /// Corrected image.
    pub image: Image,
    /// Background model (same size and channels as the input).
    pub model: Image,
    /// All samples, with their final accept/reject state.
    pub samples: Vec<BackgroundSample>,
}

/// Fraction of the per-pixel noise below which sample residuals are never considered outliers.
const RESIDUAL_FLOOR_NOISE_FRACTION: f64 = 0.05;
/// Fraction of the background's 5–95 % range below which residuals are never outliers.
const RESIDUAL_FLOOR_RANGE_FRACTION: f64 = 0.001;

struct Cell {
    x: f64,
    y: f64,
    value: Vec<f64>,
    sigma: Vec<f64>,
    npix: usize,
    ok: bool,
    forced: bool,
}

/// Robust per-box estimate for one channel: returns (value at centre, detrended σ, n used),
/// or `None` when fewer than half of the pixels are finite.
fn box_estimate(
    plane: &[f32],
    width: usize,
    rect: (usize, usize, usize, usize),
    centre: (f64, f64),
    kappa: f64,
) -> Option<(f64, f64, usize)> {
    let (x0, y0, x1, y1) = rect;
    let total = (x1 - x0) * (y1 - y0);
    if total == 0 {
        return None;
    }
    // Sub-sample big boxes: ~16k samples are plenty for a median.
    let step = (total / 16_384).max(1).isqrt().max(1);
    let mut pts: Vec<(f32, f32, f32)> = Vec::with_capacity(total / (step * step) + 1);
    let mut seen = 0usize;
    for y in (y0..y1).step_by(step) {
        let row = &plane[y * width..(y + 1) * width];
        for x in (x0..x1).step_by(step) {
            seen += 1;
            let v = row[x];
            if v.is_finite() {
                pts.push(((x as f64 - centre.0) as f32, (y as f64 - centre.1) as f32, v));
            }
        }
    }
    if pts.len() * 2 < seen || pts.len() < 8 {
        return None;
    }
    let mut keep: Vec<bool> = vec![true; pts.len()];
    let (mut a, mut b, mut c) = (0f64, 0f64, 0f64);
    let mut sigma = 0f64;
    let mut scratch: Vec<f32> = Vec::with_capacity(pts.len());
    for iter in 0..6 {
        // Location of the detrended kept samples.
        scratch.clear();
        scratch.extend(
            pts.iter()
                .zip(&keep)
                .filter(|(_, k)| **k)
                .map(|(p, _)| p.2 - (b * f64::from(p.0) + c * f64::from(p.1)) as f32),
        );
        if scratch.len() < 8 {
            break;
        }
        a = f64::from(median_in_place(&mut scratch));
        for s in scratch.iter_mut() {
            *s = (f64::from(*s) - a).abs() as f32;
        }
        sigma = f64::from(median_in_place(&mut scratch)) * MAD_TO_SIGMA;
        if iter == 5 {
            break;
        }
        // Clip on residuals from the current plane.
        let lim = kappa * sigma.max(1e-12);
        let mut changed = false;
        for (p, k) in pts.iter().zip(keep.iter_mut()) {
            let r = f64::from(p.2) - (a + b * f64::from(p.0) + c * f64::from(p.1));
            let nk = r.abs() <= lim;
            changed |= nk != *k;
            *k = nk;
        }
        // Least-squares slope of the kept samples (centred coordinates).
        let (mut n, mut sx, mut sy, mut sv) = (0f64, 0f64, 0f64, 0f64);
        for (p, _) in pts.iter().zip(&keep).filter(|(_, k)| **k) {
            n += 1.0;
            sx += f64::from(p.0);
            sy += f64::from(p.1);
            sv += f64::from(p.2);
        }
        if n < 8.0 {
            break;
        }
        let (mx, my, mv) = (sx / n, sy / n, sv / n);
        let (mut sxx, mut sxy, mut syy, mut sxv, mut syv) = (0f64, 0f64, 0f64, 0f64, 0f64);
        for (p, _) in pts.iter().zip(&keep).filter(|(_, k)| **k) {
            let (dx, dy, dv) = (f64::from(p.0) - mx, f64::from(p.1) - my, f64::from(p.2) - mv);
            sxx += dx * dx;
            sxy += dx * dy;
            syy += dy * dy;
            sxv += dx * dv;
            syv += dy * dv;
        }
        let det = sxx * syy - sxy * sxy;
        let (nb, nc) =
            if det > 1e-9 { ((sxv * syy - syv * sxy) / det, (syv * sxx - sxv * sxy) / det) } else { (0.0, 0.0) };
        if !changed && iter > 0 && (nb - b).abs() < 1e-12 && (nc - c).abs() < 1e-12 {
            break;
        }
        b = nb;
        c = nc;
    }
    let used = keep.iter().filter(|k| **k).count() * step * step;
    Some((a, sigma, used))
}

fn cell_from_rect(img: &Image, rect: (usize, usize, usize, usize), centre: (f64, f64), kappa: f64) -> Cell {
    let nc = img.channels();
    let mut cell =
        Cell { x: centre.0, y: centre.1, value: vec![0.0; nc], sigma: vec![0.0; nc], npix: 0, ok: true, forced: false };
    for ch in 0..nc {
        match box_estimate(img.plane(ch), img.width(), rect, centre, kappa) {
            Some((v, s, n)) => {
                cell.value[ch] = v;
                cell.sigma[ch] = s;
                cell.npix = if ch == 0 { n } else { cell.npix.min(n) };
            }
            None => cell.ok = false,
        }
    }
    cell
}

/// Fitted surface, evaluated in pixel coordinates.
enum Fitted {
    Poly { terms: Vec<(i32, i32)>, coef: Vec<f64>, nc: usize, sx: f64, sy: f64 },
    Tps { centres: Vec<(f64, f64)>, coef: Vec<f64>, nc: usize, cx: f64, cy: f64, s: f64 },
}

#[inline]
fn tps_phi(r2: f64) -> f64 {
    if r2 <= 0.0 { 0.0 } else { 0.5 * r2 * r2.ln() }
}

impl Fitted {
    fn eval(&self, x: f64, y: f64, ch: usize) -> f64 {
        match self {
            Fitted::Poly { terms, coef, nc, sx, sy } => {
                let (u, v) = (x * sx - 1.0, y * sy - 1.0);
                terms.iter().enumerate().map(|(t, &(i, j))| coef[t * nc + ch] * u.powi(i) * v.powi(j)).sum()
            }
            Fitted::Tps { centres, coef, nc, cx, cy, s } => {
                let (u, v) = ((x - cx) / s, (y - cy) / s);
                let n = centres.len();
                let mut acc = coef[n * nc + ch] + coef[(n + 1) * nc + ch] * u + coef[(n + 2) * nc + ch] * v;
                for (i, &(pu, pv)) in centres.iter().enumerate() {
                    acc += coef[i * nc + ch] * tps_phi((u - pu).powi(2) + (v - pv).powi(2));
                }
                acc
            }
        }
    }

    /// Render the surface for every channel into a `w × h × nc` image.
    fn render(&self, w: usize, h: usize, nc: usize) -> Image {
        let mut out = Image::new(w, h, nc);
        match self {
            Fitted::Poly { terms, coef, sx, sy, .. } => {
                let deg = terms.iter().map(|t| t.0.max(t.1)).max().unwrap_or(0) as usize;
                let upow: Vec<Vec<f64>> =
                    (0..w).map(|x| (0..=deg).map(|i| (x as f64 * sx - 1.0).powi(i as i32)).collect()).collect();
                for ch in 0..nc {
                    out.plane_mut(ch).par_chunks_mut(w).enumerate().for_each(|(y, row)| {
                        let v = y as f64 * sy - 1.0;
                        // Collapse the v-powers for this row: row polynomial in u.
                        let mut rc = vec![0f64; deg + 1];
                        for (t, &(i, j)) in terms.iter().enumerate() {
                            rc[i as usize] += coef[t * nc + ch] * v.powi(j);
                        }
                        for (x, o) in row.iter_mut().enumerate() {
                            *o = rc.iter().zip(&upow[x]).map(|(c, p)| c * p).sum::<f64>() as f32;
                        }
                    });
                }
            }
            Fitted::Tps { .. } => {
                // Evaluate on a coarse node grid (one node outside each border) and interpolate
                // with Catmull-Rom cubics; the spline is smooth on the sample-grid scale.
                let step = (w.max(h) / 512).clamp(2, 16);
                let gw = (w - 1) / step + 4;
                let gh = (h - 1) / step + 4;
                let nodes: Vec<Vec<f32>> = (0..nc)
                    .map(|ch| {
                        (0..gw * gh)
                            .into_par_iter()
                            .map(|i| {
                                let x = ((i % gw) as f64 - 1.0) * step as f64;
                                let y = ((i / gw) as f64 - 1.0) * step as f64;
                                self.eval(x, y, ch) as f32
                            })
                            .collect()
                    })
                    .collect();
                let cr = |f: f32| -> [f32; 4] {
                    let (f2, f3) = (f * f, f * f * f);
                    [
                        0.5 * (-f3 + 2.0 * f2 - f),
                        0.5 * (3.0 * f3 - 5.0 * f2 + 2.0),
                        0.5 * (-3.0 * f3 + 4.0 * f2 + f),
                        0.5 * (f3 - f2),
                    ]
                };
                let cols: Vec<(usize, [f32; 4])> = (0..w)
                    .map(|x| {
                        let t = x as f32 / step as f32 + 1.0;
                        let i = t.floor();
                        (i as usize, cr(t - i))
                    })
                    .collect();
                for (ch, grid) in nodes.iter().enumerate() {
                    out.plane_mut(ch).par_chunks_mut(w).enumerate().for_each(|(y, row)| {
                        let t = y as f32 / step as f32 + 1.0;
                        let iy = t.floor() as usize;
                        let wy = cr(t - t.floor());
                        let line: Vec<f32> =
                            (0..gw).map(|gx| (0..4).map(|k| wy[k] * grid[(iy + k - 1) * gw + gx]).sum()).collect();
                        for (o, (ix, wx)) in row.iter_mut().zip(&cols) {
                            *o = (0..4).map(|k| wx[k] * line[ix + k - 1]).sum();
                        }
                    });
                }
            }
        }
        out
    }
}

/// Grow rejected regions on the `g × g` cell grid: every outlier belonging to a 4-connected
/// cluster of at least two outliers (an extended object rather than a single star) rejects
/// the cells within `grow` cells (Chebyshev distance) of it, catching the faint halos of
/// nebulae that individually stay below the tolerance.
fn grow_rejections(outlier: &[bool], g: usize, grow: usize) -> Vec<bool> {
    let mut out = outlier.to_vec();
    if grow == 0 {
        return out;
    }
    let at = |x: isize, y: isize| {
        x >= 0 && y >= 0 && (x as usize) < g && (y as usize) < g && outlier[y as usize * g + x as usize]
    };
    let gi = grow as isize;
    for y in 0..g as isize {
        for x in 0..g as isize {
            if !at(x, y) || !(at(x - 1, y) || at(x + 1, y) || at(x, y - 1) || at(x, y + 1)) {
                continue;
            }
            for dy in -gi..=gi {
                for dx in -gi..=gi {
                    let (nx, ny) = (x + dx, y + dy);
                    if nx >= 0 && ny >= 0 && (nx as usize) < g && (ny as usize) < g {
                        out[ny as usize * g + nx as usize] = true;
                    }
                }
            }
        }
    }
    out
}

fn poly_terms(degree: usize) -> Vec<(i32, i32)> {
    let mut t = Vec::new();
    for d in 0..=degree as i32 {
        for j in 0..=d {
            t.push((d - j, j));
        }
    }
    t
}

/// Least-squares fit of `surface` to the active cells (all channels share the sample set).
fn fit_surface(
    cells: &[Cell],
    active: &[bool],
    surface: Surface,
    degree: usize,
    smoothing: f64,
    w: usize,
    h: usize,
    nc: usize,
) -> Result<Fitted> {
    let idx: Vec<usize> = (0..cells.len()).filter(|&i| active[i]).collect();
    let m = idx.len();
    let rhs: Vec<f64> = idx.iter().flat_map(|&i| cells[i].value.iter().copied()).collect();
    match surface {
        Surface::Polynomial => {
            let terms = poly_terms(degree);
            let n = terms.len();
            let (sx, sy) = (2.0 / (w.max(2) - 1) as f64, 2.0 / (h.max(2) - 1) as f64);
            let a: Vec<f64> = idx
                .iter()
                .flat_map(|&i| {
                    let (u, v) = (cells[i].x * sx - 1.0, cells[i].y * sy - 1.0);
                    terms.iter().map(move |&(p, q)| u.powi(p) * v.powi(q))
                })
                .collect();
            let coef = lstsq(&a, m, n, &rhs, nc).ok_or_else(|| {
                PostError::Numerical(format!("background: {m} samples cannot determine a degree-{degree} polynomial"))
            })?;
            Ok(Fitted::Poly { terms, coef, nc, sx, sy })
        }
        Surface::ThinPlate => {
            let (cx, cy) = ((w - 1) as f64 / 2.0, (h - 1) as f64 / 2.0);
            let s = (w.max(h).max(2) - 1) as f64 / 2.0;
            let centres: Vec<(f64, f64)> =
                idx.iter().map(|&i| ((cells[i].x - cx) / s, (cells[i].y - cy) / s)).collect();
            let n = m + 3;
            let mut a = vec![0.0; n * n];
            let reg = m as f64 * smoothing;
            for i in 0..m {
                for j in 0..m {
                    let (du, dv) = (centres[i].0 - centres[j].0, centres[i].1 - centres[j].1);
                    a[i * n + j] = tps_phi(du * du + dv * dv) + if i == j { reg } else { 0.0 };
                }
                let p = [1.0, centres[i].0, centres[i].1];
                for k in 0..3 {
                    a[i * n + m + k] = p[k];
                    a[(m + k) * n + i] = p[k];
                }
            }
            let mut b = rhs;
            b.extend(std::iter::repeat_n(0.0, 3 * nc));
            let coef = lu_solve(&a, n, &b, nc).ok_or_else(|| {
                PostError::Numerical(format!("background: thin-plate system with {m} samples is singular"))
            })?;
            Ok(Fitted::Tps { centres, coef, nc, cx, cy, s })
        }
    }
}

/// Extract and remove the background of `img` with the given surface family.
pub fn extract_background(img: &Image, p: &BackgroundParams, surface: Surface) -> Result<BackgroundOutput> {
    let op = match surface {
        Surface::Polynomial => "background.poly@1",
        Surface::ThinPlate => "background.rbf@1",
    };
    if !(4..=64).contains(&p.grid) {
        return Err(crate::invalid(op, format!("grid must be 4..=64, got {}", p.grid)));
    }
    if !(1..=4).contains(&p.degree) {
        return Err(crate::invalid(op, format!("degree must be 1..=4, got {}", p.degree)));
    }
    if !(p.smoothing >= 0.0) || !(p.tolerance > 0.0) || !(p.shadow_tolerance > 0.0) || !(p.clip_sigma > 0.0) {
        return Err(crate::invalid(op, "smoothing must be ≥ 0; tolerances and clip_sigma must be > 0"));
    }
    let (w, h, nc) = (img.width(), img.height(), img.channels());
    if w < 2 * p.grid || h < 2 * p.grid {
        return Err(PostError::InvalidInput(format!("image {w}x{h} is too small for a {} grid", p.grid)));
    }

    // 1. Grid cells and user samples.
    let g = p.grid;
    let mut cells: Vec<Cell> = (0..g * g)
        .into_par_iter()
        .map(|i| {
            // Lattice from border to border; border boxes are half boxes, so samples sit
            // within half a cell of the edges and the surface barely extrapolates.
            let (gx, gy) = (i % g, i / g);
            let (sx, sy) = ((w - 1) as f64 / (g - 1) as f64, (h - 1) as f64 / (g - 1) as f64);
            let centre = (gx as f64 * sx, gy as f64 * sy);
            let lo = |c: f64, s: f64| (c - s / 2.0).round().max(0.0) as usize;
            let hi = |c: f64, s: f64, n: usize| (((c + s / 2.0).round() as usize) + 1).min(n);
            let rect = (lo(centre.0, sx), lo(centre.1, sy), hi(centre.0, sx, w), hi(centre.1, sy, h));
            // Sample at the box centre: avoids extrapolating the in-box plane to the border.
            let mid = ((rect.0 + rect.2 - 1) as f64 / 2.0, (rect.1 + rect.3 - 1) as f64 / 2.0);
            cell_from_rect(img, rect, mid, p.clip_sigma)
        })
        .collect();
    let half_cell = 0.5 * (w.min(h) - 1) as f64 / (g - 1) as f64;
    for c in cells.iter_mut() {
        if p.exclude.iter().any(|e| (c.x - e.x).hypot(c.y - e.y) <= e.radius.unwrap_or(half_cell)) {
            c.ok = false;
        }
    }
    // Dispersion check (grid cells only).
    for ch in 0..nc {
        let mut s: Vec<f32> = cells.iter().filter(|c| c.ok).map(|c| c.sigma[ch] as f32).collect();
        if s.is_empty() {
            break;
        }
        let med = f64::from(median_in_place(&mut s));
        if med > 0.0 && p.max_dispersion > 0.0 {
            for c in cells.iter_mut() {
                if c.sigma[ch] > p.max_dispersion * med {
                    c.ok = false;
                }
            }
        }
    }
    for sp in &p.samples {
        let r = sp.radius.unwrap_or(half_cell).max(1.0);
        let x0 = (sp.x - r).round().clamp(0.0, (w - 1) as f64) as usize;
        let x1 = ((sp.x + r).round() as usize + 1).min(w);
        let y0 = (sp.y - r).round().clamp(0.0, (h - 1) as f64) as usize;
        let y1 = ((sp.y + r).round() as usize + 1).min(h);
        let mut c = cell_from_rect(img, (x0, y0, x1.max(x0 + 1), y1.max(y0 + 1)), (sp.x, sp.y), p.clip_sigma);
        c.forced = true;
        if c.ok {
            cells.push(c);
        }
    }
    let valid: Vec<bool> = cells.iter().map(|c| c.ok).collect();
    let n_valid = valid.iter().filter(|v| **v).count();
    let n_terms = match surface {
        Surface::Polynomial => poly_terms(p.degree).len(),
        Surface::ThinPlate => 3,
    };
    if n_valid < n_terms.max(4) {
        return Err(PostError::Numerical(format!("background: only {n_valid} usable samples")));
    }
    let min_keep = (2 * n_terms).max(n_valid / 3).max(4).min(n_valid);

    // Floor of the residual scale: the error of a cell median (√(π/2)·σ/√n), and a small
    // fraction of the per-pixel noise so that near-perfect fits on very deep stacks do not
    // reject samples for interpolation errors far below anything visible.
    let floor: Vec<f64> = (0..nc)
        .map(|ch| {
            let mut e: Vec<f32> = cells
                .iter()
                .filter(|c| c.ok)
                .map(|c| (1.2533 * c.sigma[ch] / (c.npix.max(1) as f64).sqrt()) as f32)
                .collect();
            let mut s: Vec<f32> = cells.iter().filter(|c| c.ok).map(|c| c.sigma[ch] as f32).collect();
            let pixel = f64::from(median_in_place(&mut s));
            let mut v: Vec<f32> = cells.iter().filter(|c| c.ok).map(|c| c.value[ch] as f32).collect();
            v.sort_by(f32::total_cmp);
            let range = f64::from(v[v.len() * 19 / 20] - v[v.len() / 20]);
            f64::from(median_in_place(&mut e))
                .max(RESIDUAL_FLOOR_NOISE_FRACTION * pixel)
                .max(RESIDUAL_FLOOR_RANGE_FRACTION * range)
                .max(1e-7)
        })
        .collect();

    // 2. Robust fit / reject iterations, always with the polynomial: it is too stiff to bend
    // into extended objects, whereas a flexible spline would follow them. Tolerances start
    // lenient (only the cores of bright objects go first, so an early fit that leans towards
    // an object cannot push good samples out) and tighten to the requested values;
    // convergence is only accepted at the final tolerance.
    let mut active = valid.clone();
    let warmup = 3;
    for iter in 0..p.max_iterations.max(1) + warmup {
        let relax = if iter < warmup { f64::from(1u32 << (warmup - iter)) } else { 1.0 };
        let fit = fit_surface(&cells, &active, Surface::Polynomial, p.degree, 0.0, w, h, nc)?;
        let resid: Vec<Vec<f64>> =
            cells.par_iter().map(|c| (0..nc).map(|ch| c.value[ch] - fit.eval(c.x, c.y, ch)).collect()).collect();
        let scale: Vec<f64> = (0..nc)
            .map(|ch| {
                let mut r: Vec<f32> = (0..cells.len()).filter(|&i| active[i]).map(|i| resid[i][ch] as f32).collect();
                let med = median_in_place(&mut r);
                for v in r.iter_mut() {
                    *v = (*v - med).abs();
                }
                (f64::from(median_in_place(&mut r)) * MAD_TO_SIGMA).max(floor[ch])
            })
            .collect();
        let outlier: Vec<bool> = (0..cells.len())
            .map(|i| {
                !cells[i].forced
                    && (0..nc).any(|ch| {
                        let z = resid[i][ch] / scale[ch];
                        z > relax * p.tolerance || z < -relax * p.shadow_tolerance
                    })
            })
            .collect();
        let grown = grow_rejections(&outlier[..g * g], g, p.grow);
        let next: Vec<bool> = (0..cells.len()).map(|i| valid[i] && !outlier[i] && (i >= g * g || !grown[i])).collect();
        if next.iter().filter(|v| **v).count() < min_keep || (relax == 1.0 && next == active) {
            break;
        }
        active = next;
    }

    // 3. Final surface with the requested smoothing.
    let fit = match surface {
        Surface::Polynomial => fit_surface(&cells, &active, surface, p.degree, 0.0, w, h, nc)?,
        Surface::ThinPlate => {
            // Rejected grid cells become pseudo-samples carrying the robust polynomial's
            // prediction, so the spline bridges object holes and empty corners with the
            // low-order trend instead of extrapolating freely.
            let poly = fit_surface(&cells, &active, Surface::Polynomial, p.degree, 0.0, w, h, nc)?;
            let mut all: Vec<Cell> = Vec::with_capacity(cells.len());
            for (i, c) in cells.iter().enumerate() {
                if active[i] {
                    all.push(Cell { value: c.value.clone(), sigma: c.sigma.clone(), ..*c });
                } else if i < g * g {
                    let value = (0..nc).map(|ch| poly.eval(c.x, c.y, ch)).collect();
                    all.push(Cell { value, sigma: c.sigma.clone(), ok: true, ..*c });
                }
            }
            let on = vec![true; all.len()];
            fit_surface(&all, &on, surface, p.degree, p.smoothing, w, h, nc)?
        }
    };
    let model = fit.render(w, h, nc);

    // 4. Correction.
    let mut image = img.clone();
    for ch in 0..nc {
        let mp = model.plane(ch);
        let level = robust_location_scale(mp).0;
        let floor = (level.abs() * 1e-3).max(1e-9);
        let plane = image.plane_mut(ch);
        match p.correction {
            Correction::Subtract => plane.par_iter_mut().zip(mp.par_iter()).for_each(|(v, m)| *v = *v - m + level),
            Correction::Divide => {
                plane.par_iter_mut().zip(mp.par_iter()).for_each(|(v, m)| *v = *v * level / m.max(floor))
            }
        }
    }
    let samples = cells
        .iter()
        .zip(&active)
        .map(|(c, &a)| BackgroundSample {
            x: c.x,
            y: c.y,
            values: c.value.iter().map(|&v| v as f32).collect(),
            accepted: a,
            forced: c.forced,
        })
        .collect();
    Ok(BackgroundOutput { image, model, samples })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use astro_core::rng::Rng;

    /// Synthetic linear RGB frame: per-channel sky + strong gradient + stars + a large faint
    /// nebula + Gaussian noise. Returns (image, true background, nebula component).
    pub(crate) fn synthetic_sky(
        w: usize,
        h: usize,
        gradient: impl Fn(f64, f64) -> f64,
        nebula_amp: f32,
        noise: f64,
        seed: u64,
    ) -> (Image, Image, Vec<f32>) {
        let mut rng = Rng::new(seed);
        let sky = [0.10f32, 0.12, 0.08];
        let tint = [1.0f32, 0.9, 0.7];
        let mut bg = Image::new(w, h, 3);
        let mut img = Image::new(w, h, 3);
        let (ncx, ncy, nsig) = (0.62 * w as f64, 0.45 * h as f64, 0.11 * w as f64);
        let neb: Vec<f32> = (0..w * h)
            .map(|i| {
                let (x, y) = ((i % w) as f64, (i / w) as f64);
                let r2 = ((x - ncx).powi(2) + (y - ncy).powi(2)) / (2.0 * nsig * nsig);
                nebula_amp * (-r2).exp() as f32
            })
            .collect();
        let stars: Vec<(f64, f64, f32)> = (0..400)
            .map(|_| {
                let amp = (0.003 / (1.0 - 0.995 * rng.uniform())).min(0.9) as f32;
                (rng.range(0.0, w as f64), rng.range(0.0, h as f64), amp)
            })
            .collect();
        let s2 = 2.0 * (3.0f64 / 2.3548).powi(2);
        for ch in 0..3 {
            for y in 0..h {
                for x in 0..w {
                    let (u, v) = (2.0 * x as f64 / (w - 1) as f64 - 1.0, 2.0 * y as f64 / (h - 1) as f64 - 1.0);
                    let b = sky[ch] * (1.0 + gradient(u, v) as f32);
                    bg.set(x, y, ch, b);
                    img.set(x, y, ch, b + neb[y * w + x] * tint[ch]);
                }
            }
            for &(sx, sy, amp) in &stars {
                let (x0, x1) = ((sx - 8.0).max(0.0) as usize, ((sx + 9.0) as usize).min(w));
                let (y0, y1) = ((sy - 8.0).max(0.0) as usize, ((sy + 9.0) as usize).min(h));
                for y in y0..y1 {
                    for x in x0..x1 {
                        let r2 = (x as f64 - sx).powi(2) + (y as f64 - sy).powi(2);
                        let v = img.get(x, y, ch) + amp * tint[ch] * (-r2 / s2).exp() as f32;
                        img.set(x, y, ch, v);
                    }
                }
            }
            for v in img.plane_mut(ch) {
                *v += (noise * rng.gaussian()) as f32;
            }
        }
        (img, bg, neb)
    }

    /// Peak-to-peak of (model − truth) after removing its mean, relative to the truth's
    /// peak-to-peak gradient, worst channel.
    fn residual_fraction(model: &Image, truth: &Image) -> f64 {
        (0..3)
            .map(|ch| {
                let d: Vec<f64> = model.plane(ch).iter().zip(truth.plane(ch)).map(|(m, t)| f64::from(m - t)).collect();
                let (dmin, dmax) = d.iter().fold((f64::MAX, f64::MIN), |a, &v| (a.0.min(v), a.1.max(v)));
                let t = truth.plane(ch);
                let (tmin, tmax) = t.iter().fold((f32::MAX, f32::MIN), |a, &v| (a.0.min(v), a.1.max(v)));
                (dmax - dmin) / f64::from(tmax - tmin)
            })
            .fold(0.0, f64::max)
    }

    fn nebula_retained(model: &Image, truth: &Image, neb: &[f32], w: usize) -> f64 {
        // The model must not contain the nebula: compare model − truth at the nebula centre with
        // its value far away (offset-free), relative to the nebula amplitude.
        let h = neb.len() / w;
        let (cx, cy) = ((0.62 * w as f64) as usize, (0.45 * h as f64) as usize);
        let i0 = cy * w + cx;
        let far = (h / 10) * w + w / 10;
        let leak = (model.plane(0)[i0] - truth.plane(0)[i0]) - (model.plane(0)[far] - truth.plane(0)[far]);
        1.0 - f64::from(leak) / f64::from(neb[i0])
    }

    #[test]
    fn polynomial_flattens_strong_gradient_and_keeps_nebula() {
        let (w, h) = (480, 360);
        // Bortle-8-like: ±35 % linear + quadratic light-pollution gradient.
        let grad = |u: f64, v: f64| 0.30 * u + 0.12 * v + 0.10 * u * u - 0.05 * u * v;
        let (img, truth, neb) = synthetic_sky(w, h, grad, 0.012, 0.002, 11);
        let out = extract_background(&img, &BackgroundParams::default(), Surface::Polynomial).unwrap();
        let rf = residual_fraction(&out.model, &truth);
        assert!(rf < 0.01, "residual gradient {:.3} %", rf * 100.0);
        let kept = nebula_retained(&out.model, &truth, &neb, w);
        assert!(kept > 0.9, "nebula retained {:.1} %", kept * 100.0);
        assert!(out.samples.iter().any(|s| !s.accepted), "some cells must be rejected");
        // Corrected image: flat sky away from the nebula.
        let c = &out.image;
        let (a, b) = (c.get(20, 20, 1), c.get(w - 20, h - 20, 1));
        assert!((a - b).abs() < 0.004, "corners {a} vs {b}");
    }

    #[test]
    fn thin_plate_flattens_light_dome() {
        let (w, h) = (480, 360);
        // Linear gradient plus a light dome from a town beyond the left edge (not a
        // polynomial).
        let grad = |u: f64, v: f64| 0.25 * u + 0.1 * v + 0.6 / (1.0 + 0.5 * ((u + 3.0).powi(2) + (v - 0.5).powi(2)));
        let (img, truth, neb) = synthetic_sky(w, h, grad, 0.012, 0.002, 12);
        let p = BackgroundParams::default();
        let out = extract_background(&img, &p, Surface::ThinPlate).unwrap();
        let rf = residual_fraction(&out.model, &truth);
        assert!(rf < 0.01, "residual gradient {:.3} %", rf * 100.0);
        let kept = nebula_retained(&out.model, &truth, &neb, w);
        assert!(kept > 0.9, "nebula retained {:.1} %", kept * 100.0);
    }

    #[test]
    fn divide_removes_vignetting_and_handles_nan() {
        let (w, h) = (256, 192);
        let mut img = Image::new(w, h, 1);
        for y in 0..h {
            for x in 0..w {
                let (u, v) = (2.0 * x as f32 / (w - 1) as f32 - 1.0, 2.0 * y as f32 / (h - 1) as f32 - 1.0);
                img.set(x, y, 0, 0.2 * (1.0 - 0.3 * (u * u + v * v) / 2.0));
            }
        }
        for x in 0..w {
            img.set(x, 0, 0, f32::NAN);
        }
        let p = BackgroundParams { correction: Correction::Divide, degree: 2, grid: 8, ..Default::default() };
        let out = extract_background(&img, &p, Surface::Polynomial).unwrap();
        assert!(out.image.get(5, 0, 0).is_nan());
        let s = astro_core::stats::stats(out.image.plane(0));
        assert!((s.max - s.min) / s.median < 0.002, "{s:?}");
        assert!(out.model.data().iter().all(|v| v.is_finite()));
    }

    #[test]
    fn user_samples_and_exclusions() {
        let (w, h) = (200, 200);
        let img = Image::from_planar(w, h, 1, (0..w * h).map(|i| 0.1 + 1e-4 * (i % w) as f32).collect()).unwrap();
        let p = BackgroundParams {
            grid: 8,
            degree: 1,
            samples: vec![SamplePoint { x: 100.0, y: 100.0, radius: Some(5.0) }],
            exclude: vec![SamplePoint { x: 0.0, y: 0.0, radius: Some(10.0) }],
            ..Default::default()
        };
        let out = extract_background(&img, &p, Surface::Polynomial).unwrap();
        assert_eq!(out.samples.len(), 65);
        assert!(out.samples.last().unwrap().forced);
        assert!(!out.samples[0].accepted, "excluded corner cell");
        let s = astro_core::stats::stats(out.image.plane(0));
        assert!(s.max - s.min < 1e-4);
        let bad = BackgroundParams { degree: 7, ..Default::default() };
        assert!(extract_background(&img, &bad, Surface::Polynomial).is_err());
    }
}
