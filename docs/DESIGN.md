# astro-app — Design Document (v0.1, draft for review)

Status: **proposal**, awaiting review before M0.
Working name `astro-app` (rename freely; crates use the `astro-` prefix).

---

## 0. Decisions so far

| Topic | Decision | Consequence |
|---|---|---|
| Core language | **Rust** workspace, **PyO3** bindings for scripting/notebooks | One native binary set for Windows; no Python runtime shipped |
| D5600 on Windows | **Nikon SDK** in a separate `nikon-bridge` process; gphoto2 driver for Linux/macOS only | The non-redistributable SDK is user-supplied and never linked into our code |
| License | **Apache-2.0 OR MIT** (dual) | No code copied from Siril/GraXpert (GPLv3); algorithms implemented from papers |
| Repo | https://github.com/MrInfinity/Astro, GitHub Actions CI (Windows + Linux) | |
| Compute | **No homelab offload.** Everything runs on the field laptop and on the home desktop | "Processing engine" = same binary on both machines; homelab job queue dropped |
| Frontend | **React + TypeScript** (Vite) | |
| Gallery | Existing **nginx in Docker** | Publish = push a static bundle; no server-side code needed |
| Planning data | **Standalone.** No dependency on other projects | Own open JSON schemas; no import adapter planned |

Changes from the original prompt that follow from these answers:
- M5's "homelab job offload" becomes **laptop → desktop session sync**.
- M7's "import plans from another app" is dropped.
- Docker images aren't needed for the engine. CI still builds Linux so the code stays portable.
- **Publishing moves earlier, into M5**, so that milestone completes the v1 definition of done. Planetary, nightscape and star removal move to M6. They aren't in the v1 definition of done.

---

## 1. Architecture

### 1.1 Process model

```mermaid
flowchart LR
  subgraph Laptop["Field laptop (Windows) — same install on home desktop"]
    UI["React web UI<br/>(served by astrod)"]
    D["astrod<br/>HTTP + WebSocket API<br/>device mgr · sequencer · library · job scheduler"]
    W["astro-worker<br/>(child process)<br/>calibrate · register · stack · post"]
    NB["nikon-bridge<br/>(child process, loads Nikon SDK)"]
    DB[(SQLite index)]
    FS[("Library folder<br/>raw + sidecar JSON")]
    D <--> DB
    D <--> FS
    W <--> FS
    D <-- "job IPC (stdio JSON-RPC)" --> W
    D <-- "local IPC" --> NB
    UI <-- "REST + WS" --> D
  end
  Phone["Phone browser (LAN)"] <-- "REST + WS, token auth" --> D
  NB <-- USB --> CAM["Nikon D5600"]
  D <-- "JSON-RPC :4400" --> PHD2["PHD2"]
  PHD2 <-- USB --> SSAG["SSAG (ST-4 → mount)"]
  D -- "CLI process" --> ASTAP["ASTAP solver"]
  D -- "serial RTS (optional)" --> SH["Shutter cable"]
  D -- "SFTP/rsync bundle" --> NGINX["nginx gallery (Docker)"]
```

**Why this shape**

- **A single `astrod` service holds all live state** (devices, sequencer, events) and serves the UI. The laptop and phone open the same app. Everything works offline: no cloud, no internet.
- **Heavy processing runs in `astro-worker`, a child process.** If a stack hits a bug or runs out of memory during a live session, it can't kill the capture. The scheduler gives capture priority and throttles worker threads while a sequence runs. Live per-frame analysis is cheap (star detection and statistics on one frame) and runs in-process.
- **`nikon-bridge` is a separate process.** The SDK can't be redistributed and runs as a 32/64-bit Windows DLL with its own threading model. Isolating it keeps our license clean and contains SDK crashes; `astrod` restarts the bridge and reconnects. The bridge speaks the same `Camera` protocol any out-of-process driver will use, which seeds the plugin system.
- **The folder library is the source of truth; SQLite is a rebuildable index.** Every frame, master, stack and edit has a sidecar JSON, and `astro reindex` rebuilds the database from disk. Moving data between laptop and desktop is then a file copy, and nothing is ever locked into the database.
- **The CLI (`astro`) and the Python package wrap the same engine crates**, so any recipe from the UI can run headless: `astro run recipe.json`.

### 1.2 Crate layout (Cargo workspace)

