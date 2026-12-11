//! `astro stack`: run the pre-processing pipeline from the command line.

use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use anyhow::{Context, Result, bail};
use astro_pipeline::{DrizzleOptions, Rejection, StackPlan, StackResult};
use clap::{Args, ValueEnum};

#[derive(Clone, Copy, ValueEnum)]
pub enum RejectArg {
    Auto,
    None,
    Sigma,
    Winsorized,
    Linear,
    Percentile,
}

#[derive(Args)]
pub struct StackArgs {
    /// Session folder (with lights/, darks/, flats/, bias/, darkflats/) or a plan .json.
    input: PathBuf,
    /// Output stack (.xisf or .fits). Defaults to <session>/stack.xisf.
    #[arg(short, long)]
    output: Option<PathBuf>,
    /// Drizzle onto a finer grid (e.g. 2); CFA data uses Bayer drizzle.
    #[arg(long)]
    drizzle: Option<f64>,
    /// Drizzle drop size (0–1).
    #[arg(long, default_value_t = 0.8)]
    pixfrac: f64,
    /// Pixel rejection (auto picks by frame count).
    #[arg(long, value_enum, default_value_t = RejectArg::Auto)]
    rejection: RejectArg,
    /// Scale the dark to minimize noise (needs bias frames).
    #[arg(long)]
    dark_optimize: bool,
    /// Reference light index (default: best frame).
    #[arg(long)]
    reference: Option<usize>,
    /// Keep the calibrated and registered frames in the cache folder.
    #[arg(long)]
    keep_cache: bool,
    /// Write the plan to this file and stop (edit it, then run `astro stack plan.json`).
    #[arg(long)]
    save_plan: Option<PathBuf>,
    /// Print the full result as JSON.
    #[arg(long)]
    json: bool,
}

pub fn run(a: StackArgs) -> Result<()> {
    let mut plan: StackPlan = if a.input.is_file() {
        let bytes = std::fs::read(&a.input).with_context(|| format!("reading {}", a.input.display()))?;
        serde_json::from_slice(&bytes).with_context(|| format!("parsing {}", a.input.display()))?
    } else if a.input.is_dir() {
        let out = a.output.clone().unwrap_or_else(|| a.input.join("stack.xisf"));
        StackPlan::from_folders(&a.input, &out)?
    } else {
        bail!("{} is neither a folder nor a plan file", a.input.display());
    };
    if let Some(o) = &a.output {
        plan.output = o.clone();
        plan.cache_dir = o.with_extension("cache");
    }
    if let Some(s) = a.drizzle {
        plan.drizzle = Some(DrizzleOptions { scale: s, pixfrac: a.pixfrac });
    }
    plan.calibration.dark_optimize |= a.dark_optimize;
    plan.reference = a.reference.or(plan.reference);
    plan.keep_cache |= a.keep_cache;
    plan.rejection = match a.rejection {
        RejectArg::Auto => plan.rejection,
        RejectArg::None => Some(rejection("none")),
        RejectArg::Sigma => Some(rejection("sigma")),
        RejectArg::Winsorized => Some(rejection("winsorized")),
        RejectArg::Linear => Some(rejection("linear_fit")),
        RejectArg::Percentile => Some(rejection("percentile")),
    };
    if let Some(p) = &a.save_plan {
        std::fs::write(p, serde_json::to_vec_pretty(&plan)?)?;
        println!("plan written to {}", p.display());
        return Ok(());
    }
    eprintln!(
        "{} lights, {} darks, {} flats, {} bias, {} dark flats → {}",
        plan.lights.len(),
        plan.darks.len(),
        plan.flats.len(),
        plan.bias.len(),
        plan.darkflats.len(),
        plan.output.display()
    );
    let last = std::sync::Mutex::new(String::new());
    let res = astro_pipeline::run(
        &plan,
        &|p| {
            let line = format!("{:>5.1}%  {}", p.fraction * 100.0, p.message);
            let mut l = last.lock().unwrap_or_else(|e| e.into_inner());
            if *l != line {
                eprint!("\r{line:<60}");
                let _ = std::io::stderr().flush();
                *l = line;
            }
        },
        &AtomicBool::new(false),
    )?;
    eprintln!();
    if a.json {
        println!("{}", serde_json::to_string_pretty(&res)?);
    } else {
        summary(&res);
    }
    Ok(())
}

fn rejection(name: &str) -> Rejection {
    use Rejection as R;
    match name {
        "none" => R::None,
        "sigma" => R::Sigma { low: 3.0, high: 3.0 },
        "linear_fit" => R::LinearFit { low: 5.0, high: 2.5 },
        "percentile" => R::Percentile { low: 0.2, high: 0.1 },
        _ => R::Winsorized { low: 3.0, high: 3.0 },
    }
}

fn summary(r: &StackResult) {
    println!("{}  {}×{}×{}", r.output.display(), r.width, r.height, r.channels);
    println!(
        "  {} of {} lights, {:.1} min total, rejection {:?}, {:.1} s",
        r.integrated,
        r.frames.len(),
        r.total_exposure_s / 60.0,
        r.rejection,
        r.seconds
    );
    println!("  stack: {} stars, FWHM {:.2} px, noise {:.2e}", r.quality.stars, r.quality.fwhm, r.quality.noise);
    for (i, f) in r.frames.iter().enumerate() {
        let name = f.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let q = f.quality.as_ref().map_or(String::new(), |q| format!("{:4} stars FWHM {:.2}", q.stars, q.fwhm));
        let mark = if i == r.reference {
            "ref"
        } else if f.accepted {
            " ok"
        } else {
            " --"
        };
        println!(
            "  {mark} {name:<28} {q}  w {:.3}{}",
            f.weight,
            f.reason.as_ref().map_or(String::new(), |r| format!("  ({r})"))
        );
    }
}
