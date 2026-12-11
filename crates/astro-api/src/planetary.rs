//! Planetary and lunar lucky imaging (see `astro-planetary` and docs/M6.md).
//!
//! - `POST /planetary/stack`: run the pipeline on a SER video or a folder of frames (body:
//!   `astro_planetary::PlanetaryOptions`). Progress arrives as `planetary.progress` events, the
//!   result as `planetary.done` (`{ok, report}` or `{ok: false, error}`).
//! - `GET /planetary/status`: whether a stack is running, and the last result.
//! - `POST /planetary/cancel`.
//! - `POST /planetary/inspect {path}`: frame count, size and colour of a video or folder.
//! - `POST /planetary/preview-frame {path, index, max_dim?}`: one frame as a stretched JPEG.
//! - `POST /planetary/sharpen {path, gains, denoise, max_dim?, save?}`: the stacked image with
//!   wavelet sharpening as a JPEG (for the sliders); with `save`, also written as PNG/TIFF/JPEG.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use astro_planetary::ser::Endianness;
use astro_planetary::source::FrameSource;
use astro_planetary::{PlanetaryOptions, WaveletParams};
use axum::Json;
use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{ApiError, AppState};

/// The running stack, if any, and the last result.
#[derive(Default)]
pub(crate) struct PlanetaryState {
    cancel: Mutex<Option<Arc<AtomicBool>>>,
    last: Mutex<Option<Value>>,
}

fn bad(e: impl std::fmt::Display) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, e.to_string())
}

fn internal(e: impl std::fmt::Display) -> ApiError {
    ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}

async fn stack(State(s): State<Arc<AppState>>, Json(opts): Json<PlanetaryOptions>) -> Result<Json<Value>, ApiError> {
    if opts.input.as_os_str().is_empty() {
        return Err(bad("choose a .ser video or a folder of frames"));
    }
    if !opts.input.exists() {
        return Err(bad(format!("{} does not exist", opts.input.display())));
    }
    opts.validate().map_err(bad)?;
    let cancel = {
        let mut slot = s.planetary.cancel.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_some() {
            return Err(ApiError(StatusCode::CONFLICT, "a planetary stack is already running".into()));
        }
        let c = Arc::new(AtomicBool::new(false));
        *slot = Some(c.clone());
        c
    };
    let output = opts.output_path();
    let me = s.clone();
    tokio::task::spawn_blocking(move || {
        // At most ~10 progress events a second, plus every stage change and the last one.
        let mut last_sent: Option<(astro_planetary::Stage, Instant)> = None;
        let progress = |p: astro_planetary::Progress| {
            let now = Instant::now();
            let due = match last_sent {
                Some((stage, t)) => stage != p.stage || p.done >= p.total || now - t >= Duration::from_millis(100),
                None => true,
            };
            if due {
                last_sent = Some((p.stage, now));
                me.publish("planetary.progress", &p);
            }
        };
        let result = match astro_planetary::run(&opts, progress, &cancel) {
            Ok(report) => json!({ "ok": true, "report": report }),
            Err(astro_planetary::PlanetaryError::Cancelled) => {
                json!({ "ok": false, "cancelled": true, "error": "cancelled" })
            }
            Err(e) => json!({ "ok": false, "error": e.to_string() }),
        };
        *me.planetary.cancel.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *me.planetary.last.lock().unwrap_or_else(|e| e.into_inner()) = Some(result.clone());
        me.publish("planetary.done", &result);
    });
    Ok(Json(json!({ "started": true, "output": output })))
}

async fn status(State(s): State<Arc<AppState>>) -> Json<Value> {
    Json(json!({
        "running": s.planetary.cancel.lock().unwrap_or_else(|e| e.into_inner()).is_some(),
        "last": s.planetary.last.lock().unwrap_or_else(|e| e.into_inner()).clone(),
    }))
}

async fn cancel(State(s): State<Arc<AppState>>) -> StatusCode {
    match s.planetary.cancel.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        Some(c) => {
            c.store(true, Ordering::Relaxed);
            StatusCode::NO_CONTENT
        }
        None => StatusCode::NOT_FOUND,
    }
}

