//! The sequence runner: a tokio task driving the [`RunnerState`] machine.
//!
//! [`Sequencer`] is the handle. [`Sequencer::start`] spawns a run; [`pause`](Sequencer::pause),
//! [`resume`](Sequencer::resume), [`abort`](Sequencer::abort) and
//! [`skip_block`](Sequencer::skip_block) act on it from any task:
//!
//! * **pause** takes effect at the next safe point (before the next exposure); the exposure in
//!   progress completes and is saved.
//! * **resume** leaves `paused` / `waiting_for_user`, or cancels a pending pause.
//! * **abort** cancels the exposure in progress through its `CancellationToken` and ends the
//!   run as `finished { outcome: aborted }`; the cancelled frame is discarded.
//! * **skip_block** cancels the current block (including its exposure or wait) and continues
//!   with the next one; during preconditions it skips the wait.
//!
//! The exposure loop for one light frame: user pause → system checks (disk, battery) → PHD2
//! gate → expose → save FITS → analyze (blocking pool) → auto-reject against the rolling
//! baseline → sidecar + events + alerts → loop condition → triggers (dither).

use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use astro_core::{FrameKind, U16_SCALE};
use astro_devices::{CapturedFrame, DeviceError, ExposureRequest, Mount};
use astro_guide::{GuideError, Phd2Client};
use astro_io::{SampleFormat, WriteOptions};
use astro_stars::DetectOptions;
use jiff::Timestamp;
use tokio::sync::{broadcast, watch};
use tokio_util::sync::CancellationToken;

use crate::CaptureError;
use crate::alerts::{Alert, AlertConfig, AlertKind, AlertLevel, DewDetector, StdSystemProbe, SystemProbe};
use crate::condition::{
    Condition, ConditionContext, ConditionRegistry, ConditionStatus, DitherEveryN, NoSky, SkyProvider, Trigger,
    TriggerAction, TriggerContext, TriggerFactory,
};
use crate::events::{
    CaptureEvent, DitherReport, Emitter, EventBody, ExposureInfo, FrameAnalyzed, FrameRecord, LogLevel, PausePending,
    Progress, SessionLog, StateChange,
};
use crate::guiding::{GuideMonitor, GuideSummary, GuidingConfig};
use crate::quality::{RejectRules, RollingBaseline, Verdict, analyze_frame, judge};
use crate::sequence::{
    Block, CalibrationBlock, DitherSpec, ExposeSpec, GuideStartSpec, Instruction, Sequence, TargetBlock, WaitSpec,
};
use crate::state::{Outcome, RunnerState};
use crate::storage::{self, HeaderInfo};

/// The devices a sequence runs on. The camera must already be connected.
#[derive(Clone)]
pub struct Rig {
    pub camera: Arc<dyn astro_devices::Camera>,
    /// Used for its capabilities (RA-only dithers on star trackers).
    pub mount: Option<Arc<dyn Mount>>,
    /// PHD2; `None` runs unguided (no gating, dithers skipped).
    pub guider: Option<Arc<Phd2Client>>,
}

/// Sequencer settings that are not part of a sequence.
#[derive(Clone)]
pub struct SequencerConfig {
    /// Session folder: frames go to `<out>/<kind>s/`, the event log to `<out>/log.jsonl`.
    pub output_dir: PathBuf,
    pub guiding: GuidingConfig,
    pub alerts: AlertConfig,
    /// Star detection settings for live analysis.
    pub detect: DetectOptions,
    pub sky: Arc<dyn SkyProvider>,
    pub probe: Arc<dyn SystemProbe>,
    /// Builds loop conditions and preconditions (register plugin conditions here).
    pub conditions: ConditionRegistry,
    /// Extra triggers attached to every target block.
    pub triggers: Vec<TriggerFactory>,
    /// How often unmet preconditions are re-evaluated (seconds).
    pub precondition_poll_s: f64,
    /// Consecutive failed exposures (other than disconnects) before pausing.
    pub max_exposure_failures: u32,
    /// Delay before retrying a failed exposure (seconds).
    pub retry_delay_s: f64,
    /// Capacity of the event broadcast channel.
    pub event_capacity: usize,
}

impl SequencerConfig {
    /// Defaults with the real system probe and no sky information.
    pub fn new(output_dir: impl Into<PathBuf>) -> Self {
        Self {
            output_dir: output_dir.into(),
            guiding: GuidingConfig::default(),
            alerts: AlertConfig::default(),
            detect: DetectOptions::default(),
            sky: Arc::new(NoSky),
            probe: Arc::new(StdSystemProbe),
            conditions: ConditionRegistry::new(),
            triggers: Vec::new(),
            precondition_poll_s: 30.0,
            max_exposure_failures: 3,
            retry_delay_s: 2.0,
            event_capacity: 4096,
        }
    }
}

impl std::fmt::Debug for SequencerConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SequencerConfig")
            .field("output_dir", &self.output_dir)
            .field("guiding", &self.guiding)
            .field("alerts", &self.alerts)
            .field("detect", &self.detect)
            .field("conditions", &self.conditions)
            .field("triggers", &self.triggers.len())
            .finish_non_exhaustive()
    }
}

struct Tokens {
    run: CancellationToken,
    block: CancellationToken,
}

struct Shared {
    rig: Rig,
    config: SequencerConfig,
    emitter: Emitter,
    state: watch::Sender<RunnerState>,
    pause_requested: AtomicBool,
    exposure: Mutex<Option<ExposureInfo>>,
    resume: watch::Sender<u64>,
    tokens: Mutex<Tokens>,
    start_lock: Mutex<()>,
}

impl Shared {
    fn state(&self) -> RunnerState {
        self.state.borrow().clone()
    }

