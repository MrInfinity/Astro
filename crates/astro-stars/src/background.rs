//! Background and noise maps from a coarse mesh of sigma-clipped tile statistics.
//!
//! Following SExtractor (Bertin & Arnouts 1996, A&AS 117, 393): split the image into tiles,
//! estimate each tile's background and RMS with iterative κσ clipping, median-filter the mesh
//! (3×3) to suppress tiles dominated by bright objects, then interpolate bilinearly.

use astro_core::stats::{MAD_TO_SIGMA, median_in_place};
use rayon::prelude::*;

/// A smooth background and noise model for one plane.
#[derive(Clone, Debug)]
pub struct BackgroundMesh {
    width: usize,
    height: usize,
    tile: usize,
    nx: usize,
    ny: usize,
    bg: Vec<f32>,
    noise: Vec<f32>,
}

/// Robust location and scale: iterative 3σ clipping around the median, σ from the MAD.
pub fn clipped_location_scale(values: &mut Vec<f32>) -> (f32, f32) {
    values.retain(|v| v.is_finite());
    if values.is_empty() {
        return (0.0, 0.0);
    }
    let mut work = values.clone();
    let mut med = 0.0;
    let mut sigma = 0.0;
    for _ in 0..5 {
        med = median_in_place(&mut work);
        let mut dev: Vec<f32> = work.iter().map(|v| (v - med).abs()).collect();
        sigma = (f64::from(median_in_place(&mut dev)) * MAD_TO_SIGMA) as f32;
        if sigma <= 0.0 {
            break;
        }
        let (lo, hi) = (med - 3.0 * sigma, med + 3.0 * sigma);
        let before = work.len();
        work = values.iter().copied().filter(|v| (lo..=hi).contains(v)).collect();
        if work.len() == before || work.len() < 8 {
            break;
        }
    }
    (med, sigma)
}

impl BackgroundMesh {
    /// Estimate from a `width × height` plane with square tiles of `tile` pixels.
    pub fn estimate(plane: &[f32], width: usize, height: usize, tile: usize) -> Self {
        assert_eq!(plane.len(), width * height, "plane size");
        let tile = tile.clamp(8, width.max(height).max(8));
        let nx = width.div_ceil(tile).max(1);
        let ny = height.div_ceil(tile).max(1);
        // Subsample big tiles: ~4k samples is plenty for a median.
        let step = ((tile * tile) / 4096).max(1).isqrt().max(1);
        let cells: Vec<(f32, f32)> = (0..nx * ny)
            .into_par_iter()
            .map(|i| {
                let (tx, ty) = (i % nx, i / nx);
                let (x0, y0) = (tx * tile, ty * tile);
                let (x1, y1) = ((x0 + tile).min(width), (y0 + tile).min(height));
                let mut v = Vec::with_capacity(((x1 - x0) / step + 1) * ((y1 - y0) / step + 1));
                for y in (y0..y1).step_by(step) {
                    v.extend(plane[y * width + x0..y * width + x1].iter().step_by(step));
                }
                clipped_location_scale(&mut v)
            })
            .collect();
        let raw_bg: Vec<f32> = cells.iter().map(|c| c.0).collect();
        let raw_noise: Vec<f32> = cells.iter().map(|c| c.1).collect();
        Self { width, height, tile, nx, ny, bg: median3x3(&raw_bg, nx, ny), noise: median3x3(&raw_noise, nx, ny) }
    }

    /// Pick a tile size suited to the image: ~1/16 of the short side, between 32 and 256 px.
    pub fn auto(plane: &[f32], width: usize, height: usize) -> Self {
        let tile = (width.min(height) / 16).clamp(32, 256);
        Self::estimate(plane, width, height, tile)
    }

