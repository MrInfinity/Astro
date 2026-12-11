// Typed client for astrod's /api/v1. Hand-written for M0; generated from OpenAPI from M1 on.

export type ConnectionState =
  | { state: "disconnected" | "connecting" | "connected" }
  | { state: "busy"; activity: string }
  | { state: "error"; message: string };

export interface Device {
  id: string;
  name: string;
  driver: string;
  kind: "camera" | "mount" | "guider" | "focuser" | "filterwheel";
  capabilities: string[];
  state: ConnectionState;
}

export type FrameKind = "light" | "dark" | "flat" | "bias" | "darkflat";

export interface FrameMeta {
  object?: string | null;
  kind?: FrameKind | null;
  date_obs?: string | null;
  exposure_s?: number | null;
  iso?: number | null;
  cfa?: string | null;
}

export interface FrameSummary {
  camera: string;
  seq: number;
  width: number;
  height: number;
  median_adu: number;
  noise_adu: number;
  max_adu: number;
  meta: FrameMeta;
  path?: string | null;
}

export interface SystemInfo {
  version: string;
  os: string;
  arch: string;
  uptime_s: number;
  simulation: boolean;
  libraw: string;
  capture_dir: string;
  guider_connected: boolean;
  /** Laptop battery (newer servers; null on a desktop). */
  battery?: { percent: number; on_ac: boolean } | null;
  disk_free_bytes?: number | null;
  /** Listening on the LAN (`--lan`). */
  lan?: boolean;
  lan_addresses?: string[];
}

export interface GuideStep {
  event: "guide_step";
  frame: number;
  time: number;
  ra_raw: number;
  dec_raw: number;
  snr?: number | null;
}

export interface ServerEvent {
  type: string;
  ts: string;
  data: unknown;
}

/** Error from the API, with the HTTP status (0 when the server could not be reached). */
export class ApiError extends Error {
  status: number;
  /** Parsed JSON error body, when there was one (e.g. `{error, errors: [...]}`). */
  details?: unknown;
  constructor(status: number, message: string, details?: unknown) {
    super(message);
    this.status = status;
    this.details = details;
    this.name = "ApiError";
  }
}

// ---- Pairing: a 401 with `pairing_required` means this browser is a remote device that has not
// been paired; the app shows its pairing screen. ----

type PairingListener = () => void;
const pairingListeners = new Set<PairingListener>();

/** Called whenever the server answers 401 `pairing_required`. Returns an unsubscribe function. */
export function onPairingRequired(l: PairingListener): () => void {
  pairingListeners.add(l);
  return () => void pairingListeners.delete(l);
}

export async function request<T>(method: string, path: string, body?: unknown): Promise<T> {
  let res: Response;
  try {
    res = await fetch(`/api/v1${path}`, {
      method,
      headers: body === undefined ? undefined : { "content-type": "application/json" },
      body: body === undefined ? undefined : JSON.stringify(body),
    });
  } catch (e) {
    throw new ApiError(0, `cannot reach astrod: ${e instanceof Error ? e.message : String(e)}`);
  }
  const text = await res.text();
  let json: unknown = {};
  if (text) {
    try {
      json = JSON.parse(text);
    } catch {
      // Plain-text errors (e.g. axum's JSON body rejections) carry a useful message.
      throw new ApiError(
        res.status,
        res.ok ? "malformed response from astrod" : text.trim().slice(0, 500) || `${res.status} ${res.statusText}`,
      );
    }
  }
  if (!res.ok) {
    if (res.status === 401 && (json as { pairing_required?: boolean }).pairing_required) pairingListeners.forEach((l) => l());
    const msg = (json as { error?: string }).error;
    throw new ApiError(res.status, msg ?? `${res.status} ${res.statusText}`, json);
  }
  return json as T;
}

/** Human-readable message of any thrown value. */
export function errorText(e: unknown): string {
  return e instanceof Error ? e.message : String(e);
}

