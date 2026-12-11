//! SER video files (Grischa Hahn & Heiko Wilkens, "SER format description version 3", 2014).
//!
//! Layout: a 178-byte little-endian header, `FrameCount` frames of raw pixels (rows top-down,
//! RGB/BGR samples interleaved per pixel), then optionally one 64-bit timestamp per frame.
//!
//! | Offset | Size | Field |
//! |---|---|---|
//! | 0 | 14 | `FileID`, `"LUCAM-RECORDER"` |
//! | 14 | 4 | `LuID` (camera id, usually 0) |
//! | 18 | 4 | `ColorID` (0 mono, 8–11 Bayer, 16–19 CMY, 100 RGB, 101 BGR) |
//! | 22 | 4 | `LittleEndian` (16-bit byte order, see below) |
//! | 26 | 4 | `ImageWidth` |
//! | 30 | 4 | `ImageHeight` |
//! | 34 | 4 | `PixelDepthPerPlane` (1–16; > 8 means 2 bytes per sample) |
//! | 38 | 4 | `FrameCount` |
//! | 42 | 40 | `Observer` |
//! | 82 | 40 | `Instrument` |
//! | 122 | 40 | `Telescope` |
//! | 162 | 8 | `DateTime` (local, 100 ns ticks since 0001-01-01) |
//! | 170 | 8 | `DateTime_UTC` |
//!
//! **The endianness quirk.** The specification says `LittleEndian = 1` means little-endian
//! 16-bit samples, but the original Lucam Recorder and most capture programs since (FireCapture,
//! SharpCap, …) write little-endian data with the flag set to 0. [`Endianness::Auto`] therefore
//! does not trust the flag: it reads the first frame both ways and keeps the interpretation
//! whose neighbouring pixels differ least (a byte-swapped image is mostly high-frequency noise).
//! The writer emits little-endian samples with the flag at 0, as those programs do, which is
//! what every reader we know of handles.
//!
//! Frames are read on demand with a seek per frame, so memory use does not depend on the size
//! of the file.

use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use astro_core::{CfaPattern, Image};
use serde::{Deserialize, Serialize};

use crate::{PlanetaryError, Result};

pub const HEADER_LEN: u64 = 178;
const FILE_ID: &[u8; 14] = b"LUCAM-RECORDER";
/// 100 ns ticks between 0001-01-01 and 1970-01-01.
pub const TICKS_AT_UNIX_EPOCH: i64 = 621_355_968_000_000_000;

/// `ColorID` values.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColorId {
    Mono,
    Bayer(CfaPattern),
    /// Cyan/yellow/magenta mosaics (16–19); read as an undebayered mono mosaic.
    Cmy(i32),
    Rgb,
    Bgr,
}

impl ColorId {
    pub fn from_code(code: i32) -> Option<Self> {
        Some(match code {
            0 => Self::Mono,
            8 => Self::Bayer(CfaPattern::Rggb),
            9 => Self::Bayer(CfaPattern::Grbg),
            10 => Self::Bayer(CfaPattern::Gbrg),
            11 => Self::Bayer(CfaPattern::Bggr),
            16..=19 => Self::Cmy(code),
            100 => Self::Rgb,
            101 => Self::Bgr,
            _ => return None,
        })
    }

    pub fn code(self) -> i32 {
        match self {
            Self::Mono => 0,
            Self::Bayer(CfaPattern::Rggb) => 8,
            Self::Bayer(CfaPattern::Grbg) => 9,
            Self::Bayer(CfaPattern::Gbrg) => 10,
            Self::Bayer(CfaPattern::Bggr) => 11,
            Self::Cmy(c) => c,
            Self::Rgb => 100,
            Self::Bgr => 101,
        }
    }

    /// Samples per pixel in the file.
    pub fn planes(self) -> usize {
        match self {
            Self::Rgb | Self::Bgr => 3,
            _ => 1,
        }
    }

