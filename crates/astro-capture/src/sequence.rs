//! The sequence model (`astro-app/sequence@1`).
//!
//! A [`Sequence`] is a list of [`Block`]s run in order after its preconditions hold. A
//! [`TargetBlock`] repeats its [`Instruction`]s until its `loop_until` [`ConditionSpec`] is met,
//! dithering every N accepted frames and judging every light frame against its
//! [`RejectRules`]. See the crate documentation for a complete JSON example.

use astro_core::FrameKind;
use astro_guide::Settle;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::quality::RejectRules;

/// Schema identifier written into (and expected in) sequence files.
pub const SEQUENCE_SCHEMA: &str = "astro-app/sequence@1";

fn default_schema() -> String {
    SEQUENCE_SCHEMA.to_owned()
}

fn one() -> u32 {
    1
}

fn default_light() -> FrameKind {
    FrameKind::Light
}

/// A complete capture plan.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Sequence {
    /// Always [`SEQUENCE_SCHEMA`]; defaults to it when omitted.
    #[serde(default = "default_schema")]
    pub schema: String,
    /// Human-readable name; also the first part of every frame's file name.
    pub name: String,
    /// Conditions that must all hold before the first block starts (polled). Altitude
    /// conditions refer to the first target block that has coordinates.
    #[serde(default)]
    pub preconditions: Vec<ConditionSpec>,
    pub blocks: Vec<Block>,
}

/// One top-level step of a sequence.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Block {
    /// Image a target: loop instructions until a condition, with dithering and auto-reject.
    Target(TargetBlock),
    /// Darks, bias, flats or dark flats, optionally after a user prompt.
    Calibration(CalibrationBlock),
    Wait(WaitSpec),
    Expose(ExposeSpec),
    GuideStart(GuideStartSpec),
    GuideStop,
    Dither(DitherSpec),
    Prompt(PromptSpec),
}

impl Block {
    /// Short label for progress displays and logs.
    pub fn label(&self) -> String {
        match self {
            Self::Target(t) => format!("target {}", t.name),
            Self::Calibration(c) => match &c.name {
                Some(n) => n.clone(),
                None => format!("{} × {} {} s", c.count, kind_name(c.kind), c.exposure_s),
            },
            Self::Wait(w) => w.describe(),
            Self::Expose(e) => e.describe(),
            Self::GuideStart(_) => "start guiding".into(),
            Self::GuideStop => "stop guiding".into(),
            Self::Dither(d) => format!("dither {} px", d.amount_px),
            Self::Prompt(p) => format!("prompt: {}", p.message),
        }
    }
}

/// An instruction inside a [`TargetBlock`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Instruction {
    Expose(ExposeSpec),
    GuideStart(GuideStartSpec),
    GuideStop,
    Dither(DitherSpec),
    Wait(WaitSpec),
    Prompt(PromptSpec),
}

impl Instruction {
    pub fn label(&self) -> String {
        match self {
            Self::Expose(e) => e.describe(),
            Self::GuideStart(_) => "start guiding".into(),
            Self::GuideStop => "stop guiding".into(),
            Self::Dither(d) => format!("dither {} px", d.amount_px),
            Self::Wait(w) => w.describe(),
            Self::Prompt(p) => format!("prompt: {}", p.message),
        }
    }
}

/// Lower-case frame-kind name used in file and folder names (`light`, `darkflat`, …).
pub fn kind_name(kind: FrameKind) -> &'static str {
    match kind {
        FrameKind::Light => "light",
        FrameKind::Dark => "dark",
        FrameKind::Flat => "flat",
        FrameKind::Bias => "bias",
        FrameKind::DarkFlat => "darkflat",
    }
}

/// Imaging one target.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TargetBlock {
    pub name: String,
    /// J2000 coordinates in degrees; needed for altitude conditions and written to headers.
    #[serde(default)]
    pub ra_deg: Option<f64>,
    #[serde(default)]
    pub dec_deg: Option<f64>,
    /// Loop body; must contain at least one [`Instruction::Expose`].
    pub instructions: Vec<Instruction>,
    /// When to leave the loop. Checked before every frame and after every frame.
    pub loop_until: ConditionSpec,
    /// Dither policy (ignored when unguided).
    #[serde(default)]
    pub dither: Option<DitherPolicy>,
    /// Auto-reject rules for light frames (defaults per §4.2 of the design).
    #[serde(default)]
    pub auto_reject: RejectRules,
}