export const api = {
  system: () => request<SystemInfo>("GET", "/system"),
  devices: () => request<Device[]>("GET", "/devices"),
  connect: (id: string) => request<Device>("POST", `/devices/${id}/connect`),
  disconnect: (id: string) => request<Device>("POST", `/devices/${id}/disconnect`),
  expose: (id: string, duration_s: number, kind: FrameKind, object?: string) =>
    request<FrameSummary>("POST", `/cameras/${id}/expose`, { duration_s, kind, object: object || undefined }),
  lastJpegUrl: (id: string, seq: number) => `/api/v1/cameras/${id}/last.jpg?seq=${seq}`,
  guiderStatus: () => request<{ app_state: string; pixel_scale: number | null }>("GET", "/guider/status"),
  guide: () => request<unknown>("POST", "/guider/guide", { settle: { pixels: 1.5, time: 10, timeout: 60 } }),
  dither: (amount: number, ra_only: boolean) => request<unknown>("POST", "/guider/dither", { amount, ra_only }),
  stopGuiding: () => request<unknown>("POST", "/guider/stop"),
};

/** WebSocket URL for the event stream on the same host as the page. */
export function eventsUrl(): string {
  const proto = location.protocol === "https:" ? "wss" : "ws";
  return `${proto}://${location.host}/api/v1/events`;
}

// ---------------------------------------------------------------------------------------------
// Jobs
// ---------------------------------------------------------------------------------------------

export type JobState = "queued" | "running" | "done" | "failed" | "cancelled";

export interface JobInfo {
  id: number;
  label: string;
  kind: string;
  state: JobState;
  progress: number;
  stage: string | null;
  message: string | null;
  created: string;
  finished: string | null;
  result: unknown;
  error: string | null;
}

export const jobsApi = {
  list: () => request<JobInfo[]>("GET", "/jobs"),
  get: (id: number) => request<JobInfo>("GET", `/jobs/${id}`),
  cancel: (id: number) => request<{ cancelling: number }>("POST", `/jobs/${id}/cancel`),
};

// ---------------------------------------------------------------------------------------------
// Library
// ---------------------------------------------------------------------------------------------

export type FrameStatus = "pending" | "accepted" | "rejected";
export type CfaPattern = "RGGB" | "BGGR" | "GRBG" | "GBRG";

/** Star-based quality metrics of a frame (astro-stars `FrameQuality`). */
export interface FrameQuality {
  stars: number;
  /** Median FWHM, px. */
  fwhm: number;
  hfr: number;
  eccentricity: number;
  background: number;
  noise: number;
  snr: number;
  score: number;
}

export interface LibraryFrame {
  id: number;
  session_id: number | null;
  target_id: number | null;
  kind: FrameKind;
  path: string;
  hash: string;
  utc: string | null;
  local: string | null;
  night: string;
  exposure_s: number | null;
  iso: number | null;
  gain: number | null;
  filter: string | null;
  sensor_temp_c: number | null;
  camera: string;
  width: number;
  height: number;
  cfa: CfaPattern | null;
  quality: FrameQuality | null;
  status: FrameStatus;
  reject_reason: string | null;
  /** Where the raw file lives when archived (newer servers). */
  archived_path?: string | null;
}

export interface Target {
  id: number;
  slug: string;
  name: string;
  ra_deg: number | null;
  dec_deg: number | null;
  frame_count: number;
  total_exposure_s: number;
  /** Raw frames moved to an archive (newer servers). */
  archived_count?: number;
}

export interface Session {
  id: number;
  target_id: number;
  date: string;
  site: string | null;
  path: string;
  light_count: number;
  total_exposure_s: number;
  archived_count?: number;
}

export interface Master {
  id: number;
  camera: string;
  kind: FrameKind;
  iso: number | null;
  exposure_s: number | null;
  temp_c: number | null;
  n_frames: number;
  path: string;
  recipe_hash: string | null;
  created_utc: string;
}

