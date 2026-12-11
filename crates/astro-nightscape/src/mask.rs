//! Sky/foreground masks: horizon lines, polylines (editable JSON), user mask images, and
//! feathering by a signed Euclidean distance transform.
//!
//! Convention: a mask value of 1 is sky, 0 is foreground. A horizon line gives, per column,
//! the continuous `y` of the sky/ground edge (pixel centres at integer coordinates): pixel
//! `(x, y)` is sky when `y < horizon[x]`.

use std::path::Path;

use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::{NightscapeError, Result};

/// Editable horizon: a polyline in the pixel coordinates of a `width × height` frame (points
/// are rescaled if the frame has another size). Sky is above the line. Saved as
/// `astro-app/horizon@1` JSON.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HorizonPolyline {
    #[serde(default = "schema")]
    pub schema: String,
    pub width: usize,
    pub height: usize,
    /// `[x, y]` points; sorted by `x` on use.
    pub points: Vec<[f64; 2]>,
}

fn schema() -> String {
    "astro-app/horizon@1".into()
}

impl HorizonPolyline {
    pub fn new(width: usize, height: usize, points: Vec<[f64; 2]>) -> Self {
        Self { schema: schema(), width, height, points }
    }

    pub fn load(path: &Path) -> Result<Self> {
        let bytes = std::fs::read(path).map_err(|e| NightscapeError::Input(format!("{}: {e}", path.display())))?;
        let p: Self = serde_json::from_slice(&bytes)
            .map_err(|e| NightscapeError::Input(format!("{}: not a horizon file: {e}", path.display())))?;
        p.validate()?;
        Ok(p)
    }

    pub fn validate(&self) -> Result<()> {
        if self.points.is_empty() {
            return Err(NightscapeError::Input("the horizon has no points".into()));
        }
        if self.points.iter().any(|p| !p[0].is_finite() || !p[1].is_finite()) {
            return Err(NightscapeError::Input("the horizon has non-finite points".into()));
        }
        Ok(())
    }

    /// Per-column horizon for a `w × h` frame.
    pub fn to_line(&self, w: usize, h: usize) -> Vec<f32> {
        let sx = if self.width > 0 { w as f64 / self.width as f64 } else { 1.0 };
        let sy = if self.height > 0 { h as f64 / self.height as f64 } else { 1.0 };
        let mut pts: Vec<(f64, f64)> = self
            .points
            .iter()
            .filter(|p| p[0].is_finite() && p[1].is_finite())
            .map(|p| ((p[0] + 0.5) * sx - 0.5, (p[1] + 0.5) * sy - 0.5))
            .collect();
        pts.sort_by(|a, b| a.0.total_cmp(&b.0));
        (0..w)
            .map(|x| {
                let x = x as f64;
                let y = match pts.iter().position(|p| p.0 >= x) {
                    None => pts.last().map_or(h as f64, |p| p.1),
                    Some(0) => pts[0].1,
                    Some(i) => {
                        let (a, b) = (pts[i - 1], pts[i]);
                        let t = if b.0 > a.0 { (x - a.0) / (b.0 - a.0) } else { 1.0 };
                        a.1 + t * (b.1 - a.1)
                    }
                };
                y as f32
            })
            .collect()
    }

    /// Simplify a per-column line (Douglas–Peucker), keeping at most `max_points` points.
    pub fn from_line(line: &[f32], w: usize, h: usize, max_points: usize) -> Self {
        let pts: Vec<(f64, f64)> = line.iter().enumerate().map(|(x, &y)| (x as f64, f64::from(y))).collect();
        if pts.len() < 2 {
            return Self::new(w, h, pts.iter().map(|p| [p.0, p.1]).collect());
        }
        let mut tol = 0.75;
        loop {
            let mut keep = vec![false; pts.len()];
            keep[0] = true;
            keep[pts.len() - 1] = true;
            douglas_peucker(&pts, 0, pts.len() - 1, tol, &mut keep);
            let out: Vec<[f64; 2]> =
                pts.iter().zip(&keep).filter(|(_, k)| **k).map(|(p, _)| [p.0, (p.1 * 10.0).round() / 10.0]).collect();
            if out.len() <= max_points.max(2) || tol > 1e4 {
                return Self::new(w, h, out);
            }
            tol *= 1.5;
        }
    }
}

fn douglas_peucker(p: &[(f64, f64)], a: usize, b: usize, tol: f64, keep: &mut [bool]) {
    if b <= a + 1 {
        return;
    }
    let (pa, pb) = (p[a], p[b]);
    let (dx, dy) = (pb.0 - pa.0, pb.1 - pa.1);
    let len = (dx * dx + dy * dy).sqrt().max(1e-12);
    let (mut worst, mut idx) = (0.0, a);
    for (i, q) in p.iter().enumerate().take(b).skip(a + 1) {
        let d = ((q.0 - pa.0) * dy - (q.1 - pa.1) * dx).abs() / len;
        if d > worst {
            worst = d;
            idx = i;
        }
    }
    if worst > tol {
        keep[idx] = true;
        douglas_peucker(p, a, idx, tol, keep);
        douglas_peucker(p, idx, b, tol, keep);
    }
}

