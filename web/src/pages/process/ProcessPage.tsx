import { useEffect, useMemo, useRef, useState } from "react";
import { errorText, libraryApi, type LibraryStack } from "../../api";
import { Empty, Loading } from "../../components";
import { basename, dateTime } from "../../format";
import { isMaskOp, opLabel } from "./paramHints";
import { buildRecipe, INPUT, newId, PRESETS, presetSteps, stepsFromRecipe, type SavedPipeline, type Step } from "./pipeline";
import { StarsView } from "./StarsView";
import { PreviewView } from "./PreviewView";
import { RenderPanel } from "./RenderPanel";
import { StepList } from "./StepList";
import { processApi, type OpInfo, type Params, type Recipe } from "./types";

const INPUT_KEY = "process.input";
const stepsKey = (path: string) => `process.steps:${path}`;
const DEBOUNCE_MS = 300;

function loadSteps(path: string): Step[] | undefined {
  try {
    const v = JSON.parse(localStorage.getItem(stepsKey(path)) ?? "null") as SavedPipeline | null;
    return v?.steps;
  } catch {
    return undefined;
  }
}

type StretchMode = "auto" | "on" | "off";

export function ProcessPage({ onError }: { onError: (e?: string) => void }) {
  const [ops, setOps] = useState<OpInfo[]>();
  const [opsError, setOpsError] = useState<string>();
  const [stacks, setStacks] = useState<LibraryStack[]>([]);
  const [input, setInput] = useState(() => localStorage.getItem(INPUT_KEY) ?? "");
  const [inputDraft, setInputDraft] = useState(input);
  const [steps, setSteps] = useState<Step[]>(() => (input && loadSteps(input)) || []);
  const [selected, setSelected] = useState<string | undefined>(steps[steps.length - 1]?.id);
  const [view, setView] = useState<"after" | "before" | "final">("after");
  const [stretch, setStretch] = useState<StretchMode>("auto");
  const [maxDim, setMaxDim] = useState(1200);
  const [preview, setPreview] = useState<{ url?: string; ms?: number | null; loading: boolean; error?: string }>({
    loading: false,
  });
  const [io, setIo] = useState<"export" | "import">();

  useEffect(() => {
    processApi.ops().then(setOps, (e) => setOpsError(errorText(e)));
    libraryApi.stacks().then(
      (s) => setStacks([...s].sort((a, b) => b.created_utc.localeCompare(a.created_utc))),
      () => undefined,
    );
  }, []);

  const defaults = (op: string): Params => ops?.find((o) => o.name === op)?.params_schema_example ?? {};

  // Switching input loads the recipe saved for it (if any) and keeps the current one otherwise.
  const chooseInput = (path: string) => {
    const p = path.trim();
    setInput(p);
    setInputDraft(p);
    localStorage.setItem(INPUT_KEY, p);
    const saved = p ? loadSteps(p) : undefined;
    if (saved) {
      setSteps(saved);
      setSelected(saved[saved.length - 1]?.id);
    }
  };

  useEffect(() => {
    if (input) localStorage.setItem(stepsKey(input), JSON.stringify({ schema: "astro-app/process-steps@1", steps }));
  }, [steps, input]);

  const built = useMemo(() => buildRecipe(steps, input), [steps, input]);
  const sel = steps.find((s) => s.id === selected);
  const selIncluded = sel && built.included.has(sel.id);

  // What to show: the selected step's output, its input, or the final output.
  let node = built.recipe.output;
  if (view !== "final" && sel && selIncluded) node = view === "after" ? sel.id : built.inputOf[sel.id];
  const viewedStep = steps.find((s) => s.id === node);
  const showingMask = viewedStep ? isMaskOp(viewedStep.op) : false;
  const stretched = node === INPUT ? false : (built.stretchedAt[node] ?? false);
  const screenStretch = stretch === "auto" ? !stretched && !showingMask : stretch === "on";

  // Debounced preview; aborts stale requests and frees old object URLs.
  const reqKey = JSON.stringify({ r: built.recipe, node, screenStretch, maxDim });
  const urlRef = useRef<string>(undefined);
  useEffect(() => {
    if (!input) return;
    const ctrl = new AbortController();
    const t = window.setTimeout(async () => {
      setPreview((p) => ({ ...p, loading: true, error: undefined }));
      try {
        const res = await processApi.preview(
          { recipe: built.recipe, inputs: built.recipe.inputs, node, screen_stretch: screenStretch, max_dim: maxDim },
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
  }, [reqKey, input]);
  useEffect(() => () => void (urlRef.current && URL.revokeObjectURL(urlRef.current)), []);

  const applyPreset = (name: string) => {
    const p = PRESETS.find((x) => x.name === name);
    if (!p || !ops) return;
    if (steps.length && !confirm(`Replace the current ${steps.length} steps with “${p.name}”?`)) return;
    const s = presetSteps(p, defaults);
    setSteps(s);
    setSelected(s[s.length - 1]?.id);
  };

  if (opsError)
    return (
      <main className="single">
        <section className="card wide">
          <h2>Process</h2>
          <Empty title="Processing is not available">{opsError}</Empty>
        </section>
      </main>
    );
  if (!ops) return <Loading what="Loading operations" />;

  const caption = [
    node === INPUT ? "Input" : viewedStep ? `${viewedStep.id} · ${opLabel(viewedStep.op)}` : node,
    screenStretch ? "screen-stretched" : "as is",
    preview.ms != null ? `${preview.ms} ms` : "",
  ]
    .filter(Boolean)
    .join(" · ");

  return (
    <main className="process">
      <section className="card process-input">
        <h2>Input</h2>
        {stacks.length > 0 && (
          <label>
            Library stack
            <select value={stacks.some((s) => s.path === input) ? input : ""} onChange={(e) => e.target.value && chooseInput(e.target.value)}>
              <option value="">Choose a stack…</option>
              {stacks.map((s) => (
                <option key={s.id} value={s.path}>
                  {s.target_slug} · {dateTime(s.created_utc)} · {s.n_frames} frames
                </option>
              ))}
            </select>
          </label>
        )}
        <form
          className="row"
          onSubmit={(e) => {
            e.preventDefault();
            chooseInput(inputDraft);
          }}
        >
          <label className="grow">
            Or a file path (on the astrod machine)
            <input
              value={inputDraft}
              onChange={(e) => setInputDraft(e.target.value)}
              placeholder="D:\Astro\M42\stack.xisf"
              spellCheck={false}
            />
          </label>
          <button type="submit" disabled={inputDraft.trim() === input}>
            Use
          </button>
        </form>
        {!input && (
          <p className="small muted">
            Pick a stacked image (XISF/FITS). Linear data is screen-stretched for preview until a stretch step.
          </p>
        )}
        {input && <p className="small muted">Editing {basename(input)} — the recipe is saved for this file in this browser.</p>}
      </section>

      <section className="card process-steps">
        <div className="card-head">
          <h2>Steps</h2>
          <span className="spacer" />
          <label className="inline small">
            Preset
            <select value="" onChange={(e) => applyPreset(e.target.value)}>
              <option value="">Start from…</option>
              {PRESETS.map((p) => (
                <option key={p.name} value={p.name} title={p.description}>
                  {p.name}
                </option>
              ))}
            </select>
          </label>
        </div>
        <StepList
          steps={steps}
          ops={ops}
          selected={selected}
          onSelect={(id) => setSelected((s) => (s === id ? undefined : id))}
          onChange={(s, select) => {
            setSteps(s);
            if (select !== undefined) setSelected(select);
          }}
          included={built.included}
        />
        {built.problems.length > 0 && (
          <ul className="small warn-text problems">
            {built.problems.map((p) => (
              <li key={p}>{p}</li>
            ))}
          </ul>
        )}
        <div className="row">
          <button className="ghost small-btn" onClick={() => setIo(io === "export" ? undefined : "export")}>
            Export JSON
          </button>
          <button className="ghost small-btn" onClick={() => setIo(io === "import" ? undefined : "import")}>
            Import JSON
          </button>
        </div>
        {io === "export" && <ExportBox recipe={built.recipe} />}
        {io === "import" && (
          <ImportBox
            onImport={(s) => {
              setSteps(s);
              setSelected(s[s.length - 1]?.id);
              setIo(undefined);
            }}
            onError={onError}
          />
        )}
      </section>

      <section className="card wide process-preview">
        <div className="row preview-options">
          <div className="segmented" role="group" aria-label="What to show">
            {(
              [
                ["before", "Before step"],
                ["after", "Selected step"],
                ["final", "Final"],
              ] as const
            ).map(([k, l]) => (
              <button
                key={k}
                className={view === k ? "active" : ""}
                aria-pressed={view === k}
                onClick={() => setView(k)}
                disabled={k !== "final" && !selIncluded}
              >
                {l}
              </button>
            ))}
          </div>
          <label className="inline small">
            Screen stretch
            <select value={stretch} onChange={(e) => setStretch(e.target.value as StretchMode)}>
              <option value="auto">Auto (until a stretch)</option>
              <option value="on">On</option>
              <option value="off">Off</option>
            </select>
          </label>
          <label className="inline small">
            Size
            <select value={maxDim} onChange={(e) => setMaxDim(Number(e.target.value))}>
              <option value={800}>800 px</option>
              <option value={1200}>1200 px</option>
              <option value={2000}>2000 px</option>
            </select>
          </label>
        </div>
        {!input ? (
          <Empty title="No input">Choose a stack above.</Empty>
        ) : (
          sel && selIncluded && view === "after" && sel.op.startsWith("stars.remove") ? (
            <StarsView
              recipe={built.recipe}
              removeId={sel.id}
              removeParams={sel.params}
              screenStretch={screenStretch}
              maxDim={maxDim}
              onAddRecombine={(params) => {
                const id = newId(steps);
                const i = steps.findIndex((x) => x.id === sel.id);
                const next = [...steps];
                next.splice(i + 1, 0, { id, op: "stars.recombine@1", params, enabled: true });
                setSteps(next);
                setSelected(id);
              }}
            />
          ) : (
            <PreviewView url={preview.url} loading={preview.loading} error={preview.error} caption={caption} />
          )
        )}
      </section>

      <section className="card wide">
        <h2>Render</h2>
        {input ? (
          <RenderPanel recipe={built.recipe} input={input} disabled={built.recipe.nodes.length === 0} />
        ) : (
          <p className="small muted">Choose an input first.</p>
        )}
      </section>
    </main>
  );
}

function ExportBox({ recipe }: { recipe: Recipe }) {
  const text = JSON.stringify(recipe, null, 2);
  const download = () => {
    const url = URL.createObjectURL(new Blob([text], { type: "application/json" }));
    const a = document.createElement("a");
    a.href = url;
    a.download = "recipe.json";
    a.click();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  };
  return (
    <div className="io-box">
      <textarea readOnly rows={10} value={text} aria-label="Recipe JSON" onFocus={(e) => e.currentTarget.select()} />
      <div className="row">
        <button className="small-btn" onClick={() => void navigator.clipboard?.writeText(text)}>
          Copy
        </button>
        <button className="small-btn" onClick={download}>
          Download recipe.json
        </button>
      </div>
      <p className="small muted">Disabled steps are not part of the exported recipe.</p>
    </div>
  );
}

function ImportBox({ onImport, onError }: { onImport: (s: Step[]) => void; onError: (e?: string) => void }) {
  const [text, setText] = useState("");
  const [err, setErr] = useState<string>();
  const parse = (t: string) => {
    try {
      const v = JSON.parse(t) as Partial<Recipe & SavedPipeline>;
      if (Array.isArray(v.steps)) return onImport(v.steps);
      if (Array.isArray(v.nodes)) return onImport(stepsFromRecipe(v as Recipe));
      setErr("Expected a recipe (with \"nodes\") or saved steps.");
    } catch (e) {
      setErr(errorText(e));
    }
  };
  return (
    <div className="io-box">
      <textarea rows={8} value={text} onChange={(e) => setText(e.target.value)} placeholder="Paste recipe JSON" aria-label="Recipe JSON to import" />
      <div className="row">
        <button className="small-btn" onClick={() => parse(text)} disabled={!text.trim()}>
          Import
        </button>
        <label className="small-btn file-btn">
          Open file…
          <input
            type="file"
            accept=".json,application/json"
            onChange={async (e) => {
              const f = e.target.files?.[0];
              if (!f) return;
              try {
                parse(await f.text());
              } catch (x) {
                onError(errorText(x));
              }
            }}
          />
        </label>
      </div>
      {err && <p className="small bad-text">{err}</p>}
    </div>
  );
}
