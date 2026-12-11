//! Camera raw files → [`ImageFile`].
//!
//! The visible CFA area is returned as a one-channel image: raw ADU normalized by 65535
//! (a 14-bit DSLR therefore spans 0…0.25), black level **not** subtracted. Bias/dark
//! calibration removes the pedestal; the level LibRaw reports is kept in `BLKLEVEL`.

use astro_core::{CfaPattern, FrameKind, FrameMeta, Header, Image, U16_SCALE};

use crate::{FileFormat, ImageFile, Result, SampleFormat};

/// Extensions treated as camera raw (lower case).
pub const RAW_EXTENSIONS: &[&str] = &[
    "nef", "nrw", "cr2", "cr3", "crw", "arw", "srf", "sr2", "raf", "orf", "rw2", "pef", "dng", "3fr", "iiq", "erf",
    "kdc", "mrw", "x3f", "srw",
];

/// Decode a raw file held in memory.
pub fn read(bytes: &[u8]) -> Result<ImageFile> {
    let frame = astro_raw::decode_bytes(bytes)?;
    let data: Vec<f32> = frame.data.iter().map(|&v| f32::from(v) / U16_SCALE).collect();
    let image = Image::from_planar(frame.width, frame.height, 1, data)
        .map_err(|e| crate::IoError::Unsupported(e.to_string()))?;
    let info = &frame.info;

    let meta = FrameMeta {
        // Raw files carry no calibration role; ingest classifies them by folder or user choice.
        kind: None::<FrameKind>,
        exposure_s: info.exposure_s.map(f64::from),
        iso: info.iso.map(|v| v.round() as u32),
        sensor_temp_c: info.sensor_temp_c.map(f64::from),
        cfa: CfaPattern::parse(&info.pattern),
        focal_mm: info.focal_mm.map(f64::from),
        f_number: info.f_number.map(f64::from),
        aperture_mm: match (info.focal_mm, info.f_number) {
            (Some(f), Some(n)) if n > 0.0 => Some(f64::from(f) / f64::from(n)),
            _ => None,
        },
        instrument: Some(format!("{} {}", info.make, info.model).trim().to_owned()).filter(|s| !s.is_empty()),
        black_level_adu: Some(info.black_level),
        white_level_adu: Some(f64::from(info.white_level)),
        ..Default::default()
    };
    let mut header = Header::new();
    meta.write_to(&mut header);
    if let Some(date) = &info.date_local {
        // Camera clocks are usually local time with no zone, so this is not a UTC DATE-OBS.
        header.set("DATE-LOC", date.as_str(), Some("Camera clock time at start (zone unknown)"));
    }
    header.set("CAMMAKE", info.make.as_str(), Some("Camera manufacturer"));
    header.set("CAMMODEL", info.model.as_str(), Some("Camera model"));
    header.set("RAWBITS", i64::from(info.bits_per_sample), Some("Raw bits per sample"));
    header.add_history(&format!(
        "Decoded with LibRaw {} (unprocessed CFA, no black subtraction)",
        astro_raw::libraw_version()
    ));
    Ok(ImageFile { image, header, sample_format: SampleFormat::U16, file_format: FileFormat::Raw })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Set ASTRO_TEST_RAW=path/to/file.NEF to exercise a real camera file.
    #[test]
    fn real_raw_to_fits_round_trip() {
        let Ok(path) = std::env::var("ASTRO_TEST_RAW") else { return };
        let f = crate::read(&path).unwrap();
        let meta = f.meta();
        assert!(meta.cfa.is_some(), "Bayer pattern expected");
        assert!(meta.iso.is_some() && meta.exposure_s.is_some());
        let mut buf = Vec::new();
        crate::fits::write(&mut buf, &f.image, &f.header, SampleFormat::U16).unwrap();
        let back = crate::fits::read(&buf).unwrap();
        assert_eq!(back.image, f.image, "raw ADU must survive a U16 FITS exactly");
        assert_eq!(back.meta().cfa, meta.cfa);
    }
}
