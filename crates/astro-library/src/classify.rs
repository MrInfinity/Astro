//! Classification helpers: frame kind from names, slugs, camera ids and observing nights.

use std::path::Path;
use std::time::SystemTime;

use astro_core::{FrameKind, Header};
use jiff::SignedDuration;
use jiff::civil::{Date, DateTime};

/// Lower-case ASCII slug: letters and digits kept, every other run of characters becomes one
/// `-`. Returns `fallback` when nothing is left.
pub fn slugify(s: &str, fallback: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() { fallback.to_owned() } else { out }
}

/// Frame kind named by one path component (folder or file stem), matched on whole words so
/// that `darkroom` or `flatten` do not count. Recognized words (case-insensitive):
/// `light(s)`, `dark(s)`, `flat(s)`, `bias(es)`, `offset(s)`, and dark flats as `darkflat(s)`,
/// `flatdark(s)`, or the two words adjacent (`dark_flats`, `Flat Darks`).
fn kind_of_component(component: &str) -> Option<FrameKind> {
    let lower = component.to_ascii_lowercase();
    let words: Vec<&str> = lower.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty()).collect();
    let is = |w: &str, names: &[&str]| names.contains(&w);
    const DARK: &[&str] = &["dark", "darks"];
    const FLAT: &[&str] = &["flat", "flats"];
    for (i, w) in words.iter().enumerate() {
        let next = words.get(i + 1).copied().unwrap_or_default();
        if is(w, &["darkflat", "darkflats", "flatdark", "flatdarks"])
            || (is(w, DARK) && is(next, FLAT))
            || (is(w, FLAT) && is(next, DARK))
        {
            return Some(FrameKind::DarkFlat);
        }
    }
    words.iter().find_map(|w| match *w {
        "light" | "lights" => Some(FrameKind::Light),
        "dark" | "darks" => Some(FrameKind::Dark),
        "flat" | "flats" => Some(FrameKind::Flat),
        "bias" | "biases" | "offset" | "offsets" => Some(FrameKind::Bias),
        _ => None,
    })
}

/// Frame kind from the file name and its folders, innermost first.
pub fn kind_from_path(path: &Path) -> Option<FrameKind> {
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned());
    let folders = path.parent().into_iter().flat_map(|p| p.iter().rev()).map(|s| s.to_string_lossy().into_owned());
    stem.into_iter().chain(folders).find_map(|c| kind_of_component(&c))
}

/// Camera id: slug of `INSTRUME`/`CAMERA`, else of `CAMMAKE` + `CAMMODEL`, else
/// `unknown-camera`. A model name that already starts with the make is not doubled.
pub fn camera_id(instrument: Option<&str>, header: &Header) -> String {
    if let Some(name) = instrument.filter(|s| !s.trim().is_empty()) {
        return slugify(name, "unknown-camera");
    }
    let make = header.get_str("CAMMAKE").unwrap_or_default().trim();
    let model = header.get_str("CAMMODEL").unwrap_or_default().trim();
    let name = if model.to_ascii_lowercase().starts_with(&make.to_ascii_lowercase()) {
        model.to_owned()
    } else {
        format!("{make} {model}")
    };
    slugify(&name, "unknown-camera")
}

/// Parse an ISO-8601 date-time without zone (a trailing `Z` is accepted), or a bare date.
pub fn parse_datetime(s: &str) -> Option<DateTime> {
    let s = s.trim().trim_end_matches(['Z', 'z']);
    s.parse::<DateTime>().ok().or_else(|| s.parse::<Date>().ok().map(|d| d.to_datetime(jiff::civil::Time::midnight())))
}

/// The night an exposure belongs to: the calendar date twelve hours before its local time,
/// so everything from noon to the next noon is one night.
fn night_of(local: DateTime) -> Option<String> {
    local.checked_sub(SignedDuration::from_secs(12 * 3600)).ok().map(|d| d.date().to_string())
}

