//! Nightscape stacking (M6): a sky that rotates over a fixed foreground.
//!
//! Frames from a fixed tripod are split by a sky mask into two stacks:
//!
//! * **Sky**: registered on stars detected only in the sky, with a homography plus an optional
//!   thin-plate distortion grid ([`align`]), foreground pixels masked out of every frame before
//!   warping, then integrated with outlier rejection (satellites, planes).
//! * **Foreground**: not registered (the camera did not move), integrated with rejection
//!   (moving lights, people) or as a median, or replaced by a separate "blue hour" frame.
//!
//! Frames are first grouped by composition ([`compose`]); only one group is stacked, so a
//! folder that mixes several aimings never becomes a collage.
//!
//! The two stacks are blended through the feathered mask and written as 32-bit float FITS/XISF,
//! with the mask as a separate file. See `docs/M6.md`.
//!
//! Memory: frames are processed one at a time (the next one is decoded in the background) and
//! integration streams row blocks from cache files, so peak memory is a few full-size frames
//! regardless of the frame count. The cache needs about one debayered frame of disk per light.

pub mod align;
pub mod compose;
pub mod horizon;
mod linalg;
pub mod mask;
pub mod preview;
pub mod sim;
pub mod warp;

pub use align::{AlignOptions, SkyAlignment};
pub use astro_stack::Rejection;
pub use mask::{HorizonPolyline, SkyMask};
pub use preview::{MaskPreview, mask_preview};
pub use warp::{Homography, WarpModel};

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use astro_calib::{CalibrationOptions, DebayerMethod, DefectMap, Masters};
use astro_core::stats::median_in_place;
use astro_core::{CfaPattern, FrameKind, FrameMeta, Header, Image};
use astro_io::{Compression, SampleFormat, WriteOptions};
use astro_stack::{CacheSource, FrameSource, FrameStats, IntegrationOptions, Normalization, Weighting};
use astro_stars::{DetectOptions, Star};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Debug, thiserror::Error)]
pub enum NightscapeError {
    /// Bad options or input files (the caller's fault).
    #[error("{0}")]
    Input(String),
    #[error("{0}")]
    Read(String),
    #[error("{0}")]
    Write(String),
    /// The data did not allow a result (no stars, nothing registered…).
    #[error("{0}")]
    Failed(String),
    #[error("cancelled")]
    Cancelled,
}

pub type Result<T, E = NightscapeError> = std::result::Result<T, E>;

/// Where the sky/foreground mask comes from.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum MaskSource {
    /// Detect the horizon in the median of the frames.
    #[default]
    Auto,
    /// A mask image (PNG/TIFF/FITS/XISF), white = sky.
    Image { path: PathBuf },
    /// A horizon polyline file (`astro-app/horizon@1` JSON).
    Horizon { path: PathBuf },
    /// A horizon polyline given inline (e.g. edited in the web UI).
    Points { horizon: HorizonPolyline },
}

impl MaskSource {
    /// `auto`, a `.json` horizon file, or a mask image path.
    pub fn parse(s: &str) -> Self {
        let t = s.trim();
        if t.is_empty() || t.eq_ignore_ascii_case("auto") {
            Self::Auto
        } else if t.to_ascii_lowercase().ends_with(".json") {
            Self::Horizon { path: t.into() }
        } else {
            Self::Image { path: t.into() }
        }
    }
}

/// How the foreground frames are combined.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForegroundCombine {
    /// Mean with outlier rejection (lower noise).
    #[default]
    Mean,
    /// Per-pixel median (most robust to moving lights, ~25 % more noise).
    Median,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct NightscapeOptions {
    /// Light frames, or folders of them.
    pub lights: Vec<PathBuf>,
    /// Dark frames / folders, or a single master file (same for flats and bias).
    pub darks: Vec<PathBuf>,
    pub flats: Vec<PathBuf>,
    pub bias: Vec<PathBuf>,
    pub mask: MaskSource,
    /// Width of the sky/foreground transition in pixels (0 = hard edge).
    pub feather_px: f64,
    pub foreground: ForegroundCombine,
    /// A separate (e.g. blue hour) foreground exposure that replaces the stacked foreground.
    pub foreground_frame: Option<PathBuf>,
    /// `None` chooses by frame count.
    pub sky_rejection: Option<Rejection>,
    pub foreground_rejection: Option<Rejection>,
    pub align: AlignOptions,
    /// Reference light (index into the expanded lights); default: the middle frame of the
    /// stacked group. Its composition group is the one stacked.
    pub reference: Option<usize>,
    /// Frames whose thumbnails agree at least this well belong to one composition (0..1).
    pub composition_threshold: f64,
    /// Refuse to stack when the chosen composition group has fewer frames than this (capped at
    /// the number of lights).
    pub min_group_frames: usize,
    /// Frames whose sky turned by more than this relative to the reference are left out of the
    /// sky stack (the camera moved).
    pub max_sky_rotation_deg: f64,
    pub calibration: CalibrationOptions,
    pub debayer: DebayerMethod,
    pub detection: DetectOptions,
    /// Result (.fits/.fit/.fts or .xisf), 32-bit float.
    pub output: PathBuf,
    /// Mask file; default `<output>_mask.<ext>` (.png/.tif also accepted).
    pub mask_output: Option<PathBuf>,
    /// Also write the sky and foreground stacks (`<output>_sky`, `<output>_foreground`).
    pub write_layers: bool,
    /// Default `<output>.nightscape-cache`.
    pub cache_dir: Option<PathBuf>,
    pub keep_cache: bool,
    /// Sky pixels closer than this to the foreground are left out of the sky stack.
    pub sky_guard_px: f64,
    /// Stars closer than this (plus their FWHM) to the foreground are not used for registration.
    pub star_guard_px: f64,
}

