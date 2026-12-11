//! Alerts (design §4.7): types, de-duplication with cooldown, the dew heuristic and system
//! probes (free disk space, laptop battery).

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// Severity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AlertLevel {
    Info,
    Warning,
    Critical,
}

/// Alert sources.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlertKind {
    GuideStarLost,
    GuideRms,
    /// Guiding did not recover within the gate timeout; the sequence paused.
    GuidingTimeout,
    GuiderError,
    /// Star count or background jump.
    Clouds,
    /// HFR rising while the star count falls.
    Dew,
    /// Many consecutive rejected frames.
    Rejects,
    CameraDisconnected,
    CameraError,
    DiskSpace,
    Battery,
    /// The sequence needs the user (calibration prompt).
    UserAction,
    SequenceFinished,
    SequenceFailed,
}

impl AlertKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::GuideStarLost => "guide_star_lost",
            Self::GuideRms => "guide_rms",
            Self::GuidingTimeout => "guiding_timeout",
            Self::GuiderError => "guider_error",
            Self::Clouds => "clouds",
            Self::Dew => "dew",
            Self::Rejects => "rejects",
            Self::CameraDisconnected => "camera_disconnected",
            Self::CameraError => "camera_error",
            Self::DiskSpace => "disk_space",
            Self::Battery => "battery",
            Self::UserAction => "user_action",
            Self::SequenceFinished => "sequence_finished",
            Self::SequenceFailed => "sequence_failed",
        }
    }

    /// Kinds that are never throttled (each occurrence matters).
    fn unthrottled(self) -> bool {
        matches!(self, Self::SequenceFinished | Self::SequenceFailed | Self::UserAction)
    }
}

/// Alert thresholds used by the sequencer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AlertConfig {
    /// Repeats of an alert key within this many seconds are suppressed.
    pub cooldown_s: f64,
    /// Warn when the output volume has less free space than this.
    pub disk_warn_bytes: u64,
    /// Pause the sequence below this.
    pub disk_min_bytes: u64,
    /// Battery warnings apply only when running on battery.
    pub battery_warn_percent: f64,
    pub battery_critical_percent: f64,
    /// Light frames in the dew trend window.
    pub dew_window: usize,
    pub dew_min_hfr_rise: f64,
    pub dew_min_star_drop: f64,
    /// Alert after this many consecutive rejected frames.
    pub consecutive_rejects: u32,
}

impl Default for AlertConfig {
    fn default() -> Self {
        Self {
            cooldown_s: 300.0,
            disk_warn_bytes: 2 << 30,
            disk_min_bytes: 256 << 20,
            battery_warn_percent: 25.0,
            battery_critical_percent: 10.0,
            dew_window: 6,
            dew_min_hfr_rise: 0.15,
            dew_min_star_drop: 0.15,
            consecutive_rejects: 4,
        }
    }
}

/// One alert. Alerts with the same `key` within the cooldown are suppressed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Alert {
    pub level: AlertLevel,
    pub kind: AlertKind,
    pub message: String,
    /// De-duplication key (defaults to the kind; add a suffix to separate instances).
    pub key: String,
}

impl Alert {
    pub fn new(level: AlertLevel, kind: AlertKind, message: impl Into<String>) -> Self {
        Self { level, kind, message: message.into(), key: kind.as_str().to_owned() }
    }

    pub fn with_key(mut self, key: impl Into<String>) -> Self {
        self.key = key.into();
        self
    }
}

/// Suppresses repeats of the same alert key within a cooldown. A more severe alert with the
/// same key always passes.
#[derive(Debug)]
pub struct AlertThrottle {
    cooldown: Duration,
    last: HashMap<String, (Instant, AlertLevel)>,
}

impl AlertThrottle {
    pub fn new(cooldown: Duration) -> Self {
        Self { cooldown, last: HashMap::new() }
    }

    /// Whether `alert` should be delivered at `now` (and record it if so).
    pub fn admit(&mut self, alert: &Alert, now: Instant) -> bool {
        if alert.kind.unthrottled() {
            return true;
        }
        if let Some(&(at, level)) = self.last.get(&alert.key)
            && now.duration_since(at) < self.cooldown
            && alert.level <= level
        {
            return false;
        }
        self.last.insert(alert.key.clone(), (now, alert.level));
        true
    }

    /// Forget a key so the next alert with it passes (e.g. after recovery).
    pub fn reset(&mut self, key: &str) {
        self.last.remove(key);
    }
}

