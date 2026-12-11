import { useCallback, useEffect, useState } from "react";
import {
  ApiError,
  errorText,
  isStackResult,
  libraryApi,
  type Session,
  type StackPlan,
  type StackRequest,
  type Target,
} from "../../api";
import { Empty, Facts, Loading } from "../../components";
import { useServerEvent } from "../../events";
import { basename, hhmm } from "../../format";
import { JobCard } from "../JobCard";
import { useJob } from "../useJobs";
import { describeRejection, StackResultView } from "./StackResultView";
import { DEFAULT_OPTIONS, StackOptionsForm, toOverrides, type StackOptionsState } from "./StackOptions";

const OPTIONS_KEY = "stack.options";
const JOB_KEY = "stack.job";

function loadOptions(): StackOptionsState {
  try {
    return { ...DEFAULT_OPTIONS, ...(JSON.parse(localStorage.getItem(OPTIONS_KEY) ?? "{}") as Partial<StackOptionsState>) };
  } catch {
    return DEFAULT_OPTIONS;
  }
}

/** Target id from `#/stack/<id>`. */
function hashTarget(): number | undefined {
  const m = /^#\/stack\/(\d+)/.exec(location.hash);
  return m ? Number(m[1]) : undefined;
}

export function StackPage({ onError }: { onError: (e?: string) => void }) {
  const [targets, setTargets] = useState<Target[]>();
  const [unavailable, setUnavailable] = useState<string>();
  const [targetId, setTargetId] = useState<number | undefined>(hashTarget);
  const [sessions, setSessions] = useState<Session[]>([]);
  const [chosen, setChosen] = useState<Set<number>>(new Set());
  const [includePending, setIncludePending] = useState(true);
  const [options, setOptions] = useState<StackOptionsState>(loadOptions);
  const [plan, setPlan] = useState<StackPlan>();
  const [planError, setPlanError] = useState<string>();
  const [busy, setBusy] = useState<"plan" | "stack">();
  const [jobId, setJobId] = useState<number | undefined>(() => {
    const v = sessionStorage.getItem(JOB_KEY);
    return v ? Number(v) : undefined;
  });
  const job = useJob(jobId);

  const loadTargets = useCallback(() => {
    libraryApi.targets().then(
      (t) => {
        setTargets(t);
        setUnavailable(undefined);
        setTargetId((id) => (id !== undefined && t.some((x) => x.id === id) ? id : t[0]?.id));
      },
      (e) => {
        if (e instanceof ApiError && e.status === 503) setUnavailable(e.message);
        else onError(`Targets: ${errorText(e)}`);
        setTargets([]);
      },
    );
  }, [onError]);
  useEffect(loadTargets, [loadTargets]);
  useServerEvent("library.changed", loadTargets);

  useEffect(() => {
    setSessions([]);
    setChosen(new Set());
    setPlan(undefined);
    setPlanError(undefined);
    if (targetId === undefined) return;
    libraryApi.sessions(targetId).then(setSessions, (e) => onError(`Sessions: ${errorText(e)}`));
  }, [targetId, onError]);

  useEffect(() => localStorage.setItem(OPTIONS_KEY, JSON.stringify(options)), [options]);
  // A changed request invalidates the previewed plan.
  useEffect(() => setPlan(undefined), [options, chosen, includePending]);

  const request = (): StackRequest | undefined =>
    targetId === undefined
      ? undefined
      : { target_id: targetId, sessions: [...chosen], include_pending: includePending, options: toOverrides(options) };

  const preview = async () => {
    const r = request();
    if (!r) return;
    setBusy("plan");
    setPlanError(undefined);
    try {
      setPlan(await libraryApi.planStack(r));
    } catch (e) {
      setPlan(undefined);
      setPlanError(errorText(e));
    } finally {
      setBusy(undefined);
    }
  };

  const stack = async () => {
    const r = request();
    if (!r) return;
    setBusy("stack");
    setPlanError(undefined);
    try {
      const j = await libraryApi.stack(r);
      setJobId(j.id);
      sessionStorage.setItem(JOB_KEY, String(j.id));
      requestAnimationFrame(() => document.getElementById("stack-job")?.scrollIntoView({ behavior: "smooth" }));
    } catch (e) {
      setPlanError(errorText(e));
    } finally {
      setBusy(undefined);
    }
  };

  const toggleSession = (id: number) =>
    setChosen((s) => {
      const n = new Set(s);
      if (!n.delete(id)) n.add(id);
      return n;
    });

  if (targets === undefined) return <Loading what="Loading library" />;
  if (unavailable)
    return (
      <main className="single">
        <section className="card wide">
          <h2>Stack</h2>
          <Empty title="No library is open">
            {unavailable}. Stacking works on frames ingested into the library.
          </Empty>
        </section>
      </main>
    );
  if (targets.length === 0)
    return (
      <main className="single">
        <section className="card wide">
          <h2>Stack</h2>
          <Empty title="Nothing to stack yet">
            Ingest some light frames on the <a href="#/library">Library</a> page first.
          </Empty>
        </section>
      </main>
    );

  const target = targets.find((t) => t.id === targetId);

  return (
    <main>
      <section className="card">
        <h2>What to stack</h2>
        <div className="row">
          <label>
            Target
            <select value={targetId ?? ""} onChange={(e) => setTargetId(Number(e.target.value))}>
              {targets.map((t) => (
                <option key={t.id} value={t.id}>
                  {t.name} — {t.frame_count} frames, {hhmm(t.total_exposure_s)}
                </option>
              ))}
            </select>
          </label>
        </div>
        {sessions.length > 0 && (
          <fieldset className="sessions">
            <legend>Sessions {chosen.size === 0 && <span className="muted">(none ticked = all)</span>}</legend>
            {sessions.map((s) => (
              <label className="check" key={s.id}>
                <input type="checkbox" checked={chosen.has(s.id)} onChange={() => toggleSession(s.id)} />
                {s.date}
                {s.site && ` · ${s.site}`} — {s.light_count} lights, {hhmm(s.total_exposure_s)}
              </label>
            ))}
          </fieldset>
        )}
        <label className="check">
          <input type="checkbox" checked={includePending} onChange={(e) => setIncludePending(e.target.checked)} />
          Include frames not yet reviewed (rejected frames are always left out)
        </label>
        {target && (
          <p className="small">
            <a href={`#/library/${target.id}`}>Review {target.name} in the library</a>
          </p>
        )}
      </section>

      <section className="card">
        <h2>Settings</h2>
        <StackOptionsForm value={options} onChange={setOptions} />
        <div className="row">
          <button onClick={() => setOptions(DEFAULT_OPTIONS)} className="ghost">
            Reset to defaults
          </button>
        </div>
      </section>

      <section className="card wide">
        <div className="row">
          <button onClick={preview} disabled={busy !== undefined || !target}>
            {busy === "plan" ? "Planning…" : "Preview plan"}
          </button>
          <button className="primary" onClick={stack} disabled={busy !== undefined || !target}>
            {busy === "stack" ? "Submitting…" : "Stack"}
          </button>
        </div>
        {planError && (
          <p className="bad-text small" role="alert">
            {planError}
          </p>
        )}
        {plan && <PlanSummary plan={plan} />}
        {!plan && !planError && (
          <p className="muted small">Preview shows which frames and masters will be used before anything runs.</p>
        )}
      </section>

      {job && (
        <section className="card wide" id="stack-job">
          <h2>
            Stack job <a href={`#/jobs/${job.id}`} className="small">open in Jobs</a>
          </h2>
          <JobCard job={job} expanded={false} onError={onError} />
          {job.state === "done" && isStackResult(job.result) && <StackResultView result={job.result} />}
        </section>
      )}
    </main>
  );
}