    pub fn cfa(self) -> Option<CfaPattern> {
        match self {
            Self::Bayer(p) => Some(p),
            _ => None,
        }
    }
}

/// How to interpret 16-bit samples.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Endianness {
    /// Detect from the data (see the module docs).
    #[default]
    Auto,
    Little,
    Big,
    /// Follow the header flag literally, as the specification describes it.
    Header,
}

/// The decoded header.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SerHeader {
    pub lu_id: i32,
    pub color: ColorId,
    /// The raw `LittleEndian` field.
    pub little_endian_flag: i32,
    pub width: usize,
    pub height: usize,
    pub bit_depth: u32,
    /// Frame count from the header.
    pub frame_count: usize,
    pub observer: String,
    pub instrument: String,
    pub telescope: String,
    pub date_time: i64,
    pub date_time_utc: i64,
}

impl SerHeader {
    pub fn bytes_per_sample(&self) -> usize {
        if self.bit_depth > 8 { 2 } else { 1 }
    }

    pub fn frame_bytes(&self) -> usize {
        self.width * self.height * self.color.planes() * self.bytes_per_sample()
    }

    pub fn parse(b: &[u8]) -> Result<Self> {
        if b.len() < HEADER_LEN as usize {
            return Err(PlanetaryError::Format("SER: file is shorter than its 178-byte header".into()));
        }
        if &b[..14] != FILE_ID {
            return Err(PlanetaryError::Format("SER: missing LUCAM-RECORDER signature".into()));
        }
        let i32_at = |o: usize| i32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
        let i64_at = |o: usize| {
            let mut a = [0u8; 8];
            a.copy_from_slice(&b[o..o + 8]);
            i64::from_le_bytes(a)
        };
        let text = |o: usize| {
            let s = &b[o..o + 40];
            let end = s.iter().position(|&c| c == 0).unwrap_or(40);
            String::from_utf8_lossy(&s[..end]).trim().to_owned()
        };
        let color_code = i32_at(18);
        let color = ColorId::from_code(color_code)
            .ok_or_else(|| PlanetaryError::Format(format!("SER: unknown ColorID {color_code}")))?;
        let dim = |v: i32, what: &str| -> Result<usize> {
            if (1..=65_535).contains(&v) {
                Ok(v as usize)
            } else {
                Err(PlanetaryError::Format(format!("SER: invalid {what} {v}")))
            }
        };
        let depth = i32_at(34);
        if !(1..=16).contains(&depth) {
            return Err(PlanetaryError::Format(format!("SER: unsupported pixel depth {depth}")));
        }
        let count = i32_at(38);
        if count < 0 {
            return Err(PlanetaryError::Format(format!("SER: invalid frame count {count}")));
        }
        Ok(Self {
            lu_id: i32_at(14),
            color,
            little_endian_flag: i32_at(22),
            width: dim(i32_at(26), "width")?,
            height: dim(i32_at(30), "height")?,
            bit_depth: depth as u32,
            frame_count: count as usize,
            observer: text(42),
            instrument: text(82),
            telescope: text(122),
            date_time: i64_at(162),
            date_time_utc: i64_at(170),
        })
    }

    pub fn to_bytes(&self) -> [u8; HEADER_LEN as usize] {
        let mut b = [0u8; HEADER_LEN as usize];
        b[..14].copy_from_slice(FILE_ID);
        let mut put = |o: usize, v: i32| b[o..o + 4].copy_from_slice(&v.to_le_bytes());
        put(14, self.lu_id);
        put(18, self.color.code());
        put(22, self.little_endian_flag);
        put(26, self.width as i32);
        put(30, self.height as i32);
        put(34, self.bit_depth as i32);
        put(38, self.frame_count.min(i32::MAX as usize) as i32);
        for (o, s) in [(42, &self.observer), (82, &self.instrument), (122, &self.telescope)] {
            let bytes = s.as_bytes();
            let n = bytes.len().min(40);
            b[o..o + n].copy_from_slice(&bytes[..n]);
        }
        b[162..170].copy_from_slice(&self.date_time.to_le_bytes());
        b[170..178].copy_from_slice(&self.date_time_utc.to_le_bytes());
        b
    }
}

