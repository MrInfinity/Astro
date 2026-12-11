// Types and client for the capture sequencer (`astro-app/sequence@1`, crates/astro-capture).
import { request, type FrameKind, type FrameQuality } from "../../api";

export const SEQUENCE_SCHEMA = "astro-app/sequence@1";

export interface Settle {
  pixels: number;
  time: number;
  timeout: number;
}

export interface ExposeSpec {
  kind?: FrameKind;
  exposure_s: number;
  iso?: number | null;
  gain?: number | null;
  count?: number;
}

export interface DitherSpec {
  amount_px: number;
  ra_only?: boolean | null;
  settle?: Settle;
}

export interface WaitSpec {
  until?: string | null;
  seconds?: number | null;
}

export type ConditionSpec =
  | { type: "count"; n: number; include_rejected?: boolean }
  | { type: "duration"; seconds: number }
  | { type: "altitude_below" | "altitude_above" | "sun_below" | "sun_above"; deg: number }
  | { type: "time"; utc: string }
  | { type: "forever" }
  | { type: "custom"; name: string; params?: unknown };

export interface RejectRules {
  enabled: boolean;
  baseline_frames: number;
  min_baseline: number;
  max_hfr_ratio: number | null;
  min_star_ratio: number | null;
  max_eccentricity: number | null;
  max_background_change: number | null;
  min_stars: number | null;
  reject_on_guide_loss: boolean;
}

export const DEFAULT_REJECT: RejectRules = {
  enabled: true,
  baseline_frames: 10,
  min_baseline: 3,
  max_hfr_ratio: 1.3,
  min_star_ratio: 0.5,
  max_eccentricity: 0.6,
  max_background_change: 0.5,
  min_stars: null,
  reject_on_guide_loss: true,
};

export type Instruction =
  | ({ type: "expose" } & ExposeSpec)
  | { type: "guide_start"; settle?: Settle; recalibrate?: boolean }
  | { type: "guide_stop" }
  | ({ type: "dither" } & DitherSpec)
  | ({ type: "wait" } & WaitSpec)
  | { type: "prompt"; message: string };

export interface TargetBlock {
  type: "target";
  name: string;
  ra_deg?: number | null;
  dec_deg?: number | null;
  instructions: Instruction[];
  loop_until: ConditionSpec;
  dither?: { every_n: number; amount_px: number; ra_only?: boolean | null; settle?: Settle } | null;
  auto_reject?: Partial<RejectRules>;
}

export interface CalibrationBlock {
  type: "calibration";
  name?: string | null;
  kind: FrameKind;
  count: number;
  exposure_s: number;
  iso?: number | null;
  gain?: number | null;
  prompt?: string | null;
}

export type Block = TargetBlock | CalibrationBlock | Instruction;

export interface Sequence {
  schema?: string;
  name: string;
  preconditions?: ConditionSpec[];
  blocks: Block[];
}

export type RunnerState =
  | { state: "idle" }
  | { state: "running"; block: number; block_name: string; instruction: number; activity: string }
  | { state: "paused"; reason: string }
  | { state: "waiting_for_user"; prompt: string }
  | { state: "waiting_for_guider"; reason: string }
  | { state: "stopping" }
  | { state: "finished"; outcome: "completed" | "aborted" }
  | { state: "failed"; error: string };

export function isActive(s: RunnerState): boolean {
  return ["running", "paused", "waiting_for_user", "waiting_for_guider", "stopping"].includes(s.state);
}

export interface ExposureInfo {
  block: number;
  frame: number;
  kind: string;
  duration_s: number;
  started: string;
}

export interface SequenceStatus {
  state: RunnerState;
  sequence?: Sequence;
  output?: string;
  log?: string;
  /** A pause is requested and takes effect before the next exposure. */
  pause_pending?: boolean;
  /** The exposure in progress, with the seconds left as the server counts them. */
  exposure?: { info: ExposureInfo; remaining_s: number } | null;
}

export interface SequenceProgress {
  sequence: string;
  block: number;
  block_count: number;
  block_name: string;
  frame: number;
  of: number | null;
  accepted: number;
  rejected: number;
  elapsed_s: number;
  block_elapsed_s: number;
  eta_s: number | null;
}

export interface GuideSummary {
  rms_arcsec: number | null;
  ra_arcsec: number | null;
  dec_arcsec: number | null;
  rms_px: number;
  steps: number;
  star_lost: boolean;
}

export interface FrameRecord {
  path: string;
  sidecar: string;
  kind: FrameKind;
  sequence: string;
  block: number;
  target: string | null;
  index: number;
  utc: string;
  exposure_s: number;
  iso: number | null;
  gain: number | null;
  guide: GuideSummary | null;
  quality: FrameQuality | null;
  median_adu: number;
  /** Image size (newer servers). */
  width?: number;
  height?: number;
  accepted: boolean;
  reason: string | null;
  reasons: unknown[];
}

/** A sequencer `FrameRecord` (event `sequence.frame`; older servers sent it as `frame.captured`). */
export function isFrameRecord(v: unknown): v is FrameRecord {
  return typeof v === "object" && v !== null && "sidecar" in v && "accepted" in v;
}

export type AlertLevel = "info" | "warning" | "critical";

export interface Alert {
  level: AlertLevel;
  kind: string;
  message: string;
  key: string;
}

export interface DitherReport {
  amount_px: number;
  ra_only: boolean;
  ok: boolean;
  error: string | null;
}

export interface LogLine {
  level: "debug" | "info" | "warn" | "error";
  message: string;
}

/** A session-log / WebSocket event of the sequencer. */
export type CaptureEvent =
  | { type: "sequence.state"; ts: string; data: { state: RunnerState; previous: RunnerState } }
  | { type: "sequence.progress"; ts: string; data: SequenceProgress }
  | { type: "sequence.frame" | "frame.captured"; ts: string; data: FrameRecord }
  | { type: "sequence.analyzed"; ts: string; data: unknown }
  | { type: "guide.dither"; ts: string; data: DitherReport }
  | { type: "alert"; ts: string; data: Alert }
  | { type: "log"; ts: string; data: LogLine };

export interface StartRequest {
  sequence: Sequence;
  site?: { lat_deg: number; lon_deg: number };
  camera?: string;
}

export interface Roi {
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface BahtinovResult {
  angles_deg: [number, number, number];
  offset_px: number;
  focus_error_px: number;
  intersection: [number, number];
}

export const sequenceApi = {
  status: () => request<SequenceStatus>("GET", "/sequence"),
  example: () => request<Sequence>("GET", "/sequence/example"),
  start: (r: StartRequest) => request<{ started: boolean; output: string }>("POST", "/sequence/start", r),
  pause: () => request<RunnerState>("POST", "/sequence/pause"),
  resume: () => request<RunnerState>("POST", "/sequence/resume"),
  abort: () => request<RunnerState>("POST", "/sequence/abort"),
  skip: () => request<RunnerState>("POST", "/sequence/skip"),
  log: () => request<CaptureEvent[]>("GET", "/sequence/log"),
  validate: (sequence: unknown) =>
    request<{ valid: boolean; errors: string[] }>("POST", "/sequence/validate", { sequence }),
  bahtinov: (path: string, roi: Roi) => request<BahtinovResult>("POST", "/focus/bahtinov", { path, roi }),
};
