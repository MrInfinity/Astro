import { useState, type PointerEvent } from "react";
import type { NightVisibility } from "../../api";
import { clock, num } from "../../format";
import { hourTicks, sunLevel } from "./sky";

const ALT_MIN = 0;
const ALT_MAX = 90;
const M = { l: 30, r: 8, t: 8, b: 22 };

/**
 * Target altitude from sunset to sunrise: sky shaded by twilight, the minimum altitude (horizon
 * profile or limit), the Moon dashed, imaging windows highlighted. Tap/hover for a readout.
 */
export function AltitudeChart({ vis, width, label }: { vis: NightVisibility; width: number; label: string }) {
  const [hover, setHover] = useState<number>();
  const samples = vis.samples;
  if (samples.length < 2) return <p className="muted small">No samples for this night.</p>;

  const W = width;
  const H = Math.round(Math.min(320, Math.max(190, W * 0.42)));
  const times = samples.map((s) => Date.parse(s.time));
  const t0 = times[0];
  const t1 = times[times.length - 1];
  const x = (t: number) => M.l + ((t - t0) / (t1 - t0)) * (W - M.l - M.r);
  const y = (alt: number) =>
    M.t + (1 - (Math.max(ALT_MIN - 2, Math.min(ALT_MAX, alt)) - ALT_MIN) / (ALT_MAX - ALT_MIN)) * (H - M.t - M.b);
  const line = (f: (i: number) => number) => samples.map((_, i) => `${x(times[i]).toFixed(1)},${y(f(i)).toFixed(1)}`).join(" ");

  // Sky shading: merge consecutive samples of the same twilight level.
  const bands: { a: number; b: number; level: number }[] = [];
  samples.forEach((s, i) => {
    const level = sunLevel(s.sun_alt_deg);
    const a = i === 0 ? t0 : (times[i - 1] + times[i]) / 2;
    const b = i === samples.length - 1 ? t1 : (times[i] + times[i + 1]) / 2;
    const last = bands[bands.length - 1];
    if (last && last.level === level) last.b = b;
    else bands.push({ a, b, level });
  });

  const pick = (e: PointerEvent<SVGSVGElement>) => {
    const r = e.currentTarget.getBoundingClientRect();
    const px = ((e.clientX - r.left) / r.width) * W;
    const t = t0 + ((px - M.l) / (W - M.l - M.r)) * (t1 - t0);
    let best = 0;
    for (let i = 1; i < times.length; i++) if (Math.abs(times[i] - t) < Math.abs(times[best] - t)) best = i;
    setHover(best);
  };

  const h = hover !== undefined ? samples[hover] : undefined;
  const transit = vis.transit ? Date.parse(vis.transit.time) : undefined;

  return (
    <figure className="alt-chart">
      <svg
        width={W}
        height={H}
        viewBox={`0 0 ${W} ${H}`}
        role="img"
        aria-label={`Altitude of ${label} through the night`}
        onPointerMove={pick}
        onPointerDown={pick}
        onPointerLeave={(e) => e.pointerType === "mouse" && setHover(undefined)}
      >
        <defs>
          <clipPath id="plot">
            <rect x={M.l} y={M.t} width={W - M.l - M.r} height={H - M.t - M.b} />
          </clipPath>
        </defs>
        {bands.map((b) => (
          <rect key={b.a} x={x(b.a)} y={M.t} width={x(b.b) - x(b.a)} height={H - M.t - M.b} className={`sky l${b.level}`} />
        ))}
        {vis.imaging_windows.map((w) => (
          <rect
            key={w.start}
            x={x(Date.parse(w.start))}
            y={M.t}
            width={x(Date.parse(w.end)) - x(Date.parse(w.start))}
            height={H - M.t - M.b}
            className="window"
          />
        ))}
        {[0, 30, 60, 90].map((a) => (
          <g key={a}>
            <line x1={M.l} x2={W - M.r} y1={y(a)} y2={y(a)} className="grid" />
            <text x={M.l - 4} y={y(a) + 4} className="axis-label" textAnchor="end">
              {a}°
            </text>
          </g>
        ))}
        {hourTicks(t0, t1).map((t) => (
          <g key={t}>
            <line x1={x(t)} x2={x(t)} y1={H - M.b} y2={H - M.b + 4} className="grid" />
            {(W > 420 || new Date(t).getHours() % 2 === 0) && (
              <text x={x(t)} y={H - 6} className="axis-label" textAnchor="middle">
                {new Date(t).getHours()}
              </text>
            )}
          </g>
        ))}
        <g clipPath="url(#plot)">
          <polyline points={line((i) => samples[i].limit_alt_deg)} className="limit" />
          <polyline points={line((i) => samples[i].moon_alt_deg)} className="moon" />
          <polyline points={line((i) => samples[i].alt_deg)} className="target" />
        </g>
        {transit !== undefined && transit >= t0 && transit <= t1 && vis.transit && (
          <circle cx={x(transit)} cy={y(vis.transit.alt_deg)} r={3.5} className="transit">
            <title>
              Transit {clock(vis.transit.time)} at {num(vis.transit.alt_deg, 0)}°
            </title>
          </circle>
        )}
        {h && hover !== undefined && (
          <g className="cursor">
            <line x1={x(times[hover])} x2={x(times[hover])} y1={M.t} y2={H - M.b} />
            <circle cx={x(times[hover])} cy={y(h.alt_deg)} r={3} />
          </g>
        )}
      </svg>
      <figcaption className="small">
        <span className="key target">━ {label}</span> <span className="key moon">┅ Moon</span>{" "}
        <span className="key limit">┄ min. altitude</span> <span className="key window">■ imaging window</span>
        <div className="readout" aria-live="polite">
          {h
            ? `${clock(h.time)} · alt ${num(h.alt_deg, 0)}° · az ${num(h.az_deg, 0)}°` +
              `${h.airmass ? ` · airmass ${num(h.airmass, 2)}` : ""} · Moon ${num(h.moon_alt_deg, 0)}° alt, ` +
              `${num(h.moon_separation_deg, 0)}° away${h.imageable ? " · imageable" : ""}`
            : "Tap or hover the chart for details."}
        </div>
      </figcaption>
    </figure>
  );
}