function PlanSummary({ plan }: { plan: StackPlan }) {
  const masterOrFrames = (master: string | null, frames: string[]) =>
    master ? (
      <span title={master}>reuse master {basename(master)}</span>
    ) : frames.length ? (
      `${frames.length} frames (master will be built)`
    ) : (
      <span className="muted">none</span>
    );
  const included = plan.lights.length - plan.excluded.length;
  return (
    <div className="plan-summary">
      <h3>Plan for {plan.name}</h3>
      <Facts
        items={[
          ["Lights", `${included}${plan.excluded.length ? ` (${plan.excluded.length} excluded)` : ""}`],
          ["Bias", masterOrFrames(plan.master_bias, plan.bias)],
          ["Darks", masterOrFrames(plan.master_dark, plan.darks)],
          ["Flats", masterOrFrames(plan.master_flat, plan.flats)],
          ["Dark flats", masterOrFrames(plan.master_darkflat, plan.darkflats)],
          ["Rejection", describeRejection(plan.rejection)],
          ["Drizzle", plan.drizzle ? `${plan.drizzle.scale}× pixfrac ${plan.drizzle.pixfrac}` : "off"],
          ["Dark optimization", plan.calibration.dark_optimize ? "on" : "off"],
        ]}
      />
      {!plan.master_dark && plan.darks.length === 0 && (
        <p className="small warn-text">No matching darks (same ISO and exposure) — hot pixels rely on cosmetic correction.</p>
      )}
      {!plan.master_flat && plan.flats.length === 0 && (
        <p className="small warn-text">No flats from these nights — vignetting and dust will not be corrected.</p>
      )}
      <p className="small path">
        Output: <code>{plan.output}</code>
      </p>
      {plan.masters_dir && (
        <p className="small path muted">
          New masters go to <code>{plan.masters_dir}</code>
        </p>
      )}
    </div>
  );
}
