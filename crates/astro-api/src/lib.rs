//! HTTP + WebSocket API served by `astrod` (`/api/v1`).
//!
//! M0 surface: health/system info, device list and connect/disconnect, single exposures
//! with a JPEG preview of the last frame, PHD2 guide/stop/dither, and a WebSocket event
//! stream. The web UI is served from the same origin so the laptop and the phone use one app.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path as FsPath, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use astro_core::preview::auto_preview;
use astro_core::stats::stats;
use astro_core::{FrameMeta, Header};
use astro_devices::{AnyDevice, ConnectionState, DeviceInfo, ExposureRequest};
use astro_guide::{Phd2Client, Phd2Event, Settle};
use astro_io::{Compression, SampleFormat, WriteOptions};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;
use tower_http::services::{ServeDir, ServeFile};

pub mod auth;
pub mod capture;
pub mod jobs;
pub mod library;
pub mod nightscape;
pub mod notify;
pub mod planetary;
pub mod process;
pub mod publish;
pub mod sky;
pub mod sync;
pub mod tls;

/// Shared server state.
pub struct AppState {
    devices: Vec<AnyDevice>,
    events: broadcast::Sender<String>,
    started: Instant,
    capture_dir: PathBuf,
    last_frames: Mutex<HashMap<String, Arc<LastFrame>>>,
    frame_seq: std::sync::atomic::AtomicU64,
    guider: tokio::sync::RwLock<Option<Arc<Phd2Client>>>,
    jobs: std::sync::OnceLock<Arc<jobs::JobManager>>,
    library: std::sync::OnceLock<library::LibraryState>,
    catalog: std::sync::OnceLock<astro_sky::Catalog>,
    sequence: Mutex<Option<capture::Running>>,
    preview: Mutex<process::PreviewState>,
    solver: std::sync::OnceLock<Arc<dyn astro_solve::PlateSolver>>,
    pub(crate) auth: std::sync::OnceLock<auth::Auth>,
    pub(crate) tls_ca_pem: std::sync::OnceLock<String>,
    pub(crate) notifier: std::sync::OnceLock<Arc<notify::Notifier>>,
    pub(crate) solve_cancel: Mutex<Option<Arc<std::sync::atomic::AtomicBool>>>,
    pub(crate) sync: sync::SyncState,
    pub(crate) planetary: planetary::PlanetaryState,
    pub(crate) nightscape: nightscape::NightscapeState,
    pub(crate) publisher: std::sync::OnceLock<publish::Publisher>,
    /// Latest sequence frame as JPEG (counter, bytes).
    pub(crate) sequence_preview: Mutex<Option<(u64, Arc<Vec<u8>>)>>,
    /// Listening on all interfaces (phones can connect).
    pub(crate) lan: bool,
    pub simulation: bool,
}

struct LastFrame {
    jpeg: Vec<u8>,
    summary: FrameSummary,
}

#[derive(Clone, Serialize)]
pub struct FrameSummary {
    pub camera: String,
    pub seq: u64,
    pub width: usize,
    pub height: usize,
    pub median_adu: f32,
    pub noise_adu: f64,
    pub max_adu: f32,
    pub meta: FrameMeta,
    pub path: Option<String>,
}

impl AppState {
    pub fn new(devices: Vec<AnyDevice>, capture_dir: PathBuf, simulation: bool) -> Arc<Self> {
        Arc::new(Self {
            devices,
            events: broadcast::channel(512).0,
            started: Instant::now(),
            capture_dir,
            last_frames: Mutex::default(),
            frame_seq: std::sync::atomic::AtomicU64::new(0),
            guider: tokio::sync::RwLock::new(None),
            jobs: std::sync::OnceLock::new(),
            library: std::sync::OnceLock::new(),
            catalog: std::sync::OnceLock::new(),
            sequence: Mutex::new(None),
            preview: Mutex::default(),
            solver: std::sync::OnceLock::new(),
            auth: std::sync::OnceLock::new(),
            tls_ca_pem: std::sync::OnceLock::new(),
            notifier: std::sync::OnceLock::new(),
            solve_cancel: Mutex::new(None),
            sync: sync::SyncState::default(),
            planetary: planetary::PlanetaryState::default(),
            nightscape: nightscape::NightscapeState::default(),
            publisher: std::sync::OnceLock::new(),
            sequence_preview: Mutex::new(None),
            lan: false,
            simulation,
        })
    }

    /// Like [`AppState::new`], for a server listening on the LAN.
    pub fn new_lan(devices: Vec<AnyDevice>, capture_dir: PathBuf, simulation: bool) -> Arc<Self> {
        let mut s = Arc::into_inner(Self::new(devices, capture_dir, simulation)).expect("fresh state");
        s.lan = true;
        Arc::new(s)
    }

    /// Forward alerts to ntfy / a webhook as configured in `settings_file`.
    pub fn enable_notify(self: &Arc<Self>, settings_file: &FsPath) -> std::io::Result<()> {
        let n = notify::Notifier::open(settings_file)?;
        n.spawn(self);
        let _ = self.notifier.set(n);
        Ok(())
    }

    /// Enable gallery publishing: settings in `settings_file`, bundles built under `bundles_dir`.
    pub fn enable_publish(&self, settings_file: &FsPath, bundles_dir: &FsPath) -> std::io::Result<()> {
        let _ = self.publisher.set(publish::Publisher::open(settings_file, bundles_dir)?);
        Ok(())
    }

