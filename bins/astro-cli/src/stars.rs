//! `astro stars remove` / `astro stars recombine` / `astro stars reduce`.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Instant;

use anyhow::{Context, Result};
use astro_io::WriteOptions;
use astro_post::starless::{
    Backend, ModelOutput, Normalization, RecombineParams, ReduceParams, StarRemoveParams, StarsMode, recombine,
    reduce_stars, remove_stars,
};
use clap::{Args, Subcommand, ValueEnum};

#[derive(Subcommand)]
pub enum StarsCommand {
    /// Remove stars: write the starless image (and optionally the star layer).
    Remove(RemoveArgs),
    /// Recombine a starless image with a star layer.
    Recombine(RecombineArgs),
    /// Shrink the stars of a star layer.
    Reduce(ReduceArgs),
}

#[derive(Clone, Copy, ValueEnum)]
pub enum BackendArg {
    Classical,
    Onnx,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum ModeArg {
    /// original = starless + stars (linear data).
    Add,
    /// original = 1 − (1 − starless)(1 − stars) (stretched data).
    Screen,
}

impl From<ModeArg> for StarsMode {
    fn from(m: ModeArg) -> Self {
        match m {
            ModeArg::Add => Self::Add,
            ModeArg::Screen => Self::Screen,
        }
    }
}

#[derive(Args)]
pub struct RemoveArgs {
    /// Input image (FITS/XISF).
    input: PathBuf,
    /// Starless output (format from the extension).
    #[arg(short, long)]
    output: PathBuf,
    /// Also write the star layer here.
    #[arg(long)]
    stars: Option<PathBuf>,
    #[arg(long, value_enum, default_value = "classical")]
    backend: BackendArg,
    /// How the star layer is computed (use the same mode to recombine).
    #[arg(long, value_enum, default_value = "add")]
    mode: ModeArg,
    /// StarNet-compatible ONNX model (or env ASTRO_STARNET_MODEL).
    #[arg(long, env = "ASTRO_STARNET_MODEL")]
    model: Option<PathBuf>,
    /// ONNX Runtime library (or env ASTRO_ONNXRUNTIME).
    #[arg(long, env = "ASTRO_ONNXRUNTIME")]
    runtime: Option<PathBuf>,
    /// Tile size for models with a dynamic input size.
    #[arg(long, default_value_t = 256)]
    tile: usize,
    /// Tile overlap margin per side (px).
    #[arg(long, default_value_t = 32)]
    overlap: usize,
    /// The model expects [-1, 1] instead of [0, 1].
    #[arg(long)]
    minus_one_one: bool,
    /// The model outputs the stars, not the starless image.
    #[arg(long)]
    model_outputs_stars: bool,
    /// Classical: multiplier of every star's mask radius.
    #[arg(long, default_value_t = 1.0)]
    mask_scale: f64,
    /// Classical: detection threshold (σ).
    #[arg(long, default_value_t = 4.0)]
    sigma: f64,
}

#[derive(Args)]
pub struct RecombineArgs {
    starless: PathBuf,
    stars: PathBuf,
    #[arg(short, long)]
    output: PathBuf,
    #[arg(long, value_enum, default_value = "add")]
    mode: ModeArg,
    /// Star intensity (1 = as removed).
    #[arg(long, default_value_t = 1.0)]
    amount: f64,
    /// Star size as a fraction of the FWHM (1 = unchanged).
    #[arg(long, default_value_t = 1.0)]
    size: f64,
}

#[derive(Args)]
pub struct ReduceArgs {
    /// Star layer.
    stars: PathBuf,
    #[arg(short, long)]
    output: PathBuf,
    /// Remaining star size as a fraction of the FWHM.
    #[arg(long, default_value_t = 0.7)]
    size: f64,
    #[arg(long, default_value_t = 1.0)]
    amount: f64,
    /// Neighbourhood radius (px) for each star's peak.
    #[arg(long, default_value_t = 8)]
    radius: usize,
}

pub fn run(c: StarsCommand) -> Result<()> {
    match c {
        StarsCommand::Remove(a) => remove(a),
        StarsCommand::Recombine(a) => recombine_cmd(a),
        StarsCommand::Reduce(a) => reduce(a),
    }
}

fn read(p: &Path) -> Result<astro_io::ImageFile> {
    astro_io::read(p).with_context(|| format!("reading {}", p.display()))
}

fn write(p: &Path, img: &astro_core::Image, header: &astro_core::Header, history: &str) -> Result<()> {
    let mut header = header.clone();
    header.add_history(history);
    astro_io::write(p, img, &header, &WriteOptions::default()).with_context(|| format!("writing {}", p.display()))?;
    println!("wrote {}", p.display());
    Ok(())
}

fn remove(a: RemoveArgs) -> Result<()> {
    let file = read(&a.input)?;
    let p = StarRemoveParams {
        backend: match a.backend {
            BackendArg::Classical => Backend::Classical,
            BackendArg::Onnx => Backend::Onnx,
        },
        stars_mode: a.mode.into(),
        mask_scale: a.mask_scale,
        detection_sigma: a.sigma,
        model: a.model.map(|m| m.to_string_lossy().into_owned()),
        runtime: a.runtime.map(|m| m.to_string_lossy().into_owned()),
        tile: a.tile,
        overlap: a.overlap,
        normalization: if a.minus_one_one { Normalization::MinusOneOne } else { Normalization::ZeroOne },
        output: if a.model_outputs_stars { ModelOutput::Stars } else { ModelOutput::Starless },
        ..Default::default()
    };
    let t = Instant::now();
    let last = AtomicU32::new(0);
    let progress = |f: f64| {
        let pct = (f * 100.0).round() as u32;
        if pct >= last.load(Ordering::Relaxed) + 10 || (pct == 100 && last.load(Ordering::Relaxed) < 100) {
            last.store(pct, Ordering::Relaxed);
            eprintln!("  {pct:3}%");
        }
    };
    let r = remove_stars(&file.image, &p, &progress, &AtomicBool::new(false)).context("star removal")?;
    eprintln!("star removal took {:.1} s", t.elapsed().as_secs_f64());
    let src = a.input.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    write(&a.output, &r.starless, &file.header, &format!("Starless version of {src} (astro stars remove)"))?;
    if let Some(s) = &a.stars {
        write(s, &r.stars, &file.header, &format!("Star layer of {src} (astro stars remove)"))?;
    }
    Ok(())
}

fn recombine_cmd(a: RecombineArgs) -> Result<()> {
    let starless = read(&a.starless)?;
    let stars = read(&a.stars)?;
    let p = RecombineParams { mode: a.mode.into(), amount: a.amount, size: a.size, ..Default::default() };
    let out = recombine(&starless.image, &stars.image, &p).context("recombination")?;
    write(&a.output, &out, &starless.header, "Recombined starless + stars (astro stars recombine)")
}

fn reduce(a: ReduceArgs) -> Result<()> {
    let stars = read(&a.stars)?;
    let p = ReduceParams { size: a.size, amount: a.amount, radius: a.radius };
    let out = reduce_stars(&stars.image, &p).context("star reduction")?;
    write(&a.output, &out, &stars.header, "Reduced star layer (astro stars reduce)")
}

#[cfg(test)]
mod tests {
    use super::*;
    use astro_core::Image;

