//! Library routes: browse targets/sessions/frames, blink previews, accept/reject, ingest, and
//! stack a target's accepted frames as a background job.
//!
//! Library calls are synchronous (SQLite + file I/O), so every handler runs them on the blocking
//! pool.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use astro_core::FrameKind;
use astro_library::{
    Frame, FrameQuery, FrameStatus, IngestOptions, IngestReport, Library, LibraryError, Master, NewMaster, NewStack,
    Session, Stack, Target,
};
use astro_pipeline::StackPlan;
use astro_pipeline::job::JobSpec;
use axum::extract::{Path as UrlPath, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::jobs::{JobInfo, JobState};
use crate::{ApiError, AppState};

impl From<LibraryError> for ApiError {
    fn from(e: LibraryError) -> Self {
        let code = match e {
            LibraryError::NotFound(_) => StatusCode::NOT_FOUND,
            LibraryError::Invalid(_) | LibraryError::Unsupported(_) => StatusCode::BAD_REQUEST,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        };
        ApiError(code, e.to_string())
    }
}

/// State for the library feature, held by [`AppState`].
pub struct LibraryState {
    pub library: Arc<Library>,
    ingest_cancel: std::sync::Mutex<Option<Arc<AtomicBool>>>,
    /// Stack jobs started from the library: job id → target slug.
    stack_jobs: std::sync::Mutex<std::collections::HashMap<u64, String>>,
}

impl LibraryState {
    pub fn new(library: Library) -> Self {
        Self { library: Arc::new(library), ingest_cancel: Default::default(), stack_jobs: Default::default() }
    }

    /// Called for every job update: registers finished library stacks and the masters they built.
    pub(crate) fn on_job(&self, info: &JobInfo) {
        if info.state != JobState::Done && info.state != JobState::Failed && info.state != JobState::Cancelled {
            return;
        }
        let Some(slug) = self.stack_jobs.lock().unwrap().remove(&info.id) else { return };
        if info.state != JobState::Done {
            return;
        }
        let Some(result) = info.result.clone() else { return };
        let lib = self.library.clone();
        tokio::task::spawn_blocking(move || {
            let Ok(res) = serde_json::from_value::<astro_pipeline::StackResult>(result.clone()) else {
                tracing::warn!("stack job result did not parse");
                return;
            };
            let camera = res.frames.first().and_then(|f| lib_camera(&lib, &f.path));
            for m in &res.masters {
                let Some(camera) = camera.clone() else { break };
                let nm = NewMaster {
                    camera,
                    kind: m.kind,
                    iso: m.iso,
                    exposure_s: m.exposure_s,
                    temp_c: m.temp_c,
                    n_frames: m.n_frames as u32,
                    path: m.path.clone(),
                    recipe_hash: None,
                };
                if let Err(e) = lib.add_master(&nm) {
                    tracing::warn!("could not register master {}: {e}", m.path.display());
                }
            }
            let ns = NewStack {
                target_slug: slug,
                path: res.output.clone(),
                recipe_hash: None,
                total_exposure_s: res.total_exposure_s,
                n_frames: res.integrated as u32,
                stats_json: result,
            };
            if let Err(e) = lib.add_stack(&ns) {
                tracing::warn!("could not register stack {}: {e}", res.output.display());
            }
        });
    }
}

/// Camera id of the library frame at `path`, if indexed.
fn lib_camera(lib: &Library, path: &std::path::Path) -> Option<String> {
    lib.frames(&FrameQuery { kind: Some(FrameKind::Light), ..Default::default() })
        .ok()?
        .into_iter()
        .find(|f| f.path == path)
        .map(|f| f.camera)
}

fn lib(s: &AppState) -> Result<&LibraryState, ApiError> {
    s.library().ok_or_else(|| {
        ApiError(StatusCode::SERVICE_UNAVAILABLE, "no library is open (start astrod with --library <dir>)".into())
    })
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T, ApiError> + Send + 'static) -> Result<T, ApiError> {
    tokio::task::spawn_blocking(f).await.map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
}

async fn info(State(s): State<Arc<AppState>>) -> Result<Json<Value>, ApiError> {
    let l = lib(&s)?;
    Ok(Json(json!({ "root": l.library.root(), "id": l.library.id() })))
}

#[derive(Deserialize)]
struct TargetFilter {
    target: Option<i64>,
}

async fn targets(State(s): State<Arc<AppState>>) -> Result<Json<Vec<Target>>, ApiError> {
    let l = lib(&s)?.library.clone();
    Ok(Json(blocking(move || Ok(l.targets()?)).await?))
}

async fn sessions(
    State(s): State<Arc<AppState>>,
    Query(q): Query<TargetFilter>,
) -> Result<Json<Vec<Session>>, ApiError> {
    let l = lib(&s)?.library.clone();
    Ok(Json(blocking(move || Ok(l.sessions(q.target)?)).await?))
}

#[derive(Deserialize)]
struct FramesQuery {
    target: Option<i64>,
    session: Option<i64>,
    kind: Option<FrameKind>,
    status: Option<FrameStatus>,
    camera: Option<String>,
    limit: Option<u32>,
    offset: Option<u32>,
}

async fn frames(State(s): State<Arc<AppState>>, Query(q): Query<FramesQuery>) -> Result<Json<Vec<Frame>>, ApiError> {
    let l = lib(&s)?.library.clone();
    let fq = FrameQuery {
        target_id: q.target,
        session_id: q.session,
        kind: q.kind,
        status: q.status,
        camera: q.camera,
        limit: q.limit,
        offset: q.offset,
    };
    Ok(Json(blocking(move || Ok(l.frames(&fq)?)).await?))
}

async fn frame(State(s): State<Arc<AppState>>, UrlPath(id): UrlPath<i64>) -> Result<Json<Frame>, ApiError> {
    let l = lib(&s)?.library.clone();
    blocking(move || l.frame(id)?.map(Json).ok_or_else(|| crate::not_found("frame"))).await
}

#[derive(Deserialize)]
struct StatusBody {
    status: FrameStatus,
    reason: Option<String>,
}

async fn set_status(
    State(s): State<Arc<AppState>>,
    UrlPath(id): UrlPath<i64>,
    Json(b): Json<StatusBody>,
) -> Result<Json<Frame>, ApiError> {
    let l = lib(&s)?.library.clone();
    let f = blocking(move || {
        l.set_status(id, b.status, b.reason.as_deref())?;
        l.frame(id)?.ok_or_else(|| crate::not_found("frame"))
    })
    .await?;
    s.publish("library.frame", &f);
    Ok(Json(f))
}

#[derive(Deserialize)]
struct BulkStatus {
    ids: Vec<i64>,
    status: FrameStatus,
    reason: Option<String>,
}

async fn set_status_bulk(State(s): State<Arc<AppState>>, Json(b): Json<BulkStatus>) -> Result<Json<Value>, ApiError> {
    let l = lib(&s)?.library.clone();
    let n = b.ids.len();
    blocking(move || {
        for id in b.ids {
            l.set_status(id, b.status, b.reason.as_deref())?;
        }
        Ok(())
    })
    .await?;
    s.publish("library.changed", json!({ "frames": n }));
    Ok(Json(json!({ "updated": n })))
}

#[derive(Deserialize)]
struct PreviewQuery {
    max: Option<usize>,
}

async fn preview(
    State(s): State<Arc<AppState>>,
    UrlPath(id): UrlPath<i64>,
    Query(q): Query<PreviewQuery>,
) -> Result<Response, ApiError> {
    let l = lib(&s)?.library.clone();
    let max = q.max.unwrap_or(1600).clamp(64, 8192);
    let bytes = blocking(move || {
        let path = l.preview_jpeg(id, max)?;
        std::fs::read(&path).map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
    })
    .await?;
    Ok(([(header::CONTENT_TYPE, "image/jpeg"), (header::CACHE_CONTROL, "private, max-age=86400")], bytes)
        .into_response())
}

#[derive(Deserialize)]
struct IngestBody {
    source: PathBuf,
    #[serde(default)]
    options: IngestOptions,
}

/// Start an ingest in the background; progress arrives as `library.ingest` events and the
/// report as `library.ingest_done`.
async fn ingest(
    State(s): State<Arc<AppState>>,
    Json(b): Json<IngestBody>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let ls = lib(&s)?;
    if !b.source.exists() {
        return Err(ApiError(StatusCode::BAD_REQUEST, format!("{} does not exist", b.source.display())));
    }
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let mut slot = ls.ingest_cancel.lock().unwrap();
        if slot.is_some() {
            return Err(ApiError(StatusCode::CONFLICT, "an ingest is already running".into()));
        }
        *slot = Some(cancel.clone());
    }
    let l = ls.library.clone();
    let state = s.clone();
    tokio::task::spawn_blocking(move || {
        let progress_state = state.clone();
        let last = std::sync::Mutex::new(std::time::Instant::now() - std::time::Duration::from_secs(1));
        let progress = move |p: astro_library::IngestProgress| {
            let mut t = last.lock().unwrap();
            if t.elapsed().as_millis() >= 200 || p.done == p.total {
                *t = std::time::Instant::now();
                progress_state.publish("library.ingest", &p);
            }
        };
        let r: Result<IngestReport, LibraryError> = l.ingest(&b.source, &b.options, &progress, &cancel);
        if let Some(ls) = state.library() {
            *ls.ingest_cancel.lock().unwrap() = None;
        }
        match r {
            Ok(report) => state.publish("library.ingest_done", &report),
            Err(e) => state.publish("library.ingest_done", json!({ "error": e.to_string() })),
        }
        state.publish("library.changed", json!({}));
    });
    Ok((StatusCode::ACCEPTED, Json(json!({ "started": true }))))
}