/// Binary sky map from a per-column horizon.
pub fn sky_from_line(line: &[f32], w: usize, h: usize) -> Vec<bool> {
    let mut sky = vec![false; w * h];
    sky.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        for (x, v) in row.iter_mut().enumerate() {
            *v = (y as f32) < line.get(x).copied().unwrap_or(0.0);
        }
    });
    sky
}

/// Read a mask image (PNG/TIFF/FITS/XISF; white = sky), resized to `w × h` (nearest
/// neighbour), thresholded at half its maximum.
pub fn sky_from_image(path: &Path, w: usize, h: usize) -> Result<Vec<bool>> {
    let ext = path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).unwrap_or_default();
    let img = if matches!(ext.as_str(), "png" | "tif" | "tiff") {
        astro_io::export::read_export(path)
    } else {
        astro_io::read(path).map(|f| f.image)
    }
    .map_err(|e| NightscapeError::Input(format!("mask {}: {e}", path.display())))?;
    let (mw, mh) = (img.width(), img.height());
    let lum: Vec<f32> = (0..mw * mh)
        .map(|i| {
            let n = img.channels().min(3);
            (0..n).map(|c| img.plane(c)[i]).sum::<f32>() / n as f32
        })
        .collect();
    let max = lum.iter().copied().filter(|v| v.is_finite()).fold(0.0f32, f32::max);
    if max <= 0.0 {
        return Err(NightscapeError::Input(format!("mask {} is all black (no sky)", path.display())));
    }
    let thr = 0.5 * max;
    let mut sky = vec![false; w * h];
    sky.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        let my = ((y as f64 + 0.5) * mh as f64 / h as f64) as usize;
        for (x, v) in row.iter_mut().enumerate() {
            let mx = ((x as f64 + 0.5) * mw as f64 / w as f64) as usize;
            *v = lum[my.min(mh - 1) * mw + mx.min(mw - 1)] >= thr;
        }
    });
    Ok(sky)
}

const BIG: f32 = 1e20;

/// 1-D squared distance transform of a sampled function (Felzenszwalb & Huttenlocher 2012,
/// Theory of Computing 8, 415).
fn dt1d(f: &[f32], d: &mut [f32], v: &mut [usize], z: &mut [f32]) {
    let n = f.len();
    let mut k = 0usize;
    v[0] = 0;
    z[0] = f32::NEG_INFINITY;
    z[1] = f32::INFINITY;
    for q in 1..n {
        let s = loop {
            let p = v[k];
            let s = ((f[q] + (q * q) as f32) - (f[p] + (p * p) as f32)) / (2.0 * (q as f32 - p as f32));
            if s <= z[k] {
                k -= 1; // z[0] = −∞, so k never underflows
            } else {
                break s;
            }
        };
        k += 1;
        v[k] = q;
        z[k] = s;
        z[k + 1] = f32::INFINITY;
    }
    k = 0;
    for (q, dq) in d.iter_mut().enumerate() {
        while z[k + 1] < q as f32 {
            k += 1;
        }
        let p = v[k];
        *dq = (q as f32 - p as f32).powi(2) + f[p];
    }
}

/// Euclidean distance (pixels) from every pixel to the nearest pixel where `feature` is true;
/// `BIG.sqrt()` if there is none.
fn edt(feature: &[bool], w: usize, h: usize) -> Vec<f32> {
    let mut g: Vec<f32> = feature.iter().map(|&f| if f { 0.0 } else { BIG }).collect();
    // Columns.
    let mut cols = vec![0f32; w * h];
    cols.par_chunks_mut(h).enumerate().for_each(|(x, col)| {
        let f: Vec<f32> = (0..h).map(|y| g[y * w + x]).collect();
        let (mut v, mut z) = (vec![0usize; h], vec![0f32; h + 1]);
        dt1d(&f, col, &mut v, &mut z);
    });
    g.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        let f: Vec<f32> = (0..w).map(|x| cols[x * h + y]).collect();
        let (mut v, mut z) = (vec![0usize; w], vec![0f32; w + 1]);
        dt1d(&f, row, &mut v, &mut z);
    });
    g.par_iter_mut().for_each(|v| *v = v.min(BIG).sqrt());
    g
}

/// A full-resolution sky mask.
pub struct SkyMask {
    pub width: usize,
    pub height: usize,
    /// Feathered sky weight 0..1.
    pub weight: Vec<f32>,
    /// Signed distance to the sky/foreground edge in pixels (positive in the sky).
    pub distance: Vec<f32>,
}

