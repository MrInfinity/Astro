//! Camera raw decoding (NEF, CR2, CR3, ARW, DNG, …) through LibRaw 0.21.
//!
//! Returns the **unprocessed** visible CFA mosaic: no black subtraction, no white balance,
//! no demosaicing, no gamma, which is what astronomical calibration needs. The black and
//! saturation levels LibRaw reports are returned alongside so they can go into the header.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::path::Path;

#[repr(C)]
#[derive(Clone, Copy)]
struct RawInfoC {
    raw_width: i32,
    raw_height: i32,
    width: i32,
    height: i32,
    top_margin: i32,
    left_margin: i32,
    is_bayer: i32,
    pattern: [c_char; 8],
    black: u32,
    cblack: [u32; 4],
    maximum: u32,
    raw_bps: u32,
    iso_speed: f32,
    shutter: f32,
    aperture: f32,
    focal_len: f32,
    sensor_temperature: f32,
    camera_temperature: f32,
    timestamp: i64,
    date_local: [c_char; 32],
    make: [c_char; 64],
    model: [c_char; 64],
    flip: i32,
}

unsafe extern "C" {
    fn astro_raw_new() -> *mut c_void;
    fn astro_raw_free(h: *mut c_void);
    fn astro_raw_open_buffer(h: *mut c_void, buf: *const c_void, len: usize) -> c_int;
    fn astro_raw_unpack(h: *mut c_void) -> c_int;
    fn astro_raw_get_info(h: *mut c_void, out: *mut RawInfoC) -> c_int;
    fn astro_raw_copy_visible(h: *mut c_void, out: *mut u16, len: usize) -> c_int;
    fn astro_raw_strerror(code: c_int) -> *const c_char;
    fn astro_raw_version() -> *const c_char;
}

#[derive(Debug, thiserror::Error)]
pub enum RawError {
    #[error("I/O error reading {path}: {source}")]
    Io { path: String, source: std::io::Error },
    #[error("LibRaw: {0}")]
    LibRaw(String),
    #[error("not a Bayer CFA raw (X-Trans, monochrome and Foveon sensors are not supported yet)")]
    NotBayer,
    #[error("LibRaw could not allocate a decoder")]
    Alloc,
}

/// Metadata reported by LibRaw.
#[derive(Clone, Debug, PartialEq)]
pub struct RawInfo {
    pub make: String,
    pub model: String,
    /// Bayer pattern of the visible area's top-left 2×2 block (`"RGGB"`, …).
    pub pattern: String,
    pub raw_width: u32,
    pub raw_height: u32,
    pub top_margin: u32,
    pub left_margin: u32,
    /// Common black level plus the mean of the per-channel offsets (ADU).
    pub black_level: f64,
    pub channel_black: [u32; 4],
    pub white_level: u32,
    pub bits_per_sample: u32,
    pub iso: Option<f32>,
    pub exposure_s: Option<f32>,
    pub f_number: Option<f32>,
    pub focal_mm: Option<f32>,
    /// Camera clock at capture (`YYYY-MM-DDTHH:MM:SS`), in whatever zone the camera is set to.
    pub date_local: Option<String>,
    pub sensor_temp_c: Option<f32>,
    pub flip: i32,
}

/// A decoded raw frame: the visible CFA area, row-major, top row first.
#[derive(Clone, Debug)]
pub struct RawFrame {
    pub width: usize,
    pub height: usize,
    pub data: Vec<u16>,
    pub info: RawInfo,
}

fn cstr(chars: &[c_char]) -> String {
    let bytes: Vec<u8> = chars.iter().take_while(|&&c| c != 0).map(|&c| c as u8).collect();
    String::from_utf8_lossy(&bytes).trim().to_owned()
}

fn check(code: c_int) -> Result<(), RawError> {
    if code == 0 {
        return Ok(());
    }
    // SAFETY: libraw_strerror returns a pointer to a static string for any code.
    let msg = unsafe { CStr::from_ptr(astro_raw_strerror(code)) }.to_string_lossy().into_owned();
    Err(RawError::LibRaw(msg))
}

/// Owns a LibRaw instance.
struct Decoder {
    handle: *mut c_void,
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: handle came from astro_raw_new and is freed exactly once.
        unsafe { astro_raw_free(self.handle) }
    }
}

