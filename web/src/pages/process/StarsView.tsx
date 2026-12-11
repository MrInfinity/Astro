// Starless / stars / recombined viewer for a `stars.remove` step, with a live recombination
// preview (mode, intensity, size). Mount it in ProcessPage when the selected step is a
// stars.remove step; `onAddRecombine` lets the user turn the preview settings into a step.
import { useEffect, useRef, useState } from "react";
import { errorText } from "../../api";
import { PreviewView } from "./PreviewView";
import { processApi, type Params, type Recipe } from "./types";

type Show = "starless" | "stars" | "recombined";
type Mode = "add" | "screen";

const PREVIEW_NODE = "__stars_preview";
const DEBOUNCE_MS = 300;

/** The recipe plus a temporary recombination node reading `removeId` and its star layer. */
export function recombinePreviewRecipe(recipe: Recipe, removeId: string, params: Params): Recipe {
  return {
    ...recipe,
    nodes: [
      ...recipe.nodes,
      { id: PREVIEW_NODE, op: "stars.recombine@1", in: [removeId, `${removeId}:stars`], params },
    ],
    output: PREVIEW_NODE,
  };
}

export function StarsView({
  recipe,
  removeId,
  removeParams,
  screenStretch,
  maxDim,
  onAddRecombine,
}: {
  /** Recipe that contains the stars.remove node `removeId`. */
  recipe: Recipe;
  removeId: string;
  removeParams: Params;
  screenStretch: boolean;
  maxDim: number;
  onAddRecombine?: (params: Params) => void;
}) {
  const [show, setShow] = useState<Show>("starless");
  const [mode, setMode] = useState<Mode>(removeParams.stars_mode === "screen" ? "screen" : "add");
  const [amount, setAmount] = useState(1);
  const [size, setSize] = useState(1);
  const [preview, setPreview] = useState<{ url?: string; ms?: number | null; loading: boolean; error?: string }>({
    loading: false,
  });
  const urlRef = useRef<string>(undefined);

  const params: Params = { mode, amount, size, radius: 8 };
  const r = show === "recombined" ? recombinePreviewRecipe(recipe, removeId, params) : recipe;
  const node = show === "starless" ? removeId : show === "stars" ? `${removeId}:stars` : PREVIEW_NODE;
  const reqKey = JSON.stringify({ r, node, screenStretch, maxDim });

  useEffect(() => {
    const ctrl = new AbortController();
    const t = window.setTimeout(async () => {
      setPreview((p) => ({ ...p, loading: true, error: undefined }));
      try {
        const res = await processApi.preview(
          { recipe: r, inputs: r.inputs, node, screen_stretch: screenStretch, max_dim: maxDim },
          ctrl.signal,
        );
        if (urlRef.current) URL.revokeObjectURL(urlRef.current);
        urlRef.current = res.url;
        setPreview({ url: res.url, ms: res.ms, loading: false });
      } catch (e) {
        if (ctrl.signal.aborted) return;
        setPreview((p) => ({ ...p, loading: false, error: errorText(e) }));
      }
    }, DEBOUNCE_MS);
    return () => {
      ctrl.abort();
      window.clearTimeout(t);
    };
    // reqKey captures recipe, node and options
  }, [reqKey]);
  useEffect(() => () => void (urlRef.current && URL.revokeObjectURL(urlRef.current)), []);

  const caption = [
    `${removeId} · ${show}`,
    show === "recombined" ? `${mode}, intensity ${amount.toFixed(2)}, size ${size.toFixed(2)}` : "",
    preview.ms != null ? `${preview.ms} ms` : "",
  ]
    .filter(Boolean)
    .join(" · ");

  return (
    <div className="stars-view">
      <div className="row preview-options">
        <div className="segmented" role="group" aria-label="Star layer to show">
          {(
            [
              ["starless", "Starless"],
              ["stars", "Stars"],
              ["recombined", "Recombined"],
            ] as const
          ).map(([k, l]) => (
            <button key={k} className={show === k ? "active" : ""} aria-pressed={show === k} onClick={() => setShow(k)}>
              {l}
            </button>
          ))}
        </div>
        {show === "recombined" && (
          <>
            <label className="inline small">
              Mode
              <select value={mode} onChange={(e) => setMode(e.target.value as Mode)}>
                <option value="add">add (linear)</option>
                <option value="screen">screen (stretched)</option>
              </select>
            </label>
            <label className="inline small">
              Intensity
              <input
                type="range"
                min={0}
                max={2}
                step={0.01}
                value={amount}
                onChange={(e) => setAmount(Number(e.target.value))}
                aria-label="Star intensity"
              />
              {amount.toFixed(2)}
            </label>
            <label className="inline small">
              Size
              <input
                type="range"
                min={0.2}
                max={1}
                step={0.01}
                value={size}
                onChange={(e) => setSize(Number(e.target.value))}
                aria-label="Star size"
              />
              {size.toFixed(2)}
            </label>
            {onAddRecombine && (
              <button className="small-btn" onClick={() => onAddRecombine(params)}>
                Add as step
              </button>
            )}
          </>
        )}
      </div>
      {mode !== (removeParams.stars_mode ?? "add") && show === "recombined" && (
        <p className="small warn-text">
          The star layer was made in “{String(removeParams.stars_mode ?? "add")}” mode; recombining in another mode
          won’t reproduce the original.
        </p>
      )}
      <PreviewView url={preview.url} loading={preview.loading} error={preview.error} caption={caption} />
    </div>
  );
}