export interface LibraryStack {
  id: number;
  target_id: number | null;
  target_slug: string;
  path: string;
  recipe_hash: string | null;
  total_exposure_s: number;
  n_frames: number;
  stats_json: unknown;
  created_utc: string;
}

export type ImportMode = "copy" | "hard_link_or_copy" | "move";

export interface IngestOptions {
  target?: string;
  kind?: FrameKind;
  mode: ImportMode;
  analyze: boolean;
  site?: string;
}

export interface IngestProgress {
  done: number;
  total: number;
  current: string;
}

export interface IngestReport {
  added: number;
  skipped_duplicates: number;
  failed: [string, string][];
  sessions: number[];
  frames: number[];
  cancelled: boolean;
}

export interface FrameFilter {
  target?: number;
  session?: number;
  kind?: FrameKind;
  status?: FrameStatus;
  camera?: string;
  limit?: number;
  offset?: number;
}

function query(params: object): string {
  const q = new URLSearchParams();
  for (const [k, v] of Object.entries(params)) if (v !== undefined && v !== null && v !== "") q.set(k, String(v));
  const s = q.toString();
  return s ? `?${s}` : "";
}

export const libraryApi = {
  info: () => request<{ root: string; id: string }>("GET", "/library"),
  targets: () => request<Target[]>("GET", "/library/targets"),
  sessions: (target?: number) => request<Session[]>("GET", `/library/sessions${query({ target })}`),
  frames: (f: FrameFilter) => request<LibraryFrame[]>("GET", `/library/frames${query(f)}`),
  frame: (id: number) => request<LibraryFrame>("GET", `/library/frames/${id}`),
  setStatus: (id: number, status: FrameStatus, reason?: string) =>
    request<LibraryFrame>("PATCH", `/library/frames/${id}`, { status, reason }),
  setStatusBulk: (ids: number[], status: FrameStatus, reason?: string) =>
    request<{ updated: number }>("POST", "/library/frames/status", { ids, status, reason }),
  previewUrl: (id: number, max = 1600) => `/api/v1/library/frames/${id}/preview.jpg?max=${max}`,
  ingest: (source: string, options: IngestOptions) =>
    request<{ started: boolean }>("POST", "/library/ingest", { source, options }),
  cancelIngest: () => request<{ cancelling: boolean }>("POST", "/library/ingest/cancel"),
  ingestStatus: () => request<{ running: boolean }>("GET", "/library/ingest"),
  reindex: () => request<{ frames: number }>("POST", "/library/reindex"),
  masters: (camera?: string) => request<Master[]>("GET", `/library/masters${query({ camera })}`),
  stacks: (target?: number) => request<LibraryStack[]>("GET", `/library/stacks${query({ target })}`),
  planStack: (r: StackRequest) => request<StackPlan>("POST", "/library/stack/plan", r),
  stack: (r: StackRequest) => request<JobInfo>("POST", "/library/stack", r),
};

// ---------------------------------------------------------------------------------------------
// Stacking
// ---------------------------------------------------------------------------------------------

export type Rejection =
  | { method: "none" }
  | { method: "min_max"; low: number; high: number }
  | { method: "percentile" | "sigma" | "winsorized" | "linear_fit"; low: number; high: number }
  | { method: "gesd"; max_outliers: number; alpha: number };

export type RejectionMethod = Rejection["method"];

export interface DrizzleOptions {
  scale: number;
  pixfrac: number;
}

export type Normalization = "none" | "additive" | "multiplicative" | "additive_scaling";
export type Weighting = "equal" | "noise";
export type Interpolation = "nearest" | "bilinear" | "bicubic" | "lanczos3";
export type DebayerMethod = "bilinear" | "mhc";

/** Fields of the server's `StackPlan` that the UI overrides (merged shallowly by the server). */
export interface StackOverrides {
  rejection?: Rejection | null;
  drizzle?: DrizzleOptions | null;
  interpolation?: Interpolation;
  debayer?: DebayerMethod;
  calibration?: { dark_optimize: boolean };
  integration?: { normalization: Normalization; weighting: Weighting };
}

