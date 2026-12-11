// Shared state for the Align page: site, gear-derived solve hints, the camera and take-and-solve.
import { useCallback, useEffect, useRef, useState } from "react";
import {
  ApiError,
  api,
  errorText,
  solveApi,
  type Device,
  type FrameSummary,
  type SolveHint,
  type Solution,
  type WcsSummary,
} from "../../api";
import { useServerEvent } from "../../events";
import { parseTime } from "../../format";
import { EXAMPLE_SITE, loadCurrentSiteName, loadGear, loadSites, type Gear, type SavedSite } from "../../sites";

/** `?dev=1` in the page URL enables simulated solutions for testing without a solver. */
export const DEV = new URLSearchParams(location.search).get("dev") === "1";

export function currentSite(): { site: SavedSite; example: boolean } {
  const sites = loadSites();
  const name = loadCurrentSiteName();
  const site = sites.find((s) => s.name === name) ?? sites[0];
  return site ? { site, example: false } : { site: EXAMPLE_SITE, example: true };
}

/** Pixel scale and field from the Plan page's gear (same formula as `/sky/fov`). */
export function gearField(g: Gear = loadGear()) {
  const scale = (206.265 * g.pixel_um) / g.focal_mm;
  return {
    scale_arcsec: scale,
    width_deg: (scale * g.width_px) / 3600,
    height_deg: (scale * g.height_px) / 3600,
  };
}

export function hintAt(ra: number | null, dec: number | null, radius: number | null): SolveHint {
  const f = gearField();
  const ok = Number.isFinite(f.scale_arcsec) && f.scale_arcsec > 0;
  return {
    ra_deg: ra,
    dec_deg: dec,
    radius_deg: ra === null ? null : radius,
    fov_height_deg: ok ? f.height_deg : null,
    scale_arcsec: ok ? f.scale_arcsec : null,
  };
}

/** Why a solve failed, classified for the UI. */
export interface SolveFailure {
  kind: "no_solver" | "no_solution" | "timeout" | "cancelled" | "camera" | "file" | "other";
  message: string;
}

export function classify(e: unknown, stage: "expose" | "solve"): SolveFailure {
  const message = errorText(e);
  if (stage === "expose") return { kind: "camera", message };
  if (e instanceof ApiError) {
    // Server errors carry a machine-readable kind; fall back to the status for older servers.
    const kind = (e.details as { kind?: string } | undefined)?.kind;
    switch (kind) {
      case "bad_path":
        return { kind: "file", message };
      case "no_solver":
      case "no_solution":
      case "timeout":
      case "cancelled":
        return { kind, message };
      case "solver_error":
      case "write_failed":
        return { kind: "other", message };
    }
    if (e.status === 503) return { kind: "no_solver", message };
    if (e.status === 422) return { kind: /timed out/i.test(message) ? "timeout" : "no_solution", message };
    if (e.status === 400) return { kind: "file", message };
  }
  return { kind: "other", message };
}

export interface Shot {
  summary: WcsSummary;
  /** Mid-exposure time (ISO). */
  time: string;
  path: string | null;
  frame?: FrameSummary;
  solver: string;
  seconds: number;
  simulated?: boolean;
}

export interface ExposureSettings {
  duration_s: number;
  iso: number | "";
}

const EXP_KEY = "align.exposure";

function loadExposure(): ExposureSettings {
  try {
    return { duration_s: 5, iso: 1600, ...(JSON.parse(localStorage.getItem(EXP_KEY) ?? "{}") as object) };
  } catch {
    return { duration_s: 5, iso: 1600 };
  }
}

export type Phase = { kind: "idle" } | { kind: "exposing"; until: number } | { kind: "solving"; since: number };

