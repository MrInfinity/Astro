//! Quick mask preview: median of a few frames at screen size with the horizon overlaid.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use astro_core::preview::{downsample, superpixel_debayer, to_rgb8};
use astro_core::stats::{median_in_place, stats};
use astro_core::stretch::{AUTO_STF_SHADOWS_SIGMA, AUTO_STF_TARGET_BG, auto_stf};
use astro_core::{CfaPattern, Image};
use serde::{Deserialize, Serialize};

use crate::mask::{HorizonPolyline, sky_from_image, sky_from_line};
use crate::{MaskSource, NightscapeError, Result, compose, expand_inputs, horizon, read_image};

/// Result of [`mask_preview`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MaskPreview {
    #[serde(skip)]
    pub jpeg: Vec<u8>,
    /// Preview size.
    pub width: usize,
    pub height: usize,
    /// Full frame size (the horizon points are in these coordinates).
    pub frame_width: usize,
    pub frame_height: usize,
    /// Horizon (auto-detected or given) in frame coordinates; `None` for mask images.
    pub horizon: Option<HorizonPolyline>,
    /// Lights (indices into the expanded list) in the median.
    pub frames_used: Vec<usize>,
    /// Composition groups among the sampled frames (indices into the expanded list).
    pub groups: Vec<Vec<usize>>,
}

