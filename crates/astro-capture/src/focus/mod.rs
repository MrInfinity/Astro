//! Focus aids (design §4.3).
//!
//! * [`hfr_focus`]: loops short exposures and streams the HFR series with a best-so-far marker
//!   (manual focusing: turn the knob, watch the curve).
//! * [`bahtinov`]: measures a Bahtinov-mask diffraction pattern.

pub mod bahtinov;

use std::sync::Arc;

use astro_core::Image;
use astro_devices::{Camera, ExposureRequest};
use astro_stars::DetectOptions;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// A rectangle in image pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Roi {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}

impl Roi {
    /// Whether the ROI lies inside a `width × height` image and is non-empty.
    pub fn fits(&self, width: usize, height: usize) -> bool {
        self.width > 0 && self.height > 0 && self.x + self.width <= width && self.y + self.height <= height
    }
}

/// Copy `roi` out of `image` (all channels). For CFA mosaics pass `even = true` so the crop
/// starts on an even pixel and keeps the Bayer phase. Returns `None` when the ROI is outside.
pub fn crop(image: &Image, roi: Roi, even: bool) -> Option<Image> {
    let mut r = roi;
    if even {
        r.x &= !1;
        r.y &= !1;
        r.width &= !1;
        r.height &= !1;
    }
    if !r.fits(image.width(), image.height()) {
        return None;
    }
    let mut data = Vec::with_capacity(r.width * r.height * image.channels());
    for plane in image.planes() {
        for y in r.y..r.y + r.height {
            let row = y * image.width();
            data.extend_from_slice(&plane[row + r.x..row + r.x + r.width]);
        }
    }
    Image::from_planar(r.width, r.height, image.channels(), data).ok()
}

/// Settings for [`hfr_focus`].
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct HfrFocusOptions {
    pub exposure_s: f64,
    pub iso: Option<u32>,
    pub gain: Option<f64>,
    /// Stop after this many frames (`None`: until cancelled).
    pub max_frames: Option<u32>,
    /// Measure only this part of the frame.
    pub roi: Option<Roi>,
    pub detect: DetectOptions,
}

impl Default for HfrFocusOptions {
    fn default() -> Self {
        Self { exposure_s: 2.0, iso: None, gain: None, max_frames: None, roi: None, detect: DetectOptions::default() }
    }
}

/// One focus frame.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FocusSample {
    /// 0-based frame number.
    pub index: u32,
    pub utc: Timestamp,
    /// Median HFR (px); `None` when no star was found.
    pub hfr: Option<f64>,
    pub fwhm: Option<f64>,
    pub stars: usize,
    /// Best (lowest) HFR so far and the frame it came from.
    pub best_index: Option<u32>,
    pub best_hfr: Option<f64>,
    /// This frame is the new best.
    pub improved: bool,
}

/// Events streamed by [`hfr_focus`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FocusEvent {
    Sample(FocusSample),
    Error {
        message: String,
    },
    /// Last event of the stream.
    Done {
        frames: u32,
        best_index: Option<u32>,
        best_hfr: Option<f64>,
    },
}

/// HFR series with best-so-far tracking.
#[derive(Clone, Debug, Default)]
pub struct HfrSeries {
    samples: Vec<Option<f64>>,
    best: Option<(u32, f64)>,
}

impl HfrSeries {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.samples.len()
    }

    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    pub fn values(&self) -> &[Option<f64>] {
        &self.samples
    }

    pub fn best(&self) -> Option<(u32, f64)> {
        self.best
    }

    /// Record a measurement; returns the sample to report.
    pub fn push(&mut self, utc: Timestamp, hfr: Option<f64>, fwhm: Option<f64>, stars: usize) -> FocusSample {
        let index = self.samples.len() as u32;
        let hfr = hfr.filter(|h| h.is_finite() && *h > 0.0);
        self.samples.push(hfr);
        let improved = match (hfr, self.best) {
            (Some(_), None) => true,
            (Some(h), Some((_, b))) => h < b,
            (None, _) => false,
        };
        if improved {
            self.best = hfr.map(|h| (index, h));
        }
        FocusSample {
            index,
            utc,
            hfr,
            fwhm,
            stars,
            best_index: self.best.map(|b| b.0),
            best_hfr: self.best.map(|b| b.1),
            improved,
        }
    }
}

