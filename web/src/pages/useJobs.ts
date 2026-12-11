import { useCallback, useEffect, useState } from "react";
import { ApiError, errorText, jobsApi, type JobInfo, type ServerEvent } from "../api";
import { useServerEvent } from "../events";

export interface JobsState {
  jobs: JobInfo[];
  loading: boolean;
  /** Set when jobs are not available (e.g. astrod started without the worker). */
  unavailable?: string;
  error?: string;
  reload: () => void;
}

/** All jobs, most recent first, kept current from `job.progress` events. */
export function useJobs(): JobsState {
  const [jobs, setJobs] = useState<JobInfo[]>([]);
  const [loading, setLoading] = useState(true);
  const [unavailable, setUnavailable] = useState<string>();
  const [error, setError] = useState<string>();

  const reload = useCallback(() => {
    setLoading(true);
    jobsApi
      .list()
      .then((j) => {
        setJobs(j.sort((a, b) => b.id - a.id));
        setUnavailable(undefined);
        setError(undefined);
      })
      .catch((e) => {
        if (e instanceof ApiError && e.status === 503) setUnavailable(e.message);
        else setError(errorText(e));
      })
      .finally(() => setLoading(false));
  }, []);

  useEffect(reload, [reload]);

  useServerEvent("job.progress", (e: ServerEvent) => {
    const j = e.data as JobInfo;
    setJobs((list) => {
      const rest = list.filter((x) => x.id !== j.id);
      return [j, ...rest].sort((a, b) => b.id - a.id);
    });
  });
  useServerEvent("hello", reload);

  return { jobs, loading, unavailable, error, reload };
}

/** One job by id, kept current from events. */
export function useJob(id: number | undefined): JobInfo | undefined {
  const [job, setJob] = useState<JobInfo>();
  useEffect(() => {
    setJob(undefined);
    if (id === undefined) return;
    let alive = true;
    jobsApi.get(id).then(
      (j) => alive && setJob(j),
      () => undefined,
    );
    return () => {
      alive = false;
    };
  }, [id]);
  useServerEvent("job.progress", (e: ServerEvent) => {
    const j = e.data as JobInfo;
    if (j.id === id) setJob(j);
  });
  return job;
}
