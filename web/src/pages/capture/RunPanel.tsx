import { useState } from "react";
import { errorText } from "../../api";
import { ProgressBar } from "../../components";
import { basename, clock, duration, num } from "../../format";
import { beep, unlockAudio, vibrate, type WakeState } from "./notify";
import { RunChart } from "./RunChart";
import { sequenceApi, type FrameRecord, type RunnerState } from "./types";
import type { SeqView } from "./useSequence";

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

/** Live state, controls, progress, frames, chart and alerts of the running sequence. */
export function RunPanel({ view, wake, onChanged }: { view: SeqView; wake: WakeState; onChanged: () => void }) {
  const [busy, setBusy] = useState<string>();
  const [error, setError] = useState<string>();
  const s = view.state;
  const p = view.progress;

  const cmd = async (name: string, f: () => Promise<unknown>) => {
    unlockAudio();
    setBusy(name);
    setError(undefined);
    try {
      await f();
      onChanged();
    } catch (e) {
      setError(`${name}: ${errorText(e)}`);
    } finally {
      setBusy(undefined);
    }
  };
  const abort = () => {
    if (confirm("Abort the sequence? The current exposure is discarded.")) void cmd("Abort", sequenceApi.abort);
  };

  const active = ["running", "paused", "waiting_for_user", "waiting_for_guider"].includes(s.state);
  const canResume = s.state === "paused" || s.state === "waiting_for_user";
  const canPause = s.state === "running" || s.state === "waiting_for_guider";
  const lights = view.frames.filter((f) => f.kind === "light");
  const frameFraction = p && p.of ? Math.min(1, p.accepted / p.of) : undefined;

  return (
    <div className="run">
      <div className={`run-state ${s.state}`} role="status" aria-live="polite">
        <div className="run-state-label">{LABEL[s.state]}</div>
        {s.state === "running" && (
          <div className="run-block">
            Block {s.block + 1}
            {p ? ` of ${p.block_count}` : ""}: {s.block_name}
          </div>
        )}
        {detail(s) && <div className="run-detail">{detail(s)}</div>}
        {view.sequence && <div className="small muted">{view.sequence.name}</div>}
        {canResume && (
          <button className="primary huge" onClick={() => void cmd("Resume", sequenceApi.resume)} disabled={!!busy}>
            {busy === "Resume" ? "Resuming…" : "▶ Resume"}
          </button>
        )}
      </div>

      {active && (
        <div className="run-controls">
          <button onClick={() => void cmd("Pause", sequenceApi.pause)} disabled={!canPause || !!busy}>
            ❚❚ Pause
          </button>
          <button onClick={() => void cmd("Skip", sequenceApi.skip)} disabled={!!busy}>
            ⏭ Skip block
          </button>
          <button className="reject" onClick={abort} disabled={!!busy}>
            ■ Abort
          </button>
        </div>
      )}
      {error && (
        <p className="small bad-text" role="alert">
          {error}
        </p>
      )}

      {p && (
        <div className="run-progress">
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
          {frameFraction !== undefined && <ProgressBar value={frameFraction} label="Block progress" />}
          <div className="small muted">
            Block {p.block + 1}/{p.block_count} {p.block_name} · elapsed {duration(p.elapsed_s)}
            {p.eta_s != null && ` · block ends in ~${duration(p.eta_s)} (${clock(new Date(Date.now() + p.eta_s * 1000))})`}
            {(view.dithers.ok > 0 || view.dithers.failed > 0) &&
              ` · dithers ${view.dithers.ok}${view.dithers.failed ? ` (${view.dithers.failed} failed)` : ""}`}
          </div>
        </div>
      )}

      {!p && !active && s.state === "idle" && view.loaded && (
        <p className="muted small">No sequence has run yet. Build one below and press Start.</p>
      )}

      {view.alerts.length > 0 && <AlertList alerts={view.alerts} />}

      {lights.length > 0 && <RunChart frames={view.frames} />}
      {view.frames.length > 0 && <FrameList frames={view.frames} />}

      <div className="run-foot small muted">
        <span>
          Screen:{" "}
          {wake === "on"
            ? "kept awake"
            : wake === "unsupported"
              ? "wake lock not supported"
              : wake === "denied"
                ? "wake lock refused (needs HTTPS or localhost)"
                : "normal"}
        </span>
        <button
          className="ghost small-btn"
          onClick={() => {
            unlockAudio();
            setTimeout(() => {
              beep(false);
              vibrate(false);
            }, 50);
          }}
        >
          Test alert sound
        </button>
        {view.output && (
          <span className="path" title={view.output}>
            Saving to {view.output}
          </span>
        )}
      </div>
    </div>
  );
}