    /// Require pairing for requests that don't come from this machine. Paired devices are kept
    /// in `devices_file`; `port` and `tls` go into the pairing URL.
    pub fn enable_auth(&self, devices_file: &FsPath, port: u16, tls: Option<&tls::TlsMaterial>) -> std::io::Result<()> {
        let mut a = auth::Auth::open(devices_file, port, tls.is_some())?;
        if let Some(t) = tls {
            a.cert_fingerprint = Some(t.ca_fingerprint.clone());
            a.server_fingerprint = Some(t.server_fingerprint.clone());
            let _ = self.tls_ca_pem.set(t.ca_pem.clone());
        }
        let _ = self.auth.set(a);
        Ok(())
    }

    /// Run background jobs with `worker` (see [`jobs::default_worker_path`]); specs and logs
    /// go to `dir`. Must be called inside a Tokio runtime.
    pub fn enable_jobs(self: &Arc<Self>, worker: PathBuf, dir: PathBuf) {
        let me = Arc::downgrade(self);
        let publish: jobs::Publish = Arc::new(move |kind, info| {
            let Some(me) = me.upgrade() else { return };
            me.publish(kind, info);
            if let Some(l) = me.library() {
                l.on_job(info);
            }
        });
        let mgr = jobs::JobManager::new(worker, dir, publish);
        mgr.start();
        let _ = self.jobs.set(mgr);
    }

    pub fn jobs(&self) -> Option<&Arc<jobs::JobManager>> {
        self.jobs.get()
    }

    /// Open (or create) the library at `root`.
    pub fn enable_library(&self, root: &FsPath) -> Result<(), String> {
        let lib = astro_library::Library::open(root).map_err(|e| e.to_string())?;
        self.library.set(library::LibraryState::new(lib)).map_err(|_| "library already open".to_string())
    }

    pub fn library(&self) -> Option<&library::LibraryState> {
        self.library.get()
    }

    /// Load an object catalog (OpenNGC CSV) for name lookup and search.
    pub fn enable_catalog(&self, path: &FsPath) -> Result<usize, String> {
        let cat = sky::load_catalog(path)?;
        let n = cat.len();
        self.catalog.set(cat).map_err(|_| "catalog already loaded".to_string())?;
        Ok(n)
    }

    pub fn catalog(&self) -> Option<&astro_sky::Catalog> {
        self.catalog.get()
    }

    /// Use a plate solver (see [`sky::find_solver`]).
    pub fn set_solver(&self, solver: Arc<dyn astro_solve::PlateSolver>) {
        let _ = self.solver.set(solver);
    }

    pub fn solver(&self) -> Option<Arc<dyn astro_solve::PlateSolver>> {
        self.solver.get().cloned()
    }

    /// Publish an event to every WebSocket client: `{"type", "ts", "data"}`.
    /// Publish an already-serialized `{type, ts, data}` event.
    pub(crate) fn publish_raw(&self, text: String) {
        let _ = self.events.send(text);
    }

    pub fn publish(&self, kind: &str, data: impl Serialize) {
        let msg = json!({ "type": kind, "ts": jiff::Timestamp::now().to_string(), "data": data });
        let _ = self.events.send(msg.to_string());
    }

    /// Attach a PHD2 connection and forward its events.
    pub async fn attach_guider(self: &Arc<Self>, client: Phd2Client) {
        let client = Arc::new(client);
        let mut rx = client.subscribe();
        *self.guider.write().await = Some(client);
        let me = self.clone();
        tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(ev) => {
                        let kind = match &ev {
                            Phd2Event::GuideStep(_) => "guide.step",
                            Phd2Event::StarLost { .. } => "guide.star_lost",
                            Phd2Event::SettleDone { .. } => "guide.settle_done",
                            _ => "guide.event",
                        };
                        me.publish(kind, &ev);
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => {
                        me.publish("guide.disconnected", json!({}));
                        *me.guider.write().await = None;
                        break;
                    }
                }
            }
        });
    }

    /// Forward device connection-state changes as `device.state` events.
    pub fn watch_devices(self: &Arc<Self>) {
        for dev in &self.devices {
            let id = dev.device().info().id;
            let mut rx = dev.device().state();
            let me = self.clone();
            tokio::spawn(async move {
                while rx.changed().await.is_ok() {
                    let state = rx.borrow_and_update().clone();
                    me.publish("device.state", json!({ "id": id, "state": state }));
                }
            });
        }
    }

    fn find(&self, id: &str) -> Option<&AnyDevice> {
        self.devices.iter().find(|d| d.device().info().id == id)
    }
}

