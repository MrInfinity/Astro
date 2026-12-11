//! Typed acquisition metadata and its mapping to FITS keywords.
//!
//! Keyword choices follow what NINA writes and what Siril / PixInsight read
//! (see <https://nighttime-imaging.eu/docs/master/site/advanced/file_formats/fits/>
//! and the FITS standard 4.0, §4.4.2). Reading accepts common aliases written by
//! other capture programs.

use serde::{Deserialize, Serialize};

use crate::angle::{format_dec_dms, format_ra_hms, parse_dec_dms, parse_ra_hms};
use crate::{CfaPattern, Header, HeaderValue};

/// Calibration role of a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FrameKind {
    Light,
    Dark,
    Flat,
    Bias,
    DarkFlat,
}

impl FrameKind {
    /// Value written to `IMAGETYP` (NINA style).
    pub fn imagetyp(self) -> &'static str {
        match self {
            Self::Light => "LIGHT",
            Self::Dark => "DARK",
            Self::Flat => "FLAT",
            Self::Bias => "BIAS",
            Self::DarkFlat => "DARKFLAT",
        }
    }

    /// Parse `IMAGETYP` values from NINA, MaxIm DL, SGP, Siril, APT
    /// (`"Light Frame"`, `"DARKFLAT"`, `"Flat Field"`, `"Offset"`, …).
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.to_ascii_lowercase().replace(['_', '-', ' '], "");
        if s.contains("dark") && s.contains("flat") {
            Some(Self::DarkFlat)
        } else if s.contains("bias") || s.contains("offset") || s.contains("zero") {
            Some(Self::Bias)
        } else if s.contains("dark") {
            Some(Self::Dark)
        } else if s.contains("flat") {
            Some(Self::Flat)
        } else if s.contains("light") || s.contains("object") || s.contains("science") {
            Some(Self::Light)
        } else {
            None
        }
    }
}

/// Acquisition metadata for one frame or stack. Every field is optional because
/// files from other software carry arbitrary subsets.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FrameMeta {
    pub object: Option<String>,
    pub kind: Option<FrameKind>,
    /// UTC start of exposure, ISO-8601 without zone (`2026-12-08T03:12:45.123`).
    pub date_obs: Option<String>,
    pub exposure_s: Option<f64>,
    pub iso: Option<u32>,
    pub gain: Option<f64>,
    pub offset: Option<f64>,
    pub sensor_temp_c: Option<f64>,
    pub filter: Option<String>,
    /// Bayer pattern relative to the top-left pixel of the top-down image.
    pub cfa: Option<CfaPattern>,
    pub focal_mm: Option<f64>,
    pub aperture_mm: Option<f64>,
    pub f_number: Option<f64>,
    pub pixel_um: Option<f64>,
    pub binning: Option<u32>,
    pub instrument: Option<String>,
    pub telescope: Option<String>,
    pub ra_deg: Option<f64>,
    pub dec_deg: Option<f64>,
    pub site_lat: Option<f64>,
    pub site_lon: Option<f64>,
    pub site_elev_m: Option<f64>,
    pub stack_count: Option<u32>,
    pub live_time_s: Option<f64>,
    /// Camera black level in raw ADU (DSLR pedestal), when known.
    pub black_level_adu: Option<f64>,
    /// Camera saturation level in raw ADU, when known.
    pub white_level_adu: Option<f64>,
}

fn f64_any(h: &Header, keys: &[&str]) -> Option<f64> {
    h.get_any(keys).and_then(HeaderValue::as_f64)
}

