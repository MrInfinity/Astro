//! Simulated rig: a shared [`SimWorld`] (sky + mount pointing over time) seen by a
//! [`SimCamera`], driven by a [`SimMount`], and guided by the fake PHD2 server in `astro-guide`.
//!
//! Time runs `time_scale` times faster than the wall clock so a 180 s exposure can take
//! 0.18 s in a test. All pointing quantities are in main-camera pixels; +x is RA.
//!
//! Pointing model (per mode, continuous across mode changes):
//! * **untracked**: stars move at the sidereal rate in x;
//! * **tracking** (unguided tracker): periodic error in RA plus a slow polar-misalignment drift;
//! * **guiding**: the drift is corrected; a residual with `guide_rms_px` remains, held for each
//!   guide step so the camera and the guider see the same error.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use astro_core::rng::Rng;
use astro_core::synth::{
    ExposureSpec, Illumination, SensorModel, SkyModel, StarFieldParams, SynthStar, random_star_field, render,
};
use astro_core::{FrameKind, FrameMeta};
use async_trait::async_trait;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::{
    Camera, CapturedFrame, ConnectionState, Device, DeviceError, DeviceInfo, DeviceKind, ExposureRequest, Mount,
    MountCapabilities, Result, SensorInfo, StateCell,
};

/// Configuration of the simulated rig. Defaults approximate a D5600 on a RedCat 51
/// (250 mm, f/4.9, 3.89 µm pixels → 3.21″/px) on a star tracker, cropped for speed.
#[derive(Clone, Debug)]
pub struct SimConfig {
    pub time_scale: f64,
    pub sensor: SensorModel,
    pub sky: SkyModel,
    pub stars: Vec<SynthStar>,
    pub pixel_um: f64,
    pub focal_mm: f64,
    pub aperture_mm: f64,
    pub pixel_scale_arcsec: f64,
    pub pe_amplitude_px: f64,
    pub pe_period_s: f64,
    pub drift_px_per_s: (f64, f64),
    pub guide_rms_px: f64,
    pub guide_step_s: f64,
    /// Main-camera pixels per guide-camera pixel (for converting PHD2 dither amounts).
    pub main_px_per_guide_px: f64,
    pub seed: u64,
}

impl SimConfig {
    /// The reference rig at a reduced size (`width × height`) so frames render quickly.
    pub fn redcat_d5600(width: usize, height: usize, time_scale: f64) -> Self {
        let (pixel_um, focal_mm) = (3.89, 250.0);
        let pixel_scale = 206.265 * pixel_um / focal_mm;
        Self {
            time_scale,
            sensor: SensorModel::dslr_like(width, height),
            sky: SkyModel { psf_fwhm_px: 2.8, ..SkyModel::default() },
            stars: random_star_field(&StarFieldParams::for_sensor(width, height, 200.0, width * height / 800, 42)),
            pixel_um,
            focal_mm,
            aperture_mm: 51.0,
            pixel_scale_arcsec: pixel_scale,
            // Star Adventurer-class periodic error: ±10″ over 10 minutes.
            pe_amplitude_px: 10.0 / pixel_scale,
            pe_period_s: 600.0,
            drift_px_per_s: (0.0, 0.004),
            guide_rms_px: 0.35,
            guide_step_s: 2.0,
            // SSAG 5.2 µm on a 240 mm guide scope: 4.47″/px.
            main_px_per_guide_px: (206.265 * 5.2 / 240.0) / pixel_scale,
            seed: 7,
        }
    }

