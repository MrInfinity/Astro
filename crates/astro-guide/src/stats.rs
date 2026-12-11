//! Rolling guiding statistics.

use std::collections::VecDeque;

use serde::Serialize;

use crate::GuideStep;

/// RMS of the raw RA/Dec errors over the last `window` guide steps.
#[derive(Clone, Debug)]
pub struct GuideStats {
    window: usize,
    steps: VecDeque<(f64, f64)>,
    pixel_scale_arcsec: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct GuideRms {
    pub ra_px: f64,
    pub dec_px: f64,
    pub total_px: f64,
    pub ra_arcsec: Option<f64>,
    pub dec_arcsec: Option<f64>,
    pub total_arcsec: Option<f64>,
    pub samples: usize,
}

impl GuideStats {
    pub fn new(window: usize, pixel_scale_arcsec: Option<f64>) -> Self {
        Self { window: window.max(1), steps: VecDeque::new(), pixel_scale_arcsec }
    }

    pub fn set_pixel_scale(&mut self, arcsec_per_px: Option<f64>) {
        self.pixel_scale_arcsec = arcsec_per_px;
    }

    pub fn push(&mut self, step: &GuideStep) {
        if self.steps.len() == self.window {
            self.steps.pop_front();
        }
        self.steps.push_back((step.ra_raw, step.dec_raw));
    }

    pub fn clear(&mut self) {
        self.steps.clear();
    }

    pub fn rms(&self) -> Option<GuideRms> {
        let n = self.steps.len();
        if n == 0 {
            return None;
        }
        // RMS about the mean, as PHD2 reports it.
        let rms = |sel: fn(&(f64, f64)) -> f64| {
            let mean = self.steps.iter().map(sel).sum::<f64>() / n as f64;
            (self.steps.iter().map(|s| (sel(s) - mean).powi(2)).sum::<f64>() / n as f64).sqrt()
        };
        let (ra, dec) = (rms(|s| s.0), rms(|s| s.1));
        let total = ra.hypot(dec);
        let scale = |v: f64| self.pixel_scale_arcsec.map(|k| v * k);
        Some(GuideRms {
            ra_px: ra,
            dec_px: dec,
            total_px: total,
            ra_arcsec: scale(ra),
            dec_arcsec: scale(dec),
            total_arcsec: scale(total),
            samples: n,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(ra: f64, dec: f64) -> GuideStep {
        GuideStep {
            frame: 0,
            time: 0.0,
            dx: 0.0,
            dy: 0.0,
            ra_raw: ra,
            dec_raw: dec,
            star_mass: None,
            snr: None,
            hfd: None,
        }
    }

    #[test]
    fn rms_of_known_series() {
        let mut s = GuideStats::new(4, Some(2.0));
        assert!(s.rms().is_none());
        for (ra, dec) in [(1.0, 0.0), (-1.0, 0.0), (1.0, 0.0), (-1.0, 0.0), (1.0, 0.0)] {
            s.push(&step(ra, dec));
        }
        let r = s.rms().unwrap();
        assert_eq!(r.samples, 4);
        assert!((r.ra_px - 1.0).abs() < 1e-12 && r.dec_px == 0.0);
        assert_eq!(r.total_arcsec, Some(2.0));
    }
}
