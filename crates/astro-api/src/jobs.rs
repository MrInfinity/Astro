//! Background jobs: heavy processing runs in `astro-worker` child processes, one at a time, so
//! a crash or out-of-memory in a stack never takes down `astrod` (and capture with it).
//!
//! Progress lines from the worker are re-published as `job.progress` events.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};

use astro_pipeline::job::{JobSpec, WorkerMessage};
use serde::Serialize;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{Notify, mpsc};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Queued,
    Running,
    Done,
    Failed,
    Cancelled,
}

#[derive(Clone, Debug, Serialize)]
pub struct JobInfo {
    pub id: u64,
    pub label: String,
    pub kind: String,
    pub state: JobState,
    pub progress: f64,
    pub stage: Option<String>,
    pub message: Option<String>,
    pub created: String,
    pub finished: Option<String>,
    pub result: Option<Value>,
    pub error: Option<String>,
}

pub type Publish = Arc<dyn Fn(&str, &JobInfo) + Send + Sync>;

struct Inner {
    jobs: Vec<JobInfo>,
    queue: VecDeque<(u64, JobSpec)>,
    cancel: Option<(u64, mpsc::Sender<()>)>,
    next: u64,
}

/// Queue and run jobs.
pub struct JobManager {
    worker: PathBuf,
    dir: PathBuf,
    inner: Mutex<Inner>,
    wake: Notify,
    publish: Publish,
}

/// Default worker path: `astro-worker` next to the running executable.
pub fn default_worker_path() -> PathBuf {
    let name = if cfg!(windows) { "astro-worker.exe" } else { "astro-worker" };
    std::env::current_exe().ok().and_then(|e| e.parent().map(|p| p.join(name))).unwrap_or_else(|| PathBuf::from(name))
}

impl JobManager {
    /// `dir` keeps job specs and worker logs. Call [`JobManager::start`] to begin processing.
    pub fn new(worker: PathBuf, dir: PathBuf, publish: Publish) -> Arc<Self> {
        Arc::new(Self {
            worker,
            dir,
            inner: Mutex::new(Inner { jobs: Vec::new(), queue: VecDeque::new(), cancel: None, next: 1 }),
            wake: Notify::new(),
            publish,
        })
    }

