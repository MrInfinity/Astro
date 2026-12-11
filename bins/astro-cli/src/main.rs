//! `astro`: command-line access to the astro-app engine.
//!
//! M0 commands: inspect files, convert between raw/FITS/XISF, render previews, and
//! generate synthetic frames.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use astro_core::preview::auto_preview;
use astro_core::stats::stats;
use astro_core::synth::{
    ExposureSpec, Illumination, SensorModel, SkyModel, StarFieldParams, random_star_field, render,
};
use astro_core::{FrameKind, FrameMeta, Header, Stats};
use astro_io::{Compression, FileFormat, ImageFile, SampleFormat, WriteOptions};
use clap::{Args, Parser, Subcommand, ValueEnum};
use serde::Serialize;

#[derive(Parser)]
#[command(name = "astro", version, about = "astro-app command-line tools")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Show dimensions, metadata and per-channel statistics of image files.
    Info(InfoArgs),
    /// Convert raw, FITS or XISF files to FITS or XISF (chosen by the output extension).
    Convert(ConvertArgs),
    /// Write an auto-stretched JPEG preview.
    Preview(PreviewArgs),
    /// Synthetic data for tests and demos.
    #[command(subcommand)]
    Sim(SimCommand),
    /// Calibrate, register and integrate a session folder or a saved plan.
    Stack(stack::StackArgs),
    /// Laptop → desktop sync.
    #[command(subcommand)]
    Sync(sync::SyncCommand),
    /// Move raw frames of stacked targets to an archive folder, or back.
    #[command(subcommand)]
    Archive(sync::ArchiveCommand),
    /// Nightscapes: a sky stack and a foreground stack blended through a mask.
    #[command(subcommand)]
    Nightscape(nightscape::NightscapeCommand),
    /// Star removal and recombination.
    #[command(subcommand)]
    Stars(stars::StarsCommand),
    /// Planetary and lunar lucky imaging.
    #[command(subcommand)]
    Planetary(planetary::PlanetaryCommand),
}

#[derive(Args)]
struct InfoArgs {
    /// Files to inspect.
    #[arg(required = true)]
    files: Vec<PathBuf>,
    /// Print every header card.
    #[arg(long)]
    header: bool,
    /// Machine-readable JSON output (one object per line).
    #[arg(long)]
    json: bool,
}

#[derive(Clone, Copy, ValueEnum)]
enum FormatArg {
    U8,
    U16,
    U32,
    F32,
    F64,
}

