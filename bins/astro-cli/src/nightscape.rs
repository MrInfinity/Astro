//! `astro nightscape stack` and `astro sim nightscape`.

use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use anyhow::{Result, bail};
use astro_nightscape::sim::SceneParams;
use astro_nightscape::{ForegroundCombine, MaskSource, NightscapeOptions, NightscapeReport, Rejection};
use clap::{Args, Subcommand, ValueEnum};

#[derive(Subcommand)]
pub enum NightscapeCommand {
    /// Stack a nightscape: registered sky + unregistered foreground, blended through a mask.
    Stack(StackArgs),
}

#[derive(Clone, Copy, ValueEnum)]
pub enum FgArg {
    Mean,
    Median,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum RejectArg {
    Auto,
    None,
    Sigma,
    Winsorized,
    Linear,
    Percentile,
}

fn rejection(a: RejectArg) -> Option<Rejection> {
    use Rejection as R;
    match a {
        RejectArg::Auto => None,
        RejectArg::None => Some(R::None),
        RejectArg::Sigma => Some(R::Sigma { low: 3.0, high: 3.0 }),
        RejectArg::Winsorized => Some(R::Winsorized { low: 3.0, high: 3.0 }),
        RejectArg::Linear => Some(R::LinearFit { low: 5.0, high: 2.5 }),
        RejectArg::Percentile => Some(R::Percentile { low: 0.2, high: 0.1 }),
    }
}

#[derive(Args)]
pub struct StackArgs {
    /// Light frames or a folder of them.
    #[arg(required = true)]
    lights: Vec<PathBuf>,
    /// Output (.xisf or .fits), 32-bit float.
    #[arg(short, long)]
    output: PathBuf,
    /// Dark frames folder (or a master dark file).
    #[arg(long)]
    darks: Option<PathBuf>,
    #[arg(long)]
    flats: Option<PathBuf>,
    #[arg(long)]
    bias: Option<PathBuf>,
    /// `auto`, a horizon .json, or a mask image (white = sky).
    #[arg(long, default_value = "auto")]
    mask: String,
    /// Width of the sky/foreground transition in pixels.
    #[arg(long, default_value_t = 40.0)]
    feather: f64,
    /// A separate (blue hour) foreground exposure that replaces the stacked foreground.
    #[arg(long)]
    foreground: Option<PathBuf>,
    /// How the foreground frames are combined.
    #[arg(long, value_enum, default_value_t = FgArg::Mean)]
    foreground_combine: FgArg,
    #[arg(long, value_enum, default_value_t = RejectArg::Auto)]
    rejection: RejectArg,
    /// Reference light index (its composition group is stacked).
    #[arg(long)]
    reference: Option<usize>,
    /// Refuse to stack when the largest composition group has fewer frames than this.
    #[arg(long, default_value_t = 3)]
    min_group: usize,
    /// Also write the sky and foreground stacks.
    #[arg(long)]
    layers: bool,
    /// Mask output file (default <output>_mask.<ext>).
    #[arg(long)]
    mask_output: Option<PathBuf>,
    /// Keep the cache folder.
    #[arg(long)]
    keep_cache: bool,
    /// Print the report as JSON.
    #[arg(long)]
    json: bool,
}

pub fn run(c: NightscapeCommand) -> Result<()> {
    let NightscapeCommand::Stack(a) = c;
    let opts = NightscapeOptions {
        lights: a.lights,
        darks: a.darks.into_iter().collect(),
        flats: a.flats.into_iter().collect(),
        bias: a.bias.into_iter().collect(),
        mask: MaskSource::parse(&a.mask),
        feather_px: a.feather,
        foreground: match a.foreground_combine {
            FgArg::Mean => ForegroundCombine::Mean,
            FgArg::Median => ForegroundCombine::Median,
        },
        foreground_frame: a.foreground,
        sky_rejection: rejection(a.rejection),
        foreground_rejection: rejection(a.rejection),
        reference: a.reference,
        min_group_frames: a.min_group,
        output: a.output,
        mask_output: a.mask_output,
        write_layers: a.layers,
        keep_cache: a.keep_cache,
        ..Default::default()
    };
    let mut last = String::new();
    let report = astro_nightscape::run(
        &opts,
        |p| {
            let line = format!("{:>5.1}%  {}", p.fraction * 100.0, p.message);
            if line != last {
                eprint!("\r{line:<70}");
                let _ = std::io::stderr().flush();
                last = line;
            }
        },
        &AtomicBool::new(false),
    );
    eprintln!();
    let report = report?;
    if a.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        summary(&report);
    }
    Ok(())
}

