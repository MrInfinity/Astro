//! A fake PHD2 that speaks the event-server protocol and guides the simulated mount.
//!
//! Supported methods: `get_app_state`, `get_connected`, `get_pixel_scale`, `guide`,
//! `dither`, `stop_capture`, `set_paused`, `loop`. Events: `Version`, `AppState`,
//! `StartGuiding`, `GuideStep`, `StarLost`, `SettleBegin`, `Settling`, `SettleDone`,
//! `GuidingDithered`, `GuidingStopped`, `Paused`, `Resumed`.
//!
//! Fault injection ([`FakePhd2::inject_star_lost`], [`FakePhd2::recover`]) lets tests and
//! demos exercise the capture gate.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use astro_core::rng::Rng;
use astro_devices::sim::{PointingMode, SimWorld};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;

use crate::Settle;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AppState {
    Stopped,
    Looping,
    Guiding,
    Paused,
    LostLock,
}

impl AppState {
    fn name(self) -> &'static str {
        match self {
            Self::Stopped => "Stopped",
            Self::Looping => "Looping",
            Self::Guiding => "Guiding",
            Self::Paused => "Paused",
            Self::LostLock => "LostLock",
        }
    }
}

struct FakeState {
    app: AppState,
    frame: u64,
    guide_start_s: f64,
    star_lost: bool,
    settle_generation: u64,
}

struct Shared {
    world: Arc<SimWorld>,
    events: broadcast::Sender<String>,
    state: Mutex<FakeState>,
    rng: Mutex<Rng>,
    pixel_scale: f64,
    shutdown: CancellationToken,
}

impl Shared {
    fn state(&self) -> std::sync::MutexGuard<'_, FakeState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn emit(&self, name: &str, fields: Value) {
        let mut obj = Map::new();
        obj.insert("Event".into(), name.into());
        let ts =
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
        obj.insert("Timestamp".into(), ts.into());
        obj.insert("Host".into(), "astro-app-sim".into());
        obj.insert("Inst".into(), 1.into());
        if let Value::Object(m) = fields {
            obj.extend(m);
        }
        let _ = self.events.send(Value::Object(obj).to_string());
    }

    fn set_app(&self, app: AppState) {
        let changed = {
            let mut s = self.state();
            let changed = s.app != app;
            s.app = app;
            changed
        };
        // Couple the guider to the simulated mount: only active guiding removes drift.
        let mode = self.world.mode();
        if app == AppState::Guiding {
            self.world.set_mode(PointingMode::Guiding);
        } else if mode == PointingMode::Guiding {
            self.world.set_mode(PointingMode::Tracking);
        }
        if changed {
            self.emit("AppState", json!({ "State": app.name() }));
        }
    }

    fn uniform(&self, amount: f64) -> f64 {
        self.rng.lock().unwrap_or_else(|e| e.into_inner()).range(-amount, amount)
    }
}

/// Running fake PHD2 server.
pub struct FakePhd2 {
    addr: SocketAddr,
    shared: Arc<Shared>,
}

impl Drop for FakePhd2 {
    fn drop(&mut self) {
        self.shared.shutdown.cancel();
    }
}

fn parse_settle(v: Option<&Value>) -> Settle {
    let d = Settle::default();
    let Some(v) = v else { return d };
    let g = |k: &str, def: f64| v.get(k).and_then(Value::as_f64).unwrap_or(def);
    Settle { pixels: g("pixels", d.pixels), time: g("time", d.time), timeout: g("timeout", d.timeout) }
}

/// Named or positional parameter.
fn param<'a>(params: &'a Value, name: &str, index: usize) -> Option<&'a Value> {
    params.get(name).or_else(|| params.as_array().and_then(|a| a.get(index)))
}