/// Dew heuristic: over the last `window` light frames the HFR rises steadily while the star
/// count falls (there is no dew sensor). Uses least-squares trends so single noisy frames
/// neither trigger nor mask it.
#[derive(Clone, Debug)]
pub struct DewDetector {
    window: usize,
    min_hfr_rise: f64,
    min_star_drop: f64,
    samples: VecDeque<(f64, f64)>,
}

/// Evidence for dew.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct DewWarning {
    /// Fractional HFR increase across the window (fitted).
    pub hfr_rise: f64,
    /// Fractional star-count decrease across the window (fitted).
    pub star_drop: f64,
}

/// Least-squares line through `y` at x = 0..n; returns (value at start, value at end, fraction
/// of successive steps that went up).
fn trend(y: &[f64]) -> (f64, f64, f64) {
    let n = y.len() as f64;
    let mx = (n - 1.0) / 2.0;
    let my = y.iter().sum::<f64>() / n;
    let (mut sxy, mut sxx) = (0.0, 0.0);
    for (i, v) in y.iter().enumerate() {
        let dx = i as f64 - mx;
        sxy += dx * (v - my);
        sxx += dx * dx;
    }
    let slope = if sxx > 0.0 { sxy / sxx } else { 0.0 };
    let ups = y.windows(2).filter(|w| w[1] > w[0]).count() as f64 / (n - 1.0).max(1.0);
    (my - slope * mx, my + slope * mx, ups)
}

impl DewDetector {
    pub fn new(window: usize, min_hfr_rise: f64, min_star_drop: f64) -> Self {
        Self { window: window.max(3), min_hfr_rise, min_star_drop, samples: VecDeque::new() }
    }

    pub fn clear(&mut self) {
        self.samples.clear();
    }

    /// Add a frame's median HFR and star count; returns a warning when the trend matches.
    pub fn push(&mut self, hfr: f64, stars: usize) -> Option<DewWarning> {
        if !(hfr.is_finite() && hfr > 0.0) {
            return None;
        }
        if self.samples.len() == self.window {
            self.samples.pop_front();
        }
        self.samples.push_back((hfr, stars as f64));
        if self.samples.len() < self.window {
            return None;
        }
        let h: Vec<f64> = self.samples.iter().map(|s| s.0).collect();
        let s: Vec<f64> = self.samples.iter().map(|s| s.1).collect();
        let (h0, h1, h_ups) = trend(&h);
        let (s0, s1, s_ups) = trend(&s);
        let hfr_rise = if h0 > 0.0 { h1 / h0 - 1.0 } else { 0.0 };
        let star_drop = if s0 > 0.0 { 1.0 - s1 / s0 } else { 0.0 };
        // "Steadily": most steps go the same way.
        let steady = h_ups >= 0.6 && s_ups <= 0.4;
        (steady && hfr_rise >= self.min_hfr_rise && star_drop >= self.min_star_drop)
            .then_some(DewWarning { hfr_rise, star_drop })
    }
}

/// Laptop battery state.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct BatteryStatus {
    pub percent: f64,
    /// Running on mains power (charging or full).
    pub on_ac: bool,
}

/// System checks the sequencer runs before each exposure.
pub trait SystemProbe: Send + Sync {
    /// Bytes available to the current user on the volume holding `path`.
    fn free_disk_bytes(&self, path: &Path) -> Option<u64>;
    /// Battery state, or `None` on machines without a battery.
    fn battery(&self) -> Option<BatteryStatus>;
}

/// Real probe: free space via `fs4`, battery via `GetSystemPowerStatus` (Windows) or
/// `/sys/class/power_supply` (Linux).
#[derive(Clone, Copy, Debug, Default)]
pub struct StdSystemProbe;

impl SystemProbe for StdSystemProbe {
    fn free_disk_bytes(&self, path: &Path) -> Option<u64> {
        // The output folder may not exist yet; walk up to an existing ancestor.
        let mut p = Some(path);
        while let Some(dir) = p {
            if dir.exists() {
                return fs4::available_space(dir).ok();
            }
            p = dir.parent();
        }
        None
    }

    fn battery(&self) -> Option<BatteryStatus> {
        battery_impl()
    }
}

#[cfg(windows)]
fn battery_impl() -> Option<BatteryStatus> {
    use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    let mut s = SYSTEM_POWER_STATUS {
        ACLineStatus: 0,
        BatteryFlag: 0,
        BatteryLifePercent: 0,
        SystemStatusFlag: 0,
        BatteryLifeTime: 0,
        BatteryFullLifeTime: 0,
    };
    // SAFETY: `s` is a valid, writable SYSTEM_POWER_STATUS for the duration of the call.
    let ok = unsafe { GetSystemPowerStatus(&mut s) };
    // BatteryFlag 128 = no system battery; 255 / percent 255 = unknown.
    if ok == 0 || s.BatteryFlag == 128 || s.BatteryFlag == 255 || s.BatteryLifePercent > 100 {
        return None;
    }
    Some(BatteryStatus { percent: f64::from(s.BatteryLifePercent), on_ac: s.ACLineStatus == 1 })
}

