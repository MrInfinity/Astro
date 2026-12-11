//! Plate solving, framing and polar alignment.
//!
//! - [`wcs`]: TAN/TAN-SIP world coordinates.
//! - [`solver`]: adapters for external solvers — ASTAP (primary, offline, fast) and a local
//!   astrometry.net `solve-field` (optional) — behind the [`solver::PlateSolver`] trait.
//! - [`framing`]: offset from the current pointing to the target, as instructions for a manual
//!   (no-GoTo) tracker.
//! - [`polar`]: three-point polar alignment by rotating the RA axis (DESIGN §4.5).

pub mod framing;
pub mod polar;
pub mod solver;
pub mod stardb;
pub mod wcs;

pub use solver::{PlateSolver, Solution, SolveError, SolveHint};
pub use wcs::{Wcs, WcsSummary};
