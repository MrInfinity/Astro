// Formatting helpers shared by the pages. Times are shown in the browser's time zone.

/** `h:mm` of a duration in seconds (e.g. total integration). */
export function hhmm(seconds: number): string {
  const m = Math.round(seconds / 60);
  return `${Math.floor(m / 60)}:${String(m % 60).padStart(2, "0")}`;
}

/** Short human duration: `45 s`, `12 min`, `2 h 05 min`. */
export function duration(seconds: number): string {
  if (!Number.isFinite(seconds)) return "–";
  if (seconds < 90) return `${seconds < 10 ? seconds.toFixed(1) : Math.round(seconds)} s`;
  const m = Math.round(seconds / 60);
  if (m < 90) return `${m} min`;
  return `${Math.floor(m / 60)} h ${String(m % 60).padStart(2, "0")} min`;
}

/** Hours as `3.2 h`. */
export function hours(h: number): string {
  return `${h.toFixed(1)} h`;
}

/** Parse an ISO time; strings without a zone (library frames) are taken as UTC. */
export function parseTime(iso: string): Date {
  return new Date(/[zZ]|[+-]\d\d:?\d\d$/.test(iso) ? iso : `${iso}Z`);
}

/** Local `HH:MM`. */
export function clock(iso: string | Date | null | undefined): string {
  if (!iso) return "–";
  const d = typeof iso === "string" ? parseTime(iso) : iso;
  return d.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
}

/** Local date and time, short. */
export function dateTime(iso: string | null | undefined): string {
  if (!iso) return "–";
  return parseTime(iso).toLocaleString([], { dateStyle: "short", timeStyle: "short" });
}

/** Fixed decimals, or a dash for missing values. */
export function num(v: number | null | undefined, digits = 1): string {
  return v === null || v === undefined || !Number.isFinite(v) ? "–" : v.toFixed(digits);
}

/** Percentage from a 0..1 fraction. */
export function pct(f: number, digits = 0): string {
  return `${(f * 100).toFixed(digits)}%`;
}

/** File name of a path (either separator). */
export function basename(path: string): string {
  return path.split(/[\\/]/).pop() ?? path;
}

/** Today's local date as `YYYY-MM-DD`. */
export function localDate(d = new Date()): string {
  return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, "0")}-${String(d.getDate()).padStart(2, "0")}`;
}

/** Pretty JSON for <pre>. */
export function prettyJson(v: unknown): string {
  try {
    return JSON.stringify(v, null, 2);
  } catch {
    return String(v);
  }
}