#[cfg(target_os = "linux")]
fn battery_impl() -> Option<BatteryStatus> {
    let dir = std::fs::read_dir("/sys/class/power_supply").ok()?;
    for entry in dir.flatten() {
        let p = entry.path();
        let kind = std::fs::read_to_string(p.join("type")).unwrap_or_default();
        if kind.trim() != "Battery" {
            continue;
        }
        let percent: f64 = std::fs::read_to_string(p.join("capacity")).ok()?.trim().parse().ok()?;
        let status = std::fs::read_to_string(p.join("status")).unwrap_or_default();
        let on_ac = matches!(status.trim(), "Charging" | "Full" | "Not charging");
        return Some(BatteryStatus { percent, on_ac });
    }
    None
}

#[cfg(not(any(windows, target_os = "linux")))]
fn battery_impl() -> Option<BatteryStatus> {
    None
}

/// Settable probe for tests.
#[derive(Debug, Default)]
pub struct FakeSystemProbe {
    disk: Mutex<Option<u64>>,
    battery: Mutex<Option<BatteryStatus>>,
}

impl FakeSystemProbe {
    /// Plenty of disk, no battery.
    pub fn new() -> Self {
        Self { disk: Mutex::new(Some(1 << 40)), battery: Mutex::new(None) }
    }
    pub fn set_free_disk(&self, bytes: Option<u64>) {
        *self.disk.lock().unwrap_or_else(|e| e.into_inner()) = bytes;
    }
    pub fn set_battery(&self, b: Option<BatteryStatus>) {
        *self.battery.lock().unwrap_or_else(|e| e.into_inner()) = b;
    }
}

impl SystemProbe for FakeSystemProbe {
    fn free_disk_bytes(&self, _: &Path) -> Option<u64> {
        *self.disk.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn battery(&self) -> Option<BatteryStatus> {
        *self.battery.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn throttle_dedups_within_cooldown_but_lets_escalations_through() {
        let mut t = AlertThrottle::new(Duration::from_secs(60));
        let now = Instant::now();
        let warn = Alert::new(AlertLevel::Warning, AlertKind::Clouds, "clouds");
        assert!(t.admit(&warn, now));
        assert!(!t.admit(&warn, now + Duration::from_secs(10)));
        let crit = Alert { level: AlertLevel::Critical, ..warn.clone() };
        assert!(t.admit(&crit, now + Duration::from_secs(11)));
        assert!(t.admit(&warn, now + Duration::from_secs(80)));
        let other = warn.clone().with_key("clouds:2");
        assert!(t.admit(&other, now + Duration::from_secs(81)));
        t.reset("clouds");
        assert!(t.admit(&warn, now + Duration::from_secs(82)));
        let done = Alert::new(AlertLevel::Info, AlertKind::SequenceFinished, "done");
        assert!(t.admit(&done, now) && t.admit(&done, now));
    }

    #[test]
    fn dew_detector_needs_a_steady_trend() {
        let mut d = DewDetector::new(6, 0.15, 0.15);
        // Stable conditions with noise: no warning.
        for (h, s) in [(2.0, 100), (2.1, 96), (1.95, 103), (2.05, 99), (2.0, 101), (2.08, 97), (1.98, 100)] {
            assert!(d.push(h, s).is_none());
        }
        d.clear();
        // Dew forming: HFR creeping up, stars fading.
        let mut warned = None;
        for i in 0..6 {
            warned = d.push(2.0 + 0.12 * f64::from(i), 100 - 6 * i as usize);
        }
        let w = warned.expect("dew trend detected");
        assert!(w.hfr_rise > 0.25 && w.star_drop > 0.25, "{w:?}");
        // HFR rising alone (focus slip) is not dew.
        d.clear();
        for i in 0..6 {
            assert!(d.push(2.0 + 0.12 * f64::from(i), 100).is_none());
        }
    }

    #[test]
    fn std_probe_reports_free_space() {
        let dir = std::env::temp_dir().join("astro-capture-no-such-dir").join("nested");
        let free = StdSystemProbe.free_disk_bytes(&dir).expect("temp volume has a size");
        assert!(free > 0);
        // Battery may or may not exist; it must not panic.
        let _ = StdSystemProbe.battery();
    }
}
