// Nightscapes: registered sky + unregistered foreground, blended through an editable horizon.
import { useCallback, useEffect, useRef, useState, type PointerEvent as ReactPointerEvent } from "react";
import { errorText, type ServerEvent } from "../../api";
import { ProgressBar } from "../../components";
import { useServerEvent } from "../../events";
import { basename } from "../../format";
import {
  nightscapeApi,
  type HorizonPolyline,
  type MaskPreviewInfo,
  type MaskSource,
  type NightscapeDone,
  type NightscapeProgress,
} from "./nightscapeApi";

const FOLDER_KEY = "nightscape.lights";
const OUTPUT_KEY = "nightscape.output";

type Run = { state: "idle" } | { state: "running"; progress?: NightscapeProgress } | { state: "done"; done: NightscapeDone };

function defaultOutput(folder: string): string {
  const f = folder.trim().replace(/[\\/]+$/, "");
  if (!f) return "";
  const sep = f.includes("\\") ? "\\" : "/";
  return `${f}${sep}nightscape.xisf`;
}

/** SVG polyline editor over the preview, in frame coordinates. Drag points; double-click adds one;
 *  alt-click (or right-click) removes one. */
function HorizonEditor({
  url,
  info,
  horizon,
  onChange,
}: {
  url: string;
  info: MaskPreviewInfo;
  horizon: HorizonPolyline | null;
  onChange: (h: HorizonPolyline) => void;
}) {
  const svg = useRef<SVGSVGElement>(null);
  const [drag, setDrag] = useState<number | null>(null);
  const W = info.frame_width;
  const H = info.frame_height;
  const pts = horizon?.points ?? [];
  const r = Math.max(W, H) / 120;

  const toFrame = (e: { clientX: number; clientY: number }): [number, number] | null => {
    const el = svg.current;
    const m = el?.getScreenCTM();
    if (!el || !m) return null;
    const p = new DOMPoint(e.clientX, e.clientY).matrixTransform(m.inverse());
    return [Math.min(Math.max(p.x, 0), W - 1), Math.min(Math.max(p.y, -0.5), H - 0.5)];
  };
  const set = (points: [number, number][]) =>
    onChange({ schema: "astro-app/horizon@1", width: W, height: H, points: [...points].sort((a, b) => a[0] - b[0]) });

  const move = (e: ReactPointerEvent<SVGSVGElement>) => {
    if (drag === null) return;
    const p = toFrame(e);
    if (!p) return;
    const next = pts.slice();
    next[drag] = [Math.round(p[0]), Math.round(p[1])];
    onChange({ schema: "astro-app/horizon@1", width: W, height: H, points: next });
  };

  return (
    <div className="nightscape-editor" style={{ position: "relative", maxWidth: "100%" }}>
      <img src={url} alt="Median of the lights" style={{ display: "block", width: "100%", height: "auto" }} />
      <svg
        ref={svg}
        viewBox={`0 0 ${W} ${H}`}
        preserveAspectRatio="none"
        style={{ position: "absolute", inset: 0, width: "100%", height: "100%", touchAction: "none" }}
        onPointerMove={move}
        onPointerUp={() => {
          if (drag !== null) set(pts);
          setDrag(null);
        }}
        onDoubleClick={(e) => {
          const p = toFrame(e);
          if (p) set([...pts, [Math.round(p[0]), Math.round(p[1])]]);
        }}
        aria-label="Horizon editor"
      >
        {pts.length > 0 && (
          <>
            <polygon
              points={[`0,${H}`, `0,${pts[0][1]}`, ...pts.map((p) => `${p[0]},${p[1]}`), `${W},${pts[pts.length - 1][1]}`, `${W},${H}`].join(" ")}
              fill="rgba(40, 80, 200, 0.25)"
              stroke="none"
            />
            <polyline
              points={pts.map((p) => `${p[0]},${p[1]}`).join(" ")}
              fill="none"
              stroke="orange"
              strokeWidth={r / 3}
            />
          </>
        )}
        {pts.map((p, i) => (
          <circle
            key={i}
            cx={p[0]}
            cy={p[1]}
            r={r}
            fill={drag === i ? "white" : "orange"}
            stroke="black"
            strokeWidth={r / 4}
            style={{ cursor: "grab" }}
            onPointerDown={(e) => {
              e.stopPropagation();
              if (e.altKey || e.button === 2) {
                set(pts.filter((_, k) => k !== i));
                return;
              }
              (e.target as Element).setPointerCapture?.(e.pointerId);
              setDrag(i);
            }}
            onContextMenu={(e) => e.preventDefault()}
          />
        ))}
      </svg>
    </div>
  );
}

