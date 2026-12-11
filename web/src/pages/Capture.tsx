import { useCallback, useEffect, useState } from "react";
import {
  api,
  type Device,
  type FrameKind,
  type FrameSummary,
  type GuideStep,
  type ServerEvent,
  type SystemInfo,
} from "../api";
import { useServerEvent } from "../events";
import { CaptureSequence } from "./capture/CaptureSequence";
import { isFrameRecord } from "./capture/types";

const MAX_LOG = 60;
const GRAPH_POINTS = 80;

function stateLabel(d: Device): string {
  const s = d.state;
  if (s.state === "busy") return s.activity;
  if (s.state === "error") return `error: ${s.message}`;
  return s.state;
}

export function CapturePage({ onError }: { onError: (e?: string) => void }) {
  const [system, setSystem] = useState<SystemInfo>();
  const [devices, setDevices] = useState<Device[]>([]);
  const [frame, setFrame] = useState<FrameSummary>();
  const [steps, setSteps] = useState<GuideStep[]>([]);
  const [guideState, setGuideState] = useState<string>("unknown");
  const [log, setLog] = useState<string[]>([]);
  const setError = onError;

  const note = useCallback((line: string) => {
    const t = new Date().toLocaleTimeString();
    setLog((l) => [`${t}  ${line}`, ...l].slice(0, MAX_LOG));
  }, []);

  const refresh = useCallback(async () => {
    try {
      const [sys, devs] = await Promise.all([api.system(), api.devices()]);
      setSystem(sys);
      setDevices(devs);
      if (sys.guider_connected) setGuideState((await api.guiderStatus()).app_state);
    } catch (e) {
      setError(String(e));
    }
  }, []);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  useServerEvent("", (e: ServerEvent) => {
    switch (e.type) {
      case "device.state":
        void refresh();
        break;
      case "frame.captured": {
        // Older servers published sequencer FrameRecords under this type too (now `sequence.frame`).
        if (isFrameRecord(e.data)) {
          const r = e.data;
          note(`sequence ${r.kind} #${r.index}: ${r.accepted ? "accepted" : `rejected (${r.reason ?? "?"})`}`);
          break;
        }
        const f = e.data as FrameSummary;
        setFrame(f);
        note(`frame #${f.seq}: ${f.meta.kind} ${f.meta.exposure_s}s, median ${f.median_adu.toFixed(0)} ADU`);
        break;
      }
      case "guide.step":
        setSteps((s) => [...s, e.data as GuideStep].slice(-GRAPH_POINTS));
        break;
      case "guide.star_lost":
        note("⚠ guide star lost");
        break;
      case "guide.event": {
        const d = e.data as { event: string; state?: string };
        if (d.event === "app_state" && d.state) setGuideState(d.state);
        if (d.event === "guiding_dithered") note("dithered");
        break;
      }
      case "guide.settle_done":
        note("guider settled");
        break;
      case "hello":
        note("connected to astrod");
        void refresh();
        break;
    }
  });

  const run = async (what: string, f: () => Promise<unknown>) => {
    setError(undefined);
    try {
      await f();
    } catch (e) {
      setError(`${what}: ${e instanceof Error ? e.message : String(e)}`);
    }
  };

  const camera = devices.find((d) => d.kind === "camera");

  return (
    <>
      <main>
        <section className="card">
          <h2>Devices</h2>
          {devices.length === 0 && <p className="muted">No devices. Start astrod with --sim to use the simulators.</p>}
          <ul className="devices">
            {devices.map((d) => {
              const connected = d.state.state === "connected" || d.state.state === "busy";
              return (
                <li key={d.id}>
                  <div>
                    <strong>{d.name}</strong>
                    <div className="muted small">
                      {d.kind} · {d.driver} · {stateLabel(d)}
                    </div>
                  </div>
                  <button
                    onClick={() => run(d.name, () => (connected ? api.disconnect(d.id) : api.connect(d.id)).then(refresh))}
                  >
                    {connected ? "Disconnect" : "Connect"}
                  </button>
                </li>
              );
            })}
          </ul>
        </section>

        {camera && <ExposurePanel camera={camera} frame={frame} run={run} />}

        {system?.guider_connected && (
          <GuidePanel state={guideState} steps={steps} run={run} onState={setGuideState} />
        )}

        <CaptureSequence devices={devices} lastFrame={frame} />

        <section className="card">
          <h2>Events</h2>
          <ol className="log">
            {log.map((l, i) => (
              <li key={i}>{l}</li>
            ))}
          </ol>
        </section>
      </main>

    </>
  );
}

