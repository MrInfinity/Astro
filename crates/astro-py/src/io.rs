//! File I/O: `read`, `write`, header conversion and error mapping.

use std::path::PathBuf;

use astro_core::{Card, Header, HeaderValue};
use astro_io::{Compression, IoError, SampleFormat, WriteOptions};
use pyo3::exceptions::{PyFileNotFoundError, PyOSError, PyPermissionError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyDict, PyFloat, PyInt, PyList, PyString, PyTuple};

use crate::image::PyImage;

/// Map an I/O error to `OSError` (or a subclass) / `ValueError`, keeping the Rust message.
pub(crate) fn io_err(e: IoError) -> PyErr {
    let msg = e.to_string();
    match &e {
        IoError::File { source, .. } | IoError::Std(source) => match source.kind() {
            std::io::ErrorKind::NotFound => PyFileNotFoundError::new_err(msg),
            std::io::ErrorKind::PermissionDenied => PyPermissionError::new_err(msg),
            _ => PyOSError::new_err(msg),
        },
        IoError::Fits(_) | IoError::Xisf(_) | IoError::Raw(_) => PyOSError::new_err(msg),
        IoError::UnknownFormat(_) | IoError::Unsupported(_) => PyValueError::new_err(msg),
    }
}

fn value_to_py<'py>(py: Python<'py>, v: Option<&HeaderValue>) -> PyResult<Bound<'py, PyAny>> {
    Ok(match v {
        None => py.None().into_bound(py),
        Some(HeaderValue::Bool(b)) => PyBool::new(py, *b).to_owned().into_any(),
        Some(HeaderValue::Int(i)) => i.into_pyobject(py)?.into_any(),
        Some(HeaderValue::Float(f)) => f.into_pyobject(py)?.into_any(),
        Some(HeaderValue::Str(s)) => PyString::new(py, s).into_any(),
    })
}

fn value_from_py(key: &str, v: &Bound<'_, PyAny>) -> PyResult<Option<HeaderValue>> {
    if v.is_none() {
        Ok(None)
    } else if let Ok(b) = v.cast::<PyBool>() {
        Ok(Some(HeaderValue::Bool(b.is_true())))
    } else if v.is_instance_of::<PyInt>() {
        Ok(Some(HeaderValue::Int(v.extract()?)))
    } else if v.is_instance_of::<PyFloat>() {
        Ok(Some(HeaderValue::Float(v.extract()?)))
    } else if v.is_instance_of::<PyString>() {
        Ok(Some(HeaderValue::Str(v.extract()?)))
    } else {
        Err(PyTypeError::new_err(format!(
            "header value for {key} must be None, bool, int, float or str, not {}",
            v.get_type().name()?
        )))
    }
}

/// Header as `[(key, value, comment), …]`; `value` and `comment` may be `None`.
pub(crate) fn header_to_py<'py>(py: Python<'py>, header: &Header) -> PyResult<Bound<'py, PyList>> {
    let list = PyList::empty(py);
    for card in header.cards() {
        let item = PyTuple::new(
            py,
            [
                PyString::new(py, &card.key).into_any(),
                value_to_py(py, card.value.as_ref())?,
                match &card.comment {
                    Some(c) => PyString::new(py, c).into_any(),
                    None => py.None().into_bound(py),
                },
            ],
        )?;
        list.append(item)?;
    }
    Ok(list)
}

/// Accepts `None`, a mapping `{key: value}`, or an iterable of `(key, value)` /
/// `(key, value, comment)` tuples.
pub(crate) fn header_from_py(obj: Option<&Bound<'_, PyAny>>) -> PyResult<Header> {
    let mut header = Header::new();
    let Some(obj) = obj.filter(|o| !o.is_none()) else {
        return Ok(header);
    };
    let mut push = |key: &Bound<'_, PyAny>, value: &Bound<'_, PyAny>, comment: Option<&Bound<'_, PyAny>>| {
        let key: String = key.extract().map_err(|_| PyTypeError::new_err("header keys must be str"))?;
        let value = value_from_py(&key, value)?;
        let comment: Option<String> = match comment {
            Some(c) if !c.is_none() => {
                Some(c.extract().map_err(|_| PyTypeError::new_err("header comments must be str"))?)
            }
            _ => None,
        };
        let key = key.trim().to_ascii_uppercase();
        // Structural keywords (BITPIX, NAXISn, …) belong to the writers.
        if !astro_core::header::is_structural(&key) {
            header.push(Card { key, value, comment });
        }
        PyResult::Ok(())
    };
    if let Ok(d) = obj.cast::<PyDict>() {
        for (k, v) in d.iter() {
            push(&k, &v, None)?;
        }
    } else {
        for item in obj.try_iter()? {
            let item = item?;
            let tuple = item.cast::<PyTuple>().map_err(|_| {
                PyTypeError::new_err("header entries must be (key, value) or (key, value, comment) tuples")
            })?;
            match tuple.len() {
                2 => push(&tuple.get_item(0)?, &tuple.get_item(1)?, None)?,
                3 => push(&tuple.get_item(0)?, &tuple.get_item(1)?, Some(&tuple.get_item(2)?))?,
                n => return Err(PyValueError::new_err(format!("header entries need 2 or 3 items, got {n}"))),
            }
        }
    }
    Ok(header)
}

/// Read a FITS, XISF or camera raw file. Returns `(image, header, meta)` where `header` is a list of
/// `(key, value, comment)` tuples and `meta` a dict of acquisition metadata (plus `sample_format`
/// and `file_format` of the source file).
#[pyfunction]
pub(crate) fn read<'py>(py: Python<'py>, path: PathBuf) -> PyResult<(PyImage, Bound<'py, PyList>, Bound<'py, PyAny>)> {
    let file = py.detach(|| astro_io::read(&path)).map_err(io_err)?;
    let header = header_to_py(py, &file.header)?;
    let meta = pythonize::pythonize(py, &file.meta())?;
    if let Ok(d) = meta.cast::<PyDict>() {
        d.set_item("sample_format", pythonize::pythonize(py, &file.sample_format)?)?;
        d.set_item("file_format", pythonize::pythonize(py, &file.file_format)?)?;
    }
    Ok((PyImage::wrap(file.image), header, meta))
}

/// Write FITS or XISF (chosen by extension). `format`: u8, u16, u32, f32 or f64;
/// `compression` (XISF only): none, zlib or lz4.
#[pyfunction]
#[pyo3(signature = (path, image, header = None, format = "f32", compression = "none"))]
pub(crate) fn write(
    py: Python<'_>,
    path: PathBuf,
    image: PyRef<'_, PyImage>,
    header: Option<&Bound<'_, PyAny>>,
    format: &str,
    compression: &str,
) -> PyResult<()> {
    let format = SampleFormat::parse(format)
        .ok_or_else(|| PyValueError::new_err(format!("unknown sample format {format:?} (u8, u16, u32, f32, f64)")))?;
    let compression = Compression::parse(compression)
        .ok_or_else(|| PyValueError::new_err(format!("unknown compression {compression:?} (none, zlib, lz4)")))?;
    let header = header_from_py(header)?;
    let opts = WriteOptions { format, compression };
    let img = &image.inner;
    py.detach(|| astro_io::write(&path, img, &header, &opts)).map_err(io_err)
}
