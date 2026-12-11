//! CFA demosaicing.
//!
//! - **Bilinear:** average of same-colour neighbours in the 3×3 window.
//! - **Malvar–He–Cutler (MHC):** gradient-corrected linear interpolation with 5×5 kernels
//!   (Malvar, He & Cutler 2004, ICASSP, "High-quality linear interpolation for demosaicing of
//!   Bayer-patterned color images"). Sharper than bilinear with fewer colour fringes, while
//!   staying linear, which keeps photometry intact for stacking.
//!
//! Edges use mirror reflection about the border pixel, which preserves CFA parity.

use astro_core::{CfaPattern, Image};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DebayerMethod {
    Bilinear,
    #[default]
    Mhc,
}

#[inline]
fn reflect(i: isize, n: usize) -> usize {
    let n = n as isize;
    let mut i = i;
    if i < 0 {
        i = -i;
    }
    if i >= n {
        i = 2 * (n - 1) - i;
    }
    i.clamp(0, n - 1) as usize
}

/// Demosaic a single-channel CFA image into RGB.
pub fn debayer(img: &Image, cfa: CfaPattern, method: DebayerMethod) -> Image {
    assert_eq!(img.channels(), 1, "debayer expects a mosaic");
    let (w, h) = (img.width(), img.height());
    let src = img.plane(0);
    let at = |x: isize, y: isize| src[reflect(y, h) * w + reflect(x, w)];
    let mut out = Image::new(w, h, 3);
    let (r_plane, rest) = out.data_mut().split_at_mut(w * h);
    let (g_plane, b_plane) = rest.split_at_mut(w * h);
    r_plane.par_chunks_mut(w).zip(g_plane.par_chunks_mut(w)).zip(b_plane.par_chunks_mut(w)).enumerate().for_each(
        |(y, ((r, g), b))| {
            for x in 0..w {
                let rgb = match method {
                    DebayerMethod::Bilinear => bilinear(&at, cfa, x, y),
                    DebayerMethod::Mhc => mhc(&at, cfa, x, y),
                };
                r[x] = rgb[0];
                g[x] = rgb[1];
                b[x] = rgb[2];
            }
        },
    );
    out
}

fn bilinear(at: &impl Fn(isize, isize) -> f32, cfa: CfaPattern, x: usize, y: usize) -> [f32; 3] {
    let (xi, yi) = (x as isize, y as isize);
    let mut sum = [0f32; 3];
    let mut cnt = [0f32; 3];
    for dy in -1..=1 {
        for dx in -1..=1 {
            // Colour is decided by the true position's parity, which reflection preserves.
            let c = cfa.channel_at((x as isize + dx + 2) as usize, (y as isize + dy + 2) as usize);
            sum[c] += at(xi + dx, yi + dy);
            cnt[c] += 1.0;
        }
    }
    let own = cfa.channel_at(x, y);
    let mut rgb = [0f32; 3];
    for c in 0..3 {
        rgb[c] = if c == own { at(xi, yi) } else { sum[c] / cnt[c].max(1.0) };
    }
    rgb
}

fn mhc(at: &impl Fn(isize, isize) -> f32, cfa: CfaPattern, x: usize, y: usize) -> [f32; 3] {
    let (xi, yi) = (x as isize, y as isize);
    let p = |dx: isize, dy: isize| at(xi + dx, yi + dy);
    let c = p(0, 0);
    let own = cfa.channel_at(x, y);

    // G at an R or B site.
    let g_at_rb = || {
        (4.0 * c + 2.0 * (p(0, -1) + p(-1, 0) + p(1, 0) + p(0, 1)) - (p(0, -2) + p(-2, 0) + p(2, 0) + p(0, 2))) / 8.0
    };
    // Non-green colour at a green site whose same-row neighbours have that colour.
    let along_row = || {
        (5.0 * c + 4.0 * (p(-1, 0) + p(1, 0)) - (p(-2, 0) + p(2, 0)) - (p(-1, -1) + p(1, -1) + p(-1, 1) + p(1, 1))
            + 0.5 * (p(0, -2) + p(0, 2)))
            / 8.0
    };
    // … whose same-column neighbours have that colour.
    let along_col = || {
        (5.0 * c + 4.0 * (p(0, -1) + p(0, 1)) - (p(0, -2) + p(0, 2)) - (p(-1, -1) + p(1, -1) + p(-1, 1) + p(1, 1))
            + 0.5 * (p(-2, 0) + p(2, 0)))
            / 8.0
    };
    // R at B or B at R (diagonal neighbours).
    let diagonal = || {
        (6.0 * c + 2.0 * (p(-1, -1) + p(1, -1) + p(-1, 1) + p(1, 1)) - 1.5 * (p(0, -2) + p(-2, 0) + p(2, 0) + p(0, 2)))
            / 8.0
    };

    let mut rgb = [0f32; 3];
    rgb[own] = c;
    if own == 1 {
        let row_colour = cfa.channel_at(x + 1, y);
        let col_colour = 2 - row_colour; // the other of R(0) / B(2)
        rgb[row_colour] = along_row();
        rgb[col_colour] = along_col();
    } else {
        rgb[1] = g_at_rb();
        rgb[2 - own] = diagonal();
    }
    rgb
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mosaic(w: usize, h: usize, cfa: CfaPattern, f: impl Fn(usize, usize, usize) -> f32) -> Image {
        Image::from_planar(w, h, 1, (0..w * h).map(|i| f(i % w, i / w, cfa.channel_at(i % w, i / w))).collect())
            .unwrap()
    }

    #[test]
    fn flat_colour_is_reproduced_for_every_pattern_and_method() {
        let colour = [0.2f32, 0.5, 0.7];
        for cfa in CfaPattern::ALL {
            let img = mosaic(16, 12, cfa, |_, _, c| colour[c]);
            for m in [DebayerMethod::Bilinear, DebayerMethod::Mhc] {
                let rgb = debayer(&img, cfa, m);
                for y in 0..12 {
                    for x in 0..16 {
                        for (c, v) in colour.iter().enumerate() {
                            assert!((rgb.get(x, y, c) - v).abs() < 1e-5, "{cfa:?} {m:?} {x},{y} c{c}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn mhc_is_exact_on_linear_ramps_and_beats_bilinear_on_curvature() {
        // Same-for-all-channels gradients: MHC's gradient correction makes linear ramps exact.
        let (w, h) = (20, 20);
        let f = |x: usize, y: usize| 0.1 + 0.01 * x as f32 + 0.005 * y as f32 + 0.0004 * (x * x) as f32;
        let img = mosaic(w, h, CfaPattern::Rggb, |x, y, _| f(x, y));
        let err = |m| {
            let rgb = debayer(&img, CfaPattern::Rggb, m);
            let mut e = 0f32;
            for y in 3..h - 3 {
                for x in 3..w - 3 {
                    for c in 0..3 {
                        e = e.max((rgb.get(x, y, c) - f(x, y)).abs());
                    }
                }
            }
            e
        };
        let (eb, em) = (err(DebayerMethod::Bilinear), err(DebayerMethod::Mhc));
        assert!(em < 0.6 * eb, "mhc {em} vs bilinear {eb}");
        // Linear ramps are reproduced exactly by both.
        let ramp = mosaic(w, h, CfaPattern::Gbrg, |x, y, _| 0.1 + 0.01 * x as f32 + 0.003 * y as f32);
        let rgb = debayer(&ramp, CfaPattern::Gbrg, DebayerMethod::Mhc);
        assert!((rgb.get(7, 8, 0) - (0.1 + 0.07 + 0.024)).abs() < 1e-5);
    }
}