```
astro-app/
  crates/
    astro-core      # image buffers (f32 planar, CFA mosaic), pixel stats, tiling, error types
    astro-io        # FITS (cfitsio), XISF (own impl), raw (LibRaw FFI), TIFF/PNG/JPEG export, header mapping
    astro-stars     # background mesh, star detection, centroid, PSF fit, HFR/FWHM/eccentricity
    astro-calib     # masters, dark scaling, cosmetic correction, debayer, CFA drizzle
    astro-register  # asterism matching, RANSAC, affine/homography/polynomial, resampling
    astro-stack     # normalization, rejection algorithms, weighting, drizzle integration
    astro-post      # gradient removal, color calibration, stretch, NR, deconvolution, masks
    astro-recipe    # recipe DAG, op registry, content-addressed cache, replay
    astro-sky       # time/coords, ephemerides, twilight, catalogs, WCS
    astro-devices   # HAL traits + drivers (sim, nikon-bridge client, serial shutter, alpaca, indi, gphoto2)
    astro-guide     # PHD2 JSON-RPC client + simulated PHD2 server for tests
    astro-solve     # ASTAP / astrometry.net adapters, WCS parsing
    astro-capture   # sequencer state machine, live quality, alerts, session log
    astro-library   # folder layout, ingest/classify, SQLite (sqlx), sync
    astro-gpu       # wgpu compute kernels with CPU (rayon) reference fallback
    astro-api       # axum routes, OpenAPI (utoipa), WS events
  bins/
    astrod/  astro-worker/  astro-cli/  nikon-bridge/
  python/          # maturin/PyO3 package `astro_app`
  web/             # React + TS (Vite), generated API client
  tests/           # end-to-end with simulated devices
  datasets/        # manifests + checksums + fetch scripts (no data in git)
  docs/
```

### 1.3 Tech choices and trade-offs

| Area | Choice | Alternatives considered | Why |
|---|---|---|---|
| Async/HTTP | tokio + axum | actix-web | Mainstream, good WS support, tower middleware |
| API schema | utoipa → OpenAPI → generated TS client | gRPC, hand-written types | REST/WS works from a phone browser; types can't drift |
| DB | SQLite via sqlx (WAL mode) | Postgres | No homelab dependency, single file, rebuildable |
| Parallelism | rayon, tile/row streaming | load-all-in-RAM | 24 MP RGB f32 ≈ 288 MB/frame, so 150 subs can't fit in RAM |
| GPU | wgpu compute (Vulkan/DX12/Metal) + CPU reference | CUDA | Vendor-neutral; CPU path is the correctness oracle in tests |
| ML inference | ONNX Runtime (`ort`) with DirectML on Windows, CPU fallback | CUDA-only | DirectML works on any Windows GPU |
| Raw decode | LibRaw (dynamic link) | `rawler` (pure Rust) | LibRaw is the most mature NEF decoder; rawler kept as a candidate |
| FITS | cfitsio via `fitsio` crate | own reader | Handles compressed and edge-case FITS; permissive license |
| XISF | own implementation from the published spec | none in Rust | Spec is public and small: XML header + attached blocks (zlib/lz4) |
| Viewer | Custom WebGL2 tiled pyramid; stretch in fragment shader | OpenSeadragon, Aladin Lite | Instant stretch preview on 32-bit data; Aladin Lite v3 is GPL-3.0 (to be verified), which conflicts with our license |
| Charts | uPlot | Recharts | Fast enough for a live guide graph on a phone |
| Installer | cargo-dist / WiX MSI | Tauri now | Tauri wrapping is optional later; browser UI first |

---

## 2. Data model

### 2.1 Library folder layout (source of truth)

```
<Library>/
  library.json                          # schema version, library id
  gear/                                 # cameras, optics, filters, mounts, sites (JSON)
  targets/<target-slug>/
    target.json                         # name, catalog ids, RA/Dec, notes
    sessions/<YYYY-MM-DD>_<site-slug>/
      session.json                      # site, gear profile, conditions, sequence used
      lights/<filter>/<seq>_<exp>s_ISO<iso>_<utc>.NEF  (+ .json sidecar per frame)
      flats/ bias/ darks/ darkflats/
      log.jsonl                         # sequencer + device + guiding event log
  calibration/<camera-id>/<kind>/        # shared calibration library (DSLR darks reused across targets)
    frames/...   masters/<key>.xisf + .json
  projects/<project-slug>/
    project.json                        # which sessions/filters feed this project
    stacks/<stack-id>/stack.xisf, stack.json (recipe + stats + frame list + weights)
    edits/<edit-id>.recipe.json         # non-destructive post-processing recipe
    exports/<export-id>/...
  cache/                                # registered intermediates, previews (always deletable)
```

Every frame sidecar (`*.json`) holds: content hash (BLAKE3), kind, capture metadata, quality metrics, accept/reject status and reason, and links to the masters that calibrated it. Original raw files are never modified.

### 2.2 Index schema (SQLite, abridged)