/// LibRaw version string, e.g. `"0.21.1-Release"`.
pub fn libraw_version() -> String {
    // SAFETY: returns a static NUL-terminated string.
    unsafe { CStr::from_ptr(astro_raw_version()) }.to_string_lossy().into_owned()
}

/// Decode a raw file from disk.
pub fn decode_file(path: impl AsRef<Path>) -> Result<RawFrame, RawError> {
    let path = path.as_ref();
    let bytes = std::fs::read(path).map_err(|source| RawError::Io { path: path.display().to_string(), source })?;
    decode_bytes(&bytes)
}

/// Decode a raw file already in memory.
pub fn decode_bytes(bytes: &[u8]) -> Result<RawFrame, RawError> {
    // SAFETY: plain allocation; null on failure.
    let handle = unsafe { astro_raw_new() };
    if handle.is_null() {
        return Err(RawError::Alloc);
    }
    let dec = Decoder { handle };
    // SAFETY: `bytes` outlives `dec` (dropped at the end of this function), as LibRaw requires.
    check(unsafe { astro_raw_open_buffer(dec.handle, bytes.as_ptr().cast(), bytes.len()) })?;
    // SAFETY: valid handle with an opened buffer.
    check(unsafe { astro_raw_unpack(dec.handle) })?;
    let mut c = std::mem::MaybeUninit::<RawInfoC>::zeroed();
    // SAFETY: the shim writes the whole struct on success.
    check(unsafe { astro_raw_get_info(dec.handle, c.as_mut_ptr()) })?;
    // SAFETY: zero-initialized and filled by the shim; all-zero is a valid RawInfoC anyway.
    let c = unsafe { c.assume_init() };
    if c.is_bayer == 0 || c.width <= 0 || c.height <= 0 {
        return Err(RawError::NotBayer);
    }
    let (width, height) = (c.width as usize, c.height as usize);
    let mut data = vec![0u16; width * height];
    // SAFETY: `data` has exactly width*height elements, the size the shim checks against.
    match unsafe { astro_raw_copy_visible(dec.handle, data.as_mut_ptr(), data.len()) } {
        0 => {}
        -1 => return Err(RawError::NotBayer),
        code => return Err(RawError::LibRaw(format!("copying raw data failed ({code})"))),
    }

    let positive = |v: f32| (v.is_finite() && v > 0.0).then_some(v);
    let temp = [c.sensor_temperature, c.camera_temperature].into_iter().find(|t| *t > -273.0 && *t < 150.0);
    let date = cstr(&c.date_local);
    let info = RawInfo {
        make: cstr(&c.make),
        model: cstr(&c.model),
        pattern: cstr(&c.pattern),
        raw_width: c.raw_width as u32,
        raw_height: c.raw_height as u32,
        top_margin: c.top_margin as u32,
        left_margin: c.left_margin as u32,
        black_level: f64::from(c.black) + c.cblack.iter().map(|&v| f64::from(v)).sum::<f64>() / 4.0,
        channel_black: c.cblack,
        white_level: c.maximum,
        bits_per_sample: c.raw_bps,
        iso: positive(c.iso_speed),
        exposure_s: positive(c.shutter),
        f_number: positive(c.aperture),
        focal_mm: positive(c.focal_len),
        date_local: (!date.is_empty()).then_some(date),
        sensor_temp_c: temp,
        flip: c.flip,
    };
    Ok(RawFrame { width, height, data, info })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_reports_version() {
        assert!(libraw_version().starts_with("0.21"), "{}", libraw_version());
    }

    #[test]
    fn garbage_is_rejected_not_crashing() {
        let err = decode_bytes(b"definitely not a raw file").unwrap_err();
        assert!(matches!(err, RawError::LibRaw(_)), "{err}");
    }

    /// Set ASTRO_TEST_RAW to a NEF/CR2/... file to check a real decode.
    #[test]
    fn decodes_real_file_when_provided() {
        let Ok(path) = std::env::var("ASTRO_TEST_RAW") else { return };
        let frame = decode_file(&path).expect("decode");
        assert_eq!(frame.data.len(), frame.width * frame.height);
        assert_eq!(frame.info.pattern.len(), 4);
        assert!(frame.info.white_level > 0);
        eprintln!("{path}: {}x{} {:?}", frame.width, frame.height, frame.info);
    }
}
