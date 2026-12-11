//! Automatic horizon detection on a (median) luminance image.
//!
//! Assumes the sky is the upper part of the picture and, in the median of the frames, is
//! brighter than the foreground silhouette (the usual case at night without light painting).
//!
//! 1. **Coarse classification.** The image is block-averaged to ~300 px. Each block gets a sky
//!    score in −1..1 from its brightness relative to Otsu's threshold (Otsu 1979), plus a small
//!    bonus where stars were detected.
//! 2. **Continuous split.** For every column the horizon row maximizes (sky score above) −
//!    (sky score below); dynamic programming over the columns with an L1 penalty on the jump
//!    between neighbouring columns keeps the line continuous while allowing steep slopes.
//! 3. **Refinement.** At full resolution, within ±1.5 coarse blocks of that line, the edge is
//!    placed at the strongest vertical step (mean of a few rows above minus below, averaged over
//!    5 columns), to sub-pixel precision, and the line is median-filtered across columns.

use rayon::prelude::*;

/// Block mean ignoring non-finite values.
fn block_mean(lum: &[f32], w: usize, h: usize, f: usize) -> (Vec<f32>, usize, usize) {
    let (cw, ch) = (w.div_ceil(f), h.div_ceil(f));
    let out: Vec<f32> = (0..cw * ch)
        .into_par_iter()
        .map(|i| {
            let (bx, by) = (i % cw, i / cw);
            let (mut s, mut n) = (0f64, 0u32);
            for y in by * f..((by + 1) * f).min(h) {
                for &v in &lum[y * w + bx * f..y * w + ((bx + 1) * f).min(w)] {
                    if v.is_finite() {
                        s += f64::from(v);
                        n += 1;
                    }
                }
            }
            if n > 0 { (s / f64::from(n)) as f32 } else { f32::NAN }
        })
        .collect();
    (out, cw, ch)
}

/// Otsu threshold and the two class means.
fn otsu(values: &[f32]) -> Option<(f32, f32, f32)> {
    let mut v: Vec<f32> = values.iter().copied().filter(|x| x.is_finite()).collect();
    if v.len() < 4 {
        return None;
    }
    v.sort_by(f32::total_cmp);
    let lo = v[v.len() / 100];
    let hi = v[v.len() - 1 - v.len() / 100];
    if hi <= lo {
        return None;
    }
    const B: usize = 256;
    let mut hist = [0f64; B];
    let bin = |x: f32| (((x - lo) / (hi - lo) * B as f32) as isize).clamp(0, B as isize - 1) as usize;
    for &x in &v {
        hist[bin(x)] += 1.0;
    }
    let centre = |i: usize| lo + (i as f32 + 0.5) / B as f32 * (hi - lo);
    let total: f64 = hist.iter().sum();
    let sum_all: f64 = hist.iter().enumerate().map(|(i, c)| c * f64::from(centre(i))).sum();
    let (mut w0, mut s0) = (0.0, 0.0);
    let mut best = (0.0, 0usize);
    for (i, c) in hist.iter().enumerate().take(B - 1) {
        w0 += c;
        s0 += c * f64::from(centre(i));
        let w1 = total - w0;
        if w0 == 0.0 || w1 == 0.0 {
            continue;
        }
        let (m0, m1) = (s0 / w0, (sum_all - s0) / w1);
        let between = w0 * w1 * (m0 - m1).powi(2);
        if between > best.0 {
            best = (between, i);
        }
    }
    let t = lo + (best.1 as f32 + 1.0) / B as f32 * (hi - lo);
    let (mut a, mut na, mut b, mut nb) = (0f64, 0f64, 0f64, 0f64);
    for &x in &v {
        if x < t {
            a += f64::from(x);
            na += 1.0;
        } else {
            b += f64::from(x);
            nb += 1.0;
        }
    }
    if na == 0.0 || nb == 0.0 {
        return None;
    }
    Some((t, (a / na) as f32, (b / nb) as f32))
}

/// Star density as a sky cue. Stars are counted on a grid whose cell is the mean star spacing;
/// a pixel is "starry" when its cell and the 8 around it hold at least 3 stars (a uniform
/// field would give ~9 there, isolated false detections on the ground rarely reach 3).
struct StarCue {
    cell: f64,
    gw: usize,
    gh: usize,
    sum: Vec<u32>,
}