```
site(id, name, lat, lon, elev_m, bortle, sqm)
gear_camera(id, make, model, sensor_w_px, sensor_h_px, pixel_um, cfa_pattern, bit_depth)
gear_optic(id, name, focal_mm, aperture_mm, reducer)
gear_filter(id, name, kind)
gear_profile(id, camera_id, optic_id, filter_id, mount_name, guide_optic_id)
target(id, slug, name, ra_deg, dec_deg, catalog_ids_json)
session(id, target_id, site_id, profile_id, start_utc, end_utc, conditions_json, path)
frame(id, session_id, kind, path, hash, utc, exp_s, iso, gain, filter, sensor_temp_c,
      ra_deg, dec_deg, solved_wcs_json, hfr, fwhm, ecc, stars, bg, noise, snr,
      guide_rms_arcsec, status, reject_reason)
master(id, camera_id, kind, iso, exp_s, temp_c, n_frames, path, recipe_hash)
project(id, target_id, slug, settings_json)
stack(id, project_id, recipe_hash, path, total_exp_s, n_frames, stats_json, created_utc)
edit(id, stack_id, recipe_path, created_utc)
export(id, edit_id, format, path, published_url)
job(id, kind, state, priority, progress, payload_json, result_json, log_path, created_utc)
sequence(id, name, definition_json)
```

### 2.3 Recipes (non-destructive processing)

A recipe is a versioned JSON DAG:

```json
{
  "schema": "astro-app/recipe@1",
  "inputs": { "stack": "projects/m42/stacks/2026-12-20a/stack.xisf" },
  "nodes": [
    { "id": "bg",   "op": "background.poly@1", "in": ["stack"], "params": { "degree": 3, "grid": 24 } },
    { "id": "cc",   "op": "color.pcc@1",       "in": ["bg"],    "params": { "catalog": "gaia-dr3" } },
    { "id": "mask", "op": "mask.luminance@1",  "in": ["cc"],    "params": { "low": 0.1, "high": 0.9 } },
    { "id": "nr",   "op": "denoise.wavelet@1", "in": ["cc"],    "mask": "mask", "params": { "layers": 4 } },
    { "id": "st",   "op": "stretch.ghs@1",     "in": ["nr"],    "params": { "D": 6.0, "b": 2.0, "SP": 0.02 } }
  ],
  "output": "st"
}
```

- Each op carries an explicit version, so a recipe replays identically after algorithm changes; new behavior gets a new op version.
- Intermediate results are cached by `hash(input hashes, op@version, params)`. Changing the last node only recomputes the last node.
- The same mechanism describes the pre-processing pipeline (calibrate → register → stack), so a stack's `stack.json` is itself a replayable recipe.

### 2.4 FITS/XISF header interop

On write we emit the keywords that Siril, PixInsight and NINA read: `OBJECT, RA, DEC, OBJCTRA, OBJCTDEC, DATE-OBS, EXPTIME/EXPOSURE, ISOSPEED, GAIN, CCD-TEMP, FILTER, FOCALLEN, APTDIA, XPIXSZ/YPIXSZ, XBINNING, BAYERPAT, IMAGETYP (Light/Dark/Flat/Bias), INSTRUME, TELESCOP, SITELAT/SITELONG, STACKCNT, LIVETIME`, plus full WCS (with SIP when a distortion polynomial is solved). App-specific data goes in namespaced XISF properties (`AstroApp:*`) and a `HISTORY` trail in FITS. On read we accept the common aliases (NINA vs SGP vs Siril).

---

## 3. Hardware abstraction layer

### 3.1 Traits (sketch)

```rust
#[async_trait]
pub trait Device: Send + Sync {
    fn info(&self) -> DeviceInfo;                 // id, driver, model, capabilities
    async fn connect(&self) -> Result<()>;
    async fn disconnect(&self) -> Result<()>;
    fn state(&self) -> watch::Receiver<DeviceState>;
}

#[async_trait]
pub trait Camera: Device {
    fn sensor(&self) -> SensorInfo;               // size, pixel µm, CFA, bit depth
    fn settings_schema(&self) -> SettingsSchema;  // ISO list, gain range, modes
    async fn expose(&self, req: ExposureRequest, cancel: CancellationToken) -> Result<RawFrame>;
    async fn live_view(&self) -> Result<Option<BoxStream<'static, LiveFrame>>>; // None if unsupported
}

pub trait Mount: Device { /* tracking state; slew/sync optional by capability */ }
pub trait Focuser: Device { /* move_abs/rel, position, temp */ }
pub trait FilterWheel: Device { /* set/get slot, names */ }
pub trait ShutterTrigger: Send + Sync { async fn open(&self) -> Result<()>; async fn close(&self) -> Result<()>; }
pub trait Guider: Device { /* start, stop, dither{px, ra_only, settle}, pause, events() */ }
pub trait PlateSolver: Send + Sync { async fn solve(&self, img: &Path, hint: SolveHint) -> Result<Wcs>; }
```

Capabilities are explicit (`can_slew`, `can_bulb_usb`, `has_live_view`, `ra_only`, …), so the sequencer and UI adapt and don't hard-code a rig.

### 3.2 Drivers per milestone

