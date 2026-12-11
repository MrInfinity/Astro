//! Core types shared by every astro-app crate.
//!
//! * [`Image`]: planar `f32` pixel buffer (rows top-down).
//! * [`Header`]: ordered FITS-style keyword list, also used for XISF `FITSKeyword`s.
//! * [`FrameMeta`]: typed acquisition metadata, mapped to/from the keywords that
//!   Siril, PixInsight and NINA understand.
//! * [`stats`], [`stretch`], [`preview`]: statistics and display helpers.
//! * [`synth`]: deterministic synthetic star fields for tests and simulated devices.
//!
//! ## Sample value convention
//! Integer data is normalized by the full scale of its storage format, so a 16-bit
//! sample of 65535 ADU becomes `1.0` (the convention PixInsight and Siril use).
//! Camera raw data (12/14-bit stored in 16-bit containers) therefore occupies
//! `0.0..=0.25` for a 14-bit sensor. Floating-point files are read as-is.

pub mod angle;
pub mod cfa;
pub mod geom;
pub mod header;
pub mod image;
pub mod meta;
pub mod preview;
pub mod rng;
pub mod stats;
pub mod stretch;
pub mod synth;

pub use cfa::CfaPattern;
pub use header::{Card, Header, HeaderValue};
pub use image::Image;
pub use meta::{FrameKind, FrameMeta};
pub use stats::Stats;

/// Full scale used to normalize 16-bit integer samples.
pub const U16_SCALE: f32 = 65535.0;

/// Errors raised by core types.
#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    #[error("invalid image dimensions: {width}x{height}x{channels} needs {expected} samples, got {actual}")]
    Dimensions { width: usize, height: usize, channels: usize, expected: usize, actual: usize },
    #[error("{0}")]
    Invalid(String),
}

pub type Result<T, E = CoreError> = std::result::Result<T, E>;
