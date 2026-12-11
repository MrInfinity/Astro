//! Frame files: names, FITS headers and JSON sidecars.
//!
//! Frames are saved as `<out>/<kind>s/<seq>_<kind>_<exposure>s_ISO<iso>_<utc>.fits` (16-bit
//! FITS, the camera's native depth fits losslessly) with a `<same stem>.json` sidecar holding
//! the [`FrameRecord`]. Files are written atomically by `astro_io::write`.

use std::path::{Path, PathBuf};

use astro_core::{FrameKind, FrameMeta, Header};
use jiff::Timestamp;

use crate::events::FrameRecord;
use crate::guiding::GuideSummary;
use crate::sequence::kind_name;

/// Keep letters, digits, `-` and `_`; replace everything else with `_`.
pub fn sanitize(name: &str) -> String {
    let s: String =
        name.trim().chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
    if s.is_empty() { "sequence".into() } else { s }
}

/// Shortest decimal form of a number (`60`, `0.5`, `0.00025`).
pub fn format_number(v: f64) -> String {
    format!("{v}")
}

/// Folder for a frame kind (`lights`, `darks`, `bias`, `flats`, `darkflats`).
pub fn kind_folder(kind: FrameKind) -> &'static str {
    match kind {
        FrameKind::Light => "lights",
        FrameKind::Dark => "darks",
        FrameKind::Flat => "flats",
        FrameKind::Bias => "bias",
        FrameKind::DarkFlat => "darkflats",
    }
}

/// File name (without folder) following the design's pattern. Gain is used when there is no ISO.
pub fn frame_file_name(
    sequence: &str,
    kind: FrameKind,
    exposure_s: f64,
    iso: Option<u32>,
    gain: Option<f64>,
    utc: Timestamp,
) -> String {
    let mut name = format!("{}_{}_{}s", sanitize(sequence), kind_name(kind), format_number(exposure_s));
    match (iso, gain) {
        (Some(iso), _) => name.push_str(&format!("_ISO{iso}")),
        (None, Some(g)) => name.push_str(&format!("_G{}", format_number(g))),
        (None, None) => {}
    }
    name.push_str(&format!("_{}.fits", utc.strftime("%Y%m%dT%H%M%S%.3fZ")));
    name
}

/// `<out>/<kind folder>/<name>`, adding `_1`, `_2`, … if a file of that name exists.
pub fn unique_frame_path(out: &Path, kind: FrameKind, file_name: &str) -> PathBuf {
    let dir = out.join(kind_folder(kind));
    let first = dir.join(file_name);
    if !first.exists() {
        return first;
    }
    let stem = file_name.trim_end_matches(".fits");
    (1..).map(|i| dir.join(format!("{stem}_{i}.fits"))).find(|p| !p.exists()).expect("an unused name exists")
}

/// Sidecar path for a frame (`x.fits` → `x.json`).
pub fn sidecar_path(frame: &Path) -> PathBuf {
    frame.with_extension("json")
}

/// Context for a frame's header.
pub struct HeaderInfo<'a> {
    pub sequence: &'a str,
    pub block: usize,
    pub index: u32,
    pub target: Option<&'a str>,
    pub ra_dec: Option<(f64, f64)>,
    pub guide: Option<&'a GuideSummary>,
}

/// FITS header: camera metadata, target, guiding RMS and sequence bookkeeping.
pub fn build_header(meta: &FrameMeta, info: &HeaderInfo<'_>) -> Header {
    let mut meta = meta.clone();
    if let Some(t) = info.target {
        meta.object = Some(t.to_owned());
    }
    if let Some((ra, dec)) = info.ra_dec {
        meta.ra_deg = Some(ra);
        meta.dec_deg = Some(dec);
    }
    let mut h = Header::new();
    meta.write_to(&mut h);
    if let Some(g) = info.guide {
        if let Some(v) = g.rms_arcsec {
            h.set("GUIDERMS", round3(v), Some("[arcsec] Total guiding RMS during exposure"));
        }
        if let Some(v) = g.ra_arcsec {
            h.set("GUIDRA", round3(v), Some("[arcsec] RA guiding RMS during exposure"));
        }
        if let Some(v) = g.dec_arcsec {
            h.set("GUIDDEC", round3(v), Some("[arcsec] Dec guiding RMS during exposure"));
        }
        h.set("GUIDRMSP", round3(g.rms_px), Some("[px] Total guiding RMS (guide camera pixels)"));
        h.set("GUIDSTPS", g.steps as i64, Some("Guide steps during exposure"));
        if g.star_lost {
            h.set("GUIDLOST", true, Some("Guide star lost during exposure"));
        }
    }
    h.set("SEQNAME", info.sequence, Some("astro-app sequence"));
    h.set("SEQBLOCK", info.block as i64, Some("Sequence block index"));
    h.set("SEQFRAME", i64::from(info.index), Some("Frame number within block"));
    h.set("SWCREATE", concat!("astro-app astro-capture ", env!("CARGO_PKG_VERSION")), Some("Capture software"));
    h
}

fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

/// Write the sidecar JSON (atomically: temp file + rename).
pub fn write_sidecar(record: &FrameRecord) -> std::io::Result<()> {
    let json = serde_json::to_vec_pretty(record).map_err(std::io::Error::other)?;
    let tmp = record.sidecar.with_extension("json.partial");
    std::fs::write(&tmp, json)?;
    std::fs::rename(&tmp, &record.sidecar)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_follow_the_pattern() {
        let t: Timestamp = "2026-12-20T03:04:05.678Z".parse().unwrap();
        assert_eq!(
            frame_file_name("M42 test/1", FrameKind::Light, 180.0, Some(800), None, t),
            "M42_test_1_light_180s_ISO800_20261220T030405.678Z.fits"
        );
        assert_eq!(
            frame_file_name("s", FrameKind::Bias, 0.00025, None, Some(120.0), t),
            "s_bias_0.00025s_G120_20261220T030405.678Z.fits"
        );
        assert_eq!(kind_folder(FrameKind::DarkFlat), "darkflats");
        assert_eq!(sidecar_path(Path::new("a/b.fits")), Path::new("a/b.json"));
    }

    #[test]
    fn unique_paths_do_not_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let p = unique_frame_path(dir.path(), FrameKind::Dark, "x.fits");
        assert_eq!(p, dir.path().join("darks").join("x.fits"));
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, b"").unwrap();
        assert_eq!(unique_frame_path(dir.path(), FrameKind::Dark, "x.fits"), dir.path().join("darks").join("x_1.fits"));
    }

    #[test]
    fn header_carries_guiding_and_target() {
        let meta = FrameMeta { exposure_s: Some(60.0), iso: Some(800), ..Default::default() };
        let guide = GuideSummary {
            rms_arcsec: Some(1.23456),
            ra_arcsec: Some(0.9),
            dec_arcsec: Some(0.8),
            rms_px: 0.3,
            steps: 30,
            star_lost: false,
        };
        let info = HeaderInfo {
            sequence: "s",
            block: 1,
            index: 3,
            target: Some("M42"),
            ra_dec: Some((83.8, -5.4)),
            guide: Some(&guide),
        };
        let h = build_header(&meta, &info);
        assert_eq!(h.get_f64("GUIDERMS"), Some(1.235));
        assert_eq!(h.get_f64("GUIDRA"), Some(0.9));
        assert_eq!(h.get_str("OBJECT"), Some("M42"));
        assert_eq!(h.get_f64("RA"), Some(83.8));
        assert_eq!(h.get_i64("SEQFRAME"), Some(3));
        assert!(!h.contains("GUIDLOST"));
    }
}
