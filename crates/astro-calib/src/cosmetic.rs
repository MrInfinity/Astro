//! Cosmetic correction: hot and cold pixels.
//!
//! - **Defect map:** pixels deviating by more than `k·σ` from their CFA channel in a master dark
//!   (hot) or below a fraction of their channel level in a master flat (cold). σ is the MAD-based
//!   dispersion of that channel.
//! - **Per-frame detection:** isolated pixels that exceed every same-colour neighbour by more than
//!   `k·σ_noise` (or fall below all of them), catching cosmic rays and warm pixels the dark missed.
//!
//! Defects are replaced by the median of the same-colour neighbours in the 5×5 window (step 2
//! for CFA data), skipping neighbours that are defects themselves.

use std::collections::HashSet;

use astro_core::stats::{MAD_TO_SIGMA, median_in_place};
use astro_core::{CfaPattern, Image};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct CosmeticOptions {
    /// Hot threshold in σ for the master-dark defect map.
    pub hot_sigma: f32,
    /// Cold threshold as a fraction of the channel's median in the master flat.
    pub cold_fraction: f32,
    /// Per-frame isolated-pixel detection threshold in σ of the frame noise (0 disables).
    pub auto_sigma: f32,
}

impl Default for CosmeticOptions {
    fn default() -> Self {
        Self { hot_sigma: 5.0, cold_fraction: 0.5, auto_sigma: 8.0 }
    }
}

/// Sorted pixel indices (`y·w + x`) to repair.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DefectMap {
    pub pixels: Vec<u32>,
}

impl DefectMap {
    pub fn len(&self) -> usize {
        self.pixels.len()
    }
    pub fn is_empty(&self) -> bool {
        self.pixels.is_empty()
    }
    pub fn merge(&mut self, other: &DefectMap) {
        self.pixels.extend_from_slice(&other.pixels);
        self.pixels.sort_unstable();
        self.pixels.dedup();
    }
}

/// Same-colour stride and channel lookup for an image.
fn layout(cfa: Option<CfaPattern>) -> (isize, impl Fn(usize, usize) -> usize) {
    let step = if cfa.is_some() { 2 } else { 1 };
    (step, move |x: usize, y: usize| cfa.map_or(0, |p| p.channel_at(x, y)))
}

/// Median and σ of each CFA channel (index 0..3), or of the whole plane for mono.
fn channel_stats(plane: &[f32], w: usize, cfa: Option<CfaPattern>) -> [(f32, f32); 3] {
    let (_, chan) = layout(cfa);
    let mut buckets: [Vec<f32>; 3] = Default::default();
    let step = (plane.len() / 2_000_000).max(1);
    for i in (0..plane.len()).step_by(step) {
        buckets[chan(i % w, i / w)].push(plane[i]);
    }
    let mut out = [(0.0, 0.0); 3];
    for (c, b) in buckets.iter_mut().enumerate() {
        if b.is_empty() {
            continue;
        }
        let m = median_in_place(b);
        let mut dev: Vec<f32> = b.iter().map(|v| (v - m).abs()).collect();
        out[c] = (m, (f64::from(median_in_place(&mut dev)) * MAD_TO_SIGMA) as f32);
    }
    out
}

/// Hot pixels of a master dark.
pub fn hot_from_dark(dark: &Image, cfa: Option<CfaPattern>, sigma: f32) -> DefectMap {
    let (w, p) = (dark.width(), dark.plane(0));
    let st = channel_stats(p, w, cfa);
    let (_, chan) = layout(cfa);
    let pixels = (0..p.len())
        .into_par_iter()
        .filter(|&i| {
            let (m, s) = st[chan(i % w, i / w)];
            p[i] > m + sigma * s.max(1e-7)
        })
        .map(|i| i as u32)
        .collect();
    DefectMap { pixels }
}

/// Dead or strongly dimmed pixels of a master flat.
pub fn cold_from_flat(flat: &Image, cfa: Option<CfaPattern>, fraction: f32) -> DefectMap {
    let (w, p) = (flat.width(), flat.plane(0));
    let st = channel_stats(p, w, cfa);
    let (_, chan) = layout(cfa);
    let pixels = (0..p.len())
        .into_par_iter()
        .filter(|&i| p[i] < fraction * st[chan(i % w, i / w)].0)
        .map(|i| i as u32)
        .collect();
    DefectMap { pixels }
}

