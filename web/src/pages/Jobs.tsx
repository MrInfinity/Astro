import { useEffect, useState } from "react";
import { Empty, Loading } from "../components";
import { isActive, JobCard } from "./JobCard";
import { useJobs } from "./useJobs";

/** Job id from `#/jobs/<id>`. */
function hashJob(): number | undefined {
  const m = /^#\/jobs\/(\d+)/.exec(location.hash);
  return m ? Number(m[1]) : undefined;
}

export function JobsPage({ onError }: { onError: (e?: string) => void }) {
  const { jobs, loading, unavailable, error, reload } = useJobs();
  const [open, setOpen] = useState<Set<number>>(() => new Set(hashJob() !== undefined ? [hashJob()!] : []));
  const [filter, setFilter] = useState<"all" | "active" | "finished">("all");

  // Follow `#/jobs/<id>` links (e.g. from the Stack page).
  useEffect(() => {
    const onHash = () => {
      const id = hashJob();
      if (id !== undefined) setOpen((s) => new Set(s).add(id));
    };
    window.addEventListener("hashchange", onHash);
    return () => window.removeEventListener("hashchange", onHash);
  }, []);
  useEffect(() => {
    const id = hashJob();
    if (id !== undefined) document.getElementById(`job-${id}`)?.scrollIntoView({ block: "start" });
  }, [loading]);

  const toggle = (id: number) =>
    setOpen((s) => {
      const n = new Set(s);
      if (!n.delete(id)) n.add(id);
      return n;
    });

  const shown = jobs.filter((j) => filter === "all" || (filter === "active") === isActive(j));
  const running = jobs.filter(isActive).length;

  return (
    <main className="single">
      <section className="card wide">
        <div className="card-head">
          <h2>
            Jobs {running > 0 && <span className="muted small">{running} active</span>}
          </h2>
          <span className="spacer" />
          <label className="inline">
            Show
            <select value={filter} onChange={(e) => setFilter(e.target.value as typeof filter)}>
              <option value="all">All</option>
              <option value="active">Queued / running</option>
              <option value="finished">Finished</option>
            </select>
          </label>
          <button className="ghost" onClick={reload}>
            Refresh
          </button>
        </div>
        {loading && jobs.length === 0 && <Loading what="Loading jobs" />}
        {unavailable && (
          <Empty title="Background jobs are not enabled">
            {unavailable}. Jobs run in the <code>astro-worker</code> process next to <code>astrod</code>.
          </Empty>
        )}
        {error && <p className="bad-text small">{error}</p>}
        {!loading && !unavailable && !error && shown.length === 0 && (
          <Empty title={jobs.length === 0 ? "No jobs yet" : "No jobs match this filter"}>
            {jobs.length === 0 && (
              <>
                Stacks started from the <a href="#/stack">Stack</a> page run here in the background; progress updates
                live.
              </>
            )}
          </Empty>
        )}
        <div className="jobs">
          {shown.map((j) => (
            <JobCard key={j.id} job={j} expanded={open.has(j.id)} onToggle={() => toggle(j.id)} onError={onError} />
          ))}
        </div>
      </section>
    </main>
  );
}
