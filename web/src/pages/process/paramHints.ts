// Labels, ranges and choices for op parameters (from the param structs in crates/astro-post).
// Anything not listed here gets an editor inferred from its default value.
import type { Json } from "./types";

export interface NumberHint {
  kind: "number";
  label?: string;
  min: number;
  max: number;
  step: number;
  integer?: boolean;
  /** Logarithmic slider (for values spanning decades). */
  log?: boolean;
  help?: string;
  /** For `null`-default params: the value used when "auto" is switched off. */
  manual?: number;
}

export interface ChoiceHint {
  kind: "choice";
  label?: string;
  options: string[];
  help?: string;
}

export interface TextHint {
  kind: "bool" | "list" | "json" | "text";
  label?: string;
  help?: string;
}

export type ParamHint = NumberHint | ChoiceHint | TextHint;

const n = (min: number, max: number, step: number, extra: Partial<NumberHint> = {}): NumberHint => ({
  kind: "number",
  min,
  max,
  step,
  ...extra,
});
const choice = (options: string[], extra: Partial<ChoiceHint> = {}): ChoiceHint => ({ kind: "choice", options, ...extra });

const BACKGROUND: Record<string, ParamHint> = {
  grid: n(4, 64, 1, { integer: true, label: "Sample grid (cells per side)" }),
  degree: n(1, 4, 1, { integer: true, label: "Polynomial degree", help: "1 = linear gradient … 4 = complex" }),
  smoothing: n(1e-7, 1e-1, 1e-7, { log: true, label: "Spline smoothing λ", help: "Used by background.rbf only" }),
  tolerance: n(0.5, 10, 0.1, { label: "Tolerance (σ above surface)", help: "Lower rejects more nebula/galaxy cells" }),
  shadow_tolerance: n(0.5, 10, 0.1, { label: "Shadow tolerance (σ below)" }),
  max_dispersion: n(1, 10, 0.1, { label: "Max cell dispersion (× median)" }),
  clip_sigma: n(1, 5, 0.1, { label: "Per-cell clipping κ" }),
  correction: choice(["subtract", "divide"], { help: "Subtract light pollution; divide for vignetting" }),
  grow: n(0, 5, 1, { integer: true, label: "Grow rejected objects (cells)" }),
  max_iterations: n(1, 50, 1, { integer: true }),
  samples: { kind: "json", label: "Extra samples [{x, y, radius?}]" },
  exclude: { kind: "json", label: "Exclusion circles [{x, y, radius?}]" },
};