    #[test]
    fn remove_and_recombine_files() {
        let dir = tempfile::tempdir().unwrap();
        let (w, h) = (96, 80);
        let mut data = vec![0.05f32; w * h];
        for (i, v) in data.iter_mut().enumerate() {
            let (x, y) = ((i % w) as f32, (i / w) as f32);
            *v += 0.4 * (-((x - 40.0).powi(2) + (y - 30.0).powi(2)) / 4.0).exp();
            *v += 0.001 * (((i * 7919) % 101) as f32 / 101.0 - 0.5);
        }
        let img = Image::from_planar(w, h, 1, data).unwrap();
        let input = dir.path().join("in.fits");
        astro_io::write(&input, &img, &astro_core::Header::default(), &WriteOptions::default()).unwrap();
        let (sl, st, back) = (dir.path().join("sl.fits"), dir.path().join("st.fits"), dir.path().join("back.fits"));
        remove(RemoveArgs {
            input: input.clone(),
            output: sl.clone(),
            stars: Some(st.clone()),
            backend: BackendArg::Classical,
            mode: ModeArg::Add,
            model: None,
            runtime: None,
            tile: 256,
            overlap: 32,
            minus_one_one: false,
            model_outputs_stars: false,
            mask_scale: 1.0,
            sigma: 4.0,
        })
        .unwrap();
        recombine_cmd(RecombineArgs {
            starless: sl.clone(),
            stars: st,
            output: back.clone(),
            mode: ModeArg::Add,
            amount: 1.0,
            size: 1.0,
        })
        .unwrap();
        let s = astro_io::read(&sl).unwrap().image;
        assert!(s.get(40, 30, 0) < 0.1, "star left: {}", s.get(40, 30, 0));
        let b = astro_io::read(&back).unwrap().image;
        for (x, y) in b.data().iter().zip(img.data()) {
            assert!((x - y).abs() < 1e-5);
        }
    }
}
