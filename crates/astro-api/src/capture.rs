//! Capture sequencer and focus-aid routes.
//!
//! One sequence runs at a time. Its events (`sequence.*`, `frame.*`, `guide.dither`, `alert`,
//! `log`) are forwarded to the WebSocket unchanged; the envelope is already `{type, ts, data}`.

use std::path::PathBuf;
use std::sync::Arc;

use astro_capture::{
    BahtinovResult, CaptureError, CaptureEvent, Rig, Roi, RunnerState, Sequence, Sequencer, SequencerConfig,
};
use astro_devices::AnyDevice;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;

use crate::{ApiError, AppState};

impl From<CaptureError> for ApiError {
    fn from(e: CaptureError) -> Self {
        let code = match e {
            CaptureError::Parse(_) | CaptureError::InvalidSequence(_) => StatusCode::BAD_REQUEST,
            CaptureError::InvalidState { .. } => StatusCode::CONFLICT,
            CaptureError::Io(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        ApiError(code, e.to_string())
    }
}

/// The running (or last) sequence.
pub(crate) struct Running {
    sequencer: Sequencer,
    sequence: Sequence,
    output: PathBuf,
}

#[derive(Deserialize)]
struct StartRequest {
    sequence: Sequence,
    /// Observing site for altitude/twilight conditions.
    site: Option<SiteLatLon>,
    /// Guiding gate settings (defaults if omitted).
    guiding: Option<astro_capture::GuidingConfig>,
    /// Use this camera (default: the first connected one).
    camera: Option<String>,
}

#[derive(Deserialize)]
struct SiteLatLon {
    lat_deg: f64,
    lon_deg: f64,
}

fn connected(rx: &tokio::sync::watch::Receiver<astro_devices::ConnectionState>) -> bool {
    use astro_devices::ConnectionState as C;
    matches!(*rx.borrow(), C::Connected | C::Busy { .. })
}

fn slug(s: &str) -> String {
    let s: String = s.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' }).collect();
    let s = s.trim_matches('-').to_string();
    if s.is_empty() { "sequence".into() } else { s }
}

/// Parse and validate a sequence: `{valid, errors: [..]}` (JSON problems included).
fn check(v: &Value) -> Result<Sequence, Vec<String>> {
    let seq: Sequence = serde_json::from_value(v.clone()).map_err(|e| vec![format!("invalid sequence JSON: {e}")])?;
    seq.validate()?;
    Ok(seq)
}

async fn validate(Json(v): Json<Value>) -> Json<Value> {
    let v = v.get("sequence").cloned().unwrap_or(v);
    Json(match check(&v) {
        Ok(_) => json!({ "valid": true, "errors": [] }),
        Err(errors) => json!({ "valid": false, "errors": errors }),
    })
}

fn invalid(errors: Vec<String>) -> axum::response::Response {
    use axum::response::IntoResponse;
    let error = format!("invalid sequence: {}", errors.join("; "));
    (StatusCode::BAD_REQUEST, Json(json!({ "error": error, "errors": errors }))).into_response()
}

async fn start(State(s): State<Arc<AppState>>, Json(raw): Json<Value>) -> axum::response::Response {
    use axum::response::IntoResponse;
    if let Some(seq) = raw.get("sequence")
        && let Err(errors) = check(seq)
    {
        return invalid(errors);
    }
    let r: StartRequest = match serde_json::from_value(raw) {
        Ok(r) => r,
        Err(e) => return invalid(vec![e.to_string()]),
    };
    match start_checked(s, r).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => e.into_response(),
    }
}

async fn start_checked(s: Arc<AppState>, r: StartRequest) -> Result<Value, ApiError> {
    if let Some(run) = s.sequence.lock().unwrap().as_ref() {
        let st = run.sequencer.state();
        if !matches!(st, RunnerState::Idle | RunnerState::Finished { .. } | RunnerState::Failed { .. }) {
            return Err(ApiError(StatusCode::CONFLICT, "a sequence is already running".into()));
        }
    }
    let camera = s
        .devices
        .iter()
        .filter_map(|d| match d {
            AnyDevice::Camera(c) => Some(c.clone()),
            _ => None,
        })
        .find(|c| match &r.camera {
            Some(id) => &c.info().id == id,
            None => connected(&c.state()),
        })
        .ok_or_else(|| ApiError(StatusCode::CONFLICT, "no connected camera".into()))?;
    let mount = s.devices.iter().find_map(|d| match d {
        AnyDevice::Mount(m) if connected(&m.state()) => Some(m.clone()),
        _ => None,
    });
    let guider = s.guider.read().await.clone();
    let stamp = jiff::Timestamp::now().strftime("%Y%m%dT%H%M%S").to_string();
    let output = s.capture_dir.join("sequences").join(format!("{}_{stamp}", slug(&r.sequence.name)));
    let mut cfg = SequencerConfig::new(&output);
    if let Some(site) = &r.site {
        cfg.sky = Arc::new(EphemerisSky(astro_sky::Site::new(site.lat_deg, site.lon_deg, 0.0)));
    }
    if let Some(g) = r.guiding {
        cfg.guiding = g;
    }
    let seq = Sequencer::new(Rig { camera, mount, guider }, cfg);
    let mut rx = seq.subscribe();
    seq.start(r.sequence.clone())?;

    // Forward events to the WebSocket until the sequencer is dropped.
    let me = Arc::downgrade(&s);
    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(ev) => {
                    let Some(state) = me.upgrade() else { break };
                    forward(&state, &ev);
                    if let astro_capture::EventBody::FrameCaptured(rec) = &ev.body {
                        make_preview(&state, rec.path.clone());
                    }
                }
                Err(RecvError::Lagged(n)) => tracing::warn!("sequence event stream lagged by {n}"),
                Err(RecvError::Closed) => break,
            }
        }
    });
    *s.sequence.lock().unwrap() = Some(Running { sequencer: seq, sequence: r.sequence, output: output.clone() });
    Ok(json!({ "started": true, "output": output }))
}