impl Default for NightscapeOptions {
    fn default() -> Self {
        Self {
            lights: Vec::new(),
            darks: Vec::new(),
            flats: Vec::new(),
            bias: Vec::new(),
            mask: MaskSource::Auto,
            feather_px: 40.0,
            foreground: ForegroundCombine::Mean,
            foreground_frame: None,
            sky_rejection: None,
            foreground_rejection: None,
            align: AlignOptions::default(),
            reference: None,
            composition_threshold: 0.6,
            min_group_frames: 3,
            max_sky_rotation_deg: 5.0,
            calibration: CalibrationOptions::default(),
            debayer: DebayerMethod::default(),
            detection: DetectOptions::default(),
            output: PathBuf::from("nightscape.xisf"),
            mask_output: None,
            write_layers: false,
            cache_dir: None,
            keep_cache: false,
            sky_guard_px: 3.0,
            star_guard_px: 12.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Masters,
    Calibrate,
    Mask,
    Register,
    Foreground,
    Sky,
    Integrate,
    Write,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Progress {
    pub stage: Stage,
    /// Overall progress 0..1.
    pub fraction: f64,
    pub message: String,
}

fn span(stage: Stage) -> (f64, f64) {
    match stage {
        Stage::Masters => (0.0, 0.08),
        Stage::Calibrate => (0.08, 0.40),
        Stage::Mask => (0.40, 0.46),
        Stage::Register => (0.46, 0.50),
        Stage::Foreground => (0.50, 0.58),
        Stage::Sky => (0.58, 0.85),
        Stage::Integrate => (0.85, 0.96),
        Stage::Write => (0.96, 1.0),
    }
}

/// Registration summary of one frame.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AlignSummary {
    pub inliers: usize,
    pub rms_px: f64,
    pub rms_homography_px: f64,
    pub distortion_grid: bool,
    pub static_rejected: usize,
    pub rotation_deg: f64,
    pub shift_px: f64,
    /// Found through a neighbouring frame after a direct match failed.
    pub chained: bool,
    /// Reference → frame homography.
    pub homography: Homography,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FrameReport {
    pub path: PathBuf,
    /// Composition group (index into [`NightscapeReport::groups`]).
    pub group: Option<usize>,
    pub stars: usize,
    pub sky_stars: usize,
    pub in_sky_stack: bool,
    pub in_foreground_stack: bool,
    pub registration: Option<AlignSummary>,
    pub reason: Option<String>,
    pub exposure_s: Option<f64>,
}

/// Star shape in the sky part of an image.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SkyQuality {
    pub stars: usize,
    pub fwhm_px: f64,
    pub eccentricity: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NightscapeReport {
    pub output: PathBuf,
    pub mask_output: PathBuf,
    pub sky_output: Option<PathBuf>,
    pub foreground_output: Option<PathBuf>,
    pub width: usize,
    pub height: usize,
    pub channels: usize,
    pub reference: usize,
    /// Composition groups (frame indices), largest first; `group` is the one stacked.
    pub groups: Vec<Vec<usize>>,
    pub group: usize,
    pub frames: Vec<FrameReport>,
    pub sky_frames: usize,
    pub foreground_frames: usize,
    /// The horizon used (auto-detected or given), when the mask came from a line.
    pub horizon: Option<HorizonPolyline>,
    pub sky_fraction: f64,
    pub sky_rejection: Rejection,
    pub foreground_rejection: Option<Rejection>,
    /// Fraction of sky samples rejected high (satellites, planes), per channel.
    pub sky_rejected_high: Vec<f64>,
    pub foreground_rejected_high: Vec<f64>,
    pub total_exposure_s: f64,
    /// Star shape in the reference frame's sky and in the result's sky.
    pub reference_quality: SkyQuality,
    pub result_quality: SkyQuality,
    pub seconds: f64,
}

struct Ctx<'a, F: FnMut(Progress)> {
    progress: F,
    cancel: &'a AtomicBool,
}

impl<F: FnMut(Progress)> Ctx<'_, F> {
    fn report(&mut self, stage: Stage, f: f64, message: impl Into<String>) {
        let (a, b) = span(stage);
        (self.progress)(Progress { stage, fraction: a + (b - a) * f.clamp(0.0, 1.0), message: message.into() });
    }
    fn check(&self) -> Result<()> {
        if self.cancel.load(Ordering::Relaxed) { Err(NightscapeError::Cancelled) } else { Ok(()) }
    }
}

/// Image files in `paths`, expanding folders (sorted, non-recursive).
pub fn expand_inputs(paths: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for p in paths {
        if p.is_dir() {
            let mut v: Vec<PathBuf> = std::fs::read_dir(p)
                .map_err(|e| NightscapeError::Input(format!("{}: {e}", p.display())))?
                .filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|q| q.is_file() && astro_io::FileFormat::from_path(q).is_some())
                .collect();
            v.sort();
            out.extend(v);
        } else if p.is_file() {
            if astro_io::FileFormat::from_path(p).is_none() {
                return Err(NightscapeError::Input(format!("{}: not a FITS, XISF or camera raw file", p.display())));
            }
            out.push(p.clone());
        } else {
            return Err(NightscapeError::Input(format!("{} does not exist", p.display())));
        }
    }
    Ok(out)
}

pub(crate) fn read_image(path: &Path) -> Result<(Image, FrameMeta)> {
    let f = astro_io::read(path).map_err(|e| NightscapeError::Read(format!("{}: {e}", path.display())))?;
    let meta = f.meta();
    Ok((f.image, meta))
}

fn werr(path: &Path, e: impl std::fmt::Display) -> NightscapeError {
    NightscapeError::Write(format!("{}: {e}", path.display()))
}

