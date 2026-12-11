//! Publishing a finished image to the gallery.
//!
//! - `GET/PUT /settings/publish`: saved destinations (local/SMB folder or SFTP) and gallery options.
//! - `POST /publish/card`: an acquisition card pre-filled from the library (target, lights,
//!   nights, total integration) and the recipe, for the user to review and edit.
//! - `POST /publish`: build the bundle (web JPEGs with EXIF/XMP, annotation when the image has a
//!   WCS and a catalog is loaded, card) in `<data-dir>/publish/<slug>` and upload it. Progress
//!   arrives as `publish.progress` events, the result as `publish.done`.

use std::path::{Path as FsPath, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use astro_publish::{AcquisitionCard, Destination, ImageMetadata, LightGroup, PublishOptions};
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{ApiError, AppState};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct NamedDestination {
    pub name: String,
    pub destination: Destination,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct PublishSettings {
    pub destinations: Vec<NamedDestination>,
    pub options: PublishOptions,
    /// Default author / copyright holder for new cards and EXIF.
    pub author: Option<String>,
}

pub struct Publisher {
    settings_path: PathBuf,
    bundles_dir: PathBuf,
    settings: RwLock<PublishSettings>,
    cancel: Mutex<Option<Arc<AtomicBool>>>,
}

impl Publisher {
    pub fn open(settings_path: &FsPath, bundles_dir: &FsPath) -> std::io::Result<Self> {
        let settings = match std::fs::read(settings_path) {
            Ok(b) => serde_json::from_slice(&b).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => PublishSettings::default(),
            Err(e) => return Err(e),
        };
        Ok(Self {
            settings_path: settings_path.to_owned(),
            bundles_dir: bundles_dir.to_owned(),
            settings: RwLock::new(settings),
            cancel: Mutex::new(None),
        })
    }

    /// Where bundles are built (`<dir>/<slug>/`).
    pub fn bundles_dir(&self) -> &FsPath {
        &self.bundles_dir
    }

    fn settings(&self) -> PublishSettings {
        self.settings.read().expect("publish lock").clone()
    }
}

fn publisher(s: &AppState) -> Result<&Publisher, ApiError> {
    s.publisher.get().ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "publishing is not enabled".into()))
}

async fn get_settings(State(s): State<Arc<AppState>>) -> Result<Json<PublishSettings>, ApiError> {
    Ok(Json(publisher(&s)?.settings()))
}

async fn put_settings(
    State(s): State<Arc<AppState>>,
    crate::auth::Peer(peer): crate::auth::Peer,
    headers: axum::http::HeaderMap,
    Json(new): Json<PublishSettings>,
) -> Result<Json<PublishSettings>, ApiError> {
    // Destinations name local files (SSH keys): laptop only.
    crate::auth::local_only(&s, peer, &headers)?;
    let p = publisher(&s)?;
    let mut names = std::collections::HashSet::new();
    for d in &new.destinations {
        if d.name.trim().is_empty() || !names.insert(d.name.trim().to_owned()) {
            return Err(ApiError(StatusCode::BAD_REQUEST, "destination names must be unique and not empty".into()));
        }
    }
    if let Some(dir) = p.settings_path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    std::fs::write(&p.settings_path, serde_json::to_vec_pretty(&new).expect("serialize"))
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, format!("saving publish settings: {e}")))?;
    *p.settings.write().expect("publish lock") = new.clone();
    Ok(Json(new))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CardRequest {
    /// The stack the image was processed from (path as in the library).
    stack: Option<PathBuf>,
    /// The recipe used (for the processing summary).
    recipe: Option<Value>,
    /// The processed image; its header may carry a WCS (centre coordinates).
    image: Option<PathBuf>,
}