impl From<FormatArg> for SampleFormat {
    fn from(f: FormatArg) -> Self {
        match f {
            FormatArg::U8 => Self::U8,
            FormatArg::U16 => Self::U16,
            FormatArg::U32 => Self::U32,
            FormatArg::F32 => Self::F32,
            FormatArg::F64 => Self::F64,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum CompressArg {
    None,
    Zlib,
    Lz4,
}

#[derive(Clone, Copy, ValueEnum)]
enum KindArg {
    Light,
    Dark,
    Flat,
    Bias,
    Darkflat,
}

impl From<KindArg> for FrameKind {
    fn from(k: KindArg) -> Self {
        match k {
            KindArg::Light => Self::Light,
            KindArg::Dark => Self::Dark,
            KindArg::Flat => Self::Flat,
            KindArg::Bias => Self::Bias,
            KindArg::Darkflat => Self::DarkFlat,
        }
    }
}

#[derive(Args)]
struct ConvertArgs {
    /// Input files. With more than one input, OUTPUT must be a directory.
    #[arg(required = true, num_args = 1..)]
    inputs: Vec<PathBuf>,
    /// Output file (.fits/.fit/.fts/.xisf) or directory.
    #[arg(short, long)]
    output: PathBuf,
    /// Output extension when OUTPUT is a directory.
    #[arg(long, default_value = "fits")]
    ext: String,
    /// Sample format (default: the input's; u16 for camera raws, which keeps raw ADU exact).
    #[arg(long, value_enum)]
    format: Option<FormatArg>,
    /// XISF block compression.
    #[arg(long, value_enum, default_value = "none")]
    compress: CompressArg,
    /// Set OBJECT.
    #[arg(long)]
    object: Option<String>,
    /// Set IMAGETYP (camera raws carry no frame type).
    #[arg(long, value_enum)]
    kind: Option<KindArg>,
}

#[derive(Args)]
struct PreviewArgs {
    input: PathBuf,
    /// Output JPEG path.
    output: PathBuf,
    /// Longest side in pixels.
    #[arg(long, default_value_t = 1600)]
    max: usize,
    #[arg(long, default_value_t = 90)]
    quality: u8,
}

#[derive(Subcommand)]
enum SimCommand {
    /// Render one synthetic frame (DSLR-like sensor, Bayer RGGB by default).
    Frame(SimFrameArgs),
    /// Render a whole synthetic night: dithered lights plus darks, flats and bias in the folder
    /// layout `astro stack` and the library understand. Good for trying the pipeline.
    Session(SimSessionArgs),
    /// Render the real sky around a position from an installed ASTAP star database, for
    /// testing plate solving and annotation without a telescope.
    Sky(simsky::SimSkyArgs),
    /// A synthetic planetary video (Jupiter-like disc through simulated seeing) as SER.
    Ser(planetary::SimSerArgs),
    /// A synthetic nightscape: rotating starfield over a fixed foreground, with a satellite
    /// and a moving light.
    Nightscape(nightscape::SimArgs),
}

#[derive(Args)]
struct SimSessionArgs {
    /// Output folder (lights/, darks/, flats/, bias/ are created inside).
    output: PathBuf,
    #[arg(long, default_value_t = 1200)]
    width: usize,
    #[arg(long, default_value_t = 800)]
    height: usize,
    #[arg(long, default_value_t = 12)]
    lights: usize,
    /// Darks, flats and bias frames each.
    #[arg(long, default_value_t = 8)]
    calibration: usize,
    #[arg(long, default_value_t = 120.0)]
    exposure: f64,
    #[arg(long, default_value_t = 1200)]
    stars: usize,
    /// Dither amplitude in pixels.
    #[arg(long, default_value_t = 8.0)]
    dither: f64,
    /// Add a satellite trail to this light (index).
    #[arg(long)]
    satellite: Option<usize>,
    /// Make this light cloudy (transparency 15 %).
    #[arg(long)]
    cloudy: Option<usize>,
}

#[derive(Args)]
struct SimFrameArgs {
    /// Output .fits or .xisf file.
    output: PathBuf,
    #[arg(long, default_value_t = 1500)]
    width: usize,
    #[arg(long, default_value_t = 1000)]
    height: usize,
    /// Exposure in seconds.
    #[arg(long, default_value_t = 120.0)]
    exposure: f64,
    #[arg(long, value_enum, default_value = "light")]
    kind: KindArg,
    #[arg(long, default_value_t = 1500)]
    stars: usize,
    /// Star field seed (keep fixed to get the same sky).
    #[arg(long, default_value_t = 1)]
    field_seed: u64,
    /// Noise seed (change per frame).
    #[arg(long, default_value_t = 1)]
    seed: u64,
    /// PSF full width at half maximum in pixels.
    #[arg(long, default_value_t = 3.0)]
    fwhm: f64,
    /// Sky background, photo-electrons per pixel per second.
    #[arg(long, default_value_t = 15.0)]
    sky: f64,
    /// Pointing offset in pixels (simulates a dither), "dx,dy".
    #[arg(long, default_value = "0,0", value_parser = parse_pair, allow_hyphen_values = true)]
    offset: (f64, f64),
    /// Monochrome sensor instead of RGGB.
    #[arg(long)]
    mono: bool,
}

fn parse_pair(s: &str) -> Result<(f64, f64), String> {
    let (a, b) = s.split_once(',').ok_or("expected dx,dy")?;
    Ok((a.trim().parse().map_err(|e| format!("{e}"))?, b.trim().parse().map_err(|e| format!("{e}"))?))
}

mod nightscape;
mod planetary;
mod simsky;
mod stack;
mod stars;
mod sync;

fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Info(a) => info(a),
        Command::Convert(a) => convert(a),
        Command::Preview(a) => preview(a),
        Command::Sim(SimCommand::Frame(a)) => sim_frame(a),
        Command::Sim(SimCommand::Session(a)) => sim_session(a),
        Command::Sim(SimCommand::Sky(a)) => simsky::run(a),
        Command::Stack(a) => stack::run(a),
        Command::Sync(sync::SyncCommand::Pull(a)) => sync::pull(a),
        Command::Archive(c) => sync::archive(c),
        Command::Nightscape(c) => nightscape::run(c),
        Command::Stars(c) => stars::run(c),
        Command::Planetary(c) => planetary::run(c),
        Command::Sim(SimCommand::Ser(a)) => planetary::sim_ser(a),
        Command::Sim(SimCommand::Nightscape(a)) => nightscape::sim(a),
    }
}

// ------------------------------------------------------------------ info

#[derive(Serialize)]
struct InfoReport<'a> {
    path: String,
    file_format: FileFormat,
    sample_format: SampleFormat,
    width: usize,
    height: usize,
    channels: usize,
    meta: FrameMeta,
    /// Statistics in 16-bit ADU (normalized value × 65535).
    stats_adu: Vec<Stats>,
    #[serde(skip_serializing_if = "Option::is_none")]
    header: Option<&'a Header>,
}

