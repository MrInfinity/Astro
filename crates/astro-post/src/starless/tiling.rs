//! Overlapping tiles with cosine-blended seams.
//!
//! Tiles of `tile × tile` start at `−pad` and advance by `stride = tile − 2·pad`, so neighbours
//! overlap by `2·pad` pixels; samples outside the image are mirrored. Each tile's result is
//! weighted by a separable window that is 1 in the middle and ramps as `sin²` over the `2·pad`
//! samples at each edge. Within an overlap the ramps of two neighbours are `sin²` and `cos²` of
//! the same angle, so the weights sum to 1 (partition of unity) and seams vanish; the outermost
//! samples of a tile — where a CNN sees padding — get almost no weight. The accumulated sum is
//! divided by the accumulated weight, which also handles image borders and small images.

use std::sync::atomic::AtomicBool;

use astro_core::Image;
use rayon::prelude::*;

use super::{Progress, check_cancel};
use crate::util::reflect;
use crate::{PostError, Result};

/// Tile origins along an axis of length `n`.
pub fn origins(n: usize, tile: usize, pad: usize) -> Vec<isize> {
    let stride = (tile - 2 * pad).max(1) as isize;
    let (tile, pad) = (tile as isize, pad as isize);
    let mut out = Vec::new();
    let mut s = -pad;
    loop {
        out.push(s);
        if s + tile - pad >= n as isize {
            break;
        }
        s += stride;
    }
    out
}

/// 1-D blending window of length `tile` with `sin²` ramps of `2·pad` samples.
pub fn window(tile: usize, pad: usize) -> Vec<f32> {
    let l = 2 * pad;
    (0..tile)
        .map(|i| {
            if l == 0 {
                return 1.0;
            }
            let ramp = |j: usize| {
                let t = std::f64::consts::FRAC_PI_2 * (j as f64 + 0.5) / l as f64;
                t.sin().powi(2) as f32
            };
            let mut v = 1.0f32;
            if i < l {
                v = v.min(ramp(i));
            }
            if i + l >= tile {
                v = v.min(ramp(tile - 1 - i));
            }
            v
        })
        .collect()
}

