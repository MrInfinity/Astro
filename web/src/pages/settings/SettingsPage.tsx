// Settings: pairing, paired devices, notifications and system information.
import { useCallback, useEffect, useState } from "react";
import {
  api,
  errorText,
  pairApi,
  settingsApi,
  type NotifyConfig,
  type NotifyLevel,
  type PairedDevice,
  type SystemInfo,
} from "../../api";
import { Empty, Facts, Loading } from "../../components";
import { useServerEvent } from "../../events";
import { dateTime, duration } from "../../format";
import { usePairStatus } from "../pair/PairForm";
import { PairPanel } from "./PairPanel";
import { PublishSettingsCard } from "./PublishSettingsCard";
import { SyncCard } from "./SyncCard";

export function bytes(n: number | null | undefined): string {
  if (n == null || !Number.isFinite(n)) return "–";
  const u = ["B", "KB", "MB", "GB", "TB"];
  let i = 0;
  let v = n;
  while (v >= 1024 && i < u.length - 1) {
    v /= 1024;
    i++;
  }
  return `${v.toFixed(v >= 100 || i === 0 ? 0 : 1)} ${u[i]}`;
}

export function SettingsPage() {
  const { status, error: statusError, refresh: refreshStatus } = usePairStatus();
  const [devices, setDevices] = useState<PairedDevice[]>();
  const [devError, setDevError] = useState<string>();
  const local = !!status?.local;

  const loadDevices = useCallback(() => {
    pairApi.devices().then(
      (d) => {
        setDevices(d);
        setDevError(undefined);
      },
      (e) => setDevError(errorText(e)),
    );
  }, []);
  useEffect(() => {
    if (local) loadDevices();
  }, [local, loadDevices]);
  useServerEvent("pair.", () => local && loadDevices());

  const revoke = async (d: PairedDevice, self = false) => {
    const q = self
      ? "Unpair this device? You will need a new code from the laptop to use it again."
      : `Remove “${d.name}”? It will need a new pairing code to connect again.`;
    if (!confirm(q)) return;
    try {
      await pairApi.revoke(d.id);
      if (self) location.reload();
      else loadDevices();
    } catch (e) {
      setDevError(errorText(e));
    }
  };

  return (
    <main className="settings">
      <section className="card">
        <h2>Pair a phone</h2>
        {!status && !statusError && <Loading />}
        {statusError && <p className="bad-text small">{statusError}</p>}
        {status && !status.auth_enabled && <p className="muted small">Pairing is not enabled on this server.</p>}
        {status?.auth_enabled && local && <PairPanel onPaired={loadDevices} />}
        {status?.auth_enabled && !local && (
          <div>
            <p className="small">
              Pairing new devices is done on the laptop running astrod.
              {status.device && (
                <>
                  {" "}
                  This device is paired as <strong>{status.device.name}</strong>.
                </>
              )}
            </p>
            {status.device && (
              <button className="reject" onClick={() => void revoke(status.device!, true)}>
                Unpair this device
              </button>
            )}
          </div>
        )}
      </section>

      {local && (
        <section className="card">
          <h2>Paired devices</h2>
          {devError && <p className="bad-text small">{devError}</p>}
          {devices === undefined && !devError && <Loading />}
          {devices?.length === 0 && <Empty title="No paired devices">Pair a phone to monitor the night from it.</Empty>}
          {devices && devices.length > 0 && (
            <ul className="devices">
              {devices.map((d) => (
                <li key={d.id}>
                  <div>
                    <strong>{d.name}</strong>
                    <div className="muted small">
                      paired {dateTime(d.created)} · last seen {d.last_seen ? dateTime(d.last_seen) : "never"}
                    </div>
                  </div>
                  <button className="reject" onClick={() => void revoke(d)}>
                    Remove
                  </button>
                </li>
              ))}
            </ul>
          )}
          <button className="ghost small-btn" onClick={() => void refreshStatus()}>
            Refresh
          </button>
        </section>
      )}

      <NotifySettings readOnly={!!status && !status.local} />
      <PublishSettingsCard readOnly={!!status && !status.local} />
      {local && <SyncCard />}
      <SystemCard />
    </main>
  );
}