export const PARAM_HINTS: Record<string, Record<string, ParamHint>> = {
  "background.poly@1": BACKGROUND,
  "background.rbf@1": BACKGROUND,
  "stretch.mtf@1": {
    shadows: n(0, 0.5, 0.001, { label: "Shadows clip" }),
    midtones: n(0.001, 0.999, 0.001, { label: "Midtones balance", help: "Lower brightens" }),
    highlights: n(0.5, 1, 0.001, { label: "Highlights clip" }),
  },
  "stretch.autostf@1": {
    target_background: n(0.05, 0.5, 0.005, { label: "Target background" }),
    shadows_clipping: n(-5, 0, 0.05, { label: "Shadows clipping (MAD σ)" }),
    linked: { kind: "bool", label: "Linked channels", help: "Off neutralizes the background colour" },
  },
  "stretch.arcsinh@1": {
    stretch: n(1, 1000, 1, { log: true, label: "Stretch factor β" }),
    black_point: n(0, 0.2, 0.0005, { label: "Black point" }),
    protect_highlights: { kind: "bool", label: "Protect highlights" },
  },
  "stretch.ghs@1": {
    D: n(0, 15, 0.05, { label: "Stretch D (ln(D+1))", help: "0 = identity" }),
    b: n(-5, 15, 0.1, { label: "Local intensity b", help: "Higher concentrates contrast near SP" }),
    SP: n(0, 1, 0.0005, { label: "Symmetry point SP", help: "Level of maximum contrast (≈ background)" }),
    LP: n(0, 1, 0.0005, { label: "Protect shadows LP", help: "0 ≤ LP ≤ SP" }),
    HP: n(0, 1, 0.001, { label: "Protect highlights HP", help: "SP ≤ HP ≤ 1" }),
    color: choice(["independent", "luminance"], { help: "Luminance keeps hue and saturation" }),
  },
  "curves@1": {
    points: { kind: "json", label: "Points [[x, y], …] in 0–1", help: "x strictly increasing" },
    channel: choice(["rgb", "red", "green", "blue", "luminance"]),
  },
  "levels@1": {
    black: n(0, 1, 0.001, { label: "Input black" }),
    white: n(0, 1, 0.001, { label: "Input white" }),
    gamma: n(0.1, 5, 0.01, { label: "Gamma", help: "> 1 brightens midtones" }),
    out_black: n(0, 1, 0.001, { label: "Output black" }),
    out_white: n(0, 1, 0.001, { label: "Output white" }),
  },
  "denoise.starlet@1": {
    layers: n(1, 10, 1, { integer: true, label: "Layers" }),
    thresholds: { kind: "list", label: "k-σ thresholds per layer", help: "Last value repeats, e.g. 3, 2.5, 2, 1.5" },
    amounts: { kind: "list", label: "Amount per layer (0–1)", help: "Last value repeats" },
    soft: { kind: "bool", label: "Soft thresholding" },
    noise_sigma: n(0, 0.1, 0.0001, { label: "Noise σ", manual: 0.001, help: "Auto: estimated per channel" }),
  },
  "deconvolve.rl@1": {
    psf: choice(["gaussian", "moffat"], { label: "PSF" }),
    fwhm: n(0.5, 15, 0.05, { label: "PSF FWHM (px)", manual: 2.5, help: "Auto: measured from the stars" }),
    beta: n(1, 10, 0.1, { label: "Moffat β" }),
    iterations: n(1, 200, 1, { integer: true, label: "Iterations" }),
    regularization: n(0, 0.05, 0.0005, { label: "TV regularization λ" }),
    deringing: { kind: "bool", label: "Deringing" },
    dering_radius: n(0.5, 20, 0.5, { label: "Deringing radius (px)", manual: 3 }),
    star_protection: n(0, 1, 0.05, { label: "Star protection" }),
    target: choice(["luminance", "channels"]),
  },
  "mask.luminance@1": {
    low: n(0, 1, 0.005),
    high: n(0, 1, 0.005),
    fuzziness: n(0, 0.5, 0.005),
    blur: n(0, 50, 0.5, { label: "Blur σ (px)" }),
    invert: { kind: "bool" },
  },
  "mask.stars@1": {
    mode: choice(["stars", "starlet"]),
    scale: n(0.5, 5, 0.1, { label: "Radius (× FWHM)" }),
    softness: n(0, 1, 0.05),
    min_radius: n(0.5, 20, 0.5, { label: "Min radius (px)" }),
    flux_growth: n(0, 3, 0.05, { label: "Growth per flux decade" }),
    detection_sigma: n(2, 20, 0.5, { label: "Detection σ" }),
    layers: n(1, 6, 1, { integer: true, label: "Starlet layers" }),
    threshold: n(1, 10, 0.1, { label: "Starlet k-σ" }),
    blur: n(0, 20, 0.5, { label: "Blur σ (px)" }),
  },
  "mask.blur@1": { sigma: n(0, 50, 0.5, { label: "σ (px)" }) },
  "mask.combine@1": { mode: choice(["max", "min", "multiply", "add", "subtract"]) },
  "color.neutralize@1": {
    upper_sigma: n(0, 5, 0.05, { label: "Background limit (σ above median)" }),
    upper_limit: n(0, 1, 0.001, { label: "Absolute limit", manual: 0.1 }),
  },
  "color.white_balance_stars@1": {
    detection_sigma: n(2, 30, 0.5, { label: "Detection σ" }),
    max_stars: n(10, 5000, 10, { integer: true, label: "Max stars" }),
    aperture: n(0.5, 5, 0.1, { label: "Aperture (× FWHM)" }),
    saturation: n(0.5, 1, 0.005, { label: "Saturation level" }),
  },
  "color.saturation@1": { amount: n(0, 3, 0.01, { label: "Chroma × (1 = unchanged)" }) },
  "color.scnr@1": {
    method: choice(["average_neutral", "maximum_neutral"]),
    amount: n(0, 1, 0.01),
  },
  "stars.remove@1": {
    backend: choice(["classical", "onnx"], { help: "onnx needs an astrod built with --features onnx, onnxruntime and a model" }),
    stars_mode: choice(["add", "screen"], {
      label: "Star layer mode",
      help: "add for linear data, screen for stretched; use the same in stars.recombine",
    }),
    mask_scale: n(0.5, 3, 0.05, { label: "Mask size (× radius)", help: "Classical: larger catches more halo" }),
    detection_sigma: n(2, 20, 0.5, { label: "Detection threshold (σ)" }),
    min_radius: n(0, 20, 0.5, { label: "Min mask radius (px)" }),
    max_radius: n(10, 500, 1, { label: "Max mask radius (px)" }),
    noise: n(0, 2, 0.05, { label: "Fill texture (× noise)" }),
    model: { kind: "text", label: "ONNX model path", help: "Empty = ASTRO_STARNET_MODEL on the astrod machine" },
    runtime: { kind: "text", label: "onnxruntime library", help: "Empty = ASTRO_ONNXRUNTIME or onnxruntime.dll on PATH" },
    tile: n(64, 1024, 32, { integer: true, label: "Tile (dynamic-size models)" }),
    overlap: n(0, 128, 4, { integer: true, label: "Tile overlap (px per side)" }),
    normalization: choice(["zero_one", "minus_one_one"]),
    layout: choice(["auto", "nchw", "nhwc"]),
    output: choice(["starless", "stars"], { label: "Model outputs" }),
    stretch: choice(["auto", "always", "never"], { help: "Reversible stretch of linear input before the model" }),
  },
  "stars.recombine@1": {
    mode: choice(["add", "screen"]),
    amount: n(0, 2, 0.01, { label: "Star intensity" }),
    size: n(0.2, 1, 0.01, { label: "Star size (× FWHM)" }),
    radius: n(2, 40, 1, { integer: true, label: "Reduction radius (px)" }),
  },
  "stars.reduce@1": {
    size: n(0.2, 1, 0.01, { label: "Star size (× FWHM)" }),
    amount: n(0, 2, 0.01, { label: "Star intensity" }),
    radius: n(2, 40, 1, { integer: true, label: "Neighbourhood radius (px)" }),
  },
};