/// A SER file opened for streaming reads. Reads are serialized through a mutex, so one reader
/// can be shared by worker threads.
pub struct SerReader {
    path: PathBuf,
    header: SerHeader,
    /// Frames actually present (a truncated recording has fewer than the header says).
    frames: usize,
    little_endian: bool,
    file: Mutex<File>,
    timestamps: Option<Vec<i64>>,
}

impl std::fmt::Debug for SerReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SerReader").field("path", &self.path).field("header", &self.header).finish()
    }
}

impl SerReader {
    pub fn open(path: impl AsRef<Path>, endianness: Endianness) -> Result<Self> {
        let path = path.as_ref();
        let io = |e| PlanetaryError::io(path, e);
        let mut file = File::open(path).map_err(io)?;
        let len = file.metadata().map_err(io)?.len();
        let mut hb = [0u8; HEADER_LEN as usize];
        file.read_exact(&mut hb).map_err(|_| PlanetaryError::Format("SER: file is shorter than its header".into()))?;
        let header = SerHeader::parse(&hb)?;
        let fb = header.frame_bytes() as u64;
        let available = ((len - HEADER_LEN) / fb) as usize;
        let frames = header.frame_count.min(available);
        if frames == 0 {
            return Err(PlanetaryError::Format("SER: the file holds no complete frame".into()));
        }
        // Timestamps follow the last frame when the file is long enough for them.
        let ts_start = HEADER_LEN + fb * header.frame_count as u64;
        let timestamps = if frames == header.frame_count && len >= ts_start + 8 * frames as u64 {
            let mut raw = vec![0u8; 8 * frames];
            file.seek(SeekFrom::Start(ts_start)).map_err(io)?;
            file.read_exact(&mut raw).map_err(io)?;
            let ts: Vec<i64> = raw.as_chunks::<8>().0.iter().map(|c| i64::from_le_bytes(*c)).collect();
            if ts.iter().all(|&t| t == 0) { None } else { Some(ts) }
        } else {
            None
        };
        let mut r =
            Self { path: path.to_owned(), header, frames, little_endian: true, file: Mutex::new(file), timestamps };
        r.little_endian = match endianness {
            Endianness::Little => true,
            Endianness::Big => false,
            Endianness::Header => r.header.little_endian_flag != 0,
            Endianness::Auto => r.detect_little_endian()?,
        };
        Ok(r)
    }

