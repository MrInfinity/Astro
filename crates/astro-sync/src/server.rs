//! HTTP side: `GET /sync/manifest` and `GET /sync/files/{sha256}` (with `Range`).

use std::collections::HashMap;
use std::io::SeekFrom;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use astro_library::Library;
use axum::Router;
use axum::body::Body;
use axum::extract::{Path as UrlPath, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Json, Response};
use axum::routing::get;
use tokio::io::{AsyncReadExt, AsyncSeekExt};

use crate::{Manifest, ManifestFilter, SyncError, build_manifest};

struct SyncState {
    lib: Arc<Library>,
    /// SHA-256 → file, for every file listed in a manifest built by this server.
    by_hash: RwLock<HashMap<String, PathBuf>>,
}

type Shared = Arc<SyncState>;

/// The sync routes, relative to where the caller nests them (`/api/v1` in `astrod`):
///
/// * `GET /sync/manifest?since=YYYY-MM-DD&target=<name>&calibration=<bool>` →
///   [`Manifest`] as JSON (`400` for a bad `since`).
/// * `GET /sync/files/{sha256}` → the file's bytes (`application/octet-stream`), honoring a
///   single `Range: bytes=…` with `206 Partial Content` (`416` when unsatisfiable);
///   `404` for hashes that are not in a manifest of this library.
///
/// No authentication is done here; the caller adds its middleware.
pub fn routes<S>(library: Arc<Library>) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    let state: Shared = Arc::new(SyncState { lib: library, by_hash: RwLock::new(HashMap::new()) });
    Router::new().route("/sync/manifest", get(manifest)).route("/sync/files/{sha256}", get(file)).with_state(state)
}

fn error(code: StatusCode, msg: impl Into<String>) -> Response {
    (code, msg.into()).into_response()
}

fn sync_error(e: SyncError) -> Response {
    let code = match &e {
        SyncError::Invalid(_) => StatusCode::BAD_REQUEST,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    error(code, e.to_string())
}

/// Build a manifest on the blocking pool and remember its files by hash.
async fn build(state: &Shared, filter: ManifestFilter) -> Result<Manifest, Response> {
    let s = state.clone();
    let (manifest, located) = tokio::task::spawn_blocking(move || -> crate::Result<_> {
        let manifest = build_manifest(&s.lib, &filter)?;
        // Where each listed file's bytes are (archived frames may live outside the library).
        let mut paths: HashMap<String, PathBuf> = s.lib.library_files()?.into_iter().map(|f| (f.rel, f.path)).collect();
        let located: Vec<(String, PathBuf)> =
            manifest.files.iter().filter_map(|e| Some((e.sha256.clone(), paths.remove(&e.path)?))).collect();
        Ok((manifest, located))
    })
    .await
    .map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, format!("manifest task failed: {e}")))?
    .map_err(sync_error)?;
    state.by_hash.write().unwrap_or_else(|e| e.into_inner()).extend(located);
    Ok(manifest)
}

async fn manifest(State(state): State<Shared>, Query(filter): Query<ManifestFilter>) -> Response {
    match build(&state, filter).await {
        Ok(m) => Json(m).into_response(),
        Err(r) => r,
    }
}

/// A byte range `[start, end]` (inclusive) of a file of `len` bytes, from a `Range` header.
/// `Ok(None)`: no usable single range (serve the whole file). `Err(())`: unsatisfiable.
fn parse_range(value: &str, len: u64) -> Result<Option<(u64, u64)>, ()> {
    let Some(spec) = value.trim().strip_prefix("bytes=") else { return Ok(None) };
    if spec.contains(',') {
        return Ok(None); // Multiple ranges: allowed to answer with the full content.
    }
    let Some((a, b)) = spec.split_once('-') else { return Ok(None) };
    let (a, b) = (a.trim(), b.trim());
    let range = if a.is_empty() {
        // Suffix: the last `b` bytes.
        let n: u64 = b.parse().map_err(|_| ())?;
        if n == 0 || len == 0 {
            return Err(());
        }
        (len.saturating_sub(n), len - 1)
    } else {
        let start: u64 = a.parse().map_err(|_| ())?;
        let end = if b.is_empty() { len.saturating_sub(1) } else { b.parse::<u64>().map_err(|_| ())?.min(len - 1) };
        if start >= len || end < start {
            return Err(());
        }
        (start, end)
    };
    Ok(Some(range))
}

