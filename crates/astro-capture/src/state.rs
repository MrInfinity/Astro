//! The sequencer's state machine.
//!
//! ```text
//!            start                       pause / guider timeout / camera lost
//!   Idle ───────────► Running ◄──────────────────────────────► Paused
//!   Finished ─start─►   │  ▲  ◄─ resume ── WaitingForUser (calibration prompt)
//!   Failed ───start─►   │  └── gate ok ──► WaitingForGuider (settling / star lost / RMS)
//!                       │ abort (from any active state)
//!                       ▼
//!                    Stopping ──► Finished { outcome: aborted }
//!   Running ── last block done ──► Finished { outcome: completed }
//!   any active state ── fatal error ──► Failed { error }
//! ```
//!
//! Every accepted transition is broadcast as a `sequence.state` event and logged; illegal
//! transitions (e.g. `Stopping → Running` when an abort races with a resume) are refused.

use serde::{Deserialize, Serialize};

/// How a finished sequence ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Completed,
    Aborted,
}

/// Sequencer state.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum RunnerState {
    #[default]
    Idle,
    Running {
        /// Index of the current block.
        block: usize,
        block_name: String,
        /// Index of the current instruction within a target block (0 otherwise).
        instruction: usize,
        /// What is happening ("light 180 s", "waiting for preconditions", …).
        activity: String,
    },
    Paused {
        reason: String,
    },
    WaitingForUser {
        prompt: String,
    },
    WaitingForGuider {
        reason: String,
    },
    Stopping,
    Finished {
        outcome: Outcome,
    },
    Failed {
        error: String,
    },
}

impl RunnerState {
    /// Short name of the variant (`"running"`, `"paused"`, …).
    pub fn name(&self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Running { .. } => "running",
            Self::Paused { .. } => "paused",
            Self::WaitingForUser { .. } => "waiting_for_user",
            Self::WaitingForGuider { .. } => "waiting_for_guider",
            Self::Stopping => "stopping",
            Self::Finished { .. } => "finished",
            Self::Failed { .. } => "failed",
        }
    }

    /// A sequence is loaded and not yet finished.
    pub fn is_active(&self) -> bool {
        matches!(
            self,
            Self::Running { .. } | Self::Paused { .. } | Self::WaitingForUser { .. } | Self::WaitingForGuider { .. }
        )
    }

    /// A new sequence may be started.
    pub fn can_start(&self) -> bool {
        matches!(self, Self::Idle | Self::Finished { .. } | Self::Failed { .. })
    }

    /// The run has ended.
    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Finished { .. } | Self::Failed { .. })
    }

    /// Whether the machine may move from `self` to `next`.
    pub fn can_transition_to(&self, next: &Self) -> bool {
        use RunnerState::*;
        matches!(
            (self, next),
            (Idle | Finished { .. } | Failed { .. }, Running { .. })
                | (
                    Running { .. },
                    Running { .. }
                        | Paused { .. }
                        | WaitingForUser { .. }
                        | WaitingForGuider { .. }
                        | Stopping
                        | Finished { .. }
                        | Failed { .. },
                )
                | (Paused { .. } | WaitingForUser { .. }, Running { .. } | Stopping | Failed { .. })
                | (
                    WaitingForGuider { .. },
                    Running { .. } | WaitingForGuider { .. } | Paused { .. } | Stopping | Failed { .. },
                )
                | (Stopping, Finished { .. } | Failed { .. })
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn running() -> RunnerState {
        RunnerState::Running { block: 0, block_name: "b".into(), instruction: 0, activity: String::new() }
    }

    #[test]
    fn transition_table() {
        let paused = RunnerState::Paused { reason: "x".into() };
        let user = RunnerState::WaitingForUser { prompt: "cover".into() };
        let guider = RunnerState::WaitingForGuider { reason: "settling".into() };
        let done = RunnerState::Finished { outcome: Outcome::Completed };
        assert!(RunnerState::Idle.can_transition_to(&running()));
        assert!(!RunnerState::Idle.can_transition_to(&paused));
        for s in [&paused, &user, &guider] {
            assert!(running().can_transition_to(s));
            assert!(s.can_transition_to(&running()));
            assert!(s.can_transition_to(&RunnerState::Stopping));
        }
        assert!(!paused.can_transition_to(&user));
        assert!(guider.can_transition_to(&paused));
        assert!(!RunnerState::Stopping.can_transition_to(&running()), "abort wins over resume");
        assert!(RunnerState::Stopping.can_transition_to(&RunnerState::Finished { outcome: Outcome::Aborted }));
        assert!(done.can_transition_to(&running()));
        assert!(!done.can_transition_to(&paused));
        assert!(done.is_terminal() && done.can_start() && !done.is_active());
    }

    #[test]
    fn serializes_with_a_state_tag() {
        let s = RunnerState::WaitingForUser { prompt: "Cover the scope".into() };
        let json = serde_json::to_string(&s).unwrap();
        assert_eq!(json, r#"{"state":"waiting_for_user","prompt":"Cover the scope"}"#);
        assert_eq!(serde_json::from_str::<RunnerState>(&json).unwrap(), s);
    }
}