/// Render a JPEG of a sequence frame for `GET /sequence/last.jpg` and announce it with a
/// `sequence.preview` event (`{path, seq}`), so phones can show the latest frame.
fn make_preview(state: &Arc<AppState>, path: PathBuf) {
    let me = Arc::downgrade(state);
    tokio::task::spawn_blocking(move || {
        let Ok(file) = astro_io::read(&path) else { return };
        let cfa = astro_core::FrameMeta::from_header(&file.header).cfa;
        let preview = astro_core::preview::auto_preview(&file.image, cfa, 1600);
        let Ok(jpeg) = astro_io::export::encode_jpeg(&preview, 85) else { return };
        let Some(s) = me.upgrade() else { return };
        let seq = {
            let mut last = s.sequence_preview.lock().unwrap();
            let seq = last.as_ref().map_or(1, |l| l.0 + 1);
            *last = Some((seq, Arc::new(jpeg)));
            seq
        };
        s.publish("sequence.preview", json!({ "path": path, "seq": seq }));
    });
}

async fn last_jpeg(State(s): State<Arc<AppState>>) -> Result<axum::response::Response, ApiError> {
    use axum::response::IntoResponse;
    let jpeg = s
        .sequence_preview
        .lock()
        .unwrap()
        .as_ref()
        .map(|l| l.1.clone())
        .ok_or_else(|| crate::not_found("sequence frame"))?;
    Ok((
        [(axum::http::header::CONTENT_TYPE, "image/jpeg"), (axum::http::header::CACHE_CONTROL, "no-store")],
        jpeg.to_vec(),
    )
        .into_response())
}

fn forward(state: &AppState, ev: &CaptureEvent) {
    if let Ok(text) = serde_json::to_string(ev) {
        state.publish_raw(text);
    }
}

fn running(s: &AppState) -> Result<Sequencer, ApiError> {
    s.sequence.lock().unwrap().as_ref().map(|r| r.sequencer.clone()).ok_or_else(|| crate::not_found("sequence"))
}

async fn status(State(s): State<Arc<AppState>>) -> Json<Value> {
    let guard = s.sequence.lock().unwrap();
    Json(match guard.as_ref() {
        Some(r) => json!({
            "state": r.sequencer.state(),
            "pause_pending": r.sequencer.pause_pending(),
            "exposure": r.sequencer.exposure().map(|e| {
                let remaining = e.remaining_s(jiff::Timestamp::now());
                json!({ "info": e, "remaining_s": remaining })
            }),
            "sequence": r.sequence,
            "output": r.output,
            "log": r.sequencer.log_path(),
        }),
        None => json!({ "state": RunnerState::Idle }),
    })
}

/// The run's session log (all events so far), for clients that connect mid-run.
async fn log(State(s): State<Arc<AppState>>) -> Result<Json<Vec<CaptureEvent>>, ApiError> {
    let path = running(&s)?.log_path();
    let events = tokio::task::spawn_blocking(move || astro_capture::SessionLog::read(&path).unwrap_or_default())
        .await
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(events))
}

