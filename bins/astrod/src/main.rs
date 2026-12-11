//! `astrod`: the observatory service. Serves the API and the web UI, owns the devices.
//!
//! ```text
//! astrod --sim                 # simulated camera, tracker and PHD2 at your desk
//! astrod --sim --lan           # also reachable from your phone on the local network
//! ```

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use astro_api::{AppState, router, serve};
use astro_devices::AnyDevice;
use astro_devices::sim::{SimCamera, SimConfig, SimMount, SimWorld};
use astro_guide::Phd2Client;
use astro_guide::fake::FakePhd2;
use clap::Parser;
use tracing::{info, warn};

#[derive(Parser)]
#[command(name = "astrod", version, about = "astro-app observatory service")]
struct Args {
    /// Port for the API and web UI.
    #[arg(long, default_value_t = 7600)]
    port: u16,
    /// Listen on all interfaces so phones on the LAN can connect. Phones must be paired first
    /// (Settings → Pair a phone on the laptop); requests from this machine need no pairing.
    #[arg(long)]
    lan: bool,
    /// Serve HTTPS with a certificate from a local CA (in <data-dir>/tls). Install the CA on the
    /// phone once (offered during pairing) so the browser allows the screen wake lock.
    #[arg(long)]
    tls: bool,
    /// Folder for captured frames and the library.
    #[arg(long, default_value = "astro-data")]
    data_dir: PathBuf,
    /// Built web UI to serve (defaults to ./web/dist, or web/ next to the executable).
    #[arg(long)]
    web_dir: Option<PathBuf>,
    /// Use the simulated camera, tracker and PHD2.
    #[arg(long)]
    sim: bool,
    /// Simulation speed-up (20 → a 120 s exposure takes 6 s).
    #[arg(long, default_value_t = 20.0)]
    sim_speed: f64,
    /// Simulated sensor size (cropped from 6000×4000 so frames render quickly).
    #[arg(long, default_value = "1600x1066")]
    sim_size: String,
    /// Simulate the real sky at "RA,Dec" (degrees, e.g. "83.82,-5.39" for M42) with stars from
    /// the ASTAP star database next to the ASTAP executable, so plate solving and framing work
    /// with the simulated camera.
    #[arg(long, requires = "sim", allow_hyphen_values = true)]
    sim_sky: Option<String>,
    /// Port for the simulated PHD2 (4499 keeps clear of a real PHD2 on 4400).
    #[arg(long, default_value_t = 4499)]
    sim_phd2_port: u16,
    /// Library folder (default: <data-dir>/library). Created if missing.
    #[arg(long)]
    library: Option<PathBuf>,
    /// Object catalog in OpenNGC CSV format (default: <data-dir>/catalog/NGC.csv if present).
    #[arg(long)]
    catalog: Option<PathBuf>,
    /// ASTAP plate solver executable (default: found on PATH or in the default install folder).
    #[arg(long)]
    astap: Option<PathBuf>,
    /// The astro-worker executable for background jobs (default: next to astrod).
    #[arg(long)]
    worker: Option<PathBuf>,
    /// Connect to a real PHD2 at this address (e.g. 127.0.0.1:4400).
    #[arg(long, conflicts_with = "sim")]
    phd2: Option<String>,
}

