//! Planetary and lunar lucky imaging (M6). See docs/M6.md.
//!
//! * [`ser`]: SER video reader/writer (streaming, endianness quirk handled).
//! * [`source`]: a frame source over a SER file or a folder of FITS/XISF/TIFF/PNG frames.
//! * [`quality`]: per-frame sharpness (normalized Laplacian variance on a lightly blurred luma).
//! * [`align`]: global alignment (centroid + phase correlation) and multi-point alignment.
//! * [`wavelet`]: Registax-style à trous wavelet sharpening.
//! * [`sim`]: a synthetic Jupiter-like planet seen through turbulence, written to SER.
//! * [`run`]: the whole pipeline as a cancellable job.

use std::path::Path;

pub mod align;
pub mod fft;
pub mod frame;
pub mod pipeline;
pub mod quality;
pub mod ser;
pub mod sim;
pub mod source;
pub mod wavelet;

pub use pipeline::{Keep, PlanetaryOptions, PlanetaryReport, Progress, Rejection, SceneMode, Stage, run};
pub use wavelet::{WaveletParams, sharpen};

#[derive(Debug, thiserror::Error)]
pub enum PlanetaryError {
    #[error("{path}: {source}")]
    Io { path: String, source: std::io::Error },
    #[error("{0}")]
    Format(String),
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    AstroIo(#[from] astro_io::IoError),
    #[error("cancelled")]
    Cancelled,
}

impl PlanetaryError {
    pub(crate) fn io(path: &Path, source: std::io::Error) -> Self {
        Self::Io { path: path.display().to_string(), source }
    }
}

pub type Result<T, E = PlanetaryError> = std::result::Result<T, E>;