/** The first camera, its connection, and one take-and-solve at a time. */
export function useCamera() {
  const [devices, setDevices] = useState<Device[]>([]);
  const [exposure, setExposureState] = useState<ExposureSettings>(loadExposure);
  const [phase, setPhase] = useState<Phase>({ kind: "idle" });
  const [solver, setSolver] = useState<{ available: boolean; name?: string }>();
  const [lastFrame, setLastFrame] = useState<FrameSummary>();
  const busy = useRef(false);

  const refresh = useCallback(() => {
    api.devices().then(setDevices, () => undefined);
  }, []);
  useEffect(() => {
    refresh();
    solveApi.info().then(setSolver, () => undefined);
  }, [refresh]);
  useServerEvent("device.state", refresh);
  useServerEvent("hello", refresh);

  const setExposure = (e: ExposureSettings) => {
    setExposureState(e);
    localStorage.setItem(EXP_KEY, JSON.stringify(e));
  };

  const camera = devices.find((d) => d.kind === "camera");
  const connected = camera?.state.state === "connected" || camera?.state.state === "busy";

  /** Solve a file already on the server's disk. */
  const solveFile = useCallback(async (path: string, hint: SolveHint, time?: Date): Promise<Shot> => {
    setPhase({ kind: "solving", since: Date.now() });
    try {
      let sol: Solution;
      try {
        sol = await solveApi.solve(path, hint);
      } catch (e) {
        throw classify(e, "solve");
      }
      return {
        summary: sol.summary,
        time: (time ?? new Date()).toISOString(),
        path,
        solver: sol.solver,
        seconds: sol.seconds,
      };
    } finally {
      setPhase({ kind: "idle" });
    }
  }, []);

  /**
   * Expose, then solve the saved frame. With `sample`, skip both and return a simulated
   * solution (dev mode).
   */
  const takeAndSolve = useCallback(
    async (hint: SolveHint, object: string, sample?: (t: Date) => WcsSummary): Promise<Shot> => {
      if (busy.current) throw { kind: "other", message: "already busy" } satisfies SolveFailure;
      busy.current = true;
      try {
        if (sample) {
          setPhase({ kind: "solving", since: Date.now() });
          await new Promise((r) => setTimeout(r, 700));
          const t = new Date();
          return { summary: sample(t), time: t.toISOString(), path: null, solver: "simulated", seconds: 0.7, simulated: true };
        }
        if (!camera) throw { kind: "camera", message: "No camera found." } satisfies SolveFailure;
        // Don't spend an exposure when the solve is bound to fail.
        const info = await solveApi.info().catch(() => undefined);
        if (info) setSolver(info);
        if (info && !info.available)
          throw {
            kind: "no_solver",
            message: "astrod has no plate solver (install ASTAP or start astrod with --astap <path>).",
          } satisfies SolveFailure;
        const d = exposure.duration_s;
        const start = Date.now();
        setPhase({ kind: "exposing", until: start + d * 1000 });
        let frame: FrameSummary;
        try {
          frame = await solveApi.expose(camera.id, {
            duration_s: d,
            kind: "light",
            iso: exposure.iso === "" ? undefined : exposure.iso,
            object,
            save: true,
            folder: "align",
          });
        } catch (e) {
          setPhase({ kind: "idle" });
          throw classify(e, "expose");
        }
        setLastFrame(frame);
        if (!frame.path) {
          setPhase({ kind: "idle" });
          throw { kind: "file", message: "The server did not save the frame, so it cannot be solved." } satisfies SolveFailure;
        }
        // Mid-exposure: DATE-OBS (start) + half the exposure, else the local clock.
        const obs = frame.meta.date_obs ? parseTime(frame.meta.date_obs).getTime() : NaN;
        const mid = new Date((Number.isFinite(obs) ? obs : start) + ((frame.meta.exposure_s ?? d) * 1000) / 2);
        const shot = await solveFile(frame.path, hint, mid);
        return { ...shot, frame };
      } finally {
        busy.current = false;
        setPhase({ kind: "idle" });
      }
    },
    [camera, exposure, solveFile],
  );

  const connect = async () => {
    if (camera) await api.connect(camera.id);
    refresh();
  };

  /** Stop a running solve (no-op when none is running). */
  const cancelSolve = () => solveApi.cancel().then(
    () => undefined,
    () => undefined,
  );

  return { camera, connected, exposure, setExposure, phase, solver, lastFrame, takeAndSolve, solveFile, connect, cancelSolve };
}

export type CameraCtl = ReturnType<typeof useCamera>;

export function isFailure(e: unknown): e is SolveFailure {
  return typeof e === "object" && e !== null && "kind" in e && "message" in e;
}

export function asFailure(e: unknown): SolveFailure {
  return isFailure(e) ? e : { kind: "other", message: errorText(e) };
}

/** Seconds ticking while a phase runs (for "Exposing 3 s…" / "Solving 12 s…"). */
export function useTicker(active: boolean): number {
  const [now, setNow] = useState(Date.now());
  useEffect(() => {
    if (!active) return;
    const t = window.setInterval(() => setNow(Date.now()), 250);
    return () => window.clearInterval(t);
  }, [active]);
  return now;
}

/** Hand-made session storage with a fallback. */
export function loadSession<T>(key: string, fallback: T): T {
  try {
    const v = sessionStorage.getItem(key);
    return v ? (JSON.parse(v) as T) : fallback;
  } catch {
    return fallback;
  }
}

/** Format an angle given in degrees as ° above 1°, else ′ (or ″ below 1′). */
export function angle(deg: number, digits = 1): string {
  const a = Math.abs(deg);
  if (a >= 1) return `${a.toFixed(digits)}°`;
  if (a * 60 >= 1) return `${(a * 60).toFixed(digits)}′`;
  return `${Math.round(a * 3600)}″`;
}
