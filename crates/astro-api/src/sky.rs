//! Planning (ephemerides, visibility, field of view, exposure) and plate-solving routes.
//!
//! The site is sent with each request (the UI keeps the user's sites), so these routes are
//! stateless apart from the optional object catalog and the configured plate solver.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use astro_sky::planner::{ExposureInput, ExposurePlan, FieldOfView};
use astro_sky::{Catalog, CatalogObject, Equatorial, NightTwilight, NightVisibility, Site, VisibilityOptions};
use astro_solve::framing::FramingOffset;
use astro_solve::polar::{PolarError, PolarPoint, PoleTarget};
use astro_solve::solver::{AstapSolver, PlateSolver, SolveError};
use astro_solve::{Solution, SolveHint};
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{ApiError, AppState};

fn bad(msg: impl Into<String>) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, msg.into())
}

fn parse_date(s: Option<&str>) -> Result<jiff::civil::Date, ApiError> {
    match s {
        Some(d) => d.parse().map_err(|e| bad(format!("bad date {d:?}: {e}"))),
        // Without a time-zone database: the UTC date, which is the evening date in the Americas
        // for most of the night and close enough elsewhere; the UI always sends a date.
        None => {
            jiff::Timestamp::now().strftime("%Y-%m-%d").to_string().parse().map_err(|e: jiff::Error| bad(e.to_string()))
        }
    }
}

#[derive(Deserialize)]
struct NightRequest {
    site: Site,
    /// Local date of the evening (YYYY-MM-DD); default today.
    date: Option<String>,
}

#[derive(Serialize)]
struct NightResponse {
    #[serde(flatten)]
    twilight: NightTwilight,
    /// Moon rise/transit/set within the night window (local noon to noon).
    moon: astro_sky::RiseTransitSet,
}

async fn night(Json(r): Json<NightRequest>) -> Result<Json<NightResponse>, ApiError> {
    let date = parse_date(r.date.as_deref())?;
    let (start, end) = astro_sky::riseset::night_window(date, r.site.lon_deg);
    let moon = astro_sky::riseset::rise_transit_set_between(astro_sky::Body::Moon, &r.site, start, end);
    Ok(Json(NightResponse { twilight: astro_sky::night_twilight(date, &r.site), moon }))
}

#[derive(Deserialize)]
struct VisibilityRequest {
    site: Site,
    date: Option<String>,
    /// Target by J2000 position, or by catalog name.
    ra_deg: Option<f64>,
    dec_deg: Option<f64>,
    name: Option<String>,
    #[serde(default)]
    options: VisibilityOptions,
}

#[derive(Serialize)]
struct VisibilityResponse {
    target: Equatorial,
    object: Option<CatalogObject>,
    visibility: NightVisibility,
}

async fn visibility(
    State(s): State<Arc<AppState>>,
    Json(r): Json<VisibilityRequest>,
) -> Result<Json<VisibilityResponse>, ApiError> {
    let date = parse_date(r.date.as_deref())?;
    let (target, object) = match (r.ra_deg, r.dec_deg, &r.name) {
        (Some(ra), Some(dec), _) => (Equatorial { ra_deg: ra, dec_deg: dec }, None),
        (_, _, Some(name)) => {
            let cat = s.catalog().ok_or_else(|| {
                ApiError(StatusCode::SERVICE_UNAVAILABLE, "no object catalog loaded: give ra_deg/dec_deg".into())
            })?;
            let o = cat.find(name).ok_or_else(|| crate::not_found(name))?.clone();
            (o.position, Some(o))
        }
        _ => return Err(bad("give ra_deg and dec_deg, or name")),
    };
    let visibility = tokio::task::spawn_blocking(move || astro_sky::night_visibility(target, &r.site, date, r.options))
        .await
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(VisibilityResponse { target, object, visibility }))
}

#[derive(Deserialize)]
struct SearchQuery {
    q: String,
    limit: Option<usize>,
}

async fn catalog_search(
    State(s): State<Arc<AppState>>,
    Query(q): Query<SearchQuery>,
) -> Result<Json<Vec<CatalogObject>>, ApiError> {
    let cat = s.catalog().ok_or_else(|| {
        ApiError(
            StatusCode::SERVICE_UNAVAILABLE,
            "no object catalog loaded (start astrod with --catalog <NGC.csv>)".into(),
        )
    })?;
    Ok(Json(cat.search(&q.q, q.limit.unwrap_or(20).min(200)).into_iter().cloned().collect()))
}