| Driver | OS | Milestone | Notes |
|---|---|---|---|
| `sim.camera` | all | M0 | Renders a synthetic star field from a catalog: PSF, read/shot noise, hot pixels, gradient, vignetting, tracking drift, clouds |
| `sim.mount`, `sim.guider` (fake PHD2 server) | all | M0 | Lets the full capture flow be tested at a desk |
| `nikon.sdk` (via `nikon-bridge`) | Windows | M3 | Capture, download, ISO/exposure, live view |
| `shutter.serial` | all | M3 | RTS/DTR on a USB-serial shutter cable for bulb timing |
| `mount.manual` | all | M3 | Star Adventurer 2i Pro: tracking-only, RA-only, user-confirmed state; no USB control assumed |
| `guider.phd2` | all | M4 | JSON-RPC on TCP 4400 |
| `solver.astap` / `solver.astrometry` | Win/Linux | M4 | External CLI processes |
| `alpaca.*` | all | M7 | ASCOM Alpaca over HTTP. Classic COM ASCOM drivers reach us through ASCOM Remote |
| `indi.*` | all | M7 | INDI XML protocol client |
| `gphoto2.camera` | Linux/macOS | M7 | libgphoto2, dynamically linked (LGPL-2.1) |

**Star Adventurer specifics that shape the design.** It tracks in RA only and has no GoTo, and PHD2 guides it over ST-4 from the SSAG. So:
- **Dithers must be RA-only.** PHD2's `dither` RPC has a `raOnly` flag; we set it from the mount capability.
- **Re-framing is manual.** Plate solve → offset from the target → on-screen instructions ("move 1.2° east, 0.4° north", plus a rotation angle). Repeat until within tolerance.
- **"Meridian awareness" means collision/obstruction and altitude limits**, not flips. The user enters a horizon/obstruction profile per site.

---

## 4. Capture subsystem

### 4.1 Sequencer

A sequence is a JSON tree of instructions run by an explicit state machine (not ad-hoc async code), so every pause, resume and abort is well-defined and logged:

```
Sequence
 ├─ Preconditions: wait until astro twilight / target alt > X°
 ├─ Target block (target, framing tolerance)
 │   ├─ Loop until: count | time | alt < limit | twilight
 │   │   ├─ Expose(light, 180 s, ISO 800)
 │   │   ├─ Analyze → auto-reject rules
 │   │   └─ Every N frames: Dither(RA-only, 5 px, settle 1.5 px/10 s)
 │   └─ On guiding lost / RMS > threshold: pause → wait for recovery (timeout) → resume or end
 └─ Calibration block: prompt "cover scope" → darks/bias; flats prompt with ADU target
```

Triggers and conditions are pluggable (`Condition`, `Trigger` traits), which is also where the plugin SDK attaches later.

### 4.2 Live quality metrics (per frame, in-process)

1. Background mesh (SExtractor-style: Bertin & Arnouts 1996): clipped median per grid cell, bicubic interpolation.
2. Noise estimate: MAD of the background-subtracted image. A wavelet-based estimate (Starck & Murtagh 1998) is used for weighting during stacking.
3. Detection: thresholded connected components on a matched-filtered image, deblending by local maxima.
4. Per star: intensity-weighted centroid → 2D Moffat/Gaussian fit (Levenberg–Marquardt) → FWHM, eccentricity from second moments, HFR (half-flux radius).
5. Frame summary: star count, median HFR/FWHM, median eccentricity, background level, SNR proxy.

Auto-reject rules are relative to a rolling session baseline, for example `HFR > 1.3 × rolling median`, `stars < 0.5 × median` (clouds), `ecc > 0.6` (trailing). They are configurable per sequence. Rejected frames are **flagged, never deleted**.

### 4.3 Focus aids

- **HFR/FWHM focus:** loop short exposures, plot HFR vs time (manual focuser) with a best-so-far marker. If a motorized focuser is added later, a V-curve/hyperbolic fit auto-focus uses the same metric.
- **Bahtinov analysis:** in a user-selected box around a bright star, detect the three spike orientations with a Hough/Radon transform (Duda & Hart 1972). Report the central spike's signed perpendicular offset from the intersection of the outer two, in pixels and as a focus-error bar.
- Live view: Nikon SDK live view JPEGs, zoom, crosshair and a histogram. HFR needs real frames (raws or short exposures); live view JPEGs are only good enough for Bahtinov and coarse focus.

### 4.4 Plate solving and framing

- Primary: **ASTAP** CLI (native Windows, fast, offline star databases; the wide-field database handles 18–55 mm fields). Fallback: local astrometry.net (Linux/WSL), configured but optional.
- Hint from target coordinates plus FOV computed from the gear profile.
- Output: WCS → pointing center, rotation and pixel scale → offset from the target → move instructions on screen.

### 4.5 Polar alignment (tracker-appropriate)

A **three-point plate-solve polar alignment with manual RA rotation**:
1. Point roughly near the celestial pole or the target, take frame 1 and solve.
2. The user releases the RA clutch, rotates the RA axis ~30°, re-locks, and the app solves frame 2. Repeat for frame 3.
3. Fit the circle the three pointing vectors trace on the celestial sphere. Its center is the mount's RA axis. Report the azimuth and altitude error against the refracted true pole.
4. Live refinement: loop solves while the user turns the alt/az knobs, updating the remaining error.