/// Build a card from what the library knows about the stack.
fn draft_card(s: &AppState, r: &CardRequest) -> AcquisitionCard {
    let mut card =
        AcquisitionCard { author: s.publisher.get().and_then(|p| p.settings().author), ..AcquisitionCard::default() };
    if let (Some(lib), Some(stack_path)) = (s.library(), &r.stack) {
        let lib = &lib.library;
        let stack = lib.stacks(None).ok().and_then(|v| v.into_iter().find(|st| &st.path == stack_path));
        if let Some(st) = stack {
            let target = lib.targets().ok().and_then(|ts| ts.into_iter().find(|t| t.slug == st.target_slug));
            if let Some(t) = &target {
                card.target = t.name.clone();
                card.title = t.name.clone();
                card.ra_deg = t.ra_deg;
                card.dec_deg = t.dec_deg;
                if let Ok(sessions) = lib.sessions(Some(t.id)) {
                    card.dates = sessions.iter().map(|x| x.date.clone()).collect();
                    card.dates.sort();
                    card.site = sessions.iter().find_map(|x| x.site.clone());
                }
                if let Ok(frames) = lib.frames(&astro_library::FrameQuery {
                    target_id: Some(t.id),
                    kind: Some(astro_core::FrameKind::Light),
                    ..Default::default()
                }) && let Some(f) = frames.first()
                {
                    card.gear.camera = Some(f.camera.clone());
                }
            }
            if st.n_frames > 0 {
                let exp = st.total_exposure_s / f64::from(st.n_frames);
                card.lights = vec![LightGroup {
                    count: st.n_frames,
                    exposure_s: (exp * 10.0).round() / 10.0,
                    filter: None,
                    gain: None,
                }];
                card.total_integration_s = Some(st.total_exposure_s);
            }
        }
    }
    if let Some(recipe) = &r.recipe
        && let Ok(steps) = astro_publish::processing_summary(recipe)
    {
        card.processing = steps;
    }
    if let Some(img) = &r.image
        && let Ok((image, header)) = read_image(img)
        && let Some(wcs) = astro_solve::Wcs::from_header(&header)
    {
        let sum = wcs.summary(image.width(), image.height());
        card.ra_deg = Some(sum.ra_deg);
        card.dec_deg = Some(sum.dec_deg);
    }
    card
}

async fn card(State(s): State<Arc<AppState>>, Json(r): Json<CardRequest>) -> Result<Json<AcquisitionCard>, ApiError> {
    let me = s.clone();
    tokio::task::spawn_blocking(move || Json(draft_card(&me, &r)))
        .await
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}

#[derive(Deserialize)]
struct PublishRequest {
    /// The processed, display-stretched image (FITS/XISF/TIFF/PNG).
    image: PathBuf,
    card: AcquisitionCard,
    #[serde(default)]
    slug: Option<String>,
    #[serde(default)]
    metadata: ImageMetadata,
    /// A saved destination by name, or an inline one.
    #[serde(default)]
    destination_name: Option<String>,
    #[serde(default)]
    destination: Option<Destination>,
    /// Build the bundle only (no upload).
    #[serde(default)]
    bundle_only: bool,
    #[serde(default = "yes")]
    annotate: bool,
}

fn yes() -> bool {
    true
}

fn webhook(url: &str, payload: &Value) -> Result<(), String> {
    let agent = ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .timeout_global(Some(std::time::Duration::from_secs(15)))
            .http_status_as_error(true)
            .build(),
    );
    agent
        .post(url)
        .header("Content-Type", "application/json")
        .send(payload.to_string())
        .map(|_| ())
        .map_err(|e| e.to_string())
}

