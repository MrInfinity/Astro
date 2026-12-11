//! Drizzle: variable-pixel linear reconstruction (Fruchter & Hook 2002, PASP 114, 144).
//!
//! Each input pixel is shrunk by `pixfrac`, mapped into the (optionally finer) output grid and
//! its value deposited into the output pixels it overlaps, weighted by overlap area. With a CFA
//! mosaic each pixel feeds only its own colour channel ("Bayer drizzle"), which recovers colour
//! resolution that debayering would interpolate.
//!
//! The drop is approximated by an axis-aligned square of the transformed pixel's area (the
//! "turbo" kernel of DrizzlePac), adequate for the small rotations between dithered subs.
//! The output is processed in horizontal bands in parallel; each band visits only the input
//! pixels whose drops can reach it (found with the inverse transform), so no locking is needed.

use astro_core::geom::Transform;
use astro_core::{CfaPattern, Image};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DrizzleOptions {
    /// Output pixels per reference pixel along each axis (1 = same grid, 2 = twice the sampling).
    pub scale: f64,
    /// Linear drop size as a fraction of the input pixel (0 < pixfrac ≤ 1).
    pub pixfrac: f64,
}

impl Default for DrizzleOptions {
    fn default() -> Self {
        Self { scale: 1.0, pixfrac: 0.9 }
    }
}

/// Accumulates drizzled frames on the output grid.
pub struct Drizzle {
    out_w: usize,
    out_h: usize,
    channels: usize,
    opts: DrizzleOptions,
    sum: Vec<f64>,
    weight: Vec<f64>,
}

/// One frame to add.
pub struct DrizzleInput<'a> {
    pub image: &'a Image,
    /// When set, `image` is a single-channel CFA mosaic and pixels feed their own colour.
    pub cfa: Option<CfaPattern>,
    /// Input pixel → reference pixel.
    pub to_ref: &'a Transform,
    /// Reference pixel → input pixel (used to bound the work per band).
    pub from_ref: &'a Transform,
    /// Per output channel `(a, b)`: deposited value is `v·a + b`.
    pub normalization: &'a [(f64, f64)],
    pub weight: f64,
    /// Return true to drop a sample: `(channel, ref_x, ref_y, normalized value)`.
    pub reject: Option<&'a (dyn Fn(usize, f64, f64, f32) -> bool + Sync)>,
}

impl Drizzle {
    /// Output grid covering a `ref_w × ref_h` reference frame.
    pub fn new(ref_w: usize, ref_h: usize, channels: usize, opts: DrizzleOptions) -> Self {
        let out_w = (ref_w as f64 * opts.scale).round() as usize;
        let out_h = (ref_h as f64 * opts.scale).round() as usize;
        Self {
            out_w,
            out_h,
            channels,
            opts,
            sum: vec![0.0; out_w * out_h * channels],
            weight: vec![0.0; out_w * out_h * channels],
        }
    }

    #[inline]
    fn to_out(&self, u: f64, v: f64) -> (f64, f64) {
        let s = self.opts.scale;
        ((u + 0.5) * s - 0.5, (v + 0.5) * s - 0.5)
    }

    #[inline]
    fn to_ref(&self, ox: f64, oy: f64) -> (f64, f64) {
        let s = self.opts.scale;
        ((ox + 0.5) / s - 0.5, (oy + 0.5) / s - 0.5)
    }

