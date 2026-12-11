// Shared helpers for the night charts.
import { useEffect, useRef, useState } from "react";
import type { NightTwilight, SunBelow } from "../../api";

/** Darkness level from the Sun's altitude: 0 day, 1 civil, 2 nautical, 3 astronomical twilight, 4 night. */
export function sunLevel(sunAltDeg: number): number {
  if (sunAltDeg > -0.8333) return 0;
  if (sunAltDeg > -6) return 1;
  if (sunAltDeg > -12) return 2;
  if (sunAltDeg > -18) return 3;
  return 4;
}

export const LEVEL_NAMES = ["Day", "Civil twilight", "Nautical twilight", "Astronomical twilight", "Night"];

export function covers(sb: SunBelow, t: number): boolean {
  if (sb.kind === "always_below") return true;
  if (sb.kind === "never_below") return false;
  return Date.parse(sb.start) <= t && t <= Date.parse(sb.end);
}

/** Darkness level at time `t` (ms) from the twilight intervals. */
export function twilightLevel(n: NightTwilight, t: number): number {
  return [n.sun_down, n.civil, n.nautical, n.astronomical].filter((s) => covers(s, t)).length;
}

/** Display range: sunset − 45 min to sunrise + 45 min, else the noon-to-noon window. */
export function nightRange(n: NightTwilight): [number, number] {
  const pad = 45 * 60_000;
  if (n.sun_down.kind === "interval") return [Date.parse(n.sun_down.start) - pad, Date.parse(n.sun_down.end) + pad];
  return [Date.parse(n.window_start), Date.parse(n.window_end)];
}

/** Whole local hours between two instants (ms). */
export function hourTicks(t0: number, t1: number): number[] {
  const d = new Date(t0);
  d.setMinutes(0, 0, 0);
  const out: number[] = [];
  for (let t = d.getTime() + 3_600_000; t < t1; t += 3_600_000) out.push(t);
  return out;
}

/** Width of an element, tracked with a ResizeObserver. */
export function useWidth<T extends HTMLElement>(fallback = 600) {
  const ref = useRef<T>(null);
  const [width, setWidth] = useState(fallback);
  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    setWidth(el.clientWidth || fallback);
    const ro = new ResizeObserver((e) => setWidth(Math.max(200, Math.round(e[0].contentRect.width))));
    ro.observe(el);
    return () => ro.disconnect();
  }, [fallback]);
  return [ref, width] as const;
}
