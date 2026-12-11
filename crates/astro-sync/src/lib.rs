//! Laptop → desktop library sync for astro-app (`docs/DESIGN.md` §8 "Sync", §12).
//!
//! The field laptop serves its library with [`routes`] (nested by `astrod` under `/api/v1`,
//! behind its auth middleware):
//!
//! * `GET /sync/manifest?since=YYYY-MM-DD&target=M42&calibration=true` — a [`Manifest`]
//!   (`astro-app/sync-manifest@1`): every transferable library file (raw frames, sidecars,
//!   masters, stacks, target/session documents; never previews, caches or the index database)
//!   with size, modification time, SHA-256 and target/session/kind metadata. SHA-256 values are
//!   cached in the library index (keyed by path, size and mtime) and computed in parallel, so
//!   only new or changed files are hashed.
//! * `GET /sync/files/{sha256}` — the content of a file listed in a manifest, with single-range
//!   HTTP `Range` support (`206 Partial Content`) for resumable downloads.
//!
//! The desktop calls [`pull`]: fetch the manifest, skip what it already has (same path and hash,
//! or the same frame content anywhere in the library), download the rest to `<file>.part` with
//! `Range` resume, verify SHA-256, rename into the same relative path, then
//! [`astro_library::Library::refresh`] the index. A plain folder copy followed by a reindex
//! remains equivalent.
//!
//! HTTPS: the client verifies certificates with the operating system's trust store, or — for
//! `astrod`'s self-signed certificate — only against a pinned SHA-256 certificate fingerprint
//! ([`PullOptions::pinned_cert_sha256`], see [`cert_fingerprint`]).

mod client;
mod manifest;
mod server;
mod tls;

pub use client::{PullOptions, PullProgress, PullReport, fetch_manifest, pull};
pub use manifest::{MANIFEST_SCHEMA, Manifest, ManifestEntry, ManifestFilter, build_manifest};
pub use server::routes;
pub use tls::{cert_fingerprint, parse_fingerprint};

/// Errors raised by sync.
#[derive(Debug, thiserror::Error)]
pub enum SyncError {
    #[error(transparent)]
    Library(#[from] astro_library::LibraryError),
    #[error("{path}: {source}")]
    Io { path: String, source: std::io::Error },
    #[error("HTTP request failed: {0}")]
    Http(String),
    #[error("{0}")]
    PinMismatch(String),
    #[error("{url}: server answered {status}: {body}")]
    Status { url: String, status: u16, body: String },
    #[error("invalid input: {0}")]
    Invalid(String),
}

/// Result type of this crate.
pub type Result<T, E = SyncError> = std::result::Result<T, E>;

pub(crate) fn io_err(path: &std::path::Path) -> impl FnOnce(std::io::Error) -> SyncError + '_ {
    move |source| SyncError::Io { path: path.display().to_string(), source }
}

/// Lower-case hex of `bytes`.
pub(crate) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

/// SHA-256 (lower-case hex) of a file, streamed.
pub(crate) fn sha256_file(path: &std::path::Path) -> Result<String> {
    use sha2::Digest;
    use std::io::Read;
    let mut file = std::fs::File::open(path).map_err(io_err(path))?;
    let mut h = sha2::Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = file.read(&mut buf).map_err(io_err(path))?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex(&h.finalize()))
}
