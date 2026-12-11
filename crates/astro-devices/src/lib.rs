//! Hardware abstraction layer.
//!
//! Every device implements [`Device`] (identity, connection, state) plus one role trait
//! ([`Camera`], [`Mount`], …). Capabilities are declared explicitly so the sequencer and the
//! UI adapt to the rig instead of assuming one. Drivers in M0: simulated camera and mount
//! ([`sim`]). The Nikon SDK bridge, serial shutter and manual Star Adventurer drivers arrive
//! in M3; ASCOM Alpaca, INDI and gphoto2 in M7.

use std::sync::Arc;

use astro_core::{CfaPattern, FrameKind, FrameMeta, Image};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

pub mod sim;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DeviceKind {
    Camera,
    Mount,
    Guider,
    Focuser,
    FilterWheel,
}

/// Connection state, published through a `watch` channel.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "lowercase")]
pub enum ConnectionState {
    Disconnected,
    Connecting,
    Connected,
    Busy { activity: String },
    Error { message: String },
}

#[derive(Clone, Debug, Serialize)]
pub struct DeviceInfo {
    /// Stable id used in the API (`sim-camera`, `nikon-d5600-1234`, …).
    pub id: String,
    pub name: String,
    pub driver: String,
    pub kind: DeviceKind,
    /// Free-form capability flags for the UI (`"bulb"`, `"liveview"`, `"ra-only"`, …).
    pub capabilities: Vec<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum DeviceError {
    #[error("device is not connected")]
    NotConnected,
    #[error("device is busy: {0}")]
    Busy(String),
    #[error("cancelled")]
    Cancelled,
    #[error("not supported by this device: {0}")]
    Unsupported(String),
    #[error("invalid request: {0}")]
    Invalid(String),
    #[error("{0}")]
    Failed(String),
}

pub type Result<T, E = DeviceError> = std::result::Result<T, E>;

#[async_trait]
pub trait Device: Send + Sync {
    fn info(&self) -> DeviceInfo;
    async fn connect(&self) -> Result<()>;
    async fn disconnect(&self) -> Result<()>;
    fn state(&self) -> watch::Receiver<ConnectionState>;
}

/// Static sensor description.
#[derive(Clone, Debug, Serialize)]
pub struct SensorInfo {
    pub width: usize,
    pub height: usize,
    pub pixel_um: f64,
    pub cfa: Option<CfaPattern>,
    pub bit_depth: u32,
    pub iso_values: Vec<u32>,
    pub min_exposure_s: f64,
    pub max_exposure_s: f64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ExposureRequest {
    pub duration_s: f64,
    pub kind: FrameKind,
    #[serde(default)]
    pub iso: Option<u32>,
    #[serde(default)]
    pub gain: Option<f64>,
}

/// A frame straight from a camera.
#[derive(Clone, Debug)]
pub struct CapturedFrame {
    pub image: Image,
    pub meta: FrameMeta,
}

#[async_trait]
pub trait Camera: Device {
    fn sensor(&self) -> SensorInfo;
    /// Take one exposure. Honors `cancel` (aborts and returns [`DeviceError::Cancelled`]).
    async fn expose(&self, req: ExposureRequest, cancel: CancellationToken) -> Result<CapturedFrame>;
}

#[derive(Clone, Debug, Serialize)]
pub struct MountCapabilities {
    pub can_slew: bool,
    pub can_pulse_guide: bool,
    pub can_set_tracking: bool,
    /// Tracks/guides in right ascension only (star trackers): dithers must be RA-only.
    pub ra_only: bool,
}

#[async_trait]
pub trait Mount: Device {
    fn capabilities(&self) -> MountCapabilities;
    fn tracking(&self) -> bool;
    async fn set_tracking(&self, on: bool) -> Result<()>;
}

/// A registered device with typed access to its role.
#[derive(Clone)]
pub enum AnyDevice {
    Camera(Arc<dyn Camera>),
    Mount(Arc<dyn Mount>),
}

impl AnyDevice {
    pub fn device(&self) -> &dyn Device {
        match self {
            Self::Camera(c) => c.as_ref(),
            Self::Mount(m) => m.as_ref(),
        }
    }
}

/// Small helper drivers use to own their connection state.
pub struct StateCell {
    tx: watch::Sender<ConnectionState>,
}

impl Default for StateCell {
    fn default() -> Self {
        Self { tx: watch::Sender::new(ConnectionState::Disconnected) }
    }
}

impl StateCell {
    pub fn set(&self, s: ConnectionState) {
        self.tx.send_replace(s);
    }
    pub fn get(&self) -> ConnectionState {
        self.tx.borrow().clone()
    }
    pub fn subscribe(&self) -> watch::Receiver<ConnectionState> {
        self.tx.subscribe()
    }
    pub fn is_connected(&self) -> bool {
        matches!(self.get(), ConnectionState::Connected | ConnectionState::Busy { .. })
    }
}
