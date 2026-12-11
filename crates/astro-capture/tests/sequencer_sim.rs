//! End-to-end sequencer tests on the simulated rig (sim camera + sim mount + fake PHD2).

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use astro_capture::events::EventBody;
use astro_capture::{
    AlertKind, CaptureEvent, FakeSystemProbe, FrameRecord, Outcome, Rig, RunnerState, Sequence, SequencerConfig,
    SessionLog,
};
use astro_core::synth::{StarFieldParams, random_star_field};
use astro_devices::sim::{SimCamera, SimConfig, SimMount, SimWorld};
use astro_devices::{Camera, CapturedFrame, ConnectionState, Device, DeviceInfo, ExposureRequest, SensorInfo};
use astro_guide::Phd2Client;
use astro_guide::fake::FakePhd2;
use tokio::sync::{broadcast, watch};
use tokio_util::sync::CancellationToken;

const W: usize = 400;
const H: usize = 300;

fn world(time_scale: f64) -> Arc<SimWorld> {
    let mut c = SimConfig::redcat_d5600(W, H, time_scale);
    // A denser, brighter field than the default so relative star counts are stable. The sim
    // frames are CFA-binned and undersampled, so even round stars measure eccentricity ≈ 0.5;
    // the targets below therefore relax the trailing limit to 0.75.
    let mut field = StarFieldParams::for_sensor(W, H, 30.0, 400, 42);
    field.min_flux = 150.0;
    c.stars = random_star_field(&field);
    SimWorld::new(c)
}

async fn camera(world: &Arc<SimWorld>) -> Arc<SimCamera> {
    let cam = Arc::new(SimCamera::new(world.clone()));
    cam.connect().await.unwrap();
    cam
}

fn config(dir: &Path) -> SequencerConfig {
    let mut c = SequencerConfig::new(dir);
    c.probe = Arc::new(FakeSystemProbe::new());
    c.guiding.heartbeat_s = 1.0;
    c.retry_delay_s = 0.05;
    c
}

const SETTLE: &str = r#"{ "pixels": 1.5, "time": 4.0, "timeout": 60.0 }"#;

fn light_target(count: u32, exposure: f64, dither_every: Option<u32>) -> String {
    let dither = dither_every
        .map(|n| format!(r#", "dither": {{ "every_n": {n}, "amount_px": 3.0, "settle": {SETTLE} }}"#))
        .unwrap_or_default();
    format!(
        r#"{{ "type": "target", "name": "M42", "ra_deg": 83.82, "dec_deg": -5.39,
            "instructions": [ {{ "type": "expose", "exposure_s": {exposure}, "iso": 800 }} ],
            "loop_until": {{ "type": "count", "n": {count} }},
            "auto_reject": {{ "max_eccentricity": 0.75 }} {dither} }}"#
    )
}

fn sequence(blocks: &[String]) -> Sequence {
    Sequence::from_json(&format!(r#"{{ "name": "test", "blocks": [{}] }}"#, blocks.join(","))).unwrap()
}

fn files(dir: &Path, ext: &str) -> Vec<std::path::PathBuf> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut v: Vec<_> = rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == ext)).collect();
    v.sort();
    v
}

fn records(dir: &Path) -> Vec<FrameRecord> {
    files(dir, "json").iter().map(|p| serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap()).collect()
}

async fn wait_state(rx: &mut watch::Receiver<RunnerState>, pred: impl Fn(&RunnerState) -> bool, what: &str) {
    tokio::time::timeout(Duration::from_secs(30), rx.wait_for(|s| pred(s)))
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
        .unwrap();
}

async fn finish(seq: &astro_capture::Sequencer) -> RunnerState {
    tokio::time::timeout(Duration::from_secs(60), seq.finished()).await.expect("sequence did not finish")
}

async fn next_event(rx: &mut broadcast::Receiver<CaptureEvent>, pred: impl Fn(&CaptureEvent) -> bool) -> CaptureEvent {
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            match rx.recv().await {
                Ok(ev) if pred(&ev) => return ev,
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => panic!("event channel closed"),
            }
        }
    })
    .await
    .expect("event did not arrive")
}

