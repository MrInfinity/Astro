// Gallery destinations and publishing options (editable on the laptop only).
import { useEffect, useState } from "react";
import { errorText, publishApi, type NamedDestination, type PublishDestination, type PublishSettings } from "../../api";
import { Loading } from "../../components";

function blank(kind: PublishDestination["kind"]): PublishDestination {
  return kind === "sftp" ? { kind: "sftp", host: "", port: 22, user: "", remote_dir: "", identity_file: null } : { kind: "local_dir", path: "" };
}

export function PublishSettingsCard({ readOnly }: { readOnly: boolean }) {
  const [s, setS] = useState<PublishSettings>();
  const [error, setError] = useState<string>();
  const [saved, setSaved] = useState(false);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    publishApi.settings().then(setS, (e) => setError(errorText(e)));
  }, []);

  if (!s)
    return (
      <section className="card">
        <h2>Publishing</h2>
        {error ? <p className="bad-text small">{error}</p> : <Loading />}
      </section>
    );

  const opt = (patch: Partial<PublishSettings["options"]>) => {
    setSaved(false);
    setS({ ...s, options: { ...s.options, ...patch } });
  };
  const setDest = (i: number, d: NamedDestination) => {
    setSaved(false);
    setS({ ...s, destinations: s.destinations.map((x, j) => (j === i ? d : x)) });
  };
  const setD = (i: number, patch: Partial<Record<string, unknown>>) => {
    const d = s.destinations[i];
    setDest(i, { ...d, destination: { ...d.destination, ...patch } as PublishDestination });
  };
  const save = async () => {
    setBusy(true);
    setError(undefined);
    try {
      const clean: PublishSettings = {
        ...s,
        author: s.author?.trim() || null,
        options: {
          ...s.options,
          public_base_url: s.options.public_base_url?.trim() || null,
          webhook_url: s.options.webhook_url?.trim() || null,
        },
        destinations: s.destinations.map((d) =>
          d.destination.kind === "sftp"
            ? { ...d, destination: { ...d.destination, identity_file: d.destination.identity_file?.trim() || null } }
            : d,
        ),
      };
      setS(await publishApi.setSettings(clean));
      setSaved(true);
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  const names = s.destinations.map((d) => d.name.trim());
  const dupes = names.some((n, i) => !n || names.indexOf(n) !== i);

  return (
    <section className="card wide">
      <h2>Publishing</h2>
      {readOnly && <p className="small warn-text">Publishing settings can only be changed on the laptop running astrod.</p>}
      <fieldset className="plain" disabled={readOnly}>
        <div className="row">
          <label className="grow">
            Gallery title
            <input value={s.options.gallery_title} onChange={(e) => opt({ gallery_title: e.target.value })} />
          </label>
          <label className="grow">
            Public URL of the gallery (for links)
            <input
              value={s.options.public_base_url ?? ""}
              placeholder="https://astro.example.org"
              onChange={(e) => opt({ public_base_url: e.target.value })}
            />
          </label>
          <label className="grow">
            Author (default for cards and EXIF)
            <input value={s.author ?? ""} onChange={(e) => setS({ ...s, author: e.target.value })} />
          </label>
        </div>
        <div className="row">
          <label className="grow">
            Webhook after publishing (optional)
            <input value={s.options.webhook_url ?? ""} placeholder="https://…" onChange={(e) => opt({ webhook_url: e.target.value })} />
          </label>
          <label className="check">
            <input type="checkbox" checked={s.options.write_index_html} onChange={(e) => opt({ write_index_html: e.target.checked })} />
            Write an index.html viewer when the gallery has none
          </label>
        </div>

        <h3>Destinations</h3>
        {s.destinations.length === 0 && <p className="small muted">None yet: add a folder (local or \\server\share) or an SFTP server.</p>}
        {s.destinations.map((d, i) => (
          <fieldset key={i} className="destination">
            <legend>{d.destination.kind === "sftp" ? "SFTP" : "Folder"}</legend>
            <div className="row">
              <label>
                Name
                <input value={d.name} onChange={(e) => setDest(i, { ...d, name: e.target.value })} placeholder="Website" />
              </label>
              {d.destination.kind === "local_dir" ? (
                <label className="grow">
                  Folder (the gallery root nginx serves)
                  <input value={d.destination.path} onChange={(e) => setD(i, { path: e.target.value })} placeholder="\\nas\www\astro" spellCheck={false} />
                </label>
              ) : (
                <>
                  <label className="grow">
                    Host
                    <input value={d.destination.host} onChange={(e) => setD(i, { host: e.target.value })} spellCheck={false} />
                  </label>
                  <label>
                    Port
                    <input type="number" value={d.destination.port ?? 22} onChange={(e) => setD(i, { port: e.target.valueAsNumber || 22 })} />
                  </label>
                  <label>
                    User
                    <input value={d.destination.user} onChange={(e) => setD(i, { user: e.target.value })} spellCheck={false} />
                  </label>
                  <label className="grow">
                    Remote folder
                    <input value={d.destination.remote_dir} onChange={(e) => setD(i, { remote_dir: e.target.value })} placeholder="/srv/www/astro" spellCheck={false} />
                  </label>
                  <label className="grow">
                    Private key file (optional)
                    <input
                      value={d.destination.identity_file ?? ""}
                      onChange={(e) => setD(i, { identity_file: e.target.value })}
                      placeholder="C:\Users\me\.ssh\id_ed25519"
                      spellCheck={false}
                    />
                  </label>
                </>
              )}
              <button className="reject small-btn" onClick={() => setS({ ...s, destinations: s.destinations.filter((_, j) => j !== i) })}>
                Remove
              </button>
            </div>
          </fieldset>
        ))}
        <div className="row">
          <button className="ghost" onClick={() => setS({ ...s, destinations: [...s.destinations, { name: "", destination: blank("local_dir") }] })}>
            + Folder
          </button>
          <button className="ghost" onClick={() => setS({ ...s, destinations: [...s.destinations, { name: "", destination: blank("sftp") }] })}>
            + SFTP server
          </button>
        </div>
        {s.destinations.some((d) => d.destination.kind === "sftp") && (
          <div className="small muted">
            <p>
              SFTP uses this computer's OpenSSH client (<code>{s.options.sftp_program || "sftp"}</code>) with key
              authentication only — no passwords are stored. The server's host key must already be known: connect once
              with <code>ssh user@host</code> and accept it.
            </p>
            <label>
              sftp program
              <input value={s.options.sftp_program} onChange={(e) => opt({ sftp_program: e.target.value })} spellCheck={false} />
            </label>
          </div>
        )}
        {dupes && <p className="small bad-text">Every destination needs a unique name.</p>}
        <div className="row">
          <button className="primary" onClick={() => void save()} disabled={busy || dupes}>
            Save
          </button>
          {saved && <span className="ok-text small">Saved.</span>}
        </div>
      </fieldset>
      {error && (
        <p className="bad-text small" role="alert">
          {error}
        </p>
      )}
    </section>
  );
}