/// Whether an ingest is running (for clients that open the page mid-ingest).
async fn ingest_status(State(s): State<Arc<AppState>>) -> Result<Json<Value>, ApiError> {
    let ls = lib(&s)?;
    Ok(Json(json!({ "running": ls.ingest_cancel.lock().unwrap().is_some() })))
}

async fn ingest_cancel(State(s): State<Arc<AppState>>) -> Result<Json<Value>, ApiError> {
    let ls = lib(&s)?;
    let running = ls.ingest_cancel.lock().unwrap().as_ref().map(|c| c.store(true, Ordering::Relaxed)).is_some();
    Ok(Json(json!({ "cancelling": running })))
}

async fn reindex(State(s): State<Arc<AppState>>) -> Result<Json<Value>, ApiError> {
    let l = lib(&s)?.library.clone();
    let n = blocking(move || Ok(l.reindex()?)).await?;
    s.publish("library.changed", json!({}));
    Ok(Json(json!({ "frames": n })))
}

#[derive(Deserialize)]
struct CameraFilter {
    camera: Option<String>,
}

async fn masters(State(s): State<Arc<AppState>>, Query(q): Query<CameraFilter>) -> Result<Json<Vec<Master>>, ApiError> {
    let l = lib(&s)?.library.clone();
    Ok(Json(blocking(move || Ok(l.masters(q.camera.as_deref())?)).await?))
}

