// Small astronomy helpers for the ?dev=1 polar-alignment simulator: sidereal time, precession
// (IAU 1976, Meeus ch. 21), refraction and horizontal <-> equatorial conversion. Real solves
// are sent to `/polar/*` as J2000 + UTC and converted on the server (which also applies
// nutation and aberration), so the simulator agrees with it to ~20″.

export type V3 = [number, number, number];

const D2R = Math.PI / 180;

export function julianDay(t: Date): number {
  return t.getTime() / 86_400_000 + 2440587.5;
}

/** Greenwich mean sidereal time, hours (Meeus 12.4). */
export function gmstHours(t: Date): number {
  const jd = julianDay(t);
  const T = (jd - 2451545.0) / 36525;
  const deg = 280.46061837 + 360.98564736629 * (jd - 2451545.0) + 0.000387933 * T * T - (T * T * T) / 38710000;
  return (((deg % 360) + 360) % 360) / 15;
}

/** Local mean sidereal time, hours; `lonDeg` east positive. */
export function lstHours(t: Date, lonDeg: number): number {
  return (((gmstHours(t) + lonDeg / 15) % 24) + 24) % 24;
}

type M3 = [V3, V3, V3];

function mul(m: M3, v: V3): V3 {
  return [
    m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
    m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
    m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
  ];
}
function mulT(m: M3, v: V3): V3 {
  return [
    m[0][0] * v[0] + m[1][0] * v[1] + m[2][0] * v[2],
    m[0][1] * v[0] + m[1][1] * v[1] + m[2][1] * v[2],
    m[0][2] * v[0] + m[1][2] * v[1] + m[2][2] * v[2],
  ];
}
function mm(a: M3, b: M3): M3 {
  const r = [0, 1, 2].map((i) => [0, 1, 2].map((j) => a[i][0] * b[0][j] + a[i][1] * b[1][j] + a[i][2] * b[2][j]));
  return r as M3;
}
const R3 = (a: number): M3 => [
  [Math.cos(a), Math.sin(a), 0],
  [-Math.sin(a), Math.cos(a), 0],
  [0, 0, 1],
];
const R2 = (a: number): M3 => [
  [Math.cos(a), 0, -Math.sin(a)],
  [0, 1, 0],
  [Math.sin(a), 0, Math.cos(a)],
];

/** Precession matrix J2000 → mean equator of date (IAU 1976). */
function precession(t: Date): M3 {
  const T = (julianDay(t) - 2451545.0) / 36525;
  const as = D2R / 3600;
  const zeta = (2306.2181 * T + 0.30188 * T * T + 0.017998 * T ** 3) * as;
  const z = (2306.2181 * T + 1.09468 * T * T + 0.018203 * T ** 3) * as;
  const theta = (2004.3109 * T - 0.42665 * T * T - 0.041833 * T ** 3) * as;
  return mm(R3(-z), mm(R2(theta), R3(-zeta)));
}

function radec(v: V3): [number, number] {
  const ra = Math.atan2(v[1], v[0]) / D2R;
  return [((ra % 360) + 360) % 360, Math.asin(Math.max(-1, Math.min(1, v[2]))) / D2R];
}
function vec(ra: number, dec: number): V3 {
  const a = ra * D2R;
  const d = dec * D2R;
  return [Math.cos(d) * Math.cos(a), Math.cos(d) * Math.sin(a), Math.sin(d)];
}

/** J2000 → mean position of date. */
export function precessToDate(raDeg: number, decDeg: number, t: Date): [number, number] {
  return radec(mul(precession(t), vec(raDeg, decDeg)));
}

/** Mean position of date → J2000. */
export function precessToJ2000(raDeg: number, decDeg: number, t: Date): [number, number] {
  return radec(mulT(precession(t), vec(raDeg, decDeg)));
}

/** Refraction (degrees) to add to a true altitude (Saemundsson), as the server uses. */
export function refraction(trueAltDeg: number): number {
  const h = Math.max(-1, trueAltDeg);
  return 1.02 / Math.tan((h + 10.3 / (h + 5.11)) * D2R) / 60;
}

// ---- Horizontal frame helpers (x north, y east, z up), matching astro-solve::polar ----

export function fromAltAz(alt: number, az: number): V3 {
  const a = alt * D2R;
  const z = az * D2R;
  return [Math.cos(a) * Math.cos(z), Math.cos(a) * Math.sin(z), Math.sin(a)];
}

export function toAltAz(v: V3): [number, number] {
  return [
    Math.asin(Math.max(-1, Math.min(1, v[2]))) / D2R,
    (((Math.atan2(v[1], v[0]) / D2R) % 360) + 360) % 360,
  ];
}

function cross(a: V3, b: V3): V3 {
  return [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
}
function dot(a: V3, b: V3): number {
  return a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
}

/** Rotate `v` about unit axis `k` by `angle` radians (Rodrigues). */
export function rotate(v: V3, k: V3, angle: number): V3 {
  const s = Math.sin(angle);
  const c = Math.cos(angle);
  const kxv = cross(k, v);
  const kd = dot(k, v) * (1 - c);
  return [v[0] * c + kxv[0] * s + k[0] * kd, v[1] * c + kxv[1] * s + k[1] * kd, v[2] * c + kxv[2] * s + k[2] * kd];
}

/** Knob adjustment (radians): raise altitude by `dalt`, then turn azimuth by `daz`. */
export function adjust(v: V3, dalt: number, daz: number): V3 {
  return rotate(rotate(v, [0, 1, 0], -dalt), [0, 0, 1], daz);
}

/** Physical (refracted) horizontal direction → mean equatorial of date. */
export function physicalToEquatorial(v: V3, latDeg: number, lst: number): [number, number] {
  const [altPhys, az] = toAltAz(v);
  let alt = altPhys;
  for (let i = 0; i < 5; i++) alt = altPhys - refraction(alt);
  const a = alt * D2R;
  const z = az * D2R;
  const p = latDeg * D2R;
  const dec = Math.asin(Math.sin(p) * Math.sin(a) + Math.cos(p) * Math.cos(a) * Math.cos(z));
  const h = Math.atan2(-Math.sin(z) * Math.cos(a), Math.sin(a) * Math.cos(p) - Math.cos(a) * Math.cos(z) * Math.sin(p));
  return [(((lst * 15 - h / D2R) % 360) + 360) % 360, dec / D2R];
}

/** Altitude and azimuth of the (refracted or true) celestial pole. */
export function poleAltAz(latDeg: number, refracted: boolean): [number, number] {
  const alt = Math.abs(latDeg);
  return [refracted ? alt + refraction(alt) : alt, latDeg >= 0 ? 0 : 180];
}

/** Separation of two positions, degrees. */
export function separation(ra1: number, dec1: number, ra2: number, dec2: number): number {
  return Math.acos(Math.max(-1, Math.min(1, dot(vec(ra1, dec1), vec(ra2, dec2))))) / D2R;
}
