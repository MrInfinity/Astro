//! Error type of the library crate.

use std::path::Path;

/// Errors raised by [`crate::Library`].
#[derive(Debug, thiserror::Error)]
pub enum LibraryError {
    #[error("{path}: {source}")]
    Io { path: String, source: std::io::Error },
    #[error("index database: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("{path}: invalid JSON: {source}")]
    Json { path: String, source: serde_json::Error },
    #[error(transparent)]
    Image(#[from] astro_io::IoError),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("invalid input: {0}")]
    Invalid(String),
    #[error("{0}")]
    Unsupported(String),
}

pub type Result<T, E = LibraryError> = std::result::Result<T, E>;

/// Attach a path to an I/O error.
pub(crate) fn io_err(path: &Path) -> impl FnOnce(std::io::Error) -> LibraryError + '_ {
    move |source| LibraryError::Io { path: path.display().to_string(), source }
}

/// Attach a path to a JSON error.
pub(crate) fn json_err(path: &Path) -> impl FnOnce(serde_json::Error) -> LibraryError + '_ {
    move |source| LibraryError::Json { path: path.display().to_string(), source }
}
