//! The `Image` Python class: a planar `f32` buffer shared zero-copy with NumPy.

use astro_core::Image;
use pyo3::exceptions::{PyIndexError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyByteArray, PyBytes, PyDict};

/// Planar single-precision image (channels × height × width, rows top-down).
///
/// `numpy.asarray(img)` gives a zero-copy, writable `float32` view of shape
/// `(channels, height, width)` through `__array_interface__`.
#[pyclass(name = "Image", module = "astro_app._native")]
pub struct PyImage {
    pub(crate) inner: Image,
}

impl PyImage {
    pub(crate) fn wrap(inner: Image) -> Self {
        Self { inner }
    }

    fn check_xyc(&self, x: usize, y: usize, c: usize) -> PyResult<()> {
        let img = &self.inner;
        if x >= img.width() || y >= img.height() || c >= img.channels() {
            return Err(PyIndexError::new_err(format!(
                "pixel ({x}, {y}, channel {c}) is outside a {}x{}x{} image",
                img.width(),
                img.height(),
                img.channels()
            )));
        }
        Ok(())
    }

    pub(crate) fn check_channel(&self, c: usize) -> PyResult<()> {
        if c >= self.inner.channels() {
            return Err(PyIndexError::new_err(format!(
                "channel {c} out of range (image has {})",
                self.inner.channels()
            )));
        }
        Ok(())
    }
}

fn check_dims(width: usize, height: usize, channels: usize) -> PyResult<usize> {
    if width == 0 || height == 0 || channels == 0 {
        return Err(PyValueError::new_err(format!(
            "image dimensions must be non-zero, got {width}x{height}x{channels}"
        )));
    }
    width
        .checked_mul(height)
        .and_then(|n| n.checked_mul(channels))
        .ok_or_else(|| PyValueError::new_err("image dimensions overflow"))
}

/// Little-endian `f32` samples from raw bytes.
fn floats_from_le(bytes: &[u8]) -> Vec<f32> {
    bytes.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect()
}

#[pymethods]
impl PyImage {
    /// A zero-filled image.
    #[new]
    #[pyo3(signature = (width, height, channels = 1))]
    fn new(width: usize, height: usize, channels: usize) -> PyResult<Self> {
        check_dims(width, height, channels)?;
        Ok(Self::wrap(Image::new(width, height, channels)))
    }

    /// Build an image from little-endian `float32` planar samples (`bytes` or `bytearray`).
    #[staticmethod]
    fn from_bytes(width: usize, height: usize, channels: usize, data: &Bound<'_, PyAny>) -> PyResult<Self> {
        let n = check_dims(width, height, channels)?;
        let samples = if let Ok(b) = data.cast::<PyBytes>() {
            floats_from_le(b.as_bytes())
        } else if let Ok(b) = data.cast::<PyByteArray>() {
            floats_from_le(&b.to_vec())
        } else {
            return Err(PyTypeError::new_err("data must be bytes or bytearray"));
        };
        let got = data.len()?;
        if got != n * 4 {
            return Err(PyValueError::new_err(format!(
                "{width}x{height}x{channels} image needs {} bytes of float32 data, got {got}",
                n * 4
            )));
        }
        Image::from_planar(width, height, channels, samples)
            .map(Self::wrap)
            .map_err(|e| PyValueError::new_err(e.to_string()))
    }

    #[getter]
    fn width(&self) -> usize {
        self.inner.width()
    }

    #[getter]
    fn height(&self) -> usize {
        self.inner.height()
    }

    #[getter]
    fn channels(&self) -> usize {
        self.inner.channels()
    }

    /// `(channels, height, width)`, the NumPy shape of the image.
    #[getter]
    fn shape(&self) -> (usize, usize, usize) {
        (self.inner.channels(), self.inner.height(), self.inner.width())
    }

    /// All samples as little-endian `float32` bytes, planar (`RRR…GGG…BBB…`).
    fn to_bytes<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyBytes>> {
        let data = self.inner.data();
        PyBytes::new_with(py, data.len() * 4, |buf| {
            for (out, v) in buf.as_chunks_mut::<4>().0.iter_mut().zip(data) {
                *out = v.to_le_bytes();
            }
            Ok(())
        })
    }

    /// NumPy array interface (version 3): a zero-copy, writable view of the pixel buffer.
    /// NumPy keeps a reference to this `Image`, so the buffer outlives the array.
    #[getter]
    fn __array_interface__<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let d = PyDict::new(py);
        let ptr = self.inner.data().as_ptr() as usize;
        d.set_item("version", 3)?;
        d.set_item("shape", self.shape())?;
        d.set_item("typestr", "<f4")?;
        // (pointer, read_only)
        d.set_item("data", (ptr, false))?;
        d.set_item("strides", py.None())?;
        Ok(d)
    }

    /// Sample at column `x`, row `y` (0 = top) of channel `c`.
    #[pyo3(signature = (x, y, c = 0))]
    fn get(&self, x: usize, y: usize, c: usize) -> PyResult<f32> {
        self.check_xyc(x, y, c)?;
        Ok(self.inner.get(x, y, c))
    }

    /// Set the sample at column `x`, row `y` of channel `c`.
    #[pyo3(signature = (x, y, c, v))]
    fn set(&mut self, x: usize, y: usize, c: usize, v: f32) -> PyResult<()> {
        self.check_xyc(x, y, c)?;
        self.inner.set(x, y, c, v);
        Ok(())
    }

    /// Robust statistics of one channel: `count, min, max, mean, stddev, median, mad`
    /// (unscaled MAD), `sigma_mad` (1.4826·MAD) and `noise` (wavelet σ estimate).
    /// Non-finite samples are ignored.
    #[pyo3(signature = (channel = 0))]
    fn stats<'py>(&self, py: Python<'py>, channel: usize) -> PyResult<Bound<'py, PyDict>> {
        self.check_channel(channel)?;
        let (w, h) = (self.inner.width(), self.inner.height());
        let plane = self.inner.plane(channel);
        let (s, noise) =
            py.detach(|| (astro_core::stats::stats(plane), astro_stack::noise::wavelet_noise(plane, w, h)));
        let d = PyDict::new(py);
        d.set_item("count", s.count)?;
        d.set_item("min", s.min)?;
        d.set_item("max", s.max)?;
        d.set_item("mean", s.mean)?;
        d.set_item("stddev", s.stddev)?;
        d.set_item("median", s.median)?;
        d.set_item("mad", s.mad)?;
        d.set_item("sigma_mad", s.sigma_mad())?;
        d.set_item("noise", noise)?;
        Ok(d)
    }

    /// A deep copy.
    fn copy(&self) -> Self {
        Self::wrap(self.inner.clone())
    }

    fn __copy__(&self) -> Self {
        self.copy()
    }

    fn __deepcopy__(&self, _memo: &Bound<'_, PyAny>) -> Self {
        self.copy()
    }

    fn __eq__(&self, other: &Bound<'_, PyAny>) -> bool {
        other.cast::<PyImage>().is_ok_and(|o| o.borrow().inner == self.inner)
    }

    fn __repr__(&self) -> String {
        format!(
            "Image(width={}, height={}, channels={})",
            self.inner.width(),
            self.inner.height(),
            self.inner.channels()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::floats_from_le;

    #[test]
    fn le_floats_decode() {
        let bytes: Vec<u8> = [1.5f32, -2.0, 0.25].iter().flat_map(|v| v.to_le_bytes()).collect();
        assert_eq!(floats_from_le(&bytes), vec![1.5, -2.0, 0.25]);
    }
}
