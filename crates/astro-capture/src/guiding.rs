//! PHD2 gating (design §4.6).
//!
//! A `GuideMonitor` (internal) follows PHD2's event stream for the duration of a run. It keeps the
//! guider's app state, whether it is settling or has lost its star, a rolling RMS, and the
//! RMS of the steps taken during the current exposure (written into the frame's header). The
//! sequencer holds light exposures while [`GuideSnapshot::hold_reason`] returns a reason.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use astro_guide::stats::{GuideRms, GuideStats};
use astro_guide::{Phd2Client, Phd2Event};
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, watch};
use tokio::task::JoinHandle;

use crate::alerts::{Alert, AlertKind, AlertLevel};
use crate::events::{Emitter, LogLevel};

/// Gating and monitoring settings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GuidingConfig {
    /// Hold light exposures while guiding is not healthy.
    pub gate: bool,
    /// Hold when the rolling total RMS exceeds this (arcsec) ...
    pub max_rms_arcsec: Option<f64>,
    /// ... for this many consecutive guide steps.
    pub rms_consecutive_steps: usize,
    /// Guide steps in the rolling RMS.
    pub rms_window: usize,
    /// Give up waiting after this long (seconds): alert and pause the sequence.
    pub gate_timeout_s: f64,
    /// Short holds (e.g. the monitor catching up with a `SettleDone`) are not reported as a
    /// state change unless they last longer than this (seconds).
    pub gate_grace_s: f64,
    /// Guide-camera pixel scale (arcsec/px); `None` asks PHD2 (`get_pixel_scale`).
    pub pixel_scale_arcsec: Option<f64>,
    /// PHD2 liveness poll (`get_app_state`) interval in seconds.
    pub heartbeat_s: f64,
}

impl Default for GuidingConfig {
    fn default() -> Self {
        Self {
            gate: true,
            max_rms_arcsec: Some(2.5),
            rms_consecutive_steps: 3,
            rms_window: 10,
            gate_timeout_s: 300.0,
            gate_grace_s: 0.25,
            pixel_scale_arcsec: None,
            heartbeat_s: 5.0,
        }
    }
}

/// Guiding statistics of one exposure (written to FITS as `GUIDERMS`, `GUIDRA`, `GUIDDEC`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct GuideSummary {
    pub rms_arcsec: Option<f64>,
    pub ra_arcsec: Option<f64>,
    pub dec_arcsec: Option<f64>,
    /// Total RMS in guide-camera pixels.
    pub rms_px: f64,
    pub steps: usize,
    /// PHD2 lost the star (or stopped guiding) at some point during the exposure.
    pub star_lost: bool,
}

impl GuideSummary {
    fn from_rms(r: Option<GuideRms>, star_lost: bool) -> Self {
        match r {
            Some(r) => Self {
                rms_arcsec: r.total_arcsec,
                ra_arcsec: r.ra_arcsec,
                dec_arcsec: r.dec_arcsec,
                rms_px: r.total_px,
                steps: r.samples,
                star_lost,
            },
            None => Self { rms_arcsec: None, ra_arcsec: None, dec_arcsec: None, rms_px: 0.0, steps: 0, star_lost },
        }
    }
}

/// What the monitor knows about the guider right now.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct GuideSnapshot {
    pub connected: bool,
    /// PHD2 app state (`"Guiding"`, `"LostLock"`, `"Paused"`, …).
    pub app_state: String,
    pub settling: bool,
    pub star_lost: bool,
    /// Rolling total RMS in arcsec (when the pixel scale is known).
    pub rms_arcsec: Option<f64>,
    /// Consecutive guide steps with the rolling RMS above the threshold.
    pub over_threshold_steps: usize,
}

impl GuideSnapshot {
    /// Why exposures must wait, or `None` when guiding is healthy.
    pub fn hold_reason(&self, cfg: &GuidingConfig) -> Option<String> {
        if !self.connected {
            return Some("PHD2 connection lost".into());
        }
        if self.star_lost || self.app_state == "LostLock" {
            return Some("guide star lost".into());
        }
        if self.app_state == "Paused" {
            return Some("guiding paused".into());
        }
        if self.app_state != "Guiding" {
            return Some(format!("guider not guiding ({})", self.app_state));
        }
        if self.settling {
            return Some("guider settling".into());
        }
        if let (Some(max), Some(rms)) = (cfg.max_rms_arcsec, self.rms_arcsec)
            && self.over_threshold_steps >= cfg.rms_consecutive_steps.max(1)
        {
            return Some(format!("guide RMS {rms:.2}″ above {max}″"));
        }
        None
    }
}

struct FrameAccum {
    stats: GuideStats,
    star_lost: bool,
}

struct Inner {
    snapshot: GuideSnapshot,
    rolling: GuideStats,
    frame: Option<FrameAccum>,
    pixel_scale: Option<f64>,
}

