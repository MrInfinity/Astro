// Small presentational pieces shared by several pages.
import type { ReactNode } from "react";
import type { JobState } from "./api";

export function ProgressBar({ value, label, state }: { value: number; label: string; state?: JobState }) {
  const v = Math.max(0, Math.min(1, Number.isFinite(value) ? value : 0));
  return (
    <div
      className={`progress ${state ?? ""}`}
      role="progressbar"
      aria-label={label}
      aria-valuemin={0}
      aria-valuemax={100}
      aria-valuenow={Math.round(v * 100)}
    >
      <div style={{ width: `${v * 100}%` }} />
    </div>
  );
}

const STATE_CLASS: Record<string, string> = {
  done: "ok",
  accepted: "ok",
  failed: "bad",
  rejected: "bad",
  cancelled: "warn",
  running: "info",
  queued: "",
  pending: "",
};

export function StatePill({ state }: { state: string }) {
  return <span className={`pill ${STATE_CLASS[state] ?? ""}`}>{state}</span>;
}

/** Placeholder for an empty list or a feature that is not available. */
export function Empty({ title, children }: { title: string; children?: ReactNode }) {
  return (
    <div className="empty">
      <strong>{title}</strong>
      {children && <div className="muted small">{children}</div>}
    </div>
  );
}

export function Loading({ what = "Loading" }: { what?: string }) {
  return (
    <p className="muted small" aria-live="polite">
      {what}…
    </p>
  );
}

/** Key/value list rendered as a compact two-column grid. */
export function Facts({ items }: { items: [string, ReactNode][] }) {
  return (
    <dl className="facts">
      {items.map(([k, v]) => (
        <div key={k}>
          <dt>{k}</dt>
          <dd>{v}</dd>
        </div>
      ))}
    </dl>
  );
}
