//! The lucky-imaging pipeline as one cancellable job.
//!
//! 1. **Analyse** every frame: sharpness of its luminance ([`crate::quality`]); rank.
//! 2. **Align** the kept frames globally against the sharpest frame ([`GlobalAligner`]).
//! 3. **Reference**: average of the best globally aligned frames (less noisy than any single
//!    frame and free of that frame's particular distortion), on which the alignment points are
//!    placed.
//! 4. **Measure** local shifts at every AP in every kept frame (and, optionally, local sharpness,
//!    so each region of the image stacks its own best frames, as AutoStakkert! does).
//! 5. **Stack**: warp each frame by its shift field (Catmull-Rom bicubic) and average, optionally
//!    with a second pass rejecting samples beyond κσ of the first-pass mean.
//! 6. Write the 32-bit float stack, then a wavelet-sharpened, linearly stretched preview.
//!
//! Frames are read again for each pass instead of being kept in memory, so the peak memory is
//! a few frames per worker thread plus the accumulators, whatever the size of the video.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use astro_core::{CfaPattern, Header, Image};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

pub use crate::align::SceneMode;
use crate::align::{
    AlignmentPoint, ApOptions, GlobalAligner, MultiPointAligner, ShiftField, place_aps, resolve_mode, warp_plane,
};
use crate::frame::{Plane, gaussian_blur, luma, quantile};
use crate::quality::{QualityOptions, frame_quality, patch_quality};
use crate::ser::Endianness;
use crate::source::FrameSource;
use crate::wavelet::{WaveletParams, sharpen};
use crate::{PlanetaryError, Result};

/// How many frames to stack.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Keep {
    /// Best `p` percent (0–100].
    Percent(f64),
    /// Best `n` frames.
    Count(usize),
}

impl Default for Keep {
    fn default() -> Self {
        Self::Percent(25.0)
    }
}

impl Keep {
    /// `"25%"` or `"300"`.
    pub fn parse(s: &str) -> Result<Self> {
        let s = s.trim();
        let bad = || PlanetaryError::Invalid(format!("invalid --keep {s:?} (e.g. 25% or 300)"));
        if let Some(p) = s.strip_suffix('%') {
            let v: f64 = p.trim().parse().map_err(|_| bad())?;
            if v > 0.0 && v <= 100.0 { Ok(Self::Percent(v)) } else { Err(bad()) }
        } else {
            let v: usize = s.parse().map_err(|_| bad())?;
            if v > 0 { Ok(Self::Count(v)) } else { Err(bad()) }
        }
    }

    pub fn count(self, total: usize) -> usize {
        match self {
            Self::Percent(p) => ((total as f64 * p / 100.0).round() as usize).clamp(1, total.max(1)),
            Self::Count(n) => n.clamp(1, total.max(1)),
        }
    }

    fn validate(self) -> Result<()> {
        match self {
            Self::Percent(p) if p > 0.0 && p <= 100.0 => Ok(()),
            Self::Count(n) if n > 0 => Ok(()),
            _ => Err(PlanetaryError::Invalid("keep must be a percentage in (0, 100] or a positive count".into())),
        }
    }
}

/// Pixel rejection when averaging.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "method", rename_all = "snake_case")]
pub enum Rejection {
    /// Plain (weighted) mean.
    None,
    /// Two-pass κσ clipping around the mean (needs at least 5 frames, otherwise plain mean).
    Sigma { kappa: f32 },
}