fn sibling(output: &Path, suffix: &str) -> PathBuf {
    let stem = output.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "nightscape".into());
    let ext = output.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_else(|| "xisf".into());
    output.with_file_name(format!("{stem}{suffix}.{ext}"))
}

fn stack_err(e: astro_stack::StackError) -> NightscapeError {
    match e {
        astro_stack::StackError::Cancelled => NightscapeError::Cancelled,
        other => NightscapeError::Failed(other.to_string()),
    }
}

/// Combine calibration frames, or read a single file as a ready master.
fn master<F: FnMut(Progress)>(
    kind: FrameKind,
    inputs: &[PathBuf],
    cache: &Path,
    ctx: &mut Ctx<'_, F>,
    prepare: &dyn Fn(&mut Image),
) -> Result<Option<Image>> {
    let files = expand_inputs(inputs)?;
    let label = kind.imagetyp().to_lowercase();
    if files.is_empty() {
        return Ok(None);
    }
    if files.len() == 1 {
        let (img, _) = read_image(&files[0])?;
        if img.channels() != 1 {
            return Err(NightscapeError::Input(format!("master {label} must be a single-channel raw frame")));
        }
        return Ok(Some(img));
    }
    let dir = cache.join(format!("master_{label}"));
    std::fs::create_dir_all(&dir).map_err(|e| werr(&dir, e))?;
    let mut paths = Vec::new();
    let mut dims = None;
    for (i, p) in files.iter().enumerate() {
        ctx.check()?;
        let (mut img, _) = read_image(p)?;
        if img.channels() != 1 {
            return Err(NightscapeError::Input(format!("{} is not a single-channel raw frame", p.display())));
        }
        let d = (img.width(), img.height());
        if *dims.get_or_insert(d) != d {
            return Err(NightscapeError::Input(format!(
                "{} differs in size from the other {label} frames",
                p.display()
            )));
        }
        prepare(&mut img);
        let cp = dir.join(format!("{i:05}.f32"));
        astro_stack::source::write_cache(&cp, &img).map_err(|e| werr(&cp, e))?;
        paths.push(cp);
        ctx.report(Stage::Masters, 0.0, format!("{label} {}/{}", i + 1, files.len()));
    }
    let (normalization, rejection) = astro_calib::master_settings(kind, paths.len());
    let stats: Vec<FrameStats> = if normalization == Normalization::None {
        vec![FrameStats { location: vec![0.0], scale: vec![1.0], noise: vec![1.0] }; paths.len()]
    } else {
        paths
            .iter()
            .map(|p| astro_stack::source::read_cache(p).map(|i| FrameStats::compute(&i)).map_err(|e| werr(p, e)))
            .collect::<Result<_>>()?
    };
    let src = CacheSource::open(&paths).map_err(|e| NightscapeError::Read(e.to_string()))?;
    let io = IntegrationOptions { normalization, rejection, weighting: Weighting::Equal, reference: 0, memory_mb: 512 };
    let res = astro_stack::integrate(&src, &stats, &io, None, &|_| {}, ctx.cancel).map_err(stack_err)?;
    drop(src);
    let _ = std::fs::remove_dir_all(&dir);
    Ok(Some(res.image))
}

/// Per-pixel median of cache files, streamed in row blocks.
fn median_of(paths: &[PathBuf], cancel: &AtomicBool) -> Result<Image> {
    let src = CacheSource::open(paths).map_err(|e| NightscapeError::Read(e.to_string()))?;
    let (n, w, h, ch) = (src.len(), src.width(), src.height(), src.channels());
    let block = ((256usize << 20) / (n * w * 4).max(1)).clamp(1, h);
    let mut out = Image::new(w, h, ch);
    let mut buf = vec![0f32; n * block * w];
    for c in 0..ch {
        for y0 in (0..h).step_by(block) {
            if cancel.load(Ordering::Relaxed) {
                return Err(NightscapeError::Cancelled);
            }
            let rows = block.min(h - y0);
            let span = rows * w;
            for f in 0..n {
                src.read_rows(f, c, y0, rows, &mut buf[f * span..(f + 1) * span])
                    .map_err(|e| NightscapeError::Read(e.to_string()))?;
            }
            let b = &buf;
            out.plane_mut(c)[y0 * w..y0 * w + span].par_iter_mut().enumerate().for_each_init(
                || Vec::with_capacity(n),
                |v, (i, o)| {
                    v.clear();
                    v.extend((0..n).map(|f| b[f * span + i]).filter(|x| x.is_finite()));
                    *o = if v.is_empty() { f32::NAN } else { median_in_place(v) };
                },
            );
        }
    }
    Ok(out)
}

/// 2× box-downsampled channel-mean luminance (half the Bayer resolution for a mosaic).
fn half_luminance(img: &Image) -> (Vec<f32>, usize, usize) {
    let (w, h) = (img.width() / 2, img.height() / 2);
    let sw = img.width();
    let nc = img.channels();
    let lum: Vec<f32> = (0..w * h)
        .into_par_iter()
        .map(|i| {
            let (x, y) = (2 * (i % w), 2 * (i / w));
            let mut s = 0.0;
            for c in 0..nc {
                let p = img.plane(c);
                s += p[y * sw + x] + p[y * sw + x + 1] + p[(y + 1) * sw + x] + p[(y + 1) * sw + x + 1];
            }
            s / (4 * nc) as f32
        })
        .collect();
    (lum, w, h)
}