It works with the D5600 on the RedCat or with the SSAG/guide scope. PHD2's own drift-align tool remains available as a cross-check; we link to it and don't reimplement it.

### 4.6 Guiding (PHD2 integration)

The client connects to PHD2's event server (TCP 4400, newline-delimited JSON):
- Events consumed: `AppState`, `GuideStep` (RA/Dec error → live graph, RMS), `StarLost`, `SettlingStarted/Done`, `GuidingDithered`, `Alert`.
- Methods called: `get_app_state`, `guide`, `stop_capture`, `set_paused`, `dither` (`amount`, `raOnly`, `settle` object), `get_pixel_scale`.
- The capture gate holds exposures while PHD2 is settling, paused or not guiding, or when RMS exceeds the threshold for N frames.
- Guiding RMS (arcsec) is recorded into each frame's metadata and FITS header.

We integrate PHD2 rather than writing our own guider: it's mature, BSD-licensed, and already proven with SSAG over ST-4.

### 4.7 Remote monitoring and alerts

- The phone opens `http://<laptop>:<port>`, the same React app with a mobile layout (last frame, sequence progress, guide graph, alerts).
- **Auth:** the laptop shows a pairing QR code (URL + one-time token), and the phone stores a long-lived device token. No accounts.
- **Field networking:** with no router at a dark site, the laptop runs a Windows Mobile Hotspot. The docs cover that setup.
- **Alerts reality check:** Web Push needs an internet push service, so it doesn't work at a dark site. The design is a PWA that, while open, holds a screen wake lock and plays a sound and vibrates on alerts. Optional ntfy/webhook alerts are sent when internet is available.
- Alert sources: guide star lost / RMS spike, star count or background jump (clouds), slowly rising HFR with falling star count (dew heuristic; no dew sensor exists), laptop battery (Windows power API), disk space, camera disconnect, sequence finished.

---

## 5. Processing pipeline

```mermaid
flowchart TD
  I[Ingest: scan folder, read metadata, classify by IMAGETYP/EXIF/folder, hash] --> M
  subgraph M[Masters]
    B[Master bias] --> DF[Master dark / dark-flat]
    B --> F[Master flat]
    DF --> F
  end
  I --> C
  M --> C[Calibrate lights: −bias/dark with optional dark scaling, ÷flat, cosmetic correction]
  C --> G[Grade: stars, FWHM, ecc, SNR, bg → thresholds + blink review]
  G --> DB2{debayer or CFA drizzle?}
  DB2 -- debayer --> DM[Debayer: bilinear / VNG / AHD]
  DB2 -- CFA drizzle --> R
  DM --> R[Register: asterism match → RANSAC → affine/homography/polynomial]
  R --> N[Normalize: additive+scale per frame]
  N --> S[Integrate: rejection + weighting, optional drizzle]
  S --> P[Linear post: gradient removal → color calibration → NR → deconvolution]
  P --> T[Stretch: MTF / arcsinh / GHS → star tools → masks]
  T --> E[Export / annotate / publish]
```

### 5.1 Algorithms and references

| Step | Method | Reference |
|---|---|---|
| Raw decode | LibRaw, unprocessed CFA (no white balance, no gamma) | LibRaw docs |
| Master combine | Sigma-clipped or winsorized mean | see Integration |
| Dark scaling | Choose k minimizing the noise of `light − k·dark` (optimization over k) | Standard dark-optimization approach; documented in code |
| Cosmetic | Hot/cold pixel map from master dark (σ threshold) plus per-frame σ-from-median detection | — |
| Debayer | Bilinear; VNG; AHD | Chang et al. 1999 (VNG); Hirakawa & Parks 2005 (AHD) |
| Drizzle / CFA drizzle | Variable-pixel linear reconstruction | Fruchter & Hook 2002 |
| Star matching | Invariant triangles (side ratios), kd-tree voting | Groth 1986; Valdes et al. 1995; Beroiz et al. 2020 (astroalign) |
| Robust fit | RANSAC, then least-squares refit on inliers | Fischler & Bolles 1981 |
| Wide-field distortion | 2D polynomial (order 2–4) / thin-plate spline residual model | — |
| Resampling | Lanczos-3 with clamping against ringing | Duchon 1979 |
| Normalization | Location (median) + scale (MAD or IKSS) | IKSS: estimator used in PixInsight docs, documented in code |
| Rejection | Sigma clip; winsorized sigma (Huber); linear-fit clipping; GESD (optional) | Huber 1981; Rosner 1983 |
| Weighting | Inverse noise variance, or PSF-based SNR | Starck & Murtagh 1998 for noise |
| Gradient removal | Sample grid avoiding stars and nebula (sigma-clipped tiles) → polynomial or RBF surface → subtract or divide | Standard ABE/DBE-style background modeling |
| Color calibration | Plate solve → catalog stars (Gaia DR3 BP/RP colors) → per-channel linear fit of instrumental vs catalog flux (PCC). SPCC with Gaia XP spectra plus filter/QE curves is a later step | Gaia Collaboration 2023 |
| Noise reduction | Starlet (à trous) multiscale thresholding | Starck, Murtagh & Fadili 2010 |
| Deconvolution | Richardson–Lucy with PSF from the star fit, regularization, star-mask deringing | Richardson 1972; Lucy 1974 |
| Stretch | Midtones transfer function; arcsinh; Generalized Hyperbolic Stretch | Lupton et al. 2004; Cranfield & Payne (GHS docs) |
| Star removal | Pluggable ONNX model (StarNet-compatible I/O), tiled with overlap | — |
| Planetary | SER ingest, per-frame quality (Laplacian variance), multi-point alignment, à trous wavelet sharpening | Starck et al. |