impl FakePhd2 {
    /// Listen on `bind` (use port 0 for an ephemeral port).
    pub async fn start(bind: SocketAddr, world: Arc<SimWorld>) -> std::io::Result<Self> {
        let listener = TcpListener::bind(bind).await?;
        let addr = listener.local_addr()?;
        let c = &world.config;
        let pixel_scale = c.pixel_scale_arcsec * c.main_px_per_guide_px;
        let shared = Arc::new(Shared {
            events: broadcast::channel(1024).0,
            state: Mutex::new(FakeState {
                app: AppState::Stopped,
                frame: 0,
                guide_start_s: 0.0,
                star_lost: false,
                settle_generation: 0,
            }),
            rng: Mutex::new(Rng::new(c.seed ^ 0x9D2)),
            pixel_scale,
            shutdown: CancellationToken::new(),
            world,
        });

        let accept_shared = shared.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = accept_shared.shutdown.cancelled() => break,
                    conn = listener.accept() => match conn {
                        Ok((stream, _)) => { tokio::spawn(serve(stream, accept_shared.clone())); }
                        Err(e) => tracing::warn!("fake PHD2 accept failed: {e}"),
                    },
                }
            }
        });
        tokio::spawn(guide_loop(shared.clone()));
        Ok(Self { addr, shared })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Simulate losing the guide star (clouds, a tree, dew on the guide scope).
    pub fn inject_star_lost(&self) {
        let guiding = {
            let mut s = self.shared.state();
            s.star_lost = true;
            s.app == AppState::Guiding
        };
        if guiding {
            self.shared.set_app(AppState::LostLock);
        }
    }

    /// The star is back: resume guiding if we were.
    pub fn recover(&self) {
        let lost = {
            let mut s = self.shared.state();
            s.star_lost = false;
            s.app == AppState::LostLock
        };
        if lost {
            self.shared.set_app(AppState::Guiding);
        }
    }
}

async fn guide_loop(shared: Arc<Shared>) {
    let step = shared.world.config.guide_step_s;
    let ratio = shared.world.config.main_px_per_guide_px;
    loop {
        tokio::select! {
            _ = shared.shutdown.cancelled() => return,
            _ = tokio::time::sleep(shared.world.real(step)) => {}
        }
        let now = shared.world.now_s();
        let (app, frame, start, lost) = {
            let mut s = shared.state();
            if matches!(s.app, AppState::Guiding | AppState::LostLock | AppState::Looping) {
                s.frame += 1;
            }
            (s.app, s.frame, s.guide_start_s, s.star_lost)
        };
        match app {
            AppState::LostLock | AppState::Guiding if lost => {
                shared.emit(
                    "StarLost",
                    json!({ "Frame": frame, "Time": now - start, "StarMass": 0.0, "SNR": 0.0,
                    "AvgDist": 0.0, "ErrorCode": 1, "Status": "Star lost - low SNR" }),
                );
            }
            AppState::Guiding => {
                let (rx, ry) = shared.world.guide_residual(now);
                let (ra, dec) = (rx / ratio, ry / ratio);
                shared.emit("GuideStep", json!({
                    "Frame": frame, "Time": now - start, "Mount": "Simulated ST-4", "dx": ra, "dy": dec,
                    "RADistanceRaw": ra, "DECDistanceRaw": dec, "RADistanceGuide": ra * 0.7, "DECDistanceGuide": 0.0,
                    "RADuration": (ra.abs() * 100.0).round(), "RADirection": if ra > 0.0 { "West" } else { "East" },
                    "StarMass": 15000.0, "SNR": 45.0, "HFD": 2.3, "AvgDist": ra.hypot(dec),
                }));
            }
            _ => {}
        }
    }
}

/// Emit SettleBegin/Settling/SettleDone for a move of `initial` guide pixels.
async fn settle(shared: Arc<Shared>, initial: f64, criteria: Settle) {
    let generation = {
        let mut s = shared.state();
        s.settle_generation += 1;
        s.settle_generation
    };
    shared.emit("SettleBegin", json!({}));
    let step = shared.world.config.guide_step_s;
    let begin = shared.world.now_s();
    let mut distance = initial.max(0.5);
    let mut in_range_since: Option<f64> = None;
    let mut frames = 0u64;
    loop {
        tokio::select! {
            _ = shared.shutdown.cancelled() => return,
            _ = tokio::time::sleep(shared.world.real(step)) => {}
        }
        let (current, lost, app) = {
            let s = shared.state();
            (s.settle_generation, s.star_lost, s.app)
        };
        if current != generation {
            return; // superseded by a newer guide/dither command
        }
        if lost || app != AppState::Guiding {
            let error = if lost { "Star lost" } else { "Guiding stopped" };
            shared
                .emit("SettleDone", json!({ "Status": 1, "Error": error, "TotalFrames": frames, "DroppedFrames": 0 }));
            return;
        }
        frames += 1;
        let t = shared.world.now_s() - begin;
        // Mount converging back onto the lock position.
        distance = distance * 0.45 + 0.1;
        if distance <= criteria.pixels {
            in_range_since.get_or_insert(t);
        } else {
            in_range_since = None;
        }
        let settled_for = in_range_since.map_or(0.0, |s| t - s);
        shared.emit(
            "Settling",
            json!({ "Distance": distance, "Time": t, "SettleTime": criteria.time, "StarLocked": true }),
        );
        if settled_for >= criteria.time {
            shared.emit("SettleDone", json!({ "Status": 0, "TotalFrames": frames, "DroppedFrames": 0 }));
            return;
        }
        if t >= criteria.timeout {
            shared.emit(
                "SettleDone",
                json!({ "Status": 1, "Error": "timed-out waiting for guider to settle",
                "TotalFrames": frames, "DroppedFrames": 0 }),
            );
            return;
        }
    }
}