macro_rules! command {
    ($name:ident, $method:ident) => {
        async fn $name(State(s): State<Arc<AppState>>) -> Result<Json<RunnerState>, ApiError> {
            let seq = running(&s)?;
            seq.$method()?;
            Ok(Json(seq.state()))
        }
    };
}

command!(pause, pause);
command!(resume, resume);
command!(abort, abort);
command!(skip, skip_block);

#[derive(Deserialize)]
struct BahtinovRequest {
    /// Frame to analyse (FITS/XISF/raw).
    path: PathBuf,
    roi: Roi,
}

async fn bahtinov(Json(r): Json<BahtinovRequest>) -> Result<Json<BahtinovResult>, ApiError> {
    tokio::task::spawn_blocking(move || {
        let file = astro_io::read(&r.path)
            .map_err(|e| ApiError(StatusCode::BAD_REQUEST, format!("{}: {e}", r.path.display())))?;
        let img = match file.meta().cfa {
            Some(p) if file.image.channels() == 1 => {
                astro_calib::debayer(&file.image, p, astro_calib::DebayerMethod::Bilinear)
            }
            _ => file.image,
        };
        astro_capture::bahtinov_analyze(&img, r.roi)
            .map(Json)
            .map_err(|e| ApiError(StatusCode::UNPROCESSABLE_ENTITY, e.to_string()))
    })
    .await
    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
}

/// An example sequence for the editor.
async fn example() -> Json<Value> {
    Json(serde_json::from_str(include_str!("../../astro-capture/schema/sequence-example.json")).unwrap_or(Value::Null))
}

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/sequence", get(status))
        .route("/sequence/example", get(example))
        .route("/sequence/start", post(start))
        .route("/sequence/validate", post(validate))
        .route("/sequence/last.jpg", get(last_jpeg))
        .route("/sequence/pause", post(pause))
        .route("/sequence/resume", post(resume))
        .route("/sequence/abort", post(abort))
        .route("/sequence/skip", post(skip))
        .route("/sequence/log", get(log))
        .route("/focus/bahtinov", post(bahtinov))
}

/// Sequencer conditions backed by `astro-sky` (Meeus-level ephemerides: precession, nutation,
/// aberration) instead of the sequencer's simple built-in model.
pub struct EphemerisSky(pub astro_sky::Site);

impl astro_capture::SkyProvider for EphemerisSky {
    fn altitude_deg(&self, ra_deg: f64, dec_deg: f64, at: jiff::Timestamp) -> Option<f64> {
        use astro_sky::coords::apparent_from_j2000;
        use astro_sky::time::{jd_from_timestamp, jd_tt_from_utc};
        let jd = jd_from_timestamp(at);
        let app = apparent_from_j2000(astro_sky::Equatorial { ra_deg, dec_deg }, jd_tt_from_utc(jd));
        Some(astro_sky::riseset::geometric_horizontal(app, jd, &self.0).alt_deg)
    }

    fn sun_altitude_deg(&self, at: jiff::Timestamp) -> Option<f64> {
        use astro_sky::time::{jd_from_timestamp, jd_tt_from_utc};
        let jd = jd_from_timestamp(at);
        let sun = astro_sky::sun::sun_position(jd_tt_from_utc(jd));
        Some(astro_sky::riseset::geometric_horizontal(sun.equatorial, jd, &self.0).alt_deg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use astro_capture::SkyProvider;

    #[test]
    fn ephemeris_sky_matches_simple_model_roughly() {
        let site = astro_capture::SiteSky { lat_deg: 40.0, lon_deg: -75.0 };
        let eph = EphemerisSky(astro_sky::Site::new(40.0, -75.0, 0.0));
        let t: jiff::Timestamp = "2026-12-11T03:00:00Z".parse().unwrap();
        let (a, b) = (eph.altitude_deg(83.82, -5.39, t).unwrap(), site.altitude_deg(83.82, -5.39, t).unwrap());
        assert!((a - b).abs() < 0.6, "{a} vs {b}");
        let (a, b) = (eph.sun_altitude_deg(t).unwrap(), site.sun_altitude_deg(t).unwrap());
        assert!((a - b).abs() < 0.6, "{a} vs {b}");
        assert!(a < -18.0, "10 pm in December is astronomical night: {a}");
    }
}