    fn tokens(&self) -> std::sync::MutexGuard<'_, Tokens> {
        self.tokens.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Move to `next` if `allowed(current)` and the transition table permits it.
    fn transition_if(&self, allowed: impl FnOnce(&RunnerState) -> bool, next: RunnerState) -> bool {
        let mut previous = None;
        self.state.send_if_modified(|s| {
            if allowed(s) && s.can_transition_to(&next) && *s != next {
                previous = Some(std::mem::replace(s, next.clone()));
                true
            } else {
                false
            }
        });
        match previous {
            Some(previous) => {
                self.emitter.emit(EventBody::SequenceState(StateChange { state: next, previous }));
                true
            }
            None => false,
        }
    }

    fn transition(&self, next: RunnerState) -> bool {
        self.transition_if(|_| true, next)
    }
}

/// Handle to the capture sequencer. Cheap to clone; all clones control the same runner.
#[derive(Clone)]
pub struct Sequencer {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for Sequencer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sequencer").field("state", &self.shared.state()).finish_non_exhaustive()
    }
}

impl Sequencer {
    pub fn new(rig: Rig, config: SequencerConfig) -> Self {
        let emitter = Emitter::new(config.event_capacity, Duration::from_secs_f64(config.alerts.cooldown_s.max(0.0)));
        let run = CancellationToken::new();
        let block = run.child_token();
        Self {
            shared: Arc::new(Shared {
                rig,
                config,
                emitter,
                state: watch::Sender::new(RunnerState::Idle),
                pause_requested: AtomicBool::new(false),
                exposure: Mutex::new(None),
                resume: watch::Sender::new(0),
                tokens: Mutex::new(Tokens { run, block }),
                start_lock: Mutex::new(()),
            }),
        }
    }

    /// Receive every event from now on.
    pub fn subscribe(&self) -> broadcast::Receiver<CaptureEvent> {
        self.shared.emitter.subscribe()
    }

    pub fn state(&self) -> RunnerState {
        self.shared.state()
    }

    /// A pause has been requested and takes effect before the next exposure.
    pub fn pause_pending(&self) -> bool {
        self.shared.pause_requested.load(Ordering::SeqCst)
            && matches!(self.shared.state(), RunnerState::Running { .. } | RunnerState::WaitingForGuider { .. })
    }

    /// The exposure in progress, if any.
    pub fn exposure(&self) -> Option<ExposureInfo> {
        self.shared.exposure.lock().unwrap().clone()
    }

    pub fn watch_state(&self) -> watch::Receiver<RunnerState> {
        self.shared.state.subscribe()
    }

    pub fn config(&self) -> &SequencerConfig {
        &self.shared.config
    }

    /// Path of the session log.
    pub fn log_path(&self) -> PathBuf {
        self.shared.config.output_dir.join("log.jsonl")
    }

    fn invalid(&self, command: &'static str) -> CaptureError {
        CaptureError::InvalidState { command, state: self.state().name() }
    }

    /// Validate `sequence` and start running it on a new tokio task. Allowed when idle,
    /// finished or failed. Must be called from within a Tokio runtime.
    pub fn start(&self, sequence: Sequence) -> Result<(), CaptureError> {
        sequence.validate().map_err(CaptureError::InvalidSequence)?;
        let sh = &self.shared;
        let reg = &sh.config.conditions;
        let mut errs = Vec::new();
        for c in &sequence.preconditions {
            if let Err(e) = reg.build(c) {
                errs.push(format!("precondition: {e}"));
            }
        }
        for b in &sequence.blocks {
            if let Block::Target(t) = b
                && let Err(e) = reg.build(&t.loop_until)
            {
                errs.push(format!("target {}: {e}", t.name));
            }
        }
        if !errs.is_empty() {
            return Err(CaptureError::InvalidSequence(errs));
        }

        let _guard = sh.start_lock.lock().unwrap_or_else(|e| e.into_inner());
        if !sh.state().can_start() {
            return Err(self.invalid("start"));
        }
        let log = SessionLog::open(self.log_path())?;
        sh.emitter.set_log(Some(log));
        let run = CancellationToken::new();
        let block = run.child_token();
        *sh.tokens() = Tokens { run: run.clone(), block: block.clone() };
        sh.pause_requested.store(false, Ordering::SeqCst);
        let first = RunnerState::Running {
            block: 0,
            block_name: "starting".into(),
            instruction: 0,
            activity: format!("starting sequence {}", sequence.name),
        };
        if !sh.transition_if(RunnerState::can_start, first) {
            sh.emitter.set_log(None);
            return Err(self.invalid("start"));
        }
        let ra_only_default = sh.rig.mount.as_ref().is_some_and(|m| m.capabilities().ra_only);
        let runner = Run {
            sh: sh.clone(),
            seq: sequence,
            run_token: run,
            block_token: block,
            started: Instant::now(),
            monitor: None,
            guiding: false,
            ra_only_default,
            pos: Position::default(),
            dew: dew_detector(&sh.config.alerts),
            reject_streak: 0,
            exposure_failures: 0,
            totals: (0, 0),
        };
        tokio::spawn(runner.run_to_end());
        Ok(())
    }

    /// Pause before the next exposure (the one in progress completes).
    pub fn pause(&self) -> Result<(), CaptureError> {
        let sh = &self.shared;
        match sh.state() {
            RunnerState::Running { .. } | RunnerState::WaitingForGuider { .. } => {
                sh.pause_requested.store(true, Ordering::SeqCst);
                sh.emitter.emit(EventBody::PausePending(PausePending { pending: true }));
                sh.emitter.log(LogLevel::Info, "pause requested: takes effect before the next exposure");
                Ok(())
            }
            _ => Err(self.invalid("pause")),
        }
    }

