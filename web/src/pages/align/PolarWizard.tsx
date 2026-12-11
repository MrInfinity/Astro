// Three-point polar alignment for an RA-only tracker (Star Adventurer), then live refinement.
import { useEffect, useRef, useState } from "react";
import { solveApi, type PolarError, type PolarInput, type SolvedPoint, type PoleTarget, type WcsSummary } from "../../api";
import { formatDec, formatRa } from "../plan/coords";
import {
  adjust,
  fromAltAz,
  lstHours,
  physicalToEquatorial,
  poleAltAz,
  precessToJ2000,
  rotate,
  toAltAz,
  type V3,
} from "./astro";
import { asFailure, currentSite, gearField, hintAt, loadSession, type CameraCtl, type Shot, type SolveFailure } from "./shared";
import { FailureBox, Sparkline } from "./widgets";

const STATE_KEY = "align.polar";
const SETTINGS_KEY = "align.polar.settings";
const SIM_KEY = "align.polar.sim";
const HISTORY = 40;

type FirstHint = "pole" | "target" | "blind";

interface Settings {
  pole: PoleTarget;
  tracking: boolean;
  first: FirstHint;
}

interface WizardState {
  shots: Shot[];
  points: PolarInput[];
  initial?: PolarError;
  error?: PolarError;
  /** Point the current error refers to (input to the next refinement). */
  last?: PolarInput;
  history: number[];
}

const EMPTY: WizardState = { shots: [], points: [], history: [] };

function loadSettings(): Settings {
  try {
    return { pole: "refracted", tracking: true, first: "pole", ...(JSON.parse(localStorage.getItem(SETTINGS_KEY) ?? "{}") as object) };
  } catch {
    return { pole: "refracted", tracking: true, first: "pole" };
  }
}

/** The solution as solved (J2000) with its mid-exposure time: the server converts it to the
 *  apparent place and sidereal time (precession, nutation, aberration). */
function pointOf(shot: Shot, lonDeg: number): SolvedPoint {
  return { ra_j2000_deg: shot.summary.ra_deg, dec_j2000_deg: shot.summary.dec_deg, utc: shot.time, lon_deg: lonDeg };
}

// ---- Dev-mode simulated mount: RA axis 20′ high and 30′ east, camera 6° off the axis ----

interface SimState {
  axis: V3;
  cam: V3;
  t: number;
}

function simTake(lat: number, lon: number, mode: "first" | "rotate" | "adjust"): WcsSummary {
  const [palt, paz] = poleAltAz(lat, true);
  let s = mode === "first" ? null : loadSession<SimState | null>(SIM_KEY, null);
  const now = Date.now();
  if (!s) {
    const axisAlt = palt + 20 / 60;
    const axisAz = paz + 30 / 60 / Math.cos((palt * Math.PI) / 180);
    s = { axis: fromAltAz(axisAlt, axisAz), cam: fromAltAz(axisAlt - 6, axisAz + 2), t: now };
  }
  // Sidereal tracking since the last frame (westward: negative about the north-pointing axis).
  const dtH = ((now - s.t) / 3_600_000) * 1.0027379;
  s.cam = rotate(s.cam, s.axis, ((dtH * 15 * Math.PI) / 180) * (lat >= 0 ? -1 : 1));
  if (mode === "rotate") s.cam = rotate(s.cam, s.axis, (30 * Math.PI) / 180);
  if (mode === "adjust") {
    // The user turns the knobs about 60% of the way each time.
    const [alt, az] = toAltAz(s.axis);
    let daz = az - paz;
    if (daz > 180) daz -= 360;
    if (daz < -180) daz += 360;
    const dalt = (-0.6 * (alt - palt) * Math.PI) / 180;
    const dz = (-0.6 * daz * Math.PI) / 180;
    s.axis = adjust(s.axis, dalt, dz);
    s.cam = adjust(s.cam, dalt, dz);
  }
  s.t = now;
  sessionStorage.setItem(SIM_KEY, JSON.stringify(s));
  const lst = lstHours(new Date(now), lon);
  const [raD, decD] = physicalToEquatorial(s.cam, lat, lst);
  const [ra, dec] = precessToJ2000(raD, decD, new Date(now));
  const g = gearField();
  return { ra_deg: ra, dec_deg: dec, scale_arcsec: g.scale_arcsec, rotation_deg: 37, flipped: false, width_deg: g.width_deg, height_deg: g.height_deg };
}

