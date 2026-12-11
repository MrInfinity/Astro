import { useEffect, useState } from "react";
import { ApiError, errorText } from "../../api";
import { duration } from "../../format";
import { loadCurrentSiteName, loadSites, type SavedSite } from "../../sites";
import { formatDec, formatRa, parseCoordinates } from "../plan/coords";
import { DEFAULT_FORM, estimate, formProblems, fromSequence, toSequence, type SequenceForm } from "./builder";
import { CalibFields, NumField, RejectFields } from "./EditorFields";
import { sequenceApi, type Sequence } from "./types";

const FORM_KEY = "capture.form";
const SAVED_KEY = "capture.sequences";

function loadForm(): SequenceForm {
  try {
    const v = JSON.parse(localStorage.getItem(FORM_KEY) ?? "null") as Partial<SequenceForm> | null;
    return v ? { ...DEFAULT_FORM, ...v } : DEFAULT_FORM;
  } catch {
    return DEFAULT_FORM;
  }
}

function loadSaved(): Record<string, Sequence> {
  try {
    const v = JSON.parse(localStorage.getItem(SAVED_KEY) ?? "{}") as Record<string, Sequence>;
    return v && typeof v === "object" ? v : {};
  } catch {
    return {};
  }
}

export function currentSite(): SavedSite | undefined {
  const sites = loadSites();
  const name = loadCurrentSiteName();
  return sites.find((s) => s.name === name) ?? sites[0];
}

/** Split the server's "invalid sequence: a; b; c" message into lines. */
function splitErrors(msg: string): string[] {
  const m = /^invalid sequence(?: JSON)?: (.*)$/s.exec(msg);
  return m ? m[1].split("; ") : [msg];
}

/**
 * Form-based builder for the common case (one target, optional calibration), plus a JSON view
 * for anything else. Sequences can be saved by name in this browser.
 */