/// Block-mean luminance thumbnail with factor `f`.
pub(crate) fn thumbnail(img: &Image, f: usize) -> compose::Thumb {
    let (w, h) = (img.width().div_ceil(f), img.height().div_ceil(f));
    let sw = img.width();
    let v = (0..w * h)
        .into_par_iter()
        .map(|i| {
            let (bx, by) = (i % w, i / w);
            let (mut s, mut n) = (0f64, 0u32);
            for c in 0..img.channels() {
                let p = img.plane(c);
                for y in by * f..((by + 1) * f).min(img.height()) {
                    for &v in &p[y * sw + bx * f..y * sw + ((bx + 1) * f).min(sw)] {
                        if v.is_finite() {
                            s += f64::from(v);
                            n += 1;
                        }
                    }
                }
            }
            if n > 0 { (s / f64::from(n)) as f32 } else { f32::NAN }
        })
        .collect();
    compose::Thumb { w, h, v }
}

fn med(v: &mut [f64]) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

/// Median FWHM and eccentricity of unsaturated stars where `inside` holds.
fn sky_quality(stars: &[Star], inside: &dyn Fn(f64, f64) -> bool) -> SkyQuality {
    let s: Vec<&Star> = stars.iter().filter(|s| !s.saturated && inside(s.x, s.y)).collect();
    SkyQuality {
        stars: s.len(),
        fwhm_px: med(&mut s.iter().map(|s| s.fwhm).collect::<Vec<_>>()),
        eccentricity: med(&mut s.iter().map(|s| s.eccentricity).collect::<Vec<_>>()),
    }
}

struct Light {
    cache: PathBuf,
    stars: Vec<Star>,
    thumb: compose::Thumb,
}

fn write_image(path: &Path, img: &Image, header: &Header) -> Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|e| werr(parent, e))?;
    }
    if astro_io::export::is_export_format(path) {
        return astro_io::export::export(path, img, astro_io::export::ExportDepth::U16, 95).map_err(|e| werr(path, e));
    }
    let opts = WriteOptions { format: SampleFormat::F32, compression: Compression::Lz4 };
    astro_io::write(path, img, header, &opts).map_err(|e| werr(path, e))
}

/// Run a nightscape stack. `progress` is called from this thread only.
pub fn run(opts: &NightscapeOptions, progress: impl FnMut(Progress), cancel: &AtomicBool) -> Result<NightscapeReport> {
    let started = Instant::now();
    let mut ctx = Ctx { progress, cancel };
    let lights = expand_inputs(&opts.lights)?;
    if lights.is_empty() {
        return Err(NightscapeError::Input("no light frames".into()));
    }
    match astro_io::FileFormat::from_path(&opts.output) {
        Some(astro_io::FileFormat::Fits | astro_io::FileFormat::Xisf) => {}
        _ => return Err(NightscapeError::Input(format!("output {} must be .fits or .xisf", opts.output.display()))),
    }
    if !opts.feather_px.is_finite() || opts.feather_px < 0.0 {
        return Err(NightscapeError::Input("feather must be ≥ 0".into()));
    }
    let cache = opts.cache_dir.clone().unwrap_or_else(|| opts.output.with_extension("nightscape-cache"));
    std::fs::create_dir_all(&cache).map_err(|e| werr(&cache, e))?;
    let result = run_inner(opts, &lights, &cache, &mut ctx, started);
    if !opts.keep_cache {
        let _ = std::fs::remove_dir_all(&cache);
    }
    result
}