impl StarCue {
    fn new(w: usize, h: usize, stars: &[(f64, f64)]) -> Option<Self> {
        let inside: Vec<&(f64, f64)> =
            stars.iter().filter(|s| s.0 >= 0.0 && s.1 >= 0.0 && s.0 < w as f64 && s.1 < h as f64).collect();
        if inside.len() < 30 {
            return None;
        }
        let cell = ((w * h) as f64 / inside.len() as f64).sqrt().max(2.0);
        let (gw, gh) = ((w as f64 / cell).ceil() as usize, (h as f64 / cell).ceil() as usize);
        let mut count = vec![0u32; gw * gh];
        for s in inside {
            let (cx, cy) = (((s.0 / cell) as usize).min(gw - 1), ((s.1 / cell) as usize).min(gh - 1));
            count[cy * gw + cx] += 1;
        }
        let mut sum = vec![0u32; gw * gh];
        for cy in 0..gh {
            for cx in 0..gw {
                let mut t = 0;
                for y in cy.saturating_sub(1)..(cy + 2).min(gh) {
                    for x in cx.saturating_sub(1)..(cx + 2).min(gw) {
                        t += count[y * gw + x];
                    }
                }
                sum[cy * gw + cx] = t;
            }
        }
        Some(Self { cell, gw, gh, sum })
    }

    fn starry(&self, x: usize, y: usize) -> bool {
        let (cx, cy) =
            (((x as f64 / self.cell) as usize).min(self.gw - 1), ((y as f64 / self.cell) as usize).min(self.gh - 1));
        self.sum[cy * self.gw + cx] >= 3
    }
}

/// Divide out the sky's large-scale shape (vignetting and a linear gradient), estimated from
/// star-rich blocks only: `ln L = c0 + c1·x + c2·y + c3·r² + c4·r⁴` (r from the image centre),
/// fitted by least squares with two rounds of 2.5σ clipping. Without enough stars the image is
/// returned unchanged. This acts like a flat field taken from the sky, so a dark corner of sky
/// is not mistaken for foreground.
pub fn flatten(lum: &[f32], w: usize, h: usize, stars: &[(f64, f64)]) -> Vec<f32> {
    let Some(cue) = StarCue::new(w, h, stars) else { return lum.to_vec() };
    let f = w.max(h).div_ceil(150).max(1);
    let (c, cw, ch) = block_mean(lum, w, h, f);
    let (cx, cy, norm) = (w as f64 / 2.0, h as f64 / 2.0, (w.max(h) as f64) / 2.0);
    let basis = |x: f64, y: f64| {
        let (u, v) = ((x - cx) / norm, (y - cy) / norm);
        let r2 = u * u + v * v;
        [1.0, u, v, r2, r2 * r2]
    };
    let mut samples: Vec<([f64; 5], f64)> = Vec::new();
    for by in 0..ch {
        for bx in 0..cw {
            let (x, y) = ((bx * f + f / 2).min(w - 1), (by * f + f / 2).min(h - 1));
            let v = c[by * cw + bx];
            if v.is_finite() && v > 0.0 && cue.starry(x, y) {
                samples.push((basis(x as f64, y as f64), f64::from(v).ln()));
            }
        }
    }
    let mut coef: Option<Vec<f64>> = None;
    for _ in 0..3 {
        if samples.len() < 50 {
            return lum.to_vec();
        }
        let mut ata = vec![0.0; 25];
        let mut atb = vec![0.0; 5];
        for (b, z) in &samples {
            for i in 0..5 {
                atb[i] += b[i] * z;
                for j in 0..5 {
                    ata[i * 5 + j] += b[i] * b[j];
                }
            }
        }
        let Some(k) = crate::linalg::solve(ata, atb, 5, 1) else { return lum.to_vec() };
        let res: Vec<f64> = samples.iter().map(|(b, z)| z - (0..5).map(|i| k[i] * b[i]).sum::<f64>()).collect();
        let mut a: Vec<f64> = res.iter().map(|r| r.abs()).collect();
        a.sort_by(f64::total_cmp);
        let sigma = 1.4826 * a[a.len() / 2];
        let keep: Vec<bool> = res.iter().map(|r| r.abs() <= 2.5 * sigma.max(1e-6)).collect();
        let mut i = 0;
        samples.retain(|_| {
            i += 1;
            keep[i - 1]
        });
        coef = Some(k);
    }
    let Some(k) = coef else { return lum.to_vec() };
    (0..w * h)
        .into_par_iter()
        .map(|i| {
            let b = basis((i % w) as f64, (i / w) as f64);
            let m = (0..5).map(|j| k[j] * b[j]).sum::<f64>().exp() as f32;
            if m > 0.0 { lum[i] / m } else { lum[i] }
        })
        .collect()
}