export interface StackRequest {
  target_id: number;
  sessions: number[];
  include_pending: boolean;
  options?: StackOverrides;
}

export interface StackPlan {
  schema: string;
  name: string;
  lights: string[];
  bias: string[];
  darks: string[];
  flats: string[];
  darkflats: string[];
  master_bias: string | null;
  master_dark: string | null;
  master_flat: string | null;
  master_darkflat: string | null;
  masters_dir: string | null;
  calibration: { dark_optimize: boolean; [k: string]: unknown };
  interpolation: Interpolation;
  debayer: DebayerMethod;
  rejection: Rejection | null;
  integration: { normalization: Normalization; weighting: Weighting; [k: string]: unknown };
  drizzle: DrizzleOptions | null;
  excluded: number[];
  reference: number | null;
  output: string;
  cache_dir: string;
}

export interface TransformSummary {
  scale: number;
  rotation_deg: number;
  shift_x: number;
  shift_y: number;
}

export interface FrameOutcome {
  path: string;
  quality: FrameQuality | null;
  calibration: { dark_scale: number | null; defects_repaired: number; isolated_repaired: number } | null;
  registration: {
    inliers: number;
    rms_px: number;
    transparency: number | null;
    summary: TransformSummary;
  } | null;
  accepted: boolean;
  reason: string | null;
  weight: number;
  exposure_s: number | null;
}

export interface BuiltMaster {
  kind: FrameKind;
  path: string;
  iso: number | null;
  exposure_s: number | null;
  temp_c: number | null;
  n_frames: number;
}

export interface StackResult {
  output: string;
  width: number;
  height: number;
  channels: number;
  reference: number;
  frames: FrameOutcome[];
  integrated: number;
  total_exposure_s: number;
  rejected_low: number[];
  rejected_high: number[];
  rejection: Rejection;
  masters: BuiltMaster[];
  drizzle: DrizzleOptions | null;
  seconds: number;
  quality: FrameQuality;
}

/** Loose check that a job result is a `StackResult`. */
export function isStackResult(v: unknown): v is StackResult {
  return typeof v === "object" && v !== null && Array.isArray((v as StackResult).frames) && "integrated" in v;
}

// ---------------------------------------------------------------------------------------------
// Sky / planning
// ---------------------------------------------------------------------------------------------

export interface Equatorial {
  ra_deg: number;
  dec_deg: number;
}

export interface Site {
  lat_deg: number;
  /** East positive. */
  lon_deg: number;
  elevation_m: number;
  /** `[azimuth°, minimum altitude°]` pairs. */
  horizon: [number, number][];
}

export type SunBelow = { kind: "interval"; start: string; end: string } | { kind: "always_below" } | { kind: "never_below" };

export interface NightTwilight {
  date: string;
  window_start: string;
  window_end: string;
  sun_down: SunBelow;
  civil: SunBelow;
  nautical: SunBelow;
  astronomical: SunBelow;
  moon_illuminated_fraction: number;
  /** Moon rise/transit/set within the night window (newer servers). */
  moon?: RiseTransitSet;
}

export type Darkness =
  | { kind: "astronomical" | "nautical" | "civil" }
  | { kind: "custom"; sun_alt_deg: number };

export interface VisibilityOptions {
  step_minutes?: number;
  min_altitude_deg?: number;
  darkness?: Darkness;
  moon_min_separation_deg?: number | null;
}

export interface VisibilitySample {
  time: string;
  alt_deg: number;
  az_deg: number;
  airmass: number | null;
  limit_alt_deg: number;
  sun_alt_deg: number;
  dark: boolean;
  moon_alt_deg: number;
  moon_separation_deg: number;
  imageable: boolean;
}

export interface TimeWindow {
  start: string;
  end: string;
  hours: number;
}

export interface ImagingWindow extends TimeWindow {
  max_alt_deg: number;
  moon_up_fraction: number;
  min_moon_separation_deg: number;
}

