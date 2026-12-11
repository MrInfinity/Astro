// The form model of the sequence editor and its conversion to and from Sequence JSON.
import type { FrameKind } from "../../api";
import { formatDec, formatRa, parseCoordinates } from "../plan/coords";
import {
  DEFAULT_REJECT,
  SEQUENCE_SCHEMA,
  type Block,
  type CalibrationBlock,
  type ConditionSpec,
  type RejectRules,
  type Sequence,
  type Settle,
  type TargetBlock,
} from "./types";

export interface CalibForm {
  enabled: boolean;
  count: number;
  exposure_s: number;
  prompt: string;
}

export type RaOnly = "auto" | "ra" | "both";

export interface SequenceForm {
  name: string;
  target: string;
  coords: string;
  exposure_s: number;
  iso: number;
  count: number;
  countRejected: boolean;
  guide: boolean;
  ditherEnabled: boolean;
  ditherEvery: number;
  ditherAmount: number;
  raOnly: RaOnly;
  reject: RejectRules;
  waitDark: boolean;
  sunDeg: number;
  waitAltitude: boolean;
  altitudeDeg: number;
  flats: CalibForm;
  darks: CalibForm & { matchLights: boolean };
  bias: CalibForm;
}

const SETTLE: Settle = { pixels: 1.5, time: 10, timeout: 60 };

export const DEFAULT_FORM: SequenceForm = {
  name: "",
  target: "",
  coords: "",
  exposure_s: 120,
  iso: 800,
  count: 30,
  countRejected: false,
  guide: true,
  ditherEnabled: true,
  ditherEvery: 3,
  ditherAmount: 5,
  raOnly: "auto",
  reject: DEFAULT_REJECT,
  waitDark: true,
  sunDeg: -18,
  waitAltitude: false,
  altitudeDeg: 25,
  flats: { enabled: false, count: 30, exposure_s: 0.5, prompt: "Put the flat panel on the scope (do not refocus), then press Resume" },
  darks: {
    enabled: false,
    count: 20,
    exposure_s: 120,
    prompt: "Cover the scope for darks, then press Resume",
    matchLights: true,
  },
  bias: { enabled: false, count: 50, exposure_s: 0.00025, prompt: "" },
};

/** Problems the form can detect before sending (the server validates again on start). */
export function formProblems(f: SequenceForm): string[] {
  const p: string[] = [];
  if (!f.target.trim()) p.push("Target name is empty.");
  if (f.coords.trim() && !parseCoordinates(f.coords)) p.push("Coordinates are not understood.");
  if (f.waitAltitude && !parseCoordinates(f.coords)) p.push("The altitude precondition needs the target's RA/Dec.");
  if (!(f.exposure_s > 0)) p.push("Light exposure must be positive.");
  if (!(f.count >= 1)) p.push("Frame count must be at least 1.");
  if (f.ditherEnabled && !(f.ditherEvery >= 1 && f.ditherAmount > 0)) p.push("Dither needs every ≥ 1 and amount > 0.");
  for (const [label, c] of [
    ["Flats", f.flats],
    ["Darks", f.darks],
    ["Bias", f.bias],
  ] as const)
    if (c.enabled && !(c.count >= 1 && c.exposure_s >= 0)) p.push(`${label}: count ≥ 1 and a valid exposure needed.`);
  return p;
}

function calibration(kind: FrameKind, c: CalibForm, iso: number, exposure: number): CalibrationBlock {
  return {
    type: "calibration",
    kind,
    count: Math.round(c.count),
    exposure_s: exposure,
    iso: iso || null,
    prompt: c.prompt.trim() || null,
  };
}