/// API errors as `{"error": "..."}` with a status code.
pub struct ApiError(StatusCode, String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

fn not_found(what: &str) -> ApiError {
    ApiError(StatusCode::NOT_FOUND, format!("{what} not found"))
}

impl From<astro_devices::DeviceError> for ApiError {
    fn from(e: astro_devices::DeviceError) -> Self {
        use astro_devices::DeviceError as E;
        let code = match e {
            E::NotConnected | E::Busy(_) => StatusCode::CONFLICT,
            E::Invalid(_) | E::Unsupported(_) => StatusCode::BAD_REQUEST,
            E::Cancelled => StatusCode::GONE,
            E::Failed(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        Self(code, e.to_string())
    }
}

impl From<astro_guide::GuideError> for ApiError {
    fn from(e: astro_guide::GuideError) -> Self {
        Self(StatusCode::BAD_GATEWAY, e.to_string())
    }
}

type ApiResult<T> = Result<T, ApiError>;

/// Build the router. `web_dir`, when given, is served for every non-API path (SPA fallback).
pub fn router(state: Arc<AppState>, web_dir: Option<&FsPath>) -> Router {
    let api = Router::new()
        .route("/health", get(health))
        .route("/system", get(system))
        .route("/devices", get(devices))
        .route("/devices/{id}/connect", post(connect))
        .route("/devices/{id}/disconnect", post(disconnect))
        .route("/cameras/{id}/expose", post(expose))
        .route("/cameras/{id}/last", get(last_summary))
        .route("/cameras/{id}/last.jpg", get(last_jpeg))
        .route("/guider/status", get(guider_status))
        .route("/guider/guide", post(guider_guide))
        .route("/guider/stop", post(guider_stop))
        .route("/guider/dither", post(guider_dither))
        .route("/events", get(events))
        .merge(jobs::routes())
        .merge(library::routes())
        .merge(sky::routes())
        .merge(capture::routes())
        .merge(process::routes())
        .merge(auth::routes())
        .merge(notify::routes())
        .merge(sync::routes())
        .merge(publish::routes())
        .merge(planetary::routes())
        .merge(nightscape::routes())
        .fallback(|| async { not_found("endpoint") });
    // Serve this library to desktops that pull from it.
    let api = match state.library() {
        Some(l) => api.merge(astro_sync::routes::<Arc<AppState>>(l.library.clone())),
        None => api,
    };
    // Built gallery bundles (thumbnails, cards) for the Publish page.
    let api = match state.publisher.get() {
        Some(p) => api.nest_service("/publish/files", ServeDir::new(p.bundles_dir())),
        None => api,
    };
    let mut app = Router::new().nest("/api/v1", api);
    if let Some(dir) = web_dir {
        app = app.fallback_service(ServeDir::new(dir).fallback(ServeFile::new(dir.join("index.html"))));
    }
    app.layer(axum::middleware::from_fn_with_state(state.clone(), auth::require)).with_state(state)
}

async fn health() -> Json<Value> {
    Json(json!({ "status": "ok", "version": env!("CARGO_PKG_VERSION") }))
}

async fn system(State(s): State<Arc<AppState>>) -> Json<Value> {
    Json(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "uptime_s": s.started.elapsed().as_secs_f64(),
        "simulation": s.simulation,
        "libraw": astro_raw::libraw_version(),
        "capture_dir": s.capture_dir.display().to_string(),
        "guider_connected": s.guider.read().await.is_some(),
        "battery": astro_capture::SystemProbe::battery(&astro_capture::StdSystemProbe),
        "disk_free_bytes": astro_capture::SystemProbe::free_disk_bytes(&astro_capture::StdSystemProbe, &s.capture_dir),
        "lan": s.lan,
        "lan_addresses": if s.lan { auth::lan_addresses().iter().map(|ip| ip.to_string()).collect::<Vec<_>>() } else { Vec::new() },
    }))
}

#[derive(Serialize)]
struct DeviceView {
    #[serde(flatten)]
    info: DeviceInfo,
    state: ConnectionState,
}

fn view(d: &AnyDevice) -> DeviceView {
    DeviceView { info: d.device().info(), state: d.device().state().borrow().clone() }
}

async fn devices(State(s): State<Arc<AppState>>) -> Json<Vec<DeviceView>> {
    Json(s.devices.iter().map(view).collect())
}

async fn connect(State(s): State<Arc<AppState>>, Path(id): Path<String>) -> ApiResult<Json<DeviceView>> {
    let d = s.find(&id).ok_or_else(|| not_found("device"))?;
    d.device().connect().await?;
    Ok(Json(view(d)))
}

async fn disconnect(State(s): State<Arc<AppState>>, Path(id): Path<String>) -> ApiResult<Json<DeviceView>> {
    let d = s.find(&id).ok_or_else(|| not_found("device"))?;
    d.device().disconnect().await?;
    Ok(Json(view(d)))
}

#[derive(Deserialize)]
struct ExposeBody {
    #[serde(flatten)]
    request: ExposureRequest,
    /// Save the frame as FITS in the capture folder (default true).
    #[serde(default = "yes")]
    save: bool,
    #[serde(default)]
    object: Option<String>,
    /// Subfolder of the capture folder, e.g. `align` for plate-solve frames so they don't mix
    /// with lights. Letters, digits, `-` and `_` only.
    #[serde(default)]
    folder: Option<String>,
}

fn yes() -> bool {
    true
}

async fn expose(
    State(s): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<ExposeBody>,
) -> ApiResult<Json<FrameSummary>> {
    let Some(AnyDevice::Camera(cam)) = s.find(&id) else { return Err(not_found("camera")) };
    let cam = cam.clone();
    s.publish(
        "camera.exposure_started",
        json!({ "camera": id, "duration_s": body.request.duration_s, "kind": body.request.kind }),
    );
    let mut frame = cam.expose(body.request.clone(), CancellationToken::new()).await?;
    frame.meta.object = body.object.clone().or(frame.meta.object);
    let seq = s.frame_seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;

    let capture_dir = match body.folder.as_deref().map(str::trim).filter(|f| !f.is_empty()) {
        Some(f) if f.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') => s.capture_dir.join(f),
        Some(f) => return Err(ApiError(StatusCode::BAD_REQUEST, format!("invalid folder name {f:?}"))),
        None => s.capture_dir.clone(),
    };
    let camera = id.clone();
    let (summary, jpeg) = tokio::task::spawn_blocking(move || -> Result<(FrameSummary, Vec<u8>), String> {
        let st = stats(frame.image.data());
        let preview = auto_preview(&frame.image, frame.meta.cfa, 1600);
        let jpeg = astro_io::export::encode_jpeg(&preview, 88).map_err(|e| e.to_string())?;
        let path = if body.save {
            std::fs::create_dir_all(&capture_dir).map_err(|e| e.to_string())?;
            let kind = frame.meta.kind.map_or("FRAME", |k| k.imagetyp());
            let name = format!("{kind}_{seq:04}_{}s.fits", frame.meta.exposure_s.unwrap_or(0.0));
            let path = capture_dir.join(name);
            let mut header = Header::new();
            frame.meta.write_to(&mut header);
            header.add_history(&format!("Captured by astrod {}", env!("CARGO_PKG_VERSION")));
            let opts = WriteOptions { format: SampleFormat::U16, compression: Compression::None };
            astro_io::write(&path, &frame.image, &header, &opts).map_err(|e| e.to_string())?;
            Some(path.display().to_string())
        } else {
            None
        };
        let k = 65535.0;
        let summary = FrameSummary {
            camera,
            seq,
            width: frame.image.width(),
            height: frame.image.height(),
            median_adu: st.median * k as f32,
            noise_adu: st.sigma_mad() * k,
            max_adu: st.max * k as f32,
            meta: frame.meta,
            path,
        };
        Ok((summary, jpeg))
    })
    .await
    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    s.last_frames
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id, Arc::new(LastFrame { jpeg, summary: summary.clone() }));
    s.publish("frame.captured", &summary);
    Ok(Json(summary))
}

