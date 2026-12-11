// Laptop side of pairing: QR + code with an expiry countdown, closes itself when a phone pairs.
import { useEffect, useState } from "react";
import { errorText, pairApi, type PairedDevice, type PairingStart } from "../../api";
import { useServerEvent } from "../../events";
import { useTicker } from "../align/shared";

function svgUrl(svg: string): string {
  return `data:image/svg+xml;charset=utf-8,${encodeURIComponent(svg)}`;
}

export function PairPanel({ onPaired }: { onPaired: () => void }) {
  const [pairing, setPairing] = useState<PairingStart>();
  const [host, setHost] = useState<string>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string>();
  const [done, setDone] = useState<PairedDevice>();
  const now = useTicker(!!pairing);

  const left = pairing ? Math.max(0, Math.round((Date.parse(pairing.expires_at) - now) / 1000)) : 0;
  useEffect(() => {
    if (pairing && left === 0) setPairing(undefined);
  }, [pairing, left]);

  useServerEvent("pair.completed", (e) => {
    if (!pairing) return;
    setPairing(undefined);
    setDone(e.data as PairedDevice);
    onPaired();
  });

  const start = async () => {
    setBusy(true);
    setError(undefined);
    setDone(undefined);
    try {
      const p = await pairApi.start(host);
      setPairing(p);
      setHost((h) => h ?? p.urls[0]?.host);
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  const cancel = async () => {
    setPairing(undefined);
    await pairApi.cancel().catch(() => undefined);
  };

  const url = pairing?.urls.find((u) => u.host === host) ?? pairing?.urls[0];

  return (
    <div className="pair-panel">
      {done && <p className="ok-text big-text">✓ Paired “{done.name}”.</p>}
      {!pairing && (
        <button className="primary big" onClick={() => void start()} disabled={busy}>
          {busy ? "Starting…" : "Pair a phone"}
        </button>
      )}
      {error && <p className="bad-text small">{error}</p>}
      {pairing && (
        <div className="pair-live">
          {!pairing.lan_listening && (
            <p className="warn-text">
              astrod only listens on this machine, so a phone can't reach it. Restart it with <code>--lan</code> (and{" "}
              <code>--tls</code> for HTTPS, needed for the phone's screen wake lock).
            </p>
          )}
          {pairing.urls.length === 0 && <p className="warn-text">No LAN address found — is this machine on Wi-Fi?</p>}
          <div className="pair-qr-row">
            {url?.qr_svg ? (
              <img className="pair-qr" src={svgUrl(url.qr_svg)} alt={`QR code for ${url.url}`} />
            ) : (
              url && <p className="small">QR code unavailable — open the link below on the phone.</p>
            )}
            <div className="pair-code-box">
              <div className="small muted">Code</div>
              <div className="pair-code-big">{pairing.code}</div>
              <div className={`small ${left < 30 ? "warn-text" : "muted"}`}>
                expires in {Math.floor(left / 60)}:{String(left % 60).padStart(2, "0")}
              </div>
              {url && (
                <div className="small path">
                  <a href={url.url}>{url.url}</a>
                </div>
              )}
            </div>
          </div>
          {pairing.urls.length > 1 && (
            <label>
              Address the phone should use
              <select value={url?.host} onChange={(e) => setHost(e.target.value)}>
                {pairing.urls.map((u) => (
                  <option key={u.host} value={u.host}>
                    {u.host}
                  </option>
                ))}
              </select>
            </label>
          )}
          {pairing.tls && pairing.cert_fingerprint && (
            <p className="small">
              HTTPS certificate fingerprint (SHA-256) — the phone can compare it after installing the CA:
              <code className="fingerprint">{pairing.cert_fingerprint}</code>
            </p>
          )}
          <p className="small muted">
            Scan with the phone's camera (same Wi-Fi). On the phone, check the code matches, name it and tap Pair. This
            closes by itself when the phone is paired.
          </p>
          {url && (
            <details className="small">
              <summary>Pairing a desktop for library sync?</summary>
              <p>
                On the desktop open <a href={`${url.url}?desktop=1`}>{`${url.url}?desktop=1`}</a> — it shows the token to
                paste into the desktop's Settings → Sync.
                {pairing.server_fingerprint && (
                  <>
                    {" "}
                    With HTTPS, pin this server certificate fingerprint there:
                    <code className="fingerprint">{pairing.server_fingerprint}</code>
                  </>
                )}
              </p>
            </details>
          )}
          <div className="row">
            <button className="ghost" onClick={() => void cancel()}>
              Cancel
            </button>
            <button className="ghost" onClick={() => void start()} disabled={busy}>
              New code
            </button>
          </div>
        </div>
      )}
    </div>
  );
}
