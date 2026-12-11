import { useCallback, useEffect, useMemo, useState } from "react";
import {
  ApiError,
  errorText,
  libraryApi,
  type FrameKind,
  type FrameStatus,
  type LibraryFrame,
  type LibraryStack,
  type Master,
  type ServerEvent,
  type Session,
  type Target,
} from "../../api";
import { Empty, Loading } from "../../components";
import { useServerEvent } from "../../events";
import { hhmm } from "../../format";
import { ArchivePanel } from "./ArchivePanel";
import { BlinkViewer } from "./BlinkViewer";
import { FrameTable, sortFrames, type Sort } from "./FrameTable";
import { IngestPanel } from "./IngestPanel";
import { MastersList, StacksList } from "./MastersStacks";
import { QualityChart } from "./QualityChart";
import { TargetList, type Selection } from "./TargetList";

const CALIBRATION_KINDS: FrameKind[] = ["dark", "flat", "bias", "darkflat"];

function hashSelection(): Selection | undefined {
  const m = /^#\/library\/(\d+|calibration)/.exec(location.hash);
  if (!m) return undefined;
  return m[1] === "calibration" ? "calibration" : Number(m[1]);
}

export function LibraryPage({ onError }: { onError: (e?: string) => void }) {
  const [targets, setTargets] = useState<Target[]>();
  const [root, setRoot] = useState<string>();
  const [unavailable, setUnavailable] = useState<string>();
  const [selection, setSelection] = useState<Selection | undefined>(hashSelection);
  const [sessions, setSessions] = useState<Session[]>([]);
  const [session, setSession] = useState<number>();
  const [kind, setKind] = useState<FrameKind | "">("light");
  const [status, setStatus] = useState<FrameStatus | "">("");
  const [frames, setFrames] = useState<LibraryFrame[]>();
  const [framesError, setFramesError] = useState<string>();
  const [sort, setSort] = useState<Sort>({ key: "time", desc: false });
  const [selected, setSelected] = useState<Set<number>>(new Set());
  const [blink, setBlink] = useState<number>();
  const [masters, setMasters] = useState<Master[]>([]);
  const [stacks, setStacks] = useState<LibraryStack[]>([]);
  const [refresh, setRefresh] = useState(0);
  const [bulkBusy, setBulkBusy] = useState(false);

  const loadTargets = useCallback(() => {
    libraryApi.targets().then(
      (t) => {
        setTargets(t);
        setUnavailable(undefined);
        setSelection((s) => (s === "calibration" || t.some((x) => x.id === s) ? s : t[0]?.id));
      },
      (e) => {
        if (e instanceof ApiError && e.status === 503) setUnavailable(e.message);
        else onError(`Library: ${errorText(e)}`);
        setTargets([]);
      },
    );
    libraryApi.info().then((i) => setRoot(i.root), () => undefined);
    libraryApi.masters().then(setMasters, () => undefined);
  }, [onError]);

  useEffect(loadTargets, [loadTargets]);

  useServerEvent("library.", (e: ServerEvent) => {
    if (e.type === "library.changed") {
      loadTargets();
      setRefresh((r) => r + 1);
    } else if (e.type === "library.frame") {
      const f = e.data as LibraryFrame;
      setFrames((list) => list?.map((x) => (x.id === f.id ? f : x)));
    }
  });
  useServerEvent("job.progress", (e: ServerEvent) => {
    const j = e.data as { state: string; kind: string };
    if (j.kind === "stack" && j.state === "done") setRefresh((r) => r + 1);
  });

  // Selection → sessions, default kind filter, hash.
  useEffect(() => {
    setSession(undefined);
    setSelected(new Set());
    setBlink(undefined);
    setSessions([]);
    setFrames(undefined);
    if (selection === undefined) return;
    history.replaceState(null, "", `#/library/${selection}`);
    if (selection === "calibration") {
      setKind("");
      return;
    }
    setKind("light");
    libraryApi.sessions(selection).then(setSessions, (e) => onError(`Sessions: ${errorText(e)}`));
  }, [selection, onError]);

  // Frames for the current filters.
  useEffect(() => {
    if (selection === undefined) return;
    let alive = true;
    setFramesError(undefined);
    const st = status || undefined;
    const req =
      selection === "calibration"
        ? Promise.all(
            (kind ? [kind] : CALIBRATION_KINDS).map((k) => libraryApi.frames({ kind: k, status: st })),
          ).then((l) => l.flat())
        : libraryApi.frames({ target: selection, session, kind: kind || undefined, status: st });
    req.then(
      (f) => alive && setFrames(f),
      (e) => alive && setFramesError(errorText(e)),
    );
    return () => {
      alive = false;
    };
  }, [selection, session, kind, status, refresh]);

  useEffect(() => {
    if (typeof selection !== "number") return setStacks([]);
    libraryApi.stacks(selection).then(setStacks, () => setStacks([]));
  }, [selection, refresh]);

  const sorted = useMemo(() => (frames ? sortFrames(frames, sort) : []), [frames, sort]);
  const cameras = useMemo(() => new Set((frames ?? []).map((f) => f.camera)), [frames]);

  const markOne = async (f: LibraryFrame, s: FrameStatus) => {
    try {
      const updated = await libraryApi.setStatus(f.id, s, s === "rejected" ? "rejected in blink review" : undefined);
      setFrames((list) => list?.map((x) => (x.id === updated.id ? updated : x)));
    } catch (e) {
      onError(`Frame ${f.id}: ${errorText(e)}`);
    }
  };

  const bulk = async (s: FrameStatus) => {
    if (selected.size === 0) return;
    setBulkBusy(true);
    try {
      await libraryApi.setStatusBulk([...selected], s, s === "rejected" ? "rejected in review" : undefined);
      setSelected(new Set());
      setRefresh((r) => r + 1);
      loadTargets();
    } catch (e) {
      onError(`Update ${selected.size} frames: ${errorText(e)}`);
    } finally {
      setBulkBusy(false);
    }
  };

  if (targets === undefined) return <Loading what="Loading library" />;
  if (unavailable)
    return (
      <main className="single">
        <section className="card wide">
          <h2>Library</h2>
          <Empty title="No library is open">
            {unavailable}. The library indexes your frames by target and night, stores quality metrics and masters.
          </Empty>
        </section>
      </main>
    );

  const target = typeof selection === "number" ? targets.find((t) => t.id === selection) : undefined;
  const counts = { pending: 0, accepted: 0, rejected: 0 };
  for (const f of frames ?? []) counts[f.status]++;

  return (
    <main className="library">
      <aside className="card lib-side">
        <h2>Targets</h2>
        {targets.length === 0 && (
          <p className="muted small">No targets yet — ingest a folder of lights below to get started.</p>
        )}
        <TargetList
          targets={targets}
          selected={selection}
          onSelect={setSelection}
          sessions={sessions}
          session={session}
          onSession={setSession}
        />
        {root && (
          <p className="muted small path" title={root}>
            Library: {root}
          </p>
        )}
      </aside>

      <div className="lib-main">
        {selection !== undefined && (
          <section className="card">
            <div className="card-head">
              <h2>
                {target ? target.name : "Calibration frames"}
                {target && (
                  <span className="muted small">
                    {" "}
                    {target.frame_count} frames · {hhmm(target.total_exposure_s)}
                  </span>
                )}
              </h2>
              <span className="spacer" />
              {target && (
                <a className="button" href={`#/stack/${target.id}`}>
                  Stack…
                </a>
              )}
            </div>
            {target && (
              <ArchivePanel
                target={target}
                onDone={() => {
                  loadTargets();
                  libraryApi.sessions(target.id).then(setSessions, () => undefined);
                  setRefresh((r) => r + 1);
                }}
              />
            )}
            <div className="row">
              <label>
                Kind
                <select value={kind} onChange={(e) => setKind(e.target.value as FrameKind | "")}>
                  <option value="">All</option>
                  {(selection === "calibration" ? CALIBRATION_KINDS : (["light", ...CALIBRATION_KINDS] as FrameKind[])).map(
                    (k) => (
                      <option key={k} value={k}>
                        {k}
                      </option>
                    ),
                  )}
                </select>
              </label>
              <label>
                Status
                <select value={status} onChange={(e) => setStatus(e.target.value as FrameStatus | "")}>
                  <option value="">All</option>
                  <option value="pending">Pending</option>
                  <option value="accepted">Accepted</option>
                  <option value="rejected">Rejected</option>
                </select>
              </label>
              {sessions.length > 0 && (
                <label>
                  Session
                  <select
                    value={session ?? ""}
                    onChange={(e) => setSession(e.target.value ? Number(e.target.value) : undefined)}
                  >
                    <option value="">All</option>
                    {sessions.map((s) => (
                      <option key={s.id} value={s.id}>
                        {s.date}
                      </option>
                    ))}
                  </select>
                </label>
              )}
              <button onClick={() => setBlink(0)} disabled={sorted.length === 0}>
                ▶ Blink
              </button>
            </div>
            {frames && (
              <p className="small muted">
                {frames.length} shown · {counts.pending} pending · {counts.accepted} accepted · {counts.rejected}{" "}
                rejected. Click a row to open it in the blink viewer.
              </p>
            )}
            {selected.size > 0 && (
              <div className="bulk-bar" role="toolbar" aria-label="Bulk actions">
                <span>{selected.size} selected</span>
                <button className="accept" disabled={bulkBusy} onClick={() => bulk("accepted")}>
                  Accept
                </button>
                <button className="reject" disabled={bulkBusy} onClick={() => bulk("rejected")}>
                  Reject
                </button>
                <button disabled={bulkBusy} onClick={() => bulk("pending")}>
                  Reset to pending
                </button>
                <button className="ghost" onClick={() => setSelected(new Set())}>
                  Clear
                </button>
              </div>
            )}
            {kind === "light" && frames && (
              <QualityChart
                frames={frames}
                onPick={(f) => {
                  const i = sorted.findIndex((x) => x.id === f.id);
                  if (i >= 0) setBlink(i);
                }}
              />
            )}
            {framesError && <p className="bad-text small">{framesError}</p>}
            {!frames && !framesError && <Loading what="Loading frames" />}
            {frames && frames.length === 0 && (
              <Empty title="No frames match">
                {status || session !== undefined ? "Try clearing the filters." : "Ingest frames for this target below."}
              </Empty>
            )}
            {frames && frames.length > 0 && (
              <FrameTable
                frames={sorted}
                sort={sort}
                onSort={setSort}
                selected={selected}
                onSelected={setSelected}
                onOpen={setBlink}
                current={blink !== undefined ? sorted[blink]?.id : undefined}
              />
            )}
          </section>
        )}

        <section className="card">
          <details open={targets.length === 0}>
            <summary>
              <h2 className="inline-h">Ingest frames</h2>
            </summary>
            <IngestPanel />
          </details>
        </section>

        {target && (
          <section className="card">
            <h2>Stacks of {target.name}</h2>
            <StacksList stacks={stacks} />
          </section>
        )}

        <section className="card">
          <details>
            <summary>
              <h2 className="inline-h">Master calibration frames ({masters.length})</h2>
            </summary>
            <MastersList masters={masters} cameras={cameras} />
          </details>
        </section>
      </div>

      {blink !== undefined && sorted.length > 0 && (
        <BlinkViewer
          frames={sorted}
          index={Math.min(blink, sorted.length - 1)}
          setIndex={(u) => setBlink((b) => (typeof u === "function" ? u(b ?? 0) : u))}
          onStatus={markOne}
          onClose={() => setBlink(undefined)}
        />
      )}
    </main>
  );
}