/// Follows a PHD2 connection for the duration of a run.
pub(crate) struct GuideMonitor {
    client: Arc<Phd2Client>,
    inner: Arc<Mutex<Inner>>,
    watch: watch::Receiver<GuideSnapshot>,
    tasks: Vec<JoinHandle<()>>,
}

impl Drop for GuideMonitor {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort();
        }
    }
}

fn lock(m: &Mutex<Inner>) -> std::sync::MutexGuard<'_, Inner> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl GuideMonitor {
    /// Subscribe to `client`, query its state and pixel scale, and start following it.
    pub async fn start(
        client: Arc<Phd2Client>,
        cfg: GuidingConfig,
        emitter: Emitter,
    ) -> Result<Self, astro_guide::GuideError> {
        // Subscribe before querying so no event between the two is missed.
        let mut events = client.subscribe();
        let app_state = client.app_state().await?;
        let pixel_scale = match cfg.pixel_scale_arcsec {
            Some(s) => Some(s),
            None => client.pixel_scale().await.unwrap_or(None),
        };
        if pixel_scale.is_none() {
            emitter.log(LogLevel::Warn, "guide pixel scale unknown: RMS is recorded in pixels only");
        }
        let snapshot = GuideSnapshot {
            connected: true,
            star_lost: app_state == "LostLock",
            app_state,
            settling: false,
            rms_arcsec: None,
            over_threshold_steps: 0,
        };
        let (tx, watch) = watch::channel(snapshot.clone());
        let inner = Arc::new(Mutex::new(Inner {
            snapshot,
            rolling: GuideStats::new(cfg.rms_window, pixel_scale),
            frame: None,
            pixel_scale,
        }));
        let tx = Arc::new(tx);

        let ev_inner = inner.clone();
        let ev_tx = tx.clone();
        let ev_cfg = cfg.clone();
        let ev_emitter = emitter.clone();
        let event_task = tokio::spawn(async move {
            loop {
                let ev = match events.recv().await {
                    Ok(ev) => ev,
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        ev_emitter.log(LogLevel::Warn, format!("guide monitor fell behind by {n} PHD2 events"));
                        continue;
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                };
                let snap = handle_event(&ev_inner, &ev, &ev_cfg, &ev_emitter);
                ev_tx.send_replace(snap);
            }
        });

        let hb_client = client.clone();
        let hb_inner = inner.clone();
        let hb_tx = tx;
        let hb_emitter = emitter;
        let period = Duration::from_secs_f64(cfg.heartbeat_s.max(0.1));
        let heartbeat = tokio::spawn(async move {
            loop {
                tokio::time::sleep(period).await;
                let reply = hb_client.app_state().await;
                let snap = {
                    let mut g = lock(&hb_inner);
                    match &reply {
                        Ok(state) => {
                            if !g.snapshot.connected {
                                hb_emitter.log(LogLevel::Info, "PHD2 connection restored");
                            }
                            g.snapshot.connected = true;
                            g.snapshot.app_state.clone_from(state);
                        }
                        Err(e) => {
                            if g.snapshot.connected {
                                hb_emitter.alert(Alert::new(
                                    AlertLevel::Critical,
                                    AlertKind::GuiderError,
                                    format!("lost contact with PHD2: {e}"),
                                ));
                            }
                            g.snapshot.connected = false;
                        }
                    }
                    g.snapshot.clone()
                };
                hb_tx.send_if_modified(|s| {
                    let changed = *s != snap;
                    *s = snap;
                    changed
                });
            }
        });

        Ok(Self { client, inner, watch, tasks: vec![event_task, heartbeat] })
    }

    pub fn client(&self) -> &Arc<Phd2Client> {
        &self.client
    }

    pub fn watch(&self) -> watch::Receiver<GuideSnapshot> {
        self.watch.clone()
    }

    pub fn snapshot(&self) -> GuideSnapshot {
        self.watch.borrow().clone()
    }

    /// Start collecting guide steps for an exposure.
    pub fn begin_frame(&self) {
        let mut g = lock(&self.inner);
        let lost = g.snapshot.star_lost || g.snapshot.app_state != "Guiding";
        let scale = g.pixel_scale;
        g.frame = Some(FrameAccum { stats: GuideStats::new(1 << 20, scale), star_lost: lost });
    }

    /// Stop collecting and summarize the exposure.
    pub fn end_frame(&self) -> Option<GuideSummary> {
        let acc = lock(&self.inner).frame.take()?;
        Some(GuideSummary::from_rms(acc.stats.rms(), acc.star_lost))
    }
}

