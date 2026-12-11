//! Frame sources: a SER video or a folder of still frames (FITS/XISF/TIFF/PNG, sorted by name).

use std::path::{Path, PathBuf};

use astro_core::{CfaPattern, Image};

use crate::ser::{Endianness, SerReader};
use crate::{PlanetaryError, Result};

const FOLDER_EXTENSIONS: [&str; 8] = ["fits", "fit", "fts", "xisf", "tif", "tiff", "png", "ser"];

/// Something frames can be read from, one at a time, from any thread.
pub enum FrameSource {
    Ser(SerReader),
    Folder { files: Vec<PathBuf>, width: usize, height: usize, channels: usize, cfa: Option<CfaPattern> },
}

impl std::fmt::Debug for FrameSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Ser(r) => r.fmt(f),
            Self::Folder { files, .. } => write!(f, "Folder({} files)", files.len()),
        }
    }
}

fn read_still(path: &Path) -> Result<(Image, Option<CfaPattern>)> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    if matches!(ext.as_str(), "png" | "tif" | "tiff") {
        return Ok((astro_io::export::read_export(path)?, None));
    }
    let f = astro_io::read(path)?;
    let cfa = if f.image.channels() == 1 { f.meta().cfa } else { None };
    Ok((f.image, cfa))
}

impl FrameSource {
    /// Open a `.ser` file or a folder of frames.
    pub fn open(path: impl AsRef<Path>, endianness: Endianness) -> Result<Self> {
        let path = path.as_ref();
        if path.is_dir() {
            let mut files: Vec<PathBuf> = std::fs::read_dir(path)
                .map_err(|e| PlanetaryError::io(path, e))?
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| {
                    p.is_file()
                        && p.extension()
                            .and_then(|e| e.to_str())
                            .is_some_and(|e| FOLDER_EXTENSIONS[..7].contains(&e.to_ascii_lowercase().as_str()))
                })
                .collect();
            files.sort();
            let Some(first) = files.first() else {
                return Err(PlanetaryError::Invalid(format!(
                    "{}: no FITS, XISF, TIFF or PNG frames in this folder",
                    path.display()
                )));
            };
            let (img, cfa) = read_still(first)?;
            return Ok(Self::Folder { width: img.width(), height: img.height(), channels: img.channels(), cfa, files });
        }
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        if ext != "ser" {
            return Err(PlanetaryError::Invalid(format!(
                "{}: expected a .ser file or a folder of frames",
                path.display()
            )));
        }
        Ok(Self::Ser(SerReader::open(path, endianness)?))
    }

    pub fn len(&self) -> usize {
        match self {
            Self::Ser(r) => r.len(),
            Self::Folder { files, .. } => files.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn width(&self) -> usize {
        match self {
            Self::Ser(r) => r.header().width,
            Self::Folder { width, .. } => *width,
        }
    }

    pub fn height(&self) -> usize {
        match self {
            Self::Ser(r) => r.header().height,
            Self::Folder { height, .. } => *height,
        }
    }

    /// Channels of a frame as read (1 for mono and mosaics).
    pub fn channels(&self) -> usize {
        match self {
            Self::Ser(r) => r.header().color.planes(),
            Self::Folder { channels, .. } => *channels,
        }
    }

    pub fn cfa(&self) -> Option<CfaPattern> {
        match self {
            Self::Ser(r) => r.header().color.cfa(),
            Self::Folder { cfa, .. } => *cfa,
        }
    }

    /// Read frame `i`; every frame must have the size of the first.
    pub fn read(&self, i: usize) -> Result<Image> {
        match self {
            Self::Ser(r) => r.read_frame(i),
            Self::Folder { files, width, height, channels, .. } => {
                let p = files
                    .get(i)
                    .ok_or_else(|| PlanetaryError::Invalid(format!("frame {i} out of range (0..{})", files.len())))?;
                let (img, _) = read_still(p)?;
                if img.width() != *width || img.height() != *height || img.channels() != *channels {
                    return Err(PlanetaryError::Invalid(format!(
                        "{}: {}x{}x{} differs from the first frame ({width}x{height}x{channels})",
                        p.display(),
                        img.width(),
                        img.height(),
                        img.channels()
                    )));
                }
                Ok(img)
            }
        }
    }

    /// Instrument / camera name, when known.
    pub fn instrument(&self) -> Option<String> {
        match self {
            Self::Ser(r) => Some(r.header().instrument.clone()).filter(|s| !s.is_empty()),
            Self::Folder { .. } => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_of_fits_frames() {
        let dir = tempfile::tempdir().unwrap();
        for k in 0..3 {
            let img = Image::from_planar(5, 4, 1, vec![k as f32 * 0.1; 20]).unwrap();
            astro_io::write(
                dir.path().join(format!("f{k:03}.fits")),
                &img,
                &astro_core::Header::new(),
                &Default::default(),
            )
            .unwrap();
        }
        std::fs::write(dir.path().join("notes.txt"), "x").unwrap();
        let s = FrameSource::open(dir.path(), Endianness::Auto).unwrap();
        assert_eq!((s.len(), s.width(), s.height(), s.channels()), (3, 5, 4, 1));
        assert!((s.read(2).unwrap().data()[0] - 0.2).abs() < 1e-6);
        assert!(s.read(3).is_err());
        assert!(FrameSource::open(dir.path().join("notes.txt"), Endianness::Auto).is_err());
        let empty = tempfile::tempdir().unwrap();
        assert!(FrameSource::open(empty.path(), Endianness::Auto).is_err());
    }
}