**Memory strategy.** Calibrated and registered frames are written once to `cache/` as f32 tiles (memory-mapped). Integration streams row blocks across all frames, so peak RAM ≈ frames × block-height × width × channels × 4 B. That's tunable, and the 16 GB laptop can handle hundreds of 24 MP subs.

**Correctness strategy.** Every GPU kernel has a CPU reference implementation. Tests compare the two within a tolerance, and the CPU path is always available.

---

## 6. Post-processing UI model

- **Viewer:** the image is converted to a tile pyramid (f16/u16) once. The browser streams tiles and applies the stretch in a WebGL2 shader, so stretch previews are instant on 32-bit data, even on a phone.
- **Editing:** the UI edits the recipe DAG (a linear "history" view with optional branches). Previews run on a downscaled proxy and the full-resolution render runs as a job.
- **Masks:** luminance/range/star masks are recipe nodes that any op can reference.

---

## 7. Export and publishing

- Formats: TIFF 16/32-bit, FITS, XISF, PNG, JPEG, plus a web set (long-edge 2048/4096 JPEG and AVIF) with EXIF/XMP: target, coordinates, gear, total integration time.
- **Annotation overlay:** from the WCS plus catalogs (OpenNGC, named stars, solar-system bodies at DATE-OBS), rendered as a separate layer and as a composited image.
- **Acquisition card:** PNG + Markdown + JSON with gear, sub count × exposure, total integration time, dates, site/Bortle, guiding RMS, processing summary (generated from the recipe).
- **Publish to nginx gallery:** the app builds a static bundle `<slug>/{full.jpg, web.avif, annotated.jpg, card.png, image.json, index.md}` and transfers it via **SFTP/rsync over SSH** (or to a local/SMB path) into a directory the nginx container serves. It then updates a gallery `index.json` and optionally calls a webhook. Credentials are kept in the Windows Credential Manager, never in the library.

---

## 8. API outline (`/api/v1`, OpenAPI generated)

| Area | Endpoints |
|---|---|
| System | `GET /health`, `GET /system` (battery, disk, versions), `POST /pair` |
| Library | `GET/POST /targets`, `GET /targets/{id}/sessions`, `GET /frames?target=&kind=&from=&hfr_lt=…`, `PATCH /frames/{id}` (accept/reject), `GET /masters`, `GET/POST /projects` |
| Ingest | `POST /ingest {path}` → job, `POST /reindex` |
| Jobs | `GET /jobs`, `GET /jobs/{id}`, `POST /jobs/{id}/cancel` |
| Processing | `POST /projects/{id}/stacks {recipe}` → job, `GET /stacks/{id}` |
| Edits | `GET/PUT /edits/{id}` (recipe), `POST /edits/{id}/preview {node, scale, region}`, `POST /edits/{id}/render` → job |
| Images | `GET /images/{id}/tiles/{z}/{x}/{y}`, `/histogram`, `/stats`, `/wcs` |
| Devices | `GET /devices`, `POST /devices/{id}/connect|disconnect`, `POST /camera/{id}/expose`, `POST /camera/{id}/liveview/start|stop` |
| Sequences | `GET/POST/PUT /sequences`, `POST /sequences/{id}/run|pause|resume|abort`, `GET /sequencer/status` |
| Guiding | `POST /guider/connect|guide|stop|dither`, `GET /guider/status` |
| Solve / align | `POST /solve {image_id|path}`, `GET /framing/offset`, `POST /polar-align/start|step|stop` |
| Planning | `GET /sky/search?q=`, `GET /sky/visibility?target=&site=&date=`, `GET /sky/twilight`, `POST /planning/exposure` |
| Export | `POST /exports`, `POST /publish {export_id, destination}` |
| Sync | `GET /sync/manifest`, `GET /sync/files/{hash}` (desktop pulls sessions from the laptop) |

**WebSocket `/api/v1/events`:** a typed envelope `{type, ts, data}` with types `device.state`, `frame.captured`, `frame.analyzed`, `liveview.frame` (binary), `sequence.state`, `sequence.progress`, `sequence.frame`, `sequence.analyzed`, `guide.step`, `guide.state`, `job.progress`, `alert`, `log`.

---

## 9. Session planning (lightweight, offline)

