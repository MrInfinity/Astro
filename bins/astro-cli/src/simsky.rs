//! `astro sim sky`: a synthetic frame of the real sky, with stars from an installed ASTAP star
//! database (D50 etc.), for testing plate solving, framing and annotation without a telescope.

use std::path::PathBuf;

use anyhow::{Context, Result};
use astro_core::synth::{ExposureSpec, Illumination, SensorModel, SkyModel, SynthStar, render};
use astro_core::{FrameKind, FrameMeta, Header};
use astro_io::{Compression, SampleFormat, WriteOptions};
use astro_solve::Wcs;
use astro_solve::stardb::StarDatabase;
use clap::Args;

#[derive(Args)]
pub struct SimSkyArgs {
    /// Output FITS/XISF file.
    output: PathBuf,
    /// Folder with the ASTAP star database (d50_0101.1476, …).
    #[arg(long)]
    stardb: PathBuf,
    /// Centre right ascension in degrees.
    #[arg(long, allow_hyphen_values = true)]
    ra: f64,
    /// Centre declination in degrees.
    #[arg(long, allow_hyphen_values = true)]
    dec: f64,
    /// Position angle of image "up", degrees east of north.
    #[arg(long, default_value_t = 0.0, allow_hyphen_values = true)]
    rotation: f64,
    #[arg(long, default_value_t = 2000)]
    width: usize,
    #[arg(long, default_value_t = 1333)]
    height: usize,
    /// Pixel scale in arcsec (RedCat 51 + D5600: 3.21).
    #[arg(long, default_value_t = 3.21)]
    scale: f64,
    #[arg(long, default_value_t = 60.0)]
    exposure: f64,
    /// Faintest stars drawn.
    #[arg(long, default_value_t = 14.5)]
    mag_limit: f64,
    /// Bayer sensor like the D5600 (default: mono, which ASTAP solves directly).
    #[arg(long)]
    color: bool,
    /// Also write the true WCS into the header (to test annotation without a solver).
    #[arg(long)]
    with_wcs: bool,
    #[arg(long, default_value_t = 1)]
    seed: u64,
}

/// Photo-electrons per second for a star of magnitude `mag` through a 51 mm aperture (rough).
fn flux(mag: f64) -> f64 {
    1.0e7 * 10f64.powf(-0.4 * mag)
}

pub fn run(a: SimSkyArgs) -> Result<()> {
    let db = StarDatabase::open(&a.stardb)?;
    let (w, h) = (a.width, a.height);
    let (cx, cy) = ((w as f64 - 1.0) / 2.0, (h as f64 - 1.0) / 2.0);
    let wcs = Wcs::simple(a.ra, a.dec, cx, cy, a.scale, a.rotation);
    let radius = (w as f64).hypot(h as f64) / 2.0 * a.scale / 3600.0 + 0.05;
    let catalog = db.cone(a.ra, a.dec, radius, a.mag_limit).context("reading the star database")?;
    let stars: Vec<SynthStar> = catalog
        .iter()
        .filter_map(|s| {
            let (x, y) = wcs.sky_to_pixel(s.ra_deg, s.dec_deg)?;
            (x > -20.0 && y > -20.0 && x < w as f64 + 20.0 && y < h as f64 + 20.0).then(|| SynthStar {
                x,
                y,
                flux_e_per_s: flux(s.mag),
            })
        })
        .collect();
    let mut sensor = SensorModel::dslr_like(w, h);
    if !a.color {
        sensor.cfa = None;
    }
    let sky = SkyModel { psf_fwhm_px: 2.8, ..SkyModel::default() };
    let exp = ExposureSpec {
        exposure_s: a.exposure,
        path: vec![(0.0, 0.0)],
        illumination: Illumination::Sky,
        seed: a.seed,
        noise: true,
    };
    let image = render(&sensor, &sky, &stars, &exp);
    let meta = FrameMeta {
        object: Some(format!("SIM SKY {:.4} {:+.4}", a.ra, a.dec)),
        kind: Some(FrameKind::Light),
        exposure_s: Some(a.exposure),
        cfa: sensor.cfa,
        instrument: Some("astro-app simulator".into()),
        black_level_adu: Some(sensor.bias_adu),
        white_level_adu: Some(sensor.saturation_adu),
        ..Default::default()
    };
    let mut header = Header::new();
    meta.write_to(&mut header);
    if a.with_wcs {
        wcs.write_to(&mut header);
    }
    header.add_history(&format!(
        "Synthetic real-sky frame: {} stars to mag {} from ASTAP {}, RA {} Dec {} PA {} scale {}\"/px",
        stars.len(),
        a.mag_limit,
        db.name(),
        a.ra,
        a.dec,
        a.rotation,
        a.scale
    ));
    astro_io::write(
        &a.output,
        &image,
        &header,
        &WriteOptions { format: SampleFormat::U16, compression: Compression::None },
    )?;
    println!(
        "wrote {} ({w} x {h}, {} catalog stars in frame, RA {:.4}° Dec {:+.4}° PA {}° {}\"/px)",
        a.output.display(),
        stars.len(),
        a.ra,
        a.dec,
        a.rotation,
        a.scale
    );
    Ok(())
}
