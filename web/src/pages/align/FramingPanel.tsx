// Plate solve + framing assistant: where the camera points versus the planned framing.
import { useEffect, useRef, useState } from "react";
import { solveApi, type FramingOffset, type WcsSummary } from "../../api";
import { formatDec, formatRa } from "../plan/coords";
import { TargetPicker, type PlanTarget } from "../plan/TargetPicker";
import {
  angle,
  asFailure,
  gearField,
  hintAt,
  type CameraCtl,
  type Shot,
  type SolveFailure,
} from "./shared";
import { FailureBox, FrameThumb, SkyDiagram, SolutionFacts } from "./widgets";

const KEY = "align.framing";

interface FramingSettings {
  target?: PlanTarget;
  /** Desired rotation (PA of image up, ° E of N); "" = don't care. */
  rotation: number | "";
  tolerance_arcmin: number;
}

function loadSettings(): FramingSettings {
  const fallback: FramingSettings = { rotation: "", tolerance_arcmin: 5 };
  try {
    const s = { ...fallback, ...(JSON.parse(localStorage.getItem(KEY) ?? "{}") as Partial<FramingSettings>) };
    if (!s.target) {
      // Start from the Plan page's target.
      const t = JSON.parse(localStorage.getItem("plan.target") ?? "null") as PlanTarget | null;
      if (t && Number.isFinite(t.ra_deg)) s.target = t;
    }
    return s;
  } catch {
    return fallback;
  }
}

/** Simulated pointing that converges on the target over a few loops (dev mode). */
function makeFramingSim(target: PlanTarget, rotation: number | "") {
  let k = 0;
  return (): WcsSummary => {
    const f = Math.pow(0.35, k++);
    const g = gearField();
    const dec = target.dec_deg + 0.45 * f;
    const cosd = Math.max(0.05, Math.cos((dec * Math.PI) / 180));
    return {
      ra_deg: (target.ra_deg - (1.25 * f) / cosd + 360) % 360,
      dec_deg: dec,
      scale_arcsec: g.scale_arcsec,
      rotation_deg: (((rotation === "" ? 0 : rotation) + 14 * f) % 360 + 360) % 360,
      flipped: false,
      width_deg: g.width_deg,
      height_deg: g.height_deg,
    };
  };
}

function Direction({ value, pos, neg, unitFmt }: { value: number; pos: string; neg: string; unitFmt?: (v: number) => string }) {
  const arrows: Record<string, string> = { east: "←", west: "→", north: "↑", south: "↓", clockwise: "↻", "counter-clockwise": "↺" };
  const word = value > 0 ? pos : neg;
  return (
    <div className="move-line">
      <span className="arrow" aria-hidden="true">
        {arrows[word]}
      </span>
      <span>
        {pos === "clockwise" ? "Rotate camera " : "Move "}
        <strong>{(unitFmt ?? ((v) => angle(v)))(value)}</strong> {word}
      </span>
    </div>
  );
}