    /// Continue after a pause or a user prompt, or cancel a pending pause.
    pub fn resume(&self) -> Result<(), CaptureError> {
        let sh = &self.shared;
        match sh.state() {
            RunnerState::Paused { .. } | RunnerState::WaitingForUser { .. } => {
                sh.pause_requested.store(false, Ordering::SeqCst);
                sh.resume.send_modify(|v| *v += 1);
                sh.emitter.log(LogLevel::Info, "resume requested");
                Ok(())
            }
            RunnerState::Running { .. } | RunnerState::WaitingForGuider { .. }
                if sh.pause_requested.swap(false, Ordering::SeqCst) =>
            {
                sh.emitter.emit(EventBody::PausePending(PausePending { pending: false }));
                sh.emitter.log(LogLevel::Info, "pending pause cancelled");
                Ok(())
            }
            _ => Err(self.invalid("resume")),
        }
    }

    /// Stop the run now, cancelling the exposure in progress.
    pub fn abort(&self) -> Result<(), CaptureError> {
        let sh = &self.shared;
        if !sh.transition_if(RunnerState::is_active, RunnerState::Stopping) {
            return Err(self.invalid("abort"));
        }
        sh.emitter.log(LogLevel::Warn, "abort requested");
        sh.tokens().run.cancel();
        Ok(())
    }

    /// Abandon the current block and continue with the next.
    pub fn skip_block(&self) -> Result<(), CaptureError> {
        let sh = &self.shared;
        if !sh.state().is_active() {
            return Err(self.invalid("skip_block"));
        }
        sh.emitter.log(LogLevel::Info, "skip block requested");
        sh.tokens().block.cancel();
        Ok(())
    }

    /// Wait until the current run has ended (immediately when nothing is running).
    pub async fn finished(&self) -> RunnerState {
        let mut rx = self.shared.state.subscribe();
        let r = rx.wait_for(|s| s.is_terminal() || *s == RunnerState::Idle).await;
        match r {
            Ok(s) => s.clone(),
            Err(_) => self.state(),
        }
    }
}

fn dew_detector(a: &AlertConfig) -> DewDetector {
    DewDetector::new(a.dew_window, a.dew_min_hfr_rise, a.dew_min_star_drop)
}

/// Why a step stopped early.
#[derive(Debug)]
enum Interrupt {
    Aborted,
    Skipped,
    Fatal(String),
}

type Step<T = ()> = Result<T, Interrupt>;

#[derive(Clone, Debug, Default)]
struct Position {
    block: usize,
    block_name: String,
    instruction: usize,
    activity: String,
}

impl Position {
    fn state(&self) -> RunnerState {
        RunnerState::Running {
            block: self.block,
            block_name: self.block_name.clone(),
            instruction: self.instruction,
            activity: self.activity.clone(),
        }
    }
}

/// Per-block bookkeeping.
struct BlockCtx {
    index: usize,
    name: String,
    target: Option<String>,
    ra_dec: Option<(f64, f64)>,
    rules: RejectRules,
    baseline: RollingBaseline,
    until: Option<Box<dyn Condition>>,
    goal: Option<u32>,
    triggers: Vec<Box<dyn Trigger>>,
    started: Instant,
    total: u32,
    accepted: u32,
    rejected: u32,
    last_accepted: bool,
    warned_unknown: bool,
}

impl BlockCtx {
    fn new(index: usize, name: String, rules: RejectRules) -> Self {
        Self {
            index,
            name,
            target: None,
            ra_dec: None,
            baseline: RollingBaseline::new(rules.baseline_frames),
            rules,
            until: None,
            goal: None,
            triggers: Vec::new(),
            started: Instant::now(),
            total: 0,
            accepted: 0,
            rejected: 0,
            last_accepted: false,
            warned_unknown: false,
        }
    }

    fn mean_frame_s(&self) -> Option<f64> {
        (self.total > 0).then(|| self.started.elapsed().as_secs_f64() / f64::from(self.total))
    }

    fn condition_ctx<'a>(&self, sky: &'a dyn SkyProvider) -> ConditionContext<'a> {
        ConditionContext {
            now: Timestamp::now(),
            sky,
            target: self.ra_dec,
            block_elapsed: self.started.elapsed(),
            frames_accepted: self.accepted,
            frames_total: self.total,
            mean_frame_s: self.mean_frame_s(),
        }
    }
}

struct Run {
    sh: Arc<Shared>,
    seq: Sequence,
    run_token: CancellationToken,
    block_token: CancellationToken,
    started: Instant,
    monitor: Option<GuideMonitor>,
    /// Guiding is expected (started by us or already running at start).
    guiding: bool,
    ra_only_default: bool,
    pos: Position,
    dew: DewDetector,
    reject_streak: u32,
    exposure_failures: u32,
    /// (accepted, rejected) over the whole run.
    totals: (u32, u32),
}

fn fmt_bytes(b: u64) -> String {
    let gib = b as f64 / f64::from(1u32 << 30);
    if gib >= 1.0 { format!("{gib:.1} GiB") } else { format!("{:.0} MiB", b as f64 / f64::from(1u32 << 20)) }
}

impl Run {
    fn emitter(&self) -> &Emitter {
        &self.sh.emitter
    }

    fn log(&self, level: LogLevel, msg: impl Into<String>) {
        self.sh.emitter.log(level, msg);
    }

    fn alert(&self, level: AlertLevel, kind: AlertKind, msg: impl Into<String>) {
        self.sh.emitter.alert(Alert::new(level, kind, msg));
    }

    /// Run `fut` unless the run is aborted or the block skipped first.
    async fn guarded<F: Future>(&self, fut: F) -> Step<F::Output> {
        tokio::select! {
            biased;
            _ = self.run_token.cancelled() => Err(Interrupt::Aborted),
            _ = self.block_token.cancelled() => Err(Interrupt::Skipped),
            v = fut => Ok(v),
        }
    }

