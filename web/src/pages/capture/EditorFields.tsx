import type { ReactNode } from "react";
import type { CalibForm } from "./builder";
import type { RejectRules } from "./types";

/** Number input that keeps empty/invalid text out of the model. */
export function NumField({
  label,
  value,
  onChange,
  step = 1,
  min,
  max,
  title,
  disabled,
}: {
  label: ReactNode;
  value: number;
  onChange: (v: number) => void;
  step?: number;
  min?: number;
  max?: number;
  title?: string;
  disabled?: boolean;
}) {
  return (
    <label title={title}>
      {label}
      <input
        type="number"
        inputMode="decimal"
        step={step}
        min={min}
        max={max}
        disabled={disabled}
        value={Number.isFinite(value) ? value : ""}
        onChange={(e) => onChange(e.target.valueAsNumber)}
      />
    </label>
  );
}

/** One optional limit: a checkbox that switches it off (`null`) and its value. */
function Limit({
  label,
  value,
  fallback,
  step,
  onChange,
  title,
}: {
  label: string;
  value: number | null;
  fallback: number;
  step: number;
  onChange: (v: number | null) => void;
  title: string;
}) {
  const on = value !== null;
  return (
    <div className="limit" title={title}>
      <label className="check">
        <input type="checkbox" checked={on} onChange={(e) => onChange(e.target.checked ? fallback : null)} />
        {label}
      </label>
      <input
        type="number"
        inputMode="decimal"
        aria-label={`${label} value`}
        step={step}
        disabled={!on}
        value={on && Number.isFinite(value) ? value : ""}
        onChange={(e) => onChange(e.target.valueAsNumber)}
      />
    </div>
  );
}

export function RejectFields({ value, onChange }: { value: RejectRules; onChange: (r: RejectRules) => void }) {
  const set = <K extends keyof RejectRules>(k: K, v: RejectRules[K]) => onChange({ ...value, [k]: v });
  return (
    <fieldset>
      <legend>Auto-reject light frames</legend>
      <label className="check">
        <input type="checkbox" checked={value.enabled} onChange={(e) => set("enabled", e.target.checked)} />
        Reject bad frames (off: still measured and flagged, but all kept)
      </label>
      <div className="limits">
        <Limit
          label="HFR > × baseline"
          value={value.max_hfr_ratio}
          fallback={1.3}
          step={0.05}
          onChange={(v) => set("max_hfr_ratio", v)}
          title="Focus drift, dew, bad seeing"
        />
        <Limit
          label="Stars < × baseline"
          value={value.min_star_ratio}
          fallback={0.5}
          step={0.05}
          onChange={(v) => set("min_star_ratio", v)}
          title="Clouds"
        />
        <Limit
          label="Eccentricity >"
          value={value.max_eccentricity}
          fallback={0.6}
          step={0.05}
          onChange={(v) => set("max_eccentricity", v)}
          title="Trailing, wind"
        />
        <Limit
          label="Sky change >"
          value={value.max_background_change}
          fallback={0.5}
          step={0.05}
          onChange={(v) => set("max_background_change", v)}
          title="Fraction of the baseline sky level: clouds, moonrise, headlights"
        />
        <Limit
          label="Stars < (absolute)"
          value={value.min_stars}
          fallback={20}
          step={1}
          onChange={(v) => set("min_stars", v === null ? null : Math.round(v))}
          title="Absolute minimum star count"
        />
      </div>
      <div className="row">
        <NumField
          label="Baseline frames"
          value={value.baseline_frames}
          onChange={(v) => set("baseline_frames", Math.round(v))}
          min={1}
        />
        <NumField
          label="Min. baseline"
          value={value.min_baseline}
          onChange={(v) => set("min_baseline", Math.round(v))}
          min={1}
          title="Relative rules apply once the baseline has this many frames"
        />
      </div>
      <label className="check">
        <input
          type="checkbox"
          checked={value.reject_on_guide_loss}
          onChange={(e) => set("reject_on_guide_loss", e.target.checked)}
        />
        Reject frames during which the guide star was lost
      </label>
    </fieldset>
  );
}

export function CalibFields({
  label,
  value,
  onChange,
  exposureNote,
  children,
}: {
  label: string;
  value: CalibForm;
  onChange: (c: CalibForm) => void;
  exposureNote?: ReactNode;
  children?: ReactNode;
}) {
  const set = <K extends keyof CalibForm>(k: K, v: CalibForm[K]) => onChange({ ...value, [k]: v });
  return (
    <fieldset className={value.enabled ? undefined : "off"}>
      <legend>
        <label className="check">
          <input type="checkbox" checked={value.enabled} onChange={(e) => set("enabled", e.target.checked)} />
          {label}
        </label>
      </legend>
      {value.enabled && (
        <>
          <div className="row">
            <NumField label="Count" value={value.count} onChange={(v) => set("count", v)} min={1} />
            {exposureNote ?? (
              <NumField
                label="Exposure (s)"
                value={value.exposure_s}
                onChange={(v) => set("exposure_s", v)}
                step={0.001}
                min={0}
              />
            )}
            {children}
          </div>
          <label>
            Prompt before (the sequence waits for Resume)
            <input value={value.prompt} onChange={(e) => set("prompt", e.target.value)} placeholder="none — start at once" />
          </label>
        </>
      )}
    </fieldset>
  );
}