fn run(s: &AppState, r: PublishRequest, cancel: &AtomicBool) -> Result<Value, String> {
    let p = s.publisher.get().ok_or("publishing is not enabled")?;
    let settings = p.settings();
    let dest = match (&r.destination, &r.destination_name) {
        (Some(d), _) => Some(d.clone()),
        (None, Some(name)) => Some(
            settings
                .destinations
                .iter()
                .find(|d| &d.name == name)
                .map(|d| d.destination.clone())
                .ok_or_else(|| format!("no saved destination named {name:?}"))?,
        ),
        (None, None) if r.bundle_only => None,
        (None, None) => return Err("choose a destination".into()),
    };
    let progress =
        |stage: &str, message: String| s.publish("publish.progress", json!({ "stage": stage, "message": message }));
    progress("prepare", format!("reading {}", r.image.display()));
    let (image, header) = read_image(&r.image)?;
    let wcs = astro_solve::Wcs::from_header(&header);
    let slug = match r.slug.as_deref().map(str::trim).filter(|x| !x.is_empty()) {
        Some(x) if astro_publish::bundle::is_valid_slug(x) => x.to_owned(),
        Some(x) => return Err(format!("invalid slug {x:?} (lowercase letters, digits and dashes)")),
        None => {
            let date = r.card.dates.last().cloned().unwrap_or_default();
            astro_publish::slugify(&format!(
                "{} {date}",
                if r.card.title.is_empty() { &r.card.target } else { &r.card.title }
            ))
        }
    };
    let mut metadata = r.metadata.clone();
    if metadata.artist.is_none() {
        metadata.artist = r.card.author.clone().or(settings.author.clone());
    }
    let catalog = if r.annotate { s.catalog() } else { None };
    progress("bundle", format!("building {slug}"));
    let inputs = astro_publish::BundleInputs {
        image: &image,
        card: &r.card,
        metadata,
        date: None,
        wcs: wcs.as_ref(),
        catalog,
        options: astro_publish::BundleOptions::default(),
    };
    let bundle = astro_publish::build_bundle(&p.bundles_dir, &slug, &inputs).map_err(|e| e.to_string())?;
    let Some(dest) = dest else {
        return Ok(json!({ "slug": slug, "bundle": bundle.path, "image": bundle.image, "uploaded": false }));
    };
    let hook: astro_publish::publish::WebhookSender<'_> = &webhook;
    let mut on_progress = |pp: &astro_publish::PublishProgress| s.publish("publish.progress", pp);
    let report = astro_publish::publish(&bundle.path, &dest, &settings.options, Some(hook), &mut on_progress, cancel)
        .map_err(|e| e.to_string())?;
    Ok(json!({ "slug": slug, "bundle": bundle.path, "uploaded": true, "report": report }))
}

/// FITS/XISF (with header, so a WCS can be used) or a PNG/TIFF render (no WCS).
fn read_image(path: &FsPath) -> Result<(astro_core::Image, astro_core::Header), String> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    if matches!(ext.as_str(), "png" | "tif" | "tiff") {
        let image = astro_io::export::read_export(path).map_err(|e| e.to_string())?;
        return Ok((image, astro_core::Header::new()));
    }
    let f = astro_io::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok((f.image, f.header))
}

async fn start(State(s): State<Arc<AppState>>, Json(r): Json<PublishRequest>) -> Result<Json<Value>, ApiError> {
    let p = publisher(&s)?;
    let cancel = {
        let mut slot = p.cancel.lock().expect("publish lock");
        if slot.is_some() {
            return Err(ApiError(StatusCode::CONFLICT, "a publish is already running".into()));
        }
        let c = Arc::new(AtomicBool::new(false));
        *slot = Some(c.clone());
        c
    };
    let me = s.clone();
    tokio::task::spawn_blocking(move || {
        let result = match run(&me, r, &cancel) {
            Ok(v) => json!({ "ok": true, "result": v }),
            Err(e) => json!({ "ok": false, "error": e }),
        };
        if let Some(p) = me.publisher.get() {
            *p.cancel.lock().expect("publish lock") = None;
        }
        me.publish("publish.done", &result);
    });
    Ok(Json(json!({ "started": true })))
}

async fn cancel(State(s): State<Arc<AppState>>) -> Result<StatusCode, ApiError> {
    match publisher(&s)?.cancel.lock().expect("publish lock").as_ref() {
        Some(c) => {
            c.store(true, Ordering::Relaxed);
            Ok(StatusCode::NO_CONTENT)
        }
        None => Ok(StatusCode::NOT_FOUND),
    }
}

async fn status(State(s): State<Arc<AppState>>) -> Result<Json<Value>, ApiError> {
    let p = publisher(&s)?;
    let running = p.cancel.lock().expect("publish lock").is_some();
    // Bundles built so far (newest first).
    let mut bundles: Vec<(std::time::SystemTime, Value)> = std::fs::read_dir(&p.bundles_dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let img = astro_publish::read_bundle(&e.path()).ok()?;
            let t = e.metadata().and_then(|m| m.modified()).ok()?;
            Some((t, json!({ "path": e.path(), "image": img })))
        })
        .collect();
    bundles.sort_by_key(|b| std::cmp::Reverse(b.0));
    Ok(Json(json!({ "running": running, "bundles": bundles.into_iter().map(|b| b.1).collect::<Vec<_>>() })))
}

pub(crate) fn routes() -> axum::Router<Arc<AppState>> {
    axum::Router::new()
        .route("/settings/publish", get(get_settings).put(put_settings))
        .route("/publish", get(status).post(start))
        .route("/publish/card", post(card))
        .route("/publish/cancel", post(cancel))
}
