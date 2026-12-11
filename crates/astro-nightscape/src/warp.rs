//! Geometric models for wide-angle sky registration and the resampler that applies them.
//!
//! * [`Homography`]: a full projective transform. For a distortion-free (rectilinear) lens on a
//!   fixed tripod, the apparent rotation of the sky about the celestial pole is a rotation of
//!   the viewing directions about the camera centre, which maps image to image exactly by the
//!   homography `K·R·K⁻¹` (Hartley & Zisserman 2004, §8.4.2). An affine model cannot represent
//!   it across a wide field.
//! * [`ResidualGrid`]: a smooth correction added on top of the homography, fitted to the star
//!   residuals with a regularized thin-plate spline (Duchon 1977; Wahba 1990) and tabulated on
//!   a coarse grid. It absorbs lens distortion (which does not move with the sky) and
//!   differential refraction near the horizon.
//! * [`WarpModel`] = homography + optional grid, mapping **reference** pixels to **frame**
//!   pixels (what resampling needs).

use astro_core::Image;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::linalg::solve;

/// Row-major 3×3 projective transform `(x, y) → (h0 x + h1 y + h2, h3 x + h4 y + h5) / (h6 x + h7 y + h8)`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Homography(pub [f64; 9]);

impl Default for Homography {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Homography {
    pub const IDENTITY: Homography = Homography([1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]);

    #[inline]
    pub fn apply(&self, x: f64, y: f64) -> (f64, f64) {
        let h = &self.0;
        let w = h[6] * x + h[7] * y + h[8];
        ((h[0] * x + h[1] * y + h[2]) / w, (h[3] * x + h[4] * y + h[5]) / w)
    }

    /// `self ∘ first`.
    pub fn after(&self, first: &Homography) -> Homography {
        let (a, b) = (&self.0, &first.0);
        let mut m = [0.0; 9];
        for r in 0..3 {
            for c in 0..3 {
                m[r * 3 + c] = (0..3).map(|k| a[r * 3 + k] * b[k * 3 + c]).sum();
            }
        }
        Homography(m).normalized()
    }

    pub fn inverse(&self) -> Option<Homography> {
        let m = &self.0;
        let c00 = m[4] * m[8] - m[5] * m[7];
        let c01 = m[5] * m[6] - m[3] * m[8];
        let c02 = m[3] * m[7] - m[4] * m[6];
        let det = m[0] * c00 + m[1] * c01 + m[2] * c02;
        if !det.is_finite() || det.abs() < 1e-18 {
            return None;
        }
        let inv = [
            c00 / det,
            (m[2] * m[7] - m[1] * m[8]) / det,
            (m[1] * m[5] - m[2] * m[4]) / det,
            c01 / det,
            (m[0] * m[8] - m[2] * m[6]) / det,
            (m[2] * m[3] - m[0] * m[5]) / det,
            c02 / det,
            (m[1] * m[6] - m[0] * m[7]) / det,
            (m[0] * m[4] - m[1] * m[3]) / det,
        ];
        Some(Homography(inv).normalized())
    }

    fn normalized(self) -> Homography {
        let s = self.0[8];
        if s.abs() > 1e-15 { Homography(self.0.map(|v| v / s)) } else { self }
    }

    /// Rotation (degrees, counter-clockwise in image coordinates), mean scale and shift of the
    /// local linear part at `(x, y)`, for reports.
    pub fn describe_at(&self, x: f64, y: f64) -> (f64, f64, (f64, f64)) {
        let e = 0.5;
        let (px, py) = self.apply(x, y);
        let (ax, ay) = self.apply(x + e, y);
        let (bx, by) = self.apply(x, y + e);
        let j = [[(ax - px) / e, (bx - px) / e], [(ay - py) / e, (by - py) / e]];
        let rot = (j[1][0] - j[0][1]).atan2(j[0][0] + j[1][1]).to_degrees();
        let scale = (j[0][0] * j[1][1] - j[0][1] * j[1][0]).abs().sqrt();
        (rot, scale, (px - x, py - y))
    }

