import { useState } from "react";
import type { Rejection, StackResult } from "../../api";
import { Facts, StatePill } from "../../components";
import { basename, duration, num, pct } from "../../format";

export function describeRejection(r: Rejection | null | undefined): string {
  if (!r) return "auto (by frame count)";
  switch (r.method) {
    case "none":
      return "none";
    case "gesd":
      return `generalized ESD (≤${pct(r.max_outliers)} outliers, α ${r.alpha})`;
    case "min_max":
      return `min/max (drop ${r.low} low, ${r.high} high)`;
    case "percentile":
      return `percentile (${r.low} / ${r.high})`;
    default:
      return `${r.method.replace("_", " ")} (${r.low}σ / ${r.high}σ)`;
  }
}

/** Summary of a finished stack: totals, quality, built masters and the per-frame outcome. */
export function StackResultView({ result }: { result: StackResult }) {
  const [onlyRejected, setOnlyRejected] = useState(false);
  const frames = result.frames.map((f, i) => ({ ...f, index: i }));
  const shown = onlyRejected ? frames.filter((f) => !f.accepted) : frames;
  const rejectedCount = frames.length - result.integrated;
  const avg = (v: number[]) => (v.length ? v.reduce((a, b) => a + b, 0) / v.length : 0);

  return (
    <div className="stack-result">
      <Facts
        items={[
          ["Integrated", `${result.integrated} / ${result.frames.length} frames`],
          ["Total exposure", duration(result.total_exposure_s)],
          ["Image", `${result.width}×${result.height}${result.channels === 3 ? " RGB" : ""}`],
          ["Stars / FWHM", `${result.quality.stars} / ${num(result.quality.fwhm, 2)} px`],
          ["SNR", num(result.quality.snr, 1)],
          ["Rejection", describeRejection(result.rejection)],
          ["Rejected px (low/high)", `${pct(avg(result.rejected_low), 2)} / ${pct(avg(result.rejected_high), 2)}`],
          ["Drizzle", result.drizzle ? `${result.drizzle.scale}× pixfrac ${result.drizzle.pixfrac}` : "off"],
          ["Run time", duration(result.seconds)],
        ]}
      />
      <p className="small path" title={result.output}>
        Output: <code>{result.output}</code>
      </p>
      {result.masters.length > 0 && (
        <p className="small muted">
          Built masters:{" "}
          {result.masters.map((m) => `${m.kind} (${m.n_frames}× ${m.exposure_s ?? "?"} s)`).join(", ")} — saved to the
          library for reuse.
        </p>
      )}
      <div className="row">
        <label className="check">
          <input type="checkbox" checked={onlyRejected} onChange={(e) => setOnlyRejected(e.target.checked)} />
          Only rejected ({rejectedCount})
        </label>
      </div>
      <div className="table-wrap">
        <table className="data">
          <thead>
            <tr>
              <th>#</th>
              <th>File</th>
              <th>Status</th>
              <th className="num">Weight</th>
              <th className="num">Stars</th>
              <th className="num">FWHM</th>
              <th className="num">Reg. RMS</th>
              <th className="num">Transp.</th>
              <th>Reason</th>
            </tr>
          </thead>
          <tbody>
            {shown.map((f) => (
              <tr key={f.index} className={f.accepted ? undefined : "rejected"}>
                <td>
                  {f.index + 1}
                  {f.index === result.reference && <span title="Reference frame"> ★</span>}
                </td>
                <td className="file" title={f.path}>
                  {basename(f.path)}
                </td>
                <td>
                  <StatePill state={f.accepted ? "accepted" : "rejected"} />
                </td>
                <td className="num">{f.accepted ? pct(f.weight, 1) : "–"}</td>
                <td className="num">{f.quality?.stars ?? "–"}</td>
                <td className="num">{num(f.quality?.fwhm, 2)}</td>
                <td className="num">{f.registration ? `${num(f.registration.rms_px, 2)} px` : "–"}</td>
                <td className="num">{f.registration?.transparency != null ? pct(f.registration.transparency) : "–"}</td>
                <td className="small">{f.reason ?? ""}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </div>
  );
}