export function toSequence(f: SequenceForm): Sequence {
  const pos = parseCoordinates(f.coords);
  const name = f.name.trim() || `${f.target.trim() || "Sequence"} ${new Date().toISOString().slice(0, 10)}`;
  const preconditions: ConditionSpec[] = [];
  if (f.waitDark) preconditions.push({ type: "sun_below", deg: f.sunDeg });
  if (f.waitAltitude && pos) preconditions.push({ type: "altitude_above", deg: f.altitudeDeg });

  const target: TargetBlock = {
    type: "target",
    name: f.target.trim(),
    ra_deg: pos ? Number(pos.ra_deg.toFixed(5)) : null,
    dec_deg: pos ? Number(pos.dec_deg.toFixed(5)) : null,
    instructions: [{ type: "expose", kind: "light", exposure_s: f.exposure_s, iso: f.iso || null }],
    loop_until: { type: "count", n: Math.round(f.count), include_rejected: f.countRejected },
    dither: f.ditherEnabled
      ? {
          every_n: Math.round(f.ditherEvery),
          amount_px: f.ditherAmount,
          ra_only: f.raOnly === "auto" ? null : f.raOnly === "ra",
          settle: SETTLE,
        }
      : null,
    auto_reject: f.reject,
  };
  const blocks: Block[] = [];
  if (f.guide) blocks.push({ type: "guide_start", settle: SETTLE });
  blocks.push(target);
  if (f.guide) blocks.push({ type: "guide_stop" });
  if (f.flats.enabled) blocks.push(calibration("flat", f.flats, f.iso, f.flats.exposure_s));
  if (f.darks.enabled)
    blocks.push(calibration("dark", f.darks, f.iso, f.darks.matchLights ? f.exposure_s : f.darks.exposure_s));
  if (f.bias.enabled) blocks.push(calibration("bias", f.bias, f.iso, f.bias.exposure_s));
  return { schema: SEQUENCE_SCHEMA, name, preconditions, blocks };
}

/**
 * Map a sequence back onto the form when it has the shape the form produces (optional guiding
 * around one target block with a single light expose and a count loop, then flats/darks/bias).
 * Returns `null` for anything else — edit those as JSON.
 */
export function fromSequence(s: Sequence): SequenceForm | null {
  const blocks = [...s.blocks];
  let guide = false;
  if (blocks[0]?.type === "guide_start") {
    guide = true;
    blocks.shift();
  }
  const t = blocks.shift();
  if (!t || t.type !== "target" || t.instructions.length !== 1) return null;
  const ex = t.instructions[0];
  if (ex.type !== "expose" || (ex.kind ?? "light") !== "light" || (ex.count ?? 1) !== 1) return null;
  if (t.loop_until.type !== "count") return null;
  if (guide) {
    if (blocks[0]?.type !== "guide_stop") return null;
    blocks.shift();
  }
  const f: SequenceForm = structuredClone(DEFAULT_FORM);
  f.name = s.name;
  f.target = t.name;
  f.coords = t.ra_deg != null && t.dec_deg != null ? `${formatRa(t.ra_deg)} ${formatDec(t.dec_deg)}` : "";
  f.exposure_s = ex.exposure_s;
  f.iso = ex.iso ?? 0;
  f.count = t.loop_until.n;
  f.countRejected = t.loop_until.include_rejected ?? false;
  f.guide = guide;
  f.ditherEnabled = !!t.dither;
  if (t.dither) {
    f.ditherEvery = t.dither.every_n;
    f.ditherAmount = t.dither.amount_px;
    f.raOnly = t.dither.ra_only == null ? "auto" : t.dither.ra_only ? "ra" : "both";
  }
  f.reject = { ...DEFAULT_REJECT, ...(t.auto_reject ?? {}) };
  f.waitDark = false;
  f.waitAltitude = false;
  for (const c of s.preconditions ?? []) {
    if (c.type === "sun_below") {
      f.waitDark = true;
      f.sunDeg = c.deg;
    } else if (c.type === "altitude_above") {
      f.waitAltitude = true;
      f.altitudeDeg = c.deg;
    } else return null;
  }
  for (const b of blocks) {
    if (b.type !== "calibration") return null;
    const c: CalibForm = { enabled: true, count: b.count, exposure_s: b.exposure_s, prompt: b.prompt ?? "" };
    if (b.kind === "flat" && !f.flats.enabled) f.flats = c;
    else if (b.kind === "dark" && !f.darks.enabled)
      f.darks = { ...c, matchLights: Math.abs(b.exposure_s - f.exposure_s) < 1e-9 };
    else if (b.kind === "bias" && !f.bias.enabled) f.bias = c;
    else return null;
  }
  return f;
}

/** Total light time and a rough end-of-sequence estimate. */
export function estimate(f: SequenceForm): { lightS: number; totalS: number } {
  const lightS = f.exposure_s * f.count;
  const dithers = f.ditherEnabled ? Math.floor(f.count / Math.max(1, f.ditherEvery)) * 15 : 0;
  const overhead = f.count * 3 + dithers;
  const calib =
    (f.flats.enabled ? f.flats.count * (f.flats.exposure_s + 2) : 0) +
    (f.darks.enabled ? f.darks.count * ((f.darks.matchLights ? f.exposure_s : f.darks.exposure_s) + 3) : 0) +
    (f.bias.enabled ? f.bias.count * 2 : 0);
  return { lightS, totalS: lightS + overhead + calib };
}
