// Planetary and lunar lucky imaging: pick a SER video (or a folder of frames), stack the best
// frames with multi-point alignment, then tune wavelet sharpening on the result.
import { useCallback, useEffect, useRef, useState } from "react";
import { errorText, type ServerEvent } from "../../api";
import { Facts, ProgressBar } from "../../components";
import { useServerEvent } from "../../events";
import { basename, num, pct } from "../../format";
import {
  planetaryApi,
  type PlanetaryDone,
  type PlanetaryProgress,
  type PlanetaryReport,
  type SceneMode,
  type SourceInfo,
  type WaveletParams,
} from "./planetaryApi";

const SETTINGS_KEY = "planetary.settings";
const LAYERS = 6;
const STAGE_LABEL: Record<PlanetaryProgress["stage"], string> = {
  open: "Opening",
  analyse: "Measuring frame quality",
  align: "Aligning frames",
  reference: "Building the reference",
  measure: "Measuring alignment points",
  stack: "Stacking",
  reject: "Rejecting outliers",
  sharpen: "Sharpening the preview",
  write: "Writing",
};

interface Settings {
  input: string;
  output: string;
  keepPercent: number;
  apSize: number;
  mode: SceneMode;
  local: boolean;
  kappa: number;
  wavelet: WaveletParams;
}

const DEFAULT_WAVELET: WaveletParams = { gains: [1.8, 1.4, 1.1, 1, 1, 1], denoise: [1, 0.5, 0, 0, 0, 0] };

const DEFAULTS: Settings = {
  input: "",
  output: "",
  keepPercent: 25,
  apSize: 64,
  mode: "auto",
  local: false,
  kappa: 2.5,
  wavelet: DEFAULT_WAVELET,
};

function loadSettings(): Settings {
  try {
    const v = JSON.parse(localStorage.getItem(SETTINGS_KEY) ?? "{}") as Partial<Settings>;
    return { ...DEFAULTS, ...v, wavelet: { ...DEFAULT_WAVELET, ...(v.wavelet ?? {}) } };
  } catch {
    return DEFAULTS;
  }
}

type Run =
  | { state: "idle" }
  | { state: "running"; progress?: PlanetaryProgress }
  | { state: "done"; done: PlanetaryDone };

/** Keep one object URL per slot and revoke the previous one. */
function useObjectUrl(): [string | undefined, (u: string | undefined) => void] {
  const [url, setUrl] = useState<string>();
  const ref = useRef<string | undefined>(undefined);
  const set = useCallback((u: string | undefined) => {
    if (ref.current) URL.revokeObjectURL(ref.current);
    ref.current = u;
    setUrl(u);
  }, []);
  useEffect(() => () => void (ref.current && URL.revokeObjectURL(ref.current)), []);
  return [url, set];
}

