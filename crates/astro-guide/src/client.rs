//! PHD2 event-server client.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpStream, ToSocketAddrs};
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::{GuideError, Phd2Event, Result};

/// Settling criteria, in PHD2's own terms: the guide error must stay below `pixels`
/// (guide-camera pixels) for `time` seconds, within `timeout` seconds overall.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Settle {
    pub pixels: f64,
    pub time: f64,
    pub timeout: f64,
}

impl Default for Settle {
    fn default() -> Self {
        Self { pixels: 1.5, time: 10.0, timeout: 60.0 }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct SettleOutcome {
    pub total_frames: u64,
    pub dropped_frames: u64,
}

type Reply = Result<Value>;
type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Reply>>>>;

const CALL_TIMEOUT: Duration = Duration::from_secs(15);

/// Connection to one PHD2 instance.
pub struct Phd2Client {
    out: mpsc::UnboundedSender<String>,
    pending: Pending,
    next_id: AtomicU64,
    events: broadcast::Sender<Phd2Event>,
    connected: tokio::sync::watch::Receiver<bool>,
    tasks: [JoinHandle<()>; 2],
}

impl Drop for Phd2Client {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort();
        }
    }
}

fn lock(p: &Pending) -> std::sync::MutexGuard<'_, HashMap<u64, oneshot::Sender<Reply>>> {
    p.lock().unwrap_or_else(|e| e.into_inner())
}

impl Phd2Client {
    /// Connect to PHD2's event server (e.g. `"127.0.0.1:4400"`).
    pub async fn connect(addr: impl ToSocketAddrs) -> Result<Self> {
        let stream = TcpStream::connect(addr).await.map_err(GuideError::Connect)?;
        stream.set_nodelay(true).ok();
        let (read, mut write) = stream.into_split();
        let (out, mut out_rx) = mpsc::unbounded_channel::<String>();
        let pending: Pending = Arc::default();
        let (events, _) = broadcast::channel(1024);

        let writer = tokio::spawn(async move {
            while let Some(mut line) = out_rx.recv().await {
                line.push_str("\r\n");
                if write.write_all(line.as_bytes()).await.is_err() {
                    break;
                }
            }
        });

        let (connected_tx, connected) = tokio::sync::watch::channel(true);
        let reader_pending = pending.clone();
        let reader_events = events.clone();
        let reader = tokio::spawn(async move {
            let mut lines = BufReader::new(read).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let Ok(v) = serde_json::from_str::<Value>(&line) else {
                    tracing::warn!("PHD2 sent invalid JSON: {line}");
                    continue;
                };
                if let Some(ev) = Phd2Event::parse(&v) {
                    let _ = reader_events.send(ev);
                } else if let Some(id) = v.get("id").and_then(Value::as_u64) {
                    let reply = match v.get("error") {
                        Some(e) => Err(GuideError::Rpc {
                            code: e.get("code").and_then(Value::as_i64).unwrap_or(-1),
                            message: e.get("message").and_then(Value::as_str).unwrap_or("").to_owned(),
                        }),
                        None => Ok(v.get("result").cloned().unwrap_or(Value::Null)),
                    };
                    if let Some(tx) = lock(&reader_pending).remove(&id) {
                        let _ = tx.send(reply);
                    }
                }
            }
            // Connection closed: fail every outstanding call and tell watchers.
            lock(&reader_pending).clear();
            let _ = connected_tx.send(false);
        });

        Ok(Self { out, pending, next_id: AtomicU64::new(1), events, connected, tasks: [reader, writer] })
    }

    /// Whether the TCP connection to PHD2 is still open.
    pub fn is_connected(&self) -> bool {
        *self.connected.borrow()
    }

    /// Watch the connection: the value turns `false` (once) when PHD2 goes away.
    pub fn watch_connection(&self) -> tokio::sync::watch::Receiver<bool> {
        self.connected.clone()
    }

    /// Receive every event from now on.
    pub fn subscribe(&self) -> broadcast::Receiver<Phd2Event> {
        self.events.subscribe()
    }

    /// Raw JSON-RPC call.
    pub async fn call(&self, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        lock(&self.pending).insert(id, tx);
        let msg = json!({ "method": method, "params": params, "id": id }).to_string();
        if self.out.send(msg).is_err() {
            lock(&self.pending).remove(&id);
            return Err(GuideError::Disconnected);
        }
        match tokio::time::timeout(CALL_TIMEOUT, rx).await {
            Err(_) => {
                lock(&self.pending).remove(&id);
                Err(GuideError::Timeout(method.to_owned()))
            }
            Ok(Err(_)) => Err(GuideError::Disconnected),
            Ok(Ok(reply)) => reply,
        }
    }

    /// `"Stopped"`, `"Selected"`, `"Calibrating"`, `"Guiding"`, `"LostLock"`, `"Paused"` or `"Looping"`.
    pub async fn app_state(&self) -> Result<String> {
        let v = self.call("get_app_state", json!([])).await?;
        v.as_str().map(str::to_owned).ok_or_else(|| GuideError::Protocol(format!("get_app_state returned {v}")))
    }

    /// Guide-camera pixel scale in arcsec/px, if PHD2 knows it.
    pub async fn pixel_scale(&self) -> Result<Option<f64>> {
        Ok(self.call("get_pixel_scale", json!([])).await?.as_f64())
    }

    pub async fn stop_capture(&self) -> Result<()> {
        self.call("stop_capture", json!([])).await.map(|_| ())
    }

    pub async fn set_paused(&self, paused: bool) -> Result<()> {
        self.call("set_paused", json!([paused])).await.map(|_| ())
    }

    /// Start (or continue) guiding and wait until PHD2 reports it has settled.
    pub async fn guide_and_settle(&self, settle: Settle, recalibrate: bool) -> Result<SettleOutcome> {
        let mut rx = self.subscribe();
        self.call("guide", json!({ "settle": settle, "recalibrate": recalibrate })).await?;
        wait_settle(&mut rx, settle.timeout).await
    }

    /// Dither by up to `amount` guide pixels (RA only for star trackers) and wait for settling.
    pub async fn dither_and_settle(&self, amount: f64, ra_only: bool, settle: Settle) -> Result<SettleOutcome> {
        let mut rx = self.subscribe();
        self.call("dither", json!({ "amount": amount, "raOnly": ra_only, "settle": settle })).await?;
        wait_settle(&mut rx, settle.timeout).await
    }
}

async fn wait_settle(rx: &mut broadcast::Receiver<Phd2Event>, timeout_s: f64) -> Result<SettleOutcome> {
    // PHD2 enforces the timeout itself; allow some slack before giving up on it.
    let deadline = tokio::time::Instant::now() + Duration::from_secs_f64(timeout_s.max(0.0) + 10.0);
    loop {
        let ev = match tokio::time::timeout_at(deadline, rx.recv()).await {
            Err(_) => return Err(GuideError::Timeout("SettleDone".into())),
            Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
            Ok(Err(broadcast::error::RecvError::Closed)) => return Err(GuideError::Disconnected),
            Ok(Ok(ev)) => ev,
        };
        if let Phd2Event::SettleDone { status, error, total_frames, dropped_frames } = ev {
            return if status == 0 {
                Ok(SettleOutcome { total_frames, dropped_frames })
            } else {
                Err(GuideError::SettleFailed(error.unwrap_or_else(|| format!("status {status}"))))
            };
        }
    }
}