    fn detect_little_endian(&self) -> Result<bool> {
        if self.header.bytes_per_sample() == 1 {
            return Ok(true);
        }
        let raw = self.read_raw(0)?;
        // Data of fewer than 16 significant bits: the right interpretation stays in range
        // (right-aligned data) or keeps the unused low bits at zero (left-aligned data).
        let depth = self.header.bit_depth;
        if depth < 16 {
            let max = (1u32 << depth) - 1;
            let unused = (1u16 << (16 - depth)) - 1;
            let misfits = |le: bool| -> usize {
                raw.as_chunks::<2>()
                    .0
                    .iter()
                    .filter(|c| {
                        let v = if le { u16::from_le_bytes(**c) } else { u16::from_be_bytes(**c) };
                        u32::from(v) > max && v & unused != 0
                    })
                    .count()
            };
            let (le, be) = (misfits(true), misfits(false));
            if le != be {
                return Ok(le < be);
            }
        }
        let roughness = |le: bool| -> f64 {
            let v: Vec<f64> = raw
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| f64::from(if le { u16::from_le_bytes(*c) } else { u16::from_be_bytes(*c) }))
                .collect();
            let step = self.header.color.planes();
            let sum: f64 = v.windows(step + 1).map(|w| (w[step] - w[0]).abs()).sum();
            let mean = v.iter().sum::<f64>() / v.len().max(1) as f64;
            sum / (mean + 1.0)
        };
        Ok(roughness(true) <= roughness(false))
    }

    pub fn header(&self) -> &SerHeader {
        &self.header
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn len(&self) -> usize {
        self.frames
    }

    pub fn is_empty(&self) -> bool {
        self.frames == 0
    }

    pub fn is_little_endian(&self) -> bool {
        self.little_endian
    }

    /// Per-frame timestamps (100 ns ticks since 0001-01-01 UTC), when the file has them.
    pub fn timestamps(&self) -> Option<&[i64]> {
        self.timestamps.as_deref()
    }

    /// The raw bytes of frame `i`.
    pub fn read_raw(&self, i: usize) -> Result<Vec<u8>> {
        let mut buf = vec![0u8; self.header.frame_bytes()];
        self.read_raw_into(i, &mut buf)?;
        Ok(buf)
    }

    fn read_raw_into(&self, i: usize, buf: &mut [u8]) -> Result<()> {
        if i >= self.frames {
            return Err(PlanetaryError::Invalid(format!("frame {i} out of range (0..{})", self.frames)));
        }
        let off = HEADER_LEN + (self.header.frame_bytes() as u64) * i as u64;
        let mut f = self.file.lock().unwrap_or_else(|e| e.into_inner());
        f.seek(SeekFrom::Start(off)).map_err(|e| PlanetaryError::io(&self.path, e))?;
        f.read_exact(buf).map_err(|e| PlanetaryError::io(&self.path, e))
    }

    /// Frame `i` normalized to [0, 1] by the container's full scale (255 or 65535): one plane
    /// for mono and mosaics, three (R, G, B) for colour files.
    pub fn read_frame(&self, i: usize) -> Result<Image> {
        let raw = self.read_raw(i)?;
        let h = &self.header;
        let (w, ht, planes) = (h.width, h.height, h.color.planes());
        let n = w * ht;
        let mut data = vec![0f32; n * planes];
        let order: [usize; 3] = if h.color == ColorId::Bgr { [2, 1, 0] } else { [0, 1, 2] };
        let mut put = |idx: usize, v: f32| {
            let (px, s) = (idx / planes, idx % planes);
            data[order[s] * n + px] = v;
        };
        if h.bytes_per_sample() == 1 {
            for (i, &b) in raw.iter().enumerate() {
                put(i, f32::from(b) / 255.0);
            }
        } else {
            for (i, c) in raw.as_chunks::<2>().0.iter().enumerate() {
                let v = if self.little_endian { u16::from_le_bytes(*c) } else { u16::from_be_bytes(*c) };
                put(i, f32::from(v) / 65535.0);
            }
        }
        Image::from_planar(w, ht, planes, data).map_err(|e| PlanetaryError::Invalid(e.to_string()))
    }
}

/// Writes a SER file frame by frame; [`SerWriter::finish`] patches the frame count and appends
/// timestamps.
pub struct SerWriter {
    path: PathBuf,
    out: BufWriter<File>,
    header: SerHeader,
    written: usize,
}

impl SerWriter {
    /// `header.frame_count` is ignored (set by `finish`). 16-bit data is written little-endian.
    pub fn create(path: impl AsRef<Path>, header: SerHeader) -> Result<Self> {
        let path = path.as_ref();
        let mut header = header;
        if header.width == 0 || header.height == 0 || !(1..=16).contains(&header.bit_depth) {
            return Err(PlanetaryError::Invalid("SER: invalid dimensions or bit depth".into()));
        }
        header.frame_count = 0;
        header.little_endian_flag = 0;
        let file = File::create(path).map_err(|e| PlanetaryError::io(path, e))?;
        let mut out = BufWriter::with_capacity(1 << 20, file);
        out.write_all(&header.to_bytes()).map_err(|e| PlanetaryError::io(path, e))?;
        Ok(Self { path: path.to_owned(), out, header, written: 0 })
    }