/// Dither every `every_n` accepted light frames.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DitherPolicy {
    pub every_n: u32,
    /// Maximum dither amount in guide-camera pixels (PHD2's unit).
    pub amount_px: f64,
    /// RA-only dithers; `None` takes the mount's capability (`true` for star trackers).
    #[serde(default)]
    pub ra_only: Option<bool>,
    #[serde(default)]
    pub settle: Settle,
}

impl DitherPolicy {
    pub fn spec(&self) -> DitherSpec {
        DitherSpec { amount_px: self.amount_px, ra_only: self.ra_only, settle: self.settle }
    }
}

/// A block of calibration frames.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CalibrationBlock {
    #[serde(default)]
    pub name: Option<String>,
    pub kind: FrameKind,
    pub count: u32,
    /// Seconds (bias frames: the camera's shortest exposure).
    pub exposure_s: f64,
    #[serde(default)]
    pub iso: Option<u32>,
    #[serde(default)]
    pub gain: Option<f64>,
    /// Shown to the user before the frames are taken ("cover the scope"); the sequence
    /// waits in `waiting_for_user` until `resume`.
    #[serde(default)]
    pub prompt: Option<String>,
}

/// Wait for a fixed time or until a UTC instant (exactly one must be given).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WaitSpec {
    #[serde(default)]
    pub until: Option<Timestamp>,
    #[serde(default)]
    pub seconds: Option<f64>,
}

impl WaitSpec {
    pub fn describe(&self) -> String {
        match (self.until, self.seconds) {
            (Some(t), _) => format!("wait until {t}"),
            (None, Some(s)) => format!("wait {s} s"),
            (None, None) => "wait".into(),
        }
    }
}

/// Take `count` exposures.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExposeSpec {
    #[serde(default = "default_light")]
    pub kind: FrameKind,
    pub exposure_s: f64,
    #[serde(default)]
    pub iso: Option<u32>,
    #[serde(default)]
    pub gain: Option<f64>,
    #[serde(default = "one")]
    pub count: u32,
}

impl ExposeSpec {
    pub fn describe(&self) -> String {
        let mut s = format!("{} {} s", kind_name(self.kind), self.exposure_s);
        if let Some(iso) = self.iso {
            s.push_str(&format!(" ISO {iso}"));
        }
        if self.count != 1 {
            s = format!("{} × {s}", self.count);
        }
        s
    }
}

/// Start guiding (PHD2 `guide`) and wait until settled.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GuideStartSpec {
    #[serde(default)]
    pub settle: Settle,
    #[serde(default)]
    pub recalibrate: bool,
}

/// One dither (PHD2 `dither`) and wait until settled.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DitherSpec {
    /// Guide-camera pixels.
    pub amount_px: f64,
    #[serde(default)]
    pub ra_only: Option<bool>,
    #[serde(default)]
    pub settle: Settle,
}

/// Pause until the user resumes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PromptSpec {
    pub message: String,
}

/// Serializable description of a [`crate::Condition`]. Built into a trait object by
/// [`crate::ConditionRegistry::build`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ConditionSpec {
    /// `n` frames taken in this block (accepted ones only unless `include_rejected`).
    Count {
        n: u32,
        #[serde(default)]
        include_rejected: bool,
    },
    /// Wall-clock seconds since the block started.
    Duration { seconds: f64 },
    /// Target altitude below `deg` (setting target, horizon/obstruction limit).
    AltitudeBelow { deg: f64 },
    /// Target altitude above `deg` (as a precondition: wait for the target to rise).
    AltitudeAbove { deg: f64 },
    /// Sun below `deg` (as a precondition: `-18` waits for astronomical darkness).
    SunBelow { deg: f64 },
    /// Sun above `deg` (as a loop end: `-18` stops at the start of morning twilight).
    SunAbove { deg: f64 },
    /// At or after a UTC instant.
    Time { utc: Timestamp },
    /// Never met (loop until aborted or skipped).
    Forever,
    /// A condition registered by a plugin under `name`.
    Custom {
        name: String,
        #[serde(default)]
        params: serde_json::Value,
    },
}

impl ConditionSpec {
    /// Whether this condition is meaningful before the sequence starts.
    pub fn valid_as_precondition(&self) -> bool {
        !matches!(self, Self::Count { .. } | Self::Duration { .. } | Self::Forever)
    }
}

impl Sequence {
    /// Parse a sequence from JSON and validate it.
    pub fn from_json(json: &str) -> Result<Self, crate::CaptureError> {
        let seq: Self = serde_json::from_str(json).map_err(|e| crate::CaptureError::Parse(e.to_string()))?;
        seq.validate().map_err(crate::CaptureError::InvalidSequence)?;
        Ok(seq)
    }

