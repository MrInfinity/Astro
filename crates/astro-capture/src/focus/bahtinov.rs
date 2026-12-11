//! Bahtinov-mask focus analysis.
//!
//! A Bahtinov mask turns a star into three diffraction spikes: two "outer" spikes that cross at
//! the star and a central spike between them that slides sideways as focus changes; at focus
//! it passes exactly through the crossing point. We find the three lines with a Hough
//! transform (Duda & Hart 1972, *Use of the Hough transformation to detect lines and curves in
//! pictures*, CACM 15(1)) — equivalently a discrete Radon transform — of the thresholded region
//! of interest, then refine each line by a weighted total-least-squares fit of the pixels in a
//! narrow band around it. The focus error is the signed perpendicular distance of the central
//! line from the intersection of the outer two.
//!
//! Conventions: image pixels, x to the right, y **down**; angles are line directions in
//! `[0°, 180°)` measured from +x towards +y. The sign of `offset_px` is positive when the
//! central line lies on the side of the intersection pointed to by the central line's unit
//! normal `n = (cos(θ+90°), sin(θ+90°))` with the normal's angle taken in `[0°, 180°)`. Which
//! sign means "inside focus" depends on the mask's orientation; calibrate it once by racking
//! the focuser.

use astro_core::Image;
use serde::{Deserialize, Serialize};

use super::Roi;

/// Tuning parameters.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BahtinovOptions {
    /// Hough angle resolution (degrees). Lines are refined well below this.
    pub angle_step_deg: f64,
    /// Minimum angle between two detected spikes (degrees).
    pub min_separation_deg: f64,
    /// Pixel threshold above the background, in units of the background σ.
    pub threshold_sigma: f64,
    /// Half-width of the band used to refine each line (px).
    pub band_px: f64,
}

impl Default for BahtinovOptions {
    fn default() -> Self {
        Self { angle_step_deg: 0.25, min_separation_deg: 4.0, threshold_sigma: 3.0, band_px: 2.0 }
    }
}

/// Measured pattern.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BahtinovResult {
    /// Line directions in degrees: `[outer (central − α), central, outer (central + α)]`.
    pub angles_deg: [f64; 3],
    /// Signed perpendicular distance (px) of the central spike from the outer spikes' crossing.
    pub offset_px: f64,
    /// Length of the focus-error bar: `|offset_px|` (0 at perfect focus).
    pub focus_error_px: f64,
    /// Crossing point of the outer spikes in full-image pixel coordinates.
    pub intersection: (f64, f64),
}

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum BahtinovError {
    #[error("region of interest is empty or outside the image")]
    RoiOutOfBounds,
    #[error("too few pixels above the threshold ({0}); is there a bright star with spikes in the box?")]
    TooFewPixels(usize),
    #[error("could not find three diffraction spikes")]
    LinesNotFound,
    #[error("outer spikes are parallel")]
    Degenerate,
}

/// Analyze a Bahtinov pattern inside `roi` with default options.
pub fn analyze(image: &Image, roi: Roi) -> Result<BahtinovResult, BahtinovError> {
    analyze_with(image, roi, &BahtinovOptions::default())
}

/// A line `x cos θ + y sin θ = ρ` (θ = normal angle in radians, `[0, π)`).
#[derive(Clone, Copy, Debug)]
struct Line {
    theta: f64,
    rho: f64,
}

impl Line {
    fn dist(&self, x: f64, y: f64) -> f64 {
        x * self.theta.cos() + y * self.theta.sin() - self.rho
    }
    fn direction_deg(&self) -> f64 {
        (self.theta.to_degrees() + 90.0).rem_euclid(180.0)
    }
}

