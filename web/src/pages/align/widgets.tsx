import type { WcsSummary } from "../../api";
import { api } from "../../api";
import { formatDec, formatRa } from "../plan/coords";
import { angle, DEV, useTicker, type CameraCtl, type Shot, type SolveFailure } from "./shared";

/** Camera status, exposure fields and the current phase. */
export function CameraBar({ cam, simulate }: { cam: CameraCtl; simulate: boolean }) {
  const { camera, connected, exposure, setExposure, phase, solver } = cam;
  const now = useTicker(phase.kind !== "idle");
  return (
    <div className="align-camera">
      <div className="row">
        <label>
          Exposure (s)
          <input
            type="number"
            inputMode="decimal"
            min={0.1}
            step={1}
            value={exposure.duration_s}
            onChange={(e) =>
              Number.isFinite(e.target.valueAsNumber) && setExposure({ ...exposure, duration_s: e.target.valueAsNumber })
            }
          />
        </label>
        <label>
          ISO
          <input
            type="number"
            inputMode="numeric"
            min={100}
            step={100}
            value={exposure.iso}
            placeholder="camera"
            onChange={(e) =>
              setExposure({ ...exposure, iso: Number.isFinite(e.target.valueAsNumber) ? e.target.valueAsNumber : "" })
            }
          />
        </label>
        {camera && !connected && !simulate && (
          <button className="big" onClick={() => void cam.connect()}>
            Connect {camera.name}
          </button>
        )}
      </div>
      <p className="small muted">
        {simulate
          ? "Dev mode: simulated solutions, no camera or solver used."
          : camera
            ? `${camera.name} · ${connected ? "connected" : "not connected"}`
            : "No camera found."}
        {!simulate && solver && (solver.available ? ` · solver: ${solver.name ?? "ready"}` : " · no plate solver configured")}
      </p>
      {phase.kind === "exposing" && (
        <p className="align-phase" aria-live="polite">
          Exposing… {Math.max(0, Math.ceil((phase.until - now) / 1000))} s
        </p>
      )}
      {phase.kind === "solving" && (
        <p className="align-phase" aria-live="polite">
          Solving… {Math.floor((now - phase.since) / 1000)} s
          {!simulate && (
            <button className="ghost small-btn cancel-solve" onClick={() => void cam.cancelSolve()}>
              Cancel solve
            </button>
          )}
        </p>
      )}
    </div>
  );
}

export function SetupHint() {
  return (
    <div className="small">
      <p>Plate solving needs ASTAP and a star database on the machine running astrod:</p>
      <ol>
        <li>
          Install <strong>ASTAP</strong> (hnsky.org/astap.htm) — astrod looks on PATH and in{" "}
          <code>C:\Program Files\astap</code>, or start it with <code>--astap &lt;path&gt;</code>.
        </li>
        <li>
          Install the <strong>D50</strong> star database into the ASTAP folder (suits the RedCat's 5.3° × 3.6° field; use
          W08 for lenses below ~50 mm).
        </li>
        <li>Restart astrod. See docs/M4.md.</li>
      </ol>
    </div>
  );
}

const FAILURE_TITLE: Record<SolveFailure["kind"], string> = {
  no_solver: "No plate solver configured",
  no_solution: "No solution",
  cancelled: "Solve cancelled",
  timeout: "Solver timed out",
  camera: "Camera error",
  file: "Could not read the frame",
  other: "Error",
};

const FAILURE_TIP: Partial<Record<SolveFailure["kind"], string>> = {
  no_solution:
    "Check focus, that stars are visible (longer exposure or higher ISO), and that the gear on the Plan page matches the camera and lens.",
  timeout: "Give a closer hint (pick the target you are pointing at), check focus, or try a longer exposure.",
};

export function FailureBox({ failure, onDismiss }: { failure: SolveFailure; onDismiss?: () => void }) {
  return (
    <div className={`align-failure ${failure.kind === "no_solver" ? "setup" : ""}`} role="alert">
      <strong>{FAILURE_TITLE[failure.kind]}</strong>
      <div className="small">{failure.message}</div>
      {FAILURE_TIP[failure.kind] && <p className="small">{FAILURE_TIP[failure.kind]}</p>}
      {failure.kind === "no_solver" && <SetupHint />}
      {failure.kind === "no_solver" && !DEV && (
        <p className="small muted">
          To try the screens without a solver, open the page with <code>?dev=1</code> and switch on simulated solutions.
        </p>
      )}
      {onDismiss && (
        <button className="ghost small-btn" onClick={onDismiss}>
          Dismiss
        </button>
      )}
    </div>
  );
}

/** Solved pointing in a compact grid. */
export function SolutionFacts({ shot }: { shot: Shot }) {
  const s = shot.summary;
  return (
    <dl className="facts align-facts">
      <div>
        <dt>RA (J2000)</dt>
        <dd>{formatRa(s.ra_deg)}</dd>
      </div>
      <div>
        <dt>Dec (J2000)</dt>
        <dd>{formatDec(s.dec_deg)}</dd>
      </div>
      <div>
        <dt>Scale</dt>
        <dd>{s.scale_arcsec.toFixed(2)}″/px</dd>
      </div>
      <div>
        <dt>Rotation</dt>
        <dd>{s.rotation_deg.toFixed(1)}°</dd>
      </div>
      <div>
        <dt>Field</dt>
        <dd>
          {angle(s.width_deg, 2)} × {angle(s.height_deg, 2)}
        </dd>
      </div>
      <div>
        <dt>Mirrored</dt>
        <dd>{s.flipped ? "yes" : "no"}</dd>
      </div>
      <div>
        <dt>Solved</dt>
        <dd>
          {new Date(shot.time).toLocaleTimeString()} · {shot.seconds.toFixed(1)} s{shot.simulated ? " (sim)" : ""}
        </dd>
      </div>
    </dl>
  );
}

