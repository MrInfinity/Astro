//! Grouping frames by composition.
//!
//! A nightscape stack assumes the camera did not move. When a folder mixes several aimings,
//! stacking everything would produce a collage, so frames are first grouped by how well their
//! low-resolution thumbnails agree: the fixed foreground dominates the picture's structure, the
//! sky moves slowly. Similarity is the normalized cross-correlation of the gradient magnitude of
//! the log-luminance thumbnails (reduced to ≤ 160 px), maximized over shifts of ±1 pixel (a small
//! tripod nudge). Frames are linked when the similarity exceeds a threshold; groups are the connected
//! components.

use serde::{Deserialize, Serialize};

/// A frame thumbnail (block-mean luminance).
#[derive(Clone, Debug)]
pub struct Thumb {
    pub w: usize,
    pub h: usize,
    pub v: Vec<f32>,
}

/// Long side of the structure image.
const STRUCT_DIM: usize = 160;

/// Structure image: block-reduced to ≤ 160 px, gradient magnitude of log luminance, normalized
/// to zero mean and unit σ and clamped at ±3σ (so a satellite trail or a bright star cannot
/// dominate). Returns the image and its size.
fn structure(t: &Thumb) -> (Vec<f32>, usize, usize) {
    let f = t.w.max(t.h).div_ceil(STRUCT_DIM).max(1);
    let (w, h) = (t.w / f, t.h / f);
    if w < 3 || h < 3 {
        return (Vec::new(), w, h);
    }
    // Block medians (stars and trails moving through a block do not shift its median much).
    let mut small = vec![0f32; w * h];
    let mut buf = Vec::with_capacity(f * f);
    for y in 0..h {
        for x in 0..w {
            buf.clear();
            for yy in y * f..(y + 1) * f {
                buf.extend(t.v[yy * t.w + x * f..yy * t.w + (x + 1) * f].iter().copied().filter(|v| v.is_finite()));
            }
            small[y * w + x] = if buf.is_empty() { f32::NAN } else { astro_core::stats::median_in_place(&mut buf) };
        }
    }
    let floor = {
        let mut s: Vec<f32> = small.iter().copied().filter(|v| v.is_finite()).collect();
        s.sort_by(f32::total_cmp);
        s.get(s.len() / 100).copied().unwrap_or(0.0).max(1e-6)
    };
    let mut l: Vec<f32> = small.iter().map(|&v| if v.is_finite() { v.max(floor).ln() } else { floor.ln() }).collect();
    // Blur (binomial, σ ≈ 1.4 px): edges keep their gradient, points and thin trails lose most.
    let k = [1.0f32, 4.0, 6.0, 4.0, 1.0];
    for _ in 0..2 {
        let mut tmp = vec![0f32; w * h];
        for y in 0..h {
            for x in 0..w {
                tmp[y * w + x] = (0..5).map(|j| k[j] * l[y * w + (x + j).clamp(2, w + 1) - 2]).sum::<f32>() / 16.0;
            }
        }
        for y in 0..h {
            for x in 0..w {
                l[y * w + x] = (0..5).map(|j| k[j] * tmp[((y + j).clamp(2, h + 1) - 2) * w + x]).sum::<f32>() / 16.0;
            }
        }
    }
    let mut g = vec![0f32; w * h];
    for y in 1..h - 1 {
        for x in 1..w - 1 {
            let gx = l[y * w + x + 1] - l[y * w + x - 1];
            let gy = l[(y + 1) * w + x] - l[(y - 1) * w + x];
            g[y * w + x] = (gx * gx + gy * gy).sqrt();
        }
    }
    for _ in 0..2 {
        let n = g.len() as f32;
        let mean = g.iter().sum::<f32>() / n;
        let sd = (g.iter().map(|v| (v - mean).powi(2)).sum::<f32>() / n).sqrt().max(1e-12);
        g.iter_mut().for_each(|v| *v = ((*v - mean) / sd).clamp(-3.0, 3.0));
    }
    (g, w, h)
}

/// Trimmed correlation of two structure images at shift `(dx, dy)`: the 10 % of pixels that
/// disagree most are left out (a satellite or plane in one frame, a moving light).
fn corr_at(sa: &[f32], sb: &[f32], w: isize, h: isize, dx: isize, dy: isize, pairs: &mut Vec<(f32, f32)>) -> f64 {
    pairs.clear();
    for y in 1..h - 1 {
        let yb = y + dy;
        if yb < 1 || yb >= h - 1 {
            continue;
        }
        for x in 1..w - 1 {
            let xb = x + dx;
            if xb < 1 || xb >= w - 1 {
                continue;
            }
            pairs.push((sa[(y * w + x) as usize], sb[(yb * w + xb) as usize]));
        }
    }
    if pairs.len() < 16 {
        return f64::NEG_INFINITY;
    }
    let mut d: Vec<f32> = pairs.iter().map(|p| (p.0 - p.1).powi(2)).collect();
    let k = d.len() * 9 / 10;
    let cut = *d.select_nth_unstable_by(k, f32::total_cmp).1;
    let (mut s, mut aa, mut bb) = (0f64, 0f64, 0f64);
    for &(u, v) in pairs.iter() {
        if (u - v).powi(2) <= cut {
            let (u, v) = (f64::from(u), f64::from(v));
            s += u * v;
            aa += u * u;
            bb += v * v;
        }
    }
    if aa > 0.0 && bb > 0.0 { s / (aa * bb).sqrt() } else { f64::NEG_INFINITY }
}

