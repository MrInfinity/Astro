//! Image file I/O: FITS, XISF and camera raw.
//!
//! * [`fits`]: own implementation of FITS 4.0 primary/IMAGE HDUs (BITPIX 8/16/32/-32/-64),
//!   long strings (`CONTINUE`), `HIERARCH`, and `ROWORDER`.
//! * [`xisf`]: own implementation of XISF 1.0 monolithic files, uncompressed or
//!   zlib/LZ4 with byte shuffling.
//! * [`raw`]: camera raws through LibRaw (see the `astro-raw` crate).
//!
//! All readers return a top-down [`Image`] normalized per the `astro-core` convention
//! and a [`Header`] of the non-structural keywords.

use std::path::Path;

use astro_core::{FrameMeta, Header, Image};
use serde::Serialize;

pub mod export;
pub mod fits;
pub mod raw;
pub mod xisf;

/// Sample storage formats.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SampleFormat {
    U8,
    U16,
    U32,
    F32,
    F64,
}

impl SampleFormat {
    pub fn bytes(self) -> usize {
        match self {
            Self::U8 => 1,
            Self::U16 => 2,
            Self::U32 | Self::F32 => 4,
            Self::F64 => 8,
        }
    }

    /// Full scale used to normalize integer samples to `[0, 1]`; `None` for floats.
    pub fn full_scale(self) -> Option<f64> {
        match self {
            Self::U8 => Some(255.0),
            Self::U16 => Some(65535.0),
            Self::U32 => Some(4_294_967_295.0),
            Self::F32 | Self::F64 => None,
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "u8" | "8" | "uint8" => Some(Self::U8),
            "u16" | "16" | "uint16" => Some(Self::U16),
            "u32" | "32" | "uint32" => Some(Self::U32),
            "f32" | "float32" | "float" => Some(Self::F32),
            "f64" | "float64" | "double" => Some(Self::F64),
            _ => None,
        }
    }
}

/// Container formats.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FileFormat {
    Fits,
    Xisf,
    Raw,
}

impl FileFormat {
    /// Guess from the file extension.
    pub fn from_path(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        match ext.as_str() {
            "fit" | "fits" | "fts" => Some(Self::Fits),
            "xisf" => Some(Self::Xisf),
            e if raw::RAW_EXTENSIONS.contains(&e) => Some(Self::Raw),
            _ => None,
        }
    }
}

/// XISF data block compression.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Compression {
    #[default]
    None,
    Zlib,
    Lz4,
}

impl Compression {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "none" => Some(Self::None),
            "zlib" => Some(Self::Zlib),
            "lz4" => Some(Self::Lz4),
            _ => None,
        }
    }
}

/// Options for [`write`].
#[derive(Clone, Copy, Debug)]
pub struct WriteOptions {
    pub format: SampleFormat,
    /// Ignored for FITS (tile compression is not implemented).
    pub compression: Compression,
}

impl Default for WriteOptions {
    fn default() -> Self {
        Self { format: SampleFormat::F32, compression: Compression::None }
    }
}

/// An image with its header, as read from disk.
#[derive(Clone, Debug)]
pub struct ImageFile {
    pub image: Image,
    pub header: Header,
    /// Storage format of the source file.
    pub sample_format: SampleFormat,
    pub file_format: FileFormat,
}

impl ImageFile {
    pub fn meta(&self) -> FrameMeta {
        FrameMeta::from_header(&self.header)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum IoError {
    #[error("{path}: {source}")]
    File { path: String, source: std::io::Error },
    #[error(transparent)]
    Std(#[from] std::io::Error),
    #[error("unknown file type for {0} (expected .fits/.fit/.fts, .xisf or a camera raw)")]
    UnknownFormat(String),
    #[error("FITS: {0}")]
    Fits(String),
    #[error("XISF: {0}")]
    Xisf(String),
    #[error("raw: {0}")]
    Raw(#[from] astro_raw::RawError),
    #[error("{0}")]
    Unsupported(String),
}

pub type Result<T, E = IoError> = std::result::Result<T, E>;

/// Read any supported file, choosing the format by extension.
pub fn read(path: impl AsRef<Path>) -> Result<ImageFile> {
    let path = path.as_ref();
    let format = FileFormat::from_path(path).ok_or_else(|| IoError::UnknownFormat(path.display().to_string()))?;
    let bytes = std::fs::read(path).map_err(|source| IoError::File { path: path.display().to_string(), source })?;
    match format {
        FileFormat::Fits => fits::read(&bytes),
        FileFormat::Xisf => xisf::read(&bytes),
        FileFormat::Raw => raw::read(&bytes),
    }
}

/// Write FITS or XISF (chosen by extension). The file is written under a temporary name and
/// renamed into place, so a crash, or a program watching the folder, never sees a partial file.
pub fn write(path: impl AsRef<Path>, image: &Image, header: &Header, opts: &WriteOptions) -> Result<()> {
    let path = path.as_ref();
    let format = FileFormat::from_path(path).ok_or_else(|| IoError::UnknownFormat(path.display().to_string()))?;
    let mut buf = Vec::with_capacity(image.data().len() * opts.format.bytes() + 64 * 1024);
    match format {
        FileFormat::Fits => fits::write(&mut buf, image, header, opts.format)?,
        FileFormat::Xisf => xisf::write(&mut buf, image, header, opts.format, opts.compression)?,
        FileFormat::Raw => return Err(IoError::Unsupported("writing camera raw files is not supported".into())),
    }
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = path.with_file_name(format!(".{name}.partial"));
    let file_err = |source| IoError::File { path: path.display().to_string(), source };
    std::fs::write(&tmp, &buf).map_err(file_err)?;
    std::fs::rename(&tmp, path).map_err(file_err)?;
    Ok(())
}

/// Normalized sample → integer code of a format with `full_scale` (clamped, rounded; NaN → 0).
pub(crate) fn quantize(v: f32, full_scale: f64) -> f64 {
    if v.is_nan() { 0.0 } else { (f64::from(v).clamp(0.0, 1.0) * full_scale).round() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_from_extension() {
        assert_eq!(FileFormat::from_path(Path::new("a/b.FITS")), Some(FileFormat::Fits));
        assert_eq!(FileFormat::from_path(Path::new("x.xisf")), Some(FileFormat::Xisf));
        assert_eq!(FileFormat::from_path(Path::new("DSC_0001.NEF")), Some(FileFormat::Raw));
        assert_eq!(FileFormat::from_path(Path::new("notes.txt")), None);
    }

    #[test]
    fn write_then_read_via_extension() {
        let dir = tempfile::tempdir().unwrap();
        let img = Image::from_planar(4, 3, 1, (0..12).map(|v| v as f32 / 11.0).collect()).unwrap();
        let mut h = Header::new();
        h.set("OBJECT", "test", None);
        for name in ["a.fits", "a.xisf"] {
            let p = dir.path().join(name);
            write(&p, &img, &h, &WriteOptions::default()).unwrap();
            let back = read(&p).unwrap();
            assert_eq!(back.image, img);
            assert_eq!(back.header.get_str("OBJECT"), Some("test"));
            assert!(!dir.path().join(format!(".{name}.partial")).exists());
        }
    }
}