export function PlanetaryPage() {
  const [settings, setSettings] = useState<Settings>(loadSettings);
  useEffect(() => localStorage.setItem(SETTINGS_KEY, JSON.stringify(settings)), [settings]);
  const patch = (p: Partial<Settings>) => setSettings((s) => ({ ...s, ...p }));

  const [info, setInfo] = useState<SourceInfo>();
  const [infoError, setInfoError] = useState<string>();
  const [frameIndex, setFrameIndex] = useState(0);
  const [frameUrl, setFrameUrl] = useObjectUrl();
  const [run, setRun] = useState<Run>({ state: "idle" });
  const [error, setError] = useState<string>();

  // Pick up a stack that is already running (or the last result) when the page opens.
  useEffect(() => {
    planetaryApi.status().then(
      (s) => {
        if (s.running) setRun({ state: "running" });
        else if (s.last) setRun({ state: "done", done: s.last });
      },
      () => undefined,
    );
  }, []);

  useServerEvent("planetary.", (e: ServerEvent) => {
    if (e.type === "planetary.progress") setRun({ state: "running", progress: e.data as PlanetaryProgress });
    if (e.type === "planetary.done") setRun({ state: "done", done: e.data as PlanetaryDone });
  });

  const inspect = async () => {
    setInfoError(undefined);
    setInfo(undefined);
    setFrameUrl(undefined);
    try {
      const i = await planetaryApi.inspect(settings.input.trim());
      setInfo(i);
      setFrameIndex(0);
    } catch (e) {
      setInfoError(errorText(e));
    }
  };

  // Frame preview follows the slider (debounced).
  useEffect(() => {
    if (!info) return;
    const path = settings.input.trim();
    const t = window.setTimeout(() => {
      planetaryApi.frameUrl(path, frameIndex).then(setFrameUrl, (e) => setInfoError(errorText(e)));
    }, 150);
    return () => window.clearTimeout(t);
    // Only re-fetch when the inspected source or the index changes.
  }, [info, frameIndex]);

  const start = async () => {
    setError(undefined);
    try {
      setRun({ state: "running" });
      await planetaryApi.stack({
        input: settings.input.trim(),
        output: settings.output.trim() || undefined,
        keep: { percent: settings.keepPercent },
        mode: settings.mode,
        ap: { size: settings.apSize },
        local_selection: settings.local,
        rejection: settings.kappa > 0 ? { method: "sigma", kappa: settings.kappa } : { method: "none" },
        sharpen: settings.wavelet,
      });
    } catch (e) {
      setRun({ state: "idle" });
      setError(errorText(e));
    }
  };

  const running = run.state === "running";
  const report = run.state === "done" && run.done.ok ? run.done.report : undefined;

  return (
    <main className="planetary">
      <section className="card wide">
        <h2>Video</h2>
        <div className="row">
          <label className="grow">
            SER video or folder of frames (FITS, XISF, TIFF, PNG) on the astrod machine
            <input
              value={settings.input}
              onChange={(e) => patch({ input: e.target.value })}
              spellCheck={false}
              placeholder="D:\astro\planets\jupiter_2026-12-10.ser"
            />
          </label>
          <button onClick={() => void inspect()} disabled={!settings.input.trim()}>
            Inspect
          </button>
        </div>
        {infoError && (
          <p className="bad-text small" role="alert">
            {infoError}
          </p>
        )}
        {info && (
          <>
            <Facts
              items={[
                ["Frames", info.frames],
                ["Size", `${info.width}×${info.height}`],
                ["Colour", info.channels === 3 ? "RGB" : info.cfa ? `Bayer ${info.cfa}` : "mono"],
                ["Bit depth", info.bit_depth ?? "–"],
                ["Camera", info.instrument ?? "–"],
                ["Timestamps", info.timestamps ? "yes" : "no"],
              ]}
            />
            {info.frames > 1 && (
              <label>
                Frame {frameIndex + 1} of {info.frames}
                <input
                  type="range"
                  min={0}
                  max={info.frames - 1}
                  value={frameIndex}
                  onChange={(e) => setFrameIndex(Number(e.target.value))}
                />
              </label>
            )}
            <div className="preview-stage fit">{frameUrl && <img src={frameUrl} alt={`Frame ${frameIndex + 1}`} />}</div>
          </>
        )}
      </section>

      <section className="card wide">
        <h2>Stack</h2>
        <div className="row">
          <label>
            Keep best (%)
            <input
              type="number"
              min={1}
              max={100}
              step={1}
              value={settings.keepPercent}
              onChange={(e) => patch({ keepPercent: Math.min(100, Math.max(1, Number(e.target.value) || 1)) })}
            />
          </label>
          <label>
            Alignment point size
            <select value={settings.apSize} onChange={(e) => patch({ apSize: Number(e.target.value) })}>
              <option value={0}>Off (global only)</option>
              {[24, 32, 48, 64, 96, 128, 192].map((s) => (
                <option key={s} value={s}>
                  {s} px
                </option>
              ))}
            </select>
          </label>
          <label>
            Target
            <select value={settings.mode} onChange={(e) => patch({ mode: e.target.value as SceneMode })}>
              <option value="auto">Automatic</option>
              <option value="planet">Planet (disc on dark sky)</option>
              <option value="surface">Surface (Moon, Sun)</option>
            </select>
          </label>
          <label>
            Sigma clipping κ (0 = mean)
            <input
              type="number"
              min={0}
              max={10}
              step={0.1}
              value={settings.kappa}
              onChange={(e) => patch({ kappa: Math.max(0, Number(e.target.value) || 0) })}
            />
          </label>
          <label className="check">
            <input type="checkbox" checked={settings.local} onChange={(e) => patch({ local: e.target.checked })} />
            Best frames per alignment point
          </label>
        </div>
        <div className="row">
          <label className="grow">
            Output (FITS or XISF; beside the video when empty)
            <input
              value={settings.output}
              onChange={(e) => patch({ output: e.target.value })}
              spellCheck={false}
              placeholder="D:\astro\planets\jupiter_stack.fits"
            />
          </label>
        </div>
        <div className="row">
          <button className="primary" onClick={() => void start()} disabled={running || !settings.input.trim()}>
            {running ? "Stacking…" : "Stack"}
          </button>
          {running && (
            <button className="ghost" onClick={() => void planetaryApi.cancel().catch(() => undefined)}>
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
            <ProgressBar
              value={run.progress && run.progress.total > 0 ? run.progress.done / run.progress.total : 0.02}
              label="Stacking"
            />
            <p className="small muted">
              {run.progress ? `${STAGE_LABEL[run.progress.stage]}: ${run.progress.message}` : "Starting…"}
            </p>
          </div>
        )}
        {run.state === "done" && !run.done.ok && (
          <p className={run.done.cancelled ? "warn-text" : "bad-text"} role="alert">
            {run.done.cancelled ? "Cancelled." : `Stacking failed: ${run.done.error}`}
          </p>
        )}
        {report && <ReportView report={report} />}
      </section>

      {report && (
        <SharpenPanel
          stack={report.output}
          wavelet={settings.wavelet}
          onChange={(wavelet) => patch({ wavelet })}
        />
      )}
    </main>
  );
}