fn summary(r: &NightscapeReport) {
    println!("{}  {}×{}×{}  ({:.1} s)", r.output.display(), r.width, r.height, r.channels, r.seconds);
    println!("  mask: {}  (sky {:.0}% of the frame)", r.mask_output.display(), 100.0 * r.sky_fraction);
    let groups: Vec<String> = r.groups.iter().map(|g| format!("{g:?}")).collect();
    println!("  composition groups: {}  → stacking group {}", groups.join(" "), r.group);
    println!(
        "  sky: {} frames, {:.1} min, rejection {:?}; foreground: {} frame(s)",
        r.sky_frames,
        r.total_exposure_s / 60.0,
        r.sky_rejection,
        r.foreground_frames
    );
    println!(
        "  stars: reference FWHM {:.2} px ecc {:.2} ({} stars) → stack FWHM {:.2} px ecc {:.2} ({} stars)",
        r.reference_quality.fwhm_px,
        r.reference_quality.eccentricity,
        r.reference_quality.stars,
        r.result_quality.fwhm_px,
        r.result_quality.eccentricity,
        r.result_quality.stars
    );
    for (i, f) in r.frames.iter().enumerate() {
        let name = f.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let mark = if i == r.reference {
            "ref"
        } else if f.in_sky_stack {
            " ok"
        } else {
            " --"
        };
        let reg = f.registration.as_ref().map_or(String::new(), |g| {
            format!(
                "{:4} pairs rms {:.2} px (homography {:.2}{}) rot {:+.2}° {}",
                g.inliers,
                g.rms_px,
                g.rms_homography_px,
                if g.distortion_grid { ", grid" } else { "" },
                g.rotation_deg,
                if g.chained { "chained" } else { "" }
            )
        });
        println!(
            "  {mark} {name:<22} g{} {:4} sky stars  {reg}{}",
            f.group.map_or("-".to_string(), |g| g.to_string()),
            f.sky_stars,
            f.reason.as_ref().map_or(String::new(), |r| format!("  ({r})"))
        );
    }
}

#[derive(Args)]
pub struct SimArgs {
    /// Output folder (lights/ plus horizon_truth.json and truth.json).
    output: PathBuf,
    #[arg(long, default_value_t = 20)]
    frames: usize,
    #[arg(long, default_value_t = 1200)]
    width: usize,
    #[arg(long, default_value_t = 800)]
    height: usize,
    /// Monochrome instead of a Bayer (RGGB) mosaic.
    #[arg(long)]
    mono: bool,
    /// Multiply the sidereal rate (exaggerates the rotation).
    #[arg(long, default_value_t = 1.0)]
    speedup: f64,
}

pub fn sim(a: SimArgs) -> Result<()> {
    if a.frames == 0 || a.width < 64 || a.height < 64 {
        bail!("need at least one frame of 64×64 or more");
    }
    let mut p = SceneParams::new(a.width, a.height, a.frames);
    p.bayer = !a.mono;
    p.speedup = a.speedup;
    astro_nightscape::sim::write_scene(&a.output, &p, |k, n| eprint!("\rlights {k}/{n}"))?;
    eprintln!();
    println!(
        "wrote {} lights to {}\ntry: astro nightscape stack {} -o {}",
        a.frames,
        a.output.join("lights").display(),
        a.output.join("lights").display(),
        a.output.join("nightscape.xisf").display()
    );
    Ok(())
}
