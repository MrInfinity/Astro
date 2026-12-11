// `#/pair/<CODE>`: the page a phone opens from the laptop's QR code. Also the full-screen
// "not paired" screen shown whenever the API answers 401 `pairing_required`.
import { useState } from "react";
import { CaHowTo, PairForm, usePairStatus } from "./PairForm";

function afterPairing() {
  // Reload so the event socket and every page reconnect with the new cookie.
  location.hash = "#/monitor";
  location.reload();
}

export function PairPage({ code, desktop = false }: { code: string; desktop?: boolean }) {
  const { status } = usePairStatus();
  const [token, setToken] = useState<string>();
  const [copied, setCopied] = useState(false);
  const https = status?.tls || location.protocol === "https:";
  const copy = async () => {
    if (!token) return;
    try {
      await navigator.clipboard.writeText(token);
      setCopied(true);
    } catch {
      setCopied(false);
    }
  };
  return (
    <main className="single pair-page">
      <section className="card wide">
        <h2>{desktop ? "Pair a desktop for sync" : "Pair this device"}</h2>
        {status?.local && !desktop && (
          <p className="small warn-text">
            This browser is on the laptop running astrod — it doesn't need pairing. Open this link on the phone instead.
          </p>
        )}
        {status && status.authorized && !status.local && !token && (
          <p className="small ok-text">
            Already paired{status.device ? ` as “${status.device.name}”` : ""}. <a href="#/monitor">Go to the dashboard</a>
          </p>
        )}
        {token ? (
          <div className="desktop-token">
            <p className="big-text ok-text">✓ Paired.</p>
            <p>
              Copy this token into the desktop's <strong>Settings → Sync from a laptop</strong> (or{" "}
              <code>astro sync pull … --token</code>). It is shown only once; keep it private — it gives full access to
              the laptop's astrod. Revoke it on the laptop under Settings → Paired devices.
            </p>
            <code className="fingerprint token">{token}</code>
            <button className="big" onClick={() => void copy()}>
              {copied ? "Copied" : "Copy token"}
            </button>
          </div>
        ) : (
          <>
            <p className="big-text">
              {desktop
                ? "Pair the desktop that will pull this laptop's library. The token is shown after pairing."
                : "Check that the code matches the one on the laptop, name this device and pair."}
            </p>
            <PairForm initialCode={code} onPaired={desktop ? setToken : afterPairing} />
          </>
        )}
      </section>
      {https && (
        <section className="card wide">
          <CaHowTo fingerprint={status?.cert_fingerprint} />
        </section>
      )}
    </main>
  );
}

/** Full-screen replacement of the app while this browser is not paired. */
export function Unpaired() {
  const { status } = usePairStatus();
  const https = status?.tls || location.protocol === "https:";
  return (
    <div className="unpaired" role="dialog" aria-modal="true" aria-labelledby="unpaired-title">
      <div className="unpaired-box">
        <div className="unpaired-icon" aria-hidden="true">
          ⌁
        </div>
        <h2 id="unpaired-title">This device isn't paired</h2>
        <p className="big-text">
          On the laptop running astrod, open <strong>Settings → Pair a phone</strong> and scan the QR code — or type the
          code here.
        </p>
        <PairForm onPaired={afterPairing} />
        {https && <CaHowTo fingerprint={status?.cert_fingerprint} />}
      </div>
    </div>
  );
}