#[derive(Deserialize)]
struct FovRequest {
    width_px: u32,
    height_px: u32,
    pixel_um: f64,
    focal_mm: f64,
}

async fn fov(Json(r): Json<FovRequest>) -> Result<Json<FieldOfView>, ApiError> {
    if r.pixel_um <= 0.0 || r.focal_mm <= 0.0 || r.width_px == 0 || r.height_px == 0 {
        return Err(bad("all values must be positive"));
    }
    Ok(Json(astro_sky::planner::field_of_view(r.width_px, r.height_px, r.pixel_um, r.focal_mm)))
}

async fn exposure(Json(r): Json<ExposureInput>) -> Result<Json<ExposurePlan>, ApiError> {
    astro_sky::planner::plan_exposure(&r).map(Json).map_err(|e| bad(e.to_string()))
}

// ---- Plate solving ----

#[derive(Deserialize)]
struct SolveRequest {
    path: PathBuf,
    #[serde(default)]
    hint: SolveHint,
    /// Write the WCS into a FITS/XISF copy next to the input (`<name>.wcs.fits`)? Default no.
    #[serde(default)]
    save: bool,
}

async fn solve(State(s): State<Arc<AppState>>, Json(r): Json<SolveRequest>) -> Result<Json<Solution>, Response> {
    if !r.path.is_file() {
        return Err(solve_error(StatusCode::BAD_REQUEST, "bad_path", format!("no such file: {}", r.path.display())));
    }
    let solver = s.solver().ok_or_else(|| {
        solve_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "no_solver",
            "no plate solver found (install ASTAP or start astrod with --astap <path>)".into(),
        )
    })?;
    // One solve at a time; POST /solve/cancel stops it.
    let cancel = Arc::new(AtomicBool::new(false));
    *s.solve_cancel.lock().expect("solve lock") = Some(cancel.clone());
    let res = tokio::task::spawn_blocking(move || -> Result<Solution, Response> {
        let file = astro_io::read(&r.path)
            .map_err(|e| solve_error(StatusCode::BAD_REQUEST, "bad_path", format!("{}: {e}", r.path.display())))?;
        let (w, h) = (file.image.width(), file.image.height());
        // A pixel scale fixes the field from the actual image size, which may be cropped or
        // binned relative to the sensor the client knows about.
        let mut hint = r.hint.clone();
        if let Some(scale) = hint.scale_arcsec.filter(|s| *s > 0.0) {
            hint.fov_height_deg = Some(scale * h as f64 / 3600.0);
        }
        let sol = solver.solve(&r.path, w, h, &hint, &cancel).map_err(|e| {
            let kind = match &e {
                SolveError::NotFound(_) | SolveError::Launch(..) => "no_solver",
                SolveError::NoSolution(_) => "no_solution",
                SolveError::Timeout(_) => "timeout",
                SolveError::Cancelled => "cancelled",
                SolveError::Output(_) => "solver_error",
            };
            solve_error(StatusCode::UNPROCESSABLE_ENTITY, kind, e.to_string())
        })?;
        if r.save {
            let mut header = file.header.clone();
            sol.wcs.write_to(&mut header);
            let out = r.path.with_extension("wcs.fits");
            let opts = astro_io::WriteOptions {
                format: astro_io::SampleFormat::F32,
                compression: astro_io::Compression::None,
            };
            astro_io::write(&out, &file.image, &header, &opts)
                .map_err(|e| solve_error(StatusCode::INTERNAL_SERVER_ERROR, "write_failed", e.to_string()))?;
        }
        Ok(sol)
    })
    .await
    .map_err(|e| solve_error(StatusCode::INTERNAL_SERVER_ERROR, "internal", e.to_string()))??;
    s.publish("solve.done", &res);
    Ok(Json(res))
}

/// Solve errors carry a machine-readable `kind`: `bad_path`, `no_solver`, `no_solution`,
/// `timeout`, `cancelled`, `solver_error`.
fn solve_error(code: StatusCode, kind: &str, message: String) -> Response {
    (code, Json(json!({ "error": message, "kind": kind }))).into_response()
}

async fn solve_cancel(State(s): State<Arc<AppState>>) -> StatusCode {
    match s.solve_cancel.lock().expect("solve lock").as_ref() {
        Some(c) => {
            c.store(true, Ordering::Relaxed);
            StatusCode::NO_CONTENT
        }
        None => StatusCode::NOT_FOUND,
    }
}