fn adu_stats(file: &ImageFile) -> Vec<Stats> {
    const K: f32 = 65535.0;
    file.image
        .planes()
        .map(|p| {
            let s = stats(p);
            Stats {
                min: s.min * K,
                max: s.max * K,
                mean: s.mean * f64::from(K),
                stddev: s.stddev * f64::from(K),
                median: s.median * K,
                mad: s.mad * K,
                count: s.count,
            }
        })
        .collect()
}

fn info(args: InfoArgs) -> Result<()> {
    let mut failed = 0;
    for path in &args.files {
        let file = match astro_io::read(path) {
            Ok(f) => f,
            Err(e) => {
                eprintln!("{}: {e}", path.display());
                failed += 1;
                continue;
            }
        };
        let report = InfoReport {
            path: path.display().to_string(),
            file_format: file.file_format,
            sample_format: file.sample_format,
            width: file.image.width(),
            height: file.image.height(),
            channels: file.image.channels(),
            meta: file.meta(),
            stats_adu: adu_stats(&file),
            header: args.header.then_some(&file.header),
        };
        if args.json {
            println!("{}", serde_json::to_string(&report)?);
        } else {
            print_report(&report, &file.header, args.header);
        }
    }
    if failed > 0 {
        bail!("{failed} file(s) could not be read");
    }
    Ok(())
}