function AlertList({ alerts }: { alerts: SeqView["alerts"] }) {
  const [all, setAll] = useState(false);
  const shown = all ? alerts : alerts.slice(0, 4);
  return (
    <div className="alerts">
      <ul aria-label="Alerts">
        {shown.map(({ ts, alert }, i) => (
          <li key={`${ts}-${i}`} className={`alert-item ${alert.level}`}>
            <span className="small muted">{clock(ts)}</span> {alert.message}
          </li>
        ))}
      </ul>
      {alerts.length > 4 && (
        <button className="ghost small-btn" onClick={() => setAll((a) => !a)}>
          {all ? "Fewer" : `All ${alerts.length} alerts`}
        </button>
      )}
    </div>
  );
}

function FrameList({ frames }: { frames: FrameRecord[] }) {
  const [all, setAll] = useState(false);
  const rev = [...frames].reverse();
  const shown = all ? rev : rev.slice(0, 15);
  return (
    <div className="run-frames">
      <table className="data compact">
        <thead>
          <tr>
            <th>#</th>
            <th>Time</th>
            <th className="num" title="Half-flux radius, px">
              HFR
            </th>
            <th className="num">Stars</th>
            <th className="num" title="Eccentricity">
              Ecc.
            </th>
            <th className="num" title="Guide RMS, arcsec (px)">
              RMS
            </th>
            <th aria-label="Accepted" />
          </tr>
        </thead>
        <tbody>
          {shown.map((f) => {
            const q = f.quality;
            const g = f.guide;
            return (
              <tr key={f.path} className={f.accepted ? undefined : "rejected"} title={basename(f.path)}>
                <td>
                  {f.kind === "light" ? f.index : `${f.kind[0].toUpperCase()}${f.index}`}
                </td>
                <td>{clock(f.utc)}</td>
                <td className="num">{num(q?.hfr, 2)}</td>
                <td className="num">{q?.stars ?? "–"}</td>
                <td className="num">{num(q?.eccentricity, 2)}</td>
                <td className="num">
                  {g ? (g.rms_arcsec != null ? `${num(g.rms_arcsec, 2)}″` : `${num(g.rms_px, 2)}px`) : "–"}
                  {g?.star_lost && <span className="bad-text" title="Guide star lost"> !</span>}
                </td>
                <td>
                  {f.accepted ? (
                    <span className="ok-text" aria-label="accepted">
                      ✓
                    </span>
                  ) : (
                    <span className="bad-text" aria-label="rejected">
                      ✗
                    </span>
                  )}
                </td>
              </tr>
            );
          })}
        </tbody>
      </table>
      <ul className="reasons small">
        {shown
          .filter((f) => !f.accepted && f.reason)
          .slice(0, 5)
          .map((f) => (
            <li key={f.path}>
              <span className="bad-text">#{f.index}</span> {f.reason}
            </li>
          ))}
      </ul>
      {frames.length > 15 && (
        <button className="ghost small-btn" onClick={() => setAll((a) => !a)}>
          {all ? "Show last 15" : `Show all ${frames.length} frames`}
        </button>
      )}
    </div>
  );
}