    /// Pretty JSON.
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("sequence serializes")
    }

    /// First target block with coordinates, used by altitude preconditions.
    pub fn first_target_coords(&self) -> Option<(f64, f64)> {
        self.blocks.iter().find_map(|b| match b {
            Block::Target(TargetBlock { ra_deg: Some(ra), dec_deg: Some(dec), .. }) => Some((*ra, *dec)),
            _ => None,
        })
    }

    /// Check structural rules; returns every problem found.
    pub fn validate(&self) -> Result<(), Vec<String>> {
        let mut errs = Vec::new();
        if self.schema != SEQUENCE_SCHEMA {
            errs.push(format!("unsupported schema {:?} (expected {SEQUENCE_SCHEMA:?})", self.schema));
        }
        if self.name.trim().is_empty() {
            errs.push("sequence name is empty".into());
        }
        if self.blocks.is_empty() {
            errs.push("sequence has no blocks".into());
        }
        for (i, c) in self.preconditions.iter().enumerate() {
            if !c.valid_as_precondition() {
                errs.push(format!("precondition {i}: {c:?} cannot be used as a precondition"));
            }
            if matches!(c, ConditionSpec::AltitudeAbove { .. } | ConditionSpec::AltitudeBelow { .. })
                && self.first_target_coords().is_none()
            {
                errs.push(format!("precondition {i}: altitude needs a target block with ra_deg/dec_deg"));
            }
        }
        for (i, b) in self.blocks.iter().enumerate() {
            let at = format!("block {i} ({})", b.label());
            match b {
                Block::Target(t) => validate_target(t, &at, &mut errs),
                Block::Calibration(c) => {
                    if c.count == 0 {
                        errs.push(format!("{at}: count must be at least 1"));
                    }
                    check_exposure(c.exposure_s, c.kind, &at, &mut errs);
                    if c.kind == FrameKind::Light {
                        errs.push(format!("{at}: calibration blocks cannot take light frames"));
                    }
                }
                Block::Wait(w) => validate_wait(w, &at, &mut errs),
                Block::Expose(e) => validate_expose(e, &at, &mut errs),
                Block::Dither(d) => validate_dither(d.amount_px, &at, &mut errs),
                Block::GuideStart(_) | Block::GuideStop | Block::Prompt(_) => {}
            }
        }
        if errs.is_empty() { Ok(()) } else { Err(errs) }
    }
}

fn validate_target(t: &TargetBlock, at: &str, errs: &mut Vec<String>) {
    if t.name.trim().is_empty() {
        errs.push(format!("{at}: target name is empty"));
    }
    if !t.instructions.iter().any(|i| matches!(i, Instruction::Expose(_))) {
        errs.push(format!("{at}: a target needs at least one expose instruction"));
    }
    if let Some(ra) = t.ra_deg
        && !(0.0..360.0).contains(&ra)
    {
        errs.push(format!("{at}: ra_deg {ra} outside [0, 360)"));
    }
    if let Some(dec) = t.dec_deg
        && !(-90.0..=90.0).contains(&dec)
    {
        errs.push(format!("{at}: dec_deg {dec} outside [-90, 90]"));
    }
    if t.ra_deg.is_some() != t.dec_deg.is_some() {
        errs.push(format!("{at}: give both ra_deg and dec_deg or neither"));
    }
    if matches!(t.loop_until, ConditionSpec::AltitudeBelow { .. } | ConditionSpec::AltitudeAbove { .. })
        && t.ra_deg.is_none()
    {
        errs.push(format!("{at}: altitude loop condition needs ra_deg/dec_deg"));
    }
    if let ConditionSpec::Duration { seconds } = t.loop_until
        && (seconds.is_nan() || seconds < 0.0)
    {
        errs.push(format!("{at}: duration must be non-negative"));
    }
    if let Some(d) = &t.dither {
        if d.every_n == 0 {
            errs.push(format!("{at}: dither every_n must be at least 1"));
        }
        validate_dither(d.amount_px, at, errs);
    }
    if let Err(e) = t.auto_reject.validate() {
        errs.push(format!("{at}: auto_reject: {e}"));
    }
    for (j, ins) in t.instructions.iter().enumerate() {
        let at = format!("{at}, instruction {j}");
        match ins {
            Instruction::Expose(e) => validate_expose(e, &at, errs),
            Instruction::Wait(w) => validate_wait(w, &at, errs),
            Instruction::Dither(d) => validate_dither(d.amount_px, &at, errs),
            Instruction::GuideStart(_) | Instruction::GuideStop | Instruction::Prompt(_) => {}
        }
    }
}