impl Default for Rejection {
    fn default() -> Self {
        Self::Sigma { kappa: 2.5 }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlanetaryOptions {
    /// A `.ser` file or a folder of frames.
    pub input: PathBuf,
    /// Stacked image (`.fits`/`.fit`/`.xisf`); `<input>_stack.fits` beside the input when empty.
    pub output: PathBuf,
    /// Sharpened preview (`.png`, `.tif`, `.jpg`).
    pub preview: Option<PathBuf>,
    pub keep: Keep,
    pub mode: SceneMode,
    pub quality: QualityOptions,
    /// Alignment points (`ap.size = 0`: global alignment only).
    pub ap: ApOptions,
    /// Choose the best frames per alignment point instead of per frame.
    pub local_selection: bool,
    /// Frames averaged into the reference (0 = automatic: the kept frames, at most 50). Averaging
    /// many frames gives the reference the mean geometry of the seeing distortions.
    pub reference_frames: usize,
    pub rejection: Rejection,
    /// Sharpening for the preview (the stacked file is never sharpened).
    pub sharpen: WaveletParams,
    pub endianness: Endianness,
    /// Debayer colour mosaics (otherwise they are stacked as mono luminance).
    pub debayer: bool,
    /// Bayer pattern override for sources that do not record one.
    pub cfa: Option<CfaPattern>,
    /// Only use frames `first..last` (`last` exclusive, 0 = to the end).
    pub first: usize,
    pub last: usize,
}

impl Default for PlanetaryOptions {
    fn default() -> Self {
        Self {
            input: PathBuf::new(),
            output: PathBuf::new(),
            preview: None,
            keep: Keep::default(),
            mode: SceneMode::Auto,
            quality: QualityOptions::default(),
            ap: ApOptions::default(),
            local_selection: false,
            reference_frames: 0,
            rejection: Rejection::default(),
            sharpen: WaveletParams::default(),
            endianness: Endianness::Auto,
            debayer: true,
            cfa: None,
            first: 0,
            last: 0,
        }
    }
}

impl PlanetaryOptions {
    pub fn output_path(&self) -> PathBuf {
        if !self.output.as_os_str().is_empty() {
            return self.output.clone();
        }
        let stem =
            self.input.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "planetary".into());
        let dir = if self.input.is_dir() {
            self.input.clone()
        } else {
            self.input.parent().map(Path::to_path_buf).unwrap_or_default()
        };
        dir.join(format!("{stem}_stack.fits"))
    }

    /// Check the options without touching the input.
    pub fn validate(&self) -> Result<()> {
        self.keep.validate()?;
        if self.ap.size != 0 && !(16..=512).contains(&self.ap.size) {
            return Err(PlanetaryError::Invalid("AP size must be 0 (off) or 16–512 pixels".into()));
        }
        if !(self.quality.blur_sigma.is_finite() && (0.0..=10.0).contains(&self.quality.blur_sigma)) {
            return Err(PlanetaryError::Invalid("quality blur σ must be in 0–10".into()));
        }
        if let Rejection::Sigma { kappa } = self.rejection
            && !(kappa.is_finite() && kappa >= 0.5)
        {
            return Err(PlanetaryError::Invalid("rejection κ must be at least 0.5".into()));
        }
        self.sharpen.validate()?;
        let out = self.output_path();
        if astro_io::FileFormat::from_path(&out).is_none_or(|f| f == astro_io::FileFormat::Raw) {
            return Err(PlanetaryError::Invalid(format!("{}: the stack must be .fits or .xisf", out.display())));
        }
        if let Some(p) = &self.preview
            && !astro_io::export::is_export_format(p)
        {
            return Err(PlanetaryError::Invalid(format!("{}: the preview must be .png, .tif or .jpg", p.display())));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Open,
    Analyse,
    Align,
    Reference,
    Measure,
    Stack,
    Reject,
    Sharpen,
    Write,
}

#[derive(Clone, Debug, Serialize)]
pub struct Progress {
    pub stage: Stage,
    pub done: usize,
    pub total: usize,
    pub message: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct PlanetaryReport {
    pub input: PathBuf,
    pub output: PathBuf,
    pub preview: Option<PathBuf>,
    pub width: usize,
    pub height: usize,
    pub channels: usize,
    pub mode: SceneMode,
    /// Frames in the source, and in the analysed range.
    pub frames_total: usize,
    pub frames_analysed: usize,
    pub frames_stacked: usize,
    /// Frames dropped because no alignment was found.
    pub frames_unaligned: usize,
    /// Index of the sharpest frame.
    pub best_frame: usize,
    /// Quality of each analysed frame relative to the best (1.0), in frame order.
    pub quality: Vec<f32>,
    pub reference_frames: usize,
    pub alignment_points: Vec<AlignmentPoint>,
    /// Fraction of AP measurements that were trusted.
    pub ap_valid_fraction: f64,
    /// Fraction of samples rejected by κσ clipping.
    pub rejected_fraction: f64,
    pub elapsed_s: f64,
}

struct Ctx<'a, P: FnMut(Progress)> {
    progress: P,
    cancel: &'a AtomicBool,
}

impl<P: FnMut(Progress)> Ctx<'_, P> {
    fn report(&mut self, stage: Stage, done: usize, total: usize, message: impl Into<String>) {
        (self.progress)(Progress { stage, done, total, message: message.into() });
    }

    /// Run `f` over `items` in parallel chunks, in order, feeding results to `sink`.
    fn each<T: Send>(
        &mut self,
        stage: Stage,
        items: &[usize],
        f: impl Fn(usize) -> Result<T> + Sync,
        mut sink: impl FnMut(usize, T) -> Result<()>,
    ) -> Result<()> {
        let chunk = (rayon::current_num_threads() * 2).max(2);
        let mut done = 0;
        for part in items.chunks(chunk) {
            if self.cancel.load(Ordering::Relaxed) {
                return Err(PlanetaryError::Cancelled);
            }
            let out: Vec<Result<T>> = part.par_iter().map(|&i| f(i)).collect();
            for (&i, r) in part.iter().zip(out) {
                sink(i, r?)?;
            }
            done += part.len();
            self.report(stage, done, items.len(), format!("{done}/{} frames", items.len()));
        }
        Ok(())
    }
}

/// Local shifts of every AP in one frame (`None` where the match was not trusted).
type ApShifts = Vec<Option<(f32, f32)>>;

/// Mono or debayered RGB frame, as stacked.
fn colour_frame(img: Image, cfa: Option<CfaPattern>, debayer: bool) -> Image {
    match cfa {
        Some(p) if img.channels() == 1 && debayer => astro_calib::debayer(&img, p, astro_calib::DebayerMethod::Mhc),
        Some(p) if img.channels() == 1 => {
            let l = luma(&img, Some(p));
            Image::from_planar(l.width, l.height, 1, l.data).expect("sizes match")
        }
        _ => img,
    }
}

/// Accumulators for a (weighted) mean with optional second moments.
struct Acc {
    sw: Vec<f64>,
    swv: Vec<f64>,
    swv2: Vec<f64>,
    n: usize,
}

impl Acc {
    fn new(n: usize, channels: usize, moments: bool) -> Self {
        Self {
            sw: vec![0.0; n],
            swv: vec![0.0; n * channels],
            swv2: if moments { vec![0.0; n * channels] } else { Vec::new() },
            n,
        }
    }

    fn add(&mut self, w: &[f32], planes: &[Vec<f32>]) {
        let n = self.n;
        let moments = !self.swv2.is_empty();
        for (c, p) in planes.iter().enumerate() {
            let swv = &mut self.swv[c * n..(c + 1) * n];
            if moments {
                let swv2 = &mut self.swv2[c * n..(c + 1) * n];
                for i in 0..n {
                    let v = p[i];
                    if v.is_finite() && w[i] > 0.0 {
                        let (wf, vf) = (f64::from(w[i]), f64::from(v));
                        swv[i] += wf * vf;
                        swv2[i] += wf * vf * vf;
                    }
                }
            } else {
                for i in 0..n {
                    if p[i].is_finite() && w[i] > 0.0 {
                        swv[i] += f64::from(w[i]) * f64::from(p[i]);
                    }
                }
            }
        }
        // A pixel counts when its first channel is valid (all channels share the geometry).
        if let Some(p0) = planes.first() {
            for i in 0..n {
                if p0[i].is_finite() && w[i] > 0.0 {
                    self.sw[i] += f64::from(w[i]);
                }
            }
        }
    }

    fn mean(&self, channels: usize) -> Vec<f32> {
        let n = self.n;
        (0..n * channels)
            .map(|k| if self.sw[k % n] > 0.0 { (self.swv[k] / self.sw[k % n]) as f32 } else { 0.0 })
            .collect()
    }

    fn sigma(&self, channels: usize) -> Vec<f32> {
        let n = self.n;
        (0..n * channels)
            .map(|k| {
                let sw = self.sw[k % n];
                if sw > 0.0 {
                    let m = self.swv[k] / sw;
                    ((self.swv2[k] / sw - m * m).max(0.0)).sqrt() as f32
                } else {
                    0.0
                }
            })
            .collect()
    }
}

/// Warp all channels of `img` by `field`; returns the warped planes and the per-pixel weight.
fn warp_frame(img: &Image, field: &ShiftField) -> (Vec<Vec<f32>>, Vec<f32>) {
    let planes: Vec<Vec<f32>> =
        (0..img.channels()).map(|c| warp_plane(&Plane::from_image_channel(img, c), field)).collect();
    let w = img.width();
    let weights = (0..w * img.height()).map(|i| field.at(i % w, i / w).2).collect();
    (planes, weights)
}

/// Run the whole pipeline.
pub fn run(opts: &PlanetaryOptions, progress: impl FnMut(Progress), cancel: &AtomicBool) -> Result<PlanetaryReport> {
    let started = Instant::now();
    let mut ctx = Ctx { progress, cancel };
    opts.validate()?;
    ctx.report(Stage::Open, 0, 1, format!("opening {}", opts.input.display()));
    let src = FrameSource::open(&opts.input, opts.endianness)?;
    let (w, h) = (src.width(), src.height());
    if w < 16 || h < 16 {
        return Err(PlanetaryError::Invalid("frames are too small (at least 16×16 pixels)".into()));
    }
    let cfa = opts.cfa.filter(|_| src.channels() == 1).or(src.cfa());
    let last = if opts.last == 0 { src.len() } else { opts.last.min(src.len()) };
    if opts.first >= last {
        return Err(PlanetaryError::Invalid(format!("empty frame range {}..{last}", opts.first)));
    }
    let range: Vec<usize> = (opts.first..last).collect();

    // 1. Quality of every frame.
    let mut quality = vec![0f64; src.len()];
    let qopts = &opts.quality;
    ctx.each(
        Stage::Analyse,
        &range,
        |i| Ok(frame_quality(&luma(&src.read(i)?, cfa), qopts)),
        |i, q| {
            quality[i] = q;
            Ok(())
        },
    )?;
    let mut order = range.clone();
    order.sort_by(|&a, &b| quality[b].total_cmp(&quality[a]));
    let best = order[0];
    let keep_n = opts.keep.count(range.len());
    let use_aps = opts.ap.size > 0;
    let candidates_n = if opts.local_selection && use_aps { (keep_n * 2).min(range.len()) } else { keep_n };
    let candidates: Vec<usize> = order[..candidates_n].to_vec();

    // 2. Global alignment against the sharpest frame; the best few also build the reference.
    let best_luma = luma(&src.read(best)?, cfa);
    let mode = resolve_mode(opts.mode, &best_luma);
    let global = GlobalAligner::new(&best_luma, mode);
    let ref_n = if opts.reference_frames > 0 { opts.reference_frames } else { keep_n.clamp(1, 50) }.min(keep_n);
    let ref_set: std::collections::HashSet<usize> = order[..ref_n].iter().copied().collect();
    let mut shifts: Vec<Option<(f32, f32)>> = vec![None; src.len()];
    let mut ref_acc = Acc::new(w * h, 1, false);
    let ones = vec![1f32; w * h];
    ctx.each(
        Stage::Align,
        &candidates,
        |i| {
            let l = luma(&src.read(i)?, cfa);
            let Some(s) = global.shift(&l) else { return Ok((None, None)) };
            let warped = ref_set.contains(&i).then(|| warp_plane(&l, &ShiftField::rigid(s.dx, s.dy)));
            Ok((Some((s.dx, s.dy)), warped))
        },
        |i, (s, warped)| {
            shifts[i] = s;
            if let Some(p) = warped {
                ref_acc.add(&ones, &[p]);
            }
            Ok(())
        },
    )?;
    let aligned: Vec<usize> = candidates.iter().copied().filter(|&i| shifts[i].is_some()).collect();
    let frames_unaligned = candidates.len() - aligned.len();
    if aligned.is_empty() {
        return Err(PlanetaryError::Invalid("no frame could be aligned (is the target in the field?)".into()));
    }
    ctx.report(Stage::Reference, 0, 1, format!("reference from {ref_n} frames"));
    let mut reference = Plane { width: w, height: h, data: ref_acc.mean(1) };
    for (i, v) in reference.data.iter_mut().enumerate() {
        if ref_acc.sw[i] <= 0.0 {
            *v = best_luma.data[i];
        }
    }

    // 3. Alignment points and local shifts.
    let aps = if use_aps { place_aps(&reference, &opts.ap) } else { Vec::new() };
    let n_aps = aps.len();
    let mpa = (!aps.is_empty()).then(|| MultiPointAligner::new(&reference, aps.clone(), &opts.ap));
    let mut local: Vec<Option<ApShifts>> = vec![None; src.len()];
    let mut local_q: Vec<Vec<f32>> = vec![Vec::new(); src.len()];
    let (mut ap_valid, mut ap_total) = (0usize, 0usize);
    if let Some(m) = &mpa {
        let want_q = opts.local_selection;
        let (ap_size, metric, blur) = (opts.ap.size, opts.quality.metric, opts.quality.blur_sigma);
        ctx.each(
            Stage::Measure,
            &aligned,
            |i| {
                let l = luma(&src.read(i)?, cfa);
                let (gx, gy) = shifts[i].unwrap_or((0.0, 0.0));
                let s = m.measure(&l, gx, gy);
                let q = if want_q {
                    let b = gaussian_blur(&l, blur);
                    m.aps
                        .iter()
                        .zip(&s)
                        .map(|(a, d)| {
                            let (dx, dy) = d.unwrap_or((0.0, 0.0));
                            patch_quality(&b, a.x + gx + dx, a.y + gy + dy, ap_size, metric) as f32
                        })
                        .collect()
                } else {
                    Vec::new()
                };
                Ok((s, q))
            },
            |i, (s, q)| {
                ap_total += s.len();
                ap_valid += s.iter().filter(|v| v.is_some()).count();
                local[i] = Some(s);
                local_q[i] = q;
                Ok(())
            },
        )?;
    }

    // Per-AP frame selection: each AP keeps its own best `keep_n` frames.
    let mut ap_weights: Vec<Option<Vec<f32>>> = vec![None; src.len()];
    let stack_frames: Vec<usize> = if opts.local_selection && n_aps > 0 {
        for i in &aligned {
            ap_weights[*i] = Some(vec![0.0; n_aps]);
        }
        for k in 0..n_aps {
            let mut by: Vec<usize> = aligned.clone();
            by.sort_by(|&a, &b| local_q[b].get(k).unwrap_or(&0.0).total_cmp(local_q[a].get(k).unwrap_or(&0.0)));
            for &i in by.iter().take(keep_n) {
                if let Some(v) = ap_weights[i].as_mut() {
                    v[k] = 1.0;
                }
            }
        }
        aligned.clone()
    } else {
        aligned.iter().copied().take(keep_n).collect()
    };

    // 4. Warp and average.
    let ap_step = (opts.ap.size / 2).max(4);
    let field_of = |i: usize| -> ShiftField {
        let (gx, gy) = shifts[i].unwrap_or((0.0, 0.0));
        match (&local[i], n_aps) {
            (Some(s), n) if n > 0 => ShiftField::interpolate(w, h, &aps, s, ap_weights[i].as_deref(), ap_step, gx, gy),
            _ => ShiftField::rigid(gx, gy),
        }
    };
    let channels = colour_frame(src.read(best)?, cfa, opts.debayer).channels();
    let clip = match opts.rejection {
        Rejection::Sigma { kappa } if stack_frames.len() >= 5 => Some(kappa),
        _ => None,
    };
    let mut acc = Acc::new(w * h, channels, clip.is_some());
    let debayer = opts.debayer;
    ctx.each(
        Stage::Stack,
        &stack_frames,
        |i| Ok(warp_frame(&colour_frame(src.read(i)?, cfa, debayer), &field_of(i))),
        |_, (planes, wts)| {
            acc.add(&wts, &planes);
            Ok(())
        },
    )?;
    let mut stacked = acc.mean(channels);
    let mut rejected_fraction = 0.0;
    if let Some(kappa) = clip {
        let sd = acc.sigma(channels);
        let mean = stacked.clone();
        let mut acc2 = Acc::new(w * h, channels, false);
        let mut wsum_per_channel = vec![0f64; w * h * channels];
        let (mut kept, mut seen) = (0u64, 0u64);
        let n = w * h;
        ctx.each(
            Stage::Reject,
            &stack_frames,
            |i| Ok(warp_frame(&colour_frame(src.read(i)?, cfa, debayer), &field_of(i))),
            |_, (planes, wts)| {
                for (c, p) in planes.iter().enumerate() {
                    let (m, s) = (&mean[c * n..(c + 1) * n], &sd[c * n..(c + 1) * n]);
                    let swv = &mut acc2.swv[c * n..(c + 1) * n];
                    let sw = &mut wsum_per_channel[c * n..(c + 1) * n];
                    for k in 0..n {
                        let v = p[k];
                        if !v.is_finite() || wts[k] <= 0.0 {
                            continue;
                        }
                        seen += 1;
                        if (v - m[k]).abs() <= kappa * s[k] + 1e-7 {
                            kept += 1;
                            swv[k] += f64::from(wts[k]) * f64::from(v);
                            sw[k] += f64::from(wts[k]);
                        }
                    }
                }
                Ok(())
            },
        )?;
        for k in 0..n * channels {
            if wsum_per_channel[k] > 0.0 {
                stacked[k] = (acc2.swv[k] / wsum_per_channel[k]) as f32;
            }
        }
        rejected_fraction = if seen > 0 { 1.0 - kept as f64 / seen as f64 } else { 0.0 };
    }
    let image = Image::from_planar(w, h, channels, stacked).map_err(|e| PlanetaryError::Invalid(e.to_string()))?;

    // 5. Write.
    ctx.report(Stage::Write, 0, 1, "writing the stack");
    let out = opts.output_path();
    if let Some(dir) = out.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).map_err(|e| PlanetaryError::io(dir, e))?;
    }
    let mut header = Header::new();
    header.set("NCOMBINE", stack_frames.len() as i64, Some("frames stacked"));
    header.set("PLFRAMES", range.len() as i64, Some("frames analysed"));
    header.set("PLBEST", best as i64, Some("index of the sharpest frame"));
    header.set("PLNAPS", n_aps as i64, Some("alignment points"));
    if let Some(inst) = src.instrument() {
        header.set("INSTRUME", inst.as_str(), None);
    }
    header.add_history(&format!(
        "astro-planetary: lucky imaging, {} of {} frames, {} APs of {} px, {}",
        stack_frames.len(),
        range.len(),
        n_aps,
        opts.ap.size,
        match clip {
            Some(k) => format!("{k} sigma clipping"),
            None => "mean".into(),
        }
    ));
    astro_io::write(&out, &image, &header, &astro_io::WriteOptions::default())?;
    let preview = match &opts.preview {
        Some(p) => {
            ctx.report(Stage::Sharpen, 0, 1, "sharpening the preview");
            let img = render_preview(&image, &opts.sharpen)?;
            let depth = if p
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("png") || e.to_ascii_lowercase().starts_with("tif"))
            {
                astro_io::export::ExportDepth::U16
            } else {
                astro_io::export::ExportDepth::U8
            };
            if let Some(dir) = p.parent().filter(|d| !d.as_os_str().is_empty()) {
                std::fs::create_dir_all(dir).map_err(|e| PlanetaryError::io(dir, e))?;
            }
            astro_io::export::export(p, &img, depth, 95)?;
            Some(p.clone())
        }
        None => None,
    };
    let qbest = quality[best].max(1e-30);
    ctx.report(Stage::Write, 1, 1, "done");
    Ok(PlanetaryReport {
        input: opts.input.clone(),
        output: out,
        preview,
        width: w,
        height: h,
        channels,
        mode,
        frames_total: src.len(),
        frames_analysed: range.len(),
        frames_stacked: stack_frames.len(),
        frames_unaligned,
        best_frame: best,
        quality: range.iter().map(|&i| (quality[i] / qbest) as f32).collect(),
        reference_frames: ref_n,
        alignment_points: aps,
        ap_valid_fraction: if ap_total > 0 { ap_valid as f64 / ap_total as f64 } else { 0.0 },
        rejected_fraction,
        elapsed_s: started.elapsed().as_secs_f64(),
    })
}

