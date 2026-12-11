//! Pull side: fetch a remote manifest and download what the local library lacks.

use std::collections::HashSet;
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use astro_library::{FileRole, Library};
use reqwest::blocking::{Client, RequestBuilder, Response};
use reqwest::header;
use serde::{Deserialize, Serialize};

use crate::{MANIFEST_SCHEMA, Manifest, ManifestEntry, ManifestFilter, Result, SyncError, io_err, sha256_file};

/// Connection options of [`pull`] and [`fetch_manifest`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PullOptions {
    /// Sent as `Authorization: Bearer <token>`.
    pub token: Option<String>,
    /// For `https://` servers with a self-signed certificate: the SHA-256 fingerprint of the
    /// certificate to accept (see [`crate::cert_fingerprint`]); no other certificate is then
    /// accepted. Without it, certificates are checked against the operating system's trust
    /// store.
    pub pinned_cert_sha256: Option<String>,
    /// Replace local sidecars and target/session documents whose content differs from the
    /// remote ones (e.g. review status changed on the laptop). Off by default, so review work
    /// done locally is kept. Image files are never replaced.
    pub overwrite_metadata: bool,
}

/// Progress of a pull, reported after each chunk and each file.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullProgress {
    pub files_done: usize,
    pub files_total: usize,
    pub bytes_done: u64,
    pub bytes_total: u64,
    /// Relative path of the file being transferred (empty before the first one).
    pub current: String,
}

/// Outcome of [`pull`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullReport {
    /// Files listed in the remote manifest (after the filter).
    pub listed: usize,
    /// Files downloaded and verified.
    pub downloaded: usize,
    /// Of `downloaded`, files continued from an earlier partial download.
    pub resumed: usize,
    /// Bytes received in this run.
    pub bytes: u64,
    /// Files already present with the same content at the same path.
    pub present: usize,
    /// Frames (and their sidecars) whose content the local library already has elsewhere.
    pub present_elsewhere: usize,
    /// Relative paths that exist locally with different content and were kept.
    pub kept_local: Vec<String>,
    /// `(relative path, error)` of files that could not be transferred.
    pub failed: Vec<(String, String)>,
    /// Frames added to the local index.
    pub indexed: usize,
    /// True when the pull stopped early because the cancel flag was set. Partial downloads are
    /// kept as `<file>.part` and resumed by the next pull.
    pub cancelled: bool,
}

/// How long the server may take to build a manifest.
const MANIFEST_TIMEOUT: Duration = Duration::from_secs(3 * 3600);

/// Bytes read per chunk while downloading.
const CHUNK: usize = 256 * 1024;