/// Run `f` on every tile of `img` and blend the results. `f` receives the tile as planar
/// `channels × tile × tile` samples (mirrored outside the image) and must return the same
/// number of samples.
pub fn run_tiled<F>(
    img: &Image,
    tile: usize,
    pad: usize,
    mut f: F,
    progress: Progress<'_>,
    cancel: &AtomicBool,
) -> Result<Image>
where
    F: FnMut(&[f32]) -> Result<Vec<f32>>,
{
    if tile == 0 || 2 * pad >= tile {
        return Err(PostError::InvalidInput(format!("bad tiling: tile {tile}, overlap {pad}")));
    }
    let (w, h, c) = (img.width(), img.height(), img.channels());
    let xs = origins(w, tile, pad);
    let ys = origins(h, tile, pad);
    let win = window(tile, pad);
    let mut acc = vec![0f32; w * h * c];
    let mut wsum = vec![0f32; w * h];
    let total = xs.len() * ys.len();
    let tt = tile * tile;
    let mut buf = vec![0f32; c * tt];
    let mut done = 0usize;
    for &oy in &ys {
        for &ox in &xs {
            check_cancel(cancel)?;
            buf.par_chunks_mut(tile).enumerate().for_each(|(k, row)| {
                let (ch, ty) = (k / tile, k % tile);
                let sy = reflect(oy + ty as isize, h);
                let src = &img.plane(ch)[sy * w..(sy + 1) * w];
                for (tx, v) in row.iter_mut().enumerate() {
                    *v = src[reflect(ox + tx as isize, w)];
                }
            });
            let out = f(&buf)?;
            if out.len() != c * tt {
                return Err(PostError::Numerical(format!(
                    "tile function returned {} samples, expected {}",
                    out.len(),
                    c * tt
                )));
            }
            // Accumulate the part of the tile inside the image.
            let y0 = oy.max(0) as usize;
            let y1 = ((oy + tile as isize).max(0) as usize).min(h);
            let x0 = ox.max(0) as usize;
            let x1 = ((ox + tile as isize).max(0) as usize).min(w);
            for y in y0..y1 {
                let ty = (y as isize - oy) as usize;
                let wy = win[ty];
                for x in x0..x1 {
                    let tx = (x as isize - ox) as usize;
                    let wt = wy * win[tx];
                    wsum[y * w + x] += wt;
                    for ch in 0..c {
                        acc[ch * w * h + y * w + x] += wt * out[ch * tt + ty * tile + tx];
                    }
                }
            }
            done += 1;
            progress(done as f64 / total as f64);
        }
    }
    let n = w * h;
    acc.par_chunks_mut(n).for_each(|plane| {
        plane.iter_mut().zip(&wsum).for_each(|(v, &s)| *v = if s > 0.0 { *v / s } else { 0.0 });
    });
    Ok(Image::from_planar(w, h, c, acc)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use astro_core::rng::Rng;

    fn noop(_: f64) {}

    #[test]
    fn windows_partition_unity() {
        let (tile, pad) = (64, 8);
        let win = window(tile, pad);
        let stride = tile - 2 * pad;
        for j in 0..2 * pad {
            let s = win[stride + j] + win[j];
            assert!((s - 1.0).abs() < 1e-6, "{j}: {s}");
        }
        assert!(win[0] < 0.01 && win[tile / 2] == 1.0);
        let o = origins(100, 64, 8);
        assert_eq!(o[0], -8);
        assert!(*o.last().unwrap() + 64 - 8 >= 100);
    }

    #[test]
    fn identity_and_constant_tiles() {
        let mut rng = Rng::new(3);
        for &(w, h, c, tile, pad) in
            &[(130, 97, 3, 64, 8), (40, 30, 1, 64, 16), (257, 256, 1, 256, 32), (5, 3, 2, 32, 4)]
        {
            let data: Vec<f32> = (0..w * h * c).map(|_| rng.uniform() as f32).collect();
            let img = Image::from_planar(w, h, c, data).unwrap();
            let out = run_tiled(&img, tile, pad, |t| Ok(t.to_vec()), &noop, &AtomicBool::new(false)).unwrap();
            for (a, b) in out.data().iter().zip(img.data()) {
                assert!((a - b).abs() < 1e-5, "{w}x{h}: {a} vs {b}");
            }
            let ones = run_tiled(&img, tile, pad, |t| Ok(vec![1.0; t.len()]), &noop, &AtomicBool::new(false)).unwrap();
            assert!(ones.data().iter().all(|v| (v - 1.0).abs() < 1e-5));
        }
    }

    #[test]
    fn seams_are_blended() {
        // Every tile returns a different constant: the blended result must change smoothly
        // (no jump larger than the per-pixel ramp step) instead of stepping at tile borders.
        let (w, h, tile, pad) = (300, 200, 64, 12);
        let img = Image::new(w, h, 1);
        let mut k = 0u64;
        let mut rng = Rng::new(9);
        let out = run_tiled(
            &img,
            tile,
            pad,
            |t| {
                k += 1;
                let v = rng.uniform() as f32;
                Ok(vec![v; t.len()])
            },
            &noop,
            &AtomicBool::new(false),
        )
        .unwrap();
        let p = out.plane(0);
        let mut max_jump = 0f32;
        for y in 0..h {
            for x in 1..w {
                max_jump = max_jump.max((p[y * w + x] - p[y * w + x - 1]).abs());
            }
        }
        for y in 1..h {
            for x in 0..w {
                max_jump = max_jump.max((p[y * w + x] - p[(y - 1) * w + x]).abs());
            }
        }
        // A hard seam would jump by up to 1; the sin² ramp over 2·pad = 24 px limits it to ≈ π/48.
        assert!(max_jump < 0.08, "max jump {max_jump}");
        assert!(k > 6);
        // Bad sizes and wrong-length results are errors, not panics.
        assert!(run_tiled(&img, 16, 8, |t| Ok(t.to_vec()), &noop, &AtomicBool::new(false)).is_err());
        assert!(run_tiled(&img, 64, 8, |_| Ok(vec![0.0; 3]), &noop, &AtomicBool::new(false)).is_err());
        assert!(matches!(
            run_tiled(&img, 64, 8, |t| Ok(t.to_vec()), &noop, &AtomicBool::new(true)),
            Err(PostError::Cancelled)
        ));
    }
}
