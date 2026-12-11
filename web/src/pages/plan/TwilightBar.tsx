import type { MoonNight, NightTwilight, SunBelow, VisibilitySample } from "../../api";
import { clock, hours, pct } from "../../format";
import { covers, hourTicks, LEVEL_NAMES, nightRange, twilightLevel } from "./sky";

const PHASE: Record<string, string> = {
  new_moon: "New Moon",
  waxing_crescent: "Waxing crescent",
  first_quarter: "First quarter",
  waxing_gibbous: "Waxing gibbous",
  full_moon: "Full Moon",
  waning_gibbous: "Waning gibbous",
  last_quarter: "Last quarter",
  waning_crescent: "Waning crescent",
};

function boundaries(sb: SunBelow): number[] {
  return sb.kind === "interval" ? [Date.parse(sb.start), Date.parse(sb.end)] : [];
}

function span(sb: SunBelow): string {
  if (sb.kind === "always_below") return "all night";
  if (sb.kind === "never_below") return "never";
  return `${clock(sb.start)}–${clock(sb.end)}`;
}

/** Sunset → twilight stages → night → sunrise as a horizontal bar, with the Moon underneath. */
export function TwilightBar({
  night,
  moon,
  samples,
}: {
  night: NightTwilight;
  moon?: MoonNight;
  samples?: VisibilitySample[];
}) {
  const [t0, t1] = nightRange(night);
  const x = (t: number) => ((t - t0) / (t1 - t0)) * 100;
  const cuts = [
    t0,
    ...[night.sun_down, night.civil, night.nautical, night.astronomical].flatMap(boundaries).filter((t) => t > t0 && t < t1),
    t1,
  ].sort((a, b) => a - b);
  const segments = cuts.slice(1).map((end, i) => {
    const start = cuts[i];
    return { start, end, level: twilightLevel(night, (start + end) / 2) };
  });

  // Moon-up spans from the sampled curve.
  const moonSpans: [number, number][] = [];
  if (samples?.length) {
    let start: number | undefined;
    for (const s of samples) {
      const t = Date.parse(s.time);
      if (s.moon_alt_deg > 0 && start === undefined) start = t;
      if (s.moon_alt_deg <= 0 && start !== undefined) {
        moonSpans.push([start, t]);
        start = undefined;
      }
    }
    if (start !== undefined) moonSpans.push([start, Date.parse(samples[samples.length - 1].time)]);
  } else if (night.moon) {
    // From the night's rise/set (no sampled curve without a target).
    const m = night.moon;
    const rise = m.rise ? Date.parse(m.rise) : undefined;
    const set = m.set ? Date.parse(m.set) : undefined;
    if (m.status === "circumpolar") moonSpans.push([t0, t1]);
    else if (rise !== undefined && set !== undefined && rise < set) moonSpans.push([rise, set]);
    else {
      if (set !== undefined) moonSpans.push([t0, set]);
      if (rise !== undefined) moonSpans.push([rise, t1]);
    }
  }
  const now = Date.now();
  const illum = moon?.illuminated_fraction ?? night.moon_illuminated_fraction;
  const dark = night.astronomical;

  return (
    <div className="twilight">
      <div className="tw-ticks" aria-hidden="true">
        {hourTicks(t0, t1).map((t) => (
          <span key={t} style={{ left: `${x(t)}%` }} className={new Date(t).getHours() % 2 ? "odd" : undefined}>
            {new Date(t).getHours()}
          </span>
        ))}
      </div>
      <div className="tw-bar" role="img" aria-label={`Night of ${night.date}: astronomical darkness ${span(dark)}`}>
        {segments.map((s) => (
          <div
            key={s.start}
            className={`tw-seg l${s.level}`}
            style={{ left: `${x(s.start)}%`, width: `${x(s.end) - x(s.start)}%` }}
            title={`${LEVEL_NAMES[s.level]}: ${clock(new Date(s.start))}–${clock(new Date(s.end))}`}
          />
        ))}
        {now > t0 && now < t1 && <div className="tw-now" style={{ left: `${x(now)}%` }} title="Now" />}
      </div>
      <div className="tw-moon" aria-label="Moon above the horizon">
        {moonSpans.map(([a, b]) => (
          <div
            key={a}
            className="tw-moon-up"
            style={{ left: `${x(a)}%`, width: `${x(b) - x(a)}%`, opacity: 0.35 + 0.65 * illum }}
            title={`Moon up ${clock(new Date(a))}–${clock(new Date(b))}`}
          />
        ))}
      </div>
      <ul className="tw-legend small">
        <li>
          <i className="sw l0" /> Sunset/sunrise {span(night.sun_down)}
        </li>
        <li>
          <i className="sw l2" /> Nautical dark {span(night.nautical)}
        </li>
        <li>
          <i className="sw l4" /> Astronomical dark {span(dark)}{" "}
          {dark.kind === "interval" && <span className="muted">({hours((Date.parse(dark.end) - Date.parse(dark.start)) / 3.6e6)})</span>}
        </li>
        <li>
          <i className="sw moon" /> Moon {pct(illum)} lit{moon && ` (${PHASE[moon.phase] ?? moon.phase})`}
          {moon ? (
            <span className="muted">
              {" "}
              · rise {clock(moon.rise)} · set {clock(moon.set)} · up {hours(moon.hours_up_in_darkness)} while dark
            </span>
          ) : (
            night.moon && (
              <span className="muted">
                {" "}
                · {night.moon.status === "circumpolar" ? "up all night" : night.moon.status === "never_rises" ? "down all night" : `rise ${clock(night.moon.rise)} · set ${clock(night.moon.set)}`}
              </span>
            )
          )}
        </li>
      </ul>
      {dark.kind === "never_below" && (
        <p className="small warn-text">
          No astronomical darkness tonight at this latitude{covers(night.nautical, (t0 + t1) / 2) ? " — nautical only" : ""}.
        </p>
      )}
    </div>
  );
}
