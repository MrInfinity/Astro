//! Events broadcast by the sequencer and the `log.jsonl` session log.
//!
//! Each [`CaptureEvent`] serializes as the API's WebSocket envelope `{type, ts, data}`
//! (design §8), and the session log holds one such object per line, so a log can be replayed
//! into the UI.

use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use astro_core::FrameKind;
use astro_stars::FrameQuality;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use crate::alerts::{Alert, AlertThrottle};
use crate::guiding::GuideSummary;
use crate::quality::{Baseline, FrameAnalysis, RejectReason, Verdict};
use crate::state::RunnerState;

/// One event with its UTC timestamp.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CaptureEvent {
    pub ts: Timestamp,
    #[serde(flatten)]
    pub body: EventBody,
}

impl CaptureEvent {
    pub fn now(body: EventBody) -> Self {
        Self { ts: Timestamp::now(), body }
    }

    /// The envelope `type` string (`"sequence.frame"`, …).
    pub fn type_name(&self) -> &'static str {
        self.body.type_name()
    }
}

/// Event payloads, tagged with their API type names.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data")]
pub enum EventBody {
    #[serde(rename = "sequence.state")]
    SequenceState(StateChange),
    #[serde(rename = "sequence.progress")]
    SequenceProgress(Progress),
    #[serde(rename = "sequence.frame")]
    FrameCaptured(FrameRecord),
    #[serde(rename = "sequence.analyzed")]
    FrameAnalyzed(FrameAnalyzed),
    #[serde(rename = "sequence.exposure")]
    ExposureStarted(ExposureInfo),
    #[serde(rename = "sequence.pause_pending")]
    PausePending(PausePending),
    #[serde(rename = "guide.dither")]
    Dither(DitherReport),
    #[serde(rename = "alert")]
    Alert(Alert),
    #[serde(rename = "log")]
    Log(LogLine),
}

impl EventBody {
    pub fn type_name(&self) -> &'static str {
        match self {
            Self::SequenceState(_) => "sequence.state",
            Self::SequenceProgress(_) => "sequence.progress",
            Self::FrameCaptured(_) => "sequence.frame",
            Self::FrameAnalyzed(_) => "sequence.analyzed",
            Self::ExposureStarted(_) => "sequence.exposure",
            Self::PausePending(_) => "sequence.pause_pending",
            Self::Dither(_) => "guide.dither",
            Self::Alert(_) => "alert",
            Self::Log(_) => "log",
        }
    }
}

/// An exposure that has just started; clients count down from `started` + `duration_s`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExposureInfo {
    pub block: usize,
    /// 1-based frame number within the block.
    pub frame: u32,
    pub kind: astro_core::FrameKind,
    pub duration_s: f64,
    pub started: jiff::Timestamp,
}

impl ExposureInfo {
    /// Seconds left at `now` (0 once the exposure should have ended; download time not included).
    pub fn remaining_s(&self, now: jiff::Timestamp) -> f64 {
        let elapsed = now.duration_since(self.started).as_secs_f64();
        (self.duration_s - elapsed).max(0.0)
    }
}

/// A pause has been requested (takes effect before the next exposure), or the request was cancelled.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PausePending {
    pub pending: bool,
}

/// A state transition.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StateChange {
    pub state: RunnerState,
    pub previous: RunnerState,
}

/// Progress through the sequence.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Progress {
    pub sequence: String,
    pub block: usize,
    pub block_count: usize,
    pub block_name: String,
    /// 1-based number of the frame being taken (or just taken) in this block.
    pub frame: u32,
    /// Frames this block aims for, when known.
    pub of: Option<u32>,
    pub accepted: u32,
    pub rejected: u32,
    /// Seconds since the sequence started.
    pub elapsed_s: f64,
    pub block_elapsed_s: f64,
    /// Estimated seconds until the block ends, when the loop condition can tell.
    pub eta_s: Option<f64>,
}

/// Everything known about a saved frame (also written as the frame's `.json` sidecar).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FrameRecord {
    pub path: PathBuf,
    pub sidecar: PathBuf,
    pub kind: FrameKind,
    pub sequence: String,
    pub block: usize,
    pub target: Option<String>,
    /// 1-based frame number within the block.
    pub index: u32,
    /// UTC start of the exposure.
    pub utc: Timestamp,
    pub exposure_s: f64,
    /// Image size in pixels.
    #[serde(default)]
    pub width: usize,
    #[serde(default)]
    pub height: usize,
    pub iso: Option<u32>,
    pub gain: Option<f64>,
    pub guide: Option<GuideSummary>,
    pub quality: Option<FrameQuality>,
    pub median_adu: f64,
    pub accepted: bool,
    /// Human-readable rejection reasons joined with `"; "`.
    pub reason: Option<String>,
    pub reasons: Vec<RejectReason>,
}

/// Analysis result of a frame, emitted before the final `sequence.frame` record.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FrameAnalyzed {
    pub path: PathBuf,
    pub kind: FrameKind,
    pub analysis: FrameAnalysis,
    pub baseline: Option<Baseline>,
    pub verdict: Verdict,
}

