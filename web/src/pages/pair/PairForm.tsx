// Pairing a phone/tablet with astrod: enter (or receive via the QR link) the 8-letter code.
import { useEffect, useState, type FormEvent } from "react";
import { errorText, pairApi, type PairStatus } from "../../api";

/** A friendly default name from the user agent, e.g. "Pixel phone", "iPhone", "Android tablet". */
export function defaultDeviceName(ua = navigator.userAgent): string {
  const pixel = /Pixel[^;)]*/.exec(ua);
  if (pixel) return `${pixel[0].trim()} phone`;
  if (/iPhone/.test(ua)) return "iPhone";
  if (/iPad/.test(ua) || (/Macintosh/.test(ua) && navigator.maxTouchPoints > 1)) return "iPad";
  if (/Android/.test(ua)) {
    const model = /Android [\d.]+; ([^;)]+)/.exec(ua)?.[1]?.trim();
    const kind = /Mobile/.test(ua) ? "phone" : "tablet";
    return model && model !== "K" ? `${model} ${kind}` : `Android ${kind}`;
  }
  if (/Windows/.test(ua)) return "Windows PC";
  if (/Macintosh/.test(ua)) return "Mac";
  if (/Linux/.test(ua)) return "Linux PC";
  return "Browser";
}

/** Normalise typing into `ABCD-EFGH`. */
export function formatCode(text: string): string {
  const s = text.toUpperCase().replace(/[^A-Z0-9]/g, "").slice(0, 8);
  return s.length > 4 ? `${s.slice(0, 4)}-${s.slice(4)}` : s;
}

export function PairForm({ initialCode = "", onPaired }: { initialCode?: string; onPaired: (token: string) => void }) {
  const [code, setCode] = useState(formatCode(initialCode));
  const [name, setName] = useState(() => localStorage.getItem("pair.name") ?? defaultDeviceName());
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string>();

  useEffect(() => setCode(formatCode(initialCode)), [initialCode]);

  const complete = code.replace("-", "").length === 8;
  const submit = async (e: FormEvent) => {
    e.preventDefault();
    if (!complete || busy) return;
    setBusy(true);
    setError(undefined);
    try {
      localStorage.setItem("pair.name", name.trim());
      const r = await pairApi.redeem(code, name.trim() || defaultDeviceName());
      onPaired(r.token);
    } catch (err) {
      setError(errorText(err));
    } finally {
      setBusy(false);
    }
  };

  return (
    <form className="pair-form" onSubmit={submit}>
      <label>
        Pairing code
        <input
          className="pair-code"
          value={code}
          onChange={(e) => setCode(formatCode(e.target.value))}
          placeholder="ABCD-EFGH"
          autoCapitalize="characters"
          autoComplete="one-time-code"
          spellCheck={false}
          inputMode="text"
          aria-invalid={code !== "" && !complete}
        />
      </label>
      <label>
        Name for this device
        <input value={name} onChange={(e) => setName(e.target.value)} maxLength={60} />
      </label>
      <button className="primary big" type="submit" disabled={!complete || busy}>
        {busy ? "Pairing…" : "Pair this device"}
      </button>
      {error && (
        <p className="bad-text" role="alert">
          {error}
        </p>
      )}
    </form>
  );
}

/** How to install and trust astrod's local certificate authority on a phone (HTTPS mode). */
export function CaHowTo({ fingerprint }: { fingerprint?: string | null }) {
  return (
    <details className="ca-howto">
      <summary>
        <strong>Trust astrod's certificate</strong> (removes the browser warning, enables the screen wake lock)
      </summary>
      <p>
        <a className="button" href={pairApi.caUrl} download="astro-app-ca.crt">
          Download the certificate (astro-app-ca.crt)
        </a>
      </p>
      {fingerprint ? (
        <p className="small">
          Check that its SHA-256 fingerprint matches the one on the laptop:
          <code className="fingerprint">{fingerprint}</code>
        </p>
      ) : (
        <p className="small">
          Compare its SHA-256 fingerprint (shown after installing) with the one on the laptop's Settings → Pair a phone.
        </p>
      )}
      <p className="small">
        <strong>Android:</strong> Settings → Security &amp; privacy → More security settings → Encryption &amp;
        credentials → Install a certificate → CA certificate → pick the downloaded file. Then reload this page.
      </p>
      <p className="small">
        <strong>iPhone / iPad:</strong> open the download and allow the profile; Settings → General → VPN &amp; Device
        Management → install the “astro-app” profile; then Settings → General → About → Certificate Trust Settings →
        switch on full trust for it. Reload this page.
      </p>
      <p className="small muted">The certificate is only used for this astrod on your network. Remove it any time in the same menus.</p>
    </details>
  );
}

/** `GET /pair/status`, re-fetched on demand. */
export function usePairStatus() {
  const [status, setStatus] = useState<PairStatus>();
  const [error, setError] = useState<string>();
  const refresh = () =>
    pairApi.status().then(
      (s) => {
        setStatus(s);
        setError(undefined);
      },
      (e) => setError(errorText(e)),
    );
  useEffect(() => {
    void refresh();
  }, []);
  return { status, error, refresh };
}