- **Ephemerides:** Meeus-level algorithms for Sun/Moon/planets (precision far beyond what planning needs); precession, nutation and aberration for J2000 → apparent coordinates; refraction near the horizon.
- **Outputs:** altitude/azimuth curves, transit time, Moon phase and separation, astronomical twilight, and a horizon/obstruction profile per site.
- **Catalogs bundled:** OpenNGC (Messier/NGC/IC), named stars, common names. Sky-survey tiles for the framing preview (HiPS from CDS) are pre-cached per planned target while online, so framing works offline.
- **Exposure planner:** suggests the sub length at which sky noise swamps read noise, `t ≈ C · RN² / F_sky` with C ≈ 5–10 (the sky-limited criterion popularized by R. Glover, 2019). `F_sky` (e⁻/px/s) is **measured from a test frame** (best), or estimated from SQM/Bortle, f-ratio, pixel size and QE. The result is capped by a tracking limit: unguided trailing from measured drift, or the guided max. ISO is suggested from measured read noise vs ISO for the camera profile.
- **Sequences and plans** are stored as open JSON (`astro-app/sequence@1`, `astro-app/plan@1`) with published JSON Schemas in `docs/schemas/`.

---

## 10. Testing strategy

- **Image-math unit tests against references.** Golden outputs are produced by small documented Python scripts (NumPy/astropy) and checked in as small arrays, with explicit tolerances. Examples:
  - HFR of a synthetic 2D Gaussian equals FWHM/2.
  - Registration recovers random known affine transforms (property tests with `proptest`).
  - Sigma clipping matches `astropy.stats.sigma_clip` on fixtures.
  - Debayer round-trips synthetic CFA images.
- **Simulated devices end-to-end:** sim camera + sim mount + a fake PHD2 JSON-RPC server. Scenarios run a full dithered sequence, star loss, a cloud pass and a camera disconnect, then assert on the event log and files.
- **Dataset regression:** `datasets/*.toml` manifests (URL, checksum, license) for public raw sets plus your own D5600 sessions, kept outside git. A nightly or manual CI job stacks each and compares star count, median FWHM, background noise and SNR against stored baselines with tolerances.
- **GPU parity:** wgpu kernel vs CPU reference on fixtures. CI runs CPU-only plus a software adapter when available.
- **Frontend:** Vitest for logic, Playwright smoke tests against `astrod` running sim devices.
- **CI:** GitHub Actions matrix (windows-latest, ubuntu-latest) running fmt, clippy, tests, `cargo deny` (license + advisory checks), web build, and an OpenAPI ↔ TS client drift check.

---

## 11. Licensing review

| Dependency | License | Impact on Apache/MIT distribution |
|---|---|---|
| Nikon SDK | Proprietary, not redistributable | **User downloads it.** Loaded only by `nikon-bridge`. Never committed or bundled |
| LibRaw | LGPL-2.1 or CDDL-1.0 | OK if dynamically linked. Ship the license and point to the source |
| libgphoto2 (Linux/macOS) | LGPL-2.1+ | OK if dynamically linked |
| cfitsio | NASA/GSFC permissive | OK |
| ONNX Runtime | MIT | OK |
| wgpu, tokio, axum, sqlx, rayon, React, Vite, uPlot | MIT/Apache | OK |
| PHD2 | BSD-3 | External process over JSON-RPC. No linking |
| ASTAP + star databases | Its own license (verify before bundling) | **Not bundled.** User installs; we call the CLI |
| astrometry.net | BSD-3 (some GPL components) | External process only |
| Siril, GraXpert | GPLv3 | **No code copying.** Reading their docs/papers is fine |
| Aladin Lite v3 | GPL-3.0 (verify) | **Avoid** in the bundled frontend; own WebGL viewer instead |
| StarNet v2 weights / other ML weights | Their own terms; not OSI open source | **User-supplied model file.** The app ships only the plugin interface |
| Gaia DR3 | ESA terms, attribution required | Downloaded on demand; attribution in exports |
| OpenNGC | CC-BY-SA-4.0 | Bundled data. Attribution, and share-alike applies to the catalog file itself |
| CDS HiPS surveys (DSS2 etc.) | Per-survey terms | Fetched on demand and cached, not redistributed |

`cargo deny` enforces an allowlist, so a GPL crate can't slip into the Rust dependency tree.

---

## 12. Deployment

- **Windows (laptop + desktop):** one MSI installs `astrod`, `astro-worker`, `nikon-bridge`, `astro` CLI and the web assets. Optional "start at login" and firewall rule for LAN access. First-run wizard: library path, gear profile, Nikon SDK folder, PHD2/ASTAP detection.
- **Laptop → desktop sync:** the desktop instance "pulls" new sessions from the laptop's `astrod` over LAN (content-hashed, resumable). A plain folder copy followed by `astro reindex` also works.
- **Archive:** a configurable archive target (any folder or SMB share). After a project is stacked, raws can move there, keeping thumbnails, sidecars and the index locally.
- **Linux build:** produced by CI for portability. A Docker image is optional and not a v1 deliverable.
- **Tauri wrapper:** optional and later. Nothing in the design depends on it.