#[derive(Deserialize)]
struct InspectRequest {
    path: PathBuf,
    #[serde(default)]
    endianness: Endianness,
}

pub(crate) fn inspect_source(path: &std::path::Path, endianness: Endianness) -> Result<Value, ApiError> {
    let src = FrameSource::open(path, endianness).map_err(bad)?;
    let (kind, timestamps, bit_depth) = match &src {
        FrameSource::Ser(r) => ("ser", r.timestamps().is_some(), Some(r.header().bit_depth)),
        FrameSource::Folder { .. } => ("folder", false, None),
    };
    Ok(json!({
        "kind": kind,
        "frames": src.len(),
        "width": src.width(),
        "height": src.height(),
        "channels": src.channels(),
        "cfa": src.cfa(),
        "bit_depth": bit_depth,
        "timestamps": timestamps,
        "instrument": src.instrument(),
    }))
}

async fn inspect(Json(r): Json<InspectRequest>) -> Result<Json<Value>, ApiError> {
    tokio::task::spawn_blocking(move || inspect_source(&r.path, r.endianness).map(Json)).await.map_err(internal)?
}

fn default_max_dim() -> usize {
    1600
}

#[derive(Deserialize)]
struct PreviewFrameRequest {
    path: PathBuf,
    #[serde(default)]
    index: usize,
    #[serde(default = "default_max_dim")]
    max_dim: usize,
    #[serde(default)]
    endianness: Endianness,
}

fn jpeg_reduced(img: &astro_core::Image, max_dim: usize) -> Result<Vec<u8>, ApiError> {
    let f = img.width().max(img.height()).div_ceil(max_dim.max(64));
    let small = astro_core::preview::downsample(img, f);
    astro_io::export::encode_jpeg_image(&small, 90).map_err(internal)
}

/// One frame, debayered and linearly stretched, as JPEG bytes.
pub(crate) fn frame_jpeg(
    path: &std::path::Path,
    index: usize,
    max_dim: usize,
    e: Endianness,
) -> Result<Vec<u8>, ApiError> {
    let img = astro_planetary::pipeline::preview_frame(path, index, e).map_err(bad)?;
    jpeg_reduced(&img, max_dim)
}

fn jpeg_response(bytes: Vec<u8>) -> Response {
    ([(header::CONTENT_TYPE, "image/jpeg"), (header::CACHE_CONTROL, "no-store")], bytes).into_response()
}

async fn preview_frame(Json(r): Json<PreviewFrameRequest>) -> Result<Response, ApiError> {
    let bytes = tokio::task::spawn_blocking(move || frame_jpeg(&r.path, r.index, r.max_dim, r.endianness))
        .await
        .map_err(internal)??;
    Ok(jpeg_response(bytes))
}

#[derive(Deserialize)]
struct SharpenRequest {
    /// The stacked image (FITS/XISF).
    path: PathBuf,
    /// Wavelet gains per layer, finest first.
    gains: Vec<f32>,
    /// Denoise thresholds per layer (noise σ).
    #[serde(default)]
    denoise: Vec<f32>,
    #[serde(default = "default_max_dim")]
    max_dim: usize,
    /// Also write the sharpened, stretched image here (.png/.tif/.jpg).
    #[serde(default)]
    save: Option<PathBuf>,
}

/// Sharpen + stretch the stack; returns JPEG bytes (and writes `save` when given).
pub(crate) fn sharpen_jpeg(
    path: &std::path::Path,
    params: &WaveletParams,
    max_dim: usize,
    save: Option<&std::path::Path>,
) -> Result<Vec<u8>, ApiError> {
    let file = astro_io::read(path).map_err(|e| bad(format!("{}: {e}", path.display())))?;
    let img = astro_planetary::pipeline::render_preview(&file.image, params).map_err(bad)?;
    if let Some(out) = save {
        if !astro_io::export::is_export_format(out) {
            return Err(bad(format!("{}: save as .png, .tif or .jpg", out.display())));
        }
        let png_or_tif = !out
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("jpg") || e.eq_ignore_ascii_case("jpeg"));
        let depth = if png_or_tif { astro_io::export::ExportDepth::U16 } else { astro_io::export::ExportDepth::U8 };
        astro_io::export::export(out, &img, depth, 95).map_err(internal)?;
    }
    jpeg_reduced(&img, max_dim)
}

