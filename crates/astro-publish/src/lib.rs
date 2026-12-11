//! Web exports, annotation overlays, acquisition cards and gallery publishing (DESIGN §7).
//!
//! # Pipeline
//!
//! 1. [`web`]: downscaled sRGB JPEGs (long edge 2048 / 4096, Lanczos-3 in linear light, never
//!    upscaled) with EXIF and XMP written by [`metadata`].
//! 2. [`mod@annotate`]: catalog objects projected through a TAN(-SIP) [`astro_solve::Wcs`] as
//!    ellipses (major/minor axis + PA) or markers, greedy non-overlapping labels, a N/E compass
//!    and an arcminute scale bar; output as SVG and composited raster (text drawn with the
//!    built-in [`font`]).
//! 3. [`card`]: acquisition card as JSON / Markdown / SVG / PNG, and
//!    [`card::processing_summary`] to turn an `astro-app/recipe@1` into text.
//! 4. [`bundle::build_bundle`]: writes a static bundle directory.
//! 5. [`publish::publish`]: copies the bundle to a [`publish::Destination`] (local / SMB
//!    directory, or SFTP through the system OpenSSH client), merges the gallery `index.json`,
//!    writes a static `index.html` viewer when the root has none, and calls an optional webhook.
//!
//! AVIF output is not implemented: the only pure-Rust encoder (`ravif`/`rav1e`) needs NASM for
//! usable speed on Windows and is very heavy to build without it.
//!
//! # Bundle layout
//!
//! ```text
//! <slug>/
//!   full.jpg          full resolution, EXIF + XMP
//!   large.jpg         long edge 4096 (only when the image is larger)
//!   web.jpg           long edge 2048
//!   thumb.jpg         long edge 512
//!   annotated.jpg     overlay composited (long edge ≤ 4096; needs WCS + catalog)
//!   annotated.svg     the overlay alone, same pixel grid as annotated.jpg
//!   annotation.json   the overlay geometry (objects, compass, scale bar)
//!   card.png card.svg card.md card.json
//!   index.md          human-readable page (image, links, card)
//!   image.json        astro-app/gallery-image@1 (below)
//! ```
//!
//! # `image.json` (`astro-app/gallery-image@1`)
//!
//! ```json
//! { "schema": "astro-app/gallery-image@1", "slug": "m42-2025", "title": "The Orion Nebula",
//!   "description": "…", "date": "2025-12-03", "target": "M 42",
//!   "coords": { "ra_deg": 83.82, "dec_deg": -5.39, "ra": "05h 35m 17.3s", "dec": "-05° 23' 28\"" },
//!   "integration": { "total_s": 14700, "total": "4h 05m", "frames": 150,
//!                    "lights": [{ "count": 120, "exposure_s": 120, "filter": null, "gain": "ISO 800" }],
//!                    "nights": ["2025-12-01", "2025-12-03"] },
//!   "gear": { "camera": "…", "telescope": "…", "mount": "…", "filter": null, "guiding": "…", "other": [] },
//!   "site": "Backyard", "bortle": 5, "guide_rms_arcsec": 0.62, "processing": ["…"],
//!   "author": "…", "copyright": "…", "width": 6000, "height": 4000,
//!   "field": { "ra_deg": 83.8, "dec_deg": -5.4, "scale_arcsec": 1.9, "rotation_deg": 0.0,
//!              "flipped": false, "width_deg": 3.2, "height_deg": 2.1 },
//!   "files": [{ "name": "web.jpg", "role": "web", "mime": "image/jpeg", "bytes": 812345,
//!               "sha256": "…", "width": 2048, "height": 1365 }],
//!   "thumbnails": [{ "file": "thumb.jpg", "width": 512, "height": 341 },
//!                  { "file": "web.jpg", "width": 2048, "height": 1365 }],
//!   "created": "2025-12-04T10:00:00Z", "generator": "astro-app 0.1.0" }
//! ```
//!
//! `files` lists every file except `image.json` itself; roles are `full`, `large`, `web`,
//! `thumb`, `annotated`, `annotated_svg`, `annotation`, `card`, `card_svg`, `card_md`,
//! `card_json`, `index_md`. `field` is present when a WCS was supplied.
//!
//! # Gallery root (`astro-app/gallery@1`)
//!
//! ```text
//! <root>/index.json   { "schema": "astro-app/gallery@1", "title": "…", "updated": "…",
//!                       "images": [ { "slug", "title", "date", "target", "published",
//!                                     "thumb": "<slug>/thumb.jpg", "web", "full", "large"?,
//!                                     "annotated"?, "card"?, "integration_s"?, "integration"?,
//!                                     "width", "height" }, … ] }   newest first, unique slugs
//! <root>/index.html   static viewer (grid + lightbox with image / annotated / card views)
//! <root>/<slug>/      bundles
//! ```
//!
//! Any static web server (e.g. a plain nginx `root`) serves the gallery; no server code is
//! needed. Unknown fields in `index.json` are preserved when merging.

pub mod annotate;
pub mod bundle;
pub mod card;
pub mod font;
pub mod gallery;
pub mod metadata;
pub mod publish;
pub mod raster;
pub mod resize;
pub mod web;

use std::path::Path;

pub use annotate::{Annotation, AnnotationOptions, annotate};
pub use bundle::{Bundle, BundleInputs, BundleOptions, GalleryImage, build_bundle, read_bundle, slugify};
pub use card::{AcquisitionCard, Gear, LightGroup, processing_summary};
pub use gallery::{GalleryEntry, GalleryIndex, merge_index};
pub use metadata::ImageMetadata;
pub use publish::{Destination, PublishOptions, PublishProgress, PublishReport, PublishStage, publish};
pub use web::{WebExportOptions, WebImage, web_export_set};

/// Errors from this crate.
#[derive(Debug, thiserror::Error)]
pub enum PublishError {
    /// A file system operation failed.
    #[error("{path}: {source}")]
    Io {
        /// The path involved.
        path: String,
        /// The underlying error.
        source: std::io::Error,
    },
    /// Image encoding failed.
    #[error(transparent)]
    Encode(#[from] astro_io::IoError),
    /// JSON (de)serialization failed.
    #[error("JSON: {0}")]
    Json(#[from] serde_json::Error),
    /// Invalid input.
    #[error("{0}")]
    Invalid(String),
    /// The SFTP transfer failed.
    #[error("SFTP: {0}")]
    Sftp(String),
    /// The operation was cancelled.
    #[error("cancelled")]
    Cancelled,
}

impl PublishError {
    pub(crate) fn io(path: &Path, source: std::io::Error) -> Self {
        Self::Io { path: path.display().to_string(), source }
    }
}

/// Result alias for this crate.
pub type Result<T, E = PublishError> = std::result::Result<T, E>;