    fn interruption(&self) -> Option<Interrupt> {
        if self.run_token.is_cancelled() {
            Some(Interrupt::Aborted)
        } else if self.block_token.is_cancelled() {
            Some(Interrupt::Skipped)
        } else {
            None
        }
    }

    fn new_block_token(&mut self) {
        self.block_token = self.run_token.child_token();
        self.sh.tokens().block = self.block_token.clone();
    }

    fn set_position(&mut self, block: usize, block_name: String, instruction: usize, activity: String) {
        self.pos = Position { block, block_name, instruction, activity };
        self.sh.transition(self.pos.state());
    }

    fn set_activity(&mut self, activity: impl Into<String>) {
        self.pos.activity = activity.into();
        self.sh.transition(self.pos.state());
    }

    fn restore_running(&self) {
        self.sh.transition(self.pos.state());
    }

    async fn run_to_end(mut self) {
        let result = self.execute().await;
        // Stop following PHD2 (guiding itself is left as it is).
        self.monitor = None;
        let (accepted, rejected) = self.totals;
        let summary = format!("{} frames ({accepted} accepted, {rejected} rejected)", accepted + rejected);
        let sh = self.sh.clone();
        match result {
            Ok(()) | Err(Interrupt::Skipped) => {
                self.alert(
                    AlertLevel::Info,
                    AlertKind::SequenceFinished,
                    format!("sequence '{}' finished: {summary}", self.seq.name),
                );
                sh.transition(RunnerState::Finished { outcome: Outcome::Completed });
            }
            Err(Interrupt::Aborted) => {
                self.log(LogLevel::Warn, format!("sequence '{}' aborted after {summary}", self.seq.name));
                sh.transition(RunnerState::Stopping);
                sh.transition(RunnerState::Finished { outcome: Outcome::Aborted });
            }
            Err(Interrupt::Fatal(error)) => {
                self.alert(
                    AlertLevel::Critical,
                    AlertKind::SequenceFailed,
                    format!("sequence '{}' failed: {error}", self.seq.name),
                );
                sh.transition(RunnerState::Failed { error });
            }
        }
        sh.pause_requested.store(false, Ordering::SeqCst);
        sh.emitter.set_log(None);
    }