/// Linear display stretch: black at the 0.1 % quantile, white at the 99.99 % quantile of all
/// channels (planetary images are shown linearly).
pub fn stretch_linear(img: &Image) -> Image {
    let lo = quantile(img.data(), 0.001);
    let hi = quantile(img.data(), 0.9999).max(lo + 1e-6);
    let data =
        img.data().iter().map(|v| if v.is_finite() { ((v - lo) / (hi - lo)).clamp(0.0, 1.0) } else { 0.0 }).collect();
    Image::from_planar(img.width(), img.height(), img.channels(), data).expect("sizes match")
}

/// Sharpen (unless `p` is the identity) and stretch for display.
pub fn render_preview(img: &Image, p: &WaveletParams) -> Result<Image> {
    p.validate()?;
    let sharp = if p.is_identity() { img.clone() } else { sharpen(img, p)? };
    Ok(stretch_linear(&sharp))
}

/// One frame of a video or folder, debayered and stretched for display.
pub fn preview_frame(path: &Path, index: usize, endianness: Endianness) -> Result<Image> {
    let src = FrameSource::open(path, endianness)?;
    let img = colour_frame(src.read(index)?, src.cfa(), true);
    Ok(stretch_linear(&img))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::{SimParams, render_truth, write_ser};

    #[test]
    fn keep_parsing() {
        assert_eq!(Keep::parse("25%").unwrap(), Keep::Percent(25.0));
        assert_eq!(Keep::parse(" 300 ").unwrap(), Keep::Count(300));
        assert!(Keep::parse("0").is_err() && Keep::parse("150%").is_err() && Keep::parse("abc").is_err());
        assert_eq!(Keep::Percent(25.0).count(10), 3);
        assert_eq!(Keep::Count(50).count(10), 10);
    }

    #[test]
    fn rejects_bad_options() {
        let cancel = AtomicBool::new(false);
        let bad = PlanetaryOptions { input: "x.ser".into(), output: "out.png".into(), ..Default::default() };
        assert!(run(&bad, |_| {}, &cancel).is_err());
        let bad = PlanetaryOptions { input: "missing.ser".into(), ..Default::default() };
        assert!(matches!(run(&bad, |_| {}, &cancel), Err(PlanetaryError::Io { .. })));
        let bad = PlanetaryOptions {
            input: "x.ser".into(),
            ap: ApOptions { size: 4, ..Default::default() },
            ..Default::default()
        };
        assert!(run(&bad, |_| {}, &cancel).is_err());
    }

    /// Best-fit `a·x + b` of `x` onto `y` over the pixels where `mask` is true; RMS residual.
    fn fit_rms(x: &[f32], y: &[f32], mask: &[bool]) -> f64 {
        let idx: Vec<usize> = (0..x.len()).filter(|&i| mask[i] && x[i].is_finite()).collect();
        let n = idx.len() as f64;
        let (mx, my) = (
            idx.iter().map(|&i| f64::from(x[i])).sum::<f64>() / n,
            idx.iter().map(|&i| f64::from(y[i])).sum::<f64>() / n,
        );
        let sxy: f64 = idx.iter().map(|&i| (f64::from(x[i]) - mx) * (f64::from(y[i]) - my)).sum();
        let sxx: f64 = idx.iter().map(|&i| (f64::from(x[i]) - mx).powi(2)).sum();
        let a = sxy / sxx;
        (idx.iter().map(|&i| (a * (f64::from(x[i]) - mx) + my - f64::from(y[i])).powi(2)).sum::<f64>() / n).sqrt()
    }

    /// Error of `img` (one plane) against the truth after registering it onto the truth.
    fn error_vs_truth(img: &Plane, truth: &Plane) -> f64 {
        let g = GlobalAligner::new(truth, SceneMode::Planet);
        let s = g.shift(img).unwrap();
        let warped = warp_plane(img, &ShiftField::rigid(s.dx, s.dy));
        // Compare inside the disc, away from the limb (r < 0.85 R).
        let (w, h) = (truth.width, truth.height);
        let mask: Vec<bool> = (0..w * h)
            .map(|i| {
                let (x, y) = ((i % w) as f32 - w as f32 / 2.0, (i / w) as f32 - h as f32 / 2.0);
                (x / 48.0).powi(2) + (y / (48.0 * 0.935)).powi(2) < 0.85f32.powi(2)
            })
            .collect();
        fit_rms(&warped, &truth.data, &mask)
    }

    #[test]
    fn lucky_imaging_end_to_end() {
        let dir = tempfile::tempdir().unwrap();
        let ser = dir.path().join("jupiter.ser");
        let p = SimParams {
            width: 160,
            height: 128,
            frames: 60,
            radius: 48.0,
            bit_depth: 16,
            seed: 7,
            tilt_sigma: 2.5,
            drift: (14.0, -8.0),
            warp: 1.5,
            warp_scale: 40.0,
            blur_min: 0.5,
            blur_max: 2.5,
            peak_electrons: 5000.0,
            ..Default::default()
        };
        let truth = write_ser(&ser, &p, |_, _| {}, &AtomicBool::new(false)).unwrap();
        let src = FrameSource::open(&ser, Endianness::Auto).unwrap();

        let opts = PlanetaryOptions {
            input: ser.clone(),
            output: dir.path().join("out/stack.fits"),
            preview: Some(dir.path().join("out/stack.png")),
            keep: Keep::Percent(25.0),
            ap: ApOptions { size: 32, ..Default::default() },
            ..Default::default()
        };
        let mut stages = Vec::new();
        let report = run(&opts, |pr| stages.push(pr.stage), &AtomicBool::new(false)).unwrap();
        assert_eq!(report.frames_stacked, 15);
        assert_eq!(report.mode, SceneMode::Planet);
        assert!(report.alignment_points.len() >= 6, "{}", report.alignment_points.len());
        eprintln!("valid {} aps {}", report.ap_valid_fraction, report.alignment_points.len());
        assert!(report.ap_valid_fraction > 0.5, "{}", report.ap_valid_fraction);
        for s in [Stage::Analyse, Stage::Align, Stage::Measure, Stage::Stack, Stage::Reject, Stage::Write] {
            assert!(stages.contains(&s), "{s:?}");
        }
        assert!(report.preview.as_ref().unwrap().exists());

        // Ranking: the selected frames are much sharper than the rejected ones.
        let mut order: Vec<usize> = (0..p.frames).collect();
        order.sort_by(|&a, &b| report.quality[b].total_cmp(&report.quality[a]));
        let mean_blur = |v: &[usize]| v.iter().map(|&i| truth[i].blur_sigma).sum::<f32>() / v.len() as f32;
        let (kept, dropped) = order.split_at(15);
        assert!(mean_blur(kept) + 0.5 < mean_blur(dropped), "{} vs {}", mean_blur(kept), mean_blur(dropped));
        let sharpest_true = (0..p.frames).min_by(|&a, &b| truth[a].blur_sigma.total_cmp(&truth[b].blur_sigma)).unwrap();
        assert!(kept.contains(&sharpest_true));

        let best_luma = luma(&src.read(report.best_frame).unwrap(), None);

        // The stack beats a typical single frame and the unaligned average against the truth.
        let truth_img = render_truth(&p);
        let truth_plane = Plane::from_image_channel(&truth_img, 0);
        let stack = astro_io::read(&report.output).unwrap().image;
        assert_eq!((stack.width(), stack.height(), stack.channels()), (160, 128, 1));
        let e_stack = error_vs_truth(&Plane::from_image_channel(&stack, 0), &truth_plane);
        let median_frame = order[p.frames / 2];
        let e_single = error_vs_truth(&luma(&src.read(median_frame).unwrap(), None), &truth_plane);
        let e_best = error_vs_truth(&best_luma, &truth_plane);
        eprintln!("stack {e_stack} single {e_single} best {e_best}");
        assert!(e_stack < 0.8 * e_single, "stack {e_stack} vs median frame {e_single}");
        assert!(e_stack < e_best, "stack {e_stack} vs best frame {e_best}");

        // Global-only stacking also works, and MAP is at least as good.
        let rigid = PlanetaryOptions {
            output: dir.path().join("rigid.fits"),
            preview: None,
            ap: ApOptions { size: 0, ..Default::default() },
            rejection: Rejection::None,
            ..opts.clone()
        };
        let r2 = run(&rigid, |_| {}, &AtomicBool::new(false)).unwrap();
        assert!(r2.alignment_points.is_empty());
        let rigid_stack = Plane::from_image_channel(&astro_io::read(&r2.output).unwrap().image, 0);
        let e_rigid = error_vs_truth(&rigid_stack, &truth_plane);
        // Against the truth blurred like the kept frames, the remaining error is mostly
        // misregistration, which MAP must reduce.
        let sigma = (kept.iter().map(|&i| truth[i].blur_sigma.powi(2)).sum::<f32>() / kept.len() as f32).sqrt();
        let blurred_truth = gaussian_blur(&truth_plane, sigma);
        let map_b = error_vs_truth(&Plane::from_image_channel(&stack, 0), &blurred_truth);
        let rigid_b = error_vs_truth(&rigid_stack, &blurred_truth);
        eprintln!("rigid {e_rigid}; vs blurred truth: MAP {map_b} rigid {rigid_b}");
        assert!(e_stack < e_rigid, "MAP {e_stack} vs rigid {e_rigid}");
        assert!(map_b < 0.9 * rigid_b, "MAP {map_b} vs rigid {rigid_b} (blurred truth)");

        // Local (per-AP) selection runs and produces a comparable result.
        let localsel = PlanetaryOptions {
            output: dir.path().join("local.xisf"),
            preview: None,
            local_selection: true,
            ..opts.clone()
        };
        let r3 = run(&localsel, |_| {}, &AtomicBool::new(false)).unwrap();
        let e_local =
            error_vs_truth(&Plane::from_image_channel(&astro_io::read(&r3.output).unwrap().image, 0), &truth_plane);
        eprintln!("local {e_local}");
        assert!(e_local < e_single, "local {e_local} vs single {e_single}");

        // Cancellation.
        let cancel = AtomicBool::new(true);
        assert!(matches!(run(&opts, |_| {}, &cancel), Err(PlanetaryError::Cancelled)));
    }

    #[test]
    fn global_alignment_recovers_tip_tilt() {
        // Rigid jitter + drift, seeing blur and noise, no local warps: the measured shift must
        // match the true displacement relative to the reference frame.
        let dir = tempfile::tempdir().unwrap();
        let ser = dir.path().join("tt.ser");
        let p = SimParams {
            width: 160,
            height: 128,
            frames: 30,
            radius: 40.0,
            warp: 0.0,
            tilt_sigma: 4.0,
            drift: (30.0, -18.0),
            peak_electrons: 800.0,
            ..Default::default()
        };
        let truth = write_ser(&ser, &p, |_, _| {}, &AtomicBool::new(false)).unwrap();
        let src = FrameSource::open(&ser, Endianness::Auto).unwrap();
        let g = GlobalAligner::new(&luma(&src.read(0).unwrap(), None), SceneMode::Planet);
        let mut err2 = 0.0;
        for (i, t) in truth.iter().enumerate() {
            let s = g.shift(&luma(&src.read(i).unwrap(), None)).unwrap();
            err2 += (s.dx - (t.dx - truth[0].dx)).powi(2) + (s.dy - (t.dy - truth[0].dy)).powi(2);
        }
        let rms = (err2 / truth.len() as f32).sqrt();
        assert!(rms < 0.25, "global alignment RMS error {rms} px");
        let (mut sharp2, mut n) = (0.0, 0);
        for (i, t) in truth.iter().enumerate().filter(|(_, t)| t.blur_sigma < 1.5) {
            let s = g.shift(&luma(&src.read(i).unwrap(), None)).unwrap();
            sharp2 += (s.dx - (t.dx - truth[0].dx)).powi(2) + (s.dy - (t.dy - truth[0].dy)).powi(2);
            n += 1;
        }
        let rms = (sharp2 / n as f32).sqrt();
        assert!(rms < 0.12, "global alignment RMS error {rms} px on the sharper frames");
    }

    #[test]
    fn colour_video_is_debayered() {
        let dir = tempfile::tempdir().unwrap();
        let ser = dir.path().join("c.ser");
        let p = SimParams {
            width: 96,
            height: 80,
            frames: 12,
            radius: 28.0,
            cfa: Some(CfaPattern::Rggb),
            drift: (4.0, 2.0),
            tilt_sigma: 1.0,
            ..Default::default()
        };
        write_ser(&ser, &p, |_, _| {}, &AtomicBool::new(false)).unwrap();
        let opts = PlanetaryOptions {
            input: ser.clone(),
            keep: Keep::Count(6),
            ap: ApOptions { size: 24, ..Default::default() },
            ..Default::default()
        };
        let r = run(&opts, |_| {}, &AtomicBool::new(false)).unwrap();
        assert_eq!(r.output, dir.path().join("c_stack.fits"));
        let img = astro_io::read(&r.output).unwrap().image;
        assert_eq!(img.channels(), 3);
        // Planet tint: red brighter than blue at the centre.
        let c = 40 * 96 + 48;
        assert!(img.plane(0)[c] > img.plane(2)[c] * 1.2, "{} {}", img.plane(0)[c], img.plane(2)[c]);
        let prev = preview_frame(&ser, 3, Endianness::Auto).unwrap();
        assert_eq!(prev.channels(), 3);
        assert!(preview_frame(&ser, 99, Endianness::Auto).is_err());
    }
}