/** Hint for a parameter: the table above, else inferred from the default value. */
export function hintFor(op: string, key: string, def: Json): ParamHint {
  const h = PARAM_HINTS[op]?.[key];
  if (h) return h;
  if (typeof def === "boolean") return { kind: "bool" };
  if (typeof def === "number") {
    const integer = Number.isInteger(def) && Math.abs(def) >= 1;
    if (def >= 0 && def <= 1 && !integer) return n(0, 1, 0.001);
    const span = Math.max(10, Math.abs(def) * 4);
    return n(def < 0 ? -span : 0, span, integer ? 1 : span / 1000, { integer });
  }
  if (Array.isArray(def) && def.every((v) => typeof v === "number")) return { kind: "list" };
  if (typeof def === "string") return { kind: "text" };
  return { kind: "json" };
}

export function prettyLabel(key: string): string {
  return key.replace(/_/g, " ").replace(/^./, (c) => c.toUpperCase());
}

/** Ops whose output is display-referred (screen stretch should be off after them). */
export function isStretch(op: string): boolean {
  return op.startsWith("stretch.");
}

export function isMaskOp(op: string): boolean {
  return op.startsWith("mask.");
}

/** Short display name: `stretch.ghs@1` → `stretch.ghs`. */
export function opLabel(op: string): string {
  return op.replace(/@\d+$/, "");
}
