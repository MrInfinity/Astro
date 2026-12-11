// Desktop side of laptop → desktop library sync.
import { useEffect, useState } from "react";
import {
  errorText,
  syncApi,
  type ManifestEntry,
  type ServerEvent,
  type SyncDone,
  type SyncProgress,
  type SyncPullRequest,
} from "../../api";
import { Facts, ProgressBar } from "../../components";
import { useServerEvent } from "../../events";
import { bytes } from "./SettingsPage";

const KEY = "sync.inputs";

interface Inputs {
  url: string;
  token: string;
  pin: string;
  since: string;
  target: string;
  calibration: boolean;
  overwrite_metadata: boolean;
}

const DEFAULTS: Inputs = { url: "", token: "", pin: "", since: "", target: "", calibration: true, overwrite_metadata: false };

function load(): Inputs {
  try {
    return { ...DEFAULTS, ...(JSON.parse(localStorage.getItem(KEY) ?? "{}") as Partial<Inputs>) };
  } catch {
    return DEFAULTS;
  }
}

function request(i: Inputs): SyncPullRequest {
  return {
    url: i.url.trim(),
    token: i.token.trim() || undefined,
    pinned_cert_sha256: i.pin.trim() || undefined,
    since: i.since || undefined,
    target: i.target.trim() || undefined,
    calibration: i.calibration,
    overwrite_metadata: i.overwrite_metadata,
  };
}

