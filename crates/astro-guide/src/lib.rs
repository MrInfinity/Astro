//! PHD2 integration.
//!
//! * [`client::Phd2Client`]: talks to PHD2's event server (TCP port 4400 + instance − 1),
//!   newline-delimited JSON: asynchronous events plus JSON-RPC 2.0 calls.
//!   Protocol reference: <https://github.com/OpenPHDGuiding/phd2/wiki/EventMonitoring>.
//! * [`fake::FakePhd2`]: a server that speaks the same protocol, guiding the simulated
//!   mount in `astro-devices`, so the full capture flow can be tested without hardware.
//! * [`stats::GuideStats`]: rolling RMS of guide errors.

pub mod client;
pub mod event;
pub mod fake;
pub mod stats;

pub use client::{Phd2Client, Settle, SettleOutcome};
pub use event::{GuideStep, Phd2Event};

/// Default PHD2 event-server port for instance 1.
pub const DEFAULT_PORT: u16 = 4400;

#[derive(Debug, thiserror::Error)]
pub enum GuideError {
    #[error("cannot reach PHD2: {0}")]
    Connect(std::io::Error),
    #[error("connection to PHD2 lost")]
    Disconnected,
    #[error("PHD2 error {code}: {message}")]
    Rpc { code: i64, message: String },
    #[error("timed out waiting for PHD2 ({0})")]
    Timeout(String),
    #[error("guider did not settle: {0}")]
    SettleFailed(String),
    #[error("unexpected PHD2 reply: {0}")]
    Protocol(String),
}

pub type Result<T, E = GuideError> = std::result::Result<T, E>;
