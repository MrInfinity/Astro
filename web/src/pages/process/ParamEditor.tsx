import { useEffect, useState } from "react";
import { hintFor, PARAM_HINTS, prettyLabel, type NumberHint } from "./paramHints";
import type { Json, Params } from "./types";

/** Slider position ↔ value for log-scaled hints. */
function toSlider(h: NumberHint, v: number): number {
  return h.log ? Math.log10(Math.max(v, h.min)) : v;
}
function fromSlider(h: NumberHint, s: number): number {
  const v = h.log ? 10 ** s : s;
  return h.integer ? Math.round(v) : Number(v.toPrecision(6));
}

function NumberParam({
  id,
  label,
  hint,
  value,
  fallback,
  onChange,
}: {
  id: string;
  label: string;
  hint: NumberHint;
  value: number | null;
  fallback: number | null;
  onChange: (v: number | null) => void;
}) {
  const nullable = fallback === null;
  const auto = value === null;
  const v = value ?? hint.manual ?? hint.min;
  return (
    <div className="param">
      <div className="param-head">
        <label htmlFor={id}>{label}</label>
        {nullable && (
          <label className="check small">
            <input type="checkbox" checked={auto} onChange={(e) => onChange(e.target.checked ? null : v)} />
            auto
          </label>
        )}
      </div>
      {!auto && (
        <div className="param-num">
          <input
            type="range"
            aria-label={`${label} slider`}
            min={toSlider(hint, hint.min)}
            max={toSlider(hint, hint.max)}
            step={hint.log ? 0.01 : hint.step}
            value={toSlider(hint, Math.min(hint.max, Math.max(hint.min, v)))}
            onChange={(e) => onChange(fromSlider(hint, Number(e.target.value)))}
          />
          <input
            id={id}
            type="number"
            inputMode="decimal"
            step={hint.step}
            value={Number.isFinite(v) ? v : ""}
            onChange={(e) => {
              const x = e.target.valueAsNumber;
              if (Number.isFinite(x)) onChange(hint.integer ? Math.round(x) : x);
            }}
          />
        </div>
      )}
    </div>
  );
}

/** Comma-separated numbers, committed when they parse. */
function ListParam({ id, label, value, onChange }: { id: string; label: string; value: Json; onChange: (v: Json) => void }) {
  const fmt = (v: Json) => (Array.isArray(v) ? v.join(", ") : "");
  const [text, setText] = useState(fmt(value));
  useEffect(() => setText(fmt(value)), [value]);
  const parsed = text
    .split(/[\s,;]+/)
    .filter(Boolean)
    .map(Number);
  const ok = parsed.length > 0 && parsed.every(Number.isFinite);
  return (
    <div className="param">
      <label htmlFor={id}>{label}</label>
      <input
        id={id}
        value={text}
        aria-invalid={!ok}
        onChange={(e) => setText(e.target.value)}
        onBlur={() => ok && onChange(parsed)}
        onKeyDown={(e) => e.key === "Enter" && ok && onChange(parsed)}
      />
    </div>
  );
}

/** Free JSON for nested values (arrays of points, sample lists). */
function JsonParam({ id, label, value, onChange }: { id: string; label: string; value: Json; onChange: (v: Json) => void }) {
  const [text, setText] = useState(JSON.stringify(value));
  const [err, setErr] = useState(false);
  useEffect(() => {
    setText(JSON.stringify(value));
    setErr(false);
  }, [value]);
  const commit = () => {
    try {
      onChange(JSON.parse(text) as Json);
      setErr(false);
    } catch {
      setErr(true);
    }
  };
  return (
    <div className="param">
      <label htmlFor={id}>{label}</label>
      <input
        id={id}
        className="mono"
        value={text}
        aria-invalid={err}
        spellCheck={false}
        onChange={(e) => setText(e.target.value)}
        onBlur={commit}
        onKeyDown={(e) => e.key === "Enter" && commit()}
      />
    </div>
  );
}

/** Editors generated from the op's default parameter object. */
export function ParamEditor({
  stepId,
  op,
  params,
  defaults,
  onChange,
}: {
  stepId: string;
  op: string;
  params: Params;
  defaults: Params;
  onChange: (p: Params) => void;
}) {
  // Curated order (the hint table) first; the server returns keys alphabetically.
  const order = Object.keys(PARAM_HINTS[op] ?? {});
  const rank = (k: string) => (order.includes(k) ? order.indexOf(k) : order.length);
  const keys = Object.keys(defaults).sort((a, b) => rank(a) - rank(b));
  if (keys.length === 0) return <p className="small muted">No parameters.</p>;
  const set = (k: string, v: Json) => onChange({ ...params, [k]: v });

  const unknown = Object.keys(params).filter((k) => !(k in defaults));
  const drop = (k: string) => {
    const next = { ...params };
    delete next[k];
    onChange(next);
  };

  return (
    <div className="params">
      {unknown.map((k) => (
        <div key={k} className="row small warn-text">
          Unknown parameter <code>{k}</code> (the server will reject it)
          <button className="ghost small-btn" onClick={() => drop(k)}>
            Remove
          </button>
        </div>
      ))}
      {keys.map((k) => {
        const def = defaults[k];
        const value = k in params ? params[k] : def;
        const h = hintFor(op, k, def);
        const id = `p-${stepId}-${k}`;
        const label = h.label ?? prettyLabel(k);
        let editor;
        switch (h.kind) {
          case "number":
            editor = (
              <NumberParam
                id={id}
                label={label}
                hint={h}
                value={typeof value === "number" ? value : null}
                fallback={typeof def === "number" ? def : null}
                onChange={(v) => set(k, v)}
              />
            );
            break;
          case "bool":
            editor = (
              <label className="check param">
                <input type="checkbox" checked={value === true} onChange={(e) => set(k, e.target.checked)} />
                {label}
              </label>
            );
            break;
          case "choice":
            editor = (
              <div className="param">
                <label htmlFor={id}>{label}</label>
                <select id={id} value={String(value)} onChange={(e) => set(k, e.target.value)}>
                  {h.options.map((o) => (
                    <option key={o} value={o}>
                      {o.replace(/_/g, " ")}
                    </option>
                  ))}
                </select>
              </div>
            );
            break;
          case "text":
            editor = (
              <div className="param">
                <label htmlFor={id}>{label}</label>
                <input id={id} value={String(value ?? "")} onChange={(e) => set(k, e.target.value)} />
              </div>
            );
            break;
          case "list":
            editor = <ListParam id={id} label={label} value={value} onChange={(v) => set(k, v)} />;
            break;
          default:
            editor = <JsonParam id={id} label={label} value={value} onChange={(v) => set(k, v)} />;
        }
        return (
          <div key={k} className="param-wrap" title={h.help}>
            {editor}
            {h.help && <div className="param-help small muted">{h.help}</div>}
          </div>
        );
      })}
    </div>
  );
}