fn http_err(e: reqwest::Error) -> SyncError {
    // reqwest's own message hides the cause ("error sending request"); find the TLS reason.
    let mut source: Option<&(dyn std::error::Error + 'static)> = Some(&e);
    while let Some(err) = source {
        let text = err.to_string();
        if let Some(i) = text.find(crate::tls::PIN_MISMATCH) {
            return SyncError::PinMismatch(format!(
                "{}. The server's certificate changed or this is a different machine: check the \
                 fingerprint on the server's Settings → Pairing page and pass it with --pin.",
                &text[i..]
            ));
        }
        source = err.source();
    }
    let mut msg = e.to_string();
    let mut cause = std::error::Error::source(&e);
    while let Some(c) = cause {
        msg.push_str(": ");
        msg.push_str(&c.to_string());
        cause = c.source();
    }
    SyncError::Http(msg)
}

fn client(opts: &PullOptions) -> Result<Client> {
    Client::builder()
        .tls_backend_preconfigured(crate::tls::client_config(opts.pinned_cert_sha256.as_deref())?)
        .connect_timeout(Duration::from_secs(10))
        // Per connect/read/write operation in the blocking client, not for a whole download.
        .timeout(Duration::from_secs(60))
        .build()
        .map_err(http_err)
}

fn with_auth(req: RequestBuilder, opts: &PullOptions) -> RequestBuilder {
    match &opts.token {
        Some(t) => req.bearer_auth(t),
        None => req,
    }
}

/// `Err` for a non-success status, with the body text.
fn check(resp: Response) -> Result<Response> {
    let status = resp.status();
    if status.is_success() {
        return Ok(resp);
    }
    let url = resp.url().to_string();
    let body = resp.text().unwrap_or_default();
    Err(SyncError::Status { url, status: status.as_u16(), body: body.chars().take(500).collect() })
}

fn base(url: &str) -> String {
    url.trim_end_matches('/').to_owned()
}

fn get_manifest(client: &Client, base_url: &str, opts: &PullOptions, filter: &ManifestFilter) -> Result<Manifest> {
    let url = format!("{}/sync/manifest", base(base_url));
    let mut query: Vec<(&str, String)> = Vec::new();
    if let Some(s) = &filter.since {
        query.push(("since", s.clone()));
    }
    if let Some(t) = &filter.target {
        query.push(("target", t.clone()));
    }
    if filter.calibration {
        query.push(("calibration", "true".to_owned()));
    }
    // The first manifest of a large library hashes every file on the server: allow for it.
    let req = client.get(&url).query(&query).timeout(MANIFEST_TIMEOUT);
    let resp = check(with_auth(req, opts).send().map_err(http_err)?)?;
    let manifest: Manifest = resp.json().map_err(http_err)?;
    if manifest.schema != MANIFEST_SCHEMA {
        return Err(SyncError::Invalid(format!("{url}: unsupported manifest schema {}", manifest.schema)));
    }
    Ok(manifest)
}

/// Fetch the manifest of the library served at `base_url` (the prefix the sync routes are
/// nested under, e.g. `http://laptop:7878/api/v1`). Useful for a dry run.
pub fn fetch_manifest(base_url: &str, opts: &PullOptions, filter: &ManifestFilter) -> Result<Manifest> {
    get_manifest(&client(opts)?, base_url, opts, filter)
}

/// A manifest path, checked to stay inside the library and away from its private files.
fn safe_rel(rel: &str) -> Result<PathBuf> {
    let bad = || SyncError::Invalid(format!("unsafe path in manifest: {rel:?}"));
    if rel.is_empty() || rel.contains('\\') || rel.contains(':') {
        return Err(bad());
    }
    let mut out = PathBuf::new();
    for part in rel.split('/') {
        let p = Path::new(part);
        match p.components().next() {
            Some(Component::Normal(_)) if p.components().count() == 1 && !part.starts_with('.') => out.push(part),
            _ => return Err(bad()),
        }
    }
    let first = rel.split('/').next().unwrap_or_default();
    if !matches!(first, "targets" | "calibration" | "projects") {
        return Err(bad());
    }
    Ok(out)
}

/// Is `role` a metadata document (sidecar, target or session JSON)?
fn is_metadata(role: FileRole) -> bool {
    matches!(role, FileRole::Sidecar | FileRole::TargetDoc | FileRole::SessionDoc)
}

/// `<file>.part`.
fn part_path(dest: &Path) -> PathBuf {
    let mut s = dest.as_os_str().to_owned();
    s.push(".part");
    s.into()
}

enum Fetched {
    Done { bytes: u64, resumed: bool },
    Cancelled { bytes: u64 },
}

struct Transfer<'a> {
    client: &'a Client,
    base: String,
    opts: &'a PullOptions,
    cancel: &'a AtomicBool,
    progress: &'a dyn Fn(PullProgress),
    state: PullProgress,
}

