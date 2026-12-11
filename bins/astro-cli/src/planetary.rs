//! `astro planetary stack` (lucky imaging of a SER video or a folder of frames) and
//! `astro sim ser` (a synthetic planetary video).

use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use anyhow::{Context, Result};
use astro_core::CfaPattern;
use astro_planetary::align::{ApOptions, SceneMode};
use astro_planetary::sim::SimParams;
use astro_planetary::{Keep, PlanetaryOptions, Rejection, WaveletParams};
use clap::{Args, Subcommand, ValueEnum};

#[derive(Subcommand)]
pub enum PlanetaryCommand {
    /// Rank, align (global + multi-point) and stack the best frames; write a 32-bit stack and
    /// an optional wavelet-sharpened preview.
    Stack(StackArgs),
}

#[derive(Clone, Copy, ValueEnum)]
enum ModeArg {
    Auto,
    Planet,
    Surface,
}

#[derive(Args)]
pub struct StackArgs {
    /// A .ser video or a folder of FITS/XISF/TIFF/PNG frames.
    input: PathBuf,
    /// Stacked image (.fits or .xisf); `<input>_stack.fits` when omitted.
    #[arg(short, long)]
    output: Option<PathBuf>,
    /// Frames to keep: a percentage ("25%") or a count ("300").
    #[arg(long, default_value = "25%")]
    keep: String,
    /// Alignment point size in pixels (0 = global alignment only).
    #[arg(long, default_value_t = 64)]
    ap_size: usize,
    /// Wavelet gains per layer, finest first (1 = unchanged), for the preview.
    #[arg(long, default_value = "1.8,1.4,1.1,1,1,1")]
    sharpen: String,
    /// Wavelet denoise thresholds per layer in noise σ.
    #[arg(long, default_value = "1,0.5,0")]
    denoise: String,
    /// Sharpened preview (.png, .tif or .jpg).
    #[arg(long)]
    preview: Option<PathBuf>,
    /// Disc on dark sky (planet) or full-frame surface (Moon, Sun).
    #[arg(long, value_enum, default_value = "auto")]
    mode: ModeArg,
    /// Choose the best frames separately for each alignment point.
    #[arg(long)]
    local: bool,
    /// κ for sigma clipping (0 = plain mean).
    #[arg(long, default_value_t = 2.5)]
    kappa: f32,
    /// Bayer pattern when the source does not record one (RGGB, …).
    #[arg(long)]
    cfa: Option<String>,
    /// Stack a mosaic as mono luminance instead of debayering.
    #[arg(long)]
    no_debayer: bool,
    /// Use frames from this index…
    #[arg(long, default_value_t = 0)]
    first: usize,
    /// …up to this one (exclusive; 0 = to the end).
    #[arg(long, default_value_t = 0)]
    last: usize,
    /// Print the report as JSON.
    #[arg(long)]
    json: bool,
}

fn parse_list(s: &str) -> Result<Vec<f32>> {
    s.split(',').map(|t| t.trim().parse::<f32>().with_context(|| format!("invalid number {t:?} in {s:?}"))).collect()
}

pub fn run(c: PlanetaryCommand) -> Result<()> {
    match c {
        PlanetaryCommand::Stack(a) => stack(a),
    }
}