async fn sharpen(Json(r): Json<SharpenRequest>) -> Result<Response, ApiError> {
    let params = WaveletParams { gains: r.gains, denoise: r.denoise };
    let bytes = tokio::task::spawn_blocking(move || sharpen_jpeg(&r.path, &params, r.max_dim, r.save.as_deref()))
        .await
        .map_err(internal)??;
    Ok(jpeg_response(bytes))
}

pub(crate) fn routes() -> axum::Router<Arc<AppState>> {
    axum::Router::new()
        .route("/planetary/stack", post(stack))
        .route("/planetary/status", get(status))
        .route("/planetary/cancel", post(cancel))
        .route("/planetary/inspect", post(inspect))
        .route("/planetary/preview-frame", post(preview_frame))
        .route("/planetary/sharpen", post(sharpen))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    fn sim(dir: &std::path::Path) -> PathBuf {
        let p = dir.join("v.ser");
        let params =
            astro_planetary::sim::SimParams { width: 96, height: 72, frames: 8, radius: 26.0, ..Default::default() };
        astro_planetary::sim::write_ser(&p, &params, |_, _| {}, &AtomicBool::new(false)).unwrap();
        p
    }

    #[test]
    fn options_deserialize_with_defaults() {
        let o: PlanetaryOptions =
            serde_json::from_value(json!({ "input": "a.ser", "keep": { "percent": 10.0 }, "ap": { "size": 48 } }))
                .unwrap();
        assert_eq!(o.keep, astro_planetary::Keep::Percent(10.0));
        assert_eq!(o.ap.size, 48);
        assert!(o.debayer);
        let r: SharpenRequest =
            serde_json::from_value(json!({ "path": "s.fits", "gains": [2.0, 1.5], "denoise": [1.0] })).unwrap();
        assert_eq!(r.gains, vec![2.0, 1.5]);
        assert_eq!(r.max_dim, 1600);
    }

    #[test]
    fn inspect_preview_and_sharpen() {
        let dir = tempfile::tempdir().unwrap();
        let ser = sim(dir.path());
        let info = inspect_source(&ser, Endianness::Auto).unwrap_or_else(|e| panic!("{}", e.1));
        assert_eq!(info["frames"], 8);
        assert_eq!(info["kind"], "ser");
        assert!(inspect_source(&dir.path().join("nope.ser"), Endianness::Auto).is_err());

        let jpg = frame_jpeg(&ser, 2, 64, Endianness::Auto).unwrap_or_else(|e| panic!("{}", e.1));
        assert_eq!(&jpg[..2], &[0xFF, 0xD8]);
        assert!(frame_jpeg(&ser, 99, 64, Endianness::Auto).is_err());

        let opts = PlanetaryOptions {
            input: ser.clone(),
            ap: astro_planetary::align::ApOptions { size: 24, ..Default::default() },
            ..Default::default()
        };
        let report = astro_planetary::run(&opts, |_| {}, &AtomicBool::new(false)).unwrap();
        let save = dir.path().join("sharp.png");
        let jpg = sharpen_jpeg(&report.output, &WaveletParams::default(), 800, Some(&save))
            .unwrap_or_else(|e| panic!("{}", e.1));
        assert_eq!(&jpg[..2], &[0xFF, 0xD8]);
        assert!(save.exists());
        assert!(
            sharpen_jpeg(&report.output, &WaveletParams::default(), 800, Some(&dir.path().join("x.fits"))).is_err()
        );
        let bad_params = WaveletParams { gains: vec![], denoise: vec![] };
        assert!(sharpen_jpeg(&report.output, &bad_params, 800, None).is_err());
    }
}