/// Detect the horizon in a `w × h` luminance image. `stars` are star positions in the same
/// coordinates (a weak sky cue; may be empty). Returns the edge `y` per column (pixel `y` is
/// sky when `y < edge`); `-0.5` means no sky in that column, `h − 0.5` all sky.
pub fn detect(lum: &[f32], w: usize, h: usize, stars: &[(f64, f64)]) -> Vec<f32> {
    if w == 0 || h < 4 || lum.len() != w * h {
        return vec![h as f32 - 0.5; w];
    }
    let flat = flatten(lum, w, h, stars);
    let lum = &flat[..];
    let f = w.max(h).div_ceil(300).max(1);
    let (c, cw, ch) = block_mean(lum, w, h, f);
    let Some((thr, m_lo, m_hi)) = otsu(&c) else {
        return vec![h as f32 - 0.5; w];
    };
    // At night the foreground silhouette is darker than the sky; a lit foreground needs a
    // drawn horizon or a mask image.
    let polarity = 1.0f32;
    let spread = (0.25 * (m_hi - m_lo)).max(1e-12);
    let mut score: Vec<f32> =
        c.iter().map(|&v| if v.is_finite() { (polarity * (v - thr) / spread).tanh() } else { 0.0 }).collect();
    // Stars are a strong sky cue: dark but starry blocks are vignetted or hazy sky, not ground.
    let cue = StarCue::new(w, h, stars);
    if let Some(cue) = &cue {
        for (i, s) in score.iter_mut().enumerate() {
            let (bx, by) = (i % cw, i / cw);
            if cue.starry((bx * f + f / 2).min(w - 1), (by * f + f / 2).min(h - 1)) {
                *s = s.max(0.6);
            }
        }
    }

    // ---- DP over columns: state r = first ground row (0..=ch).
    let lambda = 0.25f32;
    let states = ch + 1;
    let mut cost = vec![0f32; states];
    let mut arg: Vec<u32> = vec![0; cw * states];
    let mut prev = vec![0f32; states];
    for x in 0..cw {
        // Data term: total − 2·(score above r).
        let mut cum = vec![0f32; states];
        for r in 0..ch {
            cum[r + 1] = cum[r] + score[r * cw + x];
        }
        let total = cum[ch];
        let data: Vec<f32> = cum.iter().map(|&a| total - 2.0 * a).collect();
        if x == 0 {
            cost.copy_from_slice(&data);
            continue;
        }
        // L1 min-convolution of the previous cost, with argmins.
        prev.copy_from_slice(&cost);
        let mut best: Vec<(f32, u32)> = prev.iter().enumerate().map(|(r, &v)| (v, r as u32)).collect();
        for r in 1..states {
            let cand = best[r - 1].0 + lambda;
            if cand < best[r].0 {
                best[r] = (cand, best[r - 1].1);
            }
        }
        for r in (0..states - 1).rev() {
            let cand = best[r + 1].0 + lambda;
            if cand < best[r].0 {
                best[r] = (cand, best[r + 1].1);
            }
        }
        for r in 0..states {
            cost[r] = data[r] + best[r].0;
            arg[x * states + r] = best[r].1;
        }
    }
    let mut rows = vec![0usize; cw];
    rows[cw - 1] = (0..states).min_by(|&a, &b| cost[a].total_cmp(&cost[b])).unwrap_or(states - 1);
    for x in (1..cw).rev() {
        rows[x - 1] = arg[x * states + rows[x]] as usize;
    }

    // ---- Refinement at full resolution.
    // Coarse boundary of block column bx lies at y = rows·f − 0.5; block centres at (bx+0.5)f − 0.5.
    let coarse_at = |x: usize| -> f32 {
        let u = (x as f32 + 0.5) / f as f32 - 0.5;
        let i0 = (u.floor().max(0.0) as usize).min(cw - 1);
        let i1 = (i0 + 1).min(cw - 1);
        let t = (u - i0 as f32).clamp(0.0, 1.0);
        let r = rows[i0] as f32 * (1.0 - t) + rows[i1] as f32 * t;
        r * f as f32 - 0.5
    };
    let k = 3usize;
    // The star cue is only as sharp as the star spacing, so search that much further.
    let spill = cue.as_ref().map_or(0.0, |c| 1.5 * c.cell as f32);
    let search = (1.5 * f as f32 + spill).ceil() as isize + 2;
    let refined: Vec<f32> = (0..w)
        .into_par_iter()
        .map(|x| {
            let e0 = coarse_at(x);
            // Fully sky / fully ground columns at coarse level stay as they are.
            if e0 <= 0.0 || e0 >= h as f32 - 1.0 {
                return e0.clamp(-0.5, h as f32 - 0.5);
            }
            let (x0, x1) = (x.saturating_sub(2), (x + 3).min(w));
            let prof = |y: usize| -> f32 {
                let (mut s, mut n) = (0f32, 0u32);
                for xx in x0..x1 {
                    let v = lum[y * w + xx];
                    if v.is_finite() {
                        s += v;
                        n += 1;
                    }
                }
                if n > 0 { s / n as f32 } else { 0.0 }
            };
            // Boundary b: rows < b are sky. Contrast D(b) = mean(b−k..b) − mean(b..b+k).
            let b_mid = (e0 + 0.5).round() as isize;
            let lo = (b_mid - search).max(k as isize);
            let hi = (b_mid + search).min(h as isize - k as isize);
            if lo > hi {
                return e0;
            }
            let profile: Vec<f32> = ((lo - k as isize) as usize..(hi + k as isize) as usize).map(prof).collect();
            let off = (lo - k as isize) as usize;
            let d = |b: usize| -> f32 {
                let above: f32 = (b - k..b).map(|y| profile[y - off]).sum::<f32>() / k as f32;
                let below: f32 = (b..b + k).map(|y| profile[y - off]).sum::<f32>() / k as f32;
                polarity * (above - below)
            };
            let cand: Vec<(usize, f32)> = (lo as usize..=hi as usize).map(|b| (b, d(b))).collect();
            let Some(&(bb, dv)) = cand.iter().max_by(|a, b| a.1.total_cmp(&b.1)) else { return e0 };
            if dv <= 0.0 {
                return e0;
            }
            // Sub-pixel parabola through the neighbours.
            let get = |b: usize| cand.iter().find(|c| c.0 == b).map(|c| c.1);
            let delta = match (bb.checked_sub(1).and_then(get), get(bb + 1)) {
                (Some(a), Some(c)) => {
                    let den = a - 2.0 * dv + c;
                    if den < 0.0 { (0.5 * (a - c) / den).clamp(-0.5, 0.5) } else { 0.0 }
                }
                _ => 0.0,
            };
            bb as f32 - 0.5 + delta
        })
        .collect();
    // Median filter across columns (window 7).
    (0..w)
        .map(|x| {
            let mut v: Vec<f32> = refined[x.saturating_sub(3)..(x + 4).min(w)].to_vec();
            v.sort_by(f32::total_cmp);
            v[v.len() / 2]
        })
        .collect()
}