/// Replace every listed pixel. Returns how many were repaired.
pub fn repair(img: &mut Image, cfa: Option<CfaPattern>, defects: &DefectMap) -> usize {
    let (w, h) = (img.width(), img.height());
    let (step, _) = layout(cfa);
    let bad: HashSet<u32> = defects.pixels.iter().copied().collect();
    let channels = img.channels();
    let mut fixed = 0;
    for c in 0..channels {
        let plane = img.plane(c);
        let replacements: Vec<(usize, f32)> = defects
            .pixels
            .par_iter()
            .filter_map(|&i| {
                let (x, y) = ((i as usize % w) as isize, (i as usize / w) as isize);
                let mut n = Vec::with_capacity(8);
                for dy in [-step, 0, step] {
                    for dx in [-step, 0, step] {
                        let (xx, yy) = (x + dx, y + dy);
                        if (dx == 0 && dy == 0) || xx < 0 || yy < 0 || xx >= w as isize || yy >= h as isize {
                            continue;
                        }
                        let j = yy as usize * w + xx as usize;
                        if !bad.contains(&(j as u32)) && plane[j].is_finite() {
                            n.push(plane[j]);
                        }
                    }
                }
                (!n.is_empty()).then(|| (i as usize, median_in_place(&mut n)))
            })
            .collect();
        let plane = img.plane_mut(c);
        for (i, v) in &replacements {
            plane[*i] = *v;
        }
        fixed = fixed.max(replacements.len());
    }
    fixed
}

/// Find isolated outliers in one frame: hotter than all same-colour neighbours by `k·σ`, or
/// colder than all of them by `k·σ`. `noise` is the frame's per-pixel σ.
pub fn detect_isolated(img: &Image, cfa: Option<CfaPattern>, k: f32, noise: f32) -> DefectMap {
    if k <= 0.0 || noise <= 0.0 {
        return DefectMap::default();
    }
    let (w, h) = (img.width(), img.height());
    let (step, _) = layout(cfa);
    let s = step as usize;
    let p = img.plane(0);
    let thr = k * noise;
    let pixels = (2 * s..h.saturating_sub(2 * s))
        .into_par_iter()
        .flat_map_iter(|y| {
            (2 * s..w.saturating_sub(2 * s)).filter_map(move |x| {
                let v = p[y * w + x];
                let (mut lo, mut hi) = (f32::MAX, f32::MIN);
                for (dx, dy) in [(-1, -1), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1)] {
                    let n = p[(y as isize + dy * step) as usize * w + (x as isize + dx * step) as usize];
                    lo = lo.min(n);
                    hi = hi.max(n);
                }
                (v - hi > thr || lo - v > thr).then_some((y * w + x) as u32)
            })
        })
        .collect();
    DefectMap { pixels }
}

#[cfg(test)]
mod tests {
    use super::*;
    use astro_core::rng::Rng;

    #[test]
    fn hot_map_and_repair_on_cfa() {
        let (w, h) = (40, 30);
        let cfa = CfaPattern::Rggb;
        let mut rng = Rng::new(2);
        let level = [0.1f32, 0.2, 0.3];
        let mut img = Image::from_planar(
            w,
            h,
            1,
            (0..w * h).map(|i| level[cfa.channel_at(i % w, i / w)] + (0.001 * rng.gaussian()) as f32).collect(),
        )
        .unwrap();
        img.set(10, 10, 0, 0.9); // R site
        img.set(15, 12, 0, 0.8); // B site? (15 odd, 12 even → G)
        let map = hot_from_dark(&img, Some(cfa), 5.0);
        assert!(map.pixels.contains(&(10 * w as u32 + 10)) && map.pixels.contains(&(12 * w as u32 + 15)));
        assert!(map.len() <= 4, "{}", map.len());
        repair(&mut img, Some(cfa), &map);
        assert!((img.get(10, 10, 0) - 0.1).abs() < 0.005);
        assert!((img.get(15, 12, 0) - 0.2).abs() < 0.005);
    }

    #[test]
    fn isolated_detection_spares_stars() {
        let (w, h) = (40, 40);
        let mut img = Image::from_planar(w, h, 1, vec![0.1; w * h]).unwrap();
        // A star: a 5×5 bump. A hot pixel: single spike.
        for y in 18..23 {
            for x in 18..23 {
                img.set(x, y, 0, 0.5);
            }
        }
        img.set(8, 30, 0, 0.6);
        let map = detect_isolated(&img, None, 8.0, 0.001);
        assert_eq!(map.pixels, vec![30 * w as u32 + 8]);
    }
}
