import { useEffect, useState, type FormEvent } from "react";
import {
  errorText,
  libraryApi,
  type FrameKind,
  type ImportMode,
  type IngestProgress,
  type IngestReport,
  type ServerEvent,
} from "../../api";
import { ProgressBar } from "../../components";
import { useServerEvent } from "../../events";
import { basename } from "../../format";
import { loadSites } from "../../sites";

const FORM_KEY = "library.ingest";

interface Form {
  source: string;
  target: string;
  kind: FrameKind | "";
  mode: ImportMode;
  analyze: boolean;
  site: string;
}

function loadForm(): Form {
  const d: Form = { source: "", target: "", kind: "", mode: "hard_link_or_copy", analyze: true, site: "" };
  try {
    return { ...d, ...(JSON.parse(localStorage.getItem(FORM_KEY) ?? "{}") as Partial<Form>) };
  } catch {
    return d;
  }
}

/** Import a folder of frames into the library, with live progress from `library.ingest` events. */
export function IngestPanel() {
  const [form, setForm] = useState<Form>(loadForm);
  const [running, setRunning] = useState(false);
  const [starting, setStarting] = useState(false);
  const [progress, setProgress] = useState<IngestProgress>();
  const [report, setReport] = useState<IngestReport>();
  const [error, setError] = useState<string>();
  const sites = loadSites();

  // An ingest started earlier (or from another device) is still running.
  useEffect(() => {
    libraryApi.ingestStatus().then(
      (s) => s.running && setRunning(true),
      () => undefined,
    );
  }, []);

  useServerEvent("library.ingest", (e: ServerEvent) => {
    if (e.type === "library.ingest") {
      setRunning(true);
      setProgress(e.data as IngestProgress);
    } else if (e.type === "library.ingest_done") {
      setRunning(false);
      const d = e.data as IngestReport | { error: string };
      if ("error" in d) {
        setError(d.error);
        setReport(undefined);
      } else {
        setReport(d);
        setError(undefined);
      }
    }
  });

  const set = <K extends keyof Form>(k: K, v: Form[K]) => setForm((f) => ({ ...f, [k]: v }));

  const start = async (e: FormEvent) => {
    e.preventDefault();
    if (!form.source.trim()) return;
    localStorage.setItem(FORM_KEY, JSON.stringify(form));
    setStarting(true);
    setError(undefined);
    setReport(undefined);
    setProgress(undefined);
    try {
      await libraryApi.ingest(form.source.trim(), {
        mode: form.mode,
        analyze: form.analyze,
        target: form.target.trim() || undefined,
        kind: form.kind || undefined,
        site: form.site.trim() || undefined,
      });
      setRunning(true);
    } catch (err) {
      setError(errorText(err));
    } finally {
      setStarting(false);
    }
  };

  const cancel = async () => {
    try {
      await libraryApi.cancelIngest();
    } catch (err) {
      setError(errorText(err));
    }
  };

  return (
    <form onSubmit={start} className="ingest">
      <div className="row">
        <label className="grow">
          Source folder (on the astrod machine)
          <input
            value={form.source}
            onChange={(e) => set("source", e.target.value)}
            placeholder="D:\DCIM\100D5600 or /media/sd/DCIM"
            required
            spellCheck={false}
          />
        </label>
      </div>
      <div className="row">
        <label>
          Target name override
          <input value={form.target} onChange={(e) => set("target", e.target.value)} placeholder="from OBJECT header" />
        </label>
        <label>
          Frame kind override
          <select value={form.kind} onChange={(e) => set("kind", e.target.value as FrameKind | "")}>
            <option value="">Detect (headers / folder names)</option>
            <option value="light">Light</option>
            <option value="dark">Dark</option>
            <option value="flat">Flat</option>
            <option value="bias">Bias</option>
            <option value="darkflat">Dark flat</option>
          </select>
        </label>
        <label>
          Import mode
          <select value={form.mode} onChange={(e) => set("mode", e.target.value as ImportMode)}>
            <option value="hard_link_or_copy">Hard link (or copy)</option>
            <option value="copy">Copy</option>
            <option value="move">Move</option>
          </select>
        </label>
        <label>
          Site
          <input
            value={form.site}
            onChange={(e) => set("site", e.target.value)}
            list="ingest-sites"
            placeholder="optional"
          />
          <datalist id="ingest-sites">
            {sites.map((s) => (
              <option key={s.name} value={s.name} />
            ))}
          </datalist>
        </label>
      </div>
      <label className="check">
        <input type="checkbox" checked={form.analyze} onChange={(e) => set("analyze", e.target.checked)} />
        Analyze stars on lights (FWHM, HFR, eccentricity, SNR — slower, needed for quality columns)
      </label>
      {form.mode === "move" && <p className="small warn-text">Move deletes the files from the source folder.</p>}
      <div className="row">
        <button className="primary" type="submit" disabled={running || starting || !form.source.trim()}>
          {starting ? "Starting…" : "Ingest"}
        </button>
        {running && (
          <button type="button" onClick={cancel}>
            Cancel ingest
          </button>
        )}
      </div>
      {running && (
        <div aria-live="polite">
          <ProgressBar value={progress && progress.total ? progress.done / progress.total : 0} label="Ingest progress" />
          <div className="small muted">
            {progress ? `${progress.done} / ${progress.total}` : "Scanning…"}
            {progress?.current && ` · ${basename(progress.current)}`}
          </div>
        </div>
      )}
      {error && (
        <p className="bad-text small" role="alert">
          {error}
        </p>
      )}
      {report && <IngestSummary report={report} />}
    </form>
  );
}

function IngestSummary({ report }: { report: IngestReport }) {
  return (
    <div className="ingest-report small" aria-live="polite">
      <p>
        {report.cancelled ? "Cancelled: " : "Done: "}
        <strong>{report.added}</strong> added, {report.skipped_duplicates} duplicates skipped
        {report.failed.length > 0 && <span className="bad-text">, {report.failed.length} failed</span>}
        {report.sessions.length > 0 && `, ${report.sessions.length} session(s) updated`}.
      </p>
      {report.failed.length > 0 && (
        <details>
          <summary>Failed files</summary>
          <ul className="log">
            {report.failed.map(([path, err]) => (
              <li key={path}>
                <span title={path}>{basename(path)}</span>: {err}
              </li>
            ))}
          </ul>
        </details>
      )}
    </div>
  );
}