/// Observing night (`YYYY-MM-DD`) of a frame, from the best available clock:
/// 1. camera local time (`DATE-LOC`);
/// 2. UTC (`DATE-OBS`), shifted to local mean solar time when the site longitude is known;
/// 3. the file modification time in this computer's time zone.
pub fn night(local: Option<&str>, utc: Option<&str>, site_lon_deg: Option<f64>, mtime: Option<SystemTime>) -> String {
    if let Some(n) = local.and_then(parse_datetime).and_then(night_of) {
        return n;
    }
    if let Some(dt) = utc.and_then(parse_datetime) {
        let shift = site_lon_deg.filter(|l| l.is_finite() && l.abs() <= 180.0).map_or(0.0, |lon| lon / 15.0);
        let solar = dt.checked_add(SignedDuration::from_secs_f64(shift * 3600.0)).unwrap_or(dt);
        if let Some(n) = night_of(solar) {
            return n;
        }
    }
    mtime
        .and_then(|t| jiff::ZonedDateTime::try_from(t).ok())
        .and_then(|z| night_of(z.datetime()))
        .unwrap_or_else(|| "undated".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs() {
        assert_eq!(slugify("Nikon D5600", "x"), "nikon-d5600");
        assert_eq!(slugify("  M 42 / Orion Nebula ", "x"), "m-42-orion-nebula");
        assert_eq!(slugify("NGC7000", "x"), "ngc7000");
        assert_eq!(slugify("***", "unknown"), "unknown");
        assert_eq!(slugify("Ωmega", "x"), "mega");
    }

    #[test]
    fn kinds_from_names() {
        let k = |p: &str| kind_from_path(Path::new(p));
        assert_eq!(k("raw/2026-12-08/Lights/DSC_0001.NEF"), Some(FrameKind::Light));
        assert_eq!(k("raw/DARKS/DSC_0001.NEF"), Some(FrameKind::Dark));
        assert_eq!(k("raw/flats/DSC_0001.NEF"), Some(FrameKind::Flat));
        assert_eq!(k("raw/Offset/DSC_0001.NEF"), Some(FrameKind::Bias));
        assert_eq!(k("raw/bias/x.fits"), Some(FrameKind::Bias));
        assert_eq!(k("raw/DarkFlats/x.fits"), Some(FrameKind::DarkFlat));
        assert_eq!(k("raw/flat_darks/x.fits"), Some(FrameKind::DarkFlat));
        assert_eq!(k("raw/Dark Flat/x.fits"), Some(FrameKind::DarkFlat));
        // Innermost component wins.
        assert_eq!(k("darks/session/Light_M42_0001.fits"), Some(FrameKind::Light));
        assert_eq!(k("lights/flats/a.fits"), Some(FrameKind::Flat));
        // Whole words only.
        assert_eq!(k("darkroom/flattened/DSC_0001.NEF"), None);
        assert_eq!(k("DSC_0001.NEF"), None);
    }

    #[test]
    fn camera_ids() {
        let mut h = Header::new();
        assert_eq!(camera_id(Some("Nikon D5600"), &h), "nikon-d5600");
        assert_eq!(camera_id(None, &h), "unknown-camera");
        h.set("CAMMAKE", "Canon", None);
        h.set("CAMMODEL", "Canon EOS 6D", None);
        assert_eq!(camera_id(None, &h), "canon-eos-6d");
        h.set("CAMMODEL", "D5600", None);
        assert_eq!(camera_id(Some(" "), &h), "canon-d5600");
    }

    #[test]
    fn nights() {
        // Camera local time after midnight belongs to the previous evening.
        assert_eq!(night(Some("2026-12-09T02:30:00"), None, None, None), "2026-12-08");
        assert_eq!(night(Some("2026-12-08T21:00:00"), Some("2026-12-09T02:00:00"), None, None), "2026-12-08");
        // UTC without longitude: minus 12 h.
        assert_eq!(night(None, Some("2026-12-09T03:12:45.123"), None, None), "2026-12-08");
        assert_eq!(night(None, Some("2026-12-09T13:00:00Z"), None, None), "2026-12-09");
        // UTC 10:00 is 19:00 local solar time at 135° E: the evening of the 9th.
        assert_eq!(night(None, Some("2026-12-09T10:00:00"), Some(135.0), None), "2026-12-09");
        assert_eq!(night(None, Some("2026-12-09T10:00:00"), None, None), "2026-12-08");
        assert_eq!(night(None, Some("garbage"), None, None), "undated");
        let t = SystemTime::now();
        assert_eq!(night(None, None, None, Some(t)).len(), 10);
    }
}
