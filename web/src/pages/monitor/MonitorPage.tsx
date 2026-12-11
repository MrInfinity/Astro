// Phone "night" dashboard: what the rig is doing, at a glance, with big controls.
import { useCallback, useEffect, useState } from "react";
import { api, errorText, type Device, type FrameSummary, type GuideStep, type ServerEvent, type SystemInfo } from "../../api";
import { ProgressBar } from "../../components";
import { useServerEvent } from "../../events";
import { clock, duration, num } from "../../format";
import { beep, unlockAudio, useWakeLock, vibrate } from "../capture/notify";
import { isActive, sequenceApi, type RunnerState } from "../capture/types";
import { useSequence } from "../capture/useSequence";
import { bytes } from "../settings/SettingsPage";

const GRAPH_POINTS = 60;

const LABEL: Record<RunnerState["state"], string> = {
  idle: "Idle",
  running: "Running",
  paused: "Paused",
  waiting_for_user: "Action needed",
  waiting_for_guider: "Waiting for guider",
  stopping: "Stopping…",
  finished: "Finished",
  failed: "Failed",
};

function detail(s: RunnerState): string | undefined {
  switch (s.state) {
    case "running":
      return s.activity;
    case "paused":
    case "waiting_for_guider":
      return s.reason;
    case "waiting_for_user":
      return s.prompt;
    case "finished":
      return s.outcome === "completed" ? "Sequence completed." : "Sequence aborted.";
    case "failed":
      return s.error;
    default:
      return undefined;
  }
}

function rms(v: number[]): number {
  if (v.length === 0) return 0;
  const m = v.reduce((a, b) => a + b, 0) / v.length;
  return Math.sqrt(v.reduce((a, b) => a + (b - m) ** 2, 0) / v.length);
}

/** Seconds-left countdown for the exposure in progress, ticking on this device's clock. */
function ExposureCountdown({ endsAt, duration_s, kind }: { endsAt: number; duration_s: number; kind: string }) {
  const [now, setNow] = useState(Date.now());
  useEffect(() => {
    const t = window.setInterval(() => setNow(Date.now()), 250);
    return () => window.clearInterval(t);
  }, []);
  const left = Math.max(0, (endsAt - now) / 1000);
  const mm = Math.floor(left / 60);
  const ss = Math.floor(left % 60);
  return (
    <div className="exposure-countdown">
      <span className="big-num">
        {left > 0 ? `${mm}:${String(ss).padStart(2, "0")}` : "downloading…"}
      </span>
      <span className="small muted"> {kind} {num(duration_s, 0)} s</span>
      <ProgressBar value={duration_s > 0 ? 1 - left / duration_s : 1} label="Exposure progress" />
    </div>
  );
}