fn print_report(r: &InfoReport, header: &Header, show_header: bool) {
    println!("{}", r.path);
    println!("  {:?} {:?}  {} x {} x {}", r.file_format, r.sample_format, r.width, r.height, r.channels);
    let m = &r.meta;
    let fields: [(&str, Option<String>); 15] = [
        ("object", m.object.clone()),
        ("type", m.kind.map(|k| k.imagetyp().to_owned())),
        ("camera", m.instrument.clone()),
        ("exposure", m.exposure_s.map(|v| format!("{v} s"))),
        ("iso", m.iso.map(|v| v.to_string())),
        ("gain", m.gain.map(|v| v.to_string())),
        ("bayer", m.cfa.map(|p| p.to_string())),
        ("date-obs", m.date_obs.clone()),
        ("date-loc", header.get_str("DATE-LOC").map(str::to_owned)),
        ("focal", m.focal_mm.map(|v| format!("{v} mm"))),
        ("f-number", m.f_number.map(|v| format!("f/{v:.1}"))),
        ("temp", m.sensor_temp_c.map(|v| format!("{v} C"))),
        ("black", m.black_level_adu.map(|v| format!("{v} ADU"))),
        ("white", m.white_level_adu.map(|v| format!("{v} ADU"))),
        (
            "ra/dec",
            m.ra_deg.zip(m.dec_deg).map(|(ra, dec)| {
                format!("{} {}", astro_core::angle::format_ra_hms(ra), astro_core::angle::format_dec_dms(dec))
            }),
        ),
    ];
    for (k, v) in fields {
        if let Some(v) = v {
            println!("  {k:<9} {v}");
        }
    }
    for (c, s) in r.stats_adu.iter().enumerate() {
        println!(
            "  ch{c}: min {:.1} max {:.1} mean {:.2} median {:.1} sigma(MAD) {:.2} ADU",
            s.min,
            s.max,
            s.mean,
            s.median,
            s.sigma_mad()
        );
    }
    if show_header {
        for card in header.cards() {
            match &card.value {
                Some(v) => println!("  {:<8} = {}", card.key, serde_json::to_string(v).unwrap_or_default()),
                None => println!("  {:<8}   {}", card.key, card.comment.as_deref().unwrap_or("")),
            }
        }
    }
    println!();
}

// --------------------------------------------------------------- convert

fn convert(args: ConvertArgs) -> Result<()> {
    let to_dir = args.inputs.len() > 1 || args.output.is_dir();
    if to_dir {
        std::fs::create_dir_all(&args.output).with_context(|| format!("creating {}", args.output.display()))?;
    }
    let compression = match args.compress {
        CompressArg::None => Compression::None,
        CompressArg::Zlib => Compression::Zlib,
        CompressArg::Lz4 => Compression::Lz4,
    };
    for input in &args.inputs {
        let mut file = astro_io::read(input).with_context(|| format!("reading {}", input.display()))?;
        let out = if to_dir {
            let stem = input.file_stem().context("input has no file name")?;
            args.output.join(Path::new(stem).with_extension(&args.ext))
        } else {
            args.output.clone()
        };
        let format = args.format.map(SampleFormat::from).unwrap_or(file.sample_format);
        if let Some(o) = &args.object {
            file.header.set("OBJECT", o.as_str(), Some("Name of the object of interest"));
        }
        if let Some(k) = args.kind {
            file.header.set("IMAGETYP", FrameKind::from(k).imagetyp(), Some("Type of exposure"));
        }
        let source = input.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        file.header.add_history(&format!("Converted from {source} by astro {}", env!("CARGO_PKG_VERSION")));
        astro_io::write(&out, &file.image, &file.header, &WriteOptions { format, compression })
            .with_context(|| format!("writing {}", out.display()))?;
        println!("{} -> {} ({format:?})", input.display(), out.display());
    }
    Ok(())
}

// --------------------------------------------------------------- preview

fn preview(args: PreviewArgs) -> Result<()> {
    let file = astro_io::read(&args.input).with_context(|| format!("reading {}", args.input.display()))?;
    let p = auto_preview(&file.image, file.meta().cfa, args.max);
    let jpg = astro_io::export::encode_jpeg(&p, args.quality)?;
    std::fs::write(&args.output, jpg).with_context(|| format!("writing {}", args.output.display()))?;
    println!("{} -> {} ({} x {})", args.input.display(), args.output.display(), p.width, p.height);
    Ok(())
}

// ------------------------------------------------------------------- sim