fn last(s: &AppState, id: &str) -> Option<Arc<LastFrame>> {
    s.last_frames.lock().unwrap_or_else(|e| e.into_inner()).get(id).cloned()
}

async fn last_summary(State(s): State<Arc<AppState>>, Path(id): Path<String>) -> ApiResult<Json<FrameSummary>> {
    last(&s, &id).map(|f| Json(f.summary.clone())).ok_or_else(|| not_found("frame"))
}

async fn last_jpeg(State(s): State<Arc<AppState>>, Path(id): Path<String>) -> ApiResult<Response> {
    let f = last(&s, &id).ok_or_else(|| not_found("frame"))?;
    Ok(([(header::CONTENT_TYPE, "image/jpeg"), (header::CACHE_CONTROL, "no-store")], f.jpeg.clone()).into_response())
}

async fn guider(s: &AppState) -> ApiResult<Arc<Phd2Client>> {
    s.guider.read().await.clone().ok_or_else(|| ApiError(StatusCode::CONFLICT, "PHD2 is not connected".into()))
}

async fn guider_status(State(s): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    let g = guider(&s).await?;
    Ok(Json(json!({ "app_state": g.app_state().await?, "pixel_scale": g.pixel_scale().await? })))
}

#[derive(Deserialize, Default)]
struct GuideBody {
    #[serde(default)]
    settle: Option<Settle>,
    #[serde(default)]
    recalibrate: bool,
}

async fn guider_guide(State(s): State<Arc<AppState>>, body: Option<Json<GuideBody>>) -> ApiResult<Json<Value>> {
    let Json(body) = body.unwrap_or_default();
    let outcome = guider(&s).await?.guide_and_settle(body.settle.unwrap_or_default(), body.recalibrate).await?;
    Ok(Json(json!({ "settled": outcome })))
}

async fn guider_stop(State(s): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    guider(&s).await?.stop_capture().await?;
    Ok(Json(json!({ "stopped": true })))
}

#[derive(Deserialize)]
struct DitherBody {
    #[serde(default = "default_dither")]
    amount: f64,
    #[serde(default = "yes")]
    ra_only: bool,
    #[serde(default)]
    settle: Option<Settle>,
}

fn default_dither() -> f64 {
    3.0
}

async fn guider_dither(State(s): State<Arc<AppState>>, Json(b): Json<DitherBody>) -> ApiResult<Json<Value>> {
    let outcome = guider(&s).await?.dither_and_settle(b.amount, b.ra_only, b.settle.unwrap_or_default()).await?;
    Ok(Json(json!({ "settled": outcome })))
}

async fn events(State(s): State<Arc<AppState>>, ws: WebSocketUpgrade) -> Response {
    ws.on_upgrade(move |socket| stream_events(socket, s))
}

async fn stream_events(mut socket: WebSocket, s: Arc<AppState>) {
    let mut rx = s.events.subscribe();
    let hello = json!({ "type": "hello", "ts": jiff::Timestamp::now().to_string(),
        "data": { "version": env!("CARGO_PKG_VERSION"), "simulation": s.simulation } });
    if socket.send(Message::Text(hello.to_string().into())).await.is_err() {
        return;
    }
    let mut heartbeat = tokio::time::interval(std::time::Duration::from_secs(10));
    loop {
        tokio::select! {
            ev = rx.recv() => match ev {
                Ok(text) => if socket.send(Message::Text(text.into())).await.is_err() { break },
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    let msg = json!({ "type": "lagged", "ts": jiff::Timestamp::now().to_string(), "data": { "skipped": n } });
                    if socket.send(Message::Text(msg.to_string().into())).await.is_err() { break }
                }
                Err(broadcast::error::RecvError::Closed) => break,
            },
            _ = heartbeat.tick() => {
                let msg = json!({ "type": "heartbeat", "ts": jiff::Timestamp::now().to_string(),
                    "data": { "uptime_s": s.started.elapsed().as_secs_f64() } });
                if socket.send(Message::Text(msg.to_string().into())).await.is_err() { break }
            }
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                _ => {}
            },
        }
    }
}