type Run = (what: string, f: () => Promise<unknown>) => Promise<void>;

function ExposurePanel({ camera, frame, run }: { camera: Device; frame?: FrameSummary; run: Run }) {
  const [duration, setDuration] = useState(60);
  const [kind, setKind] = useState<FrameKind>("light");
  const [object, setObject] = useState("");
  const [busy, setBusy] = useState(false);
  const connected = camera.state.state === "connected";

  const expose = () =>
    run("Exposure", async () => {
      setBusy(true);
      try {
        await api.expose(camera.id, duration, kind, object);
      } finally {
        setBusy(false);
      }
    });

  return (
    <section className="card wide">
      <h2>Camera</h2>
      <div className="row">
        <label>
          Exposure (s)
          <input type="number" min={0} step={1} value={duration} onChange={(e) => setDuration(Number(e.target.value))} />
        </label>
        <label>
          Type
          <select value={kind} onChange={(e) => setKind(e.target.value as FrameKind)}>
            {["light", "dark", "flat", "bias", "darkflat"].map((k) => (
              <option key={k}>{k}</option>
            ))}
          </select>
        </label>
        <label>
          Object
          <input value={object} placeholder="M42" onChange={(e) => setObject(e.target.value)} />
        </label>
        <button className="primary" disabled={!connected || busy} onClick={expose}>
          {busy ? "Exposing…" : "Expose"}
        </button>
      </div>
      {!connected && <p className="muted">Connect the camera to take a frame.</p>}
      {frame && (
        <figure>
          <img src={api.lastJpegUrl(frame.camera, frame.seq)} alt={`Frame ${frame.seq}`} />
          <figcaption className="small">
            #{frame.seq} · {frame.meta.kind} {frame.meta.exposure_s}s · {frame.width}×{frame.height} · median{" "}
            {frame.median_adu.toFixed(0)} ADU · noise {frame.noise_adu.toFixed(1)} ADU · peak {frame.max_adu.toFixed(0)}
            {frame.path && <div className="muted">{frame.path}</div>}
          </figcaption>
        </figure>
      )}
    </section>
  );
}

function rms(values: number[]): number {
  if (values.length === 0) return 0;
  const mean = values.reduce((a, b) => a + b, 0) / values.length;
  return Math.sqrt(values.reduce((a, b) => a + (b - mean) ** 2, 0) / values.length);
}

function GuidePanel({
  state,
  steps,
  run,
  onState,
}: {
  state: string;
  steps: GuideStep[];
  run: Run;
  onState: (s: string) => void;
}) {
  const ra = steps.map((s) => s.ra_raw);
  const dec = steps.map((s) => s.dec_raw);
  const scale = 3; // ±3 px full height
  const w = 320;
  const h = 120;
  const line = (v: number[]) =>
    v
      .map((y, i) => `${(i / (GRAPH_POINTS - 1)) * w},${h / 2 - (Math.max(-scale, Math.min(scale, y)) / scale) * (h / 2)}`)
      .join(" ");
  const refresh = async () => onState((await api.guiderStatus()).app_state);

  return (
    <section className="card">
      <h2>
        Guiding <span className="muted small">PHD2: {state}</span>
      </h2>
      <svg className="graph" viewBox={`0 0 ${w} ${h}`} preserveAspectRatio="none" role="img" aria-label="Guide graph">
        <line x1={0} x2={w} y1={h / 2} y2={h / 2} className="axis" />
        <polyline points={line(ra)} className="ra" />
        <polyline points={line(dec)} className="dec" />
      </svg>
      <div className="small">
        <span className="ra-key">RA</span> {rms(ra).toFixed(2)} px · <span className="dec-key">Dec</span>{" "}
        {rms(dec).toFixed(2)} px RMS (last {steps.length})
      </div>
      <div className="row">
        <button onClick={() => run("Guide", () => api.guide().then(refresh))}>Guide</button>
        <button onClick={() => run("Dither", () => api.dither(3, true).then(refresh))}>Dither (RA)</button>
        <button onClick={() => run("Stop", () => api.stopGuiding().then(refresh))}>Stop</button>
      </div>
    </section>
  );
}