    fn interp(&self, grid: &[f32], x: f64, y: f64) -> f32 {
        let t = self.tile as f64;
        let gx = (x / t - 0.5).clamp(0.0, (self.nx - 1) as f64);
        let gy = (y / t - 0.5).clamp(0.0, (self.ny - 1) as f64);
        let (ix, iy) = (gx.floor() as usize, gy.floor() as usize);
        let (ix1, iy1) = ((ix + 1).min(self.nx - 1), (iy + 1).min(self.ny - 1));
        let (fx, fy) = ((gx - ix as f64) as f32, (gy - iy as f64) as f32);
        let g = |cx: usize, cy: usize| grid[cy * self.nx + cx];
        let top = g(ix, iy) * (1.0 - fx) + g(ix1, iy) * fx;
        let bottom = g(ix, iy1) * (1.0 - fx) + g(ix1, iy1) * fx;
        top * (1.0 - fy) + bottom * fy
    }

    pub fn background_at(&self, x: f64, y: f64) -> f32 {
        self.interp(&self.bg, x, y)
    }

    pub fn noise_at(&self, x: f64, y: f64) -> f32 {
        self.interp(&self.noise, x, y)
    }

    /// Fill one image row of the interpolated background.
    pub fn background_row(&self, y: usize, out: &mut [f32]) {
        for (x, o) in out.iter_mut().enumerate() {
            *o = self.background_at(x as f64, y as f64);
        }
    }

    /// Full-resolution background map.
    pub fn render(&self) -> Vec<f32> {
        let mut out = vec![0f32; self.width * self.height];
        out.par_chunks_mut(self.width).enumerate().for_each(|(y, row)| self.background_row(y, row));
        out
    }

    /// Median background level over the mesh.
    pub fn median_background(&self) -> f32 {
        median_in_place(&mut self.bg.clone())
    }

    /// Median per-pixel noise (σ) over the mesh.
    pub fn median_noise(&self) -> f32 {
        median_in_place(&mut self.noise.clone())
    }

    pub fn tile(&self) -> usize {
        self.tile
    }
}

fn median3x3(grid: &[f32], nx: usize, ny: usize) -> Vec<f32> {
    let mut out = vec![0f32; grid.len()];
    let mut buf = Vec::with_capacity(9);
    for y in 0..ny {
        for x in 0..nx {
            buf.clear();
            for yy in y.saturating_sub(1)..=(y + 1).min(ny - 1) {
                for xx in x.saturating_sub(1)..=(x + 1).min(nx - 1) {
                    buf.push(grid[yy * nx + xx]);
                }
            }
            out[y * nx + x] = median_in_place(&mut buf);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use astro_core::rng::Rng;

    #[test]
    fn recovers_gradient_and_noise() {
        let (w, h) = (512, 384);
        let mut rng = Rng::new(7);
        let plane: Vec<f32> = (0..w * h)
            .map(|i| {
                let (x, y) = ((i % w) as f64, (i / w) as f64);
                (0.1 + 0.01 * x / w as f64 + 0.005 * y / h as f64 + 0.002 * rng.gaussian()) as f32
            })
            .collect();
        let m = BackgroundMesh::estimate(&plane, w, h, 64);
        for (x, y) in [(100.0, 100.0), (400.0, 300.0), (256.0, 192.0)] {
            let expect = 0.1 + 0.01 * x / w as f64 + 0.005 * y / h as f64;
            assert!((f64::from(m.background_at(x, y)) - expect).abs() < 6e-4, "{x},{y}");
        }
        assert!((m.median_noise() - 0.002).abs() < 1e-4, "{}", m.median_noise());
    }

    #[test]
    fn clipping_ignores_bright_outliers() {
        let mut v: Vec<f32> = (0..1000).map(|i| 1.0 + (i % 7) as f32 * 0.01).collect();
        v.extend(std::iter::repeat_n(50.0, 100));
        let (loc, _) = clipped_location_scale(&mut v);
        assert!((loc - 1.03).abs() < 0.02, "{loc}");
    }
}