function errorClass(total: number): "good" | "close" | "far" {
  return total < 2 ? "good" : total < 5 ? "close" : "far";
}

const CLASS_WORD = { good: "Good", close: "Close", far: "Adjust" };

function PolarResult({ err, north }: { err: PolarError; north: boolean }) {
  const cls = errorClass(err.total_arcmin);
  const alt = err.alt_error_arcmin;
  const az = err.az_error_arcmin;
  // Facing the pole: in the north east is to the right, in the south to the left.
  const azWord = az > 0 ? "west" : "east";
  const azArrow = (azWord === "east") === north ? "→" : "←";
  return (
    <div className={`polar-result ${cls}`}>
      <div className="polar-total" aria-live="polite">
        <span className="value">{err.total_arcmin.toFixed(1)}′</span>
        <span className="word">{CLASS_WORD[cls]}</span>
      </div>
      <div className="polar-axes">
        <div className="move-line">
          <span className="arrow" aria-hidden="true">
            {Math.abs(alt) < 0.5 ? "✓" : alt > 0 ? "↓" : "↑"}
          </span>
          <span>
            {Math.abs(alt) < 0.5 ? "Altitude OK" : alt > 0 ? "Lower altitude" : "Raise altitude"}{" "}
            <strong>{Math.abs(alt).toFixed(1)}′</strong>
          </span>
        </div>
        <div className="move-line">
          <span className="arrow" aria-hidden="true">
            {Math.abs(az) < 0.5 ? "✓" : azArrow}
          </span>
          <span>
            {Math.abs(az) < 0.5 ? "Azimuth OK" : `Turn azimuth ${azWord}`} <strong>{Math.abs(az).toFixed(1)}′</strong>
          </span>
        </div>
      </div>
      <ul className="small polar-instructions">
        {err.instructions.map((i) => (
          <li key={i}>{i}</li>
        ))}
      </ul>
    </div>
  );
}

const STEP_TEXT = [
  "Point the camera near the celestial pole (or your target), lock the RA clutch.",
  "Release the RA clutch, rotate the RA axis about 30° east, lock it again.",
  "Release the clutch once more, rotate another ~30° east, lock it.",
];