    async fn execute(&mut self) -> Step {
        self.log(
            LogLevel::Info,
            format!(
                "sequence '{}' started: {} blocks, output {}",
                self.seq.name,
                self.seq.blocks.len(),
                self.sh.config.output_dir.display()
            ),
        );
        self.setup_guider().await;
        match self.wait_preconditions().await {
            Err(Interrupt::Skipped) => self.log(LogLevel::Info, "preconditions skipped"),
            other => other?,
        }
        let blocks = self.seq.blocks.clone();
        for (i, block) in blocks.iter().enumerate() {
            self.new_block_token();
            self.set_position(i, block.label(), 0, block.label());
            match self.run_block(i, block).await {
                Ok(()) => {}
                Err(Interrupt::Skipped) => {
                    self.restore_running();
                    self.log(LogLevel::Info, format!("block {i} ({}) skipped", block.label()));
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    async fn setup_guider(&mut self) {
        let Some(client) = self.sh.rig.guider.clone() else {
            self.log(LogLevel::Info, "no guider configured: unguided session");
            return;
        };
        match GuideMonitor::start(client, self.sh.config.guiding.clone(), self.sh.emitter.clone()).await {
            Ok(m) => {
                let state = m.snapshot().app_state;
                self.guiding = state == "Guiding";
                self.log(LogLevel::Info, format!("PHD2 connected ({state})"));
                self.monitor = Some(m);
            }
            Err(e) => self.alert(
                AlertLevel::Warning,
                AlertKind::GuiderError,
                format!("PHD2 not available ({e}): continuing unguided"),
            ),
        }
    }

    async fn wait_preconditions(&mut self) -> Step {
        if self.seq.preconditions.is_empty() {
            return Ok(());
        }
        let conds: Vec<Box<dyn Condition>> = self
            .seq
            .preconditions
            .iter()
            .map(|c| self.sh.config.conditions.build(c))
            .collect::<Result<_, _>>()
            .map_err(Interrupt::Fatal)?;
        let target = self.seq.first_target_coords();
        let mut warned = vec![false; conds.len()];
        let poll = Duration::from_secs_f64(self.sh.config.precondition_poll_s.max(0.01));
        self.pos = Position { block: 0, block_name: "preconditions".into(), ..Position::default() };
        loop {
            let ctx = ConditionContext {
                now: Timestamp::now(),
                sky: self.sh.config.sky.as_ref(),
                target,
                block_elapsed: Duration::ZERO,
                frames_accepted: 0,
                frames_total: 0,
                mean_frame_s: None,
            };
            let mut pending = Vec::new();
            for (i, c) in conds.iter().enumerate() {
                match c.evaluate(&ctx) {
                    ConditionStatus::Met => {}
                    ConditionStatus::NotMet => pending.push(c.describe()),
                    ConditionStatus::Unknown(why) => {
                        if !std::mem::replace(&mut warned[i], true) {
                            self.log(
                                LogLevel::Warn,
                                format!("cannot evaluate precondition '{}' ({why}): treating it as met", c.describe()),
                            );
                        }
                    }
                }
            }
            if pending.is_empty() {
                return Ok(());
            }
            self.set_activity(format!("waiting for {}", pending.join(", ")));
            self.guarded(tokio::time::sleep(poll)).await?;
        }
    }

    async fn run_block(&mut self, i: usize, block: &Block) -> Step {
        match block {
            Block::Target(t) => self.run_target(i, t).await,
            Block::Calibration(c) => self.run_calibration(i, c).await,
            Block::Expose(e) => {
                let mut b = BlockCtx::new(i, block.label(), RejectRules::default());
                b.goal = Some(e.count);
                self.expose_n(&mut b, e).await
            }
            Block::Wait(w) => self.wait(w).await,
            Block::GuideStart(g) => self.guide_start(g).await,
            Block::GuideStop => self.guide_stop().await,
            Block::Dither(d) => self.dither(d).await,
            Block::Prompt(p) => self.wait_for_user(&p.message).await,
        }
    }

    async fn run_instruction(&mut self, b: &mut BlockCtx, ins: &Instruction) -> Step {
        match ins {
            Instruction::Expose(e) => self.expose_n(b, e).await,
            Instruction::Wait(w) => self.wait(w).await,
            Instruction::GuideStart(g) => self.guide_start(g).await,
            Instruction::GuideStop => self.guide_stop().await,
            Instruction::Dither(d) => self.dither(d).await,
            Instruction::Prompt(p) => self.wait_for_user(&p.message).await,
        }
    }

    /// The loop condition of a target block holds.
    fn loop_done(&self, b: &mut BlockCtx) -> bool {
        let Some(c) = &b.until else { return false };
        match c.evaluate(&b.condition_ctx(self.sh.config.sky.as_ref())) {
            ConditionStatus::Met => true,
            ConditionStatus::NotMet => false,
            ConditionStatus::Unknown(why) => {
                if !std::mem::replace(&mut b.warned_unknown, true) {
                    self.log(LogLevel::Warn, format!("cannot evaluate '{}' ({why}): looping on", c.describe()));
                }
                false
            }
        }
    }

    async fn run_target(&mut self, i: usize, t: &TargetBlock) -> Step {
        let until = self.sh.config.conditions.build(&t.loop_until).map_err(Interrupt::Fatal)?;
        let mut b = BlockCtx::new(i, format!("target {}", t.name), t.auto_reject.clone());
        b.target = Some(t.name.clone());
        b.ra_dec = t.ra_deg.zip(t.dec_deg);
        b.goal = until.frame_goal();
        if let Some(d) = &t.dither {
            b.triggers.push(Box::new(DitherEveryN { every_n: d.every_n, spec: d.spec() }));
        }
        for factory in &self.sh.config.triggers {
            if let Some(tr) = factory(t) {
                b.triggers.push(tr);
            }
        }
        let triggers: Vec<String> = b.triggers.iter().map(|t| t.describe()).collect();
        self.log(
            LogLevel::Info,
            format!("target {}: loop until {}; triggers: [{}]", t.name, until.describe(), triggers.join(", ")),
        );
        b.until = Some(until);
        self.dew.clear();
        self.reject_streak = 0;

        'outer: loop {
            if self.loop_done(&mut b) {
                break;
            }
            for (j, ins) in t.instructions.iter().enumerate() {
                self.set_position(i, b.name.clone(), j, ins.label());
                let Instruction::Expose(e) = ins else {
                    self.run_instruction(&mut b, ins).await?;
                    continue;
                };
                for _ in 0..e.count {
                    if self.loop_done(&mut b) {
                        break 'outer;
                    }
                    self.capture(&mut b, e).await?;
                    if self.loop_done(&mut b) {
                        break 'outer;
                    }
                    if e.kind == FrameKind::Light {
                        self.run_triggers(&mut b).await?;
                    }
                }
            }
        }
        self.log(LogLevel::Info, format!("target {} done: {} accepted, {} rejected", t.name, b.accepted, b.rejected));
        Ok(())
    }

    async fn run_calibration(&mut self, i: usize, c: &CalibrationBlock) -> Step {
        if let Some(prompt) = &c.prompt {
            self.wait_for_user(prompt).await?;
        }
        let spec = ExposeSpec { kind: c.kind, exposure_s: c.exposure_s, iso: c.iso, gain: c.gain, count: c.count };
        let mut b = BlockCtx::new(i, self.pos.block_name.clone(), RejectRules::default());
        b.goal = Some(c.count);
        self.set_activity(spec.describe());
        self.expose_n(&mut b, &spec).await
    }

    async fn expose_n(&mut self, b: &mut BlockCtx, e: &ExposeSpec) -> Step {
        for _ in 0..e.count {
            self.capture(b, e).await?;
        }
        Ok(())
    }

    async fn run_triggers(&mut self, b: &mut BlockCtx) -> Step {
        let ctx = TriggerContext {
            frames_accepted: b.accepted,
            frames_total: b.total,
            last_accepted: b.last_accepted,
            guided: self.guiding && self.monitor.is_some(),
        };
        let actions: Vec<TriggerAction> = b.triggers.iter_mut().filter_map(|t| t.after_frame(&ctx)).collect();
        for action in actions {
            match action {
                TriggerAction::Dither(d) => self.dither(&d).await?,
                TriggerAction::Pause { reason } => self.pause_until_resumed(RunnerState::Paused { reason }).await?,
                TriggerAction::Log(m) => self.log(LogLevel::Info, m),
            }
        }
        Ok(())
    }

    /// Honour a pending user pause.
    async fn checkpoint(&mut self) -> Step {
        if let Some(i) = self.interruption() {
            return Err(i);
        }
        if self.sh.pause_requested.load(Ordering::SeqCst) {
            self.pause_until_resumed(RunnerState::Paused { reason: "paused by user".into() }).await?;
        }
        Ok(())
    }

    /// Enter `state` (paused / waiting for user) and wait for `resume`.
    async fn pause_until_resumed(&mut self, state: RunnerState) -> Step {
        let mut rx = self.sh.resume.subscribe();
        rx.mark_unchanged();
        if !self.sh.transition(state) {
            return Err(self.interruption().unwrap_or(Interrupt::Aborted));
        }
        let r = self.guarded(rx.changed()).await;
        match r {
            Ok(_) => {
                self.sh.pause_requested.store(false, Ordering::SeqCst);
                self.restore_running();
                Ok(())
            }
            Err(Interrupt::Skipped) => {
                self.restore_running();
                Err(Interrupt::Skipped)
            }
            Err(e) => Err(e),
        }
    }

    async fn wait_for_user(&mut self, prompt: &str) -> Step {
        self.alert(AlertLevel::Info, AlertKind::UserAction, prompt);
        self.pause_until_resumed(RunnerState::WaitingForUser { prompt: prompt.to_owned() }).await
    }

    async fn wait(&mut self, w: &WaitSpec) -> Step {
        let d = match (w.until, w.seconds) {
            (Some(t), _) => {
                Duration::from_millis((t.as_millisecond() - Timestamp::now().as_millisecond()).max(0) as u64)
            }
            (None, Some(s)) => Duration::from_secs_f64(s.max(0.0)),
            (None, None) => Duration::ZERO,
        };
        self.set_activity(w.describe());
        self.guarded(tokio::time::sleep(d)).await
    }

    fn guide_client(&self) -> Option<Arc<Phd2Client>> {
        self.monitor.as_ref().map(|m| m.client().clone())
    }

    async fn guide_start(&mut self, g: &GuideStartSpec) -> Step {
        let Some(client) = self.guide_client() else {
            self.log(LogLevel::Warn, "guide_start: no guider connected, continuing unguided");
            return Ok(());
        };
        loop {
            self.set_activity("starting guiding");
            match self.guarded(client.guide_and_settle(g.settle, g.recalibrate)).await? {
                Ok(_) => {
                    self.guiding = true;
                    self.log(LogLevel::Info, "guiding started and settled");
                    return Ok(());
                }
                Err(GuideError::SettleFailed(e)) => {
                    // Guiding runs; the gate holds exposures until it is healthy.
                    self.guiding = true;
                    self.log(LogLevel::Warn, format!("guiding started but did not settle: {e}"));
                    return Ok(());
                }
                Err(e) => {
                    self.alert(
                        AlertLevel::Warning,
                        AlertKind::GuiderError,
                        format!("could not start guiding: {e}. Fix PHD2 and resume, or skip the block"),
                    );
                    self.pause_until_resumed(RunnerState::Paused { reason: format!("start guiding failed: {e}") })
                        .await?;
                }
            }
        }
    }

    async fn guide_stop(&mut self) -> Step {
        self.guiding = false;
        if let Some(client) = self.guide_client() {
            if let Err(e) = self.guarded(client.stop_capture()).await? {
                self.log(LogLevel::Warn, format!("stop guiding failed: {e}"));
            } else {
                self.log(LogLevel::Info, "guiding stopped");
            }
        }
        Ok(())
    }

    async fn dither(&mut self, d: &DitherSpec) -> Step {
        let ra_only = d.ra_only.unwrap_or(self.ra_only_default);
        let client = match (self.guide_client(), self.guiding) {
            (Some(c), true) => c,
            _ => {
                self.log(LogLevel::Info, "dither skipped: not guiding");
                return Ok(());
            }
        };
        let previous = self.pos.activity.clone();
        self.set_activity(format!("dither {} px{}", d.amount_px, if ra_only { " (RA only)" } else { "" }));
        let result = self.guarded(client.dither_and_settle(d.amount_px, ra_only, d.settle)).await?;
        let report = match result {
            Ok(_) => DitherReport { amount_px: d.amount_px, ra_only, ok: true, error: None },
            Err(e) => {
                self.alert(AlertLevel::Warning, AlertKind::GuiderError, format!("dither failed: {e}"));
                DitherReport { amount_px: d.amount_px, ra_only, ok: false, error: Some(e.to_string()) }
            }
        };
        self.emitter().emit(EventBody::Dither(report));
        self.set_activity(previous);
        Ok(())
    }

    /// Hold until guiding is healthy; after the timeout alert, pause, and re-gate on resume.
    async fn gate(&mut self) -> Step {
        let cfg = self.sh.config.guiding.clone();
        if !self.guiding || !cfg.gate {
            return Ok(());
        }
        let Some(mut rx) = self.monitor.as_ref().map(GuideMonitor::watch) else { return Ok(()) };
        let timeout = Duration::from_secs_f64(cfg.gate_timeout_s.max(0.0));
        let grace = Duration::from_secs_f64(cfg.gate_grace_s.max(0.0));
        loop {
            let begin = tokio::time::Instant::now();
            let (deadline, grace_until) = (begin + timeout, begin + grace);
            let mut shown: Option<String> = None;
            let outcome: Result<(), String> = loop {
                let reason = rx.borrow_and_update().hold_reason(&cfg);
                let Some(reason) = reason else { break Ok(()) };
                let now = tokio::time::Instant::now();
                if now >= deadline {
                    break Err(reason);
                }
                if now >= grace_until && shown.as_ref() != Some(&reason) {
                    if !self.sh.transition(RunnerState::WaitingForGuider { reason: reason.clone() })
                        && let Some(i) = self.interruption()
                    {
                        return Err(i);
                    }
                    self.log(LogLevel::Info, format!("holding exposures: {reason}"));
                    shown = Some(reason);
                }
                let wake = if shown.is_none() { grace_until.min(deadline) } else { deadline };
                let alive = self
                    .guarded(async {
                        tokio::select! {
                            c = rx.changed() => c.is_ok(),
                            _ = tokio::time::sleep_until(wake) => true,
                        }
                    })
                    .await?;
                if !alive {
                    // Monitor gone: nothing will change before the deadline.
                    self.guarded(tokio::time::sleep_until(deadline)).await?;
                }
            };
            match outcome {
                Ok(()) => {
                    if shown.is_some() {
                        self.restore_running();
                        self.log(LogLevel::Info, "guiding healthy: resuming exposures");
                    }
                    return Ok(());
                }
                Err(reason) => {
                    self.alert(
                        AlertLevel::Critical,
                        AlertKind::GuidingTimeout,
                        format!("guiding did not recover within {} s ({reason}): sequence paused", cfg.gate_timeout_s),
                    );
                    self.pause_until_resumed(RunnerState::Paused { reason: format!("guiding: {reason}") }).await?;
                }
            }
        }
    }

    /// Disk space and battery; pauses when the disk is nearly full.
    async fn system_checks(&mut self) -> Step {
        let probe = self.sh.config.probe.clone();
        let a = self.sh.config.alerts.clone();
        let out = self.sh.config.output_dir.clone();
        loop {
            match probe.free_disk_bytes(&out) {
                Some(free) if free < a.disk_min_bytes => {
                    self.sh.emitter.alert(
                        Alert::new(
                            AlertLevel::Critical,
                            AlertKind::DiskSpace,
                            format!("only {} free on {}: sequence paused", fmt_bytes(free), out.display()),
                        )
                        .with_key("disk_space:critical"),
                    );
                    self.pause_until_resumed(RunnerState::Paused { reason: "disk almost full".into() }).await?;
                    continue;
                }
                Some(free) if free < a.disk_warn_bytes => self.alert(
                    AlertLevel::Warning,
                    AlertKind::DiskSpace,
                    format!("disk space low: {} free on {}", fmt_bytes(free), out.display()),
                ),
                _ => {}
            }
            break;
        }
        if let Some(b) = probe.battery()
            && !b.on_ac
        {
            if b.percent <= a.battery_critical_percent {
                self.alert(AlertLevel::Critical, AlertKind::Battery, format!("laptop battery at {:.0}%", b.percent));
            } else if b.percent <= a.battery_warn_percent {
                self.alert(AlertLevel::Warning, AlertKind::Battery, format!("laptop battery at {:.0}%", b.percent));
            }
        }
        Ok(())
    }

    fn progress(&self, b: &BlockCtx, frame: u32) {
        let ctx = b.condition_ctx(self.sh.config.sky.as_ref());
        let eta = match &b.until {
            Some(c) => c.eta(&ctx),
            None => b
                .goal
                .zip(b.mean_frame_s())
                .map(|(g, s)| Duration::from_secs_f64(s * f64::from(g.saturating_sub(b.total)))),
        };
        self.emitter().emit(EventBody::SequenceProgress(Progress {
            sequence: self.seq.name.clone(),
            block: b.index,
            block_count: self.seq.blocks.len(),
            block_name: b.name.clone(),
            frame,
            of: b.goal,
            accepted: b.accepted,
            rejected: b.rejected,
            elapsed_s: self.started.elapsed().as_secs_f64(),
            block_elapsed_s: b.started.elapsed().as_secs_f64(),
            eta_s: eta.map(|d| d.as_secs_f64()),
        }));
    }

    /// One frame: checks, gate, exposure (with retries), then [`Self::process_frame`].
    async fn capture(&mut self, b: &mut BlockCtx, spec: &ExposeSpec) -> Step {
        let light = spec.kind == FrameKind::Light;
        loop {
            self.checkpoint().await?;
            self.system_checks().await?;
            if light {
                self.gate().await?;
                self.checkpoint().await?;
            }
            let index = b.total + 1;
            self.progress(b, index);
            let monitor_frame = light && self.guiding && self.monitor.is_some();
            if monitor_frame && let Some(m) = &self.monitor {
                m.begin_frame();
            }
            let utc = Timestamp::now();
            let req = ExposureRequest { duration_s: spec.exposure_s, kind: spec.kind, iso: spec.iso, gain: spec.gain };
            let cancel = self.block_token.child_token();
            let camera = self.sh.rig.camera.clone();
            let info = ExposureInfo {
                block: b.index,
                frame: index,
                kind: spec.kind,
                duration_s: spec.exposure_s,
                started: utc,
            };
            *self.sh.exposure.lock().unwrap() = Some(info.clone());
            self.sh.emitter.emit(EventBody::ExposureStarted(info));
            let result = self.guarded(camera.expose(req, cancel.clone())).await;
            *self.sh.exposure.lock().unwrap() = None;
            let guide = if monitor_frame { self.monitor.as_ref().and_then(GuideMonitor::end_frame) } else { None };
            let frame = match result {
                Err(i) => {
                    cancel.cancel();
                    self.log(LogLevel::Info, "exposure cancelled; frame discarded");
                    return Err(i);
                }
                Ok(Ok(frame)) => {
                    self.exposure_failures = 0;
                    frame
                }
                Ok(Err(DeviceError::Cancelled)) if self.interruption().is_some() => {
                    return Err(self.interruption().unwrap_or(Interrupt::Aborted));
                }
                Ok(Err(DeviceError::NotConnected)) => {
                    self.alert(
                        AlertLevel::Critical,
                        AlertKind::CameraDisconnected,
                        "camera disconnected: reconnect it and resume the sequence",
                    );
                    self.pause_until_resumed(RunnerState::Paused { reason: "camera disconnected".into() }).await?;
                    continue;
                }
                Ok(Err(e)) => {
                    self.exposure_failures += 1;
                    let max = self.sh.config.max_exposure_failures.max(1);
                    self.alert(
                        AlertLevel::Warning,
                        AlertKind::CameraError,
                        format!("exposure failed ({}/{max}): {e}", self.exposure_failures),
                    );
                    if self.exposure_failures >= max {
                        self.exposure_failures = 0;
                        self.pause_until_resumed(RunnerState::Paused { reason: format!("camera error: {e}") }).await?;
                    } else {
                        let delay = Duration::from_secs_f64(self.sh.config.retry_delay_s.max(0.0));
                        self.guarded(tokio::time::sleep(delay)).await?;
                    }
                    continue;
                }
            };
            return self.process_frame(b, spec, frame, utc, guide, index).await;
        }
    }

    /// Save, analyze, judge and report a frame.
    async fn process_frame(
        &mut self,
        b: &mut BlockCtx,
        spec: &ExposeSpec,
        frame: CapturedFrame,
        utc: Timestamp,
        guide: Option<GuideSummary>,
        index: u32,
    ) -> Step {
        let kind = spec.kind;
        let image = Arc::new(frame.image);
        let meta = frame.meta;
        let iso = spec.iso.or(meta.iso);
        let gain = spec.gain.or(meta.gain);
        let file_name = storage::frame_file_name(&self.seq.name, kind, spec.exposure_s, iso, gain, utc);
        let header = storage::build_header(
            &meta,
            &HeaderInfo {
                sequence: &self.seq.name,
                block: b.index,
                index,
                target: b.target.as_deref(),
                ra_dec: b.ra_dec,
                guide: guide.as_ref(),
            },
        );

        // Save (retrying after a pause if the disk or folder fails).
        let out = self.sh.config.output_dir.clone();
        let path = loop {
            let path = storage::unique_frame_path(&out, kind, &file_name);
            let (img, hdr, p) = (image.clone(), header.clone(), path.clone());
            let saved = tokio::task::spawn_blocking(move || -> Result<(), String> {
                if let Some(dir) = p.parent() {
                    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
                }
                let opts = WriteOptions { format: SampleFormat::U16, ..WriteOptions::default() };
                astro_io::write(&p, &img, &hdr, &opts).map_err(|e| e.to_string())
            })
            .await
            .unwrap_or_else(|e| Err(format!("save task failed: {e}")));
            match saved {
                Ok(()) => break path,
                Err(e) => {
                    self.sh.emitter.alert(
                        Alert::new(
                            AlertLevel::Critical,
                            AlertKind::DiskSpace,
                            format!("cannot save {}: {e}. Fix the output folder and resume", path.display()),
                        )
                        .with_key("save_failed"),
                    );
                    self.pause_until_resumed(RunnerState::Paused { reason: format!("cannot save frame: {e}") }).await?;
                }
            }
        };

        // Analyze on the blocking pool.
        let pedestal = meta.black_level_adu.map_or(0.0, |b| b / f64::from(U16_SCALE));
        let (img, cfa, opts) = (image.clone(), meta.cfa, self.sh.config.detect.clone());
        let analysis = self
            .guarded(tokio::task::spawn_blocking(move || analyze_frame(&img, cfa, kind, pedestal, &opts)))
            .await?
            .map_err(|e| Interrupt::Fatal(format!("analysis task failed: {e}")))?;

        let baseline = b.baseline.current();
        let star_lost = guide.is_some_and(|g| g.star_lost);
        let verdict = match (&analysis.quality, kind) {
            (Some(q), FrameKind::Light) => {
                judge(&b.rules, q, analysis.sky_adu.unwrap_or(0.0), baseline.as_ref(), star_lost)
            }
            _ => Verdict::accept(),
        };
        if verdict.accepted
            && let Some(q) = &analysis.quality
        {
            b.baseline.push(q, analysis.sky_adu.unwrap_or(0.0));
        }
        self.emitter().emit(EventBody::FrameAnalyzed(FrameAnalyzed {
            path: path.clone(),
            kind,
            analysis: analysis.clone(),
            baseline,
            verdict: verdict.clone(),
        }));

        let record = FrameRecord {
            sidecar: storage::sidecar_path(&path),
            path,
            kind,
            sequence: self.seq.name.clone(),
            block: b.index,
            target: b.target.clone(),
            index,
            utc,
            exposure_s: spec.exposure_s,
            width: image.width(),
            height: image.height(),
            iso,
            gain,
            guide,
            quality: analysis.quality.clone(),
            median_adu: analysis.median_adu,
            accepted: verdict.accepted,
            reason: verdict.reason_text(),
            reasons: verdict.reasons.clone(),
        };
        if let Err(e) = storage::write_sidecar(&record) {
            self.log(LogLevel::Warn, format!("cannot write sidecar {}: {e}", record.sidecar.display()));
        }
        self.emitter().emit(EventBody::FrameCaptured(record));

        b.total += 1;
        b.last_accepted = verdict.accepted;
        if verdict.accepted {
            b.accepted += 1;
            self.totals.0 += 1;
        } else {
            b.rejected += 1;
            self.totals.1 += 1;
        }
        self.progress(b, index);
        if kind == FrameKind::Light {
            self.frame_alerts(&verdict, analysis.quality.as_ref());
        }
        Ok(())
    }

    fn frame_alerts(&mut self, verdict: &Verdict, quality: Option<&astro_stars::FrameQuality>) {
        if let Some(r) = verdict.reasons.iter().find(|r| r.suggests_clouds()) {
            self.alert(AlertLevel::Warning, AlertKind::Clouds, format!("possible clouds: {r}"));
        }
        if verdict.accepted {
            self.reject_streak = 0;
        } else {
            self.reject_streak += 1;
            if self.reject_streak == self.sh.config.alerts.consecutive_rejects.max(1) {
                self.alert(
                    AlertLevel::Warning,
                    AlertKind::Rejects,
                    format!(
                        "{} consecutive frames rejected (last: {})",
                        self.reject_streak,
                        verdict.reason_text().unwrap_or_default()
                    ),
                );
            }
        }
        if let Some(q) = quality.filter(|q| q.stars > 0)
            && let Some(w) = self.dew.push(q.hfr, q.stars)
        {
            self.alert(
                AlertLevel::Warning,
                AlertKind::Dew,
                format!(
                    "HFR up {:.0}% while stars down {:.0}% over the last {} frames: check for dew",
                    w.hfr_rise * 100.0,
                    w.star_drop * 100.0,
                    self.sh.config.alerts.dew_window
                ),
            );
        }
    }
}