fn alerts(log: &[CaptureEvent]) -> Vec<AlertKind> {
    log.iter()
        .filter_map(|e| match &e.body {
            EventBody::Alert(a) => Some(a.kind),
            _ => None,
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn guided_light_block_dithers_ra_only_and_records_guide_rms() {
    let dir = tempfile::tempdir().unwrap();
    let world = world(1000.0);
    let phd2 = FakePhd2::start("127.0.0.1:0".parse().unwrap(), world.clone()).await.unwrap();
    let client = Arc::new(Phd2Client::connect(phd2.addr()).await.unwrap());
    let rig =
        Rig { camera: camera(&world).await, mount: Some(Arc::new(SimMount::new(world.clone()))), guider: Some(client) };
    let seq = astro_capture::Sequencer::new(rig, config(dir.path()));
    let blocks = [
        format!(r#"{{ "type": "guide_start", "settle": {SETTLE} }}"#),
        light_target(6, 30.0, Some(2)),
        r#"{ "type": "guide_stop" }"#.to_owned(),
    ];
    seq.start(sequence(&blocks)).unwrap();
    assert_eq!(finish(&seq).await, RunnerState::Finished { outcome: Outcome::Completed });

    let lights = dir.path().join("lights");
    let fits = files(&lights, "fits");
    let recs = records(&lights);
    assert_eq!(fits.len(), 6, "rejections: {:?}", recs.iter().filter_map(|r| r.reason.clone()).collect::<Vec<_>>());
    assert!(recs.iter().all(|r| r.accepted && r.quality.as_ref().is_some_and(|q| q.stars > 20)), "{recs:#?}");
    for f in &fits {
        let name = f.file_name().unwrap().to_string_lossy();
        assert!(name.starts_with("test_light_30s_ISO800_") && name.ends_with("Z.fits"), "{name}");
        let file = astro_io::read(f).unwrap();
        let rms = file.header.get_f64("GUIDERMS").expect("GUIDERMS in header");
        assert!(rms > 0.0 && rms < 5.0, "guide RMS {rms}");
        assert!(file.header.get_f64("GUIDRA").is_some() && file.header.get_f64("GUIDDEC").is_some());
        assert_eq!(file.header.get_str("OBJECT"), Some("M42"));
    }

    let log = SessionLog::read(dir.path().join("log.jsonl")).unwrap();
    let dithers: Vec<_> = log
        .iter()
        .filter_map(|e| match &e.body {
            EventBody::Dither(d) => Some(d.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(dithers.len(), 2, "dither after frames 2 and 4, not after the last");
    assert!(dithers.iter().all(|d| d.ok && d.ra_only), "{dithers:?}");
    let (dx, dy) = world.dither_total();
    assert!(dx != 0.0 && dy == 0.0, "RA-only dithers moved ({dx}, {dy})");
    assert!(log.iter().any(|e| e.type_name() == "sequence.analyzed"));
    assert!(log.iter().any(|e| e.type_name() == "sequence.progress"));
    assert!(alerts(&log).contains(&AlertKind::SequenceFinished));
    assert!(matches!(
        &log.last().unwrap().body,
        EventBody::SequenceState(s) if s.state == RunnerState::Finished { outcome: Outcome::Completed }
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn star_loss_gates_then_pauses_and_resumes_after_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let world = world(1000.0);
    let phd2 = FakePhd2::start("127.0.0.1:0".parse().unwrap(), world.clone()).await.unwrap();
    let client = Arc::new(Phd2Client::connect(phd2.addr()).await.unwrap());
    let rig = Rig { camera: camera(&world).await, mount: None, guider: Some(client) };
    let mut cfg = config(dir.path());
    cfg.guiding.gate_timeout_s = 0.6;
    let seq = astro_capture::Sequencer::new(rig, cfg);
    let mut events = seq.subscribe();
    let mut state = seq.watch_state();
    let blocks = [format!(r#"{{ "type": "guide_start", "settle": {SETTLE} }}"#), light_target(4, 30.0, None)];
    seq.start(sequence(&blocks)).unwrap();

    for _ in 0..2 {
        next_event(&mut events, |e| e.type_name() == "sequence.frame").await;
    }
    phd2.inject_star_lost();
    wait_state(&mut state, |s| matches!(s, RunnerState::WaitingForGuider { .. }), "waiting_for_guider").await;
    wait_state(&mut state, |s| matches!(s, RunnerState::Paused { .. }), "paused after gate timeout").await;
    let RunnerState::Paused { reason } = seq.state() else { panic!() };
    assert!(reason.contains("guide star lost"), "{reason}");

    phd2.recover();
    tokio::time::sleep(Duration::from_millis(100)).await;
    seq.resume().unwrap();
    assert_eq!(finish(&seq).await, RunnerState::Finished { outcome: Outcome::Completed });

    let recs = records(&dir.path().join("lights"));
    assert_eq!(recs.iter().filter(|r| r.accepted).count(), 4);
    let log = SessionLog::read(dir.path().join("log.jsonl")).unwrap();
    let kinds = alerts(&log);
    assert!(kinds.contains(&AlertKind::GuideStarLost) && kinds.contains(&AlertKind::GuidingTimeout), "{kinds:?}");
}

/// Delegates to a sim camera, turning the sky cloudy for one exposure.
struct CloudyCamera {
    inner: Arc<SimCamera>,
    world: Arc<SimWorld>,
    cloudy_call: u32,
    calls: AtomicU32,
}

#[async_trait::async_trait]
impl Device for CloudyCamera {
    fn info(&self) -> DeviceInfo {
        self.inner.info()
    }
    async fn connect(&self) -> astro_devices::Result<()> {
        self.inner.connect().await
    }
    async fn disconnect(&self) -> astro_devices::Result<()> {
        self.inner.disconnect().await
    }
    fn state(&self) -> watch::Receiver<ConnectionState> {
        self.inner.state()
    }
}

#[async_trait::async_trait]
impl Camera for CloudyCamera {
    fn sensor(&self) -> SensorInfo {
        self.inner.sensor()
    }
    async fn expose(&self, req: ExposureRequest, cancel: CancellationToken) -> astro_devices::Result<CapturedFrame> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        self.world.set_transparency(if n == self.cloudy_call { 0.1 } else { 1.0 });
        self.inner.expose(req, cancel).await
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn clouds_flag_the_frame_keep_the_file_and_alert() {
    let dir = tempfile::tempdir().unwrap();
    let world = world(1000.0);
    let cam =
        CloudyCamera { inner: camera(&world).await, world: world.clone(), cloudy_call: 4, calls: AtomicU32::new(0) };
    let rig = Rig { camera: Arc::new(cam), mount: None, guider: None };
    let seq = astro_capture::Sequencer::new(rig, config(dir.path()));
    seq.start(sequence(&[light_target(6, 60.0, None)])).unwrap();
    assert_eq!(finish(&seq).await, RunnerState::Finished { outcome: Outcome::Completed });

    let lights = dir.path().join("lights");
    assert_eq!(files(&lights, "fits").len(), 7, "the rejected frame is kept and replaced");
    let recs = records(&lights);
    let rejected: Vec<_> = recs.iter().filter(|r| !r.accepted).collect();
    assert_eq!(rejected.len(), 1, "{recs:#?}");
    let bad = rejected[0];
    assert_eq!(bad.index, 5);
    assert!(bad.path.exists());
    assert!(bad.reasons.iter().any(|r| r.suggests_clouds()), "{:?}", bad.reasons);
    assert!(bad.reason.as_ref().is_some_and(|r| !r.is_empty()));

    let log = SessionLog::read(dir.path().join("log.jsonl")).unwrap();
    assert!(alerts(&log).contains(&AlertKind::Clouds));
    assert!(log.iter().any(|e| matches!(&e.body, EventBody::FrameCaptured(r) if !r.accepted && r.reason.is_some())));
}

#[tokio::test(flavor = "multi_thread")]
async fn abort_cancels_the_exposure_promptly() {
    let dir = tempfile::tempdir().unwrap();
    let world = world(1.0); // real time: a 600 s exposure really takes 600 s
    let rig = Rig { camera: camera(&world).await, mount: None, guider: None };
    let seq = astro_capture::Sequencer::new(rig, config(dir.path()));
    let mut events = seq.subscribe();
    seq.start(sequence(&[light_target(3, 600.0, None)])).unwrap();
    next_event(&mut events, |e| e.type_name() == "sequence.progress").await;
    tokio::time::sleep(Duration::from_millis(50)).await;

    let t0 = Instant::now();
    seq.abort().unwrap();
    assert_eq!(finish(&seq).await, RunnerState::Finished { outcome: Outcome::Aborted });
    assert!(t0.elapsed() < Duration::from_secs(1), "abort took {:?}", t0.elapsed());
    assert!(files(&dir.path().join("lights"), "fits").is_empty());
    assert!(seq.abort().is_err(), "nothing left to abort");
    let log = SessionLog::read(dir.path().join("log.jsonl")).unwrap();
    assert!(log.iter().any(|e| matches!(&e.body, EventBody::SequenceState(s) if s.state == RunnerState::Stopping)));
}

#[tokio::test(flavor = "multi_thread")]
async fn calibration_prompt_waits_for_resume() {
    let dir = tempfile::tempdir().unwrap();
    let world = world(1000.0);
    let rig = Rig { camera: camera(&world).await, mount: None, guider: None };
    let seq = astro_capture::Sequencer::new(rig, config(dir.path()));
    let mut state = seq.watch_state();
    let block = r#"{ "type": "calibration", "kind": "dark", "count": 2, "exposure_s": 30, "iso": 800,
                     "prompt": "Cover the scope" }"#;
    seq.start(sequence(&[block.to_owned()])).unwrap();
    wait_state(&mut state, |s| matches!(s, RunnerState::WaitingForUser { .. }), "prompt").await;
    assert_eq!(seq.state(), RunnerState::WaitingForUser { prompt: "Cover the scope".into() });
    tokio::time::sleep(Duration::from_millis(300)).await;
    let darks = dir.path().join("darks");
    assert!(files(&darks, "fits").is_empty(), "nothing is taken before resume");
    assert!(seq.pause().is_err(), "pause is not valid while waiting for the user");

    seq.resume().unwrap();
    assert_eq!(finish(&seq).await, RunnerState::Finished { outcome: Outcome::Completed });
    let fits = files(&darks, "fits");
    assert_eq!(fits.len(), 2);
    let h = astro_io::read(&fits[0]).unwrap().header;
    assert_eq!(h.get_str("IMAGETYP"), Some("DARK"));
    assert!(fits[0].file_name().unwrap().to_string_lossy().starts_with("test_dark_30s_ISO800_"));
    let log = SessionLog::read(dir.path().join("log.jsonl")).unwrap();
    assert!(alerts(&log).contains(&AlertKind::UserAction));
}

#[tokio::test(flavor = "multi_thread")]
async fn unguided_mode_runs_without_phd2_and_skips_dithers() {
    let dir = tempfile::tempdir().unwrap();
    let world = world(1000.0);
    let rig = Rig { camera: camera(&world).await, mount: Some(Arc::new(SimMount::new(world.clone()))), guider: None };
    let seq = astro_capture::Sequencer::new(rig, config(dir.path()));
    let blocks = [r#"{ "type": "guide_start" }"#.to_owned(), light_target(3, 30.0, Some(1))];
    seq.start(sequence(&blocks)).unwrap();
    assert_eq!(finish(&seq).await, RunnerState::Finished { outcome: Outcome::Completed });

    let fits = files(&dir.path().join("lights"), "fits");
    assert_eq!(fits.len(), 3);
    assert!(!astro_io::read(&fits[0]).unwrap().header.contains("GUIDERMS"));
    assert!(records(&dir.path().join("lights")).iter().all(|r| r.guide.is_none()));
    let log = SessionLog::read(dir.path().join("log.jsonl")).unwrap();
    let skipped =
        log.iter().filter(|e| matches!(&e.body, EventBody::Log(l) if l.message.contains("dither skipped"))).count();
    assert_eq!(skipped, 2);
    assert_eq!(world.dither_total(), (0.0, 0.0));
}

#[tokio::test(flavor = "multi_thread")]
async fn pause_resume_and_skip_block() {
    let dir = tempfile::tempdir().unwrap();
    let world = world(1000.0);
    let rig = Rig { camera: camera(&world).await, mount: None, guider: None };
    let seq = astro_capture::Sequencer::new(rig, config(dir.path()));
    let mut events = seq.subscribe();
    let mut state = seq.watch_state();
    let forever = r#"{ "type": "target", "name": "M31", "instructions": [ { "type": "expose", "exposure_s": 20 } ],
                       "loop_until": { "type": "forever" } }"#;
    let blocks = [forever.to_owned(), r#"{ "type": "expose", "kind": "light", "exposure_s": 10 }"#.to_owned()];
    assert!(seq.resume().is_err(), "nothing to resume while idle");
    seq.start(sequence(&blocks)).unwrap();
    assert!(seq.start(sequence(&blocks)).is_err(), "already running");

    next_event(&mut events, |e| e.type_name() == "sequence.frame").await;
    let ev = next_event(&mut events, |e| e.type_name() == "sequence.exposure").await;
    match &ev.body {
        EventBody::ExposureStarted(x) => assert_eq!(x.duration_s, 20.0),
        other => panic!("unexpected {other:?}"),
    }
    seq.pause().unwrap();
    assert!(seq.pause_pending());
    // Cancelling and re-requesting a pending pause both work.
    seq.resume().unwrap();
    assert!(!seq.pause_pending());
    seq.pause().unwrap();
    next_event(&mut events, |e| matches!(&e.body, EventBody::PausePending(p) if p.pending)).await;
    wait_state(&mut state, |s| matches!(s, RunnerState::Paused { .. }), "paused").await;
    assert!(!seq.pause_pending(), "the pause took effect");
    assert!(seq.exposure().is_none(), "no exposure while paused");
    let before = files(&dir.path().join("lights"), "fits").len();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(files(&dir.path().join("lights"), "fits").len(), before, "no frames while paused");
    seq.resume().unwrap();
    next_event(&mut events, |e| e.type_name() == "sequence.frame").await;
    seq.skip_block().unwrap();
    assert_eq!(finish(&seq).await, RunnerState::Finished { outcome: Outcome::Completed });

    let log = SessionLog::read(dir.path().join("log.jsonl")).unwrap();
    assert!(log.iter().any(|e| matches!(&e.body, EventBody::Log(l) if l.message.contains("skipped"))));
    // The second block ran after the skip.
    assert!(log.iter().any(|e| matches!(&e.body, EventBody::FrameCaptured(r) if r.block == 1)));
}