export function PolarWizard({ cam, simulate }: { cam: CameraCtl; simulate: boolean }) {
  const [settings, setSettings] = useState<Settings>(loadSettings);
  const [st, setSt] = useState<WizardState>(() => loadSession(STATE_KEY, EMPTY));
  // Loops read the latest state between awaits, before React re-renders: keep a synchronous copy.
  const commit = (next: WizardState) => {
    stRef.current = next;
    setSt(next);
  };
  const [failure, setFailure] = useState<SolveFailure>();
  // A cancelled solve is the user's own doing (Stop): no error box for it.
  const showFailure = (e: unknown) => {
    const f = asFailure(e);
    if (f.kind !== "cancelled") setFailure(f);
  };
  const [refining, setRefining] = useState(false);
  const [stopping, setStopping] = useState(false);
  const stop = useRef(false);
  const stRef = useRef(st);
  stRef.current = st;
  const { site, example } = currentSite();
  const north = site.lat_deg >= 0;

  useEffect(() => localStorage.setItem(SETTINGS_KEY, JSON.stringify(settings)), [settings]);
  useEffect(() => sessionStorage.setItem(STATE_KEY, JSON.stringify(st)), [st]);
  useEffect(() => () => void (stop.current = true), []);

  const step = st.points.length; // 0..3
  const busy = cam.phase.kind !== "idle";
  const canShoot = simulate || cam.connected;

  const framingTarget = (() => {
    try {
      const f = JSON.parse(localStorage.getItem("align.framing") ?? "{}") as { target?: { ra_deg: number; dec_deg: number } };
      return f.target ?? (JSON.parse(localStorage.getItem("plan.target") ?? "null") as { ra_deg: number; dec_deg: number } | null);
    } catch {
      return null;
    }
  })();

  const hintFor = (i: number) => {
    const prev = st.shots[i - 1] ?? st.shots[st.shots.length - 1];
    if (prev) return hintAt(prev.summary.ra_deg, prev.summary.dec_deg, 40);
    if (settings.first === "target" && framingTarget) return hintAt(framingTarget.ra_deg, framingTarget.dec_deg, 15);
    if (settings.first === "pole") {
      // Near the pole RA hardly matters; a wide radius around the pole catches "roughly there".
      return hintAt(0, north ? 89 : -89, 20);
    }
    return hintAt(null, null, null);
  };

  const shoot = async (mode: "first" | "rotate" | "adjust", hintIndex: number): Promise<Shot> => {
    const sample = simulate ? () => simTake(site.lat_deg, site.lon_deg, mode) : undefined;
    return cam.takeAndSolve(hintFor(hintIndex), "polar-align", sample);
  };

  const takePoint = async () => {
    setFailure(undefined);
    try {
      const shot = await shoot(step === 0 ? "first" : "rotate", step);
      const point = pointOf(shot, site.lon_deg);
      const cur = stRef.current;
      const next: WizardState = { ...cur, shots: [...cur.shots, shot], points: [...cur.points, point] };
      commit(next);
      if (next.points.length === 3) await compute(next);
    } catch (e) {
      showFailure(e);
    }
  };

  const compute = async (s: WizardState = stRef.current) => {
    setFailure(undefined);
    try {
      const pts = s.points.slice(0, 3) as [PolarInput, PolarInput, PolarInput];
      const err = await solveApi.threePoint(pts, site.lat_deg, settings.pole);
      commit({ ...s, initial: err, error: err, last: pts[2], history: [err.total_arcmin] });
    } catch (e) {
      showFailure(e);
    }
  };

  const refineOnce = async () => {
    const cur = stRef.current;
    if (!cur.error || !cur.last) return;
    const shot = await shoot("adjust", 3);
    const now = pointOf(shot, site.lon_deg);
    const err = await solveApi.refine(cur.error, cur.last, now, site.lat_deg, settings.pole, settings.tracking);
    commit({ ...stRef.current, error: err, last: now, history: [...cur.history, err.total_arcmin].slice(-HISTORY), shots: [...cur.shots.slice(0, 3), shot] });
  };

  const refine = async (loop: boolean) => {
    setFailure(undefined);
    stop.current = false;
    setStopping(false);
    setRefining(loop);
    try {
      do {
        await refineOnce();
      } while (loop && !stop.current);
    } catch (e) {
      showFailure(e);
    } finally {
      setRefining(false);
    }
  };

  const changePole = async (pole: PoleTarget) => {
    setSettings({ ...settings, pole });
    const cur = stRef.current;
    if (!cur.error || !cur.last) return;
    try {
      // Same axis, described against the other pole: a refinement with no movement.
      const err = await solveApi.refine(cur.error, cur.last, cur.last, site.lat_deg, pole, false);
      commit({ ...stRef.current, error: err, history: [...cur.history, err.total_arcmin].slice(-HISTORY) });
    } catch (e) {
      showFailure(e);
    }
  };

  const redoFrom = (i: number) => {
    setFailure(undefined);
    commit({ shots: st.shots.slice(0, i), points: st.points.slice(0, i), history: [] });
  };

  const reset = () => {
    stop.current = true;
    void cam.cancelSolve();
    setFailure(undefined);
    sessionStorage.removeItem(SIM_KEY);
    commit(EMPTY);
  };

  const err = st.error;

  return (
    <section className="card wide align">
      <div className="card-head">
        <h2>Polar alignment</h2>
        <span className="small muted">
          {site.name} · {Math.abs(site.lat_deg).toFixed(2)}° {north ? "N" : "S"} {Math.abs(site.lon_deg).toFixed(2)}°{" "}
          {site.lon_deg >= 0 ? "E" : "W"}
        </span>
      </div>
      {example && (
        <p className="small warn-text">
          Using the example site (50° N 10° E). Save your real site on the <a href="#/plan">Plan</a> page — latitude and
          longitude enter the result directly.
        </p>
      )}
      <div className="row">
        <label>
          Align to
          <select value={settings.pole} onChange={(e) => void changePole(e.target.value as PoleTarget)} disabled={busy}>
            <option value="refracted">Refracted pole (recommended)</option>
            <option value="true">True pole</option>
          </select>
        </label>
        <label className="check big-check">
          <input
            type="checkbox"
            checked={settings.tracking}
            onChange={(e) => setSettings({ ...settings, tracking: e.target.checked })}
          />
          Tracking motor running
        </label>
        {step === 0 && (
          <label>
            Frame 1 hint
            <select value={settings.first} onChange={(e) => setSettings({ ...settings, first: e.target.value as FirstHint })}>
              <option value="pole">Near the pole</option>
              <option value="target" disabled={!framingTarget}>
                Near the framing target
              </option>
              <option value="blind">Blind (slow)</option>
            </select>
          </label>
        )}
      </div>

      <ol className="wizard-steps" aria-label="Steps">
        {["Frame 1", "Frame 2", "Frame 3", "Adjust"].map((s, i) => (
          <li key={s} className={i < step ? "done" : i === step ? "current" : ""}>
            {s}
          </li>
        ))}
      </ol>

      {step < 3 && (
        <div className="wizard-now">
          <p className="big-text">{STEP_TEXT[step]}</p>
          <button className="primary big" disabled={busy || !canShoot} onClick={() => void takePoint()}>
            Take &amp; solve frame {step + 1}
          </button>
          {!canShoot && <p className="small muted">Connect the camera above first.</p>}
        </div>
      )}

      {failure && <FailureBox failure={failure} onDismiss={() => setFailure(undefined)} />}

      {step >= 3 && !err && (
        <div className="wizard-now">
          <button className="primary big" disabled={busy} onClick={() => void compute()}>
            Compute polar error
          </button>
        </div>
      )}

      {err && (
        <>
          <PolarResult err={err} north={north} />
          {err.rotation_span_deg < 20 && (
            <p className="warn-text polar-span">
              Only {err.rotation_span_deg.toFixed(0)}° of RA rotation between the frames — the result is unreliable. Redo
              frames 2 and 3 rotating ~30° each.
            </p>
          )}
          <p className="small muted">
            RA rotation span {err.rotation_span_deg.toFixed(0)}° · axis at alt {err.axis_alt_deg.toFixed(2)}°, az{" "}
            {err.axis_az_deg.toFixed(2)}°{st.initial && ` · started at ${st.initial.total_arcmin.toFixed(1)}′`}
          </p>
          <div className="wizard-now">
            <p className="big-text">Turn the altitude and azimuth knobs only (keep the RA clutch locked), then solve again.</p>
            <div className="align-actions">
              {refining ? (
                <button
                  className="big stop"
                  onClick={() => {
                    stop.current = true;
                    void cam.cancelSolve();
                    setStopping(true);
                  }}
                >
                  Stop
                </button>
              ) : (
                <button className="primary big" disabled={busy || !canShoot} onClick={() => void refine(true)}>
                  Live refine
                </button>
              )}
              <button className="big" disabled={busy || refining || !canShoot} onClick={() => void refine(false)}>
                One frame
              </button>
            </div>
            {refining && stopping && <p className="small muted">Stopping after this frame…</p>}
          </div>
          {st.history.length > 1 && (
            <div className="polar-history">
              <span className="small muted">Total error, last {st.history.length} solves</span>
              <Sparkline values={st.history} label="Polar error history" />
            </div>
          )}
        </>
      )}

      {st.shots.length > 0 && (
        <details className="polar-points" open={step < 3}>
          <summary className="small">Solved frames ({st.points.length})</summary>
          <ol className="small">
            {st.shots.slice(0, 3).map((s, i) => (
              <li key={i}>
                {formatRa(s.summary.ra_deg)} {formatDec(s.summary.dec_deg)} · {new Date(s.time).toLocaleTimeString()}
                {s.simulated ? " (sim)" : ""}{" "}
                <button className="ghost small-btn" disabled={busy || refining} onClick={() => redoFrom(i)}>
                  Redo from here
                </button>
              </li>
            ))}
          </ol>
        </details>
      )}

      <div className="row">
        <button className="ghost" disabled={busy && !refining} onClick={reset}>
          Start over
        </button>
        <span className="small muted">
          Cross-check with PHD2’s drift alignment (Tools → Drift Align) if you guide.
        </span>
      </div>
    </section>
  );
}