    pub fn sidereal_px_per_s(&self) -> f64 {
        15.041 / self.pixel_scale_arcsec
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointingMode {
    Untracked,
    Tracking,
    Guiding,
}

#[derive(Debug)]
struct WorldState {
    mode: PointingMode,
    since_s: f64,
    start: (f64, f64),
    dither: (f64, f64),
    transparency: f64,
    exposures: u64,
}

/// Shared simulated sky and mount.
#[derive(Debug)]
pub struct SimWorld {
    pub config: SimConfig,
    epoch: Instant,
    state: Mutex<WorldState>,
}

impl SimWorld {
    pub fn new(config: SimConfig) -> Arc<Self> {
        Arc::new(Self {
            config,
            epoch: Instant::now(),
            state: Mutex::new(WorldState {
                mode: PointingMode::Tracking,
                since_s: 0.0,
                start: (0.0, 0.0),
                dither: (0.0, 0.0),
                transparency: 1.0,
                exposures: 0,
            }),
        })
    }

    /// Simulated seconds since the world was created.
    pub fn now_s(&self) -> f64 {
        self.epoch.elapsed().as_secs_f64() * self.config.time_scale
    }

    /// Wall-clock duration of `sim_s` simulated seconds.
    pub fn real(&self, sim_s: f64) -> Duration {
        Duration::from_secs_f64((sim_s / self.config.time_scale).max(0.0))
    }

    fn state(&self) -> std::sync::MutexGuard<'_, WorldState> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Guiding residual (main px) for the guide step containing `t`.
    pub fn guide_residual(&self, t: f64) -> (f64, f64) {
        let step = (t / self.config.guide_step_s).floor().max(0.0) as u64;
        let mut rng = Rng::with_stream(self.config.seed, step);
        let k = self.config.guide_rms_px / std::f64::consts::SQRT_2;
        (rng.gaussian() * k, rng.gaussian() * k)
    }

    fn drift(&self, mode: PointingMode, since: f64, t: f64) -> (f64, f64) {
        let c = &self.config;
        let dt = t - since;
        match mode {
            PointingMode::Untracked => (c.sidereal_px_per_s() * dt, 0.0),
            PointingMode::Tracking => {
                let w = std::f64::consts::TAU / c.pe_period_s;
                (
                    c.pe_amplitude_px * ((w * t).sin() - (w * since).sin()) + c.drift_px_per_s.0 * dt,
                    c.drift_px_per_s.1 * dt,
                )
            }
            PointingMode::Guiding => (0.0, 0.0),
        }
    }

    /// Pointing offset (main-camera pixels) at simulated time `t`.
    pub fn offset_at(&self, t: f64) -> (f64, f64) {
        let s = self.state();
        let d = self.drift(s.mode, s.since_s, t);
        let r = if s.mode == PointingMode::Guiding { self.guide_residual(t) } else { (0.0, 0.0) };
        (s.start.0 + s.dither.0 + d.0 + r.0, s.start.1 + s.dither.1 + d.1 + r.1)
    }

    pub fn mode(&self) -> PointingMode {
        self.state().mode
    }

    /// Switch pointing mode, keeping the pointing continuous.
    pub fn set_mode(&self, mode: PointingMode) {
        let t = self.now_s();
        let mut s = self.state();
        if s.mode == mode {
            return;
        }
        let d = self.drift(s.mode, s.since_s, t);
        s.start = (s.start.0 + d.0, s.start.1 + d.1);
        s.mode = mode;
        s.since_s = t;
    }

    /// Shift the pointing by a dither (main-camera pixels).
    pub fn dither(&self, dx: f64, dy: f64) {
        let mut s = self.state();
        s.dither = (s.dither.0 + dx, s.dither.1 + dy);
    }

    pub fn dither_total(&self) -> (f64, f64) {
        self.state().dither
    }

    /// 1 = clear sky; lower values simulate clouds.
    pub fn set_transparency(&self, t: f64) {
        self.state().transparency = t.clamp(0.0, 1.0);
    }

    pub fn transparency(&self) -> f64 {
        self.state().transparency
    }

    fn next_exposure_seed(&self) -> u64 {
        let mut s = self.state();
        s.exposures += 1;
        self.config.seed.wrapping_mul(1_000_003).wrapping_add(s.exposures)
    }
}

// ---------------------------------------------------------------- camera

/// Simulated DSLR. Renders frames from the [`SimWorld`] on a blocking thread.
pub struct SimCamera {
    world: Arc<SimWorld>,
    state: StateCell,
    busy: tokio::sync::Mutex<()>,
}

impl SimCamera {
    pub fn new(world: Arc<SimWorld>) -> Self {
        Self { world, state: StateCell::default(), busy: tokio::sync::Mutex::new(()) }
    }
}

#[async_trait]
impl Device for SimCamera {
    fn info(&self) -> DeviceInfo {
        DeviceInfo {
            id: "sim-camera".into(),
            name: "Simulated DSLR (D5600-like)".into(),
            driver: "sim".into(),
            kind: DeviceKind::Camera,
            capabilities: vec!["bulb".into(), "cfa".into()],
        }
    }

    async fn connect(&self) -> Result<()> {
        self.state.set(ConnectionState::Connected);
        Ok(())
    }

    async fn disconnect(&self) -> Result<()> {
        self.state.set(ConnectionState::Disconnected);
        Ok(())
    }

    fn state(&self) -> watch::Receiver<ConnectionState> {
        self.state.subscribe()
    }
}

/// Number of pointing samples per exposure (enough to show trailing smoothly).
const PATH_SAMPLES: usize = 16;

#[async_trait]
impl Camera for SimCamera {
    fn sensor(&self) -> SensorInfo {
        let s = &self.world.config.sensor;
        SensorInfo {
            width: s.width,
            height: s.height,
            pixel_um: self.world.config.pixel_um,
            cfa: s.cfa,
            bit_depth: 14,
            iso_values: vec![100, 200, 400, 800, 1600, 3200, 6400],
            min_exposure_s: 1.0 / 4000.0,
            max_exposure_s: 3600.0,
        }
    }

    async fn expose(&self, req: ExposureRequest, cancel: CancellationToken) -> Result<CapturedFrame> {
        if !self.state.is_connected() {
            return Err(DeviceError::NotConnected);
        }
        if !(req.duration_s >= 0.0 && req.duration_s <= 3600.0) {
            return Err(DeviceError::Invalid(format!("exposure {} s out of range", req.duration_s)));
        }
        let _guard = self.busy.try_lock().map_err(|_| DeviceError::Busy("an exposure is already running".into()))?;
        self.state.set(ConnectionState::Busy { activity: format!("exposing {} s", req.duration_s) });
        let started = jiff::Timestamp::now();
        let t0 = self.world.now_s();

        let wait = tokio::time::sleep(self.world.real(req.duration_s));
        let outcome = tokio::select! {
            _ = wait => Ok(()),
            _ = cancel.cancelled() => Err(DeviceError::Cancelled),
        };
        if let Err(e) = outcome {
            self.state.set(ConnectionState::Connected);
            return Err(e);
        }

        let world = self.world.clone();
        let duration = req.duration_s;
        let kind = req.kind;
        let seed = world.next_exposure_seed();
        let image = tokio::task::spawn_blocking(move || {
            let c = &world.config;
            let samples = if duration > 0.0 { PATH_SAMPLES } else { 1 };
            let path: Vec<(f64, f64)> =
                (0..samples).map(|i| world.offset_at(t0 + duration * i as f64 / (samples.max(2) - 1) as f64)).collect();
            let (illumination, exposure_s) = match kind {
                FrameKind::Light => (Illumination::Sky, duration),
                FrameKind::Dark | FrameKind::DarkFlat => (Illumination::Dark, duration),
                FrameKind::Bias => (Illumination::Dark, 0.0),
                // A panel giving ~25 ke⁻/s at the centre: 0.5 s lands near half well.
                FrameKind::Flat => (Illumination::Flat { level_e: 25_000.0 * duration }, duration),
            };
            let sky = SkyModel { transparency: world.transparency(), ..c.sky.clone() };
            let spec = ExposureSpec { exposure_s, path, illumination, seed, noise: true };
            render(&c.sensor, &sky, &c.stars, &spec)
        })
        .await
        .map_err(|e| DeviceError::Failed(format!("render task failed: {e}")))?;
        self.state.set(ConnectionState::Connected);

        let c = &self.world.config;
        let meta = FrameMeta {
            kind: Some(req.kind),
            date_obs: Some(started.strftime("%Y-%m-%dT%H:%M:%S%.3f").to_string()),
            exposure_s: Some(req.duration_s),
            iso: Some(req.iso.unwrap_or(800)),
            cfa: c.sensor.cfa,
            focal_mm: Some(c.focal_mm),
            aperture_mm: Some(c.aperture_mm),
            f_number: Some(c.focal_mm / c.aperture_mm),
            pixel_um: Some(c.pixel_um),
            instrument: Some("Simulated DSLR".into()),
            telescope: Some("Simulated RedCat 51".into()),
            black_level_adu: Some(c.sensor.bias_adu),
            white_level_adu: Some(c.sensor.saturation_adu),
            ..Default::default()
        };
        Ok(CapturedFrame { image, meta })
    }
}

// ----------------------------------------------------------------- mount

/// Simulated star tracker: RA-only tracking, no GoTo, guided through ST-4 by PHD2.
pub struct SimMount {
    world: Arc<SimWorld>,
    state: StateCell,
}

impl SimMount {
    pub fn new(world: Arc<SimWorld>) -> Self {
        Self { world, state: StateCell::default() }
    }
}

#[async_trait]
impl Device for SimMount {
    fn info(&self) -> DeviceInfo {
        DeviceInfo {
            id: "sim-mount".into(),
            name: "Simulated star tracker".into(),
            driver: "sim".into(),
            kind: DeviceKind::Mount,
            capabilities: vec!["tracking".into(), "ra-only".into(), "st4".into()],
        }
    }

    async fn connect(&self) -> Result<()> {
        self.state.set(ConnectionState::Connected);
        Ok(())
    }

    async fn disconnect(&self) -> Result<()> {
        self.state.set(ConnectionState::Disconnected);
        Ok(())
    }

    fn state(&self) -> watch::Receiver<ConnectionState> {
        self.state.subscribe()
    }
}

#[async_trait]
impl Mount for SimMount {
    fn capabilities(&self) -> MountCapabilities {
        MountCapabilities { can_slew: false, can_pulse_guide: false, can_set_tracking: true, ra_only: true }
    }

    fn tracking(&self) -> bool {
        self.world.mode() != PointingMode::Untracked
    }

    async fn set_tracking(&self, on: bool) -> Result<()> {
        if !self.state.is_connected() {
            return Err(DeviceError::NotConnected);
        }
        match (on, self.world.mode()) {
            (false, _) => self.world.set_mode(PointingMode::Untracked),
            (true, PointingMode::Untracked) => self.world.set_mode(PointingMode::Tracking),
            (true, _) => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn small_world(time_scale: f64) -> Arc<SimWorld> {
        let mut c = SimConfig::redcat_d5600(160, 120, time_scale);
        c.stars = vec![SynthStar { x: 60.0, y: 50.0, flux_e_per_s: 5_000.0 }];
        c.sensor.hot_pixel_fraction = 0.0;
        SimWorld::new(c)
    }

    fn brightest(img: &astro_core::Image) -> (usize, usize) {
        let (i, _) = img.data().iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)).unwrap();
        (i % img.width(), i / img.width())
    }

    fn light(s: f64) -> ExposureRequest {
        ExposureRequest { duration_s: s, kind: FrameKind::Light, iso: None, gain: None }
    }

    #[tokio::test]
    async fn requires_connection_and_produces_frames() {
        let cam = SimCamera::new(small_world(10_000.0));
        assert!(matches!(cam.expose(light(30.0), CancellationToken::new()).await, Err(DeviceError::NotConnected)));
        cam.connect().await.unwrap();
        let f = cam.expose(light(30.0), CancellationToken::new()).await.unwrap();
        assert_eq!((f.image.width(), f.image.height()), (160, 120));
        assert_eq!(f.meta.kind, Some(FrameKind::Light));
        assert_eq!(cam.state.get(), ConnectionState::Connected);
    }

    #[tokio::test]
    async fn exposure_can_be_cancelled() {
        let cam = SimCamera::new(small_world(1.0));
        cam.connect().await.unwrap();
        let cancel = CancellationToken::new();
        let c2 = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            c2.cancel();
        });
        let start = Instant::now();
        assert!(matches!(cam.expose(light(600.0), cancel).await, Err(DeviceError::Cancelled)));
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn dither_moves_the_star() {
        let world = small_world(10_000.0);
        world.set_mode(PointingMode::Guiding);
        let cam = SimCamera::new(world.clone());
        cam.connect().await.unwrap();
        let a = brightest(&cam.expose(light(1.0), CancellationToken::new()).await.unwrap().image);
        world.dither(12.0, -7.0);
        let b = brightest(&cam.expose(light(1.0), CancellationToken::new()).await.unwrap().image);
        let (dx, dy) = (b.0 as f64 - a.0 as f64, b.1 as f64 - a.1 as f64);
        assert!((dx - 12.0).abs() <= 1.5 && (dy + 7.0).abs() <= 1.5, "moved by {dx},{dy}");
    }

    #[test]
    fn mode_changes_keep_pointing_continuous() {
        let world = small_world(1.0);
        let t = world.now_s();
        let before = world.offset_at(t);
        world.set_mode(PointingMode::Untracked);
        let after = world.offset_at(world.now_s());
        assert!((after.0 - before.0).abs() < 0.1 && (after.1 - before.1).abs() < 0.1);
    }

    #[test]
    fn untracked_trails_at_sidereal_rate() {
        let world = small_world(1.0);
        world.set_mode(PointingMode::Untracked);
        let t = world.now_s();
        let rate = world.config.sidereal_px_per_s();
        let (a, b) = (world.offset_at(t), world.offset_at(t + 10.0));
        assert!(((b.0 - a.0) - 10.0 * rate).abs() < 1e-9);
        assert!((4.0..5.5).contains(&rate), "≈4.7 px/s at 3.21″/px, got {rate}");
    }

    #[tokio::test]
    async fn mount_is_ra_only_tracker() {
        let world = small_world(1.0);
        let mount = SimMount::new(world.clone());
        assert!(mount.capabilities().ra_only && !mount.capabilities().can_slew);
        mount.connect().await.unwrap();
        mount.set_tracking(false).await.unwrap();
        assert!(!mount.tracking());
        mount.set_tracking(true).await.unwrap();
        assert_eq!(world.mode(), PointingMode::Tracking);
    }
}
