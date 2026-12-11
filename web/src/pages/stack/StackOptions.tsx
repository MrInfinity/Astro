import type {
  DebayerMethod,
  Interpolation,
  Normalization,
  Rejection,
  RejectionMethod,
  StackOverrides,
  Weighting,
} from "../../api";

export interface StackOptionsState {
  rejection: RejectionMethod | "auto";
  low: number;
  high: number;
  maxOutliers: number;
  alpha: number;
  /** 0 = drizzle off. */
  drizzle: 0 | 2 | 3;
  pixfrac: number;
  normalization: Normalization;
  weighting: Weighting;
  darkOptimize: boolean;
  interpolation: Interpolation;
  debayer: DebayerMethod;
}

export const DEFAULT_OPTIONS: StackOptionsState = {
  rejection: "auto",
  low: 3,
  high: 3,
  maxOutliers: 0.3,
  alpha: 0.05,
  drizzle: 0,
  pixfrac: 0.9,
  normalization: "additive_scaling",
  weighting: "noise",
  darkOptimize: false,
  interpolation: "lanczos3",
  debayer: "mhc",
};

/** Usual clipping limits per method (as `Rejection::auto` picks them). */
const DEFAULT_LIMITS: Partial<Record<RejectionMethod, [number, number]>> = {
  sigma: [3, 3],
  winsorized: [3, 3],
  linear_fit: [5, 2.5],
  percentile: [0.2, 0.1],
  min_max: [1, 1],
};

const REJECTIONS: [RejectionMethod | "auto", string][] = [
  ["auto", "Auto (by frame count)"],
  ["none", "None"],
  ["sigma", "Sigma clipping"],
  ["winsorized", "Winsorized sigma"],
  ["linear_fit", "Linear fit"],
  ["percentile", "Percentile"],
  ["min_max", "Min/max"],
  ["gesd", "Generalized ESD"],
];

export function toOverrides(o: StackOptionsState): StackOverrides {
  let rejection: Rejection | null;
  switch (o.rejection) {
    case "auto":
      rejection = null;
      break;
    case "none":
      rejection = { method: "none" };
      break;
    case "gesd":
      rejection = { method: "gesd", max_outliers: o.maxOutliers, alpha: o.alpha };
      break;
    case "min_max":
      rejection = { method: "min_max", low: Math.round(o.low), high: Math.round(o.high) };
      break;
    default:
      rejection = { method: o.rejection, low: o.low, high: o.high };
  }
  return {
    rejection,
    drizzle: o.drizzle ? { scale: o.drizzle, pixfrac: o.pixfrac } : null,
    interpolation: o.interpolation,
    debayer: o.debayer,
    calibration: { dark_optimize: o.darkOptimize },
    integration: { normalization: o.normalization, weighting: o.weighting },
  };
}

export function StackOptionsForm({
  value,
  onChange,
}: {
  value: StackOptionsState;
  onChange: (v: StackOptionsState) => void;
}) {
  const set = <K extends keyof StackOptionsState>(k: K, v: StackOptionsState[K]) => onChange({ ...value, [k]: v });
  const setMethod = (m: RejectionMethod | "auto") => {
    const lim = m === "auto" ? undefined : DEFAULT_LIMITS[m];
    onChange({ ...value, rejection: m, ...(lim ? { low: lim[0], high: lim[1] } : {}) });
  };
  const hasLimits = value.rejection !== "auto" && value.rejection !== "none" && value.rejection !== "gesd";
  const sigmaLike = ["sigma", "winsorized", "linear_fit"].includes(value.rejection);
  const unit = sigmaLike ? "σ" : value.rejection === "min_max" ? "frames" : "fraction";

  return (
    <fieldset className="options">
      <legend>Options</legend>
      <div className="row">
        <label>
          Pixel rejection
          <select value={value.rejection} onChange={(e) => setMethod(e.target.value as RejectionMethod | "auto")}>
            {REJECTIONS.map(([k, l]) => (
              <option key={k} value={k}>
                {l}
              </option>
            ))}
          </select>
        </label>
        {hasLimits && (
          <>
            <label>
              Low ({unit})
              <input
                type="number"
                step={sigmaLike ? 0.1 : value.rejection === "min_max" ? 1 : 0.05}
                min={0}
                value={value.low}
                onChange={(e) => set("low", Number(e.target.value))}
              />
            </label>
            <label>
              High ({unit})
              <input
                type="number"
                step={sigmaLike ? 0.1 : value.rejection === "min_max" ? 1 : 0.05}
                min={0}
                value={value.high}
                onChange={(e) => set("high", Number(e.target.value))}
              />
            </label>
          </>
        )}
        {value.rejection === "gesd" && (
          <>
            <label>
              Max outliers (fraction)
              <input
                type="number"
                step={0.05}
                min={0}
                max={1}
                value={value.maxOutliers}
                onChange={(e) => set("maxOutliers", Number(e.target.value))}
              />
            </label>
            <label>
              Significance α
              <input
                type="number"
                step={0.01}
                min={0}
                max={1}
                value={value.alpha}
                onChange={(e) => set("alpha", Number(e.target.value))}
              />
            </label>
          </>
        )}
      </div>
      {value.rejection === "auto" && (
        <p className="muted small">
          Auto: none for ≤2 frames, percentile for 3–5, sigma for 6–14, winsorized for 15–29, linear fit for 30+.
        </p>
      )}
      <div className="row">
        <label>
          Drizzle
          <select value={value.drizzle} onChange={(e) => set("drizzle", Number(e.target.value) as 0 | 2 | 3)}>
            <option value={0}>Off</option>
            <option value={2}>2×</option>
            <option value={3}>3×</option>
          </select>
        </label>
        {value.drizzle > 0 && (
          <label>
            Pixfrac
            <input
              type="number"
              step={0.05}
              min={0.1}
              max={1}
              value={value.pixfrac}
              onChange={(e) => set("pixfrac", Number(e.target.value))}
            />
          </label>
        )}
        <label>
          Normalization
          <select value={value.normalization} onChange={(e) => set("normalization", e.target.value as Normalization)}>
            <option value="additive_scaling">Additive + scaling</option>
            <option value="additive">Additive</option>
            <option value="multiplicative">Multiplicative</option>
            <option value="none">None</option>
          </select>
        </label>
        <label>
          Weighting
          <select value={value.weighting} onChange={(e) => set("weighting", e.target.value as Weighting)}>
            <option value="noise">Noise (inverse variance)</option>
            <option value="equal">Equal</option>
          </select>
        </label>
        <label>
          Interpolation
          <select value={value.interpolation} onChange={(e) => set("interpolation", e.target.value as Interpolation)}>
            <option value="lanczos3">Lanczos-3</option>
            <option value="bicubic">Bicubic</option>
            <option value="bilinear">Bilinear</option>
            <option value="nearest">Nearest</option>
          </select>
        </label>
        <label>
          Debayer
          <select value={value.debayer} onChange={(e) => set("debayer", e.target.value as DebayerMethod)}>
            <option value="mhc">Malvar-He-Cutler</option>
            <option value="bilinear">Bilinear</option>
          </select>
        </label>
      </div>
      <label className="check">
        <input type="checkbox" checked={value.darkOptimize} onChange={(e) => set("darkOptimize", e.target.checked)} />
        Dark optimization (scale the master dark to each light — helps uncooled DSLRs whose temperature drifts)
      </label>
      {value.drizzle > 0 && (
        <p className="muted small">
          Drizzle needs many dithered frames; it multiplies the output size by {value.drizzle * value.drizzle}.
        </p>
      )}
    </fieldset>
  );
}
