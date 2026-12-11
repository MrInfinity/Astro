import type { LibraryFrame } from "../../api";
import { num } from "../../format";

const W = 300;
const H = 56;
const PAD = 4;

/** One metric per frame in time order, as a sparkline with status-coloured dots. */
function Spark({
  label,
  frames,
  value,
  digits,
  onPick,
}: {
  label: string;
  frames: LibraryFrame[];
  value: (f: LibraryFrame) => number;
  digits: number;
  onPick: (f: LibraryFrame) => void;
}) {
  const vals = frames.map(value);
  const lo = Math.min(...vals);
  const hi = Math.max(...vals);
  const span = hi - lo || 1;
  const x = (i: number) => PAD + (frames.length === 1 ? (W - 2 * PAD) / 2 : (i / (frames.length - 1)) * (W - 2 * PAD));
  const y = (v: number) => H - PAD - ((v - lo) / span) * (H - 2 * PAD);
  const sorted = [...vals].sort((a, b) => a - b);
  const median = sorted[Math.floor(sorted.length / 2)];

  return (
    <figure className="spark">
      <figcaption className="small">
        <strong>{label}</strong>{" "}
        <span className="muted">
          min {num(lo, digits)} · median {num(median, digits)} · max {num(hi, digits)}
        </span>
      </figcaption>
      <svg viewBox={`0 0 ${W} ${H}`} preserveAspectRatio="none" role="img" aria-label={`${label} per frame in time order`}>
        <line x1={0} x2={W} y1={y(median)} y2={y(median)} className="median" />
        <polyline points={vals.map((v, i) => `${x(i)},${y(v)}`).join(" ")} />
        {frames.map((f, i) => (
          <circle
            key={f.id}
            cx={x(i)}
            cy={y(vals[i])}
            r={2.2}
            className={f.status}
            onClick={() => onPick(f)}
          >
            <title>
              Frame {f.id}: {label} {num(vals[i], digits)} ({f.status})
            </title>
          </circle>
        ))}
      </svg>
    </figure>
  );
}

/** FWHM and star count of analysed lights in time order; click a dot to open it. */
export function QualityChart({ frames, onPick }: { frames: LibraryFrame[]; onPick: (f: LibraryFrame) => void }) {
  const lights = frames
    .filter((f) => f.kind === "light" && f.quality)
    .sort((a, b) => (a.utc ?? "").localeCompare(b.utc ?? "") || a.id - b.id);
  if (lights.length < 2)
    return (
      <p className="muted small">
        Quality charts appear when at least two analysed lights are shown (ingest with “Analyze stars”).
      </p>
    );
  return (
    <div className="sparks">
      <Spark label="FWHM (px)" frames={lights} value={(f) => f.quality!.fwhm} digits={2} onPick={onPick} />
      <Spark label="Stars" frames={lights} value={(f) => f.quality!.stars} digits={0} onPick={onPick} />
      <Spark label="Background" frames={lights} value={(f) => f.quality!.background} digits={4} onPick={onPick} />
    </div>
  );
}