export function FramingPanel({ cam, simulate }: { cam: CameraCtl; simulate: boolean }) {
  const [settings, setSettings] = useState<FramingSettings>(loadSettings);
  const [shot, setShot] = useState<Shot>();
  const [offset, setOffset] = useState<FramingOffset>();
  const [failure, setFailure] = useState<SolveFailure>();
  // A cancelled solve is the user's own doing (Stop): no error box for it.
  const showFailure = (e: unknown) => {
    const f = asFailure(e);
    if (f.kind !== "cancelled") setFailure(f);
  };
  const [looping, setLooping] = useState(false);
  const [path, setPath] = useState("");
  const [stopping, setStopping] = useState(false);
  const stop = useRef(false);
  const sim = useRef<(() => WcsSummary) | undefined>(undefined);
  const { target, rotation, tolerance_arcmin } = settings;

  useEffect(() => localStorage.setItem(KEY, JSON.stringify(settings)), [settings]);
  useEffect(() => {
    sim.current = undefined;
  }, [target, rotation, simulate]);
  useEffect(() => () => void (stop.current = true), []);

  const evaluate = async (s: Shot): Promise<FramingOffset | undefined> => {
    setShot(s);
    if (!target) {
      setOffset(undefined);
      return undefined;
    }
    const o = await solveApi.framing(s.summary, target.ra_deg, target.dec_deg, rotation === "" ? null : rotation, tolerance_arcmin);
    setOffset(o);
    return o;
  };

  const hint = () => (target ? hintAt(target.ra_deg, target.dec_deg, 15) : hintAt(null, null, null));

  const once = async (): Promise<FramingOffset | undefined> => {
    setFailure(undefined);
    const sample = simulate && target ? (sim.current ??= makeFramingSim(target, rotation)) : undefined;
    const s = await cam.takeAndSolve(hint(), target?.label ?? "align", sample);
    return evaluate(s);
  };

  const run = async (loop: boolean) => {
    stop.current = false;
    setStopping(false);
    setLooping(loop);
    try {
      for (;;) {
        const o = await once();
        if (!loop || stop.current || !o || o.within_tolerance) break;
      }
    } catch (e) {
      showFailure(e);
    } finally {
      setLooping(false);
    }
  };

  const solveExisting = async () => {
    setFailure(undefined);
    try {
      await evaluate(await cam.solveFile(path.trim(), hint()));
    } catch (e) {
      showFailure(e);
    }
  };

  const busy = cam.phase.kind !== "idle";
  const canShoot = simulate ? !!target : cam.connected;
  const field = gearField();
  const targetSize: [number, number] = shot
    ? [shot.summary.width_deg, shot.summary.height_deg]
    : [field.width_deg, field.height_deg];

  return (
    <section className="card wide align">
      <h2>Framing{target && `: ${target.label}`}</h2>
      <details className="align-target" open={!target}>
        <summary>{target ? `${formatRa(target.ra_deg)} ${formatDec(target.dec_deg)} — change target` : "Pick a target"}</summary>
        <TargetPicker onPick={(t) => setSettings({ ...settings, target: t })} />
      </details>
      <div className="row">
        <label>
          Rotation (° E of N)
          <input
            type="number"
            inputMode="decimal"
            min={0}
            max={360}
            step={1}
            placeholder="any"
            value={rotation}
            onChange={(e) =>
              setSettings({ ...settings, rotation: Number.isFinite(e.target.valueAsNumber) ? e.target.valueAsNumber : "" })
            }
          />
        </label>
        <label>
          Tolerance (′)
          <input
            type="number"
            inputMode="decimal"
            min={0.5}
            step={0.5}
            value={tolerance_arcmin}
            onChange={(e) =>
              Number.isFinite(e.target.valueAsNumber) &&
              e.target.valueAsNumber > 0 &&
              setSettings({ ...settings, tolerance_arcmin: e.target.valueAsNumber })
            }
          />
        </label>
      </div>

      <div className="align-actions">
        <button className="primary big" disabled={busy || !canShoot} onClick={() => void run(false)}>
          Take &amp; solve
        </button>
        {looping ? (
          <button className="big stop" onClick={() => {
              stop.current = true;
              void cam.cancelSolve();
              setStopping(true);
            }}>
            Stop loop
          </button>
        ) : (
          <button className="big" disabled={busy || !canShoot || !target} onClick={() => void run(true)}>
            Loop until framed
          </button>
        )}
      </div>
      {looping && stopping && <p className="small muted">Stopping after this frame…</p>}
      {!target && <p className="small muted">Without a target the frame is only solved (no move instructions).</p>}

      {failure && <FailureBox failure={failure} onDismiss={() => setFailure(undefined)} />}

      {offset && shot && (
        <div className={`framing-result ${offset.within_tolerance ? "on" : ""}`}>
          {offset.within_tolerance ? (
            <div className="move-line done">
              <span className="arrow" aria-hidden="true">
                ✓
              </span>
              <span>
                On target <span className="small">({angle(offset.distance_deg)} off)</span>
              </span>
            </div>
          ) : (
            <>
              {Math.abs(offset.east_deg) * 60 > tolerance_arcmin / 2 && (
                <Direction value={offset.east_deg} pos="east" neg="west" />
              )}
              {Math.abs(offset.north_deg) * 60 > tolerance_arcmin / 2 && (
                <Direction value={offset.north_deg} pos="north" neg="south" />
              )}
              {rotation !== "" && Math.abs(offset.rotate_deg) > 1 && (
                <Direction
                  value={offset.rotate_deg}
                  pos="clockwise"
                  neg="counter-clockwise"
                  unitFmt={(v) => `${Math.abs(v).toFixed(0)}°`}
                />
              )}
              <p className="small muted">
                {angle(offset.distance_deg)} from the target · {offset.instructions.join(" · ")}
              </p>
            </>
          )}
        </div>
      )}

      {shot && (
        <div className="framing-detail">
          {offset && (
            <div>
              <SkyDiagram
                current={shot.summary}
                east={offset.east_deg}
                north={offset.north_deg}
                targetSize={targetSize}
                targetPa={rotation === "" ? shot.summary.rotation_deg : rotation}
              />
              <p className="small muted legend">
                <span className="key-current">━</span> camera now · <span className="key-target">┅</span> target framing ·
                north up, east left · ▲ marks image top
              </p>
            </div>
          )}
          <div>
            <SolutionFacts shot={shot} />
            <FrameThumb shot={shot} />
          </div>
        </div>
      )}

      <details>
        <summary className="small">Solve an existing file</summary>
        <div className="row">
          <label className="grow">
            Path on the astrod machine (FITS / XISF / raw)
            <input value={path} onChange={(e) => setPath(e.target.value)} placeholder="D:\\astro\\M42\\light_0001.fits" spellCheck={false} />
          </label>
          <button disabled={busy || !path.trim()} onClick={() => void solveExisting()}>
            Solve
          </button>
        </div>
      </details>
    </section>
  );
}