    /// Least-squares homography mapping `src[i]` onto `dst[i]`: normalized linear solution
    /// (Hartley 1997) refined by Gauss–Newton on the transfer error. Needs ≥ 4 pairs in
    /// general position.
    pub fn fit(src: &[(f64, f64)], dst: &[(f64, f64)]) -> Option<Homography> {
        let n = src.len();
        if n < 4 || dst.len() != n || src.iter().chain(dst).any(|p| !p.0.is_finite() || !p.1.is_finite()) {
            return None;
        }
        let ts = normalizer(src)?;
        let td = normalizer(dst)?;
        let s: Vec<(f64, f64)> = src.iter().map(|p| ts.apply(p.0, p.1)).collect();
        let d: Vec<(f64, f64)> = dst.iter().map(|p| td.apply(p.0, p.1)).collect();
        // Linear: h8 = 1, 8 unknowns.
        let mut ata = vec![0.0; 64];
        let mut atb = vec![0.0; 8];
        for (&(x, y), &(u, v)) in s.iter().zip(&d) {
            for (row, rhs) in
                [([x, y, 1.0, 0.0, 0.0, 0.0, -u * x, -u * y], u), ([0.0, 0.0, 0.0, x, y, 1.0, -v * x, -v * y], v)]
            {
                for i in 0..8 {
                    atb[i] += row[i] * rhs;
                    for j in 0..8 {
                        ata[i * 8 + j] += row[i] * row[j];
                    }
                }
            }
        }
        let sol = solve(ata, atb, 8, 1)?;
        let mut h = [sol[0], sol[1], sol[2], sol[3], sol[4], sol[5], sol[6], sol[7], 1.0];
        // Gauss–Newton on the geometric error.
        for _ in 0..6 {
            let mut jtj = vec![0.0; 64];
            let mut jtr = vec![0.0; 8];
            for (&(x, y), &(u, v)) in s.iter().zip(&d) {
                let w = h[6] * x + h[7] * y + 1.0;
                if w.abs() < 1e-9 {
                    return None;
                }
                let px = (h[0] * x + h[1] * y + h[2]) / w;
                let py = (h[3] * x + h[4] * y + h[5]) / w;
                let jx = [x / w, y / w, 1.0 / w, 0.0, 0.0, 0.0, -x * px / w, -y * px / w];
                let jy = [0.0, 0.0, 0.0, x / w, y / w, 1.0 / w, -x * py / w, -y * py / w];
                for (jr, r) in [(jx, u - px), (jy, v - py)] {
                    for i in 0..8 {
                        jtr[i] += jr[i] * r;
                        for j in 0..8 {
                            jtj[i * 8 + j] += jr[i] * jr[j];
                        }
                    }
                }
            }
            let Some(step) = solve(jtj, jtr, 8, 1) else { break };
            let mut norm = 0.0;
            for i in 0..8 {
                h[i] += step[i];
                norm += step[i] * step[i];
            }
            if norm < 1e-24 {
                break;
            }
        }
        let hn = Homography(h);
        let td_inv = td.inverse()?;
        let out = td_inv.after(&hn).after(&ts);
        out.0.iter().all(|v| v.is_finite()).then_some(out)
    }
}

/// Similarity that moves the centroid to 0 and scales the mean distance to √2.
fn normalizer(p: &[(f64, f64)]) -> Option<Homography> {
    let n = p.len() as f64;
    let (cx, cy) = p.iter().fold((0.0, 0.0), |a, q| (a.0 + q.0 / n, a.1 + q.1 / n));
    let md = p.iter().map(|q| ((q.0 - cx).powi(2) + (q.1 - cy).powi(2)).sqrt()).sum::<f64>() / n;
    if md <= 1e-12 {
        return None;
    }
    let s = std::f64::consts::SQRT_2 / md;
    Some(Homography([s, 0.0, -s * cx, 0.0, s, -s * cy, 0.0, 0.0, 1.0]))
}

/// A smooth displacement field tabulated on grid nodes spaced `step` pixels apart (bilinear in
/// between), covering a `width × height` image.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ResidualGrid {
    pub step: f64,
    pub nx: usize,
    pub ny: usize,
    pub dx: Vec<f32>,
    pub dy: Vec<f32>,
}

