//! Star-pattern registration, transform fitting and resampling for astro-app.
//!
//! Registration aligns a frame to a reference frame in two steps:
//!
//! 1. [`register`] matches two star lists (from [`astro_stars::detect`]) with triangle
//!    invariants and RANSAC, then refines the transform by iterative least squares on all
//!    mutually-nearest star pairs. The result maps frame pixels to reference pixels and back.
//! 2. [`resample`] interpolates the frame onto the reference pixel grid through the
//!    reference → frame transform (Lanczos-3, bicubic, bilinear or nearest neighbour).
//!
//! [`fit_transform`] is the least-squares fitter used by both steps, exported for reuse
//! (plate solving, distortion modelling, drizzle).
//!
//! All coordinates follow the workspace convention: pixel centres sit at integer positions,
//! so pixel `(0, 0)` covers `[-0.5, 0.5) × [-0.5, 0.5)`.
//!
//! ```
//! use astro_register::{MatchOptions, register};
//! use astro_stars::Star;
//!
//! let star = |x: f64, y: f64, flux: f64| Star {
//!     x, y, flux, peak: 0.0, fwhm: 3.0, hfr: 1.5, eccentricity: 0.0, theta: 0.0, snr: 50.0, saturated: false,
//! };
//! let reference: Vec<Star> = (0..40)
//!     .map(|i| star((i * 97 % 1000) as f64 + 0.3 * i as f64, (i * 61 % 700) as f64, 1000.0 - i as f64))
//!     .collect();
//! // The frame shows the same field shifted by (-12.5, +4.25) px.
//! let frame: Vec<Star> = reference.iter().map(|s| Star { x: s.x - 12.5, y: s.y + 4.25, ..*s }).collect();
//! let reg = register(&reference, &frame, &MatchOptions::default()).unwrap();
//! let (x, y) = reg.to_ref.apply(100.0, 100.0);
//! assert!((x - 112.5).abs() < 1e-6 && (y - 95.75).abs() < 1e-6);
//! ```

mod fit;
mod grid;
mod matching;
mod resample;
mod triangles;

pub use astro_core::geom::Transform;
pub use fit::fit_transform;
pub use matching::{MatchOptions, RegisterError, Registration, TransformModel, register};
pub use resample::{Interpolation, resample};