fn sim_session(a: SimSessionArgs) -> Result<()> {
    use astro_core::synth::SynthStar;
    let sensor = SensorModel { hot_pixel_fraction: 3e-4, ..SensorModel::dslr_like(a.width, a.height) };
    let sky = SkyModel {
        psf_fwhm_px: 3.0,
        sky_e_per_s: 12.0,
        gradient: (0.1, 0.05),
        vignetting: 0.25,
        ..SkyModel::default()
    };
    let field = random_star_field(&StarFieldParams::for_sensor(a.width, a.height, -20.0, a.stars, 42));
    let (cx, cy) = (a.width as f64 / 2.0, a.height as f64 / 2.0);
    let save = |dir: &str, name: String, img: &astro_core::Image, kind: FrameKind, exposure: f64| -> Result<()> {
        let path = a.output.join(dir).join(name);
        std::fs::create_dir_all(path.parent().unwrap_or(&a.output))?;
        let meta = FrameMeta {
            object: (kind == FrameKind::Light).then(|| "SIM FIELD".to_owned()),
            kind: Some(kind),
            exposure_s: Some(exposure),
            iso: Some(800),
            cfa: sensor.cfa,
            instrument: Some("astro-app simulator".into()),
            black_level_adu: Some(sensor.bias_adu),
            white_level_adu: Some(sensor.saturation_adu),
            ..Default::default()
        };
        let mut header = Header::new();
        meta.write_to(&mut header);
        let opts = WriteOptions { format: SampleFormat::U16, compression: Compression::None };
        astro_io::write(&path, img, &header, &opts)?;
        Ok(())
    };
    for i in 0..a.lights {
        // Dither on a spiral plus a slow field rotation, like an RA-only tracker.
        let t = i as f64 * 2.399;
        let r = a.dither * ((i as f64 + 1.0) / a.lights.max(1) as f64).sqrt();
        let (dx, dy, angle) = (r * t.cos(), r * t.sin(), (i as f64 * 0.02f64).to_radians());
        let (sn, cs) = angle.sin_cos();
        let mut stars: Vec<SynthStar> = field
            .iter()
            .map(|st| {
                let (x, y) = (st.x - cx, st.y - cy);
                SynthStar { x: cx + cs * x - sn * y + dx, y: cy + sn * x + cs * y + dy, ..*st }
            })
            .collect();
        if a.satellite == Some(i) {
            // A string of bright points approximates a trail.
            let n = a.width / 2;
            stars.extend((0..n).map(|k| {
                let x = k as f64 * 2.0;
                SynthStar { x, y: 60.0 + x / 5.0, flux_e_per_s: 400.0 }
            }));
        }
        let sky_i = if a.cloudy == Some(i) { SkyModel { transparency: 0.15, ..sky.clone() } } else { sky.clone() };
        let img = render(&sensor, &sky_i, &stars, &ExposureSpec::light(a.exposure, 1000 + i as u64));
        save("lights", format!("L_{i:03}.fits"), &img, FrameKind::Light, a.exposure)?;
        eprint!("\rlights {}/{}", i + 1, a.lights);
    }
    eprintln!();
    for i in 0..a.calibration {
        let seed = 5000 + i as u64;
        let dark = ExposureSpec {
            exposure_s: a.exposure,
            path: vec![(0.0, 0.0)],
            illumination: Illumination::Dark,
            seed,
            noise: true,
        };
        save("darks", format!("D_{i:03}.fits"), &render(&sensor, &sky, &[], &dark), FrameKind::Dark, a.exposure)?;
        let flat = ExposureSpec {
            exposure_s: 1.0,
            path: vec![(0.0, 0.0)],
            illumination: Illumination::Flat { level_e: 12_000.0 },
            seed: seed + 100,
            noise: true,
        };
        save("flats", format!("F_{i:03}.fits"), &render(&sensor, &sky, &[], &flat), FrameKind::Flat, 1.0)?;
        let bias = ExposureSpec {
            exposure_s: 0.0,
            path: vec![(0.0, 0.0)],
            illumination: Illumination::Dark,
            seed: seed + 200,
            noise: true,
        };
        save("bias", format!("B_{i:03}.fits"), &render(&sensor, &sky, &[], &bias), FrameKind::Bias, 0.0)?;
    }
    println!(
        "wrote {} lights and {} each of darks/flats/bias to {}\ntry: astro stack {}",
        a.lights,
        a.calibration,
        a.output.display(),
        a.output.display()
    );
    Ok(())
}

