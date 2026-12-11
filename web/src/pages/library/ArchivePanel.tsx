// Move (or copy) a target's raw lights to an archive folder, and back.
import { useEffect, useState } from "react";
import { errorText, syncApi, type ArchiveDone, type ServerEvent, type Target } from "../../api";
import { ProgressBar } from "../../components";
import { useServerEvent } from "../../events";
import { bytes } from "../settings/SettingsPage";

const ROOT_KEY = "library.archiveRoot";

export function ArchivePanel({ target, onDone }: { target: Target; onDone: () => void }) {
  const [open, setOpen] = useState(false);
  const [root, setRoot] = useState(() => localStorage.getItem(ROOT_KEY) ?? "");
  const [copy, setCopy] = useState(false);
  const [progress, setProgress] = useState<{ done: number; total: number; current: string }>();
  const [running, setRunning] = useState(false);
  const [result, setResult] = useState<ArchiveDone>();
  const [error, setError] = useState<string>();
  const archived = target.archived_count ?? 0;

  useEffect(() => {
    setResult(undefined);
    setError(undefined);
  }, [target.id]);

  useServerEvent("archive.", (e: ServerEvent) => {
    if (e.type === "archive.progress") {
      setRunning(true);
      setProgress(e.data as { done: number; total: number; current: string });
    } else if (e.type === "archive.done") {
      const d = e.data as ArchiveDone;
      setRunning(false);
      setProgress(undefined);
      if (d.target_id === target.id) setResult(d);
      onDone();
    }
  });

  const start = async (what: "archive" | "restore") => {
    setError(undefined);
    setResult(undefined);
    try {
      if (what === "archive") {
        localStorage.setItem(ROOT_KEY, root.trim());
        await syncApi.archive(target.id, root.trim(), copy);
      } else {
        if (!confirm(`Move the ${archived} archived raw frames of ${target.name} back into the library?`)) return;
        await syncApi.restore(target.id);
      }
      setRunning(true);
    } catch (e) {
      setError(errorText(e));
    }
  };

  return (
    <div className="archive-panel">
      <div className="row">
        <button className="ghost small-btn" onClick={() => setOpen((o) => !o)} aria-expanded={open}>
          Archive raws…
        </button>
        {archived > 0 && (
          <>
            <span className="pill info">{archived} archived</span>
            <button className="ghost small-btn" onClick={() => void start("restore")} disabled={running}>
              Restore
            </button>
          </>
        )}
      </div>
      {open && (
        <div className="archive-form">
          <p className="small muted">
            Moves the raw light frames of {target.name} to an archive folder (any drive or <code>\\server\share</code>,
            outside the library). Each file is verified before the library copy is removed; previews, sidecars and the
            index stay here, and stacking still reads the archive when it is reachable.
          </p>
          <div className="row">
            <label className="grow">
              Archive folder
              <input value={root} onChange={(e) => setRoot(e.target.value)} placeholder="\\nas\astro-archive" spellCheck={false} />
            </label>
            <label>
              Mode
              <select value={copy ? "copy" : "move"} onChange={(e) => setCopy(e.target.value === "copy")}>
                <option value="move">Move (free library space)</option>
                <option value="copy">Copy (keep both)</option>
              </select>
            </label>
            <button className="primary" disabled={!root.trim() || running} onClick={() => void start("archive")}>
              {copy ? "Copy to archive" : "Move to archive"}
            </button>
            {running && (
              <button className="ghost" onClick={() => void syncApi.cancel().catch(() => undefined)}>
                Cancel
              </button>
            )}
          </div>
        </div>
      )}
      {running && (
        <div aria-live="polite">
          <ProgressBar value={progress && progress.total ? progress.done / progress.total : 0} label="Archive progress" />
          <p className="small muted path">{progress ? `${progress.done}/${progress.total} · ${progress.current}` : "Starting…"}</p>
        </div>
      )}
      {error && (
        <p className="bad-text small" role="alert">
          {error}
        </p>
      )}
      {result &&
        (result.ok ? (
          <p className={`small ${result.report.failed.length ? "warn-text" : "ok-text"}`}>
            {result.report.cancelled ? "Cancelled: " : "✓ "}
            {result.report.moved} frames moved ({bytes(result.report.bytes)}), {result.report.unchanged} already in place
            {result.report.failed.length > 0 && `, ${result.report.failed.length} failed: ${result.report.failed[0][0]}: ${result.report.failed[0][1]}`}
          </p>
        ) : (
          <p className="small bad-text">Archive failed: {result.error}</p>
        ))}
    </div>
  );
}