    pub fn start(self: &Arc<Self>) {
        let me = self.clone();
        tokio::spawn(async move {
            loop {
                let next = me.lock().queue.pop_front();
                match next {
                    Some((id, spec)) => me.run(id, spec).await,
                    None => me.wake.notified().await,
                }
            }
        });
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn update(&self, id: u64, f: impl FnOnce(&mut JobInfo)) {
        let info = {
            let mut g = self.lock();
            let Some(j) = g.jobs.iter_mut().find(|j| j.id == id) else { return };
            f(j);
            j.clone()
        };
        (self.publish)("job.progress", &info);
    }

    pub fn submit(&self, spec: JobSpec) -> JobInfo {
        let info = {
            let mut g = self.lock();
            let id = g.next;
            g.next += 1;
            let kind = match &spec {
                JobSpec::Stack { .. } => "stack",
                JobSpec::Render { .. } => "render",
            };
            let info = JobInfo {
                id,
                label: spec.label(),
                kind: kind.into(),
                state: JobState::Queued,
                progress: 0.0,
                stage: None,
                message: None,
                created: jiff::Timestamp::now().to_string(),
                finished: None,
                result: None,
                error: None,
            };
            g.jobs.push(info.clone());
            g.queue.push_back((id, spec));
            info
        };
        (self.publish)("job.progress", &info);
        self.wake.notify_one();
        info
    }

    pub fn list(&self) -> Vec<JobInfo> {
        let mut v = self.lock().jobs.clone();
        v.reverse();
        v
    }

    pub fn get(&self, id: u64) -> Option<JobInfo> {
        self.lock().jobs.iter().find(|j| j.id == id).cloned()
    }

    /// Cancel a queued or running job. Returns false if it already finished or does not exist.
    pub fn cancel(&self, id: u64) -> bool {
        let (was_queued, running) = {
            let mut g = self.lock();
            let before = g.queue.len();
            g.queue.retain(|(qid, _)| *qid != id);
            let was_queued = g.queue.len() != before;
            let running = g.cancel.as_ref().filter(|(rid, _)| *rid == id).map(|(_, tx)| tx.clone());
            (was_queued, running)
        };
        if was_queued {
            self.update(id, |j| {
                j.state = JobState::Cancelled;
                j.finished = Some(jiff::Timestamp::now().to_string());
            });
            return true;
        }
        if let Some(tx) = running {
            let _ = tx.try_send(());
            return true;
        }
        false
    }

    async fn run(&self, id: u64, spec: JobSpec) {
        let fail = |e: String| {
            self.update(id, |j| {
                j.state = JobState::Failed;
                j.error = Some(e);
                j.finished = Some(jiff::Timestamp::now().to_string());
            })
        };
        if let Err(e) = std::fs::create_dir_all(&self.dir) {
            return fail(format!("creating {}: {e}", self.dir.display()));
        }
        let spec_path = self.dir.join(format!("job-{id}.json"));
        let log_path = self.dir.join(format!("job-{id}.log"));
        if let Err(e) = std::fs::write(&spec_path, serde_json::to_vec_pretty(&spec).expect("serializable")) {
            return fail(format!("writing {}: {e}", spec_path.display()));
        }
        let log = match std::fs::File::create(&log_path) {
            Ok(f) => f,
            Err(e) => return fail(format!("creating {}: {e}", log_path.display())),
        };
        let mut child = match Command::new(&self.worker)
            .arg("run")
            .arg(&spec_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(log))
            .kill_on_drop(true)
            .spawn()
        {
            Ok(c) => c,
            Err(e) => return fail(format!("starting {}: {e}", self.worker.display())),
        };
        let (tx, mut rx) = mpsc::channel(1);
        self.lock().cancel = Some((id, tx));
        self.update(id, |j| j.state = JobState::Running);

        let mut stdin = child.stdin.take();
        let mut lines = BufReader::new(child.stdout.take().expect("piped")).lines();
        let mut terminal: Option<WorkerMessage> = None;
        let mut cancel_sent = false;
        loop {
            tokio::select! {
                line = lines.next_line() => match line {
                    Ok(Some(l)) => match WorkerMessage::parse(&l) {
                        Some(WorkerMessage::Progress(p)) => self.update(id, |j| {
                            j.progress = p.fraction;
                            j.stage = Some(serde_json::to_value(p.stage).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default());
                            j.message = Some(p.message);
                        }),
                        Some(WorkerMessage::Log { message, .. }) => self.update(id, |j| j.message = Some(message)),
                        Some(m @ (WorkerMessage::Done { .. } | WorkerMessage::Failed { .. } | WorkerMessage::Cancelled)) => terminal = Some(m),
                        Some(WorkerMessage::Started { .. }) | None => {}
                    },
                    _ => break,
                },
                Some(()) = rx.recv(), if !cancel_sent => {
                    cancel_sent = true;
                    if let Some(s) = stdin.as_mut() {
                        let _ = s.write_all(b"cancel\n").await;
                        let _ = s.flush().await;
                    }
                }
            }
        }
        let status = tokio::time::timeout(std::time::Duration::from_secs(30), child.wait()).await;
        if status.is_err() {
            let _ = child.kill().await;
        }
        drop(stdin);
        self.lock().cancel = None;
        let now = jiff::Timestamp::now().to_string();
        match terminal {
            Some(WorkerMessage::Done { result }) => self.update(id, |j| {
                j.state = JobState::Done;
                j.progress = 1.0;
                j.result = Some(result);
                j.finished = Some(now);
            }),
            Some(WorkerMessage::Cancelled) => self.update(id, |j| {
                j.state = JobState::Cancelled;
                j.finished = Some(now);
            }),
            Some(WorkerMessage::Failed { error }) => fail(error),
            _ => {
                let tail = log_tail(&log_path);
                fail(format!(
                    "worker exited unexpectedly ({status:?}){}",
                    if tail.is_empty() { String::new() } else { format!(": {tail}") }
                ))
            }
        }
    }
}

fn log_tail(path: &Path) -> String {
    std::fs::read_to_string(path)
        .map(|s| s.lines().rev().take(5).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join(" | "))
        .unwrap_or_default()
}

// ---- HTTP routes ----

use axum::extract::{Path as UrlPath, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};

use crate::{ApiError, AppState};

fn manager(s: &AppState) -> Result<&Arc<JobManager>, ApiError> {
    s.jobs().ok_or_else(|| ApiError(StatusCode::SERVICE_UNAVAILABLE, "background jobs are not enabled".into()))
}

async fn list_jobs(State(s): State<Arc<AppState>>) -> Result<Json<Vec<JobInfo>>, ApiError> {
    Ok(Json(manager(&s)?.list()))
}

async fn get_job(State(s): State<Arc<AppState>>, UrlPath(id): UrlPath<u64>) -> Result<Json<JobInfo>, ApiError> {
    manager(&s)?.get(id).map(Json).ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "job not found".into()))
}

async fn submit_job(State(s): State<Arc<AppState>>, Json(spec): Json<JobSpec>) -> Result<Json<JobInfo>, ApiError> {
    Ok(Json(manager(&s)?.submit(spec)))
}

async fn cancel_job(State(s): State<Arc<AppState>>, UrlPath(id): UrlPath<u64>) -> Result<Json<Value>, ApiError> {
    let ok = manager(&s)?.cancel(id);
    if ok {
        Ok(Json(serde_json::json!({ "cancelling": id })))
    } else {
        Err(ApiError(StatusCode::CONFLICT, "job is not queued or running".into()))
    }
}

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/jobs", get(list_jobs).post(submit_job))
        .route("/jobs/{id}", get(get_job))
        .route("/jobs/{id}/cancel", post(cancel_job))
}
