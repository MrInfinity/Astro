//! Post-processing routes: the op catalogue, fast previews of a recipe on a reduced image, and
//! full-resolution renders as background jobs (`POST /jobs` with a `render` spec, or
//! `POST /process/render` here).
//!
//! Previews run on inputs block-averaged to about `max_dim` pixels and share one recipe cache,
//! so editing the last node of a chain only recomputes that node.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use astro_core::Image;
use astro_pipeline::job::JobSpec;
use astro_post::{OpInfo, Recipe, RecipeCache};
use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::Value;

use crate::jobs::JobInfo;
use crate::{ApiError, AppState};

/// Reduced inputs and the recipe cache shared by previews.
pub(crate) struct PreviewState {
    inputs: HashMap<(PathBuf, usize), (SystemTime, Arc<Image>)>,
    cache: RecipeCache,
}

impl Default for PreviewState {
    fn default() -> Self {
        Self { inputs: HashMap::new(), cache: RecipeCache::new(512 << 20) }
    }
}

/// Block-average so the long side is at most `max_dim` (NaN-aware).
fn reduce(img: &Image, max_dim: usize) -> Image {
    let f = img.width().max(img.height()).div_ceil(max_dim.max(16)).max(1);
    if f == 1 {
        return img.clone();
    }
    let (w, h, c) = (img.width() / f, img.height() / f, img.channels());
    let mut out = Image::new(w.max(1), h.max(1), c);
    for ch in 0..c {
        let src = img.plane(ch);
        let dst = out.plane_mut(ch);
        for y in 0..h {
            for x in 0..w {
                let (mut sum, mut n) = (0f32, 0u32);
                for yy in y * f..(y + 1) * f {
                    for v in &src[yy * img.width() + x * f..yy * img.width() + (x + 1) * f] {
                        if v.is_finite() {
                            sum += v;
                            n += 1;
                        }
                    }
                }
                dst[y * w + x] = if n > 0 { sum / n as f32 } else { f32::NAN };
            }
        }
    }
    out
}

fn load_reduced(state: &Mutex<PreviewState>, path: &PathBuf, max_dim: usize) -> Result<Arc<Image>, ApiError> {
    let mtime = std::fs::metadata(path)
        .and_then(|m| m.modified())
        .map_err(|e| ApiError(StatusCode::BAD_REQUEST, format!("{}: {e}", path.display())))?;
    let key = (path.clone(), max_dim);
    if let Some((t, img)) = state.lock().unwrap().inputs.get(&key)
        && *t == mtime
    {
        return Ok(img.clone());
    }
    let file =
        astro_io::read(path).map_err(|e| ApiError(StatusCode::BAD_REQUEST, format!("{}: {e}", path.display())))?;
    // Raw mosaics are debayered for preview so colour ops make sense.
    let img = match file.meta().cfa {
        Some(p) if file.image.channels() == 1 => {
            astro_calib::debayer(&file.image, p, astro_calib::DebayerMethod::Bilinear)
        }
        _ => file.image,
    };
    let img = Arc::new(reduce(&img, max_dim));
    let mut st = state.lock().unwrap();
    if st.inputs.len() > 16 {
        st.inputs.clear();
    }
    st.inputs.insert(key, (mtime, img.clone()));
    Ok(img)
}

async fn ops() -> Json<Vec<OpInfo>> {
    Json(astro_post::list_ops())
}

#[derive(Deserialize)]
struct PreviewRequest {
    recipe: Value,
    /// Input images by name; defaults to the recipe's own `inputs`.
    #[serde(default)]
    inputs: BTreeMap<String, PathBuf>,
    /// Long side of the preview (default 1200).
    max_dim: Option<usize>,
    /// Show this node instead of the recipe's output (any node id, input name or `id:aux`).
    node: Option<String>,
    /// Apply an automatic screen stretch for display (for linear data). Default true.
    #[serde(default = "yes")]
    screen_stretch: bool,
}

fn yes() -> bool {
    true
}

