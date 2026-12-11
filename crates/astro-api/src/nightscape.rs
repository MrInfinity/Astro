//! Nightscapes: a registered sky stack and an unregistered foreground stack blended through a
//! sky mask (see `astro-nightscape` and docs/M6.md).
//!
//! - `POST /nightscape/stack`: run (body: `astro_nightscape::NightscapeOptions`). Progress
//!   arrives as `nightscape.progress` events, the result as `nightscape.done`
//!   (`{ok, report}` or `{ok: false, error}`).
//! - `GET /nightscape/status`: whether a stack is running, and the last result.
//! - `POST /nightscape/cancel`.
//! - `POST /nightscape/mask-preview {lights, mask?, max_dim?, overlay?}`: a JPEG of the median
//!   of up to 9 lights with the sky mask overlaid. Headers: `x-nightscape-preview` carries
//!   `{width, height, frame_width, frame_height, horizon, frames_used, groups}` as JSON
//!   (`horizon` is the auto-detected or given polyline in frame pixels, for editing).

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use astro_nightscape::{MaskSource, NightscapeOptions};
use axum::Json;
use axum::extract::State;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{ApiError, AppState};

/// The running stack, if any, and the last result.
#[derive(Default)]
pub(crate) struct NightscapeState {
    cancel: Mutex<Option<Arc<AtomicBool>>>,
    last: Mutex<Option<Value>>,
}

fn bad(e: impl std::fmt::Display) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, e.to_string())
}

async fn stack(State(s): State<Arc<AppState>>, Json(opts): Json<NightscapeOptions>) -> Result<Json<Value>, ApiError> {
    if opts.lights.is_empty() {
        return Err(bad("choose the light frames (files or a folder)"));
    }
    if let Some(p) = opts.lights.iter().find(|p| !p.exists()) {
        return Err(bad(format!("{} does not exist", p.display())));
    }
    if opts.output.as_os_str().is_empty() {
        return Err(bad("choose an output file (.xisf or .fits)"));
    }
    let cancel = {
        let mut slot = s.nightscape.cancel.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_some() {
            return Err(ApiError(StatusCode::CONFLICT, "a nightscape stack is already running".into()));
        }
        let c = Arc::new(AtomicBool::new(false));
        *slot = Some(c.clone());
        c
    };
    let me = s.clone();
    tokio::task::spawn_blocking(move || {
        // At most ~10 progress events a second, plus every stage change.
        let mut last_sent: Option<(astro_nightscape::Stage, Instant)> = None;
        let progress = |p: astro_nightscape::Progress| {
            let now = Instant::now();
            let due = match last_sent {
                Some((stage, t)) => stage != p.stage || now - t >= Duration::from_millis(100),
                None => true,
            };
            if due {
                last_sent = Some((p.stage, now));
                me.publish("nightscape.progress", &p);
            }
        };
        let result = match astro_nightscape::run(&opts, progress, &cancel) {
            Ok(report) => json!({ "ok": true, "report": report }),
            Err(e) => {
                json!({ "ok": false, "error": e.to_string(), "cancelled": matches!(e, astro_nightscape::NightscapeError::Cancelled) })
            }
        };
        *me.nightscape.cancel.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *me.nightscape.last.lock().unwrap_or_else(|e| e.into_inner()) = Some(result.clone());
        me.publish("nightscape.done", &result);
    });
    Ok(Json(json!({ "started": true })))
}

async fn status(State(s): State<Arc<AppState>>) -> Json<Value> {
    Json(json!({
        "running": s.nightscape.cancel.lock().unwrap_or_else(|e| e.into_inner()).is_some(),
        "last": s.nightscape.last.lock().unwrap_or_else(|e| e.into_inner()).clone(),
    }))
}

async fn cancel(State(s): State<Arc<AppState>>) -> StatusCode {
    match s.nightscape.cancel.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        Some(c) => {
            c.store(true, Ordering::Relaxed);
            StatusCode::NO_CONTENT
        }
        None => StatusCode::NOT_FOUND,
    }
}

#[derive(Deserialize)]
struct PreviewRequest {
    lights: Vec<PathBuf>,
    #[serde(default)]
    mask: MaskSource,
    #[serde(default)]
    max_dim: Option<usize>,
    #[serde(default)]
    overlay: Option<bool>,
}

async fn mask_preview(Json(r): Json<PreviewRequest>) -> Result<Response, ApiError> {
    if r.lights.is_empty() {
        return Err(bad("choose the light frames (files or a folder)"));
    }
    let max_dim = r.max_dim.unwrap_or(1200);
    let overlay = r.overlay.unwrap_or(true);
    let p = tokio::task::spawn_blocking(move || {
        astro_nightscape::mask_preview(&r.lights, &r.mask, max_dim, overlay, &AtomicBool::new(false))
    })
    .await
    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| match e {
        astro_nightscape::NightscapeError::Input(m) | astro_nightscape::NightscapeError::Read(m) => bad(m),
        other => ApiError(StatusCode::UNPROCESSABLE_ENTITY, other.to_string()),
    })?;
    let info = serde_json::to_string(&p).unwrap_or_default();
    let mut resp = p.jpeg.into_response();
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("image/jpeg"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Ok(v) = HeaderValue::from_str(&info) {
        h.insert(header::HeaderName::from_static("x-nightscape-preview"), v);
    }
    Ok(resp)
}

pub(crate) fn routes() -> axum::Router<Arc<AppState>> {
    axum::Router::new()
        .route("/nightscape/stack", post(stack))
        .route("/nightscape/status", get(status))
        .route("/nightscape/cancel", post(cancel))
        .route("/nightscape/mask-preview", post(mask_preview))
}
