//! The pre-processing pipeline: masters → calibrate → grade → register → integrate (→ drizzle).
//!
//! A [`StackPlan`] is a complete, serializable description of one stack (schema
//! `astro-app/stack@1`). Running it is deterministic, and the plan is written next to the
//! result as `<output>.json` together with per-frame outcomes, so any stack can be reproduced.
//!
//! Memory: at most `max_parallel` full frames are decoded at once. Calibrated and registered
//! frames are written to `cache_dir` and integration streams row blocks from there.

pub mod job;
pub mod render;

pub use astro_calib::{CalibrationOptions as Calibration, DebayerMethod as Debayer, FlatNormalization};
pub use astro_register::{Interpolation as Interp, MatchOptions as Matching};
pub use astro_stack::{DrizzleOptions, IntegrationOptions as Integration, Normalization, Rejection, Weighting};

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Instant;

use astro_calib::{CalibrationOptions, CalibrationReport, DebayerMethod, DefectMap, Masters};
use astro_core::geom::{Transform, TransformSummary};
use astro_core::stats::median_in_place;
use astro_core::{CfaPattern, FrameKind, FrameMeta, Header, Image};
use astro_io::{Compression, SampleFormat, WriteOptions};
use astro_register::{Interpolation, MatchOptions};
use astro_stack::{CacheSource, FrameStats, IntegrationOptions};
use astro_stars::{DetectOptions, FrameQuality, Star};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

pub const PLAN_SCHEMA: &str = "astro-app/stack@1";

#[derive(Debug, thiserror::Error)]
pub enum PipelineError {
    #[error("{0}: {1}")]
    Read(String, astro_io::IoError),
    #[error("writing {0}: {1}")]
    Write(String, String),
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Stack(#[from] astro_stack::StackError),
    #[error("cancelled")]
    Cancelled,
}

pub type Result<T, E = PipelineError> = std::result::Result<T, E>;

/// Frame grading thresholds, relative to the session's own statistics.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Grading {
    /// Reject frames with fewer stars than this fraction of the median (clouds, dew).
    pub min_stars_fraction: f64,
    /// Reject frames whose FWHM exceeds median + k·σ (seeing, focus, wind). `None` disables.
    pub max_fwhm_sigma: Option<f64>,
    /// Eccentricity floor for rejection (trailing). A frame is rejected only when its median
    /// eccentricity is above this *and* stands out from the session (median + 3σ, at least +0.08),
    /// so a lens whose stars are elongated in every frame (wide-angle coma, a tripod's slight
    /// trailing) doesn't lose the whole night. `None` disables.
    pub max_eccentricity: Option<f64>,
    /// Reject frames whose background exceeds median + k·σ (clouds lit by the city, dawn).
    pub max_background_sigma: Option<f64>,
    /// Reject frames whose transparency (median flux ratio of stars matched to the reference)
    /// is below this fraction of the session median (thin cloud, haze, dew). `None` disables.
    pub min_transparency_fraction: Option<f64>,
    /// Reject frames that cover less than this fraction of the reference frame after
    /// registration (the camera was re-aimed between shots), instead of stacking a collage of
    /// different views. `None` disables.
    pub min_overlap_fraction: Option<f64>,
}

impl Default for Grading {
    fn default() -> Self {
        Self {
            min_stars_fraction: 0.5,
            max_fwhm_sigma: Some(3.0),
            max_eccentricity: Some(0.75),
            max_background_sigma: Some(4.0),
            min_transparency_fraction: Some(0.6),
            min_overlap_fraction: Some(0.7),
        }
    }
}

/// Everything needed to produce one stack.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct StackPlan {
    pub schema: String,
    pub name: String,
    pub lights: Vec<PathBuf>,
    pub bias: Vec<PathBuf>,
    pub darks: Vec<PathBuf>,
    pub flats: Vec<PathBuf>,
    pub darkflats: Vec<PathBuf>,
    /// Pre-built masters (take precedence over the frame lists above).
    pub master_bias: Option<PathBuf>,
    pub master_dark: Option<PathBuf>,
    pub master_flat: Option<PathBuf>,
    pub master_darkflat: Option<PathBuf>,
    /// Where newly built masters are saved (default: `masters/` next to the output).
    pub masters_dir: Option<PathBuf>,
    pub calibration: CalibrationOptions,
    pub detection: DetectOptions,
    pub grading: Grading,
    /// Lights excluded by the user (indices into `lights`).
    pub excluded: Vec<usize>,
    pub debayer: DebayerMethod,
    pub registration: MatchOptions,
    pub interpolation: Interpolation,
    /// `None` chooses by frame count ([`Rejection::auto`]).
    pub rejection: Option<Rejection>,
    pub integration: IntegrationOptions,
    pub drizzle: Option<DrizzleOptions>,
    /// Reference light (index into `lights`); default: best-scoring accepted frame.
    pub reference: Option<usize>,
    /// Output file (.xisf or .fits).
    pub output: PathBuf,
    pub cache_dir: PathBuf,
    pub keep_cache: bool,
    /// Frames decoded at once (0 = automatic).
    pub max_parallel: usize,
}