    /// Append a frame (values in [0, 1]; one plane, or three for RGB/BGR files).
    pub fn write_frame(&mut self, img: &Image) -> Result<()> {
        let h = &self.header;
        let planes = h.color.planes();
        if img.width() != h.width || img.height() != h.height || img.channels() != planes {
            return Err(PlanetaryError::Invalid(format!(
                "SER: frame is {}x{}x{}, file is {}x{}x{planes}",
                img.width(),
                img.height(),
                img.channels(),
                h.width,
                h.height
            )));
        }
        let order: [usize; 3] = if h.color == ColorId::Bgr { [2, 1, 0] } else { [0, 1, 2] };
        let n = h.width * h.height;
        let two = h.bytes_per_sample() == 2;
        let max = ((1u32 << h.bit_depth) - 1) as f32;
        let full = if two { 65535.0 } else { 255.0 };
        let mut buf = Vec::with_capacity(h.frame_bytes());
        for px in 0..n {
            for &c in order.iter().take(planes) {
                let v = img.data()[c * n + px];
                let v = if v.is_finite() { (v.clamp(0.0, 1.0) * full).round().min(max) } else { 0.0 };
                if two {
                    buf.extend_from_slice(&(v as u16).to_le_bytes());
                } else {
                    buf.push(v as u8);
                }
            }
        }
        self.out.write_all(&buf).map_err(|e| PlanetaryError::io(&self.path, e))?;
        self.written += 1;
        Ok(())
    }

    pub fn frames_written(&self) -> usize {
        self.written
    }

    /// Patch the frame count, append `timestamps` (one per frame) and flush.
    pub fn finish(mut self, timestamps: Option<&[i64]>) -> Result<()> {
        let io = |e| PlanetaryError::io(&self.path, e);
        if let Some(ts) = timestamps {
            if ts.len() != self.written {
                return Err(PlanetaryError::Invalid(format!(
                    "SER: {} timestamps for {} frames",
                    ts.len(),
                    self.written
                )));
            }
            for t in ts {
                self.out.write_all(&t.to_le_bytes()).map_err(io)?;
            }
        }
        self.out.flush().map_err(io)?;
        let mut file = self.out.into_inner().map_err(|e| PlanetaryError::io(&self.path, e.into_error()))?;
        file.seek(SeekFrom::Start(38)).map_err(|e| PlanetaryError::io(&self.path, e))?;
        file.write_all(&(self.written.min(i32::MAX as usize) as i32).to_le_bytes())
            .map_err(|e| PlanetaryError::io(&self.path, e))?;
        file.sync_all().map_err(|e| PlanetaryError::io(&self.path, e))?;
        Ok(())
    }
}