async fn file(State(state): State<Shared>, UrlPath(sha256): UrlPath<String>, headers: HeaderMap) -> Response {
    let sha256 = sha256.to_ascii_lowercase();
    if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        return error(StatusCode::BAD_REQUEST, "expected a 64-digit hex SHA-256");
    }
    let lookup = |s: &Shared| s.by_hash.read().unwrap_or_else(|e| e.into_inner()).get(&sha256).cloned();
    let path = match lookup(&state) {
        Some(p) => p,
        None => {
            // Not served yet (e.g. the server restarted since the client got its manifest).
            if let Err(r) = build(&state, ManifestFilter::default()).await {
                return r;
            }
            match lookup(&state) {
                Some(p) => p,
                None => return error(StatusCode::NOT_FOUND, format!("no file with SHA-256 {sha256}")),
            }
        }
    };
    let mut file = match tokio::fs::File::open(&path).await {
        Ok(f) => f,
        Err(e) => return error(StatusCode::NOT_FOUND, format!("{}: {e}", path.display())),
    };
    let len = match file.metadata().await {
        Ok(m) => m.len(),
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, format!("{}: {e}", path.display())),
    };
    let range = match headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
        Some(v) => match parse_range(v, len) {
            Ok(r) => r,
            Err(()) => {
                return Response::builder()
                    .status(StatusCode::RANGE_NOT_SATISFIABLE)
                    .header(header::CONTENT_RANGE, format!("bytes */{len}"))
                    .body(Body::empty())
                    .unwrap_or_else(|_| StatusCode::RANGE_NOT_SATISFIABLE.into_response());
            }
        },
        None => None,
    };
    let (status, start, count) = match range {
        Some((a, b)) => (StatusCode::PARTIAL_CONTENT, a, b - a + 1),
        None => (StatusCode::OK, 0, len),
    };
    if start > 0
        && let Err(e) = file.seek(SeekFrom::Start(start)).await
    {
        return error(StatusCode::INTERNAL_SERVER_ERROR, format!("{}: {e}", path.display()));
    }
    let body = Body::from_stream(tokio_util::io::ReaderStream::with_capacity(file.take(count), 256 * 1024));
    let mut resp = Response::new(body);
    *resp.status_mut() = status;
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/octet-stream"));
    h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(count));
    if let Ok(etag) = HeaderValue::from_str(&format!("\"{sha256}\"")) {
        h.insert(header::ETAG, etag);
    }
    if range.is_some()
        && let Ok(v) = HeaderValue::from_str(&format!("bytes {start}-{}/{len}", start + count - 1))
    {
        h.insert(header::CONTENT_RANGE, v);
    }
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        assert_eq!(parse_range("bytes=0-9", 100), Ok(Some((0, 9))));
        assert_eq!(parse_range("bytes=90-", 100), Ok(Some((90, 99))));
        assert_eq!(parse_range("bytes=-10", 100), Ok(Some((90, 99))));
        assert_eq!(parse_range("bytes=-1000", 100), Ok(Some((0, 99))));
        assert_eq!(parse_range("bytes=50-1000", 100), Ok(Some((50, 99))));
        assert_eq!(parse_range("bytes=100-", 100), Err(()));
        assert_eq!(parse_range("bytes=9-3", 100), Err(()));
        assert_eq!(parse_range("bytes=0-1,5-6", 100), Ok(None));
        assert_eq!(parse_range("items=0-1", 100), Ok(None));
        assert_eq!(parse_range("bytes=x-", 100), Err(()));
    }
}