fn str_any(h: &Header, keys: &[&str]) -> Option<String> {
    h.get_any(keys).and_then(HeaderValue::as_str).map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

fn u32_any(h: &Header, keys: &[&str]) -> Option<u32> {
    h.get_any(keys).and_then(HeaderValue::as_f64).filter(|v| *v >= 0.0).map(|v| v.round() as u32)
}

/// Coordinate in degrees, given either as a number or a sexagesimal string.
fn coord(h: &Header, numeric: &str, sexa: &str, parse: fn(&str) -> Option<f64>) -> Option<f64> {
    match h.get(numeric) {
        Some(HeaderValue::Str(s)) => parse_dec_or_sexa(s, parse),
        Some(v) => v.as_f64(),
        None => h.get_str(sexa).and_then(parse),
    }
}

fn parse_dec_or_sexa(s: &str, parse: fn(&str) -> Option<f64>) -> Option<f64> {
    // A bare number in RA/DEC is degrees; anything with separators is sexagesimal.
    s.trim().parse::<f64>().ok().or_else(|| parse(s))
}

impl FrameMeta {
    /// Read metadata from header keywords, accepting common aliases.
    pub fn from_header(h: &Header) -> Self {
        Self {
            object: str_any(h, &["OBJECT", "OBJNAME"]),
            kind: str_any(h, &["IMAGETYP", "FRAMETYP", "FRAME"]).and_then(|s| FrameKind::parse(&s)),
            date_obs: str_any(h, &["DATE-OBS", "DATE_OBS", "DATE-BEG"]),
            exposure_s: f64_any(h, &["EXPTIME", "EXPOSURE", "EXP_TIME"]),
            iso: u32_any(h, &["ISOSPEED", "ISO"]),
            gain: f64_any(h, &["GAIN", "EGAIN_SET"]),
            offset: f64_any(h, &["OFFSET", "BLKLEVEL_SET"]),
            sensor_temp_c: f64_any(h, &["CCD-TEMP", "CCD_TEMP", "TEMPERAT", "SENSTEMP"]),
            filter: str_any(h, &["FILTER", "FILTNAME"]),
            cfa: str_any(h, &["BAYERPAT", "COLORTYP", "CFATYPE"]).and_then(|s| CfaPattern::parse(&s)),
            focal_mm: f64_any(h, &["FOCALLEN", "FOCAL"]),
            aperture_mm: f64_any(h, &["APTDIA", "APERTURE"]),
            f_number: f64_any(h, &["FOCRATIO", "FNUMBER"]),
            pixel_um: f64_any(h, &["XPIXSZ", "PIXSIZE1", "PIXSIZE"]),
            binning: u32_any(h, &["XBINNING", "BINNING"]),
            instrument: str_any(h, &["INSTRUME", "CAMERA"]),
            telescope: str_any(h, &["TELESCOP"]),
            ra_deg: coord(h, "RA", "OBJCTRA", parse_ra_hms),
            dec_deg: coord(h, "DEC", "OBJCTDEC", parse_dec_dms),
            site_lat: f64_any(h, &["SITELAT", "LAT-OBS", "OBSLAT"])
                .or_else(|| h.get_str("SITELAT").and_then(parse_dec_dms)),
            site_lon: f64_any(h, &["SITELONG", "LONG-OBS", "OBSLONG"]),
            site_elev_m: f64_any(h, &["SITEELEV", "ALT-OBS", "OBSALT"]),
            stack_count: u32_any(h, &["STACKCNT", "NCOMBINE"]),
            live_time_s: f64_any(h, &["LIVETIME"]),
            black_level_adu: f64_any(h, &["BLKLEVEL"]),
            white_level_adu: f64_any(h, &["SATLEVEL"]),
        }
    }

    /// Write every known field into `h` (replacing existing keys). Unknown fields are left alone.
    pub fn write_to(&self, h: &mut Header) {
        fn put<T: Into<HeaderValue> + Clone>(h: &mut Header, key: &str, v: &Option<T>, comment: &str) {
            if let Some(v) = v {
                h.set(key, v.clone(), Some(comment));
            }
        }
        put(h, "OBJECT", &self.object, "Name of the object of interest");
        put(h, "IMAGETYP", &self.kind.map(|k| k.imagetyp()), "Type of exposure");
        put(h, "DATE-OBS", &self.date_obs, "UTC start of exposure");
        put(h, "EXPTIME", &self.exposure_s, "[s] Exposure duration");
        put(h, "EXPOSURE", &self.exposure_s, "[s] Exposure duration");
        put(h, "ISOSPEED", &self.iso, "ISO camera setting");
        put(h, "GAIN", &self.gain, "Sensor gain");
        put(h, "OFFSET", &self.offset, "Sensor gain offset");
        put(h, "CCD-TEMP", &self.sensor_temp_c, "[degC] Sensor temperature");
        put(h, "FILTER", &self.filter, "Active filter name");
        if let Some(cfa) = self.cfa {
            h.set("BAYERPAT", cfa.as_str(), Some("Bayer color pattern (top-down)"));
            h.set("XBAYROFF", 0i64, Some("X offset of Bayer array"));
            h.set("YBAYROFF", 0i64, Some("Y offset of Bayer array"));
        }
        put(h, "FOCALLEN", &self.focal_mm, "[mm] Focal length");
        put(h, "APTDIA", &self.aperture_mm, "[mm] Aperture diameter");
        put(h, "FOCRATIO", &self.f_number, "Focal ratio");
        put(h, "XPIXSZ", &self.pixel_um, "[um] Pixel X axis size");
        put(h, "YPIXSZ", &self.pixel_um, "[um] Pixel Y axis size");
        put(h, "XBINNING", &self.binning, "X axis binning factor");
        put(h, "YBINNING", &self.binning, "Y axis binning factor");
        put(h, "INSTRUME", &self.instrument, "Imaging instrument name");
        put(h, "TELESCOP", &self.telescope, "Name of telescope");
        if let Some(ra) = self.ra_deg {
            h.set("RA", ra, Some("[deg] RA of telescope"));
            h.set("OBJCTRA", format_ra_hms(ra), Some("[H M S] RA of imaged object"));
        }
        if let Some(dec) = self.dec_deg {
            h.set("DEC", dec, Some("[deg] Declination of telescope"));
            h.set("OBJCTDEC", format_dec_dms(dec), Some("[D M S] Declination of imaged object"));
        }
        put(h, "SITELAT", &self.site_lat, "[deg] Observation site latitude");
        put(h, "SITELONG", &self.site_lon, "[deg] Observation site longitude");
        put(h, "SITEELEV", &self.site_elev_m, "[m] Observation site elevation");
        put(h, "STACKCNT", &self.stack_count, "Number of stacked frames");
        put(h, "LIVETIME", &self.live_time_s, "[s] Total integration time");
        put(h, "BLKLEVEL", &self.black_level_adu, "[ADU] Camera raw black level");
        put(h, "SATLEVEL", &self.white_level_adu, "[ADU] Camera raw saturation level");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imagetyp_variants() {
        assert_eq!(FrameKind::parse("Light Frame"), Some(FrameKind::Light));
        assert_eq!(FrameKind::parse("DARKFLAT"), Some(FrameKind::DarkFlat));
        assert_eq!(FrameKind::parse("Flat Dark"), Some(FrameKind::DarkFlat));
        assert_eq!(FrameKind::parse("Flat Field"), Some(FrameKind::Flat));
        assert_eq!(FrameKind::parse("Offset"), Some(FrameKind::Bias));
        assert_eq!(FrameKind::parse("Bias Frame"), Some(FrameKind::Bias));
        assert_eq!(FrameKind::parse("dark"), Some(FrameKind::Dark));
        assert_eq!(FrameKind::parse("tricolor"), None);
    }

    #[test]
    fn round_trip_through_header() {
        let meta = FrameMeta {
            object: Some("M42".into()),
            kind: Some(FrameKind::Light),
            date_obs: Some("2026-12-08T03:12:45.123".into()),
            exposure_s: Some(180.0),
            iso: Some(800),
            cfa: Some(CfaPattern::Rggb),
            focal_mm: Some(250.0),
            aperture_mm: Some(51.0),
            f_number: Some(4.9),
            pixel_um: Some(3.89),
            instrument: Some("Nikon D5600".into()),
            ra_deg: Some(83.822_083),
            dec_deg: Some(-5.391_111),
            site_lat: Some(30.33),
            site_lon: Some(-81.66),
            black_level_adu: Some(600.0),
            ..Default::default()
        };
        let mut h = Header::new();
        meta.write_to(&mut h);
        assert_eq!(FrameMeta::from_header(&h), meta);
    }

    #[test]
    fn reads_aliases_and_sexagesimal_only_coordinates() {
        let mut h = Header::new();
        h.set("EXPOSURE", 60i64, None);
        h.set("ISO", 1600i64, None);
        h.set("FRAME", "Dark", None);
        h.set("OBJCTRA", "05 35 17.3", None);
        h.set("OBJCTDEC", "-05 23 28", None);
        let m = FrameMeta::from_header(&h);
        assert_eq!(m.exposure_s, Some(60.0));
        assert_eq!(m.iso, Some(1600));
        assert_eq!(m.kind, Some(FrameKind::Dark));
        assert!((m.ra_deg.unwrap() - 83.822_083).abs() < 1e-5);
        assert!((m.dec_deg.unwrap() + 5.391_111).abs() < 1e-5);
    }

    #[test]
    fn ra_given_as_string_number_is_degrees() {
        let mut h = Header::new();
        h.set("RA", "83.82", None);
        h.set("DEC", "-05 23 28", None);
        let m = FrameMeta::from_header(&h);
        assert_eq!(m.ra_deg, Some(83.82));
        assert!((m.dec_deg.unwrap() + 5.391_111).abs() < 1e-5);
    }
}
