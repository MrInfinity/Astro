// Observing sites and gear, kept in localStorage (the server is stateless for planning).
import type { Site } from "./api";

export interface SavedSite extends Site {
  name: string;
}

export interface Gear {
  width_px: number;
  height_px: number;
  pixel_um: number;
  focal_mm: number;
  aperture_mm: number;
}

const SITES_KEY = "plan.sites";
const CURRENT_KEY = "plan.site";
const GEAR_KEY = "plan.gear";

/** Nikon D5600 on a William Optics RedCat 51 (250 mm f/4.9). */
export const DEFAULT_GEAR: Gear = { width_px: 6000, height_px: 4000, pixel_um: 3.89, focal_mm: 250, aperture_mm: 51 };

export const EXAMPLE_SITE: SavedSite = { name: "Home", lat_deg: 50, lon_deg: 10, elevation_m: 200, horizon: [] };

function load<T>(key: string, fallback: T): T {
  try {
    const v = localStorage.getItem(key);
    return v ? (JSON.parse(v) as T) : fallback;
  } catch {
    return fallback;
  }
}

export function loadSites(): SavedSite[] {
  const s = load<SavedSite[]>(SITES_KEY, []);
  return Array.isArray(s) ? s.filter((x) => typeof x?.name === "string" && Number.isFinite(x.lat_deg)) : [];
}

export function saveSites(sites: SavedSite[]) {
  localStorage.setItem(SITES_KEY, JSON.stringify(sites));
}

export function loadCurrentSiteName(): string | null {
  return localStorage.getItem(CURRENT_KEY);
}

export function saveCurrentSiteName(name: string) {
  localStorage.setItem(CURRENT_KEY, name);
}

export function loadGear(): Gear {
  return { ...DEFAULT_GEAR, ...load<Partial<Gear>>(GEAR_KEY, {}) };
}

export function saveGear(g: Gear) {
  localStorage.setItem(GEAR_KEY, JSON.stringify(g));
}

/** Parse a horizon profile written as `az alt` lines (commas, semicolons or spaces). */
export function parseHorizon(text: string): { points: [number, number][]; errors: number[] } {
  const points: [number, number][] = [];
  const errors: number[] = [];
  text.split(/\r?\n/).forEach((line, i) => {
    const t = line.replace(/#.*/, "").trim();
    if (!t) return;
    const parts = t.split(/[\s,;]+/).map(Number);
    if (parts.length !== 2 || parts.some((n) => !Number.isFinite(n)) || parts[1] < -10 || parts[1] > 90) {
      errors.push(i + 1);
      return;
    }
    points.push([parts[0], parts[1]]);
  });
  return { points, errors };
}

export function formatHorizon(points: [number, number][]): string {
  return points.map(([a, h]) => `${a} ${h}`).join("\n");
}