impl ResidualGrid {
    #[inline]
    pub fn at(&self, x: f64, y: f64) -> (f64, f64) {
        let gx = (x / self.step).clamp(0.0, (self.nx - 1) as f64);
        let gy = (y / self.step).clamp(0.0, (self.ny - 1) as f64);
        let (x0, y0) = (gx.floor() as usize, gy.floor() as usize);
        let (x1, y1) = ((x0 + 1).min(self.nx - 1), (y0 + 1).min(self.ny - 1));
        let (fx, fy) = (gx - x0 as f64, gy - y0 as f64);
        let s = |v: &[f32]| {
            let a = f64::from(v[y0 * self.nx + x0]) * (1.0 - fx) + f64::from(v[y0 * self.nx + x1]) * fx;
            let b = f64::from(v[y1 * self.nx + x0]) * (1.0 - fx) + f64::from(v[y1 * self.nx + x1]) * fx;
            a * (1.0 - fy) + b * fy
        };
        (s(&self.dx), s(&self.dy))
    }

    /// Tabulate `f(x, y)` on a grid covering `width × height`.
    pub fn tabulate(width: usize, height: usize, f: impl Fn(f64, f64) -> (f64, f64) + Sync) -> Option<Self> {
        let step = (width.max(height) as f64 / 64.0).max(16.0);
        let nx = ((width.max(1) - 1) as f64 / step).ceil() as usize + 1;
        let ny = ((height.max(1) - 1) as f64 / step).ceil() as usize + 1;
        let nodes: Vec<(f32, f32)> = (0..nx * ny)
            .into_par_iter()
            .map(|k| {
                let (vx, vy) = f((k % nx) as f64 * step, (k / nx) as f64 * step);
                (vx as f32, vy as f32)
            })
            .collect();
        if nodes.iter().any(|v| !v.0.is_finite() || !v.1.is_finite()) {
            return None;
        }
        Some(Self { step, nx, ny, dx: nodes.iter().map(|v| v.0).collect(), dy: nodes.iter().map(|v| v.1).collect() })
    }

    /// Fit a regularized thin-plate spline to displacements `d[i]` observed at `p[i]` and
    /// tabulate it (see [`Tps::fit`]).
    pub fn fit_tps(p: &[(f64, f64)], d: &[(f64, f64)], width: usize, height: usize, smoothing: f64) -> Option<Self> {
        let tps = Tps::fit(p, d, width.max(height) as f64, smoothing)?;
        Self::tabulate(width, height, |x, y| tps.eval(x, y))
    }
}

/// A 2-D vector thin-plate spline `f(p) = a0 + a1·x + a2·y + Σ wᵢ·U(|p − pᵢ|)`, with
/// `U(r) = r² ln r`, fitted with a ridge term (smoothing spline; Wahba 1990, ch. 2).
pub struct Tps {
    scale: f64,
    q: Vec<(f64, f64)>,
    /// `(n + 3) × 2` coefficients: kernel weights, then the affine part.
    coef: Vec<f64>,
}

#[inline]
fn tps_u(r2: f64) -> f64 {
    if r2 > 1e-20 { 0.5 * r2 * r2.ln() } else { 0.0 }
}

impl Tps {
    /// Coordinates are divided by `scale` (e.g. the image size) for conditioning; `smoothing`
    /// is the ridge weight in those units. `None` if there are fewer than 10 points or the
    /// system is singular.
    pub fn fit(p: &[(f64, f64)], d: &[(f64, f64)], scale: f64, smoothing: f64) -> Option<Self> {
        let n = p.len();
        if n < 10 || d.len() != n || scale.is_nan() || scale <= 0.0 {
            return None;
        }
        let q: Vec<(f64, f64)> = p.iter().map(|a| (a.0 / scale, a.1 / scale)).collect();
        let m = n + 3;
        let mut a = vec![0.0; m * m];
        for i in 0..n {
            for j in 0..n {
                a[i * m + j] = tps_u((q[i].0 - q[j].0).powi(2) + (q[i].1 - q[j].1).powi(2));
            }
            a[i * m + i] += smoothing;
            for (k, v) in [1.0, q[i].0, q[i].1].into_iter().enumerate() {
                a[i * m + n + k] = v;
                a[(n + k) * m + i] = v;
            }
        }
        let mut b = vec![0.0; m * 2];
        for i in 0..n {
            b[i * 2] = d[i].0;
            b[i * 2 + 1] = d[i].1;
        }
        let coef = solve(a, b, m, 2)?;
        Some(Self { scale, q, coef })
    }

