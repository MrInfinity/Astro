// The linear-pipeline model of the Process page and its translation to a recipe graph.
//
// Image steps form a chain: each takes the previous image step's output. Mask-producing steps
// (`mask.luminance`, `mask.stars`) read the current chain image without advancing the chain;
// `mask.invert`/`mask.blur` read an earlier mask and `mask.combine` two. Any image step may
// use an earlier mask step as its node mask. Disabled steps are skipped (references to a
// disabled mask are dropped).
//
// Star steps: `stars.remove` advances the chain with the starless image and makes its
// `id:stars` layer the current star layer; `stars.reduce` reads the current star layer and
// replaces it (without advancing the chain); `stars.recombine` takes the chain image and the
// current star layer and advances the chain.
import { isMaskOp, isStretch } from "./paramHints";
import { RECIPE_SCHEMA, type Params, type Recipe, type RecipeNode } from "./types";

export const INPUT = "stack";

export interface Step {
  /** Stable id, also the node id (`n1`, `n2`, …). */
  id: string;
  op: string;
  params: Params;
  enabled: boolean;
  /** Mask step applied to this image step. */
  mask?: string;
  /** Mask inputs of mask.invert / mask.blur (1) and mask.combine (2). */
  maskInputs?: string[];
}

/** Ops that take masks rather than the chain image as input. */
export function maskInputCount(op: string): number {
  if (op.startsWith("mask.combine")) return 2;
  if (op.startsWith("mask.invert") || op.startsWith("mask.blur")) return 1;
  return 0;
}

/** Star-layer consumers (need an earlier `stars.remove`). */
export function isStarLayerOp(op: string): boolean {
  return op.startsWith("stars.reduce") || op.startsWith("stars.recombine");
}

export function newId(steps: Step[]): string {
  let i = steps.length + 1;
  while (steps.some((s) => s.id === `n${i}`)) i++;
  return `n${i}`;
}

export interface Built {
  recipe: Recipe;
  /** Node reference each step reads as its main input (for "before"). */
  inputOf: Record<string, string>;
  /** Whether a stretch has been applied by the time each step's output exists. */
  stretchedAt: Record<string, boolean>;
  /** Steps that are actually in the recipe. */
  included: Set<string>;
  problems: string[];
}

export function buildRecipe(steps: Step[], inputPath: string): Built {
  const nodes: RecipeNode[] = [];
  const inputOf: Record<string, string> = {};
  const stretchedAt: Record<string, boolean> = {};
  const included = new Set<string>();
  const problems: string[] = [];
  const masks = new Set<string>();
  let chain = INPUT;
  let stretched = false;
  let starsRef: string | undefined;

  for (const s of steps) {
    if (!s.enabled) continue;
    const mi = maskInputCount(s.op);
    if (isMaskOp(s.op)) {
      let ins: string[];
      if (mi === 0) ins = [chain];
      else {
        const wanted = (s.maskInputs ?? []).filter((m) => masks.has(m));
        const fallback = [...masks].reverse();
        ins = [];
        for (let k = 0; k < mi; k++) {
          const m = wanted[k] ?? fallback.find((f) => !ins.includes(f));
          if (m) ins.push(m);
        }
        if (ins.length < mi) {
          problems.push(`${s.id} (${s.op}) needs ${mi} earlier mask step(s).`);
          continue;
        }
      }
      nodes.push({ id: s.id, op: s.op, in: ins, params: s.params });
      inputOf[s.id] = ins[0];
      stretchedAt[s.id] = false;
      masks.add(s.id);
      included.add(s.id);
      continue;
    }
    if (isStarLayerOp(s.op) && !starsRef) {
      problems.push(`${s.id} (${s.op}) needs an earlier stars.remove step.`);
      continue;
    }
    if (s.op.startsWith("stars.reduce") && starsRef) {
      nodes.push({ id: s.id, op: s.op, in: [starsRef], params: s.params });
      inputOf[s.id] = starsRef;
      stretchedAt[s.id] = stretched;
      included.add(s.id);
      starsRef = s.id;
      continue;
    }
    const ins = s.op.startsWith("stars.recombine") && starsRef ? [chain, starsRef] : [chain];
    const node: RecipeNode = { id: s.id, op: s.op, in: ins, params: s.params };
    if (s.mask) {
      if (masks.has(s.mask)) node.mask = s.mask;
      else problems.push(`${s.id}: mask ${s.mask} is disabled or comes later — ignored.`);
    }
    nodes.push(node);
    inputOf[s.id] = chain;
    if (isStretch(s.op)) stretched = true;
    stretchedAt[s.id] = stretched;
    included.add(s.id);
    chain = s.id;
    if (s.op.startsWith("stars.remove")) starsRef = `${s.id}:stars`;
  }
  return {
    recipe: { schema: RECIPE_SCHEMA, inputs: { [INPUT]: inputPath }, nodes, output: chain },
    inputOf,
    stretchedAt,
    included,
    problems,
  };
}

/** Steps from a recipe (best effort: any graph whose nodes use the forms above). */
export function stepsFromRecipe(r: Recipe): Step[] {
  return r.nodes.map((n) => ({
    id: n.id,
    op: n.op,
    params: n.params ?? {},
    enabled: true,
    mask: n.mask,
    maskInputs: maskInputCount(n.op) ? n.in : undefined,
  }));
}

/** Steps as saved/exported (`astro-app/process-steps@1`), so disabled steps survive. */
export interface SavedPipeline {
  schema: "astro-app/process-steps@1";
  steps: Step[];
}

export interface Preset {
  name: string;
  description: string;
  steps: { op: string; params?: Params }[];
}

export const PRESETS: Preset[] = [
  {
    name: "Quick look",
    description: "Remove the gradient and auto-stretch.",
    steps: [{ op: "background.poly@1" }, { op: "stretch.autostf@1" }],
  },
  {
    name: "Nebula",
    description: "Gradient, neutral background, noise reduction, GHS stretch, saturation, green removal.",
    steps: [
      { op: "background.poly@1" },
      { op: "color.neutralize@1" },
      { op: "denoise.starlet@1", params: { amounts: [0.8, 0.6, 0.4, 0.2] } },
      // Gentle enough for a typical post-gradient background (~0.02); tune D/SP per image.
      { op: "stretch.ghs@1", params: { D: 2, b: 0, SP: 0, LP: 0, HP: 1, color: "luminance" } },
      { op: "color.saturation@1", params: { amount: 1.4 } },
      { op: "color.scnr@1" },
    ],
  },
  {
    name: "Galaxy with deconvolution",
    description: "Gradient, Richardson-Lucy sharpening, arcsinh stretch and a gentle S-curve.",
    steps: [
      { op: "background.poly@1", params: { degree: 2 } },
      { op: "deconvolve.rl@1", params: { iterations: 15, star_protection: 0.5 } },
      { op: "stretch.arcsinh@1", params: { stretch: 150 } },
      {
        op: "curves@1",
        params: {
          points: [
            [0, 0],
            [0.25, 0.2],
            [0.75, 0.82],
            [1, 1],
          ],
        },
      },
    ],
  },
];

export function presetSteps(p: Preset, defaults: (op: string) => Params): Step[] {
  return p.steps.map((s, i) => ({
    id: `n${i + 1}`,
    op: s.op,
    params: { ...defaults(s.op), ...(s.params ?? {}) },
    enabled: true,
  }));
}