fn validate_expose(e: &ExposeSpec, at: &str, errs: &mut Vec<String>) {
    if e.count == 0 {
        errs.push(format!("{at}: count must be at least 1"));
    }
    check_exposure(e.exposure_s, e.kind, at, errs);
}

fn check_exposure(s: f64, kind: FrameKind, at: &str, errs: &mut Vec<String>) {
    let ok = if kind == FrameKind::Bias { s >= 0.0 } else { s > 0.0 };
    if !(ok && s.is_finite()) {
        errs.push(format!("{at}: invalid exposure {s} s"));
    }
}

fn validate_wait(w: &WaitSpec, at: &str, errs: &mut Vec<String>) {
    match (w.until, w.seconds) {
        (Some(_), Some(_)) | (None, None) => errs.push(format!("{at}: wait needs exactly one of until / seconds")),
        (None, Some(s)) if !(s >= 0.0 && s.is_finite()) => errs.push(format!("{at}: invalid wait {s} s")),
        _ => {}
    }
}

fn validate_dither(amount: f64, at: &str, errs: &mut Vec<String>) {
    if !(amount > 0.0 && amount.is_finite()) {
        errs.push(format!("{at}: dither amount must be positive"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = include_str!("../schema/sequence-example.json");

    #[test]
    fn example_parses_validates_and_round_trips() {
        let seq = Sequence::from_json(EXAMPLE).unwrap();
        assert_eq!(seq.schema, SEQUENCE_SCHEMA);
        assert_eq!(seq.blocks.len(), 5);
        let Block::Target(t) = &seq.blocks[1] else { panic!("block 1 is the target") };
        assert_eq!(t.loop_until, ConditionSpec::Count { n: 60, include_rejected: false });
        assert_eq!(t.dither.as_ref().unwrap().every_n, 3);
        assert_eq!(t.auto_reject.max_hfr_ratio, Some(1.3));
        let back: Sequence = serde_json::from_str(&seq.to_json()).unwrap();
        assert_eq!(back, seq);
    }

    #[test]
    fn minimal_sequence_uses_defaults() {
        let seq = Sequence::from_json(
            r#"{"name":"t","blocks":[{"type":"target","name":"M31","instructions":[
                {"type":"expose","exposure_s":30}],"loop_until":{"type":"forever"}}]}"#,
        )
        .unwrap();
        let Block::Target(t) = &seq.blocks[0] else { panic!() };
        let Instruction::Expose(e) = &t.instructions[0] else { panic!() };
        assert_eq!((e.kind, e.count), (FrameKind::Light, 1));
        assert!(t.auto_reject.enabled && t.dither.is_none());
    }

    #[test]
    fn validation_reports_every_problem() {
        let seq = Sequence {
            schema: "astro-app/sequence@9".into(),
            name: " ".into(),
            preconditions: vec![ConditionSpec::Count { n: 3, include_rejected: false }],
            blocks: vec![
                Block::Target(TargetBlock {
                    name: "x".into(),
                    ra_deg: Some(400.0),
                    dec_deg: None,
                    instructions: vec![],
                    loop_until: ConditionSpec::AltitudeBelow { deg: 20.0 },
                    dither: Some(DitherPolicy {
                        every_n: 0,
                        amount_px: -1.0,
                        ra_only: None,
                        settle: Settle::default(),
                    }),
                    auto_reject: RejectRules::default(),
                }),
                Block::Wait(WaitSpec { until: None, seconds: None }),
                Block::Calibration(CalibrationBlock {
                    name: None,
                    kind: FrameKind::Dark,
                    count: 0,
                    exposure_s: 0.0,
                    iso: None,
                    gain: None,
                    prompt: None,
                }),
            ],
        };
        let errs = seq.validate().unwrap_err();
        for needle in ["schema", "name is empty", "precondition", "expose instruction", "ra_deg 400", "both ra_deg"] {
            assert!(errs.iter().any(|e| e.contains(needle)), "missing {needle:?} in {errs:#?}");
        }
        for needle in ["every_n", "dither amount", "exactly one", "count must be", "invalid exposure"] {
            assert!(errs.iter().any(|e| e.contains(needle)), "missing {needle:?} in {errs:#?}");
        }
    }

    #[test]
    fn unknown_block_type_is_a_parse_error() {
        let err = Sequence::from_json(r#"{"name":"t","blocks":[{"type":"slew"}]}"#).unwrap_err();
        assert!(matches!(err, crate::CaptureError::Parse(_)), "{err}");
    }
}