fn web_dir(arg: Option<PathBuf>) -> Option<PathBuf> {
    let candidates = arg.into_iter().chain([
        PathBuf::from("web/dist"),
        std::env::current_exe().ok().and_then(|e| e.parent().map(|p| p.join("web"))).unwrap_or_default(),
    ]);
    candidates.into_iter().find(|p| p.join("index.html").is_file())
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();
    let args = Args::parse();

    let mut devices: Vec<AnyDevice> = Vec::new();
    let mut sim_world = None;
    if args.sim {
        let (w, h) = args
            .sim_size
            .split_once('x')
            .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
            .context("--sim-size must look like 1600x1066")?;
        let mut config = SimConfig::redcat_d5600(w, h, args.sim_speed);
        if let Some(sky) = &args.sim_sky {
            config.stars = real_sky_stars(sky, args.astap.as_deref(), &config, w, h)?;
        }
        let world = SimWorld::new(config);
        devices.push(AnyDevice::Camera(Arc::new(SimCamera::new(world.clone()))));
        devices.push(AnyDevice::Mount(Arc::new(SimMount::new(world.clone()))));
        sim_world = Some(world);
    }

    let capture_dir = args.data_dir.join("captures");
    let state = if args.lan {
        AppState::new_lan(devices, capture_dir, args.sim)
    } else {
        AppState::new(devices, capture_dir, args.sim)
    };
    state.watch_devices();

    let worker = args.worker.clone().unwrap_or_else(astro_api::jobs::default_worker_path);
    if !worker.is_file() {
        warn!("job worker not found at {} (build it with `cargo build -p astro-worker`)", worker.display());
    }
    state.enable_jobs(worker, args.data_dir.join("jobs"));
    let library = args.library.clone().unwrap_or_else(|| args.data_dir.join("library"));
    let catalog = args.catalog.clone().unwrap_or_else(|| args.data_dir.join("catalog").join("NGC.csv"));
    if catalog.is_file() {
        match state.enable_catalog(&catalog) {
            Ok(n) => info!("catalog: {n} objects from {}", catalog.display()),
            Err(e) => warn!("could not load catalog {}: {e}", catalog.display()),
        }
    } else {
        info!("no object catalog (see docs: place OpenNGC NGC.csv at {})", catalog.display());
    }
    match astro_api::sky::find_solver(args.astap.clone()) {
        Some(s) => {
            info!("plate solver: {}", s.name());
            state.set_solver(s);
        }
        None => info!("no plate solver found (install ASTAP or pass --astap)"),
    }
    match state.enable_library(&library) {
        Ok(()) => info!("library at {}", library.display()),
        Err(e) => warn!("library unavailable at {}: {e}", library.display()),
    }

    // Keep the fake PHD2 alive for the life of the process.
    let mut _fake_phd2 = None;
    let phd2_addr = match (&sim_world, &args.phd2) {
        (Some(world), _) => {
            let fake = FakePhd2::start(([127, 0, 0, 1], args.sim_phd2_port).into(), world.clone())
                .await
                .with_context(|| format!("starting simulated PHD2 on port {}", args.sim_phd2_port))?;
            let addr = fake.addr().to_string();
            info!("simulated PHD2 listening on {addr}");
            _fake_phd2 = Some(fake);
            Some(addr)
        }
        (None, Some(addr)) => Some(addr.clone()),
        (None, None) => None,
    };
    if let Some(addr) = phd2_addr {
        match Phd2Client::connect(addr.as_str()).await {
            Ok(client) => {
                info!("connected to PHD2 at {addr}");
                state.attach_guider(client).await;
            }
            Err(e) => warn!("PHD2 not available at {addr}: {e}"),
        }
    }

    let web = web_dir(args.web_dir);
    match &web {
        Some(dir) => info!("serving web UI from {}", dir.display()),
        None => warn!("web UI not built (run `npm run build` in web/); serving the API only"),
    }
    let tls = if args.tls {
        let hosts: Vec<String> = astro_api::auth::lan_addresses().iter().map(|ip| ip.to_string()).collect();
        let tls =
            astro_api::tls::prepare(&args.data_dir.join("tls"), &hosts).context("preparing HTTPS certificates")?;
        info!("HTTPS CA fingerprint (SHA-256) {}", tls.ca_fingerprint);
        info!("HTTPS server certificate (pin this for desktop sync) {}", tls.server_fingerprint);
        Some(tls)
    } else {
        None
    };
    state
        .enable_auth(&args.data_dir.join("devices.json"), args.port, tls.as_ref())
        .context("loading paired devices")?;
    state.enable_notify(&args.data_dir.join("notify.json")).context("loading notification settings")?;
    state
        .enable_publish(&args.data_dir.join("publish.json"), &args.data_dir.join("publish"))
        .context("loading publish settings")?;
    if args.lan {
        let ips: Vec<String> = astro_api::auth::lan_addresses().iter().map(|ip| ip.to_string()).collect();
        info!("listening on the LAN ({}); pair phones from the web UI on this machine", ips.join(", "));
    }
    let app = router(state, web.as_deref());

    let ip = if args.lan { [0, 0, 0, 0] } else { [127, 0, 0, 1] };
    let addr = SocketAddr::from((ip, args.port));
    let shutdown = async {
        let _ = tokio::signal::ctrl_c().await;
        info!("shutting down");
    };
    match tls {
        Some(tls) => {
            info!("astrod {} on https://{addr}", env!("CARGO_PKG_VERSION"));
            astro_api::tls::serve(addr, app, &tls, shutdown).await
        }
        None => {
            info!("astrod {} on http://{addr}", env!("CARGO_PKG_VERSION"));
            serve(addr, app, shutdown).await
        }
    }
    .with_context(|| format!("serving on {addr}"))
}

/// Stars of the real sky around "RA,Dec" for the simulator, in main-camera pixels (north up),
/// covering a margin around the sensor so dithers and framing moves reveal real stars.
fn real_sky_stars(
    spec: &str,
    astap: Option<&std::path::Path>,
    config: &SimConfig,
    w: usize,
    h: usize,
) -> anyhow::Result<Vec<astro_core::synth::SynthStar>> {
    let (ra, dec) = spec
        .split_once(',')
        .and_then(|(a, b)| Some((a.trim().parse::<f64>().ok()?, b.trim().parse::<f64>().ok()?)))
        .context("--sim-sky expects \"RA,Dec\" in degrees")?;
    let exe = match astap {
        Some(p) => p.to_owned(),
        None => {
            astro_solve::solver::AstapSolver::find()
                .context("--sim-sky needs ASTAP and its star database (--astap)")?
                .executable
        }
    };
    let dir = exe.parent().context("ASTAP path has no folder")?;
    let db = astro_solve::stardb::StarDatabase::open(dir)?;
    let scale = config.pixel_scale_arcsec;
    let (cx, cy) = ((w as f64 - 1.0) / 2.0, (h as f64 - 1.0) / 2.0);
    let wcs = astro_solve::Wcs::simple(ra, dec, cx, cy, scale, 0.0);
    let margin = w.max(h) as f64;
    let radius = ((w as f64 + 2.0 * margin).hypot(h as f64 + 2.0 * margin) / 2.0 * scale / 3600.0).min(10.0);
    let stars: Vec<_> = db
        .cone(ra, dec, radius, 14.0)?
        .iter()
        .filter_map(|s| {
            let (x, y) = wcs.sky_to_pixel(s.ra_deg, s.dec_deg)?;
            (x > -margin && y > -margin && x < w as f64 + margin && y < h as f64 + margin)
                .then(|| astro_core::synth::SynthStar { x, y, flux_e_per_s: 1.0e7 * 10f64.powf(-0.4 * s.mag) })
        })
        .collect();
    info!("simulated sky: {} real stars around RA {ra}° Dec {dec}° from ASTAP {}", stars.len(), db.name());
    Ok(stars)
}