/// Request inputs, falling back to (and overriding) the recipe's `inputs` section.
fn resolve_inputs(recipe: &Value, given: BTreeMap<String, PathBuf>) -> BTreeMap<String, PathBuf> {
    let mut all: BTreeMap<String, PathBuf> = recipe
        .get("inputs")
        .and_then(Value::as_object)
        .map(|m| m.iter().filter_map(|(k, v)| Some((k.clone(), PathBuf::from(v.as_str()?)))).collect())
        .unwrap_or_default();
    all.extend(given);
    all
}

async fn preview(State(s): State<Arc<AppState>>, Json(mut r): Json<PreviewRequest>) -> Result<Response, ApiError> {
    r.inputs = resolve_inputs(&r.recipe, std::mem::take(&mut r.inputs));
    let recipe: Recipe =
        serde_json::from_value(r.recipe).map_err(|e| ApiError(StatusCode::BAD_REQUEST, format!("recipe: {e}")))?;
    let max_dim = r.max_dim.unwrap_or(1200).clamp(64, 4096);
    let state = s.clone();
    let (jpeg, ms) = tokio::task::spawn_blocking(move || -> Result<(Vec<u8>, u128), ApiError> {
        let started = std::time::Instant::now();
        let mut images = HashMap::new();
        for (name, path) in &r.inputs {
            images.insert(name.clone(), (*load_reduced(&state.preview, path, max_dim)?).clone());
        }
        let out = {
            let mut st = state.preview.lock().unwrap();
            astro_post::run_recipe_cached(&recipe, &images, &mut st.cache)
                .map_err(|e| ApiError(StatusCode::UNPROCESSABLE_ENTITY, e.to_string()))?
        };
        let key = r.node.as_deref().unwrap_or(&recipe.output);
        let img =
            out.get(key).ok_or_else(|| ApiError(StatusCode::BAD_REQUEST, format!("no node or input named {key:?}")))?;
        let jpeg = if r.screen_stretch {
            let p = astro_core::preview::auto_preview(img, None, max_dim);
            astro_io::export::encode_jpeg(&p, 90)
        } else {
            astro_io::export::encode_jpeg_image(img, 90)
        }
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        Ok((jpeg, started.elapsed().as_millis()))
    })
    .await
    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;
    Ok((
        [
            (header::CONTENT_TYPE, "image/jpeg".to_string()),
            (header::CACHE_CONTROL, "no-store".to_string()),
            (header::HeaderName::from_static("x-render-ms"), ms.to_string()),
        ],
        jpeg,
    )
        .into_response())
}

#[derive(Deserialize)]
struct RenderRequest {
    recipe: Value,
    /// Input images by name; defaults to the recipe's own `inputs`.
    #[serde(default)]
    inputs: BTreeMap<String, PathBuf>,
    /// Output file: .xisf/.fits (32-bit float) or .jpg/.png/.tif (display export).
    output: PathBuf,
}

async fn render(State(s): State<Arc<AppState>>, Json(r): Json<RenderRequest>) -> Result<Json<JobInfo>, ApiError> {
    // Validate before queueing so mistakes show up immediately.
    let _: Recipe = serde_json::from_value(r.recipe.clone())
        .map_err(|e| ApiError(StatusCode::BAD_REQUEST, format!("recipe: {e}")))?;
    let jobs =
        s.jobs().ok_or_else(|| ApiError(StatusCode::SERVICE_UNAVAILABLE, "background jobs are not enabled".into()))?;
    let inputs = resolve_inputs(&r.recipe, r.inputs);
    Ok(Json(jobs.submit(JobSpec::Render { recipe: r.recipe, inputs, output: r.output })))
}

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/process/ops", get(ops))
        .route("/process/preview", post(preview))
        .route("/process/render", post(render))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reduce_averages_and_skips_nan() {
        let mut img = Image::new(64, 32, 1);
        img.plane_mut(0).iter_mut().enumerate().for_each(|(i, v)| *v = i as f32);
        img.plane_mut(0)[0] = f32::NAN;
        assert_eq!(reduce(&img, 64).width(), 64, "already small enough");
        let r = reduce(&img, 32);
        assert_eq!((r.width(), r.height()), (32, 16));
        // First 2×2 block: 1, 64, 65 (0 is NaN) → mean 130/3.
        assert!((r.plane(0)[0] - 130.0 / 3.0).abs() < 1e-4, "{}", r.plane(0)[0]);
    }
}