fn sim_frame(a: SimFrameArgs) -> Result<()> {
    let mut sensor = SensorModel::dslr_like(a.width, a.height);
    if a.mono {
        sensor.cfa = None;
    }
    let sky = SkyModel { sky_e_per_s: a.sky, psf_fwhm_px: a.fwhm, ..SkyModel::default() };
    let stars = random_star_field(&StarFieldParams::for_sensor(a.width, a.height, 50.0, a.stars, a.field_seed));
    let kind = FrameKind::from(a.kind);
    let (illumination, exposure) = match kind {
        FrameKind::Light => (Illumination::Sky, a.exposure),
        FrameKind::Dark | FrameKind::DarkFlat => (Illumination::Dark, a.exposure),
        FrameKind::Bias => (Illumination::Dark, 0.0),
        FrameKind::Flat => (Illumination::Flat { level_e: 12_000.0 }, a.exposure),
    };
    let exp = ExposureSpec { exposure_s: exposure, path: vec![a.offset], illumination, seed: a.seed, noise: true };
    let image = render(&sensor, &sky, &stars, &exp);
    let meta = FrameMeta {
        object: (kind == FrameKind::Light).then(|| "SIM FIELD".to_owned()),
        kind: Some(kind),
        exposure_s: Some(exposure),
        iso: Some(800),
        cfa: sensor.cfa,
        instrument: Some("astro-app simulator".into()),
        black_level_adu: Some(sensor.bias_adu),
        white_level_adu: Some(sensor.saturation_adu),
        ..Default::default()
    };
    let mut header = Header::new();
    meta.write_to(&mut header);
    header.add_history(&format!(
        "Synthetic frame: field seed {}, noise seed {}, offset {:?}",
        a.field_seed, a.seed, a.offset
    ));
    astro_io::write(
        &a.output,
        &image,
        &header,
        &WriteOptions { format: SampleFormat::U16, compression: Compression::None },
    )?;
    println!("wrote {} ({} x {}, {:?})", a.output.display(), a.width, a.height, kind);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_definition_is_valid() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
    }

    #[test]
    fn sim_convert_info_preview_pipeline() {
        let dir = tempfile::tempdir().unwrap();
        let fits = dir.path().join("light.fits");
        sim_frame(SimFrameArgs {
            output: fits.clone(),
            width: 200,
            height: 120,
            exposure: 60.0,
            kind: KindArg::Light,
            stars: 50,
            field_seed: 1,
            seed: 2,
            fwhm: 3.0,
            sky: 10.0,
            offset: (0.0, 0.0),
            mono: false,
        })
        .unwrap();
        let xisf = dir.path().join("light.xisf");
        convert(ConvertArgs {
            inputs: vec![fits.clone()],
            output: xisf.clone(),
            ext: "fits".into(),
            format: None,
            compress: CompressArg::Lz4,
            object: Some("M42".into()),
            kind: None,
        })
        .unwrap();
        let a = astro_io::read(&fits).unwrap();
        let b = astro_io::read(&xisf).unwrap();
        assert_eq!(a.image, b.image);
        assert_eq!(b.meta().object.as_deref(), Some("M42"));
        assert_eq!(b.meta().cfa, Some(astro_core::CfaPattern::Rggb));
        info(InfoArgs { files: vec![fits.clone(), xisf], header: true, json: true }).unwrap();
        let jpg = dir.path().join("p.jpg");
        preview(PreviewArgs { input: fits, output: jpg.clone(), max: 64, quality: 80 }).unwrap();
        assert!(std::fs::metadata(jpg).unwrap().len() > 100);
    }
}
