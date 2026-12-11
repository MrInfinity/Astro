// Client for /nightscape/* (astro-nightscape).
import { ApiError, request } from "../../api";

export interface HorizonPolyline {
  schema?: string;
  width: number;
  height: number;
  points: [number, number][];
}

export type MaskSource =
  | { mode: "auto" }
  | { mode: "image"; path: string }
  | { mode: "horizon"; path: string }
  | { mode: "points"; horizon: HorizonPolyline };

export interface NightscapeOptions {
  lights: string[];
  darks?: string[];
  flats?: string[];
  bias?: string[];
  mask: MaskSource;
  feather_px: number;
  foreground?: "mean" | "median";
  foreground_frame?: string | null;
  output: string;
  write_layers?: boolean;
  min_group_frames?: number;
}

export interface NightscapeProgress {
  stage: string;
  fraction: number;
  message: string;
}

export interface AlignSummary {
  inliers: number;
  rms_px: number;
  rms_homography_px: number;
  distortion_grid: boolean;
  rotation_deg: number;
  chained: boolean;
}

export interface FrameReport {
  path: string;
  group: number | null;
  stars: number;
  sky_stars: number;
  in_sky_stack: boolean;
  in_foreground_stack: boolean;
  registration: AlignSummary | null;
  reason: string | null;
}

export interface SkyQuality {
  stars: number;
  fwhm_px: number;
  eccentricity: number;
}

export interface NightscapeReport {
  output: string;
  mask_output: string;
  sky_output: string | null;
  foreground_output: string | null;
  width: number;
  height: number;
  reference: number;
  groups: number[][];
  group: number;
  frames: FrameReport[];
  sky_frames: number;
  foreground_frames: number;
  sky_fraction: number;
  total_exposure_s: number;
  reference_quality: SkyQuality;
  result_quality: SkyQuality;
  seconds: number;
}

export type NightscapeDone =
  | { ok: true; report: NightscapeReport }
  | { ok: false; error: string; cancelled?: boolean };

export interface MaskPreviewInfo {
  width: number;
  height: number;
  frame_width: number;
  frame_height: number;
  horizon: HorizonPolyline | null;
  frames_used: number[];
  groups: number[][];
}

/** POST returning a JPEG; the preview facts come in the `x-nightscape-preview` header. */
async function maskPreview(body: unknown): Promise<{ url: string; info: MaskPreviewInfo }> {
  let res: Response;
  try {
    res = await fetch("/api/v1/nightscape/mask-preview", {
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
  const info = JSON.parse(res.headers.get("x-nightscape-preview") ?? "{}") as MaskPreviewInfo;
  return { url: URL.createObjectURL(await res.blob()), info };
}

export const nightscapeApi = {
  stack: (o: NightscapeOptions) => request<{ started: boolean }>("POST", "/nightscape/stack", o),
  status: () => request<{ running: boolean; last: NightscapeDone | null }>("GET", "/nightscape/status"),
  cancel: () => request<unknown>("POST", "/nightscape/cancel"),
  maskPreview: (lights: string[], mask: MaskSource, overlay: boolean, max_dim = 1200) =>
    maskPreview({ lights, mask, overlay, max_dim }),
};
