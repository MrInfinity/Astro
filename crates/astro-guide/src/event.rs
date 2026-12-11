//! PHD2 event messages.

use serde::Serialize;
use serde_json::Value;

/// One guide step, as reported in PHD2's `GuideStep` event (distances in guide-camera pixels).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct GuideStep {
    pub frame: u64,
    /// Seconds since guiding started.
    pub time: f64,
    pub dx: f64,
    pub dy: f64,
    /// Raw (uncorrected) RA and Dec errors in pixels.
    pub ra_raw: f64,
    pub dec_raw: f64,
    pub star_mass: Option<f64>,
    pub snr: Option<f64>,
    pub hfd: Option<f64>,
}

/// Events PHD2 sends on its event server. Unknown events are kept as [`Phd2Event::Other`].
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Phd2Event {
    Version { phd_version: String, msg_version: i64 },
    AppState { state: String },
    GuideStep(GuideStep),
    StarLost { frame: u64, snr: Option<f64>, status: Option<String> },
    SettleBegin,
    Settling { distance: f64, time: f64, settle_time: f64, star_locked: bool },
    SettleDone { status: i64, error: Option<String>, total_frames: u64, dropped_frames: u64 },
    GuidingDithered { dx: f64, dy: f64 },
    StartGuiding,
    GuidingStopped,
    Paused,
    Resumed,
    LockPositionLost,
    Alert { message: String, kind: String },
    Other { name: String },
}

fn f(v: &Value, k: &str) -> Option<f64> {
    v.get(k).and_then(Value::as_f64)
}

fn s(v: &Value, k: &str) -> Option<String> {
    v.get(k).and_then(Value::as_str).map(str::to_owned)
}

impl Phd2Event {
    /// Parse a message that carries an `"Event"` field.
    pub fn parse(v: &Value) -> Option<Self> {
        let name = v.get("Event")?.as_str()?;
        let u = |k| v.get(k).and_then(Value::as_u64).unwrap_or(0);
        Some(match name {
            "Version" => Self::Version {
                phd_version: s(v, "PHDVersion").unwrap_or_default(),
                msg_version: v.get("MsgVersion").and_then(Value::as_i64).unwrap_or(0),
            },
            "AppState" => Self::AppState { state: s(v, "State").unwrap_or_default() },
            "GuideStep" => Self::GuideStep(GuideStep {
                frame: u("Frame"),
                time: f(v, "Time").unwrap_or(0.0),
                dx: f(v, "dx").unwrap_or(0.0),
                dy: f(v, "dy").unwrap_or(0.0),
                ra_raw: f(v, "RADistanceRaw").unwrap_or(0.0),
                dec_raw: f(v, "DECDistanceRaw").unwrap_or(0.0),
                star_mass: f(v, "StarMass"),
                snr: f(v, "SNR"),
                hfd: f(v, "HFD"),
            }),
            "StarLost" => Self::StarLost { frame: u("Frame"), snr: f(v, "SNR"), status: s(v, "Status") },
            "SettleBegin" => Self::SettleBegin,
            "Settling" => Self::Settling {
                distance: f(v, "Distance").unwrap_or(0.0),
                time: f(v, "Time").unwrap_or(0.0),
                settle_time: f(v, "SettleTime").unwrap_or(0.0),
                star_locked: v.get("StarLocked").and_then(Value::as_bool).unwrap_or(false),
            },
            "SettleDone" => Self::SettleDone {
                status: v.get("Status").and_then(Value::as_i64).unwrap_or(1),
                error: s(v, "Error"),
                total_frames: u("TotalFrames"),
                dropped_frames: u("DroppedFrames"),
            },
            "GuidingDithered" => Self::GuidingDithered { dx: f(v, "dx").unwrap_or(0.0), dy: f(v, "dy").unwrap_or(0.0) },
            "StartGuiding" => Self::StartGuiding,
            "GuidingStopped" => Self::GuidingStopped,
            "Paused" => Self::Paused,
            "Resumed" => Self::Resumed,
            "LockPositionLost" => Self::LockPositionLost,
            "Alert" => Self::Alert { message: s(v, "Msg").unwrap_or_default(), kind: s(v, "Type").unwrap_or_default() },
            other => Self::Other { name: other.to_owned() },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_real_phd2_messages() {
        // Shapes copied from the PHD2 EventMonitoring documentation.
        let step = json!({"Event":"GuideStep","Timestamp":1.7e9,"Host":"h","Inst":1,"Frame":12,"Time":24.3,
            "Mount":"On Camera","dx":0.3,"dy":-0.2,"RADistanceRaw":0.31,"DECDistanceRaw":-0.18,
            "RADistanceGuide":0.2,"DECDistanceGuide":0.0,"StarMass":12000.0,"SNR":40.1,"HFD":2.4,"AvgDist":0.3});
        let Some(Phd2Event::GuideStep(g)) = Phd2Event::parse(&step) else { panic!() };
        assert_eq!((g.frame, g.ra_raw, g.snr), (12, 0.31, Some(40.1)));
        let done = json!({"Event":"SettleDone","Status":1,"Error":"timed-out","TotalFrames":10,"DroppedFrames":2});
        assert_eq!(
            Phd2Event::parse(&done),
            Some(Phd2Event::SettleDone {
                status: 1,
                error: Some("timed-out".into()),
                total_frames: 10,
                dropped_frames: 2
            })
        );
        assert_eq!(
            Phd2Event::parse(&json!({"Event":"Calibrating"})),
            Some(Phd2Event::Other { name: "Calibrating".into() })
        );
        assert_eq!(Phd2Event::parse(&json!({"jsonrpc":"2.0","result":0,"id":1})), None);
    }
}
