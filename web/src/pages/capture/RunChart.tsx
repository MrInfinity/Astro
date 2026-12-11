import type { FrameRecord } from "./types";

const W = 320;
const H = 110;
const P = { l: 26, r: 26, t: 8, b: 14 };

/** HFR (left axis) and star count (right axis) per light frame across the run. */
export function RunChart({ frames }: { frames: FrameRecord[] }) {
  const pts = frames.filter((f) => f.kind === "light" && f.quality);
  if (pts.length < 2)
    return <p className="small muted">The HFR and star chart starts after two analysed light frames.</p>;
  const hfr = pts.map((f) => f.quality!.hfr);
  const stars = pts.map((f) => f.quality!.stars);
  const range = (v: number[]) => {
    const lo = Math.min(...v);
    const hi = Math.max(...v);
    const pad = (hi - lo) * 0.1 || Math.abs(hi) * 0.1 || 1;
    return [lo - pad, hi + pad] as const;
  };
  const [h0, h1] = range(hfr);
  const [s0, s1] = range(stars);
  const x = (i: number) => P.l + (i / (pts.length - 1)) * (W - P.l - P.r);
  const y = (v: number, lo: number, hi: number) => P.t + (1 - (v - lo) / (hi - lo)) * (H - P.t - P.b);
  const line = (v: number[], lo: number, hi: number) => v.map((n, i) => `${x(i)},${y(n, lo, hi)}`).join(" ");

  return (
    <figure className="run-chart">
      <svg viewBox={`0 0 ${W} ${H}`} role="img" aria-label="HFR and star count per frame">
        <line x1={P.l} x2={W - P.r} y1={H - P.b} y2={H - P.b} className="axis" />
        <text x={P.l - 3} y={P.t + 8} textAnchor="end" className="hfr-t">
          {h1.toFixed(1)}
        </text>
        <text x={P.l - 3} y={H - P.b} textAnchor="end" className="hfr-t">
          {h0.toFixed(1)}
        </text>
        <text x={W - P.r + 3} y={P.t + 8} className="stars-t">
          {Math.round(s1)}
        </text>
        <text x={W - P.r + 3} y={H - P.b} className="stars-t">
          {Math.round(Math.max(0, s0))}
        </text>
        <polyline points={line(stars, s0, s1)} className="stars" />
        <polyline points={line(hfr, h0, h1)} className="hfr" />
        {pts.map((f, i) =>
          f.accepted ? null : (
            <circle key={f.path} cx={x(i)} cy={y(hfr[i], h0, h1)} r={3} className="rej">
              <title>
                #{f.index} rejected: {f.reason}
              </title>
            </circle>
          ),
        )}
        <text x={P.l} y={H - 2} className="axis-t">
          #{pts[0].index}
        </text>
        <text x={W - P.r} y={H - 2} textAnchor="end" className="axis-t">
          #{pts[pts.length - 1].index}
        </text>
      </svg>
      <figcaption className="small">
        <span className="hfr-k">━ HFR (px)</span> <span className="stars-k">━ stars</span>{" "}
        <span className="bad-text">● rejected</span>
      </figcaption>
    </figure>
  );
}