export function SequenceEditor({
  onStart,
  canStart,
  mountRaOnly,
}: {
  onStart: (s: Sequence, site?: SavedSite) => Promise<void>;
  canStart: boolean;
  mountRaOnly?: boolean;
}) {
  const [form, setForm] = useState<SequenceForm>(loadForm);
  const [mode, setMode] = useState<"form" | "json">("form");
  const [json, setJson] = useState("");
  const [jsonNote, setJsonNote] = useState<string>();
  const [saved, setSaved] = useState(loadSaved);
  const [startErrors, setStartErrors] = useState<string[]>([]);
  const [starting, setStarting] = useState(false);
  const site = currentSite();

  useEffect(() => localStorage.setItem(FORM_KEY, JSON.stringify(form)), [form]);
  const set = <K extends keyof SequenceForm>(k: K, v: SequenceForm[K]) => setForm((f) => ({ ...f, [k]: v }));

  const problems = formProblems(form);
  const pos = parseCoordinates(form.coords);
  const est = estimate(form);

  let parsedJson: Sequence | undefined;
  let jsonError: string | undefined;
  if (mode === "json") {
    try {
      parsedJson = JSON.parse(json) as Sequence;
      if (typeof parsedJson !== "object" || parsedJson === null || !Array.isArray(parsedJson.blocks))
        jsonError = "Expected an object with \"name\" and a \"blocks\" array.";
    } catch (e) {
      jsonError = errorText(e);
    }
  }

  // Live server-side validation (debounced) of what Start would send.
  const draftKey = mode === "form" ? JSON.stringify(toSequence(form)) : jsonError ? "" : json;
  const [serverErrors, setServerErrors] = useState<string[]>();
  useEffect(() => {
    if (!draftKey) {
      setServerErrors(undefined);
      return;
    }
    let alive = true;
    const t = window.setTimeout(() => {
      sequenceApi.validate(JSON.parse(draftKey) as unknown).then(
        (r) => alive && setServerErrors(r.valid ? [] : r.errors),
        () => alive && setServerErrors(undefined), // older server without /validate: check on start
      );
    }, 500);
    return () => {
      alive = false;
      window.clearTimeout(t);
    };
  }, [draftKey]);

  const toJson = () => {
    if (mode === "json") return;
    setJson(JSON.stringify(toSequence(form), null, 2));
    setJsonNote(undefined);
    setMode("json");
  };
  const toForm = () => {
    if (mode === "form") return;
    if (!parsedJson || jsonError) return setJsonNote("Fix the JSON first.");
    const f = fromSequence(parsedJson);
    if (!f) return setJsonNote("This sequence uses blocks the form cannot show; keep editing it as JSON.");
    setForm(f);
    setMode("form");
  };
  const openSequence = (s: Sequence) => {
    const f = fromSequence(s);
    if (f) {
      setForm(f);
      setMode("form");
    } else {
      setJson(JSON.stringify(s, null, 2));
      setJsonNote("Opened as JSON: it uses blocks the form cannot show.");
      setMode("json");
    }
    setStartErrors([]);
  };

  const current = (): Sequence | undefined => (mode === "form" ? toSequence(form) : jsonError ? undefined : parsedJson);

  const save = () => {
    const s = current();
    if (!s) return;
    const name = prompt("Save sequence as", s.name)?.trim();
    if (!name) return;
    const next = { ...saved, [name]: s };
    setSaved(next);
    localStorage.setItem(SAVED_KEY, JSON.stringify(next));
  };
  const remove = (name: string) => {
    if (!confirm(`Delete saved sequence “${name}”?`)) return;
    const next = { ...saved };
    delete next[name];
    setSaved(next);
    localStorage.setItem(SAVED_KEY, JSON.stringify(next));
  };
  const loadExample = async () => {
    try {
      openSequence(await sequenceApi.example());
    } catch (e) {
      setStartErrors([`Example: ${errorText(e)}`]);
    }
  };

  const start = async () => {
    const s = current();
    if (!s) return;
    setStarting(true);
    setStartErrors([]);
    try {
      await onStart(s, site);
    } catch (e) {
      const errs = e instanceof ApiError ? (e.details as { errors?: unknown } | undefined)?.errors : undefined;
      setStartErrors(Array.isArray(errs) && errs.length ? errs.map(String) : splitErrors(errorText(e)));
    } finally {
      setStarting(false);
    }
  };

  const blocked = (mode === "form" ? problems.length > 0 : !!jsonError) || (serverErrors?.length ?? 0) > 0;

  return (
    <div className="seq-editor">
      <div className="row seq-tools">
        <div className="segmented" role="tablist" aria-label="Editor view">
          <button role="tab" aria-selected={mode === "form"} className={mode === "form" ? "active" : ""} onClick={toForm}>
            Form
          </button>
          <button role="tab" aria-selected={mode === "json"} className={mode === "json" ? "active" : ""} onClick={toJson}>
            JSON
          </button>
        </div>
        <label>
          Saved
          <select
            value=""
            onChange={(e) => {
              const s = saved[e.target.value];
              if (s) openSequence(s);
            }}
          >
            <option value="">Open…</option>
            {Object.keys(saved).map((n) => (
              <option key={n} value={n}>
                {n}
              </option>
            ))}
          </select>
        </label>
        <button className="ghost" onClick={save} disabled={!current()}>
          Save as…
        </button>
        <button className="ghost" onClick={loadExample}>
          Example
        </button>
        {Object.keys(saved).length > 0 && (
          <details className="saved-list">
            <summary className="small">Manage</summary>
            <ul>
              {Object.keys(saved).map((n) => (
                <li key={n}>
                  {n}{" "}
                  <button className="ghost small-btn" onClick={() => remove(n)} aria-label={`Delete ${n}`}>
                    Delete
                  </button>
                </li>
              ))}
            </ul>
          </details>
        )}
      </div>

      {mode === "form" ? (
        <>
          <div className="row">
            <label>
              Target
              <input value={form.target} onChange={(e) => set("target", e.target.value)} placeholder="M42" />
            </label>
            <label className="grow">
              RA Dec (J2000, optional)
              <input
                value={form.coords}
                onChange={(e) => set("coords", e.target.value)}
                placeholder="05h35m17s -05°23′28″"
                spellCheck={false}
                aria-invalid={form.coords.trim() !== "" && !pos}
              />
            </label>
          </div>
          {pos && (
            <p className="small muted">
              {formatRa(pos.ra_deg)} {formatDec(pos.dec_deg)} — written to the FITS headers and used for altitude
              conditions.
            </p>
          )}
          <div className="row">
            <NumField label="Exposure (s)" value={form.exposure_s} onChange={(v) => set("exposure_s", v)} min={0} />
            <NumField label="ISO" value={form.iso} onChange={(v) => set("iso", Math.round(v))} step={100} min={0} />
            <NumField label="Frames" value={form.count} onChange={(v) => set("count", v)} min={1} />
            <label>
              Sequence name
              <input value={form.name} onChange={(e) => set("name", e.target.value)} placeholder="target + date" />
            </label>
          </div>
          <label className="check">
            <input type="checkbox" checked={form.countRejected} onChange={(e) => set("countRejected", e.target.checked)} />
            Count rejected frames too (otherwise rejected frames are retaken)
          </label>

          <fieldset>
            <legend>Guiding and dithering</legend>
            <label className="check">
              <input type="checkbox" checked={form.guide} onChange={(e) => set("guide", e.target.checked)} />
              Start PHD2 guiding before the target, stop after
            </label>
            <label className="check">
              <input
                type="checkbox"
                checked={form.ditherEnabled}
                onChange={(e) => set("ditherEnabled", e.target.checked)}
              />
              Dither (ignored when not guiding)
            </label>
            {form.ditherEnabled && (
              <div className="row">
                <NumField label="Every N frames" value={form.ditherEvery} onChange={(v) => set("ditherEvery", v)} min={1} />
                <NumField
                  label="Amount (guide px)"
                  value={form.ditherAmount}
                  onChange={(v) => set("ditherAmount", v)}
                  step={0.5}
                  min={0}
                />
                <label>
                  Axes
                  <select value={form.raOnly} onChange={(e) => set("raOnly", e.target.value as SequenceForm["raOnly"])}>
                    <option value="auto">
                      From mount{mountRaOnly === undefined ? "" : mountRaOnly ? " (RA only)" : " (both)"}
                    </option>
                    <option value="ra">RA only</option>
                    <option value="both">RA + Dec</option>
                  </select>
                </label>
              </div>
            )}
          </fieldset>

          <fieldset>
            <legend>Wait before starting</legend>
            <div className="row">
              <label className="check">
                <input type="checkbox" checked={form.waitDark} onChange={(e) => set("waitDark", e.target.checked)} />
                Sun below
              </label>
              <NumField
                label="Sun altitude (°)"
                value={form.sunDeg}
                onChange={(v) => set("sunDeg", v)}
                disabled={!form.waitDark}
                min={-30}
                max={0}
              />
              <label className="check">
                <input
                  type="checkbox"
                  checked={form.waitAltitude}
                  onChange={(e) => set("waitAltitude", e.target.checked)}
                />
                Target above
              </label>
              <NumField
                label="Altitude (°)"
                value={form.altitudeDeg}
                onChange={(v) => set("altitudeDeg", v)}
                disabled={!form.waitAltitude}
                min={0}
                max={89}
              />
            </div>
            <p className="small muted">
              {site
                ? `Conditions use the site “${site.name}” (${site.lat_deg.toFixed(2)}°, ${site.lon_deg.toFixed(2)}° E) from the Plan page.`
                : "No site saved on the Plan page: the server's default site is used for sun/altitude conditions."}
            </p>
          </fieldset>

          <RejectFields value={form.reject} onChange={(r) => set("reject", r)} />

          <CalibFields label="Flats after the lights" value={form.flats} onChange={(c) => set("flats", c)} />
          <CalibFields
            label="Darks"
            value={form.darks}
            onChange={(c) => set("darks", { ...form.darks, ...c })}
            exposureNote={
              form.darks.matchLights ? (
                <span className="small muted calib-note">{form.exposure_s} s (same as lights)</span>
              ) : undefined
            }
          >
            <label className="check">
              <input
                type="checkbox"
                checked={form.darks.matchLights}
                onChange={(e) => set("darks", { ...form.darks, matchLights: e.target.checked })}
              />
              Match light exposure
            </label>
          </CalibFields>
          <CalibFields label="Bias" value={form.bias} onChange={(c) => set("bias", c)} />

          <p className="small muted">
            {form.count} × {form.exposure_s} s = {duration(est.lightS)} of light; about {duration(est.totalS)} in total
            with overheads and calibration (excluding waits).
          </p>
          {problems.length > 0 && (
            <ul className="problems small warn-text">
              {problems.map((p) => (
                <li key={p}>{p}</li>
              ))}
            </ul>
          )}
        </>
      ) : (
        <>
          <label>
            Sequence JSON (<code>astro-app/sequence@1</code>)
            <textarea
              rows={18}
              value={json}
              onChange={(e) => {
                setJson(e.target.value);
                setJsonNote(undefined);
              }}
              spellCheck={false}
              aria-invalid={!!jsonError}
            />
          </label>
          {jsonError && <p className="small bad-text">JSON: {jsonError}</p>}
          {jsonNote && <p className="small warn-text">{jsonNote}</p>}
          <p className="small muted">
            Block types: target, calibration, wait, expose, guide_start, guide_stop, dither, prompt. The server checks
            it as you type.
          </p>
        </>
      )}

      {startErrors.length === 0 && serverErrors && serverErrors.length > 0 && (
        <div className="start-errors" role="status" aria-live="polite">
          <strong className="small">Server check:</strong>
          <ul className="small warn-text">
            {serverErrors.map((e, i) => (
              <li key={i}>{e}</li>
            ))}
          </ul>
        </div>
      )}
      {serverErrors?.length === 0 && startErrors.length === 0 && (
        <p className="small ok-text">Server check: sequence is valid.</p>
      )}
      {startErrors.length > 0 && (
        <div className="start-errors" role="alert">
          <strong className="small">The server refused the sequence:</strong>
          <ul className="small bad-text">
            {startErrors.map((e, i) => (
              <li key={i}>{e}</li>
            ))}
          </ul>
        </div>
      )}
      <div className="row">
        <button className="primary" onClick={start} disabled={!canStart || blocked || starting}>
          {starting ? "Starting…" : "Start sequence"}
        </button>
        {!canStart && <span className="small muted">A sequence is running — stop it to start another.</span>}
      </div>
    </div>
  );
}
