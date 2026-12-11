// Client for astrod's planetary endpoints (/api/v1/planetary/*).
import { ApiError, request } from "../../api";

export type SceneMode = "auto" | "planet" | "surface";
export type Keep = { percent: number } | { count: number };
export type Rejection = { method: "none" } | { method: "sigma"; kappa: number };

export interface WaveletParams {
  /** Gain per layer, finest first (1 = unchanged). */
  gains: number[];
  /** Denoise threshold per layer in noise σ (0 = off; the last value repeats). */
  denoise: number[];
}

export interface PlanetaryOptions {
  input: string;
  /** Stacked FITS/XISF; `<input>_stack.fits` when empty. */
  output?: string;
  /** Sharpened PNG/TIFF/JPEG preview. */
  preview?: string | null;
  keep?: Keep;
  mode?: SceneMode;
  ap?: { size: number; search?: number; min_coverage?: number; min_contrast?: number; min_psr?: number };
  local_selection?: boolean;
  reference_frames?: number;
  rejection?: Rejection;
  sharpen?: WaveletParams;
  debayer?: boolean;
  first?: number;
  last?: number;
}

export type Stage = "open" | "analyse" | "align" | "reference" | "measure" | "stack" | "reject" | "sharpen" | "write";

export interface PlanetaryProgress {
  stage: Stage;
  done: number;
  total: number;
  message: string;
}

export interface PlanetaryReport {
  input: string;
  output: string;
  preview: string | null;
  width: number;
  height: number;
  channels: number;
  mode: SceneMode;
  frames_total: number;
  frames_analysed: number;
  frames_stacked: number;
  frames_unaligned: number;
  best_frame: number;
  quality: number[];
  reference_frames: number;
  alignment_points: { x: number; y: number }[];
  ap_valid_fraction: number;
  rejected_fraction: number;
  elapsed_s: number;
}

export type PlanetaryDone =
  | { ok: true; report: PlanetaryReport }
  | { ok: false; error: string; cancelled?: boolean };

export interface SourceInfo {
  kind: "ser" | "folder";
  frames: number;
  width: number;
  height: number;
  channels: number;
  cfa: string | null;
  bit_depth: number | null;
  timestamps: boolean;
  instrument: string | null;
}

/** POST returning a JPEG, as an object URL (revoke it when replaced). */
async function postImage(path: string, body: unknown): Promise<string> {
  let res: Response;
  try {
    res = await fetch(`/api/v1${path}`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify(body),
    });
  } catch (e) {
    throw new ApiError(0, `cannot reach astrod: ${e instanceof Error ? e.message : String(e)}`);
  }
  if (!res.ok) {
    const text = await res.text();
    let msg = text.trim().slice(0, 500) || `${res.status} ${res.statusText}`;
    try {
      msg = (JSON.parse(text) as { error?: string }).error ?? msg;
    } catch {
      /* plain text */
    }
    throw new ApiError(res.status, msg);
  }
  return URL.createObjectURL(await res.blob());
}

export const planetaryApi = {
  stack: (o: PlanetaryOptions) => request<{ started: boolean; output: string }>("POST", "/planetary/stack", o),
  status: () => request<{ running: boolean; last: PlanetaryDone | null }>("GET", "/planetary/status"),
  cancel: () => request<unknown>("POST", "/planetary/cancel"),
  inspect: (path: string) => request<SourceInfo>("POST", "/planetary/inspect", { path }),
  frameUrl: (path: string, index: number, max_dim = 1200) => postImage("/planetary/preview-frame", { path, index, max_dim }),
  sharpenUrl: (path: string, p: WaveletParams, save?: string, max_dim = 1600) =>
    postImage("/planetary/sharpen", { path, gains: p.gains, denoise: p.denoise, max_dim, save: save || undefined }),
};