impl Transfer<'_> {
    fn report(&self) {
        (self.progress)(self.state.clone());
    }

    /// Download `e` to `dest` via `<dest>.part` (resuming it), verify, rename into place.
    fn fetch(&mut self, e: &ManifestEntry, dest: &Path) -> Result<Fetched> {
        let part = part_path(dest);
        if let Some(dir) = dest.parent() {
            std::fs::create_dir_all(dir).map_err(io_err(dir))?;
        }
        let mut have = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
        if have > e.size {
            std::fs::remove_file(&part).map_err(io_err(&part))?;
            have = 0;
        }
        let resumed = have > 0;
        self.state.bytes_done += have;
        let mut received = 0;
        if have < e.size {
            let url = format!("{}/sync/files/{}", self.base, e.sha256);
            let mut req = self.client.get(&url);
            if have > 0 {
                req = req.header(header::RANGE, format!("bytes={have}-"));
            }
            let mut resp = check(with_auth(req, self.opts).send().map_err(http_err)?)?;
            let mut out = if resp.status() == reqwest::StatusCode::PARTIAL_CONTENT {
                let start = resp
                    .headers()
                    .get(header::CONTENT_RANGE)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.strip_prefix("bytes "))
                    .and_then(|v| v.split('-').next())
                    .and_then(|v| v.parse::<u64>().ok());
                if start != Some(have) {
                    return Err(SyncError::Http(format!("{url}: server resumed at {start:?}, expected {have}")));
                }
                OpenOptions::new().append(true).open(&part).map_err(io_err(&part))?
            } else {
                // Full content: start over.
                self.state.bytes_done -= have;
                have = 0;
                std::fs::File::create(&part).map_err(io_err(&part))?
            };
            let mut buf = vec![0u8; CHUNK];
            loop {
                if self.cancel.load(Ordering::Relaxed) {
                    out.flush().map_err(io_err(&part))?;
                    return Ok(Fetched::Cancelled { bytes: received });
                }
                let n = resp.read(&mut buf).map_err(|err| SyncError::Http(format!("{url}: {err}")))?;
                if n == 0 {
                    break;
                }
                out.write_all(&buf[..n]).map_err(io_err(&part))?;
                received += n as u64;
                self.state.bytes_done += n as u64;
                self.report();
            }
            out.sync_all().map_err(io_err(&part))?;
        }
        let size = std::fs::metadata(&part).map_err(io_err(&part))?.len();
        if size != e.size {
            // Short transfer (connection dropped): keep the part for the next run.
            return Err(SyncError::Http(format!("{}: received {size} of {} bytes", e.path, e.size)));
        }
        let got = sha256_file(&part)?;
        if got != e.sha256 {
            let _ = std::fs::remove_file(&part);
            return Err(SyncError::Invalid(format!(
                "{}: SHA-256 mismatch (expected {}, got {got}); download discarded",
                e.path, e.sha256
            )));
        }
        if e.mtime_ns > 0
            && let Ok(f) = OpenOptions::new().write(true).open(&part)
        {
            let _ = f.set_modified(UNIX_EPOCH + Duration::from_nanos(e.mtime_ns.unsigned_abs()));
        }
        std::fs::rename(&part, dest).map_err(io_err(dest))?;
        Ok(Fetched::Done { bytes: received, resumed: resumed && have > 0 })
    }
}