export function NightscapePage() {
  const [folder, setFolder] = useState(() => localStorage.getItem(FOLDER_KEY) ?? "");
  const [output, setOutput] = useState(() => localStorage.getItem(OUTPUT_KEY) ?? "");
  const [darks, setDarks] = useState("");
  const [flats, setFlats] = useState("");
  const [blueHour, setBlueHour] = useState("");
  const [feather, setFeather] = useState(40);
  const [combine, setCombine] = useState<"mean" | "median">("mean");
  const [layers, setLayers] = useState(false);
  const [preview, setPreview] = useState<{ url: string; info: MaskPreviewInfo }>();
  const [horizon, setHorizon] = useState<HorizonPolyline | null>(null);
  const [edited, setEdited] = useState(false);
  const [loading, setLoading] = useState(false);
  const [run, setRun] = useState<Run>({ state: "idle" });
  const [error, setError] = useState<string>();

  useEffect(() => {
    nightscapeApi.status().then(
      (s) => setRun(s.running ? { state: "running" } : s.last ? { state: "done", done: s.last } : { state: "idle" }),
      () => undefined,
    );
  }, []);
  useEffect(() => () => {
    if (preview) URL.revokeObjectURL(preview.url);
  }, [preview]);

  useServerEvent("nightscape.", (e: ServerEvent) => {
    if (e.type === "nightscape.progress") setRun({ state: "running", progress: e.data as NightscapeProgress });
    if (e.type === "nightscape.done") setRun({ state: "done", done: e.data as NightscapeDone });
  });

  const detect = useCallback(async () => {
    setError(undefined);
    setLoading(true);
    try {
      localStorage.setItem(FOLDER_KEY, folder.trim());
      // The automatic mask (including trees reaching in from the sides) is shown tinted.
      const p = await nightscapeApi.maskPreview([folder.trim()], { mode: "auto" }, true);
      setPreview(p);
      setHorizon(p.info.horizon);
      setEdited(false);
    } catch (e) {
      setError(errorText(e));
    } finally {
      setLoading(false);
    }
  }, [folder]);

  const start = async () => {
    setError(undefined);
    const out = output.trim() || defaultOutput(folder);
    localStorage.setItem(OUTPUT_KEY, output.trim());
    const mask: MaskSource = edited && horizon ? { mode: "points", horizon } : { mode: "auto" };
    try {
      setRun({ state: "running" });
      await nightscapeApi.stack({
        lights: [folder.trim()],
        darks: darks.trim() ? [darks.trim()] : [],
        flats: flats.trim() ? [flats.trim()] : [],
        mask,
        feather_px: feather,
        foreground: combine,
        foreground_frame: blueHour.trim() || null,
        output: out,
        write_layers: layers,
      });
    } catch (e) {
      setRun({ state: "idle" });
      setError(errorText(e));
    }
  };

  const running = run.state === "running";
  const groups = preview?.info.groups ?? [];

  return (
    <main className="nightscape">
      <section className="card wide">
        <h2>Frames</h2>
        <div className="row">
          <label className="grow">
            Lights folder on the astrod machine (same tripod position, raw or FITS)
            <input value={folder} onChange={(e) => setFolder(e.target.value)} spellCheck={false} placeholder="D:\astro\2026-12-10\lights" />
          </label>
          <button onClick={() => void detect()} disabled={loading || !folder.trim()}>
            {loading ? "Reading frames…" : "Detect horizon"}
          </button>
        </div>
        <div className="row">
          <label className="grow">
            Darks (folder or master, optional)
            <input value={darks} onChange={(e) => setDarks(e.target.value)} spellCheck={false} />
          </label>
          <label className="grow">
            Flats (folder or master, optional)
            <input value={flats} onChange={(e) => setFlats(e.target.value)} spellCheck={false} />
          </label>
        </div>
      </section>

      <section className="card wide">
        <h2>Sky mask</h2>
        {!preview && <p className="small muted">Detect the horizon to see the median of the frames with the sky/foreground split.</p>}
        {preview && (
          <>
            {groups.length > 1 && (
              <p className="small warn-text">
                These frames were not all taken from the same position ({groups.length} compositions among the sampled frames). Only the
                largest group is stacked; the others are reported as skipped.
              </p>
            )}
            <HorizonEditor
              url={preview.url}
              info={preview.info}
              horizon={horizon}
              onChange={(h) => {
                setHorizon(h);
                setEdited(true);
              }}
            />
            <p className="small muted">
              Orange line: horizon (sky above). Drag points, double-click to add one, alt-click to remove one.{" "}
              {edited
                ? "Your edited line will be used."
                : "The tinted area is the automatic mask, which also catches trees reaching in from the sides."}{" "}
              {edited && (
                <button className="ghost" onClick={() => void detect()}>
                  Back to automatic
                </button>
              )}
            </p>
          </>
        )}
        <div className="row">
          <label className="grow">
            Feather (transition width): {feather} px
            <input type="range" min={0} max={200} step={5} value={feather} onChange={(e) => setFeather(Number(e.target.value))} />
          </label>
        </div>
      </section>

      <section className="card wide">
        <h2>Stack</h2>
        <div className="row">
          <label className="grow">
            Output (.xisf or .fits)
            <input value={output} onChange={(e) => setOutput(e.target.value)} spellCheck={false} placeholder={defaultOutput(folder) || "nightscape.xisf"} />
          </label>
          <label>
            Foreground
            <select value={combine} onChange={(e) => setCombine(e.target.value as "mean" | "median")}>
              <option value="mean">Mean with rejection</option>
              <option value="median">Median</option>
            </select>
          </label>
        </div>
        <div className="row">
          <label className="grow">
            Separate foreground frame (blue hour, optional)
            <input value={blueHour} onChange={(e) => setBlueHour(e.target.value)} spellCheck={false} />
          </label>
          <label className="check">
            <input type="checkbox" checked={layers} onChange={(e) => setLayers(e.target.checked)} />
            Also save the sky and foreground stacks
          </label>
        </div>
        <div className="row">
          <button className="primary" onClick={() => void start()} disabled={running || !folder.trim()}>
            {running ? "Stacking…" : "Stack nightscape"}
          </button>
          {running && (
            <button className="ghost" onClick={() => void nightscapeApi.cancel().catch(() => undefined)}>
              Cancel
            </button>
          )}
        </div>
        {error && (
          <p className="bad-text small" role="alert">
            {error}
          </p>
        )}
        {run.state === "running" && (
          <div aria-live="polite">
            <ProgressBar value={run.progress?.fraction ?? 0.02} label="Nightscape" />
            <p className="small muted">{run.progress ? `${run.progress.stage}: ${run.progress.message}` : "Starting…"}</p>
          </div>
        )}
        {run.state === "done" && <Result done={run.done} />}
      </section>
    </main>
  );
}