/// Median of up to 9 evenly spaced lights of the largest composition group, reduced to at most
/// `max_dim` px, with the horizon line (orange) and a blue tint on the foreground when `overlay`.
pub fn mask_preview(
    lights: &[PathBuf],
    mask: &MaskSource,
    max_dim: usize,
    overlay: bool,
    cancel: &AtomicBool,
) -> Result<MaskPreview> {
    let lights = expand_inputs(lights)?;
    if lights.is_empty() {
        return Err(NightscapeError::Input("no light frames".into()));
    }
    let max_dim = max_dim.clamp(64, 4096);
    let k = lights.len().min(9);
    let pick: Vec<usize> = (0..k).map(|j| if k == 1 { 0 } else { j * (lights.len() - 1) / (k - 1) }).collect();
    let mut small: Vec<(usize, Image)> = Vec::new();
    let (mut fw, mut fh, mut factor) = (0usize, 0usize, 1usize);
    for &i in &pick {
        if cancel.load(Ordering::Relaxed) {
            return Err(NightscapeError::Cancelled);
        }
        let (img, meta) = read_image(&lights[i])?;
        if fw == 0 {
            (fw, fh) = (img.width(), img.height());
        } else if (img.width(), img.height()) != (fw, fh) {
            continue;
        }
        let black = meta.black_level_adu.map_or(0.0, |b| (b / f64::from(astro_core::U16_SCALE)) as f32);
        let cfa: Option<CfaPattern> = if img.channels() == 1 { meta.cfa } else { None };
        let (colour, base) = match cfa {
            Some(p) => (superpixel_debayer(&img, p), 2),
            None => (img, 1),
        };
        drop(meta);
        let f = colour.width().max(colour.height()).div_ceil(max_dim).max(1);
        factor = base * f;
        let mut s = downsample(&colour, f);
        if black > 0.0 {
            s.data_mut().iter_mut().for_each(|v| *v -= black);
        }
        small.push((i, s));
    }
    let (sw, sh, sc) = (small[0].1.width(), small[0].1.height(), small[0].1.channels());
    small.retain(|(_, s)| (s.width(), s.height(), s.channels()) == (sw, sh, sc));
    // Composition groups among the sampled frames.
    let thumbs: Vec<compose::Thumb> =
        small.iter().map(|(_, s)| crate::thumbnail(s, sw.max(sh).div_ceil(300).max(1))).collect();
    let grouping = compose::group(
        &thumbs.iter().map(Some).collect::<Vec<_>>(),
        crate::NightscapeOptions::default().composition_threshold,
    );
    let groups: Vec<Vec<usize>> = grouping.groups.iter().map(|g| g.iter().map(|&j| small[j].0).collect()).collect();
    let chosen: Vec<usize> = grouping.groups.first().cloned().unwrap_or_default();
    let frames_used: Vec<usize> = chosen.iter().map(|&j| small[j].0).collect();

    let mut med = Image::new(sw, sh, sc);
    let mut v = Vec::with_capacity(chosen.len());
    for c in 0..sc {
        for p in 0..sw * sh {
            v.clear();
            v.extend(chosen.iter().map(|&j| small[j].1.plane(c)[p]).filter(|x| x.is_finite()));
            med.plane_mut(c)[p] = if v.is_empty() { 0.0 } else { median_in_place(&mut v) };
        }
    }
    drop(small);
    let lum: Vec<f32> = (0..sw * sh).map(|p| (0..sc).map(|c| med.plane(c)[p]).sum::<f32>() / sc as f32).collect();
    let star_opts = astro_stars::DetectOptions { min_fwhm: 0.5, border: 4, ..Default::default() };
    let stars: Vec<(f64, f64)> =
        astro_stars::detect_plane(&lum, sw, sh, &star_opts).stars.iter().map(|s| (s.x, s.y)).collect();

    // Small pixel u covers frame pixels F·u … F·u + F − 1 (centre F·u + (F − 1)/2).
    let ff = factor as f32;
    let off = (ff - 1.0) / 2.0;
    let (line_small, horizon): (Option<Vec<f32>>, Option<HorizonPolyline>) = match mask {
        MaskSource::Auto => {
            let e = horizon::detect(&lum, sw, sh, &stars);
            let full: Vec<f32> = (0..fw)
                .map(|x| {
                    let u = ((x as f32 - off) / ff).clamp(0.0, (sw - 1) as f32);
                    let (i0, t) = (u.floor() as usize, u - u.floor());
                    let i1 = (i0 + 1).min(sw - 1);
                    let y = e[i0] * (1.0 - t) + e[i1] * t;
                    if y <= -0.5 {
                        -0.5
                    } else if y >= sh as f32 - 0.5 {
                        fh as f32 - 0.5
                    } else {
                        ff * y + off
                    }
                })
                .collect();
            (Some(e), Some(HorizonPolyline::from_line(&full, fw, fh, 64)))
        }
        MaskSource::Horizon { path } => {
            let p = HorizonPolyline::load(path)?;
            (Some(p.to_line(sw, sh)), Some(p))
        }
        MaskSource::Points { horizon } => {
            horizon.validate()?;
            (Some(horizon.to_line(sw, sh)), Some(horizon.clone()))
        }
        MaskSource::Image { .. } => (None, None),
    };
    let sky = match (mask, &line_small) {
        (MaskSource::Auto, Some(l)) => horizon::ground_map(&lum, sw, sh, l, &stars).into_iter().map(|g| !g).collect(),
        (MaskSource::Image { path }, _) => sky_from_image(path, sw, sh)?,
        (_, Some(l)) => sky_from_line(l, sw, sh),
        _ => vec![true; sw * sh],
    };

    let stf: Vec<_> = med.planes().map(|p| auto_stf(&stats(p), AUTO_STF_TARGET_BG, AUTO_STF_SHADOWS_SIGMA)).collect();
    let mut rgb = to_rgb8(&med, &stf);
    if overlay {
        for (p, px) in rgb.as_chunks_mut::<3>().0.iter_mut().enumerate() {
            if !sky[p] {
                px[0] = (f32::from(px[0]) * 0.6) as u8;
                px[1] = (f32::from(px[1]) * 0.7) as u8;
                px[2] = (f32::from(px[2]) * 0.6 + 70.0).min(255.0) as u8;
            }
        }
        if let Some(l) = &line_small {
            for (x, &y) in l.iter().enumerate() {
                let yc = (y + 0.5).round() as isize;
                for yy in yc - 1..=yc {
                    if yy >= 0 && (yy as usize) < sh {
                        let k = (yy as usize * sw + x) * 3;
                        rgb[k..k + 3].copy_from_slice(&[255, 150, 30]);
                    }
                }
            }
        }
    }
    let preview = astro_core::preview::Preview { width: sw, height: sh, rgb };
    let jpeg = astro_io::export::encode_jpeg(&preview, 88).map_err(|e| NightscapeError::Failed(e.to_string()))?;
    Ok(MaskPreview { jpeg, width: sw, height: sh, frame_width: fw, frame_height: fh, horizon, frames_used, groups })
}