fn median(v: &mut [f64]) -> f64 {
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

/// Analyze with explicit options. Colour images are averaged to luminance; debayer or bin CFA
/// mosaics first.
pub fn analyze_with(image: &Image, roi: Roi, opts: &BahtinovOptions) -> Result<BahtinovResult, BahtinovError> {
    if !roi.fits(image.width(), image.height()) || roi.width < 16 || roi.height < 16 {
        return Err(BahtinovError::RoiOutOfBounds);
    }
    let (w, h) = (roi.width, roi.height);
    let nch = image.channels() as f64;
    let mut lum = vec![0f64; w * h];
    for plane in image.planes() {
        for y in 0..h {
            let src = &plane[(roi.y + y) * image.width() + roi.x..][..w];
            for (d, s) in lum[y * w..(y + 1) * w].iter_mut().zip(src) {
                *d += f64::from(*s) / nch;
            }
        }
    }

    // Background and noise (median / MAD).
    let mut tmp = lum.clone();
    let bg = median(&mut tmp);
    let mut dev: Vec<f64> = lum.iter().map(|v| (v - bg).abs()).collect();
    let peak = lum.iter().copied().fold(f64::MIN, f64::max);
    let mut sigma = 1.4826 * median(&mut dev);
    if sigma <= 0.0 {
        sigma = (peak - bg).max(1e-12) * 1e-4;
    }

    // Star core: brightest 3×3 box; radius from the half-maximum area.
    let (mut best, mut star) = (f64::MIN, (0usize, 0usize));
    for y in 1..h - 1 {
        for x in 1..w - 1 {
            let s: f64 = (y - 1..=y + 1)
                .flat_map(|yy| (x - 1..=x + 1).map(move |xx| (xx, yy)))
                .map(|(xx, yy)| lum[yy * w + xx])
                .sum();
            if s > best {
                best = s;
                star = (x, y);
            }
        }
    }
    let half = bg + 0.5 * (peak - bg);
    let core_px = lum.iter().filter(|v| **v > half).count() as f64;
    let r_mask = (2.5 * (core_px / std::f64::consts::PI).sqrt()).max(3.0);

    let (cx, cy) = ((w as f64 - 1.0) / 2.0, (h as f64 - 1.0) / 2.0);
    let (sx, sy) = (star.0 as f64 - cx, star.1 as f64 - cy);
    let thr = bg + opts.threshold_sigma * sigma;
    let mut pts: Vec<(f64, f64, f64)> = Vec::new();
    for y in 0..h {
        for x in 0..w {
            let v = lum[y * w + x];
            let (px, py) = (x as f64 - cx, y as f64 - cy);
            if v > thr && (px - sx).hypot(py - sy) > r_mask {
                pts.push((px, py, v - thr));
            }
        }
    }
    if pts.len() < 20 {
        return Err(BahtinovError::TooFewPixels(pts.len()));
    }

    // Hough accumulator: θ (normal angle) × ρ, linear splatting in ρ.
    let n_theta = (180.0 / opts.angle_step_deg.clamp(0.01, 5.0)).round() as usize;
    let rho_step = 0.5;
    let r_max = (w as f64).hypot(h as f64) / 2.0 + 2.0;
    let n_rho = (2.0 * r_max / rho_step) as usize + 2;
    let trig: Vec<(f64, f64)> = (0..n_theta)
        .map(|i| (i as f64 * std::f64::consts::PI / n_theta as f64).sin_cos())
        .map(|(s, c)| (c, s))
        .collect();
    let mut acc = vec![0f64; n_theta * n_rho];
    for &(x, y, wgt) in &pts {
        for (t, &(c, s)) in trig.iter().enumerate() {
            let r = (x * c + y * s + r_max) / rho_step;
            let i = r.floor() as usize;
            let f = r - i as f64;
            let row = &mut acc[t * n_rho..(t + 1) * n_rho];
            row[i] += wgt * (1.0 - f);
            row[i + 1] += wgt * f;
        }
    }
    let profile: Vec<(f64, usize)> = (0..n_theta)
        .map(|t| {
            let row = &acc[t * n_rho..(t + 1) * n_rho];
            let (i, v) = row.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)).expect("non-empty");
            (*v, i)
        })
        .collect();

    // Three strongest angle peaks with circular non-maximum suppression.
    let sep = (opts.min_separation_deg / 180.0 * n_theta as f64).ceil() as usize;
    let mut suppressed = vec![false; n_theta];
    let mut lines = Vec::new();
    for _ in 0..3 {
        let Some(t) = (0..n_theta).filter(|&t| !suppressed[t]).max_by(|&a, &b| profile[a].0.total_cmp(&profile[b].0))
        else {
            return Err(BahtinovError::LinesNotFound);
        };
        if profile[t].0 <= 0.0 {
            return Err(BahtinovError::LinesNotFound);
        }
        for d in 0..=sep {
            suppressed[(t + d) % n_theta] = true;
            suppressed[(t + n_theta - d % n_theta) % n_theta] = true;
        }
        let row = &acc[t * n_rho..(t + 1) * n_rho];
        let i = profile[t].1;
        let mut ri = i as f64;
        if i > 0 && i + 1 < n_rho {
            let (a, b, c) = (row[i - 1], row[i], row[i + 1]);
            let den = a - 2.0 * b + c;
            if den.abs() > 1e-12 {
                ri += (0.5 * (a - c) / den).clamp(-1.0, 1.0);
            }
        }
        lines.push(Line { theta: t as f64 * std::f64::consts::PI / n_theta as f64, rho: ri * rho_step - r_max });
    }

    // Refine: weighted total least squares on each line's band, away from the crossing region.
    for _ in 0..3 {
        let min_angle = (0..3)
            .flat_map(|i| (i + 1..3).map(move |j| (i, j)))
            .map(|(i, j)| {
                let d = (lines[i].theta - lines[j].theta).rem_euclid(std::f64::consts::PI);
                d.min(std::f64::consts::PI - d)
            })
            .fold(f64::MAX, f64::min);
        let r_excl = (2.5 * opts.band_px / min_angle.sin().max(1e-3)).max(r_mask).min(0.4 * w.min(h) as f64);
        let mut refined = lines.clone();
        for (k, line) in lines.iter().enumerate() {
            let (mut sw, mut mx, mut my) = (0.0, 0.0, 0.0);
            let band: Vec<&(f64, f64, f64)> = pts
                .iter()
                .filter(|&&(x, y, _)| {
                    let d = line.dist(x, y).abs();
                    d <= opts.band_px
                        && (x - sx).hypot(y - sy) > r_excl
                        && lines.iter().enumerate().all(|(j, o)| j == k || o.dist(x, y).abs() > d)
                })
                .collect();
            for &&(x, y, wgt) in &band {
                sw += wgt;
                mx += wgt * x;
                my += wgt * y;
            }
            if sw <= 0.0 || band.len() < 5 {
                continue;
            }
            let (mx, my) = (mx / sw, my / sw);
            let (mut sxx, mut syy, mut sxy) = (0.0, 0.0, 0.0);
            for &&(x, y, wgt) in &band {
                sxx += wgt * (x - mx) * (x - mx);
                syy += wgt * (y - my) * (y - my);
                sxy += wgt * (x - mx) * (y - my);
            }
            // Principal axis angle; the normal is perpendicular to it.
            let dir = 0.5 * (2.0 * sxy).atan2(sxx - syy);
            let theta = (dir + std::f64::consts::FRAC_PI_2).rem_euclid(std::f64::consts::PI);
            refined[k] = Line { theta, rho: mx * theta.cos() + my * theta.sin() };
        }
        lines = refined;
    }

    // The central spike is the one not adjacent to the largest angular gap.
    let mut order: Vec<(f64, Line)> = lines.iter().map(|l| (l.direction_deg(), *l)).collect();
    order.sort_by(|a, b| a.0.total_cmp(&b.0));
    let gaps = [order[1].0 - order[0].0, order[2].0 - order[1].0, 180.0 - (order[2].0 - order[0].0)];
    let largest = (0..3).max_by(|&a, &b| gaps[a].total_cmp(&gaps[b])).expect("three gaps");
    // Gap i lies between order[i] and order[(i+1)%3]; the middle line is the remaining one.
    let central_idx = (largest + 2) % 3;
    let central = order[central_idx];
    let mut outer: Vec<(f64, Line)> = (0..3).filter(|&i| i != central_idx).map(|i| order[i]).collect();
    let rel = |a: f64| {
        let d = (a - central.0).rem_euclid(180.0);
        if d > 90.0 { d - 180.0 } else { d }
    };
    outer.sort_by(|a, b| rel(a.0).total_cmp(&rel(b.0)));

    let (l1, l3, lc) = (outer[0].1, outer[1].1, central.1);
    let det = (l3.theta - l1.theta).sin();
    if det.abs() < 1e-6 {
        return Err(BahtinovError::Degenerate);
    }
    let (c1, s1, c3, s3) = (l1.theta.cos(), l1.theta.sin(), l3.theta.cos(), l3.theta.sin());
    let ix = (l1.rho * s3 - l3.rho * s1) / det;
    let iy = (c1 * l3.rho - c3 * l1.rho) / det;
    let offset = lc.rho - (ix * lc.theta.cos() + iy * lc.theta.sin());
    Ok(BahtinovResult {
        angles_deg: [outer[0].0, central.0, outer[1].0],
        offset_px: offset,
        focus_error_px: offset.abs(),
        intersection: (ix + cx + roi.x as f64, iy + cy + roi.y as f64),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use astro_core::rng::Rng;

    /// Render a star at (sx, sy) with two outer spikes through it at `central ± half_angle` and a
    /// central spike at `central_deg` shifted by `offset` along its [0°,180°) normal.
    fn render(w: usize, h: usize, star: (f64, f64), central_deg: f64, half_angle: f64, offset: f64) -> Image {
        let mut rng = Rng::new(5);
        let normal = (central_deg + 90.0).rem_euclid(180.0).to_radians();
        let shifted = (star.0 + offset * normal.cos(), star.1 + offset * normal.sin());
        let lines = [
            ((central_deg - half_angle).to_radians(), star),
            (central_deg.to_radians(), shifted),
            ((central_deg + half_angle).to_radians(), star),
        ];
        let mut data = vec![0f32; w * h];
        for y in 0..h {
            for x in 0..w {
                let (px, py) = (x as f64, y as f64);
                let mut v = 0.1 + 0.004 * rng.gaussian();
                let r2 = (px - star.0).powi(2) + (py - star.1).powi(2);
                v += 0.8 * (-r2 / (2.0 * 2.5f64.powi(2))).exp();
                for &(a, p) in &lines {
                    let (dx, dy) = (px - p.0, py - p.1);
                    let along = dx * a.cos() + dy * a.sin();
                    let across = -dx * a.sin() + dy * a.cos();
                    let fade = 1.0 / (1.0 + (along / 60.0).powi(2));
                    v += 0.15 * fade * (-across * across / (2.0 * 0.8f64.powi(2))).exp();
                }
                data[y * w + x] = v as f32;
            }
        }
        Image::from_planar(w, h, 1, data).unwrap()
    }

    fn check(central: f64, half: f64, offset: f64) {
        let img = render(220, 200, (112.3, 97.6), central, half, offset);
        let roi = Roi { x: 20, y: 10, width: 180, height: 180 };
        let r = analyze(&img, roi).unwrap();
        let want = [(central - half).rem_euclid(180.0), central.rem_euclid(180.0), (central + half).rem_euclid(180.0)];
        for (got, want) in r.angles_deg.iter().zip(want) {
            let d = (got - want).rem_euclid(180.0);
            assert!(d.min(180.0 - d) < 0.3, "angles {:?} vs {want:?}", r.angles_deg);
        }
        assert!((r.offset_px - offset).abs() < 0.25, "offset {} vs {offset}", r.offset_px);
        assert!((r.focus_error_px - offset.abs()).abs() < 0.25);
        assert!((r.intersection.0 - 112.3).abs() < 1.0 && (r.intersection.1 - 97.6).abs() < 1.0, "{r:?}");
    }

    #[test]
    fn synthetic_pattern_offsets() {
        check(35.0, 15.0, 2.5);
        check(35.0, 15.0, -1.5);
        check(120.0, 20.0, 0.0);
    }

    #[test]
    fn wraps_around_zero_degrees() {
        check(5.0, 15.0, 2.0);
        check(178.0, 12.0, -3.0);
    }

    #[test]
    fn rejects_bad_input() {
        let img = Image::new(64, 64, 1);
        assert_eq!(analyze(&img, Roi { x: 60, y: 0, width: 20, height: 20 }), Err(BahtinovError::RoiOutOfBounds));
        assert!(matches!(
            analyze(&img, Roi { x: 0, y: 0, width: 64, height: 64 }),
            Err(BahtinovError::TooFewPixels(_))
        ));
    }
}