function NotifySettings({ readOnly }: { readOnly: boolean }) {
  const [cfg, setCfg] = useState<NotifyConfig>();
  const [error, setError] = useState<string>();
  const [saved, setSaved] = useState<string>();
  const [busy, setBusy] = useState(false);
  const [useNtfy, setUseNtfy] = useState(false);
  const [useHook, setUseHook] = useState(false);

  useEffect(() => {
    settingsApi.notify().then(
      (c) => {
        setCfg(c);
        setUseNtfy(!!c.ntfy);
        setUseHook(!!c.webhook);
      },
      (e) => setError(errorText(e)),
    );
  }, []);

  if (!cfg) {
    return (
      <section className="card">
        <h2>Notifications</h2>
        {error ? <p className="bad-text small">{error}</p> : <Loading />}
      </section>
    );
  }

  const ntfy = cfg.ntfy ?? { server: "https://ntfy.sh", topic: "" };
  const hook = cfg.webhook ?? { url: "" };
  const body = (): NotifyConfig => ({
    ntfy: useNtfy ? { server: ntfy.server.trim(), topic: ntfy.topic.trim(), ...(ntfy.token?.trim() ? { token: ntfy.token.trim() } : {}) } : null,
    webhook: useHook ? { url: hook.url.trim() } : null,
    min_level: cfg.min_level,
  });

  const save = async (): Promise<boolean> => {
    setBusy(true);
    setError(undefined);
    setSaved(undefined);
    try {
      const c = await settingsApi.setNotify(body());
      setCfg(c);
      setSaved("Saved.");
      return true;
    } catch (e) {
      setError(errorText(e));
      return false;
    } finally {
      setBusy(false);
    }
  };
  const test = async () => {
    if (!(await save())) return;
    setBusy(true);
    try {
      const r = await settingsApi.testNotify();
      if (r.ok) setSaved("Saved. Test notification sent — check your phone.");
      else setError(r.errors.length ? r.errors.join("; ") : "Nothing is configured to send to.");
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <section className="card">
      <h2>Notifications</h2>
      <p className="small muted">
        Alerts (guide star lost, clouds, sequence finished…) are pushed even when no browser is open.
      </p>
      {readOnly && (
        <p className="small warn-text">Notification settings can only be changed on the laptop running astrod.</p>
      )}
      <fieldset className="plain" disabled={readOnly}>
      <label className="check">
        <input type="checkbox" checked={useNtfy} onChange={(e) => setUseNtfy(e.target.checked)} />
        ntfy push (ntfy.sh or your own server; install the ntfy app and subscribe to the topic)
      </label>
      {useNtfy && (
        <div className="row">
          <label className="grow">
            Server
            <input value={ntfy.server} onChange={(e) => setCfg({ ...cfg, ntfy: { ...ntfy, server: e.target.value } })} />
          </label>
          <label className="grow">
            Topic
            <input
              value={ntfy.topic}
              placeholder="a long random name"
              onChange={(e) => setCfg({ ...cfg, ntfy: { ...ntfy, topic: e.target.value } })}
            />
          </label>
          <label className="grow">
            Access token (optional)
            <input
              type="password"
              autoComplete="off"
              value={ntfy.token ?? ""}
              onChange={(e) => setCfg({ ...cfg, ntfy: { ...ntfy, token: e.target.value } })}
            />
          </label>
        </div>
      )}
      <label className="check">
        <input type="checkbox" checked={useHook} onChange={(e) => setUseHook(e.target.checked)} />
        Webhook (POSTs JSON: source, title, message, level, data)
      </label>
      {useHook && (
        <div className="row">
          <label className="grow">
            URL
            <input
              type="url"
              value={hook.url}
              placeholder="https://…"
              onChange={(e) => setCfg({ ...cfg, webhook: { url: e.target.value } })}
            />
          </label>
        </div>
      )}
      <div className="row">
        <label>
          Send alerts from
          <select value={cfg.min_level} onChange={(e) => setCfg({ ...cfg, min_level: e.target.value as NotifyLevel })}>
            <option value="info">Info and up</option>
            <option value="warning">Warnings and critical</option>
            <option value="critical">Critical only</option>
          </select>
        </label>
        <button className="primary" onClick={() => void save()} disabled={busy}>
          Save
        </button>
        <button onClick={() => void test()} disabled={busy || (!useNtfy && !useHook)}>
          Save &amp; send test
        </button>
      </div>
      </fieldset>
      {saved && <p className="ok-text small">{saved}</p>}
      {error && (
        <p className="bad-text small" role="alert">
          {error}
        </p>
      )}
    </section>
  );
}

function SystemCard() {
  const [sys, setSys] = useState<SystemInfo>();
  const [error, setError] = useState<string>();
  useEffect(() => {
    api.system().then(setSys, (e) => setError(errorText(e)));
  }, []);
  return (
    <section className="card">
      <h2>System</h2>
      {error && <p className="bad-text small">{error}</p>}
      {!sys && !error && <Loading />}
      {sys && (
        <Facts
          items={[
            ["Version", `astrod ${sys.version}`],
            ["Platform", `${sys.os}/${sys.arch}`],
            ["Up for", duration(sys.uptime_s)],
            [
              "Battery",
              sys.battery ? `${Math.round(sys.battery.percent)}%${sys.battery.on_ac ? " · charging" : " · on battery"}` : "–",
            ],
            ["Disk free", bytes(sys.disk_free_bytes)],
            ["LAN", sys.lan ? (sys.lan_addresses?.join(", ") || "no address") : "off (start with --lan)"],
            ["Mode", sys.simulation ? "simulation" : "real devices"],
            ["Captures", <span key="c" className="path">{sys.capture_dir}</span>],
          ]}
        />
      )}
    </section>
  );
}