async fn stacks(State(s): State<Arc<AppState>>, Query(q): Query<TargetFilter>) -> Result<Json<Vec<Stack>>, ApiError> {
    let l = lib(&s)?.library.clone();
    Ok(Json(blocking(move || Ok(l.stacks(q.target)?)).await?))
}

/// Request to stack a target from the library.
#[derive(Deserialize)]
pub struct StackRequest {
    pub target_id: i64,
    /// Restrict to these sessions (default: all).
    #[serde(default)]
    pub sessions: Vec<i64>,
    /// Include frames not yet reviewed (default true; rejected frames are never included).
    #[serde(default = "yes")]
    pub include_pending: bool,
    /// Overrides merged into the generated plan (any [`StackPlan`] field, e.g. `drizzle`,
    /// `rejection`, `calibration`).
    #[serde(default)]
    pub options: Value,
}

fn yes() -> bool {
    true
}

/// Build a stack plan for a target from the library: lights, then the best matching masters or
/// raw calibration frames for the same camera (flats from the same nights).
pub fn plan_for_target(lib: &Library, req: &StackRequest) -> Result<(StackPlan, String), ApiError> {
    let target =
        lib.targets()?.into_iter().find(|t| t.id == req.target_id).ok_or_else(|| crate::not_found("target"))?;
    let lights: Vec<Frame> = lib
        .frames(&FrameQuery { target_id: Some(target.id), kind: Some(FrameKind::Light), ..Default::default() })?
        .into_iter()
        .filter(|f| req.sessions.is_empty() || f.session_id.is_some_and(|s| req.sessions.contains(&s)))
        .filter(|f| match f.status {
            FrameStatus::Rejected => false,
            FrameStatus::Pending => req.include_pending,
            FrameStatus::Accepted => true,
        })
        .collect();
    if lights.is_empty() {
        return Err(ApiError(StatusCode::BAD_REQUEST, "no usable lights for this target".into()));
    }
    let cameras: BTreeSet<&str> = lights.iter().map(|f| f.camera.as_str()).collect();
    if cameras.len() > 1 {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            format!(
                "lights come from several cameras ({}); choose sessions from one camera",
                cameras.into_iter().collect::<Vec<_>>().join(", ")
            ),
        ));
    }
    let camera = lights[0].camera.clone();
    let iso = lights[0].iso;
    let exposure = lights[0].exposure_s;
    let temp = lights[0].sensor_temp_c;
    let nights: BTreeSet<&str> = lights.iter().map(|f| f.night.as_str()).collect();

    let mut plan = StackPlan {
        name: target.name.clone(),
        lights: lights.iter().map(|f| f.path.clone()).collect(),
        ..Default::default()
    };
    let raw = |kind: FrameKind| -> Result<Vec<Frame>, ApiError> {
        Ok(lib
            .frames(&FrameQuery { kind: Some(kind), camera: Some(camera.clone()), ..Default::default() })?
            .into_iter()
            .filter(|f| f.status != FrameStatus::Rejected)
            .collect())
    };
    // Bias.
    if let Some(m) = lib.find_master(&camera, FrameKind::Bias, iso, None, temp)? {
        plan.master_bias = Some(m.path);
    } else {
        plan.bias =
            raw(FrameKind::Bias)?.into_iter().filter(|f| iso.is_none() || f.iso == iso).map(|f| f.path).collect();
    }
    // Darks: same ISO and exposure (±1%).
    let close = |a: Option<f64>, b: Option<f64>| match (a, b) {
        (Some(a), Some(b)) => (a - b).abs() <= 0.01 * a.max(b),
        _ => false,
    };
    if let Some(m) = lib.find_master(&camera, FrameKind::Dark, iso, exposure, temp)? {
        plan.master_dark = Some(m.path);
    } else {
        plan.darks = raw(FrameKind::Dark)?
            .into_iter()
            .filter(|f| (iso.is_none() || f.iso == iso) && close(f.exposure_s, exposure))
            .map(|f| f.path)
            .collect();
    }
    // Flats depend on the optical train: prefer flats from the same nights as the lights.
    let flats = raw(FrameKind::Flat)?;
    let same_night: Vec<PathBuf> =
        flats.iter().filter(|f| nights.contains(f.night.as_str())).map(|f| f.path.clone()).collect();
    plan.flats = if same_night.is_empty() {
        if let Some(m) = lib.find_master(&camera, FrameKind::Flat, None, None, None)? {
            plan.master_flat = Some(m.path);
        }
        Vec::new()
    } else {
        same_night
    };
    if !plan.flats.is_empty() {
        let flat_exp = flats.iter().find(|f| nights.contains(f.night.as_str())).and_then(|f| f.exposure_s);
        plan.darkflats = raw(FrameKind::DarkFlat)?
            .into_iter()
            .filter(|f| nights.contains(f.night.as_str()) || close(f.exposure_s, flat_exp))
            .map(|f| f.path)
            .collect();
    }

    let stamp = jiff::Timestamp::now().strftime("%Y%m%d-%H%M%S").to_string();
    plan.output = lib.stack_dir(&target.slug).join(format!("{}_{stamp}.xisf", target.slug));
    plan.masters_dir = Some(lib.master_dir(&camera));
    plan.cache_dir = lib.cache_dir().join(format!("stack-{stamp}"));

    // Merge user overrides.
    if !req.options.is_null() {
        let mut v =
            serde_json::to_value(&plan).map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        if let (Value::Object(base), Value::Object(over)) = (&mut v, &req.options) {
            for (k, val) in over {
                if matches!(k.as_str(), "lights" | "output" | "cache_dir" | "schema") {
                    continue;
                }
                match base.get_mut(k) {
                    Some(slot) => merge(slot, val),
                    None => {
                        base.insert(k.clone(), val.clone());
                    }
                }
            }
        }
        plan = serde_json::from_value(v).map_err(|e| ApiError(StatusCode::BAD_REQUEST, format!("bad options: {e}")))?;
    }
    Ok((plan, target.slug))
}