/// Foreground parts the per-column horizon cannot describe: dark regions above the line (trees
/// reaching in from the side or top) that touch the image border or the ground below the line.
/// With enough `stars`, only star-free dark areas seed such regions, which then grow into
/// adjacent dark pixels by at most 1.5 star spacings (so vignetted sky is not taken).
/// Returns the full ground map (`true` = foreground) at the resolution of `lum`.
pub fn ground_map(lum: &[f32], w: usize, h: usize, line: &[f32], stars: &[(f64, f64)]) -> Vec<bool> {
    let mut ground: Vec<bool> = (0..w * h).map(|i| (i / w) as f32 >= line.get(i % w).copied().unwrap_or(0.0)).collect();
    if w < 8 || h < 8 || lum.len() != w * h {
        return ground;
    }
    let flat = flatten(lum, w, h, stars);
    let lum = &flat[..];
    let f = w.max(h).div_ceil(300).max(1);
    let (c, _, _) = block_mean(lum, w, h, f);
    let Some((thr, m_lo, _)) = otsu(&c) else { return ground };
    // Well inside the dark class.
    let dark_level = m_lo + 0.5 * (thr - m_lo);
    // Smooth (5×5 box, NaN-aware) so the gaps between stars and noise do not matter.
    let r = 2usize;
    let mut tmp = vec![0f32; w * h];
    tmp.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        for (x, o) in row.iter_mut().enumerate() {
            let (mut s, mut n) = (0f32, 0f32);
            for xx in x.saturating_sub(r)..(x + r + 1).min(w) {
                let v = lum[y * w + xx];
                if v.is_finite() {
                    s += v;
                    n += 1.0;
                }
            }
            *o = if n > 0.0 { s / n } else { f32::NAN };
        }
    });
    let dark: Vec<bool> = (0..w * h)
        .into_par_iter()
        .map(|i| {
            let (x, y) = (i % w, i / w);
            let (mut s, mut n) = (0f32, 0f32);
            for yy in y.saturating_sub(r)..(y + r + 1).min(h) {
                let v = tmp[yy * w + x];
                if v.is_finite() {
                    s += v;
                    n += 1.0;
                }
            }
            n > 0.0 && s / n < dark_level
        })
        .collect();
    let cue = StarCue::new(w, h, stars);
    let core = |i: usize| dark[i] && cue.as_ref().is_none_or(|c| !c.starry(i % w, i / w));
    // 1. Star-free dark components touching the border or the ground below the line.
    let mut seen = vec![false; w * h];
    let mut stack: Vec<usize> = Vec::new();
    for i in 0..w * h {
        let (x, y) = (i % w, i / w);
        let border = x == 0 || y == 0 || x == w - 1;
        let next_to_ground = y + 1 < h && ground[i + w];
        if core(i) && !ground[i] && (border || next_to_ground) {
            seen[i] = true;
            stack.push(i);
        }
    }
    let mut region: Vec<usize> = Vec::new();
    while let Some(i) = stack.pop() {
        region.push(i);
        let (x, y) = (i % w, i / w);
        for (ok, j) in [(x > 0, i.wrapping_sub(1)), (x + 1 < w, i + 1), (y > 0, i.wrapping_sub(w)), (y + 1 < h, i + w)]
        {
            if ok && !seen[j] && !ground[j] && core(j) {
                seen[j] = true;
                stack.push(j);
            }
        }
    }
    // 2. Grow into adjacent dark pixels (tree edges near stars), at most `radius` steps.
    let limit = cue.as_ref().map_or(0, |c| (1.5 * c.cell).ceil() as usize);
    let mut depth: Vec<u32> = vec![u32::MAX; w * h];
    let mut queue: std::collections::VecDeque<usize> = region.iter().copied().collect();
    for &i in &region {
        depth[i] = 0;
        ground[i] = true;
    }
    while let Some(i) = queue.pop_front() {
        let d = depth[i];
        if d as usize >= limit {
            continue;
        }
        let (x, y) = (i % w, i / w);
        for (ok, j) in [(x > 0, i.wrapping_sub(1)), (x + 1 < w, i + 1), (y > 0, i.wrapping_sub(w)), (y + 1 < h, i + w)]
        {
            if ok && dark[j] && !ground[j] && depth[j] == u32::MAX {
                depth[j] = d + 1;
                ground[j] = true;
                queue.push_back(j);
            }
        }
    }
    ground
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_a_noisy_ridge() {
        let (w, h) = (900usize, 600usize);
        let truth: Vec<f32> = (0..w)
            .map(|x| 380.0 + 60.0 * (x as f32 / 120.0).sin() + if (600..640).contains(&x) { -80.0 } else { 0.0 })
            .collect();
        let mut rng = astro_core::rng::Rng::new(3);
        let mut lum = vec![0f32; w * h];
        for y in 0..h {
            for x in 0..w {
                let sky = 0.10 + 0.04 * (y as f32 / h as f32);
                let ground = 0.03 + 0.01 * ((x * 7 + y * 13) % 11) as f32 / 11.0;
                let cov = (y as f32 + 0.5 - truth[x]).clamp(0.0, 1.0);
                lum[y * w + x] = sky * (1.0 - cov) + ground * cov + 0.004 * rng.gaussian() as f32;
            }
        }
        let e = detect(&lum, w, h, &[]);
        let errs: Vec<f32> = e.iter().zip(&truth).map(|(a, b)| (a - b).abs()).collect();
        let mean = errs.iter().sum::<f32>() / w as f32;
        let mut s = errs.clone();
        s.sort_by(f32::total_cmp);
        assert!(mean < 1.0, "mean error {mean}");
        assert!(s[w * 95 / 100] < 3.0, "95th percentile {}", s[w * 95 / 100]);
    }

    #[test]
    fn tree_from_the_side_is_foreground() {
        let (w, h) = (300usize, 200usize);
        let mut lum = vec![0.1f32; w * h];
        for y in 0..h {
            for x in 0..w {
                // Ground below 160, a dark "tree" in the top-right corner.
                if y >= 160 || (x > 240 && y < 90) {
                    lum[y * w + x] = 0.01;
                }
            }
        }
        let line = detect(&lum, w, h, &[]);
        let g = ground_map(&lum, w, h, &line, &[]);
        assert!(g[30 * w + 280], "tree corner is foreground");
        assert!(g[180 * w + 20], "ground");
        assert!(!g[30 * w + 100] && !g[120 * w + 280], "sky stays sky");
    }

    #[test]
    fn flat_image_does_not_panic() {
        let e = detect(&[0.5; 100 * 50], 100, 50, &[]);
        assert_eq!(e.len(), 100);
        assert!(detect(&[], 0, 0, &[]).is_empty());
    }
}