export type PhaseName =
  | "new_moon"
  | "waxing_crescent"
  | "first_quarter"
  | "waxing_gibbous"
  | "full_moon"
  | "waning_gibbous"
  | "last_quarter"
  | "waning_crescent";

export interface MoonNight {
  illuminated_fraction: number;
  phase: PhaseName;
  rise: string | null;
  set: string | null;
  hours_up_in_darkness: number;
  min_separation_deg: number;
  max_separation_deg: number;
}

export interface NightVisibility {
  target_j2000: Equatorial;
  target_apparent: Equatorial;
  options: VisibilityOptions;
  twilight: NightTwilight;
  darkness: SunBelow;
  transit: { time: string; alt_deg: number; in_darkness: boolean } | null;
  max_alt_in_darkness_deg: number | null;
  hours_above_limit_in_darkness: number;
  imaging_hours: number;
  imaging_windows: ImagingWindow[];
  moon: MoonNight;
  samples: VisibilitySample[];
}

export interface CatalogObject {
  name: string;
  kind: string | { other: string };
  position: Equatorial;
  constellation: string | null;
  major_axis_arcmin: number | null;
  minor_axis_arcmin: number | null;
  position_angle_deg: number | null;
  b_mag: number | null;
  v_mag: number | null;
  surface_brightness: number | null;
  messier: number | null;
  aliases: string[];
  common_names: string[];
}

export interface VisibilityResponse {
  target: Equatorial;
  object: CatalogObject | null;
  visibility: NightVisibility;
}

export interface FieldOfView {
  pixel_scale_arcsec: number;
  width_deg: number;
  height_deg: number;
  diagonal_deg: number;
}

export type SkyBackground =
  | { kind: "measured"; background_adu: number; bias_adu: number; exposure_s: number; gain_e_per_adu: number }
  | { kind: "sqm"; sqm_mag_arcsec2: number; focal_ratio: number; pixel_um: number; qe: number; bandwidth_factor: number };

export type TrackingLimit =
  | { kind: "none" }
  | { kind: "unguided"; drift_arcsec_per_s: number; max_trail_px: number; pixel_scale_arcsec: number }
  | { kind: "guided"; max_exposure_s: number };

export interface ExposureInput {
  sky: SkyBackground;
  read_noise_e: number;
  swamp_factor?: number;
  tracking: TrackingLimit;
}

export interface ExposurePlan {
  sky_flux_e_per_px_s: number;
  sky_limited_s: number;
  tracking_limit_s: number | null;
  recommended_s: number;
  suggested_s: number;
  limited_by: "sky_noise" | "tracking";
  sky_e_per_sub: number;
  read_noise_penalty_pct: number;
}

export type VisibilityTarget = Equatorial | { name: string };

export const skyApi = {
  night: (site: Site, date: string) => request<NightTwilight>("POST", "/sky/night", { site, date }),
  visibility: (site: Site, date: string, target: VisibilityTarget, options?: VisibilityOptions) =>
    request<VisibilityResponse>("POST", "/sky/visibility", { site, date, ...target, options: options ?? {} }),
  search: (q: string, limit = 12) => request<CatalogObject[]>("GET", `/catalog/search${query({ q, limit })}`),
  fov: (width_px: number, height_px: number, pixel_um: number, focal_mm: number) =>
    request<FieldOfView>("POST", "/sky/fov", { width_px, height_px, pixel_um, focal_mm }),
  exposure: (input: ExposureInput) => request<ExposurePlan>("POST", "/sky/exposure", input),
  solver: () => request<{ available: boolean; name?: string }>("GET", "/solve"),
};

export interface RiseTransitSet {
  status: "rises_and_sets" | "circumpolar" | "never_rises";
  rise: string | null;
  transit: string | null;
  transit_altitude_deg: number | null;
  set: string | null;
}

// ---------------------------------------------------------------------------------------------
// Plate solving, framing, polar alignment
// ---------------------------------------------------------------------------------------------