impl Default for StackPlan {
    fn default() -> Self {
        Self {
            schema: PLAN_SCHEMA.into(),
            name: String::new(),
            lights: Vec::new(),
            bias: Vec::new(),
            darks: Vec::new(),
            flats: Vec::new(),
            darkflats: Vec::new(),
            master_bias: None,
            master_dark: None,
            master_flat: None,
            master_darkflat: None,
            masters_dir: None,
            calibration: CalibrationOptions::default(),
            detection: DetectOptions::default(),
            grading: Grading::default(),
            excluded: Vec::new(),
            debayer: DebayerMethod::default(),
            registration: MatchOptions::default(),
            interpolation: Interpolation::default(),
            rejection: None,
            integration: IntegrationOptions::default(),
            drizzle: None,
            reference: None,
            output: PathBuf::from("stack.xisf"),
            cache_dir: PathBuf::from("cache"),
            keep_cache: false,
            max_parallel: 0,
        }
    }
}

impl StackPlan {
    /// Plan from a session folder with `lights/`, `darks/`, `flats/`, `bias/`, `darkflats/`
    /// subfolders (names matched loosely, as in [`FrameKind::parse`]).
    pub fn from_folders(root: &Path, output: &Path) -> Result<Self> {
        let mut plan = StackPlan {
            name: root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            output: output.to_path_buf(),
            cache_dir: output.with_extension("cache"),
            ..Default::default()
        };
        let entries =
            std::fs::read_dir(root).map_err(|e| PipelineError::Invalid(format!("{}: {e}", root.display())))?;
        let mut dirs: Vec<PathBuf> = entries.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.is_dir()).collect();
        dirs.sort();
        for dir in dirs {
            let name = dir.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
            let Some(kind) = folder_kind(&name) else { continue };
            let files = image_files(&dir);
            match kind {
                FrameKind::Light => plan.lights.extend(files),
                FrameKind::Dark => plan.darks.extend(files),
                FrameKind::Flat => plan.flats.extend(files),
                FrameKind::Bias => plan.bias.extend(files),
                FrameKind::DarkFlat => plan.darkflats.extend(files),
            }
        }
        if plan.lights.is_empty() {
            return Err(PipelineError::Invalid(format!("no lights found under {}", root.display())));
        }
        Ok(plan)
    }
}

/// Frame kind implied by a folder name ("lights", "Darks", "dark_flats", "offset", …).
pub fn folder_kind(name: &str) -> Option<FrameKind> {
    let n: String = name.to_lowercase().chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    let n = n.trim_end_matches('s');
    match n {
        "light" => Some(FrameKind::Light),
        "dark" => Some(FrameKind::Dark),
        "flat" => Some(FrameKind::Flat),
        "bia" | "bias" | "offset" => Some(FrameKind::Bias),
        "darkflat" | "flatdark" => Some(FrameKind::DarkFlat),
        _ => None,
    }
}

