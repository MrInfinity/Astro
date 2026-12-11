import { useEffect, useState } from "react";
import { errorText, skyApi, type ExposureInput, type ExposurePlan } from "../../api";
import { Facts } from "../../components";
import { duration, num } from "../../format";
import type { Gear } from "../../sites";

const FORM_KEY = "plan.exposure";

/** Zenith SQM for Bortle 1–9 (same table as the server's `sqm_from_bortle`). */
const BORTLE_SQM = [21.85, 21.6, 21.4, 20.85, 19.75, 18.8, 18.25, 17.8, 17.3];

interface Form {
  sky: "bortle" | "sqm" | "measured";
  bortle: number;
  sqm: number;
  qe: number;
  bandwidth: number;
  backgroundAdu: number;
  biasAdu: number;
  testExposure: number;
  gain: number;
  readNoise: number;
  swamp: number;
  tracking: "guided" | "unguided" | "none";
  maxGuided: number;
  drift: number;
  maxTrail: number;
}

// Nikon D5600 at ISO 800 (approximate published sensor measurements).
const DEFAULTS: Form = {
  sky: "bortle",
  bortle: 5,
  sqm: 19.75,
  qe: 0.4,
  bandwidth: 1,
  backgroundAdu: 1400,
  biasAdu: 600,
  testExposure: 60,
  gain: 0.38,
  readNoise: 1.9,
  swamp: 10,
  tracking: "guided",
  maxGuided: 300,
  drift: 0.15,
  maxTrail: 1,
};

function loadForm(): Form {
  try {
    return { ...DEFAULTS, ...(JSON.parse(localStorage.getItem(FORM_KEY) ?? "{}") as Partial<Form>) };
  } catch {
    return DEFAULTS;
  }
}