export function MonitorPage() {
  const { view, refresh } = useSequence();
  const s = view.state;
  const p = view.progress;
  const active = isActive(s);
  const wake = useWakeLock(active);
  const [sys, setSys] = useState<SystemInfo>();
  const [camera, setCamera] = useState<Device>();
  const [shot, setShot] = useState<FrameSummary>();
  // `sequence.preview` seq of the latest sequence frame preview (0 = whatever the server has now).
  const [seqPreview, setSeqPreview] = useState<number | string>();
  const [seqPreviewFailed, setSeqPreviewFailed] = useState(false);
  const [steps, setSteps] = useState<GuideStep[]>([]);
  const [guide, setGuide] = useState<{ app_state: string; pixel_scale: number | null }>();
  const [busy, setBusy] = useState<string>();
  const [error, setError] = useState<string>();
  const [sound, setSound] = useState(false);
  const pausePending = view.pausePending;

  const loadSystem = useCallback(() => {
    api.system().then(
      (x) => {
        setSys(x);
        if (x.guider_connected) api.guiderStatus().then(setGuide, () => undefined);
      },
      () => undefined,
    );
  }, []);

  // After a reload mid-run, show the preview the server already has.
  const haveFrames = view.frames.length > 0;
  useEffect(() => {
    if (haveFrames) setSeqPreview((p) => p ?? `t${Date.now()}`);
  }, [haveFrames]);

  useEffect(() => {
    loadSystem();
    const t = window.setInterval(loadSystem, 60_000);
    api.devices().then((d) => {
      const cam = d.find((x) => x.kind === "camera");
      setCamera(cam);
      if (cam) fetch(`/api/v1/cameras/${cam.id}/last`).then((r) => (r.ok ? r.json() : undefined)).then(setShot, () => undefined);
    }, () => undefined);
    return () => window.clearInterval(t);
  }, [loadSystem]);

  useServerEvent("", (e: ServerEvent) => {
    switch (e.type) {
      case "frame.captured":
        if (!("sidecar" in (e.data as object))) setShot(e.data as FrameSummary);
        break;
      case "sequence.preview":
        setSeqPreview((e.data as { seq?: number }).seq ?? Date.now());
        setSeqPreviewFailed(false);
        break;
      case "guide.step":
        setSteps((x) => [...x, e.data as GuideStep].slice(-GRAPH_POINTS));
        break;
      case "guide.event": {
        const d = e.data as { event: string; state?: string };
        if (d.event === "app_state" && d.state) setGuide((g) => ({ app_state: d.state!, pixel_scale: g?.pixel_scale ?? null }));
        break;
      }
      case "hello":
        loadSystem();
        break;
    }
  });

  const cmd = async (name: string, f: () => Promise<unknown>) => {
    unlockAudio();
    setBusy(name);
    setError(undefined);
    try {
      await f();
      await refresh();
    } catch (e) {
      setError(`${name}: ${errorText(e)}`);
    } finally {
      setBusy(undefined);
    }
  };
  const abort = () => {
    if (confirm("Abort the sequence? The current exposure is discarded.")) void cmd("Abort", sequenceApi.abort);
  };
  const enableSound = () => {
    unlockAudio();
    setSound(true);
    beep(false);
    vibrate(false);
  };

  const canResume = s.state === "paused" || s.state === "waiting_for_user";
  const canPause = s.state === "running" || s.state === "waiting_for_guider";
  const lastFrame = view.frames.filter((f) => f.kind === "light").slice(-1)[0] ?? view.frames.slice(-1)[0];
  const ra = steps.map((x) => x.ra_raw);
  const dec = steps.map((x) => x.dec_raw);
  const scale = guide?.pixel_scale ?? null;
  const total = Math.hypot(rms(ra), rms(dec));
  const battery = sys?.battery;
  const lowBattery = battery && !battery.on_ac && battery.percent < 20;
  const lowDisk = sys?.disk_free_bytes != null && sys.disk_free_bytes < 5 * 1024 ** 3;

  return (
    <main className="single monitor">
      <section className={`run-state monitor-state ${s.state}`} role="status" aria-live="polite">
        <div className="run-state-label">{view.loaded ? LABEL[s.state] : "…"}</div>
        {s.state === "running" && (
          <div className="run-block">
            {p ? `Block ${p.block + 1}/${p.block_count}: ` : ""}
            {s.block_name}
          </div>
        )}
        {detail(s) && <div className="run-detail">{detail(s)}</div>}
        {s.state === "running" && view.exposure && (
          <ExposureCountdown
            endsAt={view.exposure.endsAt}
            duration_s={view.exposure.info.duration_s}
            kind={view.exposure.info.kind}
          />
        )}
        {view.sequence && <div className="small muted">{view.sequence.name}</div>}
        {view.error && <div className="small bad-text">{view.error}</div>}
      </section>

      {p && (
        <section className="card monitor-progress">
          <div className="run-numbers">
            <div>
              <span className="big-num">
                {p.frame}
                {p.of ? <span className="muted">/{p.of}</span> : null}
              </span>
              <span className="small muted"> frame</span>
            </div>
            <div>
              <span className="big-num ok-text">{p.accepted}</span>
              <span className="small muted"> ok</span>
            </div>
            <div>
              <span className={`big-num ${p.rejected ? "bad-text" : ""}`}>{p.rejected}</span>
              <span className="small muted"> rej.</span>
            </div>
          </div>
          {p.of ? <ProgressBar value={Math.min(1, p.accepted / p.of)} label="Block progress" /> : null}
          <div className="monitor-line">
            elapsed {duration(p.elapsed_s)}
            {p.eta_s != null && ` · ends ~${clock(new Date(Date.now() + p.eta_s * 1000))}`}
          </div>
        </section>
      )}

      {(active || canResume) && (
        <div className="monitor-controls">
          {canResume ? (
            <button className="primary huge" onClick={() => void cmd("Resume", sequenceApi.resume)} disabled={!!busy}>
              ▶ Resume
            </button>
          ) : (
            pausePending ? (
              <button className="huge" onClick={() => void cmd("Cancel pause", sequenceApi.resume)} disabled={!!busy}>
                Cancel pause
              </button>
            ) : (
              <button className="huge" onClick={() => void cmd("Pause", sequenceApi.pause)} disabled={!canPause || !!busy}>
                ❚❚ Pause
              </button>
            )
          )}
          <button className="huge reject" onClick={abort} disabled={!!busy || s.state === "stopping"}>
            ■ Abort
          </button>
        </div>
      )}
      {pausePending && (
        <p className="monitor-line warn-text">Pause requested: it takes effect when this exposure ends.</p>
      )}
      {error && (
        <p className="bad-text" role="alert">
          {error}
        </p>
      )}

      {view.alerts.length > 0 && (
        <section className="card">
          <h2>Alerts</h2>
          <ul className="monitor-alerts" aria-label="Latest alerts">
            {view.alerts.slice(0, 5).map(({ ts, alert }, i) => (
              <li key={`${ts}-${i}`} className={`alert-item ${alert.level}`}>
                <span className="monitor-alert-time">{clock(ts)}</span> {alert.message}
              </li>
            ))}
          </ul>
        </section>
      )}

      <section className="card">
        <h2>Last frame</h2>
        {lastFrame && (
          <div className="monitor-line">
            #{lastFrame.index} {lastFrame.kind} {lastFrame.exposure_s}s ·{" "}
            <span className={lastFrame.accepted ? "ok-text" : "bad-text"}>
              {lastFrame.accepted ? "accepted" : `rejected${lastFrame.reason ? `: ${lastFrame.reason}` : ""}`}
            </span>
            {lastFrame.quality && ` · HFR ${num(lastFrame.quality.hfr, 2)} · ${lastFrame.quality.stars} stars`}
            <span className="small muted"> · {clock(lastFrame.utc)}</span>
          </div>
        )}
        {seqPreview !== undefined && !seqPreviewFailed ? (
          <figure>
            <img
              src={`/api/v1/sequence/last.jpg?seq=${seqPreview}`}
              alt="Latest sequence frame"
              onError={() => setSeqPreviewFailed(true)}
            />
            <figcaption className="small muted">Latest sequence frame (auto-stretched preview)</figcaption>
          </figure>
        ) : shot && camera ? (
          <figure>
            <img src={api.lastJpegUrl(shot.camera, shot.seq)} alt={`Frame ${shot.seq}`} />
            <figcaption className="small muted">
              Preview of #{shot.seq} ({shot.meta.kind} {shot.meta.exposure_s}s, {clock(shot.meta.date_obs ?? null)})
            </figcaption>
          </figure>
        ) : (
          !lastFrame && <p className="small muted">No frame yet.</p>
        )}
      </section>

      {sys?.guider_connected && (
        <section className="card">
          <h2>
            Guiding <span className="small muted">{guide?.app_state ?? ""}</span>
          </h2>
          <GuideGraph ra={ra} dec={dec} />
          <div className="monitor-line">
            RMS{" "}
            <strong>
              {scale ? `${num(total * scale, 2)}″` : `${num(total, 2)} px`}
            </strong>{" "}
            <span className="small">
              <span className="ra-key">RA</span> {scale ? `${num(rms(ra) * scale, 2)}″` : num(rms(ra), 2)} ·{" "}
              <span className="dec-key">Dec</span> {scale ? `${num(rms(dec) * scale, 2)}″` : num(rms(dec), 2)}
            </span>
          </div>
        </section>
      )}

      <section className="card monitor-system">
        <div className={`monitor-stat ${lowBattery ? "bad-text" : ""}`}>
          <span className="small muted">Laptop battery</span>
          <strong>{battery ? `${Math.round(battery.percent)}%${battery.on_ac ? " ⚡" : ""}` : "–"}</strong>
        </div>
        <div className={`monitor-stat ${lowDisk ? "bad-text" : ""}`}>
          <span className="small muted">Disk free</span>
          <strong>{bytes(sys?.disk_free_bytes)}</strong>
        </div>
        <div className="monitor-stat">
          <span className="small muted">Screen</span>
          <strong>{wake === "on" ? "kept on" : !active ? "–" : wake === "off" ? "…" : "may sleep*"}</strong>
        </div>
      </section>
      {active && (wake === "denied" || wake === "unsupported") && (
        <p className="small muted">
          * Keep the screen on yourself: the wake lock {wake === "unsupported" && window.isSecureContext ? "is not supported by this browser" : "needs HTTPS (start astrod with --tls and trust its certificate)"}.
        </p>
      )}
      {!sound ? (
        <button className="big" onClick={enableSound}>
          🔔 Enable alert sound &amp; vibration
        </button>
      ) : (
        <p className="small muted">Alert sound on (keep this page open).</p>
      )}
    </main>
  );
}

function GuideGraph({ ra, dec }: { ra: number[]; dec: number[] }) {
  const w = 320;
  const h = 110;
  const lim = 3;
  const line = (v: number[]) =>
    v
      .map((y, i) => `${(i / (GRAPH_POINTS - 1)) * w},${h / 2 - (Math.max(-lim, Math.min(lim, y)) / lim) * (h / 2)}`)
      .join(" ");
  return (
    <svg className="graph" viewBox={`0 0 ${w} ${h}`} preserveAspectRatio="none" role="img" aria-label="Guide graph (±3 px)">
      <line x1={0} x2={w} y1={h / 2} y2={h / 2} className="axis" />
      <polyline points={line(ra)} className="ra" />
      <polyline points={line(dec)} className="dec" />
    </svg>
  );
}