    pub fn eval(&self, x: f64, y: f64) -> (f64, f64) {
        let (x, y) = (x / self.scale, y / self.scale);
        let n = self.q.len();
        let c = &self.coef;
        let mut vx = c[n * 2] + c[(n + 1) * 2] * x + c[(n + 2) * 2] * y;
        let mut vy = c[n * 2 + 1] + c[(n + 1) * 2 + 1] * x + c[(n + 2) * 2 + 1] * y;
        for (i, q) in self.q.iter().enumerate() {
            let k = tps_u((x - q.0).powi(2) + (y - q.1).powi(2));
            vx += c[i * 2] * k;
            vy += c[i * 2 + 1] * k;
        }
        (vx, vy)
    }
}

/// Reference pixel → frame pixel.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct WarpModel {
    pub homography: Homography,
    pub grid: Option<ResidualGrid>,
}

impl WarpModel {
    #[inline]
    pub fn map(&self, x: f64, y: f64) -> (f64, f64) {
        let (u, v) = self.homography.apply(x, y);
        match &self.grid {
            Some(g) => {
                let (dx, dy) = g.at(x, y);
                (u + dx, v + dy)
            }
            None => (u, v),
        }
    }
}

/// Keys (1981) cubic convolution kernel, a = −0.5.
#[inline]
fn cubic(t: f64) -> f64 {
    let t = t.abs();
    if t < 1.0 {
        (1.5 * t - 2.5) * t * t + 1.0
    } else if t < 2.0 {
        ((-0.5 * t + 2.5) * t - 4.0) * t + 2.0
    } else {
        0.0
    }
}

/// Bicubic sample of one plane at `(x, y)`. NaN when outside the image or when any of the four
/// nearest pixels is missing (so masked areas never bleed); otherwise NaN taps further out are
/// skipped and the weights renormalized. Clamped to the range of the 2×2 neighbourhood to avoid
/// ringing around undersampled stars.
#[inline]
fn sample(p: &[f32], w: usize, h: usize, x: f64, y: f64) -> f32 {
    if !(x > -0.5 && y > -0.5 && x < w as f64 - 0.5 && y < h as f64 - 0.5) {
        return f32::NAN;
    }
    let (x0, y0) = (x.floor(), y.floor());
    let (fx, fy) = (x - x0, y - y0);
    let (ix, iy) = (x0 as isize, y0 as isize);
    let at = |cx: isize, cy: isize| {
        let cx = cx.clamp(0, w as isize - 1) as usize;
        let cy = cy.clamp(0, h as isize - 1) as usize;
        p[cy * w + cx]
    };
    let (mut lo, mut hi) = (f32::INFINITY, f32::NEG_INFINITY);
    for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
        let v = at(ix + dx, iy + dy);
        if !v.is_finite() {
            return f32::NAN;
        }
        lo = lo.min(v);
        hi = hi.max(v);
    }
    let wx = [cubic(fx + 1.0), cubic(fx), cubic(1.0 - fx), cubic(2.0 - fx)];
    let wy = [cubic(fy + 1.0), cubic(fy), cubic(1.0 - fy), cubic(2.0 - fy)];
    let (mut sum, mut sw) = (0.0, 0.0);
    for (j, wyj) in wy.iter().enumerate() {
        for (i, wxi) in wx.iter().enumerate() {
            let v = at(ix + i as isize - 1, iy + j as isize - 1);
            if v.is_finite() {
                let k = wxi * wyj;
                sum += k * f64::from(v);
                sw += k;
            }
        }
    }
    if sw.abs() < 0.5 {
        return f32::NAN;
    }
    ((sum / sw) as f32).clamp(lo, hi)
}