fn stack(a: StackArgs) -> Result<()> {
    let cfa = match &a.cfa {
        Some(s) => Some(CfaPattern::parse(s).with_context(|| format!("unknown Bayer pattern {s:?}"))?),
        None => None,
    };
    let opts = PlanetaryOptions {
        input: a.input.clone(),
        output: a.output.clone().unwrap_or_default(),
        preview: a.preview.clone(),
        keep: Keep::parse(&a.keep)?,
        mode: match a.mode {
            ModeArg::Auto => SceneMode::Auto,
            ModeArg::Planet => SceneMode::Planet,
            ModeArg::Surface => SceneMode::Surface,
        },
        ap: ApOptions { size: a.ap_size, ..Default::default() },
        local_selection: a.local,
        rejection: if a.kappa > 0.0 { Rejection::Sigma { kappa: a.kappa } } else { Rejection::None },
        sharpen: WaveletParams { gains: WaveletParams::parse_gains(&a.sharpen)?, denoise: parse_list(&a.denoise)? },
        debayer: !a.no_debayer,
        cfa,
        first: a.first,
        last: a.last,
        ..Default::default()
    };
    let cancel = AtomicBool::new(false);
    let mut last_stage = None;
    let report = astro_planetary::run(
        &opts,
        |p| {
            if last_stage != Some(p.stage) {
                if last_stage.is_some() {
                    eprintln!();
                }
                last_stage = Some(p.stage);
            }
            eprint!("\r{:?}: {}        ", p.stage, p.message);
            let _ = std::io::stderr().flush();
        },
        &cancel,
    )?;
    eprintln!();
    if a.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!(
            "{} → {} ({}×{}×{}, {:?})",
            report.input.display(),
            report.output.display(),
            report.width,
            report.height,
            report.channels,
            report.mode
        );
        println!(
            "stacked {} of {} frames (best #{}, {} unaligned), {} alignment points ({:.0}% trusted), {:.1}% clipped, {:.1} s",
            report.frames_stacked,
            report.frames_analysed,
            report.best_frame,
            report.frames_unaligned,
            report.alignment_points.len(),
            report.ap_valid_fraction * 100.0,
            report.rejected_fraction * 100.0,
            report.elapsed_s
        );
        if let Some(p) = &report.preview {
            println!("preview: {}", p.display());
        }
    }
    Ok(())
}

#[derive(Args)]
pub struct SimSerArgs {
    /// Output .ser file.
    output: PathBuf,
    #[arg(long, default_value_t = 300)]
    frames: usize,
    #[arg(long, default_value_t = 320)]
    width: usize,
    #[arg(long, default_value_t = 240)]
    height: usize,
    /// Planet radius in pixels.
    #[arg(long, default_value_t = 80.0)]
    radius: f32,
    /// 8 or 16 (12-bit data).
    #[arg(long, default_value_t = 8)]
    bits: u32,
    /// Bayer pattern for a colour camera (default mono).
    #[arg(long)]
    cfa: Option<String>,
    /// RMS frame-to-frame jitter in pixels.
    #[arg(long, default_value_t = 3.0)]
    tilt: f32,
    /// Local warp amplitude in pixels.
    #[arg(long, default_value_t = 1.0)]
    warp: f32,
    /// Seeing blur σ range in pixels, "min,max".
    #[arg(long, default_value = "0.6,3.0")]
    blur: String,
    /// Electrons at the brightest point.
    #[arg(long, default_value_t = 2000.0)]
    signal: f32,
    #[arg(long, default_value_t = 1)]
    seed: u64,
}

pub fn sim_ser(a: SimSerArgs) -> Result<()> {
    let blur = parse_list(&a.blur)?;
    let [blur_min, blur_max] = blur[..] else { anyhow::bail!("--blur takes min,max") };
    let cfa = match &a.cfa {
        Some(s) => Some(CfaPattern::parse(s).with_context(|| format!("unknown Bayer pattern {s:?}"))?),
        None => None,
    };
    let p = SimParams {
        width: a.width,
        height: a.height,
        frames: a.frames,
        radius: a.radius,
        bit_depth: a.bits,
        cfa,
        seed: a.seed,
        tilt_sigma: a.tilt,
        warp: a.warp,
        blur_min,
        blur_max,
        peak_electrons: a.signal,
        ..Default::default()
    };
    let cancel = AtomicBool::new(false);
    astro_planetary::sim::write_ser(
        &a.output,
        &p,
        |d, t| {
            eprint!("\r{d}/{t} frames");
            let _ = std::io::stderr().flush();
        },
        &cancel,
    )?;
    eprintln!();
    println!("wrote {}", a.output.display());
    Ok(())
}
