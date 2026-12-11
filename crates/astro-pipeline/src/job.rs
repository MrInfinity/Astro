//! Jobs run by `astro-worker`, and the line protocol it speaks on stdout.
//!
//! `astrod` starts `astro-worker run <job.json>` as a child process so a crash or out-of-memory
//! during processing can never take down capture. The worker prints one JSON object per line
//! ([`WorkerMessage`]); writing `cancel` (or closing stdin) asks it to stop.

use serde::{Deserialize, Serialize};

use crate::{Progress, StackPlan};

pub const JOB_SCHEMA: &str = "astro-app/job@1";

/// A unit of work for the worker.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum JobSpec {
    /// Calibrate, register and integrate.
    Stack { plan: Box<StackPlan> },
    /// Evaluate a post-processing recipe (`astro-app/recipe@1`) and write its output.
    Render {
        recipe: serde_json::Value,
        inputs: std::collections::BTreeMap<String, std::path::PathBuf>,
        output: std::path::PathBuf,
    },
}

impl JobSpec {
    pub fn label(&self) -> String {
        match self {
            JobSpec::Stack { plan } => format!("stack {}", if plan.name.is_empty() { "untitled" } else { &plan.name }),
            JobSpec::Render { output, .. } => format!("render {}", output.display()),
        }
    }
}

/// One line of worker output.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WorkerMessage {
    Started { label: String },
    Progress(Progress),
    Log { level: String, message: String },
    Done { result: serde_json::Value },
    Failed { error: String },
    Cancelled,
}

impl WorkerMessage {
    pub fn to_line(&self) -> String {
        serde_json::to_string(self).expect("serializable")
    }

    pub fn parse(line: &str) -> Option<Self> {
        serde_json::from_str(line.trim()).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Stage;

    #[test]
    fn message_round_trip() {
        let m = WorkerMessage::Progress(Progress { stage: Stage::Integrate, fraction: 0.5, message: "x".into() });
        let line = m.to_line();
        assert!(line.contains(r#""type":"progress""#) && line.contains(r#""stage":"integrate""#), "{line}");
        assert!(matches!(WorkerMessage::parse(&line), Some(WorkerMessage::Progress(p)) if p.fraction == 0.5));
        let job = JobSpec::Stack { plan: Box::default() };
        let s = serde_json::to_string(&job).unwrap();
        assert!(s.starts_with(r#"{"kind":"stack""#));
        let back: JobSpec = serde_json::from_str(&s).unwrap();
        assert_eq!(back.label(), "stack untitled");
    }
}
