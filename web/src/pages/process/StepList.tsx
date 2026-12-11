import { useState } from "react";
import { isMaskOp, opLabel } from "./paramHints";
import { ParamEditor } from "./ParamEditor";
import { maskInputCount, type Step } from "./pipeline";
import type { OpInfo, Params } from "./types";

function groupOps(ops: OpInfo[]): [string, OpInfo[]][] {
  const groups = new Map<string, OpInfo[]>();
  for (const o of ops) {
    const g = o.name.includes(".") ? o.name.split(".")[0] : "tone";
    groups.set(g, [...(groups.get(g) ?? []), o]);
  }
  return [...groups.entries()];
}

/** The ordered pipeline: select, enable, reorder, delete, add steps and edit the selected one. */
export function StepList({
  steps,
  ops,
  selected,
  onSelect,
  onChange,
  included,
}: {
  steps: Step[];
  ops: OpInfo[];
  selected?: string;
  onSelect: (id: string) => void;
  onChange: (steps: Step[], select?: string) => void;
  included: Set<string>;
}) {
  const [adding, setAdding] = useState(ops[0]?.name ?? "");
  const opInfo = (name: string) => ops.find((o) => o.name === name);
  const defaults = (op: string): Params => opInfo(op)?.params_schema_example ?? {};

  const update = (id: string, patch: Partial<Step>) => onChange(steps.map((s) => (s.id === id ? { ...s, ...patch } : s)));
  const move = (i: number, d: number) => {
    const j = i + d;
    if (j < 0 || j >= steps.length) return;
    const next = [...steps];
    [next[i], next[j]] = [next[j], next[i]];
    onChange(next);
  };
  const remove = (id: string) => {
    const next = steps
      .filter((s) => s.id !== id)
      .map((s) => ({
        ...s,
        mask: s.mask === id ? undefined : s.mask,
        maskInputs: s.maskInputs?.filter((m) => m !== id),
      }));
    onChange(next, next[0]?.id);
  };
  const add = () => {
    const op = opInfo(adding);
    if (!op) return;
    let i = steps.length + 1;
    while (steps.some((s) => s.id === `n${i}`)) i++;
    const step: Step = { id: `n${i}`, op: op.name, params: structuredClone(op.params_schema_example), enabled: true };
    const at = selected ? steps.findIndex((s) => s.id === selected) + 1 : steps.length;
    const next = [...steps];
    next.splice(at || steps.length, 0, step);
    onChange(next, step.id);
  };

  return (
    <div className="steps">
      <ol className="step-list">
        {steps.map((s, i) => {
          const earlierMasks = steps.slice(0, i).filter((m) => isMaskOp(m.op) && m.enabled);
          const mi = maskInputCount(s.op);
          const active = s.id === selected;
          return (
            <li key={s.id} className={`step ${active ? "active" : ""} ${s.enabled ? "" : "disabled"}`}>
              <div className="step-head">
                <input
                  type="checkbox"
                  checked={s.enabled}
                  onChange={(e) => update(s.id, { enabled: e.target.checked })}
                  aria-label={`Enable step ${i + 1} ${opLabel(s.op)}`}
                />
                <button className="step-name" onClick={() => onSelect(s.id)} aria-expanded={active}>
                  <span className="muted small">{i + 1}.</span> {opLabel(s.op)}
                  {isMaskOp(s.op) && <span className="pill small-pill">mask</span>}
                  {s.mask && <span className="pill small-pill">masked</span>}
                  {s.enabled && !included.has(s.id) && <span className="pill warn small-pill">skipped</span>}
                </button>
                <button className="ghost icon" onClick={() => move(i, -1)} disabled={i === 0} aria-label="Move up">
                  ▲
                </button>
                <button
                  className="ghost icon"
                  onClick={() => move(i, 1)}
                  disabled={i === steps.length - 1}
                  aria-label="Move down"
                >
                  ▼
                </button>
                <button className="ghost icon" onClick={() => remove(s.id)} aria-label={`Delete step ${i + 1}`}>
                  ✕
                </button>
              </div>
              {active && (
                <div className="step-body">
                  <p className="small muted">{opInfo(s.op)?.description ?? s.op}</p>
                  {mi > 0 &&
                    Array.from({ length: mi }, (_, k) => (
                      <label key={k}>
                        Mask input {mi > 1 ? k + 1 : ""}
                        <select
                          value={s.maskInputs?.[k] ?? ""}
                          onChange={(e) => {
                            const m = [...(s.maskInputs ?? [])];
                            m[k] = e.target.value;
                            update(s.id, { maskInputs: m.filter(Boolean) });
                          }}
                        >
                          <option value="">Latest earlier mask</option>
                          {earlierMasks.map((m) => (
                            <option key={m.id} value={m.id}>
                              {m.id} · {opLabel(m.op)}
                            </option>
                          ))}
                        </select>
                      </label>
                    ))}
                  {!isMaskOp(s.op) && (
                    <label>
                      Apply through mask
                      <select value={s.mask ?? ""} onChange={(e) => update(s.id, { mask: e.target.value || undefined })}>
                        <option value="">No mask (whole image)</option>
                        {earlierMasks.map((m) => (
                          <option key={m.id} value={m.id}>
                            {m.id} · {opLabel(m.op)}
                          </option>
                        ))}
                      </select>
                    </label>
                  )}
                  {!isMaskOp(s.op) && earlierMasks.length === 0 && (
                    <p className="small muted">Add a mask.* step above this one to restrict it to part of the image.</p>
                  )}
                  <ParamEditor
                    stepId={s.id}
                    op={s.op}
                    params={s.params}
                    defaults={defaults(s.op)}
                    onChange={(p) => update(s.id, { params: p })}
                  />
                  <button className="ghost small-btn" onClick={() => update(s.id, { params: structuredClone(defaults(s.op)) })}>
                    Reset parameters
                  </button>
                </div>
              )}
            </li>
          );
        })}
      </ol>
      {steps.length === 0 && <p className="small muted">No steps yet: pick a preset or add operations below.</p>}
      <div className="row add-step">
        <label className="grow">
          Add operation{selected ? " after the selected step" : ""}
          <select value={adding} onChange={(e) => setAdding(e.target.value)}>
            {groupOps(ops).map(([g, list]) => (
              <optgroup key={g} label={g}>
                {list.map((o) => (
                  <option key={o.name} value={o.name} title={o.description}>
                    {opLabel(o.name)} — {o.description}
                  </option>
                ))}
              </optgroup>
            ))}
          </select>
        </label>
        <button onClick={add} disabled={!adding}>
          + Add
        </button>
      </div>
    </div>
  );
}