/// Deep-merge `over` into `base`: objects merge key by key, anything else replaces.
fn merge(base: &mut Value, over: &Value) {
    match (base, over) {
        (Value::Object(b), Value::Object(o)) => {
            for (k, v) in o {
                match b.get_mut(k) {
                    Some(slot) => merge(slot, v),
                    None => {
                        b.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        (b, o) => *b = o.clone(),
    }
}

async fn plan_stack(
    State(s): State<Arc<AppState>>,
    Json(req): Json<StackRequest>,
) -> Result<Json<StackPlan>, ApiError> {
    let l = lib(&s)?.library.clone();
    Ok(Json(blocking(move || plan_for_target(&l, &req).map(|(p, _)| p)).await?))
}

async fn stack(State(s): State<Arc<AppState>>, Json(req): Json<StackRequest>) -> Result<Json<JobInfo>, ApiError> {
    let ls = lib(&s)?;
    let jobs = s
        .jobs()
        .ok_or_else(|| ApiError(StatusCode::SERVICE_UNAVAILABLE, "background jobs are not enabled".into()))?
        .clone();
    let l = ls.library.clone();
    let (plan, slug) = blocking(move || plan_for_target(&l, &req)).await?;
    // Hold the registry lock across submit so a fast job cannot finish before it is recorded.
    let mut pending = ls.stack_jobs.lock().unwrap();
    let info = jobs.submit(JobSpec::Stack { plan: Box::new(plan) });
    pending.insert(info.id, slug);
    Ok(Json(info))
}

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/library", get(info))
        .route("/library/targets", get(targets))
        .route("/library/sessions", get(sessions))
        .route("/library/frames", get(frames))
        .route("/library/frames/status", post(set_status_bulk))
        .route("/library/frames/{id}", get(frame).patch(set_status))
        .route("/library/frames/{id}/preview.jpg", get(preview))
        .route("/library/ingest", get(ingest_status).post(ingest))
        .route("/library/ingest/cancel", post(ingest_cancel))
        .route("/library/reindex", post(reindex))
        .route("/library/masters", get(masters))
        .route("/library/stacks", get(stacks))
        .route("/library/stack/plan", post(plan_stack))
        .route("/library/stack", post(stack))
}