async fn solver_info(State(s): State<Arc<AppState>>) -> Json<Value> {
    Json(match s.solver() {
        Some(sv) => json!({ "available": true, "name": sv.name() }),
        None => json!({ "available": false }),
    })
}

#[derive(Deserialize)]
struct FramingRequest {
    current: astro_solve::WcsSummary,
    target_ra_deg: f64,
    target_dec_deg: f64,
    target_rotation_deg: Option<f64>,
    #[serde(default = "default_tolerance")]
    tolerance_arcmin: f64,
}

fn default_tolerance() -> f64 {
    5.0
}

async fn framing(Json(r): Json<FramingRequest>) -> Json<FramingOffset> {
    Json(astro_solve::framing::offset(
        &r.current,
        r.target_ra_deg,
        r.target_dec_deg,
        r.target_rotation_deg,
        r.tolerance_arcmin,
    ))
}

/// A pointing for polar alignment: either apparent RA/Dec of date with the local sidereal time,
/// or a plate solution as solved (J2000) with the UTC time of the frame and the site longitude,
/// converted here (precession, nutation, aberration, apparent sidereal time).
#[derive(Deserialize)]
#[serde(untagged)]
enum PointInput {
    Apparent(PolarPoint),
    J2000 { ra_j2000_deg: f64, dec_j2000_deg: f64, utc: jiff::Timestamp, lon_deg: f64 },
}

impl PointInput {
    fn resolve(self) -> PolarPoint {
        match self {
            PointInput::Apparent(p) => p,
            PointInput::J2000 { ra_j2000_deg, dec_j2000_deg, utc, lon_deg } => {
                let jd = astro_sky::time::jd_from_timestamp(utc);
                let app = astro_sky::coords::apparent_from_j2000(
                    astro_sky::Equatorial::new(ra_j2000_deg, dec_j2000_deg),
                    astro_sky::time::jd_tt_from_utc(jd),
                );
                PolarPoint {
                    ra_deg: app.ra_deg,
                    dec_deg: app.dec_deg,
                    lst_hours: astro_sky::time::local_sidereal_time_deg(jd, lon_deg) / 15.0,
                }
            }
        }
    }
}

#[derive(Deserialize)]
struct ThreePointRequest {
    points: [PointInput; 3],
    lat_deg: f64,
    #[serde(default)]
    target: PoleTarget,
}

async fn polar_three_point(Json(r): Json<ThreePointRequest>) -> Result<Json<PolarError>, ApiError> {
    astro_solve::polar::three_point(r.points.map(PointInput::resolve), r.lat_deg, r.target).map(Json).map_err(bad)
}

#[derive(Deserialize)]
struct RefineRequest {
    previous: PolarError,
    last: PointInput,
    now: PointInput,
    lat_deg: f64,
    #[serde(default)]
    target: PoleTarget,
    #[serde(default = "yes")]
    tracking: bool,
}

fn yes() -> bool {
    true
}

async fn polar_refine(Json(r): Json<RefineRequest>) -> Json<PolarError> {
    Json(astro_solve::polar::refine(&r.previous, r.last.resolve(), r.now.resolve(), r.lat_deg, r.target, r.tracking))
}

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/sky/night", post(night))
        .route("/sky/visibility", post(visibility))
        .route("/sky/fov", post(fov))
        .route("/sky/exposure", post(exposure))
        .route("/catalog/search", get(catalog_search))
        .route("/solve", get(solver_info).post(solve))
        .route("/solve/cancel", post(solve_cancel))
        .route("/solve/framing", post(framing))
        .route("/polar/three-point", post(polar_three_point))
        .route("/polar/refine", post(polar_refine))
}

/// Pick a solver: an explicit ASTAP path, else ASTAP found on PATH / default install folders.
pub fn find_solver(astap: Option<PathBuf>) -> Option<Arc<dyn PlateSolver>> {
    let s = match astap {
        Some(p) => AstapSolver { executable: p, database: None, timeout_s: 120 },
        None => AstapSolver::find()?,
    };
    Some(Arc::new(s))
}

/// Load an OpenNGC-format catalog.
pub fn load_catalog(path: &std::path::Path) -> Result<Catalog, String> {
    Catalog::from_path(path).map_err(|e| e.to_string())
}