fn run_inner<F: FnMut(Progress)>(
    opts: &NightscapeOptions,
    lights: &[PathBuf],
    cache: &Path,
    ctx: &mut Ctx<'_, F>,
    started: Instant,
) -> Result<NightscapeReport> {
    // ---- Probe
    ctx.report(Stage::Masters, 0.0, "reading the first light");
    let (probe, probe_meta) = read_image(&lights[0])?;
    let (w, h, in_ch) = (probe.width(), probe.height(), probe.channels());
    if w < 16 || h < 16 {
        return Err(NightscapeError::Input("frames are too small".into()));
    }
    let cfa: Option<CfaPattern> = if in_ch == 1 { probe_meta.cfa } else { None };
    let pedestal = probe_meta.black_level_adu.map_or(0.0, |b| (b / f64::from(astro_core::U16_SCALE)) as f32);
    drop(probe);

    // ---- Masters
    let bias = master(FrameKind::Bias, &opts.bias, cache, ctx, &|_| {})?;
    let dark = master(FrameKind::Dark, &opts.darks, cache, ctx, &|_| {})?;
    let flat_offset = bias.clone();
    let prepare_flat = move |img: &mut Image| match &flat_offset {
        Some(o) if o.width() == img.width() && o.height() == img.height() => {
            img.data_mut().par_iter_mut().zip(o.data().par_iter()).for_each(|(v, b)| *v -= b);
        }
        _ => img.data_mut().par_iter_mut().for_each(|v| *v -= pedestal),
    };
    let flat = master(FrameKind::Flat, &opts.flats, cache, ctx, &prepare_flat)?;
    for (m, name) in [(&bias, "bias"), (&dark, "dark"), (&flat, "flat")] {
        if let Some(m) = m
            && (m.width() != w || m.height() != h)
        {
            return Err(NightscapeError::Input(format!(
                "master {name} is {}×{}, lights are {w}×{h}",
                m.width(),
                m.height()
            )));
        }
    }
    let mut defects = DefectMap::default();
    if let Some(cos) = &opts.calibration.cosmetic {
        if let Some(d) = &dark {
            defects.merge(&astro_calib::cosmetic::hot_from_dark(d, cfa, cos.hot_sigma));
        }
        if let Some(f) = &flat {
            defects.merge(&astro_calib::cosmetic::cold_from_flat(f, cfa, cos.cold_fraction));
        }
    }
    let mut cal_opts = opts.calibration.clone();
    if bias.is_none() && dark.is_none() && cal_opts.pedestal == 0.0 {
        cal_opts.pedestal = pedestal;
    }
    if bias.is_none() {
        cal_opts.dark_optimize = false;
    }
    ctx.report(Stage::Masters, 1.0, "masters ready");

    // ---- Pass 1: calibrate, detect, cache (the next frame is decoded in the background).
    let cal_dir = cache.join("calibrated");
    std::fs::create_dir_all(&cal_dir).map_err(|e| werr(&cal_dir, e))?;
    let n = lights.len();
    let tf = w.max(h).div_ceil(400).max(1);
    let mut reports: Vec<FrameReport> = lights
        .iter()
        .map(|p| FrameReport {
            path: p.clone(),
            group: None,
            stars: 0,
            sky_stars: 0,
            in_sky_stack: false,
            in_foreground_stack: false,
            registration: None,
            reason: None,
            exposure_s: None,
        })
        .collect();
    let mut frames: Vec<Option<Light>> = (0..n).map(|_| None).collect();
    let mut metas: Vec<Option<FrameMeta>> = vec![None; n];
    {
        let masters = Masters {
            bias: bias.as_ref(),
            dark: dark.as_ref(),
            flat: flat.as_ref(),
            defects: (!defects.is_empty()).then_some(&defects),
        };
        let cancel = ctx.cancel;
        std::thread::scope(|s| -> Result<()> {
            let (tx, rx) = std::sync::mpsc::sync_channel::<(usize, Result<(Image, FrameMeta)>)>(1);
            s.spawn(move || {
                for (i, p) in lights.iter().enumerate() {
                    if cancel.load(Ordering::Relaxed) || tx.send((i, read_image(p))).is_err() {
                        break;
                    }
                }
            });
            for (i, r) in rx {
                ctx.check()?;
                let (mut img, meta) = match r {
                    Ok(v) => v,
                    Err(e) => {
                        reports[i].reason = Some(e.to_string());
                        continue;
                    }
                };
                if (img.width(), img.height(), img.channels()) != (w, h, in_ch) {
                    reports[i].reason = Some(format!("size differs from the first light ({w}×{h}×{in_ch})"));
                    continue;
                }
                if in_ch == 1
                    && let Err(e) = astro_calib::calibrate(&mut img, cfa, &masters, &cal_opts)
                {
                    reports[i].reason = Some(format!("calibration failed: {e}"));
                    continue;
                }
                let det = astro_stars::detect(&img, if in_ch == 1 { cfa } else { None }, &opts.detection);
                let thumb = thumbnail(&img, tf);
                let cp = cal_dir.join(format!("{i:05}.f32"));
                astro_stack::source::write_cache(&cp, &img).map_err(|e| werr(&cp, e))?;
                reports[i].stars = det.stars.len();
                reports[i].exposure_s = meta.exposure_s;
                metas[i] = Some(meta);
                frames[i] = Some(Light { cache: cp, stars: det.stars, thumb });
                ctx.report(Stage::Calibrate, (i + 1) as f64 / n as f64, format!("calibrated {}/{n}", i + 1));
            }
            Ok(())
        })?;
    }
    ctx.check()?;
    if frames.iter().all(Option::is_none) {
        let why = reports.iter().find_map(|r| r.reason.clone()).unwrap_or_default();
        return Err(NightscapeError::Failed(format!("no light could be read ({why})")));
    }

    // ---- Composition groups
    ctx.report(Stage::Mask, 0.0, "grouping frames by composition");
    let thumbs: Vec<Option<&compose::Thumb>> = frames.iter().map(|f| f.as_ref().map(|f| &f.thumb)).collect();
    let grouping = compose::group(&thumbs, opts.composition_threshold);
    for (g, members) in grouping.groups.iter().enumerate() {
        for &i in members {
            reports[i].group = Some(g);
        }
    }
    let group = match opts.reference {
        Some(r) if r < n => {
            reports[r].group.ok_or_else(|| NightscapeError::Input(format!("reference light {r} could not be read")))?
        }
        Some(r) => return Err(NightscapeError::Input(format!("reference light {r} does not exist ({n} lights)"))),
        None => 0,
    };
    let ok: Vec<usize> = grouping.groups[group].clone();
    let need = opts.min_group_frames.min(n).max(1);
    let describe = || {
        grouping
            .groups
            .iter()
            .map(|g| format!("[{}]", g.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(",")))
            .collect::<Vec<_>>()
            .join(" ")
    };
    if ok.len() < need {
        return Err(NightscapeError::Failed(format!(
            "no composition has {need} or more frames: the camera was re-aimed between shots (frame groups: {})",
            describe()
        )));
    }
    for rep in reports.iter_mut() {
        if let Some(g) = rep.group
            && g != group
        {
            rep.reason = Some(format!("different composition (group {g}; stacking group {group})"));
        }
    }
    let reference = match opts.reference {
        Some(r) => r,
        None => ok[ok.len() / 2],
    };
    let cal_paths: Vec<PathBuf> = ok.iter().map(|&i| frames[i].as_ref().expect("ok").cache.clone()).collect();

    // ---- Median + mask
    ctx.report(Stage::Mask, 0.2, "median of the frames");
    let median = median_of(&cal_paths, ctx.cancel)?;
    ctx.report(Stage::Mask, 0.5, "sky mask");
    let mut auto_sky: Option<Vec<bool>> = None;
    let (line, horizon): (Option<Vec<f32>>, Option<HorizonPolyline>) = match &opts.mask {
        MaskSource::Auto => {
            let (lum, hw, hh) = half_luminance(&median);
            let stars: Vec<(f64, f64)> = frames[reference]
                .as_ref()
                .map(|f| f.stars.iter().map(|s| ((s.x - 0.5) / 2.0, (s.y - 0.5) / 2.0)).collect())
                .unwrap_or_default();
            let half = horizon::detect(&lum, hw, hh, &stars);
            let ground = horizon::ground_map(&lum, hw, hh, &half, &stars);
            auto_sky = Some(
                (0..w * h)
                    .into_par_iter()
                    .map(|i| {
                        let (x, y) = ((i % w) / 2, (i / w) / 2);
                        !ground[y.min(hh - 1) * hw + x.min(hw - 1)]
                    })
                    .collect(),
            );
            let full: Vec<f32> = (0..w)
                .map(|x| {
                    let u = ((x as f32 - 0.5) / 2.0).clamp(0.0, (hw - 1) as f32);
                    let (i0, t) = (u.floor() as usize, u - u.floor());
                    let i1 = (i0 + 1).min(hw - 1);
                    let e = half[i0] * (1.0 - t) + half[i1] * t;
                    if e <= -0.5 {
                        -0.5
                    } else if e >= hh as f32 - 0.5 {
                        h as f32 - 0.5
                    } else {
                        2.0 * e + 0.5
                    }
                })
                .collect();
            let poly = HorizonPolyline::from_line(&full, w, h, 64);
            (Some(full), Some(poly))
        }
        MaskSource::Horizon { path } => {
            let p = HorizonPolyline::load(path)?;
            (Some(p.to_line(w, h)), Some(p))
        }
        MaskSource::Points { horizon } => {
            horizon.validate()?;
            (Some(horizon.to_line(w, h)), Some(horizon.clone()))
        }
        MaskSource::Image { .. } => (None, None),
    };
    let sky_bin = match (&opts.mask, &line) {
        (MaskSource::Auto, _) if auto_sky.is_some() => auto_sky.take().unwrap_or_default(),
        (MaskSource::Image { path }, _) => mask::sky_from_image(path, w, h)?,
        (_, Some(l)) => mask::sky_from_line(l, w, h),
        _ => return Err(NightscapeError::Input("no mask".into())),
    };
    let mut sky_mask = SkyMask::from_binary(&sky_bin, w, h, opts.feather_px)?;
    drop(sky_bin);
    let sky_fraction = sky_mask.sky_fraction();
    ctx.report(Stage::Mask, 1.0, format!("sky covers {:.0}% of the frame", 100.0 * sky_fraction));

    // Sky stars and the valid-sky map.
    let star_guard = opts.star_guard_px.max(0.0) as f32;
    let sky_stars: Vec<Vec<Star>> = (0..n)
        .map(|i| {
            frames[i].as_ref().map_or_else(Vec::new, |f| {
                f.stars
                    .iter()
                    .filter(|s| sky_mask.distance_at(s.x, s.y) >= star_guard + s.fwhm as f32)
                    .copied()
                    .collect()
            })
        })
        .collect();
    for i in 0..n {
        reports[i].sky_stars = sky_stars[i].len();
    }
    let guard = opts.sky_guard_px.max(0.0) as f32;
    let valid: Vec<bool> = sky_mask.distance.par_iter().map(|&d| d >= guard).collect();
    let reference_quality = {
        let deep = |x: f64, y: f64| sky_mask.distance_at(x, y) >= star_guard + 5.0;
        sky_quality(&sky_stars[reference], &deep)
    };
    let dist = std::mem::take(&mut sky_mask.distance);

    // ---- Register (within the group)
    ctx.report(Stage::Register, 0.0, "matching sky stars");
    let ref_stars = &sky_stars[reference];
    if ref_stars.len() < opts.align.min_inliers.max(6) {
        return Err(NightscapeError::Failed(format!(
            "the reference frame has only {} stars in the sky (is the mask right?)",
            ref_stars.len()
        )));
    }
    let mut aligned: Vec<Option<(SkyAlignment, bool)>> = (0..n)
        .into_par_iter()
        .map(|i| {
            if i == reference || !ok.contains(&i) {
                return None;
            }
            align::align(ref_stars, &sky_stars[i], w, h, &opts.align, None).ok().map(|a| (a, false))
        })
        .collect();
    // Chain failures through the nearest registered frame, working outward from the reference.
    let mut failed: Vec<usize> = ok.iter().copied().filter(|&i| i != reference && aligned[i].is_none()).collect();
    failed.sort_by_key(|&i| i.abs_diff(reference));
    let mut errors: Vec<(usize, String)> = Vec::new();
    for i in failed {
        ctx.check()?;
        let neighbour = ok
            .iter()
            .copied()
            .filter(|&j| j != i && (j == reference || aligned[j].is_some()))
            .min_by_key(|&j| (j.abs_diff(i), j.abs_diff(reference)));
        let res = (|| -> std::result::Result<SkyAlignment, String> {
            let j = neighbour.ok_or("no registered neighbour")?;
            let to_j = if j == reference {
                Homography::IDENTITY
            } else {
                aligned[j].as_ref().ok_or("neighbour lost")?.0.model.homography
            };
            let j_to_i = align::align(&sky_stars[j], &sky_stars[i], w, h, &opts.align, None)?;
            let guess = j_to_i.model.homography.after(&to_j);
            align::align(ref_stars, &sky_stars[i], w, h, &opts.align, Some(guess))
        })();
        match res {
            Ok(a) => aligned[i] = Some((a, true)),
            Err(e) => errors.push((i, e)),
        }
    }
    for (i, e) in errors {
        reports[i].reason = Some(format!("sky registration failed: {e}"));
    }
    let mut rms_all: Vec<f64> = aligned.iter().flatten().map(|a| a.0.rms_px).collect();
    let rms_med = med(&mut rms_all);
    let rms_limit = (3.0 * rms_med).max(1.5);
    let mut sky_idx: Vec<usize> = vec![reference];
    for i in 0..n {
        if let Some((a, chained)) = &aligned[i] {
            reports[i].registration = Some(AlignSummary {
                inliers: a.inliers,
                rms_px: a.rms_px,
                rms_homography_px: a.rms_homography_px,
                distortion_grid: a.model.grid.is_some(),
                static_rejected: a.static_rejected,
                rotation_deg: a.rotation_deg,
                shift_px: a.shift_px,
                chained: *chained,
                homography: a.model.homography,
            });
            if a.rotation_deg.abs() > opts.max_sky_rotation_deg {
                reports[i].reason =
                    Some(format!("sky turned {:.1}° relative to the reference: the camera moved", a.rotation_deg));
            } else if a.rms_px > rms_limit {
                reports[i].reason =
                    Some(format!("registration residual {:.2} px (session median {rms_med:.2})", a.rms_px));
            } else {
                sky_idx.push(i);
            }
        }
    }
    sky_idx.sort_unstable();
    reports[reference].registration = Some(AlignSummary {
        inliers: ref_stars.len(),
        rms_px: 0.0,
        rms_homography_px: 0.0,
        distortion_grid: false,
        static_rejected: 0,
        rotation_deg: 0.0,
        shift_px: 0.0,
        chained: false,
        homography: Homography::IDENTITY,
    });
    ctx.report(Stage::Register, 1.0, format!("{} of {} frames registered on the sky", sky_idx.len(), ok.len()));

    // ---- Foreground (the composition group, unregistered)
    ctx.report(Stage::Foreground, 0.0, "foreground");
    let mut fg_rejection = None;
    let mut fg_rej_high = Vec::new();
    let fg_count;
    let mut foreground: Image = if let Some(path) = &opts.foreground_frame {
        let (mut img, _) = read_image(path)?;
        if img.width() != w || img.height() != h {
            return Err(NightscapeError::Input(format!(
                "the foreground frame is {}×{}, the lights are {w}×{h}",
                img.width(),
                img.height()
            )));
        }
        if img.channels() != in_ch {
            return Err(NightscapeError::Input(
                "the foreground frame is not the same kind (raw/colour) as the lights".into(),
            ));
        }
        if in_ch == 1 {
            // Different exposure: bias and flat only.
            let m = Masters { bias: bias.as_ref(), dark: None, flat: flat.as_ref(), defects: None };
            let mut o = cal_opts.clone();
            if bias.is_none() {
                o.pedestal = pedestal;
            }
            o.dark_optimize = false;
            astro_calib::calibrate(&mut img, cfa, &m, &o).map_err(NightscapeError::Input)?;
        }
        fg_count = 1;
        img
    } else if opts.foreground == ForegroundCombine::Median || ok.len() < 3 {
        fg_count = ok.len();
        median.clone()
    } else {
        // Match each frame's foreground level (thumbnail cells well inside the foreground).
        let th = &frames[reference].as_ref().expect("ok").thumb;
        let ground: Vec<usize> = (0..th.w * th.h)
            .filter(|&k| {
                let (x, y) = ((k % th.w) * tf + tf / 2, (k / th.w) * tf + tf / 2);
                x < w && y < h && dist[y * w + x] < -(tf as f32)
            })
            .collect();
        let stats: Vec<FrameStats> = ok
            .iter()
            .map(|&i| {
                let t = &frames[i].as_ref().expect("ok").thumb.v;
                let mut v: Vec<f64> = ground.iter().map(|&k| f64::from(t[k])).filter(|v| v.is_finite()).collect();
                let loc = med(&mut v);
                FrameStats { location: vec![loc; in_ch], scale: vec![1.0; in_ch], noise: vec![1.0; in_ch] }
            })
            .collect();
        let rejection = opts.foreground_rejection.unwrap_or_else(|| Rejection::auto(ok.len()));
        let io = IntegrationOptions {
            normalization: if ground.len() >= 16 { Normalization::Additive } else { Normalization::None },
            rejection,
            weighting: Weighting::Equal,
            reference: ok.iter().position(|&i| i == reference).unwrap_or(0),
            memory_mb: 1024,
        };
        let src = CacheSource::open(&cal_paths).map_err(|e| NightscapeError::Read(e.to_string()))?;
        let res = astro_stack::integrate(&src, &stats, &io, None, &|_| {}, ctx.cancel).map_err(stack_err)?;
        fg_rejection = Some(rejection);
        fg_rej_high = res.rejected_high.clone();
        fg_count = ok.len();
        res.image
    };
    drop(median);
    drop(dist);
    if let Some(p) = cfa
        && foreground.channels() == 1
    {
        foreground = astro_calib::debayer(&foreground, p, opts.debayer);
    }
    ctx.report(Stage::Foreground, 1.0, format!("foreground from {fg_count} frame(s)"));

    // ---- Sky frames: debayer, mask, warp, cache.
    let sky_dir = cache.join("sky");
    std::fs::create_dir_all(&sky_dir).map_err(|e| werr(&sky_dir, e))?;
    let mut sky_paths = Vec::new();
    let mut sky_stats = Vec::new();
    for (k, &i) in sky_idx.iter().enumerate() {
        ctx.check()?;
        let f = frames[i].as_ref().expect("ok");
        let img = astro_stack::source::read_cache(&f.cache).map_err(|e| werr(&f.cache, e))?;
        let mut img = match cfa {
            Some(p) if img.channels() == 1 => astro_calib::debayer(&img, p, opts.debayer),
            _ => img,
        };
        for c in 0..img.channels() {
            img.plane_mut(c).par_iter_mut().zip(valid.par_iter()).for_each(|(v, &ok)| {
                if !ok {
                    *v = f32::NAN;
                }
            });
        }
        sky_stats.push(FrameStats::compute(&img));
        let out = match &aligned[i] {
            Some((a, _)) if i != reference => warp::warp(&img, &a.model, w, h),
            _ => img,
        };
        let p = sky_dir.join(format!("{i:05}.f32"));
        astro_stack::source::write_cache(&p, &out).map_err(|e| werr(&p, e))?;
        sky_paths.push(p);
        reports[i].in_sky_stack = true;
        ctx.report(Stage::Sky, (k + 1) as f64 / sky_idx.len() as f64, format!("sky {}/{}", k + 1, sky_idx.len()));
    }
    if !opts.keep_cache {
        let _ = std::fs::remove_dir_all(&cal_dir);
    }
    if opts.foreground_frame.is_none() {
        for &i in &ok {
            reports[i].in_foreground_stack = true;
        }
    }

    // ---- Integrate the sky
    ctx.report(Stage::Integrate, 0.0, "integrating the sky");
    let sky_rejection = opts.sky_rejection.unwrap_or_else(|| Rejection::auto(sky_paths.len()));
    let io = IntegrationOptions {
        normalization: Normalization::AdditiveScaling,
        rejection: sky_rejection,
        weighting: Weighting::Noise,
        reference: sky_idx.iter().position(|&i| i == reference).unwrap_or(0),
        memory_mb: 1024,
    };
    let src = CacheSource::open(&sky_paths).map_err(|e| NightscapeError::Read(e.to_string()))?;
    let sky_res = astro_stack::integrate(&src, &sky_stats, &io, None, &|_| {}, ctx.cancel).map_err(stack_err)?;
    drop(src);
    ctx.report(Stage::Integrate, 1.0, "sky integrated");
    let sky = sky_res.image;

    // ---- Blend
    if foreground.channels() != sky.channels() {
        return Err(NightscapeError::Input("the foreground and sky have different channel counts".into()));
    }
    let mut out = Image::new(w, h, sky.channels());
    let wgt = &sky_mask.weight;
    for c in 0..sky.channels() {
        let (s, f) = (sky.plane(c), foreground.plane(c));
        out.plane_mut(c).par_iter_mut().enumerate().for_each(|(k, o)| {
            let (sv, fv, m) = (s[k], f[k], wgt[k]);
            *o = match (sv.is_finite(), fv.is_finite()) {
                (true, true) => m * sv + (1.0 - m) * fv,
                (true, false) => sv,
                (false, true) => fv,
                _ => 0.0,
            };
        });
    }

    // ---- Write
    ctx.report(Stage::Write, 0.0, "writing");
    let total_exposure_s: f64 = sky_idx.iter().filter_map(|&i| reports[i].exposure_s).sum();
    let mut meta = metas[reference].clone().unwrap_or_default();
    meta.kind = Some(FrameKind::Light);
    meta.stack_count = Some(sky_idx.len() as u32);
    meta.live_time_s = Some(total_exposure_s);
    meta.cfa = None;
    meta.black_level_adu = None;
    meta.white_level_adu = None;
    let mut header = Header::new();
    meta.write_to(&mut header);
    header.add_history(&format!(
        "astro-app {} nightscape: sky {} frames ({:?}), foreground {}, feather {} px",
        env!("CARGO_PKG_VERSION"),
        sky_idx.len(),
        sky_rejection,
        if opts.foreground_frame.is_some() { "separate frame".to_string() } else { format!("{fg_count} frames") },
        opts.feather_px
    ));
    write_image(&opts.output, &out, &header)?;
    let mask_output = opts.mask_output.clone().unwrap_or_else(|| sibling(&opts.output, "_mask"));
    let mask_img = Image::from_planar(w, h, 1, std::mem::take(&mut sky_mask.weight))
        .map_err(|e| NightscapeError::Failed(e.to_string()))?;
    let mut mh = Header::new();
    mh.add_history("astro-app nightscape sky mask (1 = sky)");
    write_image(&mask_output, &mask_img, &mh)?;
    let (mut sky_output, mut foreground_output) = (None, None);
    if opts.write_layers {
        let sp = sibling(&opts.output, "_sky");
        write_image(&sp, &sky, &header)?;
        let fp = sibling(&opts.output, "_foreground");
        write_image(&fp, &foreground, &header)?;
        sky_output = Some(sp);
        foreground_output = Some(fp);
    }
    let det = astro_stars::detect(&out, None, &opts.detection);
    let mw = mask_img.plane(0);
    let deep = |x: f64, y: f64| {
        let (xi, yi) = (x.round(), y.round());
        if xi < 0.0 || yi < 0.0 || xi >= w as f64 || yi >= h as f64 {
            return false;
        }
        let k = yi as usize * w + xi as usize;
        mw[k] >= 0.999 && valid[k]
    };
    let result_quality = sky_quality(&det.stars, &deep);
    let report = NightscapeReport {
        output: opts.output.clone(),
        mask_output,
        sky_output,
        foreground_output,
        width: w,
        height: h,
        channels: out.channels(),
        reference,
        groups: grouping.groups.clone(),
        group,
        frames: reports,
        sky_frames: sky_idx.len(),
        foreground_frames: fg_count,
        horizon,
        sky_fraction,
        sky_rejection,
        foreground_rejection: fg_rejection,
        sky_rejected_high: sky_res.rejected_high,
        foreground_rejected_high: fg_rej_high,
        total_exposure_s,
        reference_quality,
        result_quality,
        seconds: started.elapsed().as_secs_f64(),
    };
    let sidecar = opts.output.with_extension("json");
    let doc = serde_json::json!({ "schema": "astro-app/nightscape@1", "options": opts, "report": report });
    std::fs::write(&sidecar, serde_json::to_vec_pretty(&doc).unwrap_or_default()).map_err(|e| werr(&sidecar, e))?;
    ctx.report(Stage::Write, 1.0, "done");
    Ok(report)
}

#[cfg(test)]
mod tests;