/// Resample `src` onto a `w × h` reference grid through `model` (reference → frame).
pub fn warp(src: &Image, model: &WarpModel, w: usize, h: usize) -> Image {
    let mut out = Image::new(w, h, src.channels());
    let (sw, sh) = (src.width(), src.height());
    // Map once per pixel, shared by all channels.
    let coords: Vec<(f32, f32)> = (0..w * h)
        .into_par_iter()
        .map(|i| {
            let (x, y) = model.map((i % w) as f64, (i / w) as f64);
            (x as f32, y as f32)
        })
        .collect();
    for c in 0..src.channels() {
        let p = src.plane(c);
        out.plane_mut(c).par_iter_mut().zip(coords.par_iter()).for_each(|(o, &(x, y))| {
            *o = sample(p, sw, sh, f64::from(x), f64::from(y));
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rot_homography() -> Homography {
        // K·R·K⁻¹ for a 2° rotation about a tilted axis, f = 400 px, centre (320, 210).
        let (f, cx, cy) = (400.0, 320.0, 210.0);
        let axis = {
            let a: [f64; 3] = [-0.3, -0.8, 0.5];
            let n = (a[0] * a[0] + a[1] * a[1] + a[2] * a[2]).sqrt();
            [a[0] / n, a[1] / n, a[2] / n]
        };
        let t = 2f64.to_radians();
        let (s, c) = t.sin_cos();
        let [x, y, z] = axis;
        let r = [
            c + x * x * (1.0 - c),
            x * y * (1.0 - c) - z * s,
            x * z * (1.0 - c) + y * s,
            y * x * (1.0 - c) + z * s,
            c + y * y * (1.0 - c),
            y * z * (1.0 - c) - x * s,
            z * x * (1.0 - c) - y * s,
            z * y * (1.0 - c) + x * s,
            c + z * z * (1.0 - c),
        ];
        let k = Homography([f, 0.0, cx, 0.0, f, cy, 0.0, 0.0, 1.0]);
        k.after(&Homography(r)).after(&k.inverse().unwrap())
    }

    #[test]
    fn fit_recovers_exact_homography() {
        let h = rot_homography();
        let src: Vec<(f64, f64)> = (0..60).map(|i| ((i * 37 % 640) as f64, (i * 53 % 420) as f64)).collect();
        let dst: Vec<(f64, f64)> = src.iter().map(|p| h.apply(p.0, p.1)).collect();
        let f = Homography::fit(&src, &dst).unwrap();
        for p in &src {
            let (a, b) = (f.apply(p.0, p.1), h.apply(p.0, p.1));
            assert!((a.0 - b.0).abs() < 1e-6 && (a.1 - b.1).abs() < 1e-6);
        }
        let inv = h.inverse().unwrap();
        let (x, y) = inv.apply(h.apply(100.0, 50.0).0, h.apply(100.0, 50.0).1);
        assert!((x - 100.0).abs() < 1e-9 && (y - 50.0).abs() < 1e-9);
        assert!(Homography::fit(&src[..3], &dst[..3]).is_none());
    }

    #[test]
    fn tps_grid_absorbs_distortion() {
        let (w, h) = (640usize, 420usize);
        let pts: Vec<(f64, f64)> = (0..150).map(|i| ((i * 97 % w) as f64, (i * 61 % h) as f64)).collect();
        // Barrel-like residual of up to ~3 px.
        let field = |x: f64, y: f64| {
            let (u, v) = ((x - 320.0) / 320.0, (y - 210.0) / 320.0);
            let r2 = u * u + v * v;
            (2.0 * u * r2, 2.0 * v * r2)
        };
        let d: Vec<(f64, f64)> = pts.iter().map(|p| field(p.0, p.1)).collect();
        let g = ResidualGrid::fit_tps(&pts, &d, w, h, 1e-6).unwrap();
        let mut worst: f64 = 0.0;
        for y in (20..400).step_by(37) {
            for x in (20..620).step_by(41) {
                let (a, b) = (g.at(x as f64, y as f64), field(x as f64, y as f64));
                worst = worst.max(((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt());
            }
        }
        assert!(worst < 0.15, "worst {worst}");
    }

    #[test]
    fn warp_shift_and_nan_guard() {
        let mut img = Image::new(40, 30, 1);
        for y in 0..30 {
            for x in 0..40 {
                img.set(x, y, 0, (x + 2 * y) as f32);
            }
        }
        img.set(20, 15, 0, f32::NAN);
        let m = WarpModel { homography: Homography([1.0, 0.0, 1.0, 0.0, 1.0, 2.0, 0.0, 0.0, 1.0]), grid: None };
        let out = warp(&img, &m, 40, 30);
        assert_eq!(out.get(5, 5, 0), (6 + 2 * 7) as f32);
        assert!(out.get(19, 13, 0).is_nan());
        assert!(out.get(39, 29, 0).is_nan());
    }
}