/// How well two thumbnails agree in place, −1..1: the best trimmed correlation within ±1
/// structure pixel (a tripod nudge of < 1/160 of the frame), or 0 when the scene matches
/// better at a larger shift (up to ±12 px, i.e. the camera was re-aimed).
pub fn similarity(a: &Thumb, b: &Thumb) -> f64 {
    if a.w != b.w || a.h != b.h {
        return 0.0;
    }
    let ((sa, w, h), (sb, _, _)) = (structure(a), structure(b));
    if w < 8 || h < 8 {
        return 0.0;
    }
    let (w, h) = (w as isize, h as isize);
    let mut pairs = Vec::with_capacity((w * h) as usize);
    let mut near = f64::NEG_INFINITY;
    for dy in -1isize..=1 {
        for dx in -1isize..=1 {
            near = near.max(corr_at(&sa, &sb, w, h, dx, dy, &mut pairs));
        }
    }
    let mut far = f64::NEG_INFINITY;
    for dy in (-12isize..=12).step_by(2) {
        for dx in (-12isize..=12).step_by(2) {
            if dx.abs() <= 2 && dy.abs() <= 2 {
                continue;
            }
            far = far.max(corr_at(&sa, &sb, w, h, dx, dy, &mut pairs));
        }
    }
    if far > near { 0.0 } else { near }
}

/// Composition groups.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Grouping {
    /// Groups of frame indices (into the input list), largest first.
    pub groups: Vec<Vec<usize>>,
    /// Pairwise similarity matrix (row-major, `n × n`; NaN for missing frames).
    pub similarity: Vec<f64>,
}

/// Group `thumbs` (None = unreadable frame) by composition.
pub fn group(thumbs: &[Option<&Thumb>], threshold: f64) -> Grouping {
    let n = thumbs.len();
    let mut sim = vec![f64::NAN; n * n];
    let pairs: Vec<(usize, usize)> = (0..n).flat_map(|i| (i + 1..n).map(move |j| (i, j))).collect();
    use rayon::prelude::*;
    let vals: Vec<f64> = pairs
        .par_iter()
        .map(|&(i, j)| match (thumbs[i], thumbs[j]) {
            (Some(a), Some(b)) => similarity(a, b),
            _ => f64::NAN,
        })
        .collect();
    for (&(i, j), v) in pairs.iter().zip(vals) {
        sim[i * n + j] = v;
        sim[j * n + i] = v;
    }
    for i in 0..n {
        if thumbs[i].is_some() {
            sim[i * n + i] = 1.0;
        }
    }
    // Union-find over links above the threshold.
    let mut parent: Vec<usize> = (0..n).collect();
    fn find(p: &mut [usize], i: usize) -> usize {
        let mut r = i;
        while p[r] != r {
            r = p[r];
        }
        let mut k = i;
        while p[k] != r {
            let next = p[k];
            p[k] = r;
            k = next;
        }
        r
    }
    for &(i, j) in &pairs {
        if sim[i * n + j] >= threshold {
            let (a, b) = (find(&mut parent, i), find(&mut parent, j));
            parent[a.max(b)] = a.min(b);
        }
    }
    let mut groups: Vec<Vec<usize>> = Vec::new();
    let mut root_of: Vec<Option<usize>> = vec![None; n];
    for i in (0..n).filter(|&i| thumbs[i].is_some()) {
        let r = find(&mut parent, i);
        match root_of[r] {
            Some(g) => groups[g].push(i),
            None => {
                root_of[r] = Some(groups.len());
                groups.push(vec![i]);
            }
        }
    }
    groups.sort_by_key(|g| (std::cmp::Reverse(g.len()), g[0]));
    Grouping { groups, similarity: sim }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scene(shift: usize, rotate: bool) -> Thumb {
        let (w, h) = (80usize, 60usize);
        let mut v = vec![0f32; w * h];
        for y in 0..h {
            for x in 0..w {
                let (xx, yy) = if rotate { (y * 4 / 3, x * 3 / 4) } else { (x + shift, y) };
                let edge = 40.0 + 8.0 * ((xx as f32) / 9.0).sin();
                v[y * w + x] = if (yy as f32) < edge {
                    0.2 + 0.001 * yy as f32
                } else {
                    0.02 + 0.01 * (((xx * 7 + yy * 3) % 5) as f32)
                };
            }
        }
        Thumb { w, h, v }
    }

    #[test]
    fn same_view_groups_and_other_view_does_not() {
        let (a, b, c) = (scene(0, false), scene(1, false), scene(0, true));
        assert!(similarity(&a, &b) > 0.8, "{}", similarity(&a, &b));
        assert!(similarity(&a, &c) < 0.5, "{}", similarity(&a, &c));
        let g = group(&[Some(&a), Some(&c), Some(&b), None], 0.6);
        assert_eq!(g.groups, vec![vec![0, 2], vec![1]]);
    }
}