/** Prior knowledge for the solver (astro-solve `SolveHint`). */
export interface SolveHint {
  ra_deg?: number | null;
  dec_deg?: number | null;
  /** Search radius around the hint (degrees); blind if no position. */
  radius_deg?: number | null;
  fov_height_deg?: number | null;
  scale_arcsec?: number | null;
  /** 0 = solver default. */
  downsample?: number;
}

/** Solved pointing (astro-solve `WcsSummary`). Positions are J2000. */
export interface WcsSummary {
  ra_deg: number;
  dec_deg: number;
  /** Arcseconds per pixel. */
  scale_arcsec: number;
  /** Position angle of the image's "up" direction, degrees east of north, [0, 360). */
  rotation_deg: number;
  flipped: boolean;
  width_deg: number;
  height_deg: number;
}

export interface Solution {
  wcs: { crval: [number, number]; crpix: [number, number]; cd: [[number, number], [number, number]]; sip: unknown };
  summary: WcsSummary;
  solver: string;
  seconds: number;
}

export interface FramingOffset {
  distance_deg: number;
  /** Positive = move east (on-sky degrees). */
  east_deg: number;
  /** Positive = move north. */
  north_deg: number;
  /** Positive = rotate the image clockwise on screen. */
  rotate_deg: number;
  within_tolerance: boolean;
  instructions: string[];
}

/** One solved frame: apparent RA/Dec of date (degrees) and local sidereal time (hours). */
export interface PolarPoint {
  ra_deg: number;
  dec_deg: number;
  lst_hours: number;
}

/** A plate solution as solved (J2000) with the frame time; the server applies precession,
 *  nutation, aberration and apparent sidereal time. */
export interface SolvedPoint {
  ra_j2000_deg: number;
  dec_j2000_deg: number;
  /** RFC 3339 UTC time of mid-exposure. */
  utc: string;
  /** Site longitude, east positive. */
  lon_deg: number;
}

export type PolarInput = PolarPoint | SolvedPoint;

export type PoleTarget = "refracted" | "true";

export interface PolarError {
  axis_alt_deg: number;
  axis_az_deg: number;
  /** Positive: the axis points too high. */
  alt_error_arcmin: number;
  /** Positive: the axis points east of the pole. */
  az_error_arcmin: number;
  total_arcmin: number;
  rotation_span_deg: number;
  instructions: string[];
}

export interface ExposeRequest {
  duration_s: number;
  kind: FrameKind;
  iso?: number;
  gain?: number;
  object?: string;
  save?: boolean;
  /** Subfolder of the capture folder (e.g. `align`). */
  folder?: string;
}

export const solveApi = {
  info: () => request<{ available: boolean; name?: string }>("GET", "/solve"),
  /** Stop the running solve (404 when none is running). */
  cancel: () => request<unknown>("POST", "/solve/cancel"),
  solve: (path: string, hint: SolveHint, save = false) => request<Solution>("POST", "/solve", { path, hint, save }),
  framing: (
    current: WcsSummary,
    target_ra_deg: number,
    target_dec_deg: number,
    target_rotation_deg: number | null,
    tolerance_arcmin: number,
  ) =>
    request<FramingOffset>("POST", "/solve/framing", {
      current,
      target_ra_deg,
      target_dec_deg,
      target_rotation_deg,
      tolerance_arcmin,
    }),
  threePoint: (points: [PolarInput, PolarInput, PolarInput], lat_deg: number, target: PoleTarget) =>
    request<PolarError>("POST", "/polar/three-point", { points, lat_deg, target }),
  refine: (previous: PolarError, last: PolarInput, now: PolarInput, lat_deg: number, target: PoleTarget, tracking: boolean) =>
    request<PolarError>("POST", "/polar/refine", { previous, last, now, lat_deg, target, tracking }),
  expose: (camera: string, r: ExposeRequest) => request<FrameSummary>("POST", `/cameras/${camera}/expose`, r),
};

