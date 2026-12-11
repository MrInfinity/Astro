//! Post-processing of linear (stacked) images: gradient extraction, stretches, multiscale noise
//! reduction, deconvolution, masks and colour tools, plus the versioned recipe op registry.
//!
//! Modules:
//! * [`background`] — automatic sample grid → 2-D polynomial or thin-plate spline surface →
//!   subtract/divide (ABE/DBE-style gradient removal).
//! * [`stretch`] — MTF / AutoSTF (via [`astro_core::stretch`]), colour-preserving arcsinh
//!   (Lupton et al. 2004), Generalized Hyperbolic Stretch, monotone curves, levels.
//! * [`starlet`] — isotropic undecimated wavelet (à trous, B3 spline) and k-σ thresholding
//!   noise reduction (Starck, Murtagh & Fadili 2010).
//! * [`deconv`] — Richardson–Lucy with Gaussian/Moffat PSF, TV regularization and deringing.
//! * [`masks`] — luminance range masks, star masks and mask algebra.
//! * [`color`] — background neutralization, star-based white balance, saturation, SCNR.
//! * [`starless`] — star removal (classical inpainting or a StarNet-compatible ONNX model with
//!   the `onnx` feature), star layers, recombination and star reduction.
//! * [`ops`] — `op@version` registry ([`apply_op`], [`list_ops`]).
//! * [`recipe`] — DESIGN §2.3 recipe DAGs with a content-addressed cache ([`run_recipe`]).
//!
//! ## Conventions
//! * Images are planar `f32`, linear, normalized so `1.0` = full scale.
//! * Non-finite samples (NaN at stack edges) never enter statistics. Point-wise operations pass
//!   them through unchanged; spatial operations (wavelets, deconvolution, blurs) temporarily fill
//!   them with the plane median and restore NaN afterwards. Masks are always finite.
//! * Every operation is a pure function of its input(s) and a `serde` parameter struct whose
//!   fields all have defaults, so `{}` is always a valid parameter object.

// Parameter validation is written as `!(x > 0.0)` on purpose: the negated form also rejects NaN.
#![allow(clippy::neg_cmp_op_on_partial_ord)]

pub mod background;
pub mod color;
pub mod deconv;
mod linalg;
pub mod masks;
pub mod ops;
pub mod recipe;
pub mod starless;
pub mod starlet;
pub mod stretch;
mod util;

pub use ops::{OpInfo, OpOutput, apply_op, apply_op_multi, list_ops};
pub use recipe::{Recipe, RecipeCache, RecipeNode, run_recipe, run_recipe_cached};

/// Errors raised by post-processing operations and recipes.
#[derive(Debug, thiserror::Error)]
pub enum PostError {
    /// The op name (with version) is not registered.
    #[error("unknown operation `{0}`")]
    UnknownOp(String),
    /// Parameters failed to parse or are out of range.
    #[error("invalid parameters for `{op}`: {message}")]
    InvalidParams { op: String, message: String },
    /// The input image is unsuitable (wrong channel count, size mismatch, too small…).
    #[error("invalid input: {0}")]
    InvalidInput(String),
    /// A numerical step failed (singular system, no stars found…).
    #[error("{0}")]
    Numerical(String),
    /// The recipe is malformed (unknown reference, cycle, schema mismatch…).
    #[error("recipe error: {0}")]
    Recipe(String),
    /// The operation was cancelled by the caller.
    #[error("cancelled")]
    Cancelled,
    #[error(transparent)]
    Core(#[from] astro_core::CoreError),
}

pub type Result<T, E = PostError> = std::result::Result<T, E>;

pub(crate) fn invalid(op: &str, message: impl Into<String>) -> PostError {
    PostError::InvalidParams { op: op.to_string(), message: message.into() }
}
