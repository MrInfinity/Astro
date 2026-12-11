import { useState } from "react";
import { errorText, isStackResult, jobsApi, type JobInfo } from "../api";
import { ProgressBar, StatePill } from "../components";
import { dateTime, duration, parseTime, prettyJson } from "../format";
import { StackResultView } from "./stack/StackResultView";

const ACTIVE = new Set(["queued", "running"]);

export function isActive(j: JobInfo): boolean {
  return ACTIVE.has(j.state);
}

/** One job: live progress, cancel, and (expanded) its result or error. */
export function JobCard({
  job,
  expanded,
  onToggle,
  onError,
}: {
  job: JobInfo;
  expanded: boolean;
  onToggle?: () => void;
  onError: (e?: string) => void;
}) {
  const [cancelling, setCancelling] = useState(false);
  const active = isActive(job);
  const elapsed =
    job.finished && job.created ? (parseTime(job.finished).getTime() - parseTime(job.created).getTime()) / 1000 : null;

  const cancel = async () => {
    setCancelling(true);
    try {
      await jobsApi.cancel(job.id);
    } catch (e) {
      onError(`Cancel job ${job.id}: ${errorText(e)}`);
    } finally {
      setCancelling(false);
    }
  };

  return (
    <article className={`job ${job.state}`} id={`job-${job.id}`}>
      <div className="job-head">
        <div className="job-title">
          <strong>
            #{job.id} {job.label}
          </strong>
          <div className="muted small">
            {job.kind} · started {dateTime(job.created)}
            {elapsed !== null && ` · took ${duration(elapsed)}`}
          </div>
        </div>
        <StatePill state={job.state} />
        {active && (
          <button onClick={cancel} disabled={cancelling} aria-label={`Cancel job ${job.id}`}>
            {cancelling ? "Cancelling…" : "Cancel"}
          </button>
        )}
        {onToggle && (
          <button className="ghost" onClick={onToggle} aria-expanded={expanded} aria-controls={`job-body-${job.id}`}>
            {expanded ? "Hide" : "Details"}
          </button>
        )}
      </div>
      {(active || job.state === "cancelled" || job.state === "failed") && (
        <>
          <ProgressBar value={job.progress} label={`Job ${job.id} progress`} state={job.state} />
          <div className="small muted job-status">
            {Math.round(job.progress * 100)}%{job.stage && ` · ${job.stage}`}
            {job.message && ` · ${job.message}`}
          </div>
        </>
      )}
      {job.state === "failed" && job.error && !expanded && <p className="small bad-text">{job.error}</p>}
      {expanded && (
        <div id={`job-body-${job.id}`} className="job-body">
          {job.error && <pre className="json bad-text">{job.error}</pre>}
          {job.state === "done" && isStackResult(job.result) && <StackResultView result={job.result} />}
          {job.result !== null && job.result !== undefined && (
            <details>
              <summary className="small">Raw result</summary>
              <pre className="json">{prettyJson(job.result)}</pre>
            </details>
          )}
          {!job.error && (job.result === null || job.result === undefined) && (
            <p className="muted small">{active ? "No result yet — the job is still running." : "No result."}</p>
          )}
        </div>
      )}
    </article>
  );
}