// ---------------------------------------------------------------------------------------------
// Device pairing and settings
// ---------------------------------------------------------------------------------------------

export interface PairedDevice {
  id: string;
  name: string;
  created: string;
  last_seen: string | null;
}

export interface PairStatus {
  auth_enabled: boolean;
  /** This browser may use the API (local, or a paired device). */
  authorized: boolean;
  /** This browser runs on the laptop (loopback). */
  local: boolean;
  device?: PairedDevice | null;
  tls: boolean;
  /** CA fingerprint, when the server reports it publicly (not yet). */
  cert_fingerprint?: string | null;
}

export interface PairingUrl {
  host: string;
  url: string;
  qr_svg: string | null;
}

export interface PairingStart {
  /** `ABCD-EFGH`. */
  code: string;
  expires_at: string;
  urls: PairingUrl[];
  tls: boolean;
  cert_fingerprint: string | null;
  lan_listening: boolean;
  /** SHA-256 of the server certificate (pin it for desktop sync over HTTPS). */
  server_fingerprint?: string | null;
}

export type NotifyLevel = "info" | "warning" | "critical";

export interface NotifyConfig {
  ntfy?: { server: string; topic: string; token?: string } | null;
  webhook?: { url: string } | null;
  min_level: NotifyLevel;
}

export const pairApi = {
  status: () => request<PairStatus>("GET", "/pair/status"),
  start: (host?: string) => request<PairingStart>("POST", "/pair/start", host ? { host } : {}),
  cancel: () => request<unknown>("POST", "/pair/cancel"),
  redeem: (code: string, name: string) => request<{ device: PairedDevice; token: string }>("POST", "/pair", { code, name }),
  devices: () => request<PairedDevice[]>("GET", "/pair/devices"),
  revoke: (id: string) => request<unknown>("DELETE", `/pair/devices/${encodeURIComponent(id)}`),
  caUrl: "/api/v1/pair/ca.crt",
};

export const settingsApi = {
  notify: () => request<NotifyConfig>("GET", "/settings/notify"),
  setNotify: (c: NotifyConfig) => request<NotifyConfig>("PUT", "/settings/notify", c),
  testNotify: () => request<{ ok: boolean; errors: string[] }>("POST", "/settings/notify/test"),
};

// ---------------------------------------------------------------------------------------------
// Publishing, sync and archive
// ---------------------------------------------------------------------------------------------

export type PublishDestination =
  | { kind: "local_dir"; path: string }
  | { kind: "sftp"; host: string; port?: number; user: string; remote_dir: string; identity_file?: string | null };

export interface NamedDestination {
  name: string;
  destination: PublishDestination;
}

export interface PublishOptions {
  gallery_title: string;
  public_base_url?: string | null;
  webhook_url?: string | null;
  write_index_html: boolean;
  sftp_program: string;
}

export interface PublishSettings {
  destinations: NamedDestination[];
  options: PublishOptions;
  author?: string | null;
}

export interface CardGear {
  camera?: string | null;
  telescope?: string | null;
  mount?: string | null;
  filter?: string | null;
  guiding?: string | null;
  other: string[];
}

export interface LightGroup {
  count: number;
  exposure_s: number;
  filter?: string | null;
  gain?: string | null;
}

export interface AcquisitionCard {
  title: string;
  target: string;
  ra_deg?: number | null;
  dec_deg?: number | null;
  gear: CardGear;
  lights: LightGroup[];
  total_integration_s?: number | null;
  dates: string[];
  site?: string | null;
  bortle?: number | null;
  guide_rms_arcsec?: number | null;
  processing: string[];
  author?: string | null;
  notes?: string | null;
}

export interface ImageMetadata {
  title?: string;
  description?: string | null;
  artist?: string | null;
  copyright?: string | null;
}

export interface PublishRequest {
  image: string;
  card: AcquisitionCard;
  slug?: string;
  metadata?: ImageMetadata;
  destination_name?: string;
  destination?: PublishDestination;
  bundle_only?: boolean;
  annotate?: boolean;
}