function ReportView({ report: r }: { report: PlanetaryReport }) {
  const sorted = [...r.quality].sort((a, b) => b - a);
  const cutoff = sorted[Math.max(0, r.frames_stacked - 1)] ?? 0;
  return (
    <>
      <p className="ok-text">
        ✓ Stacked {r.frames_stacked} of {r.frames_analysed} frames → <span className="path">{basename(r.output)}</span>
      </p>
      <Facts
        items={[
          ["Output", <span className="small path" key="o">{r.output}</span>],
          ["Size", `${r.width}×${r.height}${r.channels === 3 ? " RGB" : ""}`],
          ["Target", r.mode],
          ["Best frame", `#${r.best_frame + 1}`],
          ["Quality cut-off", `${pct(cutoff)} of best`],
          ["Alignment points", `${r.alignment_points.length} (${pct(r.ap_valid_fraction)} trusted)`],
          ["Clipped", pct(r.rejected_fraction, 1)],
          ["Unaligned frames", r.frames_unaligned],
          ["Time", `${num(r.elapsed_s)} s`],
        ]}
      />
      <QualityStrip quality={r.quality} cutoff={cutoff} />
    </>
  );
}

/** Per-frame quality in frame order; kept frames highlighted. */
function QualityStrip({ quality, cutoff }: { quality: number[]; cutoff: number }) {
  if (quality.length < 2) return null;
  const w = 600;
  const h = 60;
  const step = w / quality.length;
  return (
    <svg viewBox={`0 0 ${w} ${h}`} width="100%" height={h} role="img" aria-label="Frame quality">
      {quality.map((q, i) => (
        <rect
          key={i}
          x={i * step}
          y={h - q * h}
          width={Math.max(step, 0.6)}
          height={q * h}
          fill={q >= cutoff ? "var(--ok, #4caf50)" : "var(--muted, #888)"}
          opacity={q >= cutoff ? 0.9 : 0.4}
        />
      ))}
    </svg>
  );
}

