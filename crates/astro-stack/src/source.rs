//! Where integration reads frames from: memory, or cache files streamed in row blocks.
//!
//! Cache files hold one f32 image: a 64-byte header (`ASTROF32`, version, width, height,
//! channels) followed by little-endian planar samples. Integration reads only the rows it needs,
//! so peak memory is `frames × block rows × width × 4 B` regardless of frame count.

use std::fs::File;
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use astro_core::Image;

const MAGIC: &[u8; 8] = b"ASTROF32";
const HEADER: u64 = 64;

/// A set of equally sized frames that can be read in row blocks.
pub trait FrameSource: Sync {
    fn len(&self) -> usize;
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    fn width(&self) -> usize;
    fn height(&self) -> usize;
    fn channels(&self) -> usize;
    /// Read rows `y0 .. y0 + rows` of `channel` in frame `frame` into `out` (`rows × width`).
    fn read_rows(&self, frame: usize, channel: usize, y0: usize, rows: usize, out: &mut [f32]) -> std::io::Result<()>;
}

/// Frames already in memory (masters, tests, small stacks).
pub struct MemorySource<'a> {
    frames: Vec<&'a Image>,
}

impl<'a> MemorySource<'a> {
    /// All frames must share dimensions and channel count.
    pub fn new(frames: impl IntoIterator<Item = &'a Image>) -> crate::Result<Self> {
        let frames: Vec<&Image> = frames.into_iter().collect();
        if let Some(f) = frames.first()
            && frames.iter().any(|g| g.width() != f.width() || g.height() != f.height() || g.channels() != f.channels())
        {
            return Err(crate::StackError::Mismatch("frames differ in size or channel count".into()));
        }
        Ok(Self { frames })
    }
}

impl FrameSource for MemorySource<'_> {
    fn len(&self) -> usize {
        self.frames.len()
    }
    fn width(&self) -> usize {
        self.frames.first().map_or(0, |f| f.width())
    }
    fn height(&self) -> usize {
        self.frames.first().map_or(0, |f| f.height())
    }
    fn channels(&self) -> usize {
        self.frames.first().map_or(0, |f| f.channels())
    }
    fn read_rows(&self, frame: usize, channel: usize, y0: usize, rows: usize, out: &mut [f32]) -> std::io::Result<()> {
        let f = self.frames[frame];
        let w = f.width();
        out.copy_from_slice(&f.plane(channel)[y0 * w..(y0 + rows) * w]);
        Ok(())
    }
}

/// Write `image` as a cache file (atomically, via a temporary name).
pub fn write_cache(path: &Path, image: &Image) -> std::io::Result<()> {
    let tmp = path.with_extension("f32.partial");
    {
        let mut out = BufWriter::with_capacity(1 << 20, File::create(&tmp)?);
        let mut header = [0u8; HEADER as usize];
        header[..8].copy_from_slice(MAGIC);
        header[8..12].copy_from_slice(&1u32.to_le_bytes());
        header[16..24].copy_from_slice(&(image.width() as u64).to_le_bytes());
        header[24..32].copy_from_slice(&(image.height() as u64).to_le_bytes());
        header[32..40].copy_from_slice(&(image.channels() as u64).to_le_bytes());
        out.write_all(&header)?;
        let mut buf = Vec::with_capacity(1 << 20);
        for chunk in image.data().chunks(1 << 18) {
            buf.clear();
            for v in chunk {
                buf.extend_from_slice(&v.to_le_bytes());
            }
            out.write_all(&buf)?;
        }
        out.flush()?;
    }
    std::fs::rename(&tmp, path)
}

/// Read a whole cache file.
pub fn read_cache(path: &Path) -> std::io::Result<Image> {
    let mut f = File::open(path)?;
    let (w, h, c) = read_header(&mut f)?;
    let mut bytes = vec![0u8; w * h * c * 4];
    f.read_exact(&mut bytes)?;
    let data = bytes.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
    Image::from_planar(w, h, c, data).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()))
}

fn read_header(f: &mut File) -> std::io::Result<(usize, usize, usize)> {
    let mut header = [0u8; HEADER as usize];
    f.read_exact(&mut header)?;
    if &header[..8] != MAGIC {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "not an astro-app cache file"));
    }
    let u = |r: std::ops::Range<usize>| u64::from_le_bytes(header[r].try_into().expect("8 bytes")) as usize;
    Ok((u(16..24), u(24..32), u(32..40)))
}

/// Frames stored as cache files.
pub struct CacheSource {
    files: Vec<(PathBuf, File)>,
    width: usize,
    height: usize,
    channels: usize,
}

impl CacheSource {
    pub fn open(paths: &[PathBuf]) -> crate::Result<Self> {
        let mut files = Vec::with_capacity(paths.len());
        let mut dims = None;
        for p in paths {
            let mut f = File::open(p).map_err(|e| crate::StackError::Io(p.clone(), e))?;
            let d = read_header(&mut f).map_err(|e| crate::StackError::Io(p.clone(), e))?;
            if *dims.get_or_insert(d) != d {
                return Err(crate::StackError::Mismatch(format!("{} has a different size", p.display())));
            }
            files.push((p.clone(), f));
        }
        let (width, height, channels) = dims.unwrap_or((0, 0, 0));
        Ok(Self { files, width, height, channels })
    }

    pub fn paths(&self) -> impl Iterator<Item = &Path> {
        self.files.iter().map(|(p, _)| p.as_path())
    }
}

#[cfg(windows)]
fn read_at(f: &File, buf: &mut [u8], mut offset: u64) -> std::io::Result<()> {
    use std::os::windows::fs::FileExt;
    let mut done = 0;
    while done < buf.len() {
        let n = f.seek_read(&mut buf[done..], offset)?;
        if n == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        done += n;
        offset += n as u64;
    }
    Ok(())
}

#[cfg(unix)]
fn read_at(f: &File, buf: &mut [u8], offset: u64) -> std::io::Result<()> {
    use std::os::unix::fs::FileExt;
    f.read_exact_at(buf, offset)
}

impl FrameSource for CacheSource {
    fn len(&self) -> usize {
        self.files.len()
    }
    fn width(&self) -> usize {
        self.width
    }
    fn height(&self) -> usize {
        self.height
    }
    fn channels(&self) -> usize {
        self.channels
    }
    fn read_rows(&self, frame: usize, channel: usize, y0: usize, rows: usize, out: &mut [f32]) -> std::io::Result<()> {
        let (w, h) = (self.width as u64, self.height as u64);
        let offset = HEADER + 4 * (channel as u64 * w * h + y0 as u64 * w);
        let mut bytes = vec![0u8; rows * self.width * 4];
        read_at(&self.files[frame].1, &mut bytes, offset)?;
        for (o, b) in out.iter_mut().zip(bytes.as_chunks::<4>().0) {
            *o = f32::from_le_bytes(*b);
        }
        Ok(())
    }
}