export type PublishProgress =
  | { stage: string; message: string; done?: undefined; total?: undefined }
  | { stage: "prepare" | "upload" | "index" | "webhook" | "done"; done: number; total: number; message: string };

export interface PublishReport {
  slug: string;
  /** The image in the gallery viewer (`<base>/#<slug>`). */
  url: string | null;
  /** The bundle folder (`<base>/<slug>/`). */
  bundle_url?: string | null;
  files: number;
  gallery_entries: number;
  wrote_index_html: boolean;
  webhook_error: string | null;
}

export type PublishDone =
  | { ok: true; result: { slug: string; bundle: string; uploaded: boolean; report?: PublishReport } }
  | { ok: false; error: string };

/** `astro-app/gallery-image@1` (fields the UI uses). */
export interface GalleryImage {
  schema: string;
  slug: string;
  title: string;
  date?: string | null;
  target?: string | null;
  integration?: { total_s: number; total: string; frames: number } | null;
  width: number;
  height: number;
  files: { name: string; role: string; bytes: number }[];
  created?: string;
}

export const publishApi = {
  settings: () => request<PublishSettings>("GET", "/settings/publish"),
  setSettings: (s: PublishSettings) => request<PublishSettings>("PUT", "/settings/publish", s),
  card: (r: { stack?: string; recipe?: unknown; image?: string }) => request<AcquisitionCard>("POST", "/publish/card", r),
  start: (r: PublishRequest) => request<{ started: boolean }>("POST", "/publish", r),
  status: () => request<{ running: boolean; bundles: { path: string; image: GalleryImage }[] }>("GET", "/publish"),
  cancel: () => request<unknown>("POST", "/publish/cancel"),
};

export interface SyncPullRequest {
  url: string;
  token?: string;
  pinned_cert_sha256?: string;
  since?: string;
  target?: string;
  calibration?: boolean;
  overwrite_metadata?: boolean;
  dry_run?: boolean;
}

export interface SyncProgress {
  files_done: number;
  files_total: number;
  bytes_done: number;
  bytes_total: number;
  current: string;
}

export interface SyncReport {
  listed: number;
  downloaded: number;
  resumed: number;
  bytes: number;
  present: number;
  present_elsewhere: number;
  kept_local: string[];
  failed: [string, string][];
  indexed: number;
  cancelled: boolean;
}

export interface ArchiveReport {
  moved: number;
  unchanged: number;
  bytes: number;
  failed: [string, string][];
  cancelled: boolean;
}

export type SyncDone = { ok: true; report: SyncReport } | { ok: false; error: string };
export type ArchiveDone =
  | { ok: true; target_id: number; report: ArchiveReport }
  | { ok: false; target_id: number; error: string };

export interface ManifestEntry {
  path: string;
  size: number;
  role: string;
  kind?: FrameKind | null;
  target?: string | null;
  session?: string | null;
  night?: string | null;
}

export const syncApi = {
  preview: (r: SyncPullRequest) =>
    request<{ files: number; bytes: number; manifest: { files: ManifestEntry[]; library_id: string } }>("POST", "/sync/pull", {
      ...r,
      dry_run: true,
    }),
  pull: (r: SyncPullRequest) => request<{ started: boolean }>("POST", "/sync/pull", { ...r, dry_run: false }),
  status: () =>
    request<{
      running: boolean;
      last: { kind: "sync"; result: SyncDone } | { kind: "archive"; result: ArchiveDone } | null;
    }>("GET", "/sync/status"),
  cancel: () => request<unknown>("POST", "/sync/cancel"),
  archive: (targetId: number, archive_root: string, copy: boolean) =>
    request<{ started: boolean }>("POST", `/library/targets/${targetId}/archive`, { archive_root, copy }),
  restore: (targetId: number) => request<{ started: boolean }>("POST", `/library/targets/${targetId}/restore`),
};