fn handle(shared: &Arc<Shared>, method: &str, params: &Value) -> Result<Value, (i64, String)> {
    let app = shared.state().app;
    match method {
        "get_app_state" => Ok(app.name().into()),
        "get_connected" => Ok(true.into()),
        "get_pixel_scale" => Ok(shared.pixel_scale.into()),
        "loop" => {
            if app == AppState::Stopped {
                shared.set_app(AppState::Looping);
            }
            Ok(0.into())
        }
        "guide" => {
            let criteria = parse_settle(params.get("settle"));
            if shared.state().star_lost {
                return Err((1, "no star selected".into()));
            }
            if app != AppState::Guiding {
                {
                    let mut s = shared.state();
                    s.guide_start_s = shared.world.now_s();
                }
                shared.emit("StartGuiding", json!({}));
                shared.set_app(AppState::Guiding);
            }
            tokio::spawn(settle(shared.clone(), 2.0, criteria));
            Ok(0.into())
        }
        "dither" => {
            if app != AppState::Guiding {
                return Err((1, "cannot dither if not guiding".into()));
            }
            let amount = param(params, "amount", 0).and_then(Value::as_f64).ok_or((1, "missing amount".into()))?;
            let ra_only = param(params, "raOnly", 1).and_then(Value::as_bool).unwrap_or(false);
            let criteria = parse_settle(param(params, "settle", 2));
            let dx = shared.uniform(amount);
            let dy = if ra_only { 0.0 } else { shared.uniform(amount) };
            let ratio = shared.world.config.main_px_per_guide_px;
            shared.world.dither(dx * ratio, dy * ratio);
            shared.emit("GuidingDithered", json!({ "dx": dx, "dy": dy }));
            tokio::spawn(settle(shared.clone(), dx.hypot(dy), criteria));
            Ok(0.into())
        }
        "stop_capture" => {
            if matches!(app, AppState::Guiding | AppState::Paused | AppState::LostLock) {
                shared.emit("GuidingStopped", json!({}));
            }
            shared.set_app(AppState::Stopped);
            Ok(0.into())
        }
        "set_paused" => {
            let paused = param(params, "paused", 0).and_then(Value::as_bool).ok_or((1, "expected a boolean".into()))?;
            match (paused, app) {
                (true, AppState::Guiding) => {
                    shared.emit("Paused", json!({}));
                    shared.set_app(AppState::Paused);
                }
                (false, AppState::Paused) => {
                    shared.emit("Resumed", json!({}));
                    shared.set_app(AppState::Guiding);
                }
                _ => {}
            }
            Ok(0.into())
        }
        other => Err((-32601, format!("method not found: {other}"))),
    }
}

async fn serve(stream: TcpStream, shared: Arc<Shared>) {
    let (read, mut write) = stream.into_split();
    let mut events = shared.events.subscribe();
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    let version = json!({ "Event": "Version", "PHDVersion": "2.6.13-sim", "PHDSubver": "", "MsgVersion": 1,
        "Host": "astro-app-sim", "Inst": 1 });
    let _ = tx.send(version.to_string());
    let _ = tx.send(json!({ "Event": "AppState", "State": shared.state().app.name() }).to_string());

    let writer_shutdown = shared.shutdown.clone();
    let writer = tokio::spawn(async move {
        loop {
            let line = tokio::select! {
                _ = writer_shutdown.cancelled() => break,
                Some(l) = rx.recv() => l,
                ev = events.recv() => match ev {
                    Ok(l) => l,
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                },
            };
            if write.write_all(format!("{line}\r\n").as_bytes()).await.is_err() {
                break;
            }
        }
    });

    let mut lines = BufReader::new(read).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let Ok(req) = serde_json::from_str::<Value>(&line) else { continue };
        let method = req.get("method").and_then(Value::as_str).unwrap_or("");
        let params = req.get("params").cloned().unwrap_or(Value::Null);
        let reply = handle(&shared, method, &params);
        if let Some(id) = req.get("id").cloned() {
            let msg = match reply {
                Ok(result) => json!({ "jsonrpc": "2.0", "result": result, "id": id }),
                Err((code, message)) => {
                    json!({ "jsonrpc": "2.0", "error": { "code": code, "message": message }, "id": id })
                }
            };
            let _ = tx.send(msg.to_string());
        }
    }
    writer.abort();
}