function SharpenPanel({
  stack,
  wavelet,
  onChange,
}: {
  stack: string;
  wavelet: WaveletParams;
  onChange: (w: WaveletParams) => void;
}) {
  const [url, setUrl] = useObjectUrl();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string>();
  const [savePath, setSavePath] = useState(() => stack.replace(/\.(fits?|fts|xisf)$/i, "") + "_sharp.png");
  const [saved, setSaved] = useState<string>();
  const seq = useRef(0);

  const render = useCallback(
    (w: WaveletParams, save?: string) => {
      const n = ++seq.current;
      setBusy(true);
      setError(undefined);
      planetaryApi
        .sharpenUrl(stack, w, save)
        .then(
          (u) => {
            if (n === seq.current) setUrl(u);
            else URL.revokeObjectURL(u);
            if (save) setSaved(save);
          },
          (e) => n === seq.current && setError(errorText(e)),
        )
        .finally(() => n === seq.current && setBusy(false));
    },
    [stack, setUrl],
  );

  // Re-render shortly after the sliders stop moving.
  useEffect(() => {
    const t = window.setTimeout(() => render(wavelet), 200);
    return () => window.clearTimeout(t);
  }, [wavelet, render]);

  const setLayer = (key: "gains" | "denoise", i: number, v: number) => {
    const arr = Array.from({ length: LAYERS }, (_, k) => wavelet[key][k] ?? (key === "gains" ? 1 : 0));
    arr[i] = v;
    onChange({ ...wavelet, [key]: arr });
  };

  return (
    <section className="card wide">
      <h2>Wavelet sharpening</h2>
      <div className="row" style={{ alignItems: "flex-start" }}>
        <div style={{ flex: "0 1 360px", minWidth: 260 }}>
          {Array.from({ length: LAYERS }, (_, i) => {
            const g = wavelet.gains[i] ?? 1;
            const d = wavelet.denoise[i] ?? 0;
            return (
              <fieldset key={i} style={{ border: 0, padding: 0, margin: "0 0 8px" }}>
                <label>
                  Layer {i + 1} ({2 ** i} px) — gain {g.toFixed(2)}
                  <input
                    type="range"
                    min={0}
                    max={5}
                    step={0.05}
                    value={g}
                    onChange={(e) => setLayer("gains", i, Number(e.target.value))}
                  />
                </label>
                <label>
                  denoise {d.toFixed(1)} σ
                  <input
                    type="range"
                    min={0}
                    max={5}
                    step={0.1}
                    value={d}
                    onChange={(e) => setLayer("denoise", i, Number(e.target.value))}
                  />
                </label>
              </fieldset>
            );
          })}
          <div className="row">
            <button className="ghost" onClick={() => onChange(DEFAULT_WAVELET)}>
              Defaults
            </button>
            <button
              className="ghost"
              onClick={() => onChange({ gains: Array(LAYERS).fill(1), denoise: Array(LAYERS).fill(0) })}
            >
              None
            </button>
          </div>
          <div className="row">
            <label className="grow">
              Save as (PNG, TIFF or JPEG)
              <input value={savePath} onChange={(e) => setSavePath(e.target.value)} spellCheck={false} />
            </label>
            <button onClick={() => render(wavelet, savePath.trim())} disabled={!savePath.trim() || busy}>
              Save
            </button>
          </div>
          {saved && <p className="small ok-text">Saved {saved}</p>}
        </div>
        <div className="preview-stage fit" style={{ flex: "1 1 400px" }}>
          {url && <img src={url} alt="Sharpened stack" />}
          {busy && <span className="preview-busy small">Rendering…</span>}
          {error && <div className="preview-error small">{error}</div>}
        </div>
      </div>
    </section>
  );
}
