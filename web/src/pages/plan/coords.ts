// Parsing and formatting of equatorial coordinates.
//
// Accepted forms (RA then Dec):
//   05h35m17.3s -05°23′28″   05:35:17.3 -05:23:28   5 35 17.3 -5 23 28
//   83.822 -5.391            (decimal degrees; RA may be "5.588h" for hours)

import type { Equatorial } from "../../api";

const MINUS = /[−–—]/g;

function numbers(s: string): number[] {
  return (s.match(/\d+(?:\.\d*)?|\.\d+/g) ?? []).map(Number);
}

function sexagesimal(parts: number[]): number {
  return (parts[0] ?? 0) + (parts[1] ?? 0) / 60 + (parts[2] ?? 0) / 3600;
}

/** Right ascension in degrees from hours-minutes-seconds or decimal (degrees, or hours with "h"). */
export function parseRa(text: string): number | null {
  const s = text.trim().toLowerCase();
  if (!s) return null;
  const n = numbers(s);
  if (n.length === 0 || n.length > 3) return null;
  const sexa = n.length > 1 || /[hms:]/.test(s);
  let deg: number;
  if (sexa && !/[°d]/.test(s)) {
    if (n[0] >= 24 || (n[1] ?? 0) >= 60 || (n[2] ?? 0) >= 60) return null;
    deg = sexagesimal(n) * 15;
  } else {
    deg = sexagesimal(n);
  }
  return deg >= 0 && deg < 360 ? deg : null;
}

/** Declination in degrees from d-m-s or decimal degrees. */
export function parseDec(text: string): number | null {
  const s = text.trim().replace(MINUS, "-");
  if (!s) return null;
  const n = numbers(s);
  if (n.length === 0 || n.length > 3) return null;
  if ((n[1] ?? 0) >= 60 || (n[2] ?? 0) >= 60) return null;
  const v = sexagesimal(n) * (s.startsWith("-") ? -1 : 1);
  return v >= -90 && v <= 90 ? v : null;
}

/** Split "RA Dec" text into its two halves. */
function splitPair(text: string): [string, string] | null {
  const s = text.trim().replace(MINUS, "-");
  if (s.includes(",")) {
    const [a, b] = s.split(",", 2);
    return [a, b];
  }
  // A sign that is not at the start begins the declination.
  const sign = s.slice(1).search(/[+-]/);
  if (sign >= 0) return [s.slice(0, sign + 1), s.slice(sign + 1)];
  // After an "s" (or ″) closing the RA seconds.
  const sec = /^([^a-z]*\d\s*h[^a-z]*m[^a-z]*s)\s*(.+)$/i.exec(s);
  if (sec) return [sec[1], sec[2]];
  const tokens = s.split(/\s+/);
  if (tokens.length === 2) return [tokens[0], tokens[1]];
  if (tokens.length === 4) return [tokens.slice(0, 2).join(" "), tokens.slice(2).join(" ")];
  if (tokens.length === 6) return [tokens.slice(0, 3).join(" "), tokens.slice(3).join(" ")];
  return null;
}

/** Parse "RA Dec" in one string. */
export function parseCoordinates(text: string): Equatorial | null {
  const p = splitPair(text);
  if (!p) return null;
  const ra = parseRa(p[0]);
  const dec = parseDec(p[1]);
  return ra === null || dec === null ? null : { ra_deg: ra, dec_deg: dec };
}

function pad(n: number, w = 2, d = 0): string {
  const s = n.toFixed(d);
  const [i, f] = s.split(".");
  return f !== undefined ? `${i.padStart(w, "0")}.${f}` : i.padStart(w, "0");
}

export function formatRa(deg: number): string {
  let t = Math.round(((((deg % 360) + 360) % 360) / 15) * 36000) / 10; // 0.1 s of time
  const h = Math.floor(t / 3600);
  t -= h * 3600;
  const m = Math.floor(t / 60);
  const sec = t - m * 60;
  return `${pad(h % 24)}h${pad(m)}m${pad(sec, 2, 1)}s`;
}

export function formatDec(deg: number): string {
  const sign = deg < 0 ? "−" : "+";
  let t = Math.round(Math.abs(deg) * 3600);
  const d = Math.floor(t / 3600);
  t -= d * 3600;
  const m = Math.floor(t / 60);
  return `${sign}${pad(d)}°${pad(m)}′${pad(t - m * 60)}″`;
}