/// Record a star loss; alert on the transition from "not lost".
fn mark_lost(g: &mut Inner, emitter: &Emitter, detail: String) {
    let first = !g.snapshot.star_lost;
    g.snapshot.star_lost = true;
    if let Some(f) = g.frame.as_mut() {
        f.star_lost = true;
    }
    if first {
        emitter.alert(Alert::new(AlertLevel::Warning, AlertKind::GuideStarLost, format!("guide star lost ({detail})")));
    }
}

fn handle_event(inner: &Mutex<Inner>, ev: &Phd2Event, cfg: &GuidingConfig, emitter: &Emitter) -> GuideSnapshot {
    let mut g = lock(inner);
    match ev {
        Phd2Event::AppState { state } => {
            g.snapshot.app_state.clone_from(state);
            match state.as_str() {
                "Guiding" => g.snapshot.star_lost = false,
                "LostLock" => mark_lost(&mut g, emitter, "PHD2 lost lock".into()),
                "Stopped" | "Looping" => g.snapshot.settling = false,
                _ => {}
            }
            if state != "Guiding"
                && let Some(f) = g.frame.as_mut()
            {
                f.star_lost = true;
            }
        }
        Phd2Event::StartGuiding => {
            g.snapshot.app_state = "Guiding".into();
            g.snapshot.star_lost = false;
            g.rolling.clear();
            g.snapshot.over_threshold_steps = 0;
        }
        Phd2Event::GuidingStopped => {
            g.snapshot.app_state = "Stopped".into();
            g.snapshot.settling = false;
        }
        Phd2Event::Paused => g.snapshot.app_state = "Paused".into(),
        Phd2Event::Resumed => g.snapshot.app_state = "Guiding".into(),
        Phd2Event::SettleBegin => g.snapshot.settling = true,
        Phd2Event::Settling { .. } => g.snapshot.settling = true,
        Phd2Event::SettleDone { status, error, .. } => {
            g.snapshot.settling = false;
            if *status != 0 {
                emitter.log(
                    LogLevel::Warn,
                    format!("PHD2 settle failed: {}", error.clone().unwrap_or_else(|| format!("status {status}"))),
                );
            }
        }
        Phd2Event::StarLost { snr, status, .. } => {
            let snr = snr.map(|s| format!("SNR {s:.1}, ")).unwrap_or_default();
            mark_lost(&mut g, emitter, format!("{snr}{}", status.clone().unwrap_or_default()));
        }
        Phd2Event::GuideStep(step) => {
            g.snapshot.star_lost = false;
            g.rolling.push(step);
            if let Some(f) = g.frame.as_mut() {
                f.stats.push(step);
            }
            let rms = g.rolling.rms().and_then(|r| r.total_arcsec);
            g.snapshot.rms_arcsec = rms;
            match (cfg.max_rms_arcsec, rms) {
                (Some(max), Some(r)) if r > max => {
                    g.snapshot.over_threshold_steps += 1;
                    if g.snapshot.over_threshold_steps == cfg.rms_consecutive_steps.max(1) {
                        emitter.alert(Alert::new(
                            AlertLevel::Warning,
                            AlertKind::GuideRms,
                            format!("guiding RMS {r:.2}″ above {max}″"),
                        ));
                    }
                }
                _ => g.snapshot.over_threshold_steps = 0,
            }
        }
        Phd2Event::Alert { message, kind } => {
            emitter.log(LogLevel::Warn, format!("PHD2 {kind}: {message}"));
        }
        _ => {}
    }
    g.snapshot.clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(app: &str) -> GuideSnapshot {
        GuideSnapshot {
            connected: true,
            app_state: app.into(),
            settling: false,
            star_lost: false,
            rms_arcsec: Some(1.0),
            over_threshold_steps: 0,
        }
    }

    #[test]
    fn hold_reasons() {
        let cfg = GuidingConfig::default();
        assert_eq!(snap("Guiding").hold_reason(&cfg), None);
        assert_eq!(snap("LostLock").hold_reason(&cfg).as_deref(), Some("guide star lost"));
        assert_eq!(snap("Paused").hold_reason(&cfg).as_deref(), Some("guiding paused"));
        assert!(snap("Stopped").hold_reason(&cfg).unwrap().contains("not guiding"));
        let s = GuideSnapshot { settling: true, ..snap("Guiding") };
        assert_eq!(s.hold_reason(&cfg).as_deref(), Some("guider settling"));
        let s = GuideSnapshot { rms_arcsec: Some(4.0), over_threshold_steps: 2, ..snap("Guiding") };
        assert_eq!(s.hold_reason(&cfg), None, "needs 3 consecutive steps");
        let s = GuideSnapshot { over_threshold_steps: 3, ..s };
        assert!(s.hold_reason(&cfg).unwrap().contains("RMS 4.00″"));
        let s = GuideSnapshot { connected: false, ..snap("Guiding") };
        assert!(s.hold_reason(&cfg).unwrap().contains("connection"));
    }
}
