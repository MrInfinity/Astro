//! Quick-look previews (not for processing): superpixel debayer, box downsampling and
//! auto-stretched 8-bit RGB output.

use rayon::prelude::*;

use crate::stats::stats;
use crate::stretch::{AUTO_STF_SHADOWS_SIGMA, AUTO_STF_TARGET_BG, StfParams, auto_stf};
use crate::{CfaPattern, Image};

/// Half-resolution RGB from a Bayer mosaic: each 2×2 cell becomes one pixel
/// (R, mean of the two G, B). Odd trailing rows/columns are dropped.
pub fn superpixel_debayer(img: &Image, cfa: CfaPattern) -> Image {
    let (w, h) = (img.width() / 2, img.height() / 2);
    let src = img.plane(0);
    let sw = img.width();
    let mut out = Image::new(w.max(1), h.max(1), 3);
    for y in 0..h {
        for x in 0..w {
            let mut acc = [0f32; 3];
            let mut n = [0f32; 3];
            for (dy, dx) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
                let (sx, sy) = (2 * x + dx, 2 * y + dy);
                let ch = cfa.channel_at(sx, sy);
                acc[ch] += src[sy * sw + sx];
                n[ch] += 1.0;
            }
            for ch in 0..3 {
                out.set(x, y, ch, acc[ch] / n[ch]);
            }
        }
    }
    out
}

/// Box-filter downsample by an integer factor.
pub fn downsample(img: &Image, factor: usize) -> Image {
    if factor <= 1 {
        return img.clone();
    }
    let (w, h) = ((img.width() / factor).max(1), (img.height() / factor).max(1));
    let mut out = Image::new(w, h, img.channels());
    let sw = img.width();
    for c in 0..img.channels() {
        let src = img.plane(c);
        out.plane_mut(c).par_chunks_mut(w).enumerate().for_each(|(y, row)| {
            for (x, px) in row.iter_mut().enumerate() {
                let mut sum = 0.0;
                for yy in y * factor..((y + 1) * factor).min(img.height()) {
                    for xx in x * factor..((x + 1) * factor).min(sw) {
                        sum += src[yy * sw + xx];
                    }
                }
                *px = sum / (factor * factor) as f32;
            }
        });
    }
    out
}

/// Interleaved 8-bit RGB using one stretch per channel (mono images are replicated).
pub fn to_rgb8(img: &Image, stf: &[StfParams]) -> Vec<u8> {
    let n = img.plane_len();
    let mut out = vec![0u8; n * 3];
    for (i, px) in out.as_chunks_mut::<3>().0.iter_mut().enumerate() {
        for (c, v) in px.iter_mut().enumerate() {
            let ch = c.min(img.channels() - 1);
            let p = stf.get(ch).copied().unwrap_or(StfParams::IDENTITY);
            *v = (p.apply(img.plane(ch)[i]) * 255.0 + 0.5) as u8;
        }
    }
    out
}

/// An 8-bit preview no larger than `max_dim` on its longest side.
pub struct Preview {
    pub width: usize,
    pub height: usize,
    pub rgb: Vec<u8>,
}

/// Debayer (if CFA), downsample, then auto-stretch each channel independently
/// (unlinked, which also neutralizes a colour cast for quick looks).
pub fn auto_preview(img: &Image, cfa: Option<CfaPattern>, max_dim: usize) -> Preview {
    let colour = match (cfa, img.channels()) {
        (Some(p), 1) => superpixel_debayer(img, p),
        _ => img.clone(),
    };
    let longest = colour.width().max(colour.height());
    let factor = longest.div_ceil(max_dim.max(1)).max(1);
    let small = downsample(&colour, factor);
    let stf: Vec<StfParams> =
        small.planes().map(|p| auto_stf(&stats(p), AUTO_STF_TARGET_BG, AUTO_STF_SHADOWS_SIGMA)).collect();
    Preview { width: small.width(), height: small.height(), rgb: to_rgb8(&small, &stf) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn superpixel_picks_channels() {
        // RGGB cell: R=1, G=2 and 4, B=3
        let img = Image::from_planar(2, 2, 1, vec![1.0, 2.0, 4.0, 3.0]).unwrap();
        let rgb = superpixel_debayer(&img, CfaPattern::Rggb);
        assert_eq!((rgb.get(0, 0, 0), rgb.get(0, 0, 1), rgb.get(0, 0, 2)), (1.0, 3.0, 3.0));
        let rgb = superpixel_debayer(&img, CfaPattern::Bggr);
        assert_eq!((rgb.get(0, 0, 0), rgb.get(0, 0, 2)), (3.0, 1.0));
    }

    #[test]
    fn downsample_averages() {
        let img = Image::from_planar(4, 2, 1, vec![1., 3., 5., 7., 1., 3., 5., 7.]).unwrap();
        let d = downsample(&img, 2);
        assert_eq!(d.data(), &[2.0, 6.0]);
    }

    #[test]
    fn preview_respects_max_dim() {
        let img = Image::new(1000, 600, 1);
        let p = auto_preview(&img, Some(CfaPattern::Rggb), 256);
        assert!(p.width <= 256 && p.height <= 256);
        assert_eq!(p.rgb.len(), p.width * p.height * 3);
    }
}
