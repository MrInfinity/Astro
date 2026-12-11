import { useEffect, useRef, useState } from "react";

const BINS = 128;

interface Hist {
  r: number[];
  g: number[];
  b: number[];
  clipLow: number;
  clipHigh: number;
}

/** RGB histogram of an image element, from a downscaled canvas copy. */
function histogram(img: HTMLImageElement): Hist | undefined {
  const w = Math.min(400, img.naturalWidth);
  const h = Math.max(1, Math.round((img.naturalHeight / img.naturalWidth) * w));
  const c = document.createElement("canvas");
  c.width = w;
  c.height = h;
  const ctx = c.getContext("2d", { willReadFrequently: true });
  if (!ctx) return undefined;
  ctx.drawImage(img, 0, 0, w, h);
  const d = ctx.getImageData(0, 0, w, h).data;
  const r = new Array<number>(BINS).fill(0);
  const g = new Array<number>(BINS).fill(0);
  const b = new Array<number>(BINS).fill(0);
  let low = 0;
  let high = 0;
  const k = BINS / 256;
  for (let i = 0; i < d.length; i += 4) {
    r[Math.floor(d[i] * k)]++;
    g[Math.floor(d[i + 1] * k)]++;
    b[Math.floor(d[i + 2] * k)]++;
    if (d[i] === 0 && d[i + 1] === 0 && d[i + 2] === 0) low++;
    if (d[i] === 255 || d[i + 1] === 255 || d[i + 2] === 255) high++;
  }
  const n = d.length / 4;
  return { r, g, b, clipLow: low / n, clipHigh: high / n };
}

function HistogramChart({ h }: { h: Hist }) {
  const W = 256;
  const H = 70;
  // Square-root scale so faint tails stay visible next to the background peak.
  const max = Math.sqrt(Math.max(1, ...h.r, ...h.g, ...h.b));
  const path = (bins: number[]) =>
    `M0,${H} ` + bins.map((v, i) => `L${(i / (BINS - 1)) * W},${H - (Math.sqrt(v) / max) * H}`).join(" ") + ` L${W},${H} Z`;
  return (
    <figure className="histogram">
      <svg viewBox={`0 0 ${W} ${H}`} preserveAspectRatio="none" role="img" aria-label="RGB histogram of the preview">
        <path d={path(h.r)} className="r" />
        <path d={path(h.g)} className="g" />
        <path d={path(h.b)} className="b" />
      </svg>
      <figcaption className="small muted">
        Black-clipped {(h.clipLow * 100).toFixed(2)}% · white-clipped {(h.clipHigh * 100).toFixed(2)}%
      </figcaption>
    </figure>
  );
}

/** Preview image with fit / 100% zoom, loading overlay and histogram. */
export function PreviewView({
  url,
  loading,
  error,
  caption,
}: {
  url?: string;
  loading: boolean;
  error?: string;
  caption?: string;
}) {
  const [zoom, setZoom] = useState<"fit" | "full">("fit");
  const [hist, setHist] = useState<Hist>();
  const imgRef = useRef<HTMLImageElement>(null);

  useEffect(() => {
    if (!url) setHist(undefined);
  }, [url]);

  return (
    <div className="preview">
      <div className="preview-tools">
        <div className="segmented" role="group" aria-label="Zoom">
          <button className={zoom === "fit" ? "active" : ""} aria-pressed={zoom === "fit"} onClick={() => setZoom("fit")}>
            Fit
          </button>
          <button className={zoom === "full" ? "active" : ""} aria-pressed={zoom === "full"} onClick={() => setZoom("full")}>
            100%
          </button>
        </div>
        <span className="small muted preview-caption">{caption}</span>
      </div>
      <div className={`preview-stage ${zoom}`}>
        {url ? (
          <img
            ref={imgRef}
            src={url}
            alt="Processing preview"
            onLoad={(e) => setHist(histogram(e.currentTarget))}
            draggable={false}
          />
        ) : (
          !loading && !error && <div className="preview-empty muted small">Choose an input to see a preview.</div>
        )}
        {loading && <div className="preview-busy small">Rendering…</div>}
        {error && (
          <div className="preview-error small" role="alert">
            {error}
          </div>
        )}
      </div>
      {hist && <HistogramChart h={hist} />}
    </div>
  );
}