impl SkyMask {
    /// Feather a binary sky map over `feather` pixels centred on the edge (smoothstep).
    pub fn from_binary(sky: &[bool], w: usize, h: usize, feather: f64) -> Result<Self> {
        if !sky.iter().any(|&s| s) {
            return Err(NightscapeError::Input("the mask contains no sky".into()));
        }
        let to_ground = edt(&sky.iter().map(|s| !s).collect::<Vec<_>>(), w, h);
        let to_sky = edt(sky, w, h);
        let distance: Vec<f32> = sky
            .par_iter()
            .zip(to_ground.par_iter().zip(to_sky.par_iter()))
            .map(|(&s, (&dg, &ds))| if s { dg - 0.5 } else { -(ds - 0.5) })
            .collect();
        drop((to_ground, to_sky));
        let f = feather as f32;
        let weight = distance
            .par_iter()
            .map(|&d| {
                if f <= 0.0 {
                    return if d > 0.0 { 1.0 } else { 0.0 };
                }
                let t = (0.5 + d / f).clamp(0.0, 1.0);
                t * t * (3.0 - 2.0 * t)
            })
            .collect();
        Ok(Self { width: w, height: h, weight, distance })
    }

    pub fn distance_at(&self, x: f64, y: f64) -> f32 {
        let (xi, yi) = (x.round(), y.round());
        if xi < 0.0 || yi < 0.0 || xi >= self.width as f64 || yi >= self.height as f64 {
            return f32::NEG_INFINITY;
        }
        self.distance[yi as usize * self.width + xi as usize]
    }

    pub fn sky_fraction(&self) -> f64 {
        self.distance.iter().filter(|d| **d > 0.0).count() as f64 / self.distance.len().max(1) as f64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edt_matches_brute_force() {
        let (w, h) = (23, 17);
        let feat: Vec<bool> = (0..w * h).map(|i| i % 37 == 5 || i == 100).collect();
        let d = edt(&feat, w, h);
        for y in 0..h {
            for x in 0..w {
                let mut best = f32::INFINITY;
                for (i, _) in feat.iter().enumerate().filter(|(_, f)| **f) {
                    let (fx, fy) = ((i % w) as f32, (i / w) as f32);
                    best = best.min(((fx - x as f32).powi(2) + (fy - y as f32).powi(2)).sqrt());
                }
                assert!((d[y * w + x] - best).abs() < 1e-3, "{x},{y}: {} vs {best}", d[y * w + x]);
            }
        }
    }

    #[test]
    fn polyline_round_trip_and_feather() {
        let (w, h) = (200usize, 100usize);
        let line: Vec<f32> = (0..w).map(|x| 60.0 + 10.0 * ((x as f32) / 30.0).sin()).collect();
        let poly = HorizonPolyline::from_line(&line, w, h, 64);
        assert!(poly.points.len() <= 64);
        let back = poly.to_line(w, h);
        let worst = line.iter().zip(&back).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
        assert!(worst < 1.5, "worst {worst}");
        // Scaled to a frame twice the size.
        let big = poly.to_line(2 * w, 2 * h);
        assert!((big[100] - (2.0 * line[50] + 0.5)).abs() < 2.0);
        let json = serde_json::to_string(&poly).unwrap();
        assert!(json.contains("astro-app/horizon@1"));

        let sky = sky_from_line(&line, w, h);
        let m = SkyMask::from_binary(&sky, w, h, 20.0).unwrap();
        let col: Vec<f32> = (0..h).map(|y| m.weight[y * w + 30]).collect();
        assert!(col.windows(2).all(|p| p[1] <= p[0] + 1e-6), "monotone down the column");
        assert_eq!(col[0], 1.0);
        assert_eq!(col[h - 1], 0.0);
        let edge = line[30].round() as usize;
        assert!((col[edge] - 0.5).abs() < 0.2);
        assert!(SkyMask::from_binary(&vec![false; w * h], w, h, 10.0).is_err());
    }

    #[test]
    fn mask_image_png() {
        let dir = tempfile::tempdir().unwrap();
        let mut img = astro_core::Image::new(50, 40, 1);
        for y in 0..20 {
            for x in 0..50 {
                img.set(x, y, 0, 1.0);
            }
        }
        let p = dir.path().join("m.png");
        std::fs::write(&p, astro_io::export::encode_png(&img, astro_io::export::ExportDepth::U8).unwrap()).unwrap();
        let sky = sky_from_image(&p, 100, 80).unwrap();
        assert!(sky[39 * 100 + 10] && !sky[40 * 100 + 10]);
        assert!(sky_from_image(&dir.path().join("nope.png"), 10, 10).is_err());
    }
}