---

## 13. Risks and mitigations

| # | Risk | Mitigation |
|---|---|---|
| 1 | **D5600 bulb over USB:** whether the Nikon SDK supports bulb on this body isn't verified, and long exposures may need a physical release | `ShutterTrigger` abstraction. Supported paths: SDK bulb if available; USB-serial shutter cable (RTS/DTR) for timing with the SDK only downloading; worst case a manual/intervalometer mode where the app watches for new files. **Verified first in M3 with your camera** |
| 2 | Nikon SDK availability, version/body support, 64-bit DLLs | Bridge process isolates it. Verify the D5600 module before M3 starts |
| 3 | Windows USB power-saving disconnects mid-session | Detect, reconnect, resume the sequence; docs for USB selective-suspend settings |
| 4 | DSLR thermal noise: no cooling, so dark/light temperature mismatch | Dark scaling; record sensor temp if the NEF provides it; darks shot in the same session by default |
| 5 | Memory on 24 MP × hundreds of frames | Tile streaming, memory-mapped cache, bounded worker pool |
| 6 | GPU portability / driver bugs | wgpu plus an always-available CPU reference path, parity tests |
| 7 | Plate solving very wide fields (18 mm) and lens distortion | ASTAP wide-field DB; polynomial distortion model in registration; solve on a crop if needed |
| 8 | Offline catalogs/surveys at a dark site | Pre-cache step while online ("prepare for session") |
| 9 | Phone alerts without internet | PWA with wake lock and audible alarms; hotspot docs; ntfy when online |
| 10 | Gradient removal on Bortle 8 + CLS is the hardest image-quality step | Robust sampling, user-editable sample points, compare against known-good results on your own data in M2 |
| 11 | Scope is very large | Every milestone is usable alone; v1 definition of done is reached at **M5**, and anything not needed for it moves later |
| 12 | Color calibration through a CLS filter (strong color cast, non-stellar spectrum response) | PCC fits per-channel factors from catalog stars; SPCC later with the CLS transmission curve if available |

---

## 14. Roadmap

Each milestone ends with something usable and a stop for your review.

| M | Contents | You can… |
|---|---|---|
| **M0** | Workspace, CI (Win+Linux), `cargo deny`, image core, FITS/XISF read+write, NEF read via LibRaw, header mapping, `astro info`/`astro convert` CLI, sim camera/mount/fake PHD2, dataset manifest tooling, `astrod` skeleton serving an empty React app | Inspect and convert your NEFs to FITS/XISF Siril and PixInsight can open; run the simulators |
| **M1** | Library + ingest/classify, masters, calibration, cosmetic, debayer, grading + blink, registration, stacking (rejection/weighting/drizzle), job runner, library + stacking UI | Process your **existing** D5600 data into a calibrated stack on the desktop |
| **M2** | Recipe engine, viewer (tiles + shader stretch), gradient removal, plate solve of stacks (ASTAP), PCC, NR, deconvolution, MTF/arcsinh/GHS, masks, export formats | Finish an image end-to-end from existing data |
| **M3** | `nikon-bridge`, shutter trigger, live view, HFR/Bahtinov focus, sequencer, live quality and auto-reject, session log, planning basics (twilight/alt curves), LAN UI | Shoot a real sequence with the D5600 (unguided) from the app |
| **M4** | PHD2 integration (gating, RA-only dither, graph), ASTAP framing offset, three-point polar alignment, framing preview with cached survey tiles, exposure planner | Full guided, dithered session with alignment and framing |
| **M5** | Phone mobile layout + pairing + alerts, laptop → desktop sync, archive, annotation, acquisition card, **publish to nginx gallery** | **v1 definition of done** |
| **M6** | Planetary/lunar (SER, lucky imaging, MAP, wavelets), nightscape sky/foreground mode, ONNX star removal + recombination, multi-night integration polish | Planetary, lunar and Milky Way nightscapes |
| **M7** | Plugin SDK (out-of-process drivers + recipe ops), Alpaca/INDI/gphoto2 drivers, SPCC | Add new gear without touching the core |

---

## 15. Open questions (needed before the milestone listed)

1. **(M1)** Where your existing D5600 data lives, and roughly how many subs per session, to size the regression dataset and memory tests.
2. **(M3)** Which shutter cable exactly: the Star Adventurer's SNAP cable (mount-triggered), or a USB/serial release cable you can plug into the laptop? This decides risk #1.
3. **(M3)** Whether you've confirmed the Nikon SDK download covers the D5600 (you'll need to register with Nikon for it).
4. **(M5)** How the gallery page renders images today: does it read a JSON/Markdown index, or is it plain directory listing? And whether SSH/SFTP access to the host is available.
5. **(M2)** The desktop PC's GPU (for the wgpu/ONNX defaults).