    pub fn add(&mut self, input: &DrizzleInput<'_>) {
        let img = input.image;
        let (iw, ih) = (img.width(), img.height());
        let (ow, oh, nch) = (self.out_w, self.out_h, self.channels);
        let band = 32usize;
        let plane_len = ow * oh;
        let scale = self.opts.scale;
        let pixfrac = self.opts.pixfrac.clamp(0.01, 1.0);
        let this = &*self;
        // Bounds of input rows/cols reaching each band, computed up front (immutable borrow).
        let bands: Vec<(usize, usize, usize, usize, usize, usize)> = (0..oh.div_ceil(band))
            .map(|b| {
                let (oy0, oy1) = (b * band, ((b + 1) * band).min(oh));
                let margin = 2.0 + scale;
                let corners = [
                    this.to_ref(-margin, oy0 as f64 - margin),
                    this.to_ref(ow as f64 + margin, oy0 as f64 - margin),
                    this.to_ref(-margin, oy1 as f64 + margin),
                    this.to_ref(ow as f64 + margin, oy1 as f64 + margin),
                ];
                let mut xs = (f64::MAX, f64::MIN);
                let mut ys = (f64::MAX, f64::MIN);
                for (u, v) in corners {
                    let (x, y) = input.from_ref.apply(u, v);
                    xs = (xs.0.min(x), xs.1.max(x));
                    ys = (ys.0.min(y), ys.1.max(y));
                }
                let clampu = |v: f64, n: usize| v.clamp(0.0, n as f64) as usize;
                (
                    oy0,
                    oy1,
                    clampu(xs.0.floor() - 2.0, iw),
                    clampu(xs.1.ceil() + 3.0, iw),
                    clampu(ys.0.floor() - 2.0, ih),
                    clampu(ys.1.ceil() + 3.0, ih),
                )
            })
            .collect();

        // Split each channel's accumulators into the same bands.
        let mut sum_bands: Vec<Vec<&mut [f64]>> = (0..bands.len()).map(|_| Vec::new()).collect();
        let mut wt_bands: Vec<Vec<&mut [f64]>> = (0..bands.len()).map(|_| Vec::new()).collect();
        for (sp, wp) in self.sum.chunks_mut(plane_len).zip(self.weight.chunks_mut(plane_len)) {
            for (i, (s, w)) in sp.chunks_mut(band * ow).zip(wp.chunks_mut(band * ow)).enumerate() {
                sum_bands[i].push(s);
                wt_bands[i].push(w);
            }
        }
        let to_out = |u: f64, v: f64| ((u + 0.5) * scale - 0.5, (v + 0.5) * scale - 0.5);

        sum_bands.into_par_iter().zip(wt_bands).zip(bands).for_each(|((mut sums, mut wts), b)| {
            let (oy0, oy1, x0, x1, y0, y1) = b;
            for y in y0..y1 {
                for x in x0..x1 {
                    let (u, v) = input.to_ref.apply(x as f64, y as f64);
                    let (cx, cy) = to_out(u, v);
                    let half = 0.5 * pixfrac * scale * input.to_ref.area_scale(x as f64, y as f64).sqrt();
                    let (ylo, yhi) = (cy - half, cy + half);
                    if yhi < oy0 as f64 - 0.5 || ylo > oy1 as f64 - 0.5 {
                        continue;
                    }
                    let (xlo, xhi) = (cx - half, cx + half);
                    if xhi < -0.5 || xlo > ow as f64 - 0.5 {
                        continue;
                    }
                    let channels: &[usize] = match input.cfa {
                        Some(p) => &[p.channel_at(x, y)],
                        None => &[0, 1, 2, 3][..nch.min(img.channels())],
                    };
                    for &c in channels {
                        let src_c = if input.cfa.is_some() { 0 } else { c };
                        let raw = img.get(x, y, src_c);
                        if !raw.is_finite() {
                            continue;
                        }
                        let (a, bb) = input.normalization.get(c).copied().unwrap_or((1.0, 0.0));
                        let val = (f64::from(raw) * a + bb) as f32;
                        if input.reject.is_some_and(|r| r(c, u, v, val)) {
                            continue;
                        }
                        let area = (2.0 * half) * (2.0 * half);
                        let jy0 = ((ylo + 0.5).floor() as i64).max(oy0 as i64);
                        let jy1 = ((yhi + 0.5).floor() as i64).min(oy1 as i64 - 1);
                        let jx0 = ((xlo + 0.5).floor() as i64).max(0);
                        let jx1 = ((xhi + 0.5).floor() as i64).min(ow as i64 - 1);
                        for jy in jy0..=jy1 {
                            let oy = (yhi.min(jy as f64 + 0.5) - ylo.max(jy as f64 - 0.5)).max(0.0);
                            if oy <= 0.0 {
                                continue;
                            }
                            for jx in jx0..=jx1 {
                                let ox = (xhi.min(jx as f64 + 0.5) - xlo.max(jx as f64 - 0.5)).max(0.0);
                                if ox <= 0.0 {
                                    continue;
                                }
                                let wgt = ox * oy / area * input.weight;
                                let idx = (jy as usize - oy0) * ow + jx as usize;
                                sums[c][idx] += f64::from(val) * wgt;
                                wts[c][idx] += wgt;
                            }
                        }
                    }
                }
            }
        });
    }