/// A dither attempt.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DitherReport {
    pub amount_px: f64,
    pub ra_only: bool,
    pub ok: bool,
    pub error: Option<String>,
}

/// Log severity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Debug,
    Info,
    Warn,
    Error,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LogLine {
    pub level: LogLevel,
    pub message: String,
}

/// Appends events to `log.jsonl`, one JSON object per line, flushed per line so a crash
/// loses at most the line being written.
#[derive(Debug)]
pub struct SessionLog {
    path: PathBuf,
    out: BufWriter<File>,
}

impl SessionLog {
    pub fn open(path: impl AsRef<Path>) -> std::io::Result<Self> {
        let path = path.as_ref().to_path_buf();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        Ok(Self { path, out: BufWriter::new(file) })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn append(&mut self, event: &CaptureEvent) -> std::io::Result<()> {
        serde_json::to_writer(&mut self.out, event).map_err(std::io::Error::other)?;
        self.out.write_all(b"\n")?;
        self.out.flush()
    }

    /// Read every event back (for tests, replay and the library).
    pub fn read(path: impl AsRef<Path>) -> std::io::Result<Vec<CaptureEvent>> {
        let text = std::fs::read_to_string(path)?;
        text.lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).map_err(std::io::Error::other))
            .collect()
    }
}

/// Shared sink: broadcast + session log + alert throttling.
#[derive(Clone, Debug)]
pub(crate) struct Emitter {
    inner: Arc<EmitterInner>,
}

#[derive(Debug)]
struct EmitterInner {
    tx: broadcast::Sender<CaptureEvent>,
    log: Mutex<Option<SessionLog>>,
    throttle: Mutex<AlertThrottle>,
}

impl Emitter {
    pub fn new(capacity: usize, cooldown: std::time::Duration) -> Self {
        Self {
            inner: Arc::new(EmitterInner {
                tx: broadcast::channel(capacity.max(16)).0,
                log: Mutex::new(None),
                throttle: Mutex::new(AlertThrottle::new(cooldown)),
            }),
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<CaptureEvent> {
        self.inner.tx.subscribe()
    }

    /// Start logging to `log` (replacing any previous log).
    pub fn set_log(&self, log: Option<SessionLog>) {
        *self.inner.log.lock().unwrap_or_else(|e| e.into_inner()) = log;
    }

    pub fn emit(&self, body: EventBody) {
        let event = CaptureEvent::now(body);
        {
            let mut log = self.inner.log.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(l) = log.as_mut()
                && let Err(e) = l.append(&event)
            {
                tracing::warn!("cannot write session log {}: {e}", l.path().display());
            }
        }
        // No receivers is fine.
        let _ = self.inner.tx.send(event);
    }

    /// Emit an alert unless throttled; returns whether it was delivered.
    pub fn alert(&self, alert: Alert) -> bool {
        let admitted = self.inner.throttle.lock().unwrap_or_else(|e| e.into_inner()).admit(&alert, Instant::now());
        if admitted {
            tracing::warn!(kind = alert.kind.as_str(), "alert: {}", alert.message);
            self.emit(EventBody::Alert(alert));
        }
        admitted
    }

    pub fn log(&self, level: LogLevel, message: impl Into<String>) {
        let message = message.into();
        match level {
            LogLevel::Debug => tracing::debug!("{message}"),
            LogLevel::Info => tracing::info!("{message}"),
            LogLevel::Warn => tracing::warn!("{message}"),
            LogLevel::Error => tracing::error!("{message}"),
        }
        self.emit(EventBody::Log(LogLine { level, message }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alerts::{AlertKind, AlertLevel};

    #[test]
    fn envelope_shape_and_round_trip() {
        let ev = CaptureEvent {
            ts: "2026-12-20T03:00:00Z".parse().unwrap(),
            body: EventBody::Log(LogLine { level: LogLevel::Info, message: "hello".into() }),
        };
        let v: serde_json::Value = serde_json::to_value(&ev).unwrap();
        assert_eq!(v["type"], "log");
        assert_eq!(v["ts"], "2026-12-20T03:00:00Z");
        assert_eq!(v["data"]["message"], "hello");
        let back: CaptureEvent = serde_json::from_value(v).unwrap();
        assert_eq!(back, ev);
        assert_eq!(back.type_name(), "log");
    }

    #[test]
    fn emitter_logs_broadcasts_and_throttles() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log.jsonl");
        let em = Emitter::new(64, std::time::Duration::from_secs(60));
        let mut rx = em.subscribe();
        em.set_log(Some(SessionLog::open(&path).unwrap()));
        em.log(LogLevel::Info, "one");
        assert!(em.alert(Alert::new(AlertLevel::Warning, AlertKind::Clouds, "clouds")));
        assert!(!em.alert(Alert::new(AlertLevel::Warning, AlertKind::Clouds, "clouds again")));
        em.set_log(None);
        let events = SessionLog::read(&path).unwrap();
        assert_eq!(events.iter().map(CaptureEvent::type_name).collect::<Vec<_>>(), ["log", "alert"]);
        assert_eq!(rx.try_recv().unwrap().type_name(), "log");
        assert_eq!(rx.try_recv().unwrap().type_name(), "alert");
        assert!(rx.try_recv().is_err());
    }
}