/// Pull new files from the library served at `base_url` (e.g. `http://laptop:7878/api/v1`)
/// into `lib`:
///
/// 1. fetch the manifest (restricted by `filter`);
/// 2. skip frames whose content (BLAKE3) the local index already has, at any path, together
///    with their sidecars; skip files present at the same path with the same SHA-256; keep local
///    files whose content differs (metadata documents are replaced only with
///    [`PullOptions::overwrite_metadata`]);
/// 3. download the rest — images first, then their sidecars — to `<file>.part`, resuming an
///    existing part with an HTTP `Range` request, verify size and SHA-256, and rename it to the
///    same relative path as on the server;
/// 4. add the new files to the index with [`Library::refresh`] (existing rows keep their ids).
///
/// Per-file problems are listed in [`PullReport::failed`]; `Err` is returned when the manifest
/// cannot be fetched or the index cannot be updated. Cancelling keeps finished files (they are
/// indexed) and the current `.part`. Blocking; async callers should use `spawn_blocking`.
pub fn pull(
    base_url: &str,
    opts: &PullOptions,
    lib: &Library,
    filter: &ManifestFilter,
    progress: &dyn Fn(PullProgress),
    cancel: &AtomicBool,
) -> Result<PullReport> {
    let client = client(opts)?;
    let manifest = get_manifest(&client, base_url, opts, filter)?;
    let mut report = PullReport { listed: manifest.files.len(), ..Default::default() };

    // Decide what to fetch.
    let mut elsewhere: HashSet<String> = HashSet::new();
    let mut todo: Vec<(&ManifestEntry, PathBuf)> = Vec::new();
    for e in &manifest.files {
        let rel = match safe_rel(&e.path) {
            Ok(r) => r,
            Err(err) => {
                report.failed.push((e.path.clone(), err.to_string()));
                continue;
            }
        };
        let dest = lib.root().join(rel);
        if e.role == FileRole::Frame
            && let Some(h) = &e.content_hash
            && lib.has_frame_hash(h)?
        {
            if dest.is_file() {
                report.present += 1;
            } else {
                report.present_elsewhere += 1;
                elsewhere.insert(format!("{}.json", e.path));
            }
            continue;
        }
        if elsewhere.contains(&e.path) {
            report.present_elsewhere += 1;
            continue;
        }
        if dest.exists() {
            let same = std::fs::metadata(&dest).is_ok_and(|m| m.len() == e.size) && sha256_file(&dest)? == e.sha256;
            if same {
                report.present += 1;
                continue;
            }
            if !(is_metadata(e.role) && opts.overwrite_metadata) {
                report.kept_local.push(e.path.clone());
                continue;
            }
        }
        todo.push((e, dest));
    }
    // A sidecar's image may come later in path order: drop sidecars of frames found elsewhere.
    todo.retain(|(e, _)| {
        let drop = elsewhere.contains(&e.path);
        if drop {
            report.present_elsewhere += 1;
        }
        !drop
    });
    // Images before metadata, so an interrupted pull never leaves a sidecar without its file.
    todo.sort_by_key(|(e, _)| (is_metadata(e.role), e.path.clone()));

    let mut t = Transfer {
        client: &client,
        base: base(base_url),
        opts,
        cancel,
        progress,
        state: PullProgress {
            files_total: todo.len(),
            bytes_total: todo.iter().map(|(e, _)| e.size).sum(),
            ..Default::default()
        },
    };
    t.report();
    for (e, dest) in &todo {
        if cancel.load(Ordering::Relaxed) {
            report.cancelled = true;
            break;
        }
        t.state.current = e.path.clone();
        let before = t.state.bytes_done;
        match t.fetch(e, dest) {
            Ok(Fetched::Done { bytes, resumed }) => {
                report.downloaded += 1;
                report.resumed += usize::from(resumed);
                report.bytes += bytes;
            }
            Ok(Fetched::Cancelled { bytes }) => {
                report.bytes += bytes;
                report.cancelled = true;
                break;
            }
            Err(err) => {
                report.failed.push((e.path.clone(), err.to_string()));
                // Keep the byte counter consistent with the files still expected.
                t.state.bytes_done = before + e.size;
            }
        }
        t.state.files_done += 1;
        t.report();
    }
    if report.downloaded > 0 {
        report.indexed = lib.refresh()?;
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_paths_are_confined() {
        assert!(safe_rel("targets/m42/sessions/2026-12-08_site/lights/nofilter/a.fits").is_ok());
        assert!(safe_rel("calibration/cam/masters/m.fits.json").is_ok());
        for bad in [
            "",
            "../x",
            "targets/../../x",
            "/etc/passwd",
            "C:/x",
            "targets\\x",
            "index.sqlite",
            "library.json",
            "cache/previews/a.jpg",
            "targets//x",
            "targets/.hidden",
        ] {
            assert!(safe_rel(bad).is_err(), "{bad}");
        }
    }
}