/** Sky-limited sub length (`/sky/exposure`) with the reasoning spelled out. */
export function ExposurePlanner({
  gear,
  pixelScale,
  imagingHours,
}: {
  gear: Gear;
  pixelScale?: number;
  imagingHours?: number;
}) {
  const [f, setF] = useState<Form>(loadForm);
  const [plan, setPlan] = useState<ExposurePlan>();
  const [error, setError] = useState<string>();
  const set = <K extends keyof Form>(k: K, v: Form[K]) => setF((x) => ({ ...x, [k]: v }));

  const focalRatio = gear.focal_mm / gear.aperture_mm;
  const scale = pixelScale ?? (206.265 * gear.pixel_um) / gear.focal_mm;

  useEffect(() => {
    localStorage.setItem(FORM_KEY, JSON.stringify(f));
    const sqm = f.sky === "bortle" ? BORTLE_SQM[Math.min(9, Math.max(1, f.bortle)) - 1] : f.sqm;
    const input: ExposureInput = {
      sky:
        f.sky === "measured"
          ? {
              kind: "measured",
              background_adu: f.backgroundAdu,
              bias_adu: f.biasAdu,
              exposure_s: f.testExposure,
              gain_e_per_adu: f.gain,
            }
          : {
              kind: "sqm",
              sqm_mag_arcsec2: sqm,
              focal_ratio: focalRatio,
              pixel_um: gear.pixel_um,
              qe: f.qe,
              bandwidth_factor: f.bandwidth,
            },
      read_noise_e: f.readNoise,
      swamp_factor: f.swamp,
      tracking:
        f.tracking === "guided"
          ? { kind: "guided", max_exposure_s: f.maxGuided }
          : f.tracking === "unguided"
            ? { kind: "unguided", drift_arcsec_per_s: f.drift, max_trail_px: f.maxTrail, pixel_scale_arcsec: scale }
            : { kind: "none" },
    };
    let alive = true;
    const t = window.setTimeout(() => {
      skyApi.exposure(input).then(
        (p) => {
          if (!alive) return;
          setPlan(p);
          setError(undefined);
        },
        (e) => {
          if (!alive) return;
          setPlan(undefined);
          setError(errorText(e));
        },
      );
    }, 250);
    return () => {
      alive = false;
      window.clearTimeout(t);
    };
  }, [f, focalRatio, gear.pixel_um, scale]);

  const numField = (k: keyof Form, label: string, step: number, title?: string) => (
    <label title={title}>
      {label}
      <input
        type="number"
        inputMode="decimal"
        step={step}
        value={Number.isFinite(f[k] as number) ? (f[k] as number) : ""}
        onChange={(e) => set(k, e.target.valueAsNumber as never)}
      />
    </label>
  );

  const overhead = 3; // s between DSLR subs (write + settle), rough
  const subs = plan && imagingHours ? Math.floor((imagingHours * 3600) / (plan.suggested_s + overhead)) : undefined;

  return (
    <div className="exposure">
      <div className="row">
        <label>
          Sky brightness from
          <select value={f.sky} onChange={(e) => set("sky", e.target.value as Form["sky"])}>
            <option value="bortle">Bortle class</option>
            <option value="sqm">SQM reading</option>
            <option value="measured">Measured test frame</option>
          </select>
        </label>
        {f.sky === "bortle" && (
          <label>
            Bortle
            <select value={f.bortle} onChange={(e) => set("bortle", Number(e.target.value))}>
              {BORTLE_SQM.map((s, i) => (
                <option key={i} value={i + 1}>
                  {i + 1} (≈{s} mag/″²)
                </option>
              ))}
            </select>
          </label>
        )}
        {f.sky === "sqm" && numField("sqm", "SQM (mag/arcsec²)", 0.05)}
        {f.sky !== "measured" && numField("qe", "End-to-end QE", 0.05, "Sensor QE × optics/filter transmission")}
        {f.sky !== "measured" &&
          numField("bandwidth", "Bandwidth vs V", 0.05, "≈1 per colour channel of a DSLR/OSC, ≈3 luminance, ≈0.08 for 7 nm Hα")}
      </div>
      {f.sky === "measured" && (
        <div className="row">
          {numField("backgroundAdu", "Background (ADU)", 1, "Median of a light frame")}
          {numField("biasAdu", "Bias / black level (ADU)", 1, "D5600: 600 at 14 bit")}
          {numField("testExposure", "Test exposure (s)", 1)}
          {numField("gain", "Gain (e⁻/ADU)", 0.01, "D5600 at ISO 800 ≈ 0.38 (approx.)")}
        </div>
      )}
      <div className="row">
        {numField("readNoise", "Read noise (e⁻)", 0.1, "D5600 at ISO 800 ≈ 1.9 e⁻ (approx.)")}
        {numField("swamp", "Swamp factor C", 1, "Sky variance ÷ read-noise variance; 5–10")}
        <label>
          Tracking
          <select value={f.tracking} onChange={(e) => set("tracking", e.target.value as Form["tracking"])}>
            <option value="guided">Guided</option>
            <option value="unguided">Unguided</option>
            <option value="none">No limit</option>
          </select>
        </label>
        {f.tracking === "guided" && numField("maxGuided", "Max sub (s)", 10)}
        {f.tracking === "unguided" && numField("drift", "Drift (″/s)", 0.01, "Periodic error / polar drift rate")}
        {f.tracking === "unguided" && numField("maxTrail", "Max trail (px)", 0.1)}
      </div>
      {f.sky !== "measured" && (
        <p className="small muted">
          Using f/{num(focalRatio, 1)} and {gear.pixel_um} µm pixels from the gear above. Measuring a test frame is
          more accurate (±30% otherwise).
        </p>
      )}
      {error && <p className="small bad-text">{error}</p>}
      {plan && (
        <div className="exposure-result" aria-live="polite">
          <div className="big">
            {duration(plan.suggested_s)} <span className="small muted">suggested sub</span>
          </div>
          <Facts
            items={[
              ["Sky flux", `${num(plan.sky_flux_e_per_px_s, 2)} e⁻/px/s`],
              ["Sky-limited length", duration(plan.sky_limited_s)],
              ["Tracking limit", plan.tracking_limit_s !== null ? duration(plan.tracking_limit_s) : "none"],
              ["Sky per sub", `${num(plan.sky_e_per_sub, 0)} e⁻/px`],
              ["Read-noise penalty", `${num(plan.read_noise_penalty_pct, 1)}%`],
              ...(subs !== undefined ? ([["Subs tonight", `≈${subs} in the imaging window`]] as [string, string][]) : []),
            ]}
          />
          <p className="small">
            {plan.limited_by === "sky_noise"
              ? `Why: after ${duration(plan.sky_limited_s)} the sky background variance is ${f.swamp}× the read-noise ` +
                `variance (${f.readNoise} e⁻ RMS), so longer subs gain almost nothing — they only risk satellites, ` +
                `wind and saturated stars. ${duration(plan.suggested_s)} is the nearest conventional length below.`
              : `Why: tracking limits subs to ${duration(plan.tracking_limit_s ?? 0)} before stars trail, shorter than ` +
                `the sky-limited ${duration(plan.sky_limited_s)}. Read noise adds ${num(plan.read_noise_penalty_pct, 1)}% ` +
                `noise — ${plan.read_noise_penalty_pct > 10 ? "consider guiding or better polar alignment" : "acceptable"}.`}
          </p>
        </div>
      )}
    </div>
  );
}
