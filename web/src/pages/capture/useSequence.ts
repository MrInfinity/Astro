import { useCallback, useEffect, useReducer } from "react";
import { errorText, type ServerEvent } from "../../api";
import { useServerEvent } from "../../events";
import { beep, vibrate } from "./notify";
import {
  isFrameRecord,
  sequenceApi,
  type Alert,
  type ExposureInfo,
  type FrameRecord,
  type LogLine,
  type RunnerState,
  type Sequence,
  type SequenceProgress,
} from "./types";

const MAX_LOG = 100;
const MAX_ALERTS = 50;

export interface SeqView {
  state: RunnerState;
  sequence?: Sequence;
  output?: string;
  progress?: SequenceProgress;
  frames: FrameRecord[];
  alerts: { ts: string; alert: Alert }[];
  log: { ts: string; line: LogLine }[];
  dithers: { ok: number; failed: number };
  /** A pause is requested (takes effect before the next exposure). */
  pausePending: boolean;
  /** Exposure in progress; `endsAt` is on this device's clock, so phone/laptop clock skew doesn't matter. */
  exposure?: { info: ExposureInfo; endsAt: number };
  loaded: boolean;
  error?: string;
}

const EMPTY: SeqView = {
  state: { state: "idle" },
  frames: [],
  alerts: [],
  log: [],
  dithers: { ok: 0, failed: 0 },
  pausePending: false,
  loaded: false,
};

type Action =
  | {
      kind: "status";
      state: RunnerState;
      sequence?: Sequence;
      output?: string;
      pausePending: boolean;
      exposure?: { info: ExposureInfo; endsAt: number };
    }
  | { kind: "replay"; events: ServerEvent[] }
  | { kind: "event"; event: ServerEvent }
  | { kind: "error"; error: string }
  | { kind: "reset" };

const STARTABLE = ["idle", "finished", "failed"];

function apply(v: SeqView, e: ServerEvent): SeqView {
  switch (e.type) {
    case "sequence.state": {
      const d = e.data as { state: RunnerState; previous: RunnerState };
      // A new run: clear the previous run's frames and alerts.
      if (STARTABLE.includes(d.previous.state) && d.state.state === "running")
        return { ...EMPTY, loaded: true, sequence: v.sequence, output: v.output, state: d.state };
      const running = d.state.state === "running" || d.state.state === "waiting_for_guider";
      return {
        ...v,
        state: d.state,
        pausePending: running && v.pausePending,
        exposure: d.state.state === "running" ? v.exposure : undefined,
      };
    }
    case "sequence.exposure": {
      const info = e.data as ExposureInfo;
      return { ...v, exposure: { info, endsAt: Date.now() + info.duration_s * 1000 } };
    }
    case "sequence.pause_pending":
      return { ...v, pausePending: (e.data as { pending: boolean }).pending };
    case "sequence.progress":
      return { ...v, progress: e.data as SequenceProgress };
    case "sequence.frame":
    case "frame.captured": // older servers
      if (!isFrameRecord(e.data)) return v; // a manual exposure, not part of the sequence
      return { ...v, frames: [...v.frames, e.data], exposure: undefined };
    case "guide.dither": {
      const ok = (e.data as { ok: boolean }).ok;
      return { ...v, dithers: { ok: v.dithers.ok + (ok ? 1 : 0), failed: v.dithers.failed + (ok ? 0 : 1) } };
    }
    case "alert":
      return { ...v, alerts: [{ ts: e.ts, alert: e.data as Alert }, ...v.alerts].slice(0, MAX_ALERTS) };
    case "log":
      return { ...v, log: [{ ts: e.ts, line: e.data as LogLine }, ...v.log].slice(0, MAX_LOG) };
    default:
      return v;
  }
}

function reducer(v: SeqView, a: Action): SeqView {
  switch (a.kind) {
    case "status":
      return {
        ...v,
        loaded: true,
        state: a.state,
        sequence: a.sequence ?? v.sequence,
        output: a.output ?? v.output,
        pausePending: a.pausePending,
        exposure: a.exposure,
      };
    case "replay": {
      // The session log holds this run only; keep the authoritative state from GET /sequence.
      let r: SeqView = { ...EMPTY, loaded: true, state: v.state, sequence: v.sequence, output: v.output };
      for (const e of a.events) r = apply(r, e);
      // Old exposure events would restart their countdowns now: keep the server's live figures.
      return { ...r, state: v.state, pausePending: v.pausePending, exposure: v.exposure };
    }
    case "event":
      return apply(v, a.event);
    case "error":
      return { ...v, loaded: true, error: a.error };
    case "reset":
      return { ...EMPTY, loaded: true };
  }
}

const EVENT_TYPES = new Set([
  "sequence.state",
  "sequence.progress",
  "sequence.exposure",
  "sequence.pause_pending",
  "sequence.frame", "frame.captured", "guide.dither", "alert", "log"]);

/** Live view of the sequencer: restored from `GET /sequence` + `/sequence/log`, then kept current from events. */
export function useSequence() {
  const [view, dispatch] = useReducer(reducer, EMPTY);

  const refresh = useCallback(async () => {
    try {
      const s = await sequenceApi.status();
      dispatch({
        kind: "status",
        state: s.state,
        sequence: s.sequence,
        output: s.output,
        pausePending: !!s.pause_pending,
        exposure: s.exposure ? { info: s.exposure.info, endsAt: Date.now() + s.exposure.remaining_s * 1000 } : undefined,
      });
      if (s.sequence) {
        const events = await sequenceApi.log().catch(() => []);
        dispatch({ kind: "replay", events });
      }
    } catch (e) {
      dispatch({ kind: "error", error: errorText(e) });
    }
  }, []);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  useServerEvent("", (e: ServerEvent) => {
    if (e.type === "hello") {
      void refresh();
      return;
    }
    if (!EVENT_TYPES.has(e.type)) return;
    dispatch({ kind: "event", event: e });
    if (e.type === "alert") {
      const a = e.data as Alert;
      if (a.level === "warning" || a.level === "critical") {
        vibrate(a.level === "critical");
        beep(a.level === "critical");
      }
    }
  });

  return { view, refresh, reset: () => dispatch({ kind: "reset" }) };
}