/// Image files directly inside `dir`, sorted.
pub fn image_files(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> =
        std::fs::read_dir(dir).map(|r| r.filter_map(|e| e.ok()).map(|e| e.path()).collect()).unwrap_or_default();
    v.retain(|p| p.is_file() && astro_io::FileFormat::from_path(p).is_some());
    v.sort();
    v
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Masters,
    Calibrate,
    Grade,
    Register,
    Integrate,
    Drizzle,
    Write,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Progress {
    pub stage: Stage,
    /// Overall progress 0..1.
    pub fraction: f64,
    pub message: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RegistrationOutcome {
    pub inliers: usize,
    pub rms_px: f64,
    /// Median flux ratio of matched stars, frame / reference (1.0 for the reference).
    pub transparency: Option<f64>,
    pub transform: Transform,
    pub summary: TransformSummary,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FrameOutcome {
    pub path: PathBuf,
    pub quality: Option<FrameQuality>,
    pub calibration: Option<CalibrationReport>,
    pub registration: Option<RegistrationOutcome>,
    pub accepted: bool,
    pub reason: Option<String>,
    pub weight: f64,
    pub exposure_s: Option<f64>,
}

/// A master calibration frame built during a run.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BuiltMaster {
    pub kind: FrameKind,
    pub path: PathBuf,
    pub iso: Option<u32>,
    pub exposure_s: Option<f64>,
    pub temp_c: Option<f64>,
    pub n_frames: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StackResult {
    pub output: PathBuf,
    pub width: usize,
    pub height: usize,
    pub channels: usize,
    pub reference: usize,
    pub frames: Vec<FrameOutcome>,
    pub integrated: usize,
    pub total_exposure_s: f64,
    pub rejected_low: Vec<f64>,
    pub rejected_high: Vec<f64>,
    pub rejection: Rejection,
    /// Masters built by this run (not ones supplied by the plan).
    pub masters: Vec<BuiltMaster>,
    pub drizzle: Option<DrizzleOptions>,
    pub seconds: f64,
    /// Quality of the stacked image (stars, FWHM, noise).
    pub quality: FrameQuality,
}

/// Stage weights for the overall progress bar.
fn span(stage: Stage) -> (f64, f64) {
    match stage {
        Stage::Masters => (0.0, 0.15),
        Stage::Calibrate => (0.15, 0.45),
        Stage::Grade => (0.45, 0.47),
        Stage::Register => (0.47, 0.75),
        Stage::Integrate => (0.75, 0.92),
        Stage::Drizzle => (0.92, 0.98),
        Stage::Write => (0.98, 1.0),
    }
}

struct Ctx<'a> {
    progress: &'a (dyn Fn(Progress) + Sync),
    cancel: &'a AtomicBool,
}

impl Ctx<'_> {
    fn report(&self, stage: Stage, f: f64, message: impl Into<String>) {
        let (a, b) = span(stage);
        (self.progress)(Progress { stage, fraction: a + (b - a) * f.clamp(0.0, 1.0), message: message.into() });
    }
    fn check(&self) -> Result<()> {
        if self.cancel.load(Ordering::Relaxed) { Err(PipelineError::Cancelled) } else { Ok(()) }
    }
}

fn io_err(path: &Path, e: impl std::fmt::Display) -> PipelineError {
    PipelineError::Write(path.display().to_string(), e.to_string())
}

/// Fraction of the `w × h` reference frame whose pixels map inside the frame through
/// `from_ref` (reference → frame), sampled on a 32 × 32 grid.
fn overlap_fraction(from_ref: &Transform, w: usize, h: usize) -> f64 {
    const N: usize = 32;
    let (wf, hf) = (w as f64, h as f64);
    let mut inside = 0usize;
    for j in 0..N {
        for i in 0..N {
            let (x, y) = ((i as f64 + 0.5) * wf / N as f64, (j as f64 + 0.5) * hf / N as f64);
            let (fx, fy) = from_ref.apply(x, y);
            if fx >= 0.0 && fy >= 0.0 && fx < wf && fy < hf {
                inside += 1;
            }
        }
    }
    inside as f64 / (N * N) as f64
}

fn read_frame(path: &Path) -> Result<(Image, FrameMeta)> {
    let f = astro_io::read(path).map_err(|e| PipelineError::Read(path.display().to_string(), e))?;
    let meta = f.meta();
    Ok((f.image, meta))
}

fn write_cache(path: &Path, img: &Image) -> Result<()> {
    astro_stack::source::write_cache(path, img).map_err(|e| io_err(path, e))
}

fn read_cache(path: &Path) -> Result<Image> {
    astro_stack::source::read_cache(path).map_err(|e| io_err(path, e))
}

fn par_limit(plan: &StackPlan, frame_bytes: usize) -> usize {
    if plan.max_parallel > 0 {
        return plan.max_parallel;
    }
    // ~8 frame-sized buffers per frame in flight (decode, calibrate, debayer ×3, resample ×3).
    let budget = 4usize << 30;
    (budget / (frame_bytes.max(1) * 8)).clamp(1, rayon::current_num_threads().max(1))
}

/// Run `f` over `items` with at most `limit` in flight, preserving the order of results.
fn bounded<T: Sync, R: Send>(items: &[T], limit: usize, f: impl Fn(usize, &T) -> R + Sync) -> Vec<R> {
    let limit = limit.max(1);
    let mut out = Vec::with_capacity(items.len());
    for (ci, chunk) in items.chunks(limit).enumerate() {
        let mut part: Vec<R> = chunk.par_iter().enumerate().map(|(i, it)| f(ci * limit + i, it)).collect();
        out.append(&mut part);
    }
    out
}

/// Combine frames into a master. `prepare` adjusts each frame before caching (e.g. flats − bias).
fn build_master(
    kind: FrameKind,
    paths: &[PathBuf],
    plan: &StackPlan,
    ctx: &Ctx<'_>,
    limit: usize,
    prepare: &(dyn Fn(&mut Image) + Sync),
    span: (f64, f64),
) -> Result<(Image, FrameMeta)> {
    let dir = plan.cache_dir.join(format!("master_{}", kind.imagetyp().to_lowercase()));
    std::fs::create_dir_all(&dir).map_err(|e| io_err(&dir, e))?;
    let done = AtomicUsize::new(0);
    let first_meta: Mutex<Option<FrameMeta>> = Mutex::new(None);
    let label = kind.imagetyp().to_lowercase();
    let results = bounded(paths, limit, |i, p| -> Result<(PathBuf, FrameStats)> {
        ctx.check()?;
        let (mut img, meta) = read_frame(p)?;
        if img.channels() != 1 {
            return Err(PipelineError::Invalid(format!("{} is not a single-channel raw frame", p.display())));
        }
        prepare(&mut img);
        let stats = FrameStats::compute(&img);
        let cp = dir.join(format!("{i:05}.f32"));
        write_cache(&cp, &img)?;
        first_meta.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert(meta);
        let d = done.fetch_add(1, Ordering::Relaxed) + 1;
        let f = span.0 + (span.1 - span.0) * 0.8 * d as f64 / paths.len() as f64;
        ctx.report(Stage::Masters, f, format!("{label} {d}/{}", paths.len()));
        Ok((cp, stats))
    });
    let (cache, stats): (Vec<PathBuf>, Vec<FrameStats>) =
        results.into_iter().collect::<Result<Vec<_>>>()?.into_iter().unzip();
    let (normalization, rejection) = astro_calib::master_settings(kind, cache.len());
    let opts = IntegrationOptions {
        normalization,
        rejection,
        weighting: astro_stack::Weighting::Equal,
        reference: 0,
        ..plan.integration.clone()
    };
    let src = CacheSource::open(&cache)?;
    let res = astro_stack::integrate(&src, &stats, &opts, None, &|_| {}, ctx.cancel)?;
    drop(src);
    if !plan.keep_cache {
        let _ = std::fs::remove_dir_all(&dir);
    }
    let mut meta = first_meta.into_inner().unwrap_or_else(|e| e.into_inner()).unwrap_or_default();
    meta.kind = Some(kind);
    meta.stack_count = Some(cache.len() as u32);
    Ok((res.image, meta))
}

fn save_master(img: &Image, meta: &FrameMeta, kind: FrameKind, dir: &Path, n: usize) -> Result<BuiltMaster> {
    std::fs::create_dir_all(dir).map_err(|e| io_err(dir, e))?;
    let stamp = jiff::Timestamp::now().strftime("%Y%m%dT%H%M%S").to_string();
    let mut name = format!("master_{}", kind.imagetyp().to_lowercase());
    if let Some(iso) = meta.iso {
        name.push_str(&format!("_ISO{iso}"));
    }
    if let Some(e) = meta.exposure_s.filter(|_| matches!(kind, FrameKind::Dark | FrameKind::DarkFlat)) {
        name.push_str(&format!("_{e}s"));
    }
    let path = dir.join(format!("{name}_{stamp}.xisf"));
    let mut h = Header::new();
    meta.write_to(&mut h);
    h.set("IMAGETYP", format!("MASTER {}", kind.imagetyp()).as_str(), Some("Master calibration frame"));
    h.set("NCOMBINE", n as i64, Some("Frames combined"));
    h.add_history(&format!("astro-app {} master from {n} frames", env!("CARGO_PKG_VERSION")));
    let opts = WriteOptions { format: SampleFormat::F32, compression: Compression::Lz4 };
    astro_io::write(&path, img, &h, &opts).map_err(|e| io_err(&path, e))?;
    Ok(BuiltMaster { kind, path, iso: meta.iso, exposure_s: meta.exposure_s, temp_c: meta.sensor_temp_c, n_frames: n })
}

/// Median and MAD-σ of a set of values.
fn med_sigma(v: &[f64]) -> (f64, f64) {
    let mut a: Vec<f32> = v.iter().map(|x| *x as f32).collect();
    if a.is_empty() {
        return (0.0, 0.0);
    }
    let m = median_in_place(&mut a);
    let mut d: Vec<f32> = a.iter().map(|x| (x - m).abs()).collect();
    (f64::from(m), f64::from(median_in_place(&mut d)) * astro_core::stats::MAD_TO_SIGMA)
}

/// Apply grading thresholds; returns a rejection reason per frame (`None` = keep).
pub fn grade(qualities: &[Option<FrameQuality>], g: &Grading) -> Vec<Option<String>> {
    let good: Vec<&FrameQuality> = qualities.iter().flatten().collect();
    let (stars_med, _) = med_sigma(&good.iter().map(|q| q.stars as f64).collect::<Vec<_>>());
    let (fwhm_med, fwhm_sd) = med_sigma(&good.iter().map(|q| q.fwhm).collect::<Vec<_>>());
    let (bg_med, bg_sd) = med_sigma(&good.iter().map(|q| q.background).collect::<Vec<_>>());
    let (ecc_med, ecc_sd) = med_sigma(&good.iter().map(|q| q.eccentricity).collect::<Vec<_>>());
    qualities
        .iter()
        .map(|q| {
            let q = q.as_ref()?;
            if (q.stars as f64) < g.min_stars_fraction * stars_med {
                return Some(format!("{} stars (session median {stars_med:.0})", q.stars));
            }
            // Floors on σ stop tiny natural spreads from rejecting good frames.
            if let Some(k) = g.max_fwhm_sigma
                && q.fwhm > fwhm_med + k * fwhm_sd.max(0.05 * fwhm_med)
            {
                return Some(format!("FWHM {:.2} px (session median {fwhm_med:.2})", q.fwhm));
            }
            if let Some(e) = g.max_eccentricity
                && q.eccentricity > e.max(ecc_med + (3.0 * ecc_sd).max(0.08))
            {
                return Some(format!("eccentricity {:.2} (session median {ecc_med:.2})", q.eccentricity));
            }
            if let Some(k) = g.max_background_sigma
                && q.background > bg_med + k * bg_sd.max(0.02 * bg_med.abs())
            {
                return Some("background too bright".into());
            }
            None
        })
        .collect()
}

struct Calibrated {
    cache: PathBuf,
    stars: Vec<Star>,
    quality: FrameQuality,
    report: CalibrationReport,
    meta: FrameMeta,
    dims: (usize, usize, usize),
}

/// Run a plan end to end.
pub fn run(plan: &StackPlan, progress: &(dyn Fn(Progress) + Sync), cancel: &AtomicBool) -> Result<StackResult> {
    let started = Instant::now();
    let ctx = Ctx { progress, cancel };
    if plan.lights.is_empty() {
        return Err(PipelineError::Invalid("no light frames".into()));
    }
    std::fs::create_dir_all(&plan.cache_dir).map_err(|e| io_err(&plan.cache_dir, e))?;
    let masters_dir =
        plan.masters_dir.clone().unwrap_or_else(|| plan.output.parent().unwrap_or(Path::new(".")).join("masters"));

    // Probe the first light for geometry and the camera black level.
    ctx.report(Stage::Masters, 0.0, "reading first light");
    let (probe, probe_meta) = read_frame(&plan.lights[0])?;
    let cfa: Option<CfaPattern> = if probe.channels() == 1 { probe_meta.cfa } else { None };
    let pedestal = probe_meta.black_level_adu.map_or(0.0, |b| (b / f64::from(astro_core::U16_SCALE)) as f32);
    let limit = par_limit(plan, probe.data().len() * 4);
    drop(probe);

    // ---- Masters ----
    let mut built = Vec::new();
    let mut get_master = |kind: FrameKind,
                          given: &Option<PathBuf>,
                          frames: &[PathBuf],
                          prepare: &(dyn Fn(&mut Image) + Sync),
                          at: f64|
     -> Result<Option<Image>> {
        if let Some(p) = given {
            return Ok(Some(read_frame(p)?.0));
        }
        if frames.is_empty() {
            return Ok(None);
        }
        ctx.report(Stage::Masters, at, format!("master {}", kind.imagetyp().to_lowercase()));
        let end = match kind {
            FrameKind::Bias => 0.2,
            FrameKind::DarkFlat => 0.35,
            FrameKind::Dark => 0.65,
            _ => 1.0,
        };
        let (img, meta) = build_master(kind, frames, plan, &ctx, limit, prepare, (at, end))?;
        built.push(save_master(&img, &meta, kind, &masters_dir, frames.len())?);
        Ok(Some(img))
    };
    let bias = get_master(FrameKind::Bias, &plan.master_bias, &plan.bias, &|_| {}, 0.0)?;
    let darkflat = get_master(FrameKind::DarkFlat, &plan.master_darkflat, &plan.darkflats, &|_| {}, 0.2)?;
    let dark = get_master(FrameKind::Dark, &plan.master_dark, &plan.darks, &|_| {}, 0.35)?;
    let flat_offset: Option<&Image> = darkflat.as_ref().or(bias.as_ref());
    let prepare_flat = |img: &mut Image| match flat_offset {
        Some(o) if o.width() == img.width() && o.height() == img.height() => {
            img.data_mut().par_iter_mut().zip(o.data().par_iter()).for_each(|(v, b)| *v -= b);
        }
        _ => img.data_mut().par_iter_mut().for_each(|v| *v -= pedestal),
    };
    let flat = get_master(FrameKind::Flat, &plan.master_flat, &plan.flats, &prepare_flat, 0.65)?;
    ctx.check()?;

    let mut defects = DefectMap::default();
    if let Some(cos) = &plan.calibration.cosmetic {
        if let Some(d) = &dark {
            defects.merge(&astro_calib::cosmetic::hot_from_dark(d, cfa, cos.hot_sigma));
        }
        if let Some(f) = &flat {
            defects.merge(&astro_calib::cosmetic::cold_from_flat(f, cfa, cos.cold_fraction));
        }
    }
    let masters = Masters {
        bias: bias.as_ref(),
        dark: dark.as_ref(),
        flat: flat.as_ref(),
        defects: (!defects.is_empty()).then_some(&defects),
    };
    let mut cal_opts = plan.calibration.clone();
    if bias.is_none() && dark.is_none() && cal_opts.pedestal == 0.0 {
        cal_opts.pedestal = pedestal;
    }
    if bias.is_none() {
        cal_opts.dark_optimize = false;
    }

    // ---- Calibrate + measure each light ----
    let cal_dir = plan.cache_dir.join("calibrated");
    std::fs::create_dir_all(&cal_dir).map_err(|e| io_err(&cal_dir, e))?;
    let n = plan.lights.len();
    let done = AtomicUsize::new(0);
    let calibrated: Vec<Result<Option<Calibrated>, String>> = bounded(&plan.lights, limit, |i, path| {
        if plan.excluded.contains(&i) {
            return Ok(None);
        }
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        let (mut img, meta) = read_frame(path).map_err(|e| e.to_string())?;
        let mono = img.channels() == 1;
        let report =
            if mono { astro_calib::calibrate(&mut img, cfa, &masters, &cal_opts)? } else { Default::default() };
        let det = astro_stars::detect(&img, if mono { cfa } else { None }, &plan.detection);
        let cache = cal_dir.join(format!("{i:05}.f32"));
        write_cache(&cache, &img).map_err(|e| e.to_string())?;
        let d = done.fetch_add(1, Ordering::Relaxed) + 1;
        ctx.report(Stage::Calibrate, d as f64 / n as f64, format!("calibrated {d}/{n}"));
        Ok(Some(Calibrated {
            cache,
            stars: det.stars,
            quality: det.quality,
            report,
            meta,
            dims: (img.width(), img.height(), img.channels()),
        }))
    });
    ctx.check()?;

    let mut outcomes: Vec<FrameOutcome> = plan
        .lights
        .iter()
        .map(|p| FrameOutcome {
            path: p.clone(),
            quality: None,
            calibration: None,
            registration: None,
            accepted: false,
            reason: None,
            weight: 0.0,
            exposure_s: None,
        })
        .collect();
    let mut cals: Vec<Option<Calibrated>> = Vec::with_capacity(n);
    for (i, r) in calibrated.into_iter().enumerate() {
        match r {
            Ok(Some(c)) => {
                outcomes[i].quality = Some(c.quality.clone());
                outcomes[i].calibration = Some(c.report.clone());
                outcomes[i].exposure_s = c.meta.exposure_s;
                cals.push(Some(c));
            }
            Ok(None) => {
                outcomes[i].reason = Some("excluded".into());
                cals.push(None);
            }
            Err(e) => {
                outcomes[i].reason = Some(format!("failed: {e}"));
                cals.push(None);
            }
        }
    }
    let dims = cals
        .iter()
        .flatten()
        .map(|c| c.dims)
        .next()
        .ok_or_else(|| PipelineError::Invalid("no light could be read".into()))?;
    for (i, c) in cals.iter_mut().enumerate() {
        if c.as_ref().is_some_and(|c| c.dims != dims) {
            outcomes[i].reason = Some(format!("size differs from the first light ({}×{})", dims.0, dims.1));
            *c = None;
        }
    }

    // ---- Grade ----
    ctx.report(Stage::Grade, 0.0, "grading");
    let q: Vec<Option<FrameQuality>> = cals.iter().map(|c| c.as_ref().map(|c| c.quality.clone())).collect();
    for (i, reason) in grade(&q, &plan.grading).into_iter().enumerate() {
        if let Some(r) = reason {
            outcomes[i].reason = Some(r);
            cals[i] = None;
        }
    }
    let reference = match plan.reference {
        Some(r) if cals.get(r).is_some_and(|c| c.is_some()) => r,
        Some(r) => return Err(PipelineError::Invalid(format!("reference light {r} was rejected or excluded"))),
        None => (0..n)
            .filter(|&i| cals[i].is_some())
            .max_by(|&a, &b| {
                let s = |i: usize| cals[i].as_ref().map_or(0.0, |c| c.quality.score);
                s(a).total_cmp(&s(b))
            })
            .ok_or_else(|| PipelineError::Invalid("every light was rejected".into()))?,
    };

    // ---- Register ----
    let ref_stars = cals[reference].as_ref().expect("reference kept").stars.clone();
    let regs: Vec<Option<std::result::Result<astro_register::Registration, String>>> = (0..n)
        .into_par_iter()
        .map(|i| {
            let c = cals[i].as_ref()?;
            if i == reference {
                return Some(Ok(astro_register::Registration {
                    to_ref: Transform::IDENTITY,
                    from_ref: Transform::IDENTITY,
                    inliers: c.stars.len(),
                    rms_px: 0.0,
                    pairs: Vec::new(),
                }));
            }
            Some(astro_register::register(&ref_stars, &c.stars, &plan.registration).map_err(|e| e.to_string()))
        })
        .collect();
    let (w, h, _) = dims;
    let mut accepted: Vec<usize> = Vec::new();
    let mut transforms: Vec<Option<astro_register::Registration>> = vec![None; n];
    for (i, r) in regs.into_iter().enumerate() {
        match r {
            Some(Ok(reg)) => {
                let frame_stars = &cals[i].as_ref().expect("registered").stars;
                let transparency = if i == reference {
                    Some(1.0)
                } else {
                    let ratios: Vec<f64> = reg
                        .pairs
                        .iter()
                        .filter_map(|&(r, f)| {
                            let (a, b) = (ref_stars.get(r)?, frame_stars.get(f)?);
                            (a.flux > 0.0 && b.flux > 0.0 && !a.saturated && !b.saturated).then(|| b.flux / a.flux)
                        })
                        .collect();
                    (ratios.len() >= 5).then(|| med_sigma(&ratios).0)
                };
                let overlap = overlap_fraction(&reg.from_ref, w, h);
                if let Some(min) = plan.grading.min_overlap_fraction
                    && overlap < min
                {
                    outcomes[i].reason = Some(format!(
                        "different framing: only {:.0}% of the reference frame is covered (camera moved or re-aimed)",
                        overlap * 100.0
                    ));
                    continue;
                }
                outcomes[i].registration = Some(RegistrationOutcome {
                    inliers: reg.inliers,
                    rms_px: reg.rms_px,
                    transparency,
                    transform: reg.to_ref,
                    summary: reg.to_ref.describe_at(w as f64 / 2.0, h as f64 / 2.0),
                });
                transforms[i] = Some(reg);
                accepted.push(i);
            }
            Some(Err(e)) => outcomes[i].reason = Some(format!("registration failed: {e}")),
            None => {}
        }
    }
    if let Some(frac) = plan.grading.min_transparency_fraction {
        let tr: Vec<Option<f64>> =
            outcomes.iter().map(|o| o.registration.as_ref().and_then(|r| r.transparency)).collect();
        let t = |i: usize| tr[i];
        let values: Vec<f64> = accepted.iter().filter_map(|&i| t(i)).collect();
        let (median, _) = med_sigma(&values);
        if values.len() >= 3 && median > 0.0 {
            accepted.retain(|&i| match t(i) {
                Some(v) if i != reference && v < frac * median => {
                    outcomes[i].reason =
                        Some(format!("transparency {:.0}% of the session median (clouds?)", 100.0 * v / median));
                    false
                }
                _ => true,
            });
        }
    }
    if accepted.is_empty() {
        return Err(PipelineError::Invalid("no frame could be registered".into()));
    }

    let reg_dir = plan.cache_dir.join("registered");
    std::fs::create_dir_all(&reg_dir).map_err(|e| io_err(&reg_dir, e))?;
    let done = AtomicUsize::new(0);
    let total = accepted.len();
    let reg_results: Vec<Result<(PathBuf, FrameStats)>> = bounded(&accepted, limit, |_, &i| {
        ctx.check()?;
        let c = cals[i].as_ref().expect("accepted");
        let img = read_cache(&c.cache)?;
        let img = match cfa {
            Some(p) if img.channels() == 1 => astro_calib::debayer(&img, p, plan.debayer),
            _ => img,
        };
        let reg = transforms[i].as_ref().expect("registered");
        // Measure before resampling: interpolation smooths pixel noise, which would make every
        // frame look less noisy than the (unresampled) reference and skew weights and scaling.
        let stats = FrameStats::compute(&img);
        let out =
            if i == reference { img } else { astro_register::resample(&img, &reg.from_ref, w, h, plan.interpolation) };
        let path = reg_dir.join(format!("{i:05}.f32"));
        write_cache(&path, &out)?;
        let d = done.fetch_add(1, Ordering::Relaxed) + 1;
        ctx.report(Stage::Register, d as f64 / total as f64, format!("registered {d}/{total}"));
        Ok((path, stats))
    });
    let (reg_paths, reg_stats): (Vec<PathBuf>, Vec<FrameStats>) =
        reg_results.into_iter().collect::<Result<Vec<_>>>()?.into_iter().unzip();
    ctx.check()?;

    // ---- Integrate ----
    let rejection = plan.rejection.unwrap_or_else(|| Rejection::auto(accepted.len()));
    let ref_pos = accepted.iter().position(|&i| i == reference).unwrap_or(0);
    let iopts = IntegrationOptions { rejection, reference: ref_pos, ..plan.integration.clone() };
    let src = CacheSource::open(&reg_paths)?;
    let integ = astro_stack::integrate(
        &src,
        &reg_stats,
        &iopts,
        None,
        &|f| ctx.report(Stage::Integrate, f, "integrating"),
        cancel,
    )?;
    drop(src);
    for (k, &i) in accepted.iter().enumerate() {
        outcomes[i].accepted = true;
        outcomes[i].weight = integ.weights[k];
    }

    // ---- Drizzle (optional) ----
    let mut image = integ.image.clone();
    if let Some(dopt) = plan.drizzle {
        let channels = image.channels();
        let mut dz = astro_stack::Drizzle::new(w, h, channels, dopt);
        // Samples far from the regular stack (satellites, hot pixels) are dropped.
        let (klo, khi) = match rejection {
            Rejection::Sigma { low, high }
            | Rejection::Winsorized { low, high }
            | Rejection::LinearFit { low, high } => (low, high),
            _ => (3.0, 3.0),
        };
        for (k, &i) in accepted.iter().enumerate() {
            ctx.check()?;
            let c = cals[i].as_ref().expect("accepted");
            let frame = read_cache(&c.cache)?;
            let reg = transforms[i].as_ref().expect("registered");
            let norm: Vec<(f64, f64)> = integ.normalization[k].clone();
            // A single raw sample is noisier than a debayered (interpolated) pixel: widen the band.
            let widen = if cfa.is_some() { 3.0 } else { 2.0 };
            let noise: Vec<f32> =
                (0..channels).map(|ch| (reg_stats[k].noise[ch] * norm[ch].0.abs()) as f32 * widen).collect();
            let ref_img = &integ.image;
            let reject = move |ch: usize, u: f64, v: f64, val: f32| -> bool {
                let r = bilinear(ref_img, ch, u, v);
                r.is_finite() && (val < r - klo * noise[ch] || val > r + khi * noise[ch])
            };
            dz.add(&astro_stack::drizzle::DrizzleInput {
                image: &frame,
                cfa: if frame.channels() == 1 { cfa } else { None },
                to_ref: &reg.to_ref,
                from_ref: &reg.from_ref,
                normalization: &norm,
                weight: integ.weights[k],
                reject: Some(&reject),
            });
            ctx.report(Stage::Drizzle, (k + 1) as f64 / total as f64, format!("drizzled {}/{total}", k + 1));
        }
        image = dz.finish().0;
    }

    // ---- Write ----
    ctx.report(Stage::Write, 0.0, "writing");
    let ref_meta = cals[reference].as_ref().map(|c| c.meta.clone()).unwrap_or_default();
    let total_exposure_s: f64 = accepted.iter().filter_map(|&i| outcomes[i].exposure_s).sum();
    let mut meta = ref_meta;
    meta.kind = Some(FrameKind::Light);
    meta.stack_count = Some(accepted.len() as u32);
    meta.live_time_s = Some(total_exposure_s);
    meta.cfa = None;
    meta.black_level_adu = None;
    meta.white_level_adu = None;
    let mut header = Header::new();
    meta.write_to(&mut header);
    header.add_history(&format!(
        "astro-app {}: {} of {} lights, reference {}, rejection {:?}{}",
        env!("CARGO_PKG_VERSION"),
        accepted.len(),
        n,
        plan.lights[reference].file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default(),
        rejection,
        plan.drizzle.map_or(String::new(), |d| format!(", drizzle x{} pixfrac {}", d.scale, d.pixfrac)),
    ));
    if let Some(parent) = plan.output.parent() {
        std::fs::create_dir_all(parent).map_err(|e| io_err(parent, e))?;
    }
    let wopts = WriteOptions { format: SampleFormat::F32, compression: Compression::Lz4 };
    astro_io::write(&plan.output, &image, &header, &wopts).map_err(|e| io_err(&plan.output, e))?;

    let quality = astro_stars::detect(&image, None, &plan.detection).quality;
    let result = StackResult {
        output: plan.output.clone(),
        width: image.width(),
        height: image.height(),
        channels: image.channels(),
        reference,
        frames: outcomes,
        integrated: accepted.len(),
        total_exposure_s,
        rejected_low: integ.rejected_low,
        rejected_high: integ.rejected_high,
        rejection,
        masters: built,
        drizzle: plan.drizzle,
        seconds: started.elapsed().as_secs_f64(),
        quality,
    };
    let sidecar = plan.output.with_extension("json");
    let doc = serde_json::json!({ "plan": plan, "result": result });
    std::fs::write(&sidecar, serde_json::to_vec_pretty(&doc).expect("serializable"))
        .map_err(|e| io_err(&sidecar, e))?;
    if !plan.keep_cache {
        let _ = std::fs::remove_dir_all(&plan.cache_dir);
    }
    ctx.report(Stage::Write, 1.0, "done");
    Ok(result)
}

fn bilinear(img: &Image, c: usize, x: f64, y: f64) -> f32 {
    let (w, h) = (img.width(), img.height());
    if x < 0.0 || y < 0.0 || x > (w - 1) as f64 || y > (h - 1) as f64 {
        return f32::NAN;
    }
    let (x0, y0) = (x.floor() as usize, y.floor() as usize);
    let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
    let (fx, fy) = ((x - x0 as f64) as f32, (y - y0 as f64) as f32);
    let p = img.plane(c);
    let a = p[y0 * w + x0] * (1.0 - fx) + p[y0 * w + x1] * fx;
    let b = p[y1 * w + x0] * (1.0 - fx) + p[y1 * w + x1] * fx;
    a * (1.0 - fy) + b * fy
}

#[cfg(test)]
mod tests;