export function FrameThumb({ shot }: { shot: Shot }) {
  if (!shot.frame) return null;
  return (
    <figure className="align-thumb">
      <img src={api.lastJpegUrl(shot.frame.camera, shot.frame.seq)} alt={`Frame ${shot.frame.seq}`} />
      {shot.path && <figcaption className="small muted path">{shot.path}</figcaption>}
    </figure>
  );
}

interface Rect {
  /** Centre offset from the target: on-sky degrees east / north. */
  e: number;
  n: number;
  w: number;
  h: number;
  /** Position angle of image "up", degrees east of north. */
  pa: number;
}

/** Corners in display units: north up, east left (as the sky looks), SVG y down. */
function corners(r: Rect): string {
  const t = (r.pa * Math.PI) / 180;
  const up = [-Math.sin(t), -Math.cos(t)];
  const right = [-up[1], up[0]]; // 90° clockwise of up on screen
  const cx = -r.e;
  const cy = -r.n;
  const pts = [
    [-1, -1],
    [1, -1],
    [1, 1],
    [-1, 1],
  ].map(([sx, sy]) => [
    cx + (sx * r.w) / 2 * right[0] - (sy * r.h) / 2 * up[0],
    cy + (sx * r.w) / 2 * right[1] - (sy * r.h) / 2 * up[1],
  ]);
  return pts.map((p) => p.map((v) => v.toFixed(4)).join(",")).join(" ");
}

function upMark(r: Rect): string {
  const t = (r.pa * Math.PI) / 180;
  const up = [-Math.sin(t), -Math.cos(t)];
  const right = [-up[1], up[0]];
  const cx = -r.e + (up[0] * r.h) / 2;
  const cy = -r.n + (up[1] * r.h) / 2;
  const s = Math.min(r.w, r.h) * 0.12;
  return [
    [cx + right[0] * s, cy + right[1] * s],
    [cx - right[0] * s, cy - right[1] * s],
    [cx + up[0] * s * 1.2, cy + up[1] * s * 1.2],
  ]
    .map((p) => p.map((v) => v.toFixed(4)).join(","))
    .join(" ");
}

/** Target frame (dashed) vs current frame on a north-up, east-left tangent plane. */
export function SkyDiagram({
  current,
  east,
  north,
  targetSize,
  targetPa,
}: {
  current: WcsSummary;
  /** Move needed to reach the target (from `/solve/framing`). */
  east: number;
  north: number;
  targetSize: [number, number];
  targetPa: number;
}) {
  const cur: Rect = { e: -east, n: -north, w: current.width_deg, h: current.height_deg, pa: current.rotation_deg };
  const tgt: Rect = { e: 0, n: 0, w: targetSize[0], h: targetSize[1], pa: targetPa };
  const diag = Math.hypot(Math.max(cur.w, tgt.w), Math.max(cur.h, tgt.h)) / 2;
  const S = Math.max(diag + Math.hypot(east, north), diag) * 1.15;
  const sw = S / 120;
  return (
    <svg className="sky-diagram" viewBox={`${-S} ${-S} ${2 * S} ${2 * S}`} role="img" aria-label="Current frame versus target frame">
      <line x1={-S} x2={S} y1={0} y2={0} className="grid" strokeWidth={sw} />
      <line y1={-S} y2={S} x1={0} x2={0} className="grid" strokeWidth={sw} />
      <polygon points={corners(tgt)} className="target" strokeWidth={sw * 2.5} strokeDasharray={`${sw * 6} ${sw * 4}`} />
      <polygon points={upMark(tgt)} className="target-mark" />
      <polygon points={corners(cur)} className="current" strokeWidth={sw * 2.5} />
      <polygon points={upMark(cur)} className="current-mark" />
      <circle cx={-cur.e} cy={-cur.n} r={sw * 3} className="current-mark" />
      <line x1={-cur.e} y1={-cur.n} x2={0} y2={0} className="move" strokeWidth={sw * 2} />
      <text x={0} y={-S + sw * 14} className="compass" fontSize={sw * 11} textAnchor="middle">
        N
      </text>
      <text x={-S + sw * 8} y={sw * 4} className="compass" fontSize={sw * 11}>
        E
      </text>
    </svg>
  );
}

/** Tiny line chart of recent values (e.g. total polar error). */
export function Sparkline({ values, label }: { values: number[]; label: string }) {
  if (values.length < 2) return null;
  const w = 240;
  const h = 48;
  const max = Math.max(...values, 1);
  const pts = values.map((v, i) => `${(i / (values.length - 1)) * w},${h - 2 - (v / max) * (h - 6)}`).join(" ");
  return (
    <svg className="sparkline" viewBox={`0 0 ${w} ${h}`} preserveAspectRatio="none" role="img" aria-label={label}>
      <polyline points={pts} />
    </svg>
  );
}