/// Bind and serve until `shutdown` completes.
pub async fn serve(
    addr: SocketAddr,
    app: Router,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>())
        .with_graceful_shutdown(shutdown)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use astro_devices::sim::{SimCamera, SimConfig, SimMount, SimWorld};
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    fn app(dir: &FsPath) -> Router {
        let world = SimWorld::new(SimConfig::redcat_d5600(120, 80, 10_000.0));
        let devices = vec![
            AnyDevice::Camera(Arc::new(SimCamera::new(world.clone()))),
            AnyDevice::Mount(Arc::new(SimMount::new(world))),
        ];
        router(AppState::new(devices, dir.to_path_buf(), true), None)
    }

    async fn call(app: &Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Vec<u8>) {
        let mut req = Request::builder().method(method).uri(uri);
        let body = match body {
            Some(v) => {
                req = req.header("content-type", "application/json");
                Body::from(v.to_string())
            }
            None => Body::empty(),
        };
        let res = app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
        let status = res.status();
        (status, res.into_body().collect().await.unwrap().to_bytes().to_vec())
    }

    fn json_of(bytes: &[u8]) -> Value {
        serde_json::from_slice(bytes).unwrap()
    }

    /// A request as if it came from `peer`, with optional extra headers.
    async fn call_from(
        app: &Router,
        peer: &str,
        method: &str,
        uri: &str,
        headers: &[(&str, &str)],
        body: Option<Value>,
    ) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
        let mut req = Request::builder().method(method).uri(uri);
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let body = match body {
            Some(v) => {
                req = req.header("content-type", "application/json");
                Body::from(v.to_string())
            }
            None => Body::empty(),
        };
        let mut req = req.body(body).unwrap();
        req.extensions_mut().insert(axum::extract::ConnectInfo(peer.parse::<SocketAddr>().unwrap()));
        let res = app.clone().oneshot(req).await.unwrap();
        let (status, headers) = (res.status(), res.headers().clone());
        (status, headers, res.into_body().collect().await.unwrap().to_bytes().to_vec())
    }

    #[tokio::test]
    async fn polar_accepts_j2000_points_and_solve_errors_have_kinds() {
        let dir = tempfile::tempdir().unwrap();
        let app = app(dir.path());
        // Three J2000 pointings 30° apart in hour angle near the pole, from the same site.
        let pts: Vec<Value> = [0, 8, 16]
            .iter()
            .map(|m| {
                json!({ "ra_j2000_deg": 40.0 + f64::from(*m) * 3.75, "dec_j2000_deg": 85.0,
                        "utc": format!("2026-12-10T03:{m:02}:00Z"), "lon_deg": -80.0 })
            })
            .collect();
        let (code, body) =
            call(&app, "POST", "/api/v1/polar/three-point", Some(json!({ "points": pts, "lat_deg": 40.0 }))).await;
        assert_eq!(code, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        assert!(json_of(&body)["total_arcmin"].as_f64().is_some());

        let (code, body) = call(&app, "POST", "/api/v1/solve", Some(json!({ "path": "nope.fits" }))).await;
        assert_eq!(code, StatusCode::BAD_REQUEST);
        assert_eq!(json_of(&body)["kind"], "bad_path");
    }

    #[tokio::test]
    async fn publishes_to_a_local_gallery() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::new(Vec::new(), dir.path().to_path_buf(), true);
        state.enable_publish(&dir.path().join("publish.json"), &dir.path().join("publish")).unwrap();
        let mut events = state.events.subscribe();
        let app = router(state, None);
        // A small processed RGB image.
        let (w, h) = (320usize, 200usize);
        let data: Vec<f32> = (0..3 * w * h).map(|i| ((i % w) as f32 / w as f32) * 0.8 + 0.1).collect();
        let img = astro_core::Image::from_planar(w, h, 3, data).unwrap();
        // The Process page renders TIFF by default.
        let image = dir.path().join("final.tif");
        astro_io::export::export(&image, &img, astro_io::export::ExportDepth::U16, 95).unwrap();
        let gallery = dir.path().join("gallery");
        let settings = json!({ "destinations": [{ "name": "nas", "destination": { "kind": "local_dir", "path": gallery } }],
                               "options": { "gallery_title": "Test skies" } });
        assert_eq!(call(&app, "PUT", "/api/v1/settings/publish", Some(settings)).await.0, StatusCode::OK);
        let recipe = json!({ "schema": "astro-app/recipe@1", "inputs": { "stack": "x" },
            "nodes": [{ "id": "a", "op": "stretch.autostf@1", "in": ["stack"], "params": {} }], "output": "a" });
        let (code, body) = call(&app, "POST", "/api/v1/publish/card", Some(json!({ "recipe": recipe }))).await;
        assert_eq!(code, StatusCode::OK);
        let mut card = json_of(&body);
        assert!(!card["processing"].as_array().unwrap().is_empty());
        card["title"] = json!("Orion Nebula");
        card["target"] = json!("M42");
        card["dates"] = json!(["2026-12-09"]);
        let (code, body) = call(
            &app,
            "POST",
            "/api/v1/publish",
            Some(json!({ "image": image, "card": card, "destination_name": "nas" })),
        )
        .await;
        assert_eq!(code, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        let done = loop {
            let text = tokio::time::timeout(std::time::Duration::from_secs(30), events.recv()).await.unwrap().unwrap();
            let v: Value = serde_json::from_str(&text).unwrap();
            if v["type"] == "publish.done" {
                break v["data"].clone();
            }
        };
        assert_eq!(done["ok"], true, "{done}");
        let slug = done["result"]["slug"].as_str().unwrap();
        assert_eq!(slug, "orion-nebula-2026-12-09");
        assert!(gallery.join(slug).join("web.jpg").is_file());
        let index: Value = serde_json::from_slice(&std::fs::read(gallery.join("index.json")).unwrap()).unwrap();
        assert_eq!(index["title"], "Test skies");
        assert!(gallery.join("index.html").is_file());
        let (_, body) = call(&app, "GET", "/api/v1/publish", None).await;
        assert_eq!(json_of(&body)["bundles"].as_array().unwrap().len(), 1);
        let (code, body) = call(&app, "GET", &format!("/api/v1/publish/files/{slug}/thumb.jpg"), None).await;
        assert_eq!(code, StatusCode::OK);
        assert!(body.starts_with(&[0xFF, 0xD8]));
    }

    #[tokio::test]
    async fn phones_must_pair() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::new_lan(Vec::new(), dir.path().to_path_buf(), true);
        state.enable_auth(&dir.path().join("devices.json"), 7600, None).unwrap();
        state.enable_notify(&dir.path().join("notify.json")).unwrap();
        let app = router(state, None);
        let (phone, laptop) = ("192.168.137.20:50000", "127.0.0.1:50000");

        // Unpaired phone: health and pairing status only.
        let (code, _, _) = call_from(&app, phone, "GET", "/api/v1/system", &[], None).await;
        assert_eq!(code, StatusCode::UNAUTHORIZED);
        let (code, _, body) = call_from(&app, phone, "GET", "/api/v1/pair/status", &[], None).await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(json_of(&body)["authorized"], false);
        let (code, _, _) = call_from(&app, phone, "POST", "/api/v1/pair/start", &[], None).await;
        assert_eq!(code, StatusCode::UNAUTHORIZED, "the pairing code can't be fetched remotely");

        // The laptop itself needs nothing.
        let (code, _, _) = call_from(&app, laptop, "GET", "/api/v1/system", &[], None).await;
        assert_eq!(code, StatusCode::OK);
        let (code, _, body) = call_from(&app, laptop, "POST", "/api/v1/pair/start", &[], Some(json!({}))).await;
        assert_eq!(code, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        let start = json_of(&body);
        let pair_code = start["code"].as_str().unwrap().to_owned();
        assert_eq!(pair_code.len(), 9);

        let (code, _, _) =
            call_from(&app, phone, "POST", "/api/v1/pair", &[], Some(json!({ "code": "WRONG-CODE", "name": "x" })))
                .await;
        assert_eq!(code, StatusCode::FORBIDDEN);
        let (code, headers, body) =
            call_from(&app, phone, "POST", "/api/v1/pair", &[], Some(json!({ "code": pair_code, "name": "Phone" })))
                .await;
        assert_eq!(code, StatusCode::OK);
        let cookie = headers[header::SET_COOKIE].to_str().unwrap().to_owned();
        assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Strict"));
        let token = json_of(&body)["token"].as_str().unwrap().to_owned();
        let device_id = json_of(&body)["device"]["id"].as_str().unwrap().to_owned();

        // Cookie and bearer both work.
        let cookie_kv = cookie.split(';').next().unwrap().to_owned();
        let (code, _, _) = call_from(&app, phone, "GET", "/api/v1/system", &[("cookie", &cookie_kv)], None).await;
        assert_eq!(code, StatusCode::OK);
        let bearer = format!("Bearer {token}");
        let (code, _, body) =
            call_from(&app, phone, "GET", "/api/v1/pair/status", &[("authorization", &bearer)], None).await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(json_of(&body)["device"]["name"], "Phone");
        // A paired phone still can't list or start pairings.
        let (code, _, _) =
            call_from(&app, phone, "GET", "/api/v1/pair/devices", &[("authorization", &bearer)], None).await;
        assert_eq!(code, StatusCode::FORBIDDEN);
        let (code, _, _) =
            call_from(&app, phone, "GET", "/api/v1/settings/notify", &[("authorization", &bearer)], None).await;
        assert_eq!(code, StatusCode::OK);
        let (code, _, _) = call_from(
            &app,
            phone,
            "PUT",
            "/api/v1/settings/notify",
            &[("authorization", &bearer)],
            Some(json!({ "min_level": "info" })),
        )
        .await;
        assert_eq!(code, StatusCode::FORBIDDEN, "only the laptop changes where alerts go");

        // Revoked on the laptop → locked out again.
        let (code, _, _) =
            call_from(&app, laptop, "DELETE", &format!("/api/v1/pair/devices/{device_id}"), &[], None).await;
        assert_eq!(code, StatusCode::NO_CONTENT);
        let (code, _, _) = call_from(&app, phone, "GET", "/api/v1/system", &[("authorization", &bearer)], None).await;
        assert_eq!(code, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn library_ingest_browse_review_and_plan() {
        let dir = tempfile::tempdir().unwrap();
        let world = SimWorld::new(SimConfig::redcat_d5600(160, 106, 10_000.0));
        let devices = vec![AnyDevice::Camera(Arc::new(SimCamera::new(world)))];
        let state = AppState::new(devices, dir.path().join("captures"), true);
        state.enable_library(&dir.path().join("library")).unwrap();
        let app = router(state, None);
        assert_eq!(call(&app, "POST", "/api/v1/devices/sim-camera/connect", None).await.0, StatusCode::OK);
        for kind in ["light", "light", "light", "dark", "dark"] {
            let req = json!({ "duration_s": 60.0, "kind": kind, "object": "M42" });
            let (code, body) = call(&app, "POST", "/api/v1/cameras/sim-camera/expose", Some(req)).await;
            assert_eq!(code, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        }
        let src = dir.path().join("captures");
        let req = json!({ "source": src, "options": { "mode": "copy" } });
        assert_eq!(call(&app, "POST", "/api/v1/library/ingest", Some(req)).await.0, StatusCode::ACCEPTED);

        // Ingest runs in the background: wait for all five frames.
        let mut frames = Value::Null;
        for _ in 0..200 {
            let (_, body) = call(&app, "GET", "/api/v1/library/frames", None).await;
            frames = json_of(&body);
            if frames.as_array().is_some_and(|a| a.len() == 5) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert_eq!(frames.as_array().map(Vec::len), Some(5), "{frames}");

        let (_, body) = call(&app, "GET", "/api/v1/library/targets", None).await;
        let targets = json_of(&body);
        assert_eq!(targets[0]["name"], "M42");
        let target_id = targets[0]["id"].as_i64().unwrap();

        let (_, body) = call(&app, "GET", "/api/v1/library/frames?kind=light", None).await;
        let lights = json_of(&body);
        assert_eq!(lights.as_array().unwrap().len(), 3);
        let id = lights[0]["id"].as_i64().unwrap();

        let (code, jpg) = call(&app, "GET", &format!("/api/v1/library/frames/{id}/preview.jpg?max=128"), None).await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(&jpg[..2], &[0xFF, 0xD8]);

        let req = json!({ "status": "rejected", "reason": "trailed" });
        let (code, body) = call(&app, "PATCH", &format!("/api/v1/library/frames/{id}"), Some(req)).await;
        assert_eq!(code, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        assert_eq!(json_of(&body)["status"], "rejected");

        let req = json!({ "target_id": target_id, "options": {
            "drizzle": { "scale": 2, "pixfrac": 0.8 },
            "calibration": { "dark_optimize": true } } });
        let (code, body) = call(&app, "POST", "/api/v1/library/stack/plan", Some(req)).await;
        assert_eq!(code, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        let plan = json_of(&body);
        assert_eq!(plan["lights"].as_array().unwrap().len(), 2, "rejected frame left out");
        assert_eq!(plan["darks"].as_array().unwrap().len(), 2);
        assert_eq!(plan["drizzle"]["scale"].as_f64(), Some(2.0));
        assert_eq!(plan["calibration"]["dark_optimize"], true);
        assert!(
            plan["calibration"]["flat_normalization"].is_string(),
            "deep merge keeps siblings: {}",
            plan["calibration"]
        );
        assert!(plan["output"].as_str().unwrap().contains("m42"));

        // No job runner configured in this test.
        let req = json!({ "target_id": target_id });
        assert_eq!(call(&app, "POST", "/api/v1/library/stack", Some(req)).await.0, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(call(&app, "GET", "/api/v1/library/frames/999999", None).await.0, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn sky_planning_and_polar_alignment() {
        let dir = tempfile::tempdir().unwrap();
        let app = app(dir.path());
        let site = json!({ "lat_deg": 40.0, "lon_deg": -75.0, "elevation_m": 50.0 });
        let (code, body) =
            call(&app, "POST", "/api/v1/sky/night", Some(json!({ "site": site, "date": "2026-12-10" }))).await;
        assert_eq!(code, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        let req = json!({ "site": site, "date": "2026-12-10", "ra_deg": 83.82, "dec_deg": -5.39 });
        let (code, body) = call(&app, "POST", "/api/v1/sky/visibility", Some(req)).await;
        assert_eq!(code, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        let v = json_of(&body);
        assert!(v["visibility"]["samples"].as_array().unwrap().len() > 50);
        // No catalog loaded.
        assert_eq!(call(&app, "GET", "/api/v1/catalog/search?q=M42", None).await.0, StatusCode::SERVICE_UNAVAILABLE);
        let req = json!({ "width_px": 6000, "height_px": 4000, "pixel_um": 3.89, "focal_mm": 250.0 });
        let (_, body) = call(&app, "POST", "/api/v1/sky/fov", Some(req)).await;
        assert!(json_of(&body).to_string().contains("5.3"), "{}", String::from_utf8_lossy(&body));

        let (_, body) = call(&app, "GET", "/api/v1/solve", None).await;
        assert!(json_of(&body)["available"].is_boolean());
        let cur = json!({ "ra_deg": 83.0, "dec_deg": -5.0, "scale_arcsec": 3.2, "rotation_deg": 10.0,
            "flipped": false, "width_deg": 5.3, "height_deg": 3.6 });
        let req = json!({ "current": cur, "target_ra_deg": 84.0, "target_dec_deg": -4.5 });
        let (_, body) = call(&app, "POST", "/api/v1/solve/framing", Some(req)).await;
        assert!(!json_of(&body)["within_tolerance"].as_bool().unwrap());
        let p = |ra: f64, lst: f64| json!({ "ra_deg": ra, "dec_deg": 60.0, "lst_hours": lst });
        let req = json!({ "points": [p(10.0, 1.0), p(40.0, 1.01), p(70.0, 1.02)], "lat_deg": 40.0 });
        let (code, body) = call(&app, "POST", "/api/v1/polar/three-point", Some(req)).await;
        assert_eq!(code, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        assert!(json_of(&body)["total_arcmin"].is_number());
    }

    #[tokio::test]
    async fn runs_a_capture_sequence() {
        let dir = tempfile::tempdir().unwrap();
        let app = app(dir.path());
        let seq = json!({ "schema": "astro-app/sequence@1", "name": "Test run", "blocks": [
            { "type": "target", "name": "M42",
              "instructions": [{ "type": "expose", "kind": "light", "exposure_s": 30.0, "iso": 800 }],
              "loop_until": { "type": "count", "n": 2, "include_rejected": true },
              "auto_reject": { "enabled": false } } ] });
        let bad = json!({ "schema": "astro-app/sequence@1", "name": "x", "blocks": [{ "type": "nope" }] });
        let (_, body) = call(&app, "POST", "/api/v1/sequence/validate", Some(bad.clone())).await;
        assert_eq!(json_of(&body)["valid"], false);
        let (code, body) = call(&app, "POST", "/api/v1/sequence/start", Some(json!({ "sequence": bad }))).await;
        assert_eq!(code, StatusCode::BAD_REQUEST);
        assert!(json_of(&body)["errors"].as_array().is_some_and(|e| !e.is_empty()));
        let (_, body) = call(&app, "POST", "/api/v1/sequence/validate", Some(seq.clone())).await;
        assert_eq!(json_of(&body)["valid"], true, "{}", String::from_utf8_lossy(&body));
        // Camera not connected yet.
        let (code, _) = call(&app, "POST", "/api/v1/sequence/start", Some(json!({ "sequence": seq }))).await;
        assert_eq!(code, StatusCode::CONFLICT);
        assert_eq!(call(&app, "POST", "/api/v1/devices/sim-camera/connect", None).await.0, StatusCode::OK);
        let (code, body) = call(&app, "POST", "/api/v1/sequence/start", Some(json!({ "sequence": seq }))).await;
        assert_eq!(code, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        let output = json_of(&body)["output"].as_str().unwrap().to_string();
        let mut state = Value::Null;
        for _ in 0..400 {
            let (_, body) = call(&app, "GET", "/api/v1/sequence", None).await;
            state = json_of(&body)["state"].clone();
            if state["state"] == "finished" || state["state"] == "failed" {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert_eq!(state["state"], "finished", "{state}");
        let lights = std::fs::read_dir(FsPath::new(&output).join("lights"))
            .unwrap()
            .filter(|e| e.as_ref().unwrap().path().extension().is_some_and(|x| x == "fits"));
        assert_eq!(lights.count(), 2);
        let (code, body) = call(&app, "GET", "/api/v1/sequence/log", None).await;
        assert_eq!(code, StatusCode::OK);
        assert!(json_of(&body).as_array().unwrap().iter().any(|e| e["type"] == "sequence.frame"));
        assert_eq!(call(&app, "POST", "/api/v1/sequence/pause", None).await.0, StatusCode::CONFLICT);
        // A JPEG of the latest sequence frame for the phone (rendered in the background).
        let mut jpeg = Vec::new();
        for _ in 0..200 {
            let (code, body) = call(&app, "GET", "/api/v1/sequence/last.jpg", None).await;
            if code == StatusCode::OK {
                jpeg = body;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert!(jpeg.starts_with(&[0xFF, 0xD8]), "sequence preview JPEG");
    }

    #[tokio::test]
    async fn process_ops_and_preview() {
        let dir = tempfile::tempdir().unwrap();
        let app = app(dir.path());
        let (_, body) = call(&app, "GET", "/api/v1/process/ops", None).await;
        let ops = json_of(&body);
        assert!(ops.as_array().unwrap().iter().any(|o| o["name"] == "stretch.ghs@1"));
        let (w, h) = (300, 200);
        let data: Vec<f32> = (0..3 * w * h).map(|i| 0.01 + 0.03 * ((i % w) as f32 / w as f32)).collect();
        let img = astro_core::Image::from_planar(w, h, 3, data).unwrap();
        let input = dir.path().join("stack.xisf");
        let opts = WriteOptions { format: SampleFormat::F32, compression: Compression::None };
        astro_io::write(&input, &img, &Header::new(), &opts).unwrap();
        let recipe = json!({ "schema": "astro-app/recipe@1", "nodes": [
            { "id": "bg", "op": "background.poly@1", "in": ["stack"], "params": { "degree": 1 } },
            { "id": "s", "op": "stretch.arcsinh@1", "in": ["bg"], "params": {} } ], "output": "s" });
        let req = json!({ "recipe": recipe, "inputs": { "stack": input }, "max_dim": 100 });
        let (code, jpg) = call(&app, "POST", "/api/v1/process/preview", Some(req.clone())).await;
        assert_eq!(code, StatusCode::OK, "{}", String::from_utf8_lossy(&jpg));
        assert_eq!(&jpg[..2], &[0xFF, 0xD8]);
        let mut bad = req;
        bad["node"] = json!("missing");
        assert_eq!(call(&app, "POST", "/api/v1/process/preview", Some(bad)).await.0, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn health_and_devices() {
        let dir = tempfile::tempdir().unwrap();
        let app = app(dir.path());
        let (code, body) = call(&app, "GET", "/api/v1/health", None).await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(json_of(&body)["status"], "ok");
        let (_, body) = call(&app, "GET", "/api/v1/devices", None).await;
        let list = json_of(&body);
        assert_eq!(list[0]["id"], "sim-camera");
        assert_eq!(list[0]["state"]["state"], "disconnected");
        assert_eq!(call(&app, "GET", "/api/v1/nope", None).await.0, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn expose_saves_fits_and_serves_preview() {
        let dir = tempfile::tempdir().unwrap();
        let app = app(dir.path());
        let req = json!({ "duration_s": 30.0, "kind": "light", "object": "M42" });
        assert_eq!(
            call(&app, "POST", "/api/v1/cameras/sim-camera/expose", Some(req.clone())).await.0,
            StatusCode::CONFLICT
        );
        assert_eq!(call(&app, "POST", "/api/v1/devices/sim-camera/connect", None).await.0, StatusCode::OK);
        let (code, body) = call(&app, "POST", "/api/v1/cameras/sim-camera/expose", Some(req)).await;
        assert_eq!(code, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        let summary = json_of(&body);
        let path = summary["path"].as_str().unwrap();
        let saved = astro_io::read(path).unwrap();
        assert_eq!(saved.meta().object.as_deref(), Some("M42"));
        assert_eq!(saved.meta().kind, Some(astro_core::FrameKind::Light));
        let date = saved.meta().date_obs.clone().unwrap();
        assert_eq!(date.len(), 23, "{date}");
        let (code, jpg) = call(&app, "GET", "/api/v1/cameras/sim-camera/last.jpg", None).await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(&jpg[..2], &[0xFF, 0xD8]);
        assert_eq!(
            call(&app, "POST", "/api/v1/cameras/sim-mount/expose", Some(json!({"duration_s":1,"kind":"dark"}))).await.0,
            StatusCode::NOT_FOUND
        );
    }

    #[tokio::test]
    async fn guider_endpoints_report_missing_phd2() {
        let dir = tempfile::tempdir().unwrap();
        let (code, body) = call(&app(dir.path()), "GET", "/api/v1/guider/status", None).await;
        assert_eq!(code, StatusCode::CONFLICT);
        assert!(json_of(&body)["error"].as_str().unwrap().contains("PHD2"));
    }
}
