// Post-processing recipes (`astro-app/recipe@1`, crates/astro-post) and the /process routes.
import { ApiError, request, type JobInfo } from "../../api";

export const RECIPE_SCHEMA = "astro-app/recipe@1";

export type Json = null | boolean | number | string | Json[] | { [k: string]: Json };
export type Params = { [k: string]: Json };

export interface OpInfo {
  name: string;
  description: string;
  /** Complete default parameter object. */
  params_schema_example: Params;
}

export interface RecipeNode {
  id: string;
  op: string;
  in: string[];
  mask?: string;
  params: Params;
}

export interface Recipe {
  schema: string;
  inputs: Record<string, string>;
  nodes: RecipeNode[];
  output: string;
}

export interface PreviewRequest {
  recipe: Recipe;
  inputs: Record<string, string>;
  max_dim?: number;
  node?: string;
  screen_stretch?: boolean;
}

export interface PreviewResult {
  url: string;
  ms: number | null;
}

/** Fetch a preview JPEG as an object URL (revoke it when replaced). */
async function preview(r: PreviewRequest, signal?: AbortSignal): Promise<PreviewResult> {
  const res = await fetch("/api/v1/process/preview", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(r),
    signal,
  });
  if (!res.ok) {
    const text = await res.text();
    let msg = text.trim() || `${res.status} ${res.statusText}`;
    try {
      msg = (JSON.parse(text) as { error?: string }).error ?? msg;
    } catch {
      /* plain text */
    }
    throw new ApiError(res.status, msg);
  }
  const blob = await res.blob();
  const ms = res.headers.get("x-render-ms");
  return { url: URL.createObjectURL(blob), ms: ms ? Number(ms) : null };
}

export const processApi = {
  ops: () => request<OpInfo[]>("GET", "/process/ops"),
  preview,
  render: (recipe: Recipe, inputs: Record<string, string>, output: string) =>
    request<JobInfo>("POST", "/process/render", { recipe, inputs, output }),
};