export function SyncCard() {
  const [inp, setInp] = useState<Inputs>(load);
  const [preview, setPreview] = useState<{ files: number; bytes: number; entries: ManifestEntry[] }>();
  const [progress, setProgress] = useState<SyncProgress>();
  const [running, setRunning] = useState(false);
  const [last, setLast] = useState<SyncDone>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string>();

  useEffect(() => localStorage.setItem(KEY, JSON.stringify(inp)), [inp]);
  useEffect(() => {
    syncApi.status().then(
      (s) => {
        setRunning(s.running);
        if (s.last?.kind === "sync") setLast(s.last.result);
      },
      () => undefined,
    );
  }, []);

  useServerEvent("sync.", (e: ServerEvent) => {
    if (e.type === "sync.progress") {
      setRunning(true);
      setProgress(e.data as SyncProgress);
    } else if (e.type === "sync.done") {
      setRunning(false);
      setProgress(undefined);
      setLast(e.data as SyncDone);
    }
  });

  const set = (patch: Partial<Inputs>) => {
    setPreview(undefined);
    setInp({ ...inp, ...patch });
  };
  const doPreview = async () => {
    setBusy(true);
    setError(undefined);
    try {
      const r = await syncApi.preview(request(inp));
      setPreview({ files: r.files, bytes: r.bytes, entries: r.manifest.files });
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  const pull = async () => {
    setBusy(true);
    setError(undefined);
    setLast(undefined);
    setPreview(undefined);
    try {
      await syncApi.pull(request(inp));
      setRunning(true);
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  // What the manifest holds, by target and role.
  const groups = new Map<string, { files: number; bytes: number }>();
  for (const f of preview?.entries ?? []) {
    const k = f.target ? `${f.target} · ${f.role}` : f.role;
    const g = groups.get(k) ?? { files: 0, bytes: 0 };
    g.files++;
    g.bytes += f.size;
    groups.set(k, g);
  }

  const ok = inp.url.trim().length > 0;
  return (
    <section className="card wide">
      <h2>Sync from a laptop</h2>
      <p className="small muted">
        Pull the field laptop's library into this one over the network: only new or changed files are downloaded,
        resumable and checked by SHA-256. The laptop must run astrod with <code>--lan</code>. For a token, open{" "}
        <em>Settings → Pair a phone</em> on the laptop and follow “Pairing a desktop” (the link ends in{" "}
        <code>?desktop=1</code>) on this computer. With <code>--tls</code>, pin the server fingerprint shown there.
      </p>
      <div className="row">
        <label className="grow">
          Laptop address
          <input value={inp.url} onChange={(e) => set({ url: e.target.value })} placeholder="http://192.168.137.1:7600" spellCheck={false} />
        </label>
        <label className="grow">
          Token
          <input type="password" autoComplete="off" value={inp.token} onChange={(e) => set({ token: e.target.value })} placeholder="from pairing (not needed on the same machine)" />
        </label>
        <label className="grow">
          Certificate fingerprint (HTTPS)
          <input value={inp.pin} onChange={(e) => set({ pin: e.target.value })} placeholder="AB:CD:…" spellCheck={false} />
        </label>
      </div>
      <div className="row">
        <label>
          Nights since
          <input type="date" value={inp.since} onChange={(e) => set({ since: e.target.value })} />
        </label>
        <label>
          Target only
          <input value={inp.target} onChange={(e) => set({ target: e.target.value })} placeholder="all" />
        </label>
        <label className="check">
          <input type="checkbox" checked={inp.calibration} onChange={(e) => set({ calibration: e.target.checked })} />
          Include calibration frames and masters
        </label>
        <label className="check">
          <input type="checkbox" checked={inp.overwrite_metadata} onChange={(e) => set({ overwrite_metadata: e.target.checked })} />
          Take review status from the laptop
        </label>
      </div>
      <div className="row">
        <button onClick={() => void doPreview()} disabled={!ok || busy || running}>
          Preview
        </button>
        <button className="primary" onClick={() => void pull()} disabled={!ok || busy || running}>
          Pull
        </button>
        {running && (
          <button className="ghost" onClick={() => void syncApi.cancel().catch(() => undefined)}>
            Cancel
          </button>
        )}
      </div>
      {error && (
        <p className="bad-text small" role="alert">
          {error}
        </p>
      )}
      {preview && (
        <div className="sync-preview">
          <p>
            The laptop lists <strong>{preview.files}</strong> files ({bytes(preview.bytes)}). Files this library already
            has are skipped when pulling.
          </p>
          {groups.size > 0 && (
            <ul className="small">
              {[...groups.entries()].map(([k, g]) => (
                <li key={k}>
                  {k}: {g.files} files, {bytes(g.bytes)}
                </li>
              ))}
            </ul>
          )}
        </div>
      )}
      {running && (
        <div aria-live="polite">
          <ProgressBar value={progress && progress.bytes_total ? progress.bytes_done / progress.bytes_total : 0} label="Sync progress" />
          <p className="small muted path">
            {progress
              ? `${progress.files_done}/${progress.files_total} files · ${bytes(progress.bytes_done)} of ${bytes(progress.bytes_total)} · ${progress.current}`
              : "Fetching the manifest…"}
          </p>
        </div>
      )}
      {last && !running && (
        <div className="sync-result">
          {last.ok ? (
            <>
              <p className={last.report.cancelled ? "warn-text" : "ok-text"}>
                {last.report.cancelled ? "Sync cancelled." : "✓ Sync finished."}
              </p>
              <Facts
                items={[
                  ["Listed", last.report.listed],
                  ["Downloaded", `${last.report.downloaded} (${bytes(last.report.bytes)})`],
                  ["Resumed", last.report.resumed],
                  ["Already here", last.report.present + last.report.present_elsewhere],
                  ["Indexed", last.report.indexed],
                  ["Kept local changes", last.report.kept_local.length],
                ]}
              />
              {last.report.failed.length > 0 && (
                <details>
                  <summary className="bad-text small">{last.report.failed.length} failed</summary>
                  <ul className="small">
                    {last.report.failed.map(([p, e]) => (
                      <li key={p} className="path">
                        {p}: {e}
                      </li>
                    ))}
                  </ul>
                </details>
              )}
            </>
          ) : (
            <p className="bad-text">Sync failed: {last.error}</p>
          )}
        </div>
      )}
    </section>
  );
}
