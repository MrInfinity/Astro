//! Laptop → desktop sync and raw-frame archiving.
//!
//! The serving side (`GET /sync/manifest`, `GET /sync/files/{sha256}`) comes from `astro-sync`
//! and is merged into the router when a library is open; it sits behind the pairing check like
//! every other API route, so the desktop must be paired with the laptop (its token goes in
//! `Authorization: Bearer`).
//!
//! This module adds the pulling side for the desktop (`POST /sync/pull`, progress as
//! `sync.progress` events) and archive/restore of a target's raw lights.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{ApiError, AppState};

/// The running pull or archive, if any.
#[derive(Default)]
pub(crate) struct SyncState {
    cancel: Mutex<Option<Arc<AtomicBool>>>,
    last: Mutex<Option<Value>>,
}

fn library(s: &AppState) -> Result<Arc<astro_library::Library>, ApiError> {
    s.library()
        .map(|l| l.library.clone())
        .ok_or_else(|| ApiError(StatusCode::SERVICE_UNAVAILABLE, "no library is open".into()))
}

/// Claim the single sync/archive slot.
fn begin(s: &AppState) -> Result<Arc<AtomicBool>, ApiError> {
    let mut slot = s.sync.cancel.lock().expect("sync lock");
    if slot.is_some() {
        return Err(ApiError(StatusCode::CONFLICT, "a sync or archive is already running".into()));
    }
    let c = Arc::new(AtomicBool::new(false));
    *slot = Some(c.clone());
    Ok(c)
}

fn finish(s: &AppState, kind: &str, result: Value) {
    *s.sync.cancel.lock().expect("sync lock") = None;
    *s.sync.last.lock().expect("sync lock") = Some(json!({ "kind": kind, "result": result }));
    s.publish(&format!("{kind}.done"), &result);
}

#[derive(Deserialize)]
struct PullRequest {
    /// The laptop's address, e.g. `http://192.168.1.20:7600` (the `/api/v1` suffix is added).
    url: String,
    /// The desktop's device token from pairing with the laptop.
    #[serde(default)]
    token: Option<String>,
    /// SHA-256 fingerprint of the laptop's certificate (with `--tls`).
    #[serde(default)]
    pinned_cert_sha256: Option<String>,
    #[serde(default)]
    since: Option<String>,
    #[serde(default)]
    target: Option<String>,
    #[serde(default)]
    calibration: bool,
    #[serde(default)]
    overwrite_metadata: bool,
    /// Only list what would be downloaded.
    #[serde(default)]
    dry_run: bool,
}

fn api_base(url: &str) -> String {
    let u = url.trim().trim_end_matches('/');
    if u.ends_with("/api/v1") { u.to_owned() } else { format!("{u}/api/v1") }
}

async fn pull(State(s): State<Arc<AppState>>, Json(r): Json<PullRequest>) -> Result<Json<Value>, ApiError> {
    let lib = library(&s)?;
    let base = api_base(&r.url);
    let opts = astro_sync::PullOptions {
        token: r.token.filter(|t| !t.is_empty()),
        pinned_cert_sha256: r.pinned_cert_sha256.filter(|t| !t.is_empty()),
        overwrite_metadata: r.overwrite_metadata,
    };
    let filter = astro_sync::ManifestFilter { since: r.since, target: r.target, calibration: r.calibration };
    if r.dry_run {
        let m = tokio::task::spawn_blocking(move || astro_sync::fetch_manifest(&base, &opts, &filter))
            .await
            .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
            .map_err(|e| ApiError(StatusCode::BAD_GATEWAY, e.to_string()))?;
        let bytes: u64 = m.files.iter().map(|f| f.size).sum();
        return Ok(Json(json!({ "files": m.files.len(), "bytes": bytes, "manifest": m })));
    }
    let cancel = begin(&s)?;
    let me = s.clone();
    tokio::task::spawn_blocking(move || {
        let progress = |p: astro_sync::PullProgress| me.publish("sync.progress", &p);
        let result = match astro_sync::pull(&base, &opts, &lib, &filter, &progress, &cancel) {
            Ok(report) => json!({ "ok": true, "report": report }),
            Err(e) => json!({ "ok": false, "error": e.to_string() }),
        };
        finish(&me, "sync", result);
    });
    Ok(Json(json!({ "started": true })))
}

#[derive(Deserialize)]
struct ArchiveRequest {
    /// Archive folder (any path or SMB share), outside the library.
    archive_root: PathBuf,
    /// Copy instead of move.
    #[serde(default)]
    copy: bool,
}

async fn archive_target(
    State(s): State<Arc<AppState>>,
    Path(id): Path<i64>,
    Json(r): Json<ArchiveRequest>,
) -> Result<Json<Value>, ApiError> {
    let lib = library(&s)?;
    let cancel = begin(&s)?;
    let me = s.clone();
    let mode = if r.copy { astro_library::ArchiveMode::Copy } else { astro_library::ArchiveMode::Move };
    tokio::task::spawn_blocking(move || {
        let progress = |p: astro_library::ArchiveProgress| me.publish("archive.progress", &p);
        let result = match lib.archive_target_raws(id, &r.archive_root, mode, &progress, &cancel) {
            Ok(report) => json!({ "ok": true, "target_id": id, "report": report }),
            Err(e) => json!({ "ok": false, "target_id": id, "error": e.to_string() }),
        };
        finish(&me, "archive", result);
    });
    Ok(Json(json!({ "started": true })))
}

async fn restore_target(State(s): State<Arc<AppState>>, Path(id): Path<i64>) -> Result<Json<Value>, ApiError> {
    let lib = library(&s)?;
    let cancel = begin(&s)?;
    let me = s.clone();
    tokio::task::spawn_blocking(move || {
        let progress = |p: astro_library::ArchiveProgress| me.publish("archive.progress", &p);
        let result = match lib.restore_target_raws(id, &progress, &cancel) {
            Ok(report) => json!({ "ok": true, "target_id": id, "report": report }),
            Err(e) => json!({ "ok": false, "target_id": id, "error": e.to_string() }),
        };
        finish(&me, "archive", result);
    });
    Ok(Json(json!({ "started": true })))
}

async fn status(State(s): State<Arc<AppState>>) -> Json<Value> {
    Json(json!({
        "running": s.sync.cancel.lock().expect("sync lock").is_some(),
        "last": s.sync.last.lock().expect("sync lock").clone(),
    }))
}

async fn cancel(State(s): State<Arc<AppState>>) -> StatusCode {
    match s.sync.cancel.lock().expect("sync lock").as_ref() {
        Some(c) => {
            c.store(true, Ordering::Relaxed);
            StatusCode::NO_CONTENT
        }
        None => StatusCode::NOT_FOUND,
    }
}

pub(crate) fn routes() -> axum::Router<Arc<AppState>> {
    axum::Router::new()
        .route("/sync/pull", post(pull))
        .route("/sync/status", get(status))
        .route("/sync/cancel", post(cancel))
        .route("/library/targets/{id}/archive", post(archive_target))
        .route("/library/targets/{id}/restore", post(restore_target))
}

#[cfg(test)]
mod tests {
    #[test]
    fn api_base_adds_prefix_once() {
        assert_eq!(super::api_base("http://a:7600/"), "http://a:7600/api/v1");
        assert_eq!(super::api_base("http://a:7600/api/v1"), "http://a:7600/api/v1");
    }
}