function Result({ done }: { done: NightscapeDone }) {
  if (!done.ok)
    return (
      <p className={done.cancelled ? "small muted" : "bad-text"} role="alert">
        {done.cancelled ? "Cancelled." : `Stacking failed: ${done.error}`}
      </p>
    );
  const r = done.report;
  return (
    <div className="nightscape-result">
      <p className="ok-text big-text">
        ✓ {basename(r.output)} — sky from {r.sky_frames} frame{r.sky_frames === 1 ? "" : "s"}, foreground from {r.foreground_frames}
      </p>
      <p className="small">
        Stars: single frame FWHM {r.reference_quality.fwhm_px.toFixed(2)} px (elongation {r.reference_quality.eccentricity.toFixed(2)}) → stack{" "}
        {r.result_quality.fwhm_px.toFixed(2)} px ({r.result_quality.eccentricity.toFixed(2)}) · sky {(100 * r.sky_fraction).toFixed(0)}% of the
        frame · {r.seconds.toFixed(0)} s
      </p>
      <p className="small muted path">
        {r.output}
        <br />
        Mask: {r.mask_output}
        {r.sky_output && (
          <>
            <br />
            Layers: {r.sky_output}, {r.foreground_output}
          </>
        )}
      </p>
      {r.groups.length > 1 && (
        <p className="small warn-text">
          {r.groups.length} compositions found; stacked group {r.group} ({r.groups[r.group].length} frames).
        </p>
      )}
      <div className="table-wrap">
        <table className="data">
          <thead>
            <tr>
              <th>Frame</th>
              <th>Group</th>
              <th>Sky stars</th>
              <th>Pairs</th>
              <th>RMS px</th>
              <th>Rotation</th>
              <th>Used</th>
            </tr>
          </thead>
          <tbody>
            {r.frames.map((f, i) => (
              <tr key={f.path}>
                <td className="file" title={f.path}>
                  {basename(f.path)}
                  {i === r.reference ? " (ref)" : ""}
                </td>
                <td>{f.group ?? "–"}</td>
                <td>{f.sky_stars}</td>
                <td>{f.registration?.inliers ?? "–"}</td>
                <td>{f.registration ? f.registration.rms_px.toFixed(2) : "–"}</td>
                <td>{f.registration ? `${f.registration.rotation_deg.toFixed(2)}°` : "–"}</td>
                <td>{f.in_sky_stack ? "sky + fg" : f.in_foreground_stack ? "fg" : (f.reason ?? "no")}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </div>
  );
}
