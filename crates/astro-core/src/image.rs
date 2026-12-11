//! Planar `f32` image buffer.

use crate::{CoreError, Result};

/// A planar, single-precision image.
///
/// * Channels are stored one after another (`RRR…GGG…BBB…`), which suits
///   per-channel image math and maps directly onto FITS `NAXIS3` and XISF planar storage.
/// * Rows are stored **top-down**: row 0 is the top of the picture as displayed.
///   File readers convert from bottom-up formats on load.
/// * A one-channel image may be a CFA (Bayer) mosaic; the pattern lives in
///   [`crate::FrameMeta::cfa`], not here.
#[derive(Clone, Debug, PartialEq)]
pub struct Image {
    width: usize,
    height: usize,
    channels: usize,
    data: Vec<f32>,
}

impl Image {
    /// A zero-filled image.
    ///
    /// # Panics
    /// If any dimension is zero.
    pub fn new(width: usize, height: usize, channels: usize) -> Self {
        assert!(width > 0 && height > 0 && channels > 0, "image dimensions must be non-zero");
        Self { width, height, channels, data: vec![0.0; width * height * channels] }
    }

    /// Wrap existing planar data.
    pub fn from_planar(width: usize, height: usize, channels: usize, data: Vec<f32>) -> Result<Self> {
        let expected = width * height * channels;
        if width == 0 || height == 0 || channels == 0 || data.len() != expected {
            return Err(CoreError::Dimensions { width, height, channels, expected, actual: data.len() });
        }
        Ok(Self { width, height, channels, data })
    }

    pub fn width(&self) -> usize {
        self.width
    }
    pub fn height(&self) -> usize {
        self.height
    }
    pub fn channels(&self) -> usize {
        self.channels
    }
    /// Pixels per channel plane.
    pub fn plane_len(&self) -> usize {
        self.width * self.height
    }

    pub fn plane(&self, channel: usize) -> &[f32] {
        let n = self.plane_len();
        &self.data[channel * n..(channel + 1) * n]
    }

    pub fn plane_mut(&mut self, channel: usize) -> &mut [f32] {
        let n = self.plane_len();
        &mut self.data[channel * n..(channel + 1) * n]
    }

    pub fn planes(&self) -> impl Iterator<Item = &[f32]> {
        self.data.chunks_exact(self.plane_len())
    }

    pub fn data(&self) -> &[f32] {
        &self.data
    }
    pub fn data_mut(&mut self) -> &mut [f32] {
        &mut self.data
    }
    pub fn into_data(self) -> Vec<f32> {
        self.data
    }

    #[inline]
    pub fn get(&self, x: usize, y: usize, channel: usize) -> f32 {
        self.data[channel * self.plane_len() + y * self.width + x]
    }

    #[inline]
    pub fn set(&mut self, x: usize, y: usize, channel: usize, value: f32) {
        let n = self.plane_len();
        self.data[channel * n + y * self.width + x] = value;
    }

    /// Mirror the image top-to-bottom (used for bottom-up file formats).
    pub fn flip_vertical(&mut self) {
        let (w, h) = (self.width, self.height);
        let n = self.plane_len();
        for plane in self.data.chunks_exact_mut(n) {
            for y in 0..h / 2 {
                let (top, bottom) = plane.split_at_mut((h - 1 - y) * w);
                top[y * w..(y + 1) * w].swap_with_slice(&mut bottom[..w]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_planar_checks_length() {
        assert!(Image::from_planar(2, 2, 1, vec![0.0; 3]).is_err());
        assert!(Image::from_planar(2, 2, 3, vec![0.0; 12]).is_ok());
    }

    #[test]
    fn indexing_is_planar_and_row_major() {
        let img = Image::from_planar(3, 2, 2, (0..12).map(|v| v as f32).collect()).unwrap();
        assert_eq!(img.get(0, 0, 0), 0.0);
        assert_eq!(img.get(2, 1, 0), 5.0);
        assert_eq!(img.get(0, 0, 1), 6.0);
        assert_eq!(img.plane(1), &[6.0, 7.0, 8.0, 9.0, 10.0, 11.0]);
    }

    #[test]
    fn flip_vertical_odd_and_even_heights() {
        let mut img = Image::from_planar(2, 3, 1, vec![1., 2., 3., 4., 5., 6.]).unwrap();
        img.flip_vertical();
        assert_eq!(img.data(), &[5., 6., 3., 4., 1., 2.]);
        let mut img = Image::from_planar(1, 4, 2, vec![1., 2., 3., 4., 5., 6., 7., 8.]).unwrap();
        img.flip_vertical();
        assert_eq!(img.data(), &[4., 3., 2., 1., 8., 7., 6., 5.]);
    }
}