    /// Final image (NaN where nothing landed) and the per-pixel weight map.
    pub fn finish(self) -> (Image, Image) {
        let data: Vec<f32> =
            self.sum.iter().zip(&self.weight).map(|(s, w)| if *w > 0.0 { (s / w) as f32 } else { f32::NAN }).collect();
        let wmax = self.weight.iter().copied().fold(0.0, f64::max).max(f64::MIN_POSITIVE);
        let weight: Vec<f32> = self.weight.iter().map(|w| (w / wmax) as f32).collect();
        (
            Image::from_planar(self.out_w, self.out_h, self.channels, data).expect("sized"),
            Image::from_planar(self.out_w, self.out_h, self.channels, weight).expect("sized"),
        )
    }

    pub fn output_size(&self) -> (usize, usize) {
        (self.out_w, self.out_h)
    }

    /// Output coordinates of a reference position (for tests and overlays).
    pub fn output_position(&self, u: f64, v: f64) -> (f64, f64) {
        self.to_out(u, v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constant_image_drizzles_to_constant() {
        let img = Image::from_planar(40, 30, 1, vec![0.5; 1200]).unwrap();
        let t = Transform::similarity(1.0, 0.05, 1.3, -0.7);
        let inv = t.inverse().unwrap();
        let mut d = Drizzle::new(40, 30, 1, DrizzleOptions { scale: 2.0, pixfrac: 0.7 });
        d.add(&DrizzleInput {
            image: &img,
            cfa: None,
            to_ref: &t,
            from_ref: &inv,
            normalization: &[(1.0, 0.0)],
            weight: 1.0,
            reject: None,
        });
        let (out, wt) = d.finish();
        assert_eq!((out.width(), out.height()), (80, 60));
        let inner: Vec<f32> =
            (10..50).flat_map(|y| (10..70).map(move |x| (x, y))).map(|(x, y)| out.get(x, y, 0)).collect();
        assert!(inner.iter().all(|v| (v - 0.5).abs() < 1e-5), "{:?}", inner.iter().find(|v| (*v - 0.5).abs() >= 1e-5));
        assert!(wt.get(40, 30, 0) > 0.0);
    }

    #[test]
    fn flux_lands_at_the_transformed_position() {
        let mut img = Image::from_planar(21, 21, 1, vec![0.0; 441]).unwrap();
        img.set(10, 10, 0, 1.0);
        let t = Transform::translation(3.0, -2.0);
        let inv = t.inverse().unwrap();
        let mut d = Drizzle::new(30, 30, 1, DrizzleOptions { scale: 1.0, pixfrac: 1.0 });
        d.add(&DrizzleInput {
            image: &img,
            cfa: None,
            to_ref: &t,
            from_ref: &inv,
            normalization: &[(1.0, 0.0)],
            weight: 1.0,
            reject: None,
        });
        let (out, _) = d.finish();
        assert!((out.get(13, 8, 0) - 1.0).abs() < 1e-6);
        assert!(out.get(12, 8, 0).abs() < 1e-6);
    }

    #[test]
    fn bayer_drizzle_fills_colour_planes_from_dithered_mosaics() {
        let (w, h) = (24, 24);
        let cfa = CfaPattern::Rggb;
        // A grey scene seen through the mosaic with per-channel response (R .2, G .5, B .8).
        let resp = [0.2f32, 0.5, 0.8];
        let mosaic =
            Image::from_planar(w, h, 1, (0..w * h).map(|i| resp[cfa.channel_at(i % w, i / w)]).collect()).unwrap();
        let mut d = Drizzle::new(w, h, 3, DrizzleOptions { scale: 1.0, pixfrac: 0.8 });
        for (dx, dy) in [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0), (0.5, 0.5)] {
            let t = Transform::translation(dx, dy);
            let inv = t.inverse().unwrap();
            d.add(&DrizzleInput {
                image: &mosaic,
                cfa: Some(cfa),
                to_ref: &t,
                from_ref: &inv,
                normalization: &[(1.0, 0.0); 3],
                weight: 1.0,
                reject: None,
            });
        }
        let (out, _) = d.finish();
        for (c, r) in resp.iter().enumerate() {
            for (x, y) in [(5, 5), (10, 11), (17, 12)] {
                assert!((out.get(x, y, c) - r).abs() < 1e-5, "c{c} at {x},{y}: {}", out.get(x, y, c));
            }
        }
    }
}
