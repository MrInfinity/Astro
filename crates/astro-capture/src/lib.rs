//! Capture sequencer, live frame analysis with auto-reject, focus aids and alerts
//! (milestone M3 of `docs/DESIGN.md`, §4.1–4.3, §4.6–4.7).
//!
//! # Pieces
//! * [`Sequence`] — the `astro-app/sequence@1` JSON model (below).
//! * [`Sequencer`] — runs a sequence on a [`Rig`] (camera, optional mount, optional PHD2) as an
//!   explicit state machine ([`RunnerState`]) on a tokio task, with `start`, `pause`,
//!   `resume`, `abort` and `skip_block`. Every transition and event is broadcast as a
//!   [`CaptureEvent`] and appended to `<out>/log.jsonl`.
//! * Live analysis ([`quality`]) — star detection on every light frame and auto-reject against
//!   a rolling baseline. Rejected frames are flagged (sidecar + events), never deleted.
//! * PHD2 gating ([`guiding`]) — exposures wait while PHD2 is settling, paused, not guiding,
//!   has lost its star, or its RMS is above a threshold for N steps; the guide RMS during each
//!   exposure is written to the FITS header (`GUIDERMS`, `GUIDRA`, `GUIDDEC`, arcsec).
//! * Alerts ([`alerts`]) — guiding, clouds, dew, camera, disk, battery, sequence end; with
//!   de-duplication keys and cooldown.
//! * Focus aids ([`focus`]) — HFR focus loop and Bahtinov-mask analysis.
//! * Conditions and triggers ([`condition`]) — traits plugins can implement, and a pluggable
//!   [`SkyProvider`] for altitude/twilight conditions.
//!
//! # Files
//! Frames: `<out>/<kind>s/<seq>_<kind>_<exposure>s_ISO<iso>_<utc>.fits` (16-bit FITS) plus a
//! `.json` sidecar with the [`FrameRecord`] (quality, accept/reject, guiding). Events:
//! `<out>/log.jsonl`, one `{"type", "ts", "data"}` envelope per line.
//!
//! # Sequence JSON (`astro-app/sequence@1`)
//! Blocks are tagged with `"type"`: `target`, `calibration`, `wait` (`until` *or* `seconds`),
//! `expose`, `guide_start`, `guide_stop`, `dither`, `prompt`. Target instructions use the same
//! tags (except `target`/`calibration`). Loop conditions and preconditions: `count`
//! (`n`, `include_rejected`), `duration` (`seconds`), `altitude_below`/`altitude_above`
//! (`deg`), `sun_below`/`sun_above` (`deg`), `time` (`utc`), `forever`, `custom`
//! (`name`, `params`). Dither `amount_px` is in guide-camera pixels; `ra_only: null` follows
//! the mount (RA-only for star trackers). `auto_reject` fields default to the values shown.
//!
//! ```json
#![doc = include_str!("../schema/sequence-example.json")]
//! ```
//!
//! # Example
//! ```no_run
//! # async fn demo(rig: astro_capture::Rig) -> Result<(), astro_capture::CaptureError> {
//! use astro_capture::{Sequence, Sequencer, SequencerConfig};
//! let seq = Sequence::from_json(&std::fs::read_to_string("m42.json")?)?;
//! let sequencer = Sequencer::new(rig, SequencerConfig::new("D:/astro/sessions/2026-12-20"));
//! let mut events = sequencer.subscribe();
//! sequencer.start(seq)?;
//! tokio::spawn(async move {
//!     while let Ok(ev) = events.recv().await {
//!         println!("{}", serde_json::to_string(&ev).unwrap());
//!     }
//! });
//! let end = sequencer.finished().await;
//! # Ok(()) }
//! ```

pub mod alerts;
pub mod condition;
pub mod events;
pub mod focus;
pub mod guiding;
pub mod quality;
pub mod runner;
pub mod sequence;
pub mod state;
pub mod storage;

pub use alerts::{Alert, AlertConfig, AlertKind, AlertLevel, FakeSystemProbe, StdSystemProbe, SystemProbe};
pub use condition::{Condition, ConditionRegistry, FixedSky, NoSky, SiteSky, SkyProvider, Trigger};
pub use events::{CaptureEvent, EventBody, ExposureInfo, FrameRecord, PausePending, SessionLog};
pub use focus::bahtinov::{BahtinovResult, analyze as bahtinov_analyze};
pub use focus::{FocusEvent, HfrFocusOptions, Roi, hfr_focus};
pub use guiding::{GuideSummary, GuidingConfig};
pub use quality::{RejectReason, RejectRules, Verdict};
pub use runner::{Rig, Sequencer, SequencerConfig};
pub use sequence::{Block, ConditionSpec, Instruction, SEQUENCE_SCHEMA, Sequence};
pub use state::{Outcome, RunnerState};

/// Errors from the sequencer API.
#[derive(Debug, thiserror::Error)]
pub enum CaptureError {
    #[error("invalid sequence JSON: {0}")]
    Parse(String),
    #[error("invalid sequence: {}", .0.join("; "))]
    InvalidSequence(Vec<String>),
    #[error("cannot {command} while {state}")]
    InvalidState { command: &'static str, state: &'static str },
    #[error(transparent)]
    Io(#[from] std::io::Error),
}