/// A header for a new file.
pub fn new_header(width: usize, height: usize, color: ColorId, bit_depth: u32) -> SerHeader {
    SerHeader {
        lu_id: 0,
        color,
        little_endian_flag: 0,
        width,
        height,
        bit_depth,
        frame_count: 0,
        observer: String::new(),
        instrument: String::new(),
        telescope: String::new(),
        date_time: 0,
        date_time_utc: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ramp(w: usize, h: usize, c: usize, k: f32) -> Image {
        let data = (0..w * h * c).map(|i| ((i as f32 * 0.37 + k) % 1.0).abs()).collect();
        Image::from_planar(w, h, c, data).unwrap()
    }

    #[test]
    fn round_trip_mono16_with_timestamps() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.ser");
        let mut h = new_header(7, 5, ColorId::Bayer(CfaPattern::Rggb), 12);
        h.instrument = "ZWO ASI462MC".into();
        let mut w = SerWriter::create(&p, h).unwrap();
        let frames: Vec<Image> = (0..4).map(|k| ramp(7, 5, 1, k as f32 * 0.1)).collect();
        for f in &frames {
            // Keep within the 12-bit range so nothing is clipped.
            let mut g = f.clone();
            g.data_mut().iter_mut().for_each(|v| *v *= 4095.0 / 65535.0);
            w.write_frame(&g).unwrap();
        }
        let ts = [TICKS_AT_UNIX_EPOCH, TICKS_AT_UNIX_EPOCH + 1, TICKS_AT_UNIX_EPOCH + 2, TICKS_AT_UNIX_EPOCH + 3];
        w.finish(Some(&ts)).unwrap();

        let r = SerReader::open(&p, Endianness::Auto).unwrap();
        assert_eq!(r.len(), 4);
        assert_eq!(r.header().color.cfa(), Some(CfaPattern::Rggb));
        assert_eq!(r.header().instrument, "ZWO ASI462MC");
        assert_eq!(r.header().bit_depth, 12);
        assert!(r.is_little_endian());
        assert_eq!(r.timestamps(), Some(&ts[..]));
        let f2 = r.read_frame(2).unwrap();
        for (a, b) in f2.data().iter().zip(frames[2].data()) {
            assert!((a - (b * 4095.0 / 65535.0)).abs() < 1.0 / 65535.0 + 1e-6);
        }
        assert!(r.read_frame(4).is_err());
    }

    #[test]
    fn bgr8_is_reordered() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("c.ser");
        let img = Image::from_planar(2, 1, 3, vec![1.0, 0.0, 0.0, 0.0, 0.0, 1.0]).unwrap(); // R, G, B planes
        let mut w = SerWriter::create(&p, new_header(2, 1, ColorId::Bgr, 8)).unwrap();
        w.write_frame(&img).unwrap();
        w.finish(None).unwrap();
        let bytes = std::fs::read(&p).unwrap();
        // Pixel 0 is red → BGR bytes 0,0,255; pixel 1 is blue → 255,0,0.
        assert_eq!(&bytes[178..184], &[0, 0, 255, 255, 0, 0]);
        let r = SerReader::open(&p, Endianness::Auto).unwrap();
        assert_eq!(r.read_frame(0).unwrap(), img);
        assert!(r.timestamps().is_none());
    }

    #[test]
    fn detects_big_endian_data_and_truncation() {
        // Hand-made file: big-endian 16-bit smooth ramp, header claims 3 frames, 2 present.
        let (w, h) = (16, 8);
        let mut hd = new_header(w, h, ColorId::Mono, 16);
        hd.frame_count = 3;
        let mut bytes = hd.to_bytes().to_vec();
        for k in 0..2u16 {
            for i in 0..(w * h) as u16 {
                bytes.extend_from_slice(&(1000 + i * 37 + k).to_be_bytes());
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("b.ser");
        std::fs::write(&p, &bytes).unwrap();
        let r = SerReader::open(&p, Endianness::Auto).unwrap();
        assert!(!r.is_little_endian());
        assert_eq!(r.len(), 2);
        let f = r.read_frame(1).unwrap();
        assert!((f.data()[1] - (1000.0 + 37.0 + 1.0) / 65535.0).abs() < 1e-7);
        // Forcing the wrong order is honoured.
        assert!(SerReader::open(&p, Endianness::Little).unwrap().is_little_endian());
    }

    #[test]
    fn rejects_garbage() {
        assert!(SerHeader::parse(b"short").is_err());
        let mut b = new_header(4, 4, ColorId::Mono, 8).to_bytes();
        b[0] = b'X';
        assert!(SerHeader::parse(&b).is_err());
        let mut b = new_header(4, 4, ColorId::Mono, 8).to_bytes();
        b[18] = 55;
        assert!(SerHeader::parse(&b).is_err());
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("e.ser");
        std::fs::write(&p, new_header(4, 4, ColorId::Mono, 8).to_bytes()).unwrap();
        assert!(SerReader::open(&p, Endianness::Auto).is_err());
    }
}