/// Loop short exposures on `camera`, measuring HFR, until `cancel`, `max_frames`, a camera
/// error or the receiver being dropped. The stream always ends with [`FocusEvent::Done`]
/// (unless the receiver is gone). Must be called from within a Tokio runtime.
pub fn hfr_focus(
    camera: Arc<dyn Camera>,
    opts: HfrFocusOptions,
    cancel: CancellationToken,
) -> mpsc::Receiver<FocusEvent> {
    let (tx, rx) = mpsc::channel(64);
    tokio::spawn(async move {
        let mut series = HfrSeries::new();
        loop {
            if cancel.is_cancelled() || opts.max_frames.is_some_and(|m| series.len() as u32 >= m) {
                break;
            }
            let req = ExposureRequest {
                duration_s: opts.exposure_s,
                kind: astro_core::FrameKind::Light,
                iso: opts.iso,
                gain: opts.gain,
            };
            let utc = Timestamp::now();
            let frame = match camera.expose(req, cancel.clone()).await {
                Ok(f) => f,
                Err(astro_devices::DeviceError::Cancelled) if cancel.is_cancelled() => break,
                Err(e) => {
                    let _ = tx.send(FocusEvent::Error { message: e.to_string() }).await;
                    break;
                }
            };
            let cfa = frame.meta.cfa;
            let (roi, detect) = (opts.roi, opts.detect.clone());
            let measured = tokio::task::spawn_blocking(move || {
                let img = match roi {
                    Some(r) => crop(&frame.image, r, cfa.is_some())?,
                    None => frame.image,
                };
                Some(astro_stars::detect(&img, cfa, &detect).quality)
            })
            .await;
            let q = match measured {
                Ok(Some(q)) => q,
                Ok(None) => {
                    let _ = tx.send(FocusEvent::Error { message: "ROI is outside the frame".into() }).await;
                    break;
                }
                Err(e) => {
                    let _ = tx.send(FocusEvent::Error { message: format!("analysis failed: {e}") }).await;
                    break;
                }
            };
            let has = q.stars > 0;
            let sample = series.push(utc, has.then_some(q.hfr), has.then_some(q.fwhm), q.stars);
            if tx.send(FocusEvent::Sample(sample)).await.is_err() {
                return;
            }
        }
        let best = series.best();
        let _ = tx
            .send(FocusEvent::Done {
                frames: series.len() as u32,
                best_index: best.map(|b| b.0),
                best_hfr: best.map(|b| b.1),
            })
            .await;
    });
    rx
}

#[cfg(test)]
mod tests {
    use super::*;
    use astro_devices::Device;
    use astro_devices::sim::{SimCamera, SimConfig, SimWorld};

    #[test]
    fn series_tracks_best_so_far() {
        let t = Timestamp::now();
        let mut s = HfrSeries::new();
        assert!(s.push(t, Some(3.0), None, 10).improved);
        assert!(!s.push(t, None, None, 0).improved);
        let x = s.push(t, Some(2.5), None, 12);
        assert!(x.improved && x.best_index == Some(2));
        let y = s.push(t, Some(2.7), None, 12);
        assert_eq!((y.improved, y.best_hfr), (false, Some(2.5)));
        assert_eq!(s.len(), 4);
    }

    #[test]
    fn crop_keeps_bayer_phase() {
        let img = Image::from_planar(4, 4, 1, (0..16).map(|v| v as f32).collect()).unwrap();
        let c = crop(&img, Roi { x: 1, y: 1, width: 3, height: 3 }, true).unwrap();
        assert_eq!((c.width(), c.height()), (2, 2));
        assert_eq!(c.data(), &[0.0, 1.0, 4.0, 5.0]);
        assert!(crop(&img, Roi { x: 3, y: 0, width: 2, height: 1 }, false).is_none());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn hfr_focus_streams_samples_and_stops() {
        let mut cfg = SimConfig::redcat_d5600(240, 160, 2000.0);
        cfg.stars = astro_core::synth::random_star_field(&astro_core::synth::StarFieldParams::for_sensor(
            240, 160, 10.0, 200, 3,
        ));
        let world = SimWorld::new(cfg);
        let cam = Arc::new(SimCamera::new(world));
        cam.connect().await.unwrap();
        let opts = HfrFocusOptions { max_frames: Some(3), exposure_s: 10.0, ..HfrFocusOptions::default() };
        let mut rx = hfr_focus(cam.clone(), opts, CancellationToken::new());
        let mut samples = Vec::new();
        while let Some(ev) = rx.recv().await {
            match ev {
                FocusEvent::Sample(s) => samples.push(s),
                FocusEvent::Done { frames, best_hfr, .. } => {
                    assert_eq!(frames, 3);
                    assert!(best_hfr.is_some());
                }
                FocusEvent::Error { message } => panic!("{message}"),
            }
        }
        assert_eq!(samples.len(), 3);
        assert!(samples.iter().all(|s| s.hfr.is_some_and(|h| h > 0.5 && h < 6.0)), "{samples:?}");

        // Cancellation ends an unbounded loop promptly.
        let cancel = CancellationToken::new();
        let mut rx = hfr_focus(cam, HfrFocusOptions { exposure_s: 10.0, ..HfrFocusOptions::default() }, cancel.clone());
        assert!(matches!(rx.recv().await, Some(FocusEvent::Sample(_))));
        cancel.cancel();
        let mut done = false;
        while let Some(ev) = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv()).await.unwrap() {
            done |= matches!(ev, FocusEvent::Done { .. });
        }
        assert!(done);
    }
}
