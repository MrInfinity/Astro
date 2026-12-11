//! EXIF and XMP metadata for JPEG exports, written as APP1 segments by hand.
//!
//! - **EXIF** (`APP1 "Exif\0\0"` + little-endian TIFF): IFD0 `ImageDescription`, `Model`
//!   (camera), `Software`, `Artist`, `Copyright`, and an Exif sub-IFD with `ExifVersion`,
//!   `ExposureTime` (sub-exposure), `FNumber`, `ISOSpeedRatings`, `DateTimeOriginal`,
//!   `FocalLength` and `LensModel` (telescope).
//! - **XMP** (`APP1 "http://ns.adobe.com/xap/1.0/\0"`): `dc:title`, `dc:description`,
//!   `dc:creator`, `dc:rights`, `xmp:CreateDate`, `xmp:CreatorTool`, and astro fields in the
//!   [`ASTRO_XMP_NS`] namespace (`astro:Target`, `astro:RA`, `astro:Dec`,
//!   `astro:IntegrationSeconds`, `astro:Frames`, `astro:SubExposureSeconds`, `astro:Camera`,
//!   `astro:Telescope`, `astro:Mount`, `astro:Filter`, `astro:Guiding`, `astro:Site`).
//!
//! The parsers here ([`read_jpeg_metadata`], [`parse_exif`], [`parse_xmp`]) read back what the
//! writers produce; they are not general-purpose EXIF/XMP readers.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::card::Gear;
use crate::{PublishError, Result};

/// XML namespace of the `astro:` XMP properties.
pub const ASTRO_XMP_NS: &str = "https://astro-app.dev/ns/xmp/1.0/";

const EXIF_HEADER: &[u8] = b"Exif\0\0";
const XMP_HEADER: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
/// Largest APP segment payload (the 16-bit length includes its own two bytes).
const MAX_SEGMENT_PAYLOAD: usize = 65533;

/// Descriptive metadata embedded into exported JPEGs.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ImageMetadata {
    /// Title (`dc:title`).
    pub title: String,
    /// Free-text description (`ImageDescription`, `dc:description`).
    pub description: Option<String>,
    /// Author (`Artist`, `dc:creator`).
    pub artist: Option<String>,
    /// Copyright notice (`Copyright`, `dc:rights`).
    pub copyright: Option<String>,
    /// Start of acquisition, ISO 8601 (`2025-12-01T21:30:00`, a trailing zone is ignored in EXIF).
    pub date_time_original: Option<String>,
    /// Sub-exposure length, seconds (`ExposureTime`).
    pub exposure_time_s: Option<f64>,
    /// ISO speed (`ISOSpeedRatings`).
    pub iso: Option<u32>,
    /// Focal length, mm.
    pub focal_length_mm: Option<f64>,
    /// Focal ratio (`FNumber`).
    pub f_number: Option<f64>,
    /// Main target name.
    pub target: Option<String>,
    /// Target / image centre right ascension, degrees (J2000).
    pub ra_deg: Option<f64>,
    /// Target / image centre declination, degrees (J2000).
    pub dec_deg: Option<f64>,
    /// Total integration time, seconds.
    pub total_integration_s: Option<f64>,
    /// Number of integrated light frames.
    pub frames: Option<u32>,
    /// Equipment.
    pub gear: Gear,
    /// Observing site.
    pub site: Option<String>,
    /// Software name and version (`Software`, `xmp:CreatorTool`).
    pub software: Option<String>,
}

// ---------------------------------------------------------------------------------------------
// EXIF writer
// ---------------------------------------------------------------------------------------------

const ASCII: u16 = 2;
const SHORT: u16 = 3;
const LONG: u16 = 4;
const RATIONAL: u16 = 5;
const UNDEFINED: u16 = 7;

/// EXIF tags written by this module.
pub mod tags {
    /// IFD0 `ImageDescription`.
    pub const IMAGE_DESCRIPTION: u16 = 0x010E;
    /// IFD0 `Model`.
    pub const MODEL: u16 = 0x0110;
    /// IFD0 `Software`.
    pub const SOFTWARE: u16 = 0x0131;
    /// IFD0 `Artist`.
    pub const ARTIST: u16 = 0x013B;
    /// IFD0 `Copyright`.
    pub const COPYRIGHT: u16 = 0x8298;
    /// IFD0 pointer to the Exif sub-IFD.
    pub const EXIF_IFD: u16 = 0x8769;
    /// Exif `ExposureTime`.
    pub const EXPOSURE_TIME: u16 = 0x829A;
    /// Exif `FNumber`.
    pub const F_NUMBER: u16 = 0x829D;
    /// Exif `ISOSpeedRatings`.
    pub const ISO: u16 = 0x8827;
    /// Exif `ExifVersion`.
    pub const EXIF_VERSION: u16 = 0x9000;
    /// Exif `DateTimeOriginal`.
    pub const DATE_TIME_ORIGINAL: u16 = 0x9003;
    /// Exif `FocalLength`.
    pub const FOCAL_LENGTH: u16 = 0x920A;
    /// Exif `LensModel`.
    pub const LENS_MODEL: u16 = 0xA434;
}

struct Entry {
    tag: u16,
    typ: u16,
    count: u32,
    data: Vec<u8>,
}

impl Entry {
    fn ascii(tag: u16, s: &str) -> Self {
        let mut data: Vec<u8> = s.bytes().filter(|&b| b != 0).collect();
        data.push(0);
        Self { tag, typ: ASCII, count: data.len() as u32, data }
    }
    fn short(tag: u16, v: u16) -> Self {
        Self { tag, typ: SHORT, count: 1, data: v.to_le_bytes().to_vec() }
    }
    fn long(tag: u16, v: u32) -> Self {
        Self { tag, typ: LONG, count: 1, data: v.to_le_bytes().to_vec() }
    }
    fn rational(tag: u16, (n, d): (u32, u32)) -> Self {
        let mut data = n.to_le_bytes().to_vec();
        data.extend_from_slice(&d.to_le_bytes());
        Self { tag, typ: RATIONAL, count: 1, data }
    }
    fn undefined(tag: u16, bytes: &[u8]) -> Self {
        Self { tag, typ: UNDEFINED, count: bytes.len() as u32, data: bytes.to_vec() }
    }
}

fn ifd_size(entries: &[Entry]) -> usize {
    2 + 12 * entries.len()
        + 4
        + entries.iter().filter(|e| e.data.len() > 4).map(|e| e.data.len().div_ceil(2) * 2).sum::<usize>()
}

/// Append an IFD at the current end of `out` (offsets are relative to the TIFF header at 0).
fn write_ifd(out: &mut Vec<u8>, entries: &mut [Entry], next: u32) {
    entries.sort_by_key(|e| e.tag);
    let start = out.len();
    let mut data_off = start + 2 + 12 * entries.len() + 4;
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    let mut blobs = Vec::new();
    for e in entries.iter() {
        out.extend_from_slice(&e.tag.to_le_bytes());
        out.extend_from_slice(&e.typ.to_le_bytes());
        out.extend_from_slice(&e.count.to_le_bytes());
        if e.data.len() <= 4 {
            let mut v = e.data.clone();
            v.resize(4, 0);
            out.extend_from_slice(&v);
        } else {
            out.extend_from_slice(&(data_off as u32).to_le_bytes());
            let mut v = e.data.clone();
            if v.len() % 2 == 1 {
                v.push(0);
            }
            data_off += v.len();
            blobs.extend_from_slice(&v);
        }
    }
    out.extend_from_slice(&next.to_le_bytes());
    out.extend_from_slice(&blobs);
}

/// Exposure-style rational: `1/n` below one second, tenths above.
fn exposure_rational(t: f64) -> (u32, u32) {
    if t <= 0.0 || !t.is_finite() {
        (0, 1)
    } else if t < 1.0 {
        (1, (1.0 / t).round().clamp(1.0, u32::MAX as f64) as u32)
    } else {
        ((t * 10.0).round().min(u32::MAX as f64) as u32, 10)
    }
}

fn decimal_rational(v: f64, den: u32) -> (u32, u32) {
    if v <= 0.0 || !v.is_finite() { (0, 1) } else { ((v * den as f64).round().min(u32::MAX as f64) as u32, den) }
}

/// `2025-12-01T21:30:05Z` → `2025:12:01 21:30:05`, or `None` when not ISO-like.
pub fn exif_datetime(iso: &str) -> Option<String> {
    let b = iso.as_bytes();
    if b.len() < 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let digits =
        |r: std::ops::Range<usize>| b.get(r.clone()).filter(|s| s.iter().all(u8::is_ascii_digit)).map(|_| &iso[r]);
    let (y, mo, d) = (digits(0..4)?, digits(5..7)?, digits(8..10)?);
    let (h, mi, s) = if b.len() >= 19 && matches!(b[10], b'T' | b' ') {
        (digits(11..13)?, digits(14..16)?, digits(17..19)?)
    } else if b.len() >= 16 && matches!(b[10], b'T' | b' ') {
        (digits(11..13)?, digits(14..16)?, "00")
    } else {
        ("00", "00", "00")
    };
    Some(format!("{y}:{mo}:{d} {h}:{mi}:{s}"))
}

/// Build the EXIF APP1 payload (starting with `Exif\0\0`).
pub fn build_exif(meta: &ImageMetadata) -> Vec<u8> {
    let mut ifd0 = Vec::new();
    let description = meta.description.as_deref().filter(|s| !s.is_empty()).unwrap_or(&meta.title);
    if !description.is_empty() {
        ifd0.push(Entry::ascii(tags::IMAGE_DESCRIPTION, &truncate(description, 16_000)));
    }
    if let Some(m) = &meta.gear.camera {
        ifd0.push(Entry::ascii(tags::MODEL, m));
    }
    if let Some(s) = &meta.software {
        ifd0.push(Entry::ascii(tags::SOFTWARE, s));
    }
    if let Some(a) = &meta.artist {
        ifd0.push(Entry::ascii(tags::ARTIST, a));
    }
    if let Some(c) = &meta.copyright {
        ifd0.push(Entry::ascii(tags::COPYRIGHT, c));
    }
    let mut exif = vec![Entry::undefined(tags::EXIF_VERSION, b"0232")];
    if let Some(t) = meta.exposure_time_s {
        exif.push(Entry::rational(tags::EXPOSURE_TIME, exposure_rational(t)));
    }
    if let Some(f) = meta.f_number {
        exif.push(Entry::rational(tags::F_NUMBER, decimal_rational(f, 10)));
    }
    if let Some(iso) = meta.iso {
        exif.push(Entry::short(tags::ISO, iso.min(65535) as u16));
    }
    if let Some(dt) = meta.date_time_original.as_deref().and_then(exif_datetime) {
        exif.push(Entry::ascii(tags::DATE_TIME_ORIGINAL, &dt));
    }
    if let Some(fl) = meta.focal_length_mm {
        exif.push(Entry::rational(tags::FOCAL_LENGTH, decimal_rational(fl, 10)));
    }
    if let Some(t) = &meta.gear.telescope {
        exif.push(Entry::ascii(tags::LENS_MODEL, t));
    }
    // IFD0 gets the Exif pointer; its size is known before writing.
    ifd0.push(Entry::long(tags::EXIF_IFD, 0));
    let exif_offset = 8 + ifd_size(&ifd0);
    if let Some(e) = ifd0.iter_mut().find(|e| e.tag == tags::EXIF_IFD) {
        e.data = (exif_offset as u32).to_le_bytes().to_vec();
    }
    let mut tiff = b"II\x2A\x00\x08\x00\x00\x00".to_vec();
    write_ifd(&mut tiff, &mut ifd0, 0);
    debug_assert_eq!(tiff.len(), exif_offset);
    write_ifd(&mut tiff, &mut exif, 0);
    let mut payload = EXIF_HEADER.to_vec();
    payload.extend_from_slice(&tiff);
    payload
}

fn truncate(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

// ---------------------------------------------------------------------------------------------
// EXIF reader
// ---------------------------------------------------------------------------------------------

/// A decoded EXIF value.
#[derive(Clone, Debug, PartialEq)]
pub enum ExifValue {
    /// NUL-terminated text (decoded lossily as UTF-8).
    Ascii(String),
    /// 16-bit integers.
    Short(Vec<u16>),
    /// 32-bit integers.
    Long(Vec<u32>),
    /// Unsigned rationals `(numerator, denominator)`.
    Rational(Vec<(u32, u32)>),
    /// Raw bytes (and any type not decoded above).
    Undefined(Vec<u8>),
}

impl ExifValue {
    /// The text of an ASCII value.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Ascii(s) => Some(s),
            _ => None,
        }
    }

    /// The first rational as a float.
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Rational(v) => v.first().filter(|r| r.1 != 0).map(|&(n, d)| n as f64 / d as f64),
            Self::Short(v) => v.first().map(|&x| x as f64),
            Self::Long(v) => v.first().map(|&x| x as f64),
            _ => None,
        }
    }
}

/// Tags from IFD0 and the Exif sub-IFD, by tag number.
pub type ExifData = BTreeMap<u16, ExifValue>;

struct Tiff<'a> {
    b: &'a [u8],
    le: bool,
}

impl Tiff<'_> {
    fn u16(&self, at: usize) -> Option<u16> {
        let s = self.b.get(at..at + 2)?;
        Some(if self.le { u16::from_le_bytes([s[0], s[1]]) } else { u16::from_be_bytes([s[0], s[1]]) })
    }
    fn u32(&self, at: usize) -> Option<u32> {
        let s: [u8; 4] = self.b.get(at..at + 4)?.try_into().ok()?;
        Some(if self.le { u32::from_le_bytes(s) } else { u32::from_be_bytes(s) })
    }

    fn read_ifd(&self, off: usize, out: &mut ExifData) -> Option<Option<usize>> {
        let n = self.u16(off)? as usize;
        let mut exif_ptr = None;
        for i in 0..n {
            let e = off + 2 + 12 * i;
            let (tag, typ, count) = (self.u16(e)?, self.u16(e + 2)?, self.u32(e + 4)? as usize);
            let unit: usize = match typ {
                1 | 2 | 7 => 1,
                3 => 2,
                4 => 4,
                5 => 8,
                _ => 1,
            };
            let len = unit.checked_mul(count)?;
            let at = if len <= 4 { e + 8 } else { self.u32(e + 8)? as usize };
            let Some(raw) = self.b.get(at..at + len) else { continue };
            let value = match typ {
                ASCII => {
                    ExifValue::Ascii(String::from_utf8_lossy(raw.split(|&b| b == 0).next().unwrap_or(&[])).into_owned())
                }
                SHORT => ExifValue::Short((0..count).filter_map(|k| self.u16(at + 2 * k)).collect()),
                LONG => ExifValue::Long((0..count).filter_map(|k| self.u32(at + 4 * k)).collect()),
                RATIONAL => ExifValue::Rational(
                    (0..count).filter_map(|k| Some((self.u32(at + 8 * k)?, self.u32(at + 8 * k + 4)?))).collect(),
                ),
                _ => ExifValue::Undefined(raw.to_vec()),
            };
            if tag == tags::EXIF_IFD {
                exif_ptr = value.as_f64().map(|v| v as usize);
            }
            out.insert(tag, value);
        }
        Some(exif_ptr)
    }
}

/// Parse an EXIF APP1 payload (`Exif\0\0` + TIFF).
pub fn parse_exif(payload: &[u8]) -> Result<ExifData> {
    let bad = || PublishError::Invalid("malformed EXIF segment".into());
    let tiff = payload.strip_prefix(EXIF_HEADER).ok_or_else(bad)?;
    let le = match tiff.get(..2) {
        Some(b"II") => true,
        Some(b"MM") => false,
        _ => return Err(bad()),
    };
    let t = Tiff { b: tiff, le };
    if t.u16(2) != Some(42) {
        return Err(bad());
    }
    let mut out = ExifData::new();
    let ifd0 = t.u32(4).ok_or_else(bad)? as usize;
    let exif = t.read_ifd(ifd0, &mut out).ok_or_else(bad)?;
    if let Some(p) = exif {
        t.read_ifd(p, &mut out).ok_or_else(bad)?;
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// XMP
// ---------------------------------------------------------------------------------------------

/// Escape text for XML content and attributes.
pub fn xml_escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&apos;"),
            c if (c as u32) < 0x20 && !matches!(c, '\n' | '\t' | '\r') => {}
            c => o.push(c),
        }
    }
    o
}

fn xml_unescape(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

/// Shortest decimal for a float (no trailing zeros).
pub(crate) fn fmt_num(v: f64, max_decimals: usize) -> String {
    let s = format!("{v:.max_decimals$}");
    if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_string() } else { s }
}

/// Build the XMP packet (XML text, without the APP1 namespace header).
pub fn build_xmp(meta: &ImageMetadata) -> String {
    let mut p = String::new();
    p.push_str("<?xpacket begin=\"\u{feff}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n");
    p.push_str(
        "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\n<rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n",
    );
    p.push_str(&format!(
        "<rdf:Description rdf:about=\"\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\" xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\" xmlns:astro=\"{ASTRO_XMP_NS}\">\n"
    ));
    let alt = |p: &mut String, tag: &str, v: &str| {
        p.push_str(&format!(
            " <{tag}><rdf:Alt><rdf:li xml:lang=\"x-default\">{}</rdf:li></rdf:Alt></{tag}>\n",
            xml_escape(v)
        ));
    };
    if !meta.title.is_empty() {
        alt(&mut p, "dc:title", &meta.title);
    }
    if let Some(d) = &meta.description {
        alt(&mut p, "dc:description", d);
    }
    if let Some(a) = &meta.artist {
        p.push_str(&format!(" <dc:creator><rdf:Seq><rdf:li>{}</rdf:li></rdf:Seq></dc:creator>\n", xml_escape(a)));
    }
    if let Some(c) = &meta.copyright {
        alt(&mut p, "dc:rights", c);
    }
    let simple = |p: &mut String, tag: &str, v: &str| p.push_str(&format!(" <{tag}>{}</{tag}>\n", xml_escape(v)));
    if let Some(d) = &meta.date_time_original {
        simple(&mut p, "xmp:CreateDate", d);
    }
    if let Some(s) = &meta.software {
        simple(&mut p, "xmp:CreatorTool", s);
    }
    if let Some(t) = &meta.target {
        simple(&mut p, "astro:Target", t);
    }
    if let Some(v) = meta.ra_deg {
        simple(&mut p, "astro:RA", &fmt_num(v, 6));
    }
    if let Some(v) = meta.dec_deg {
        simple(&mut p, "astro:Dec", &fmt_num(v, 6));
    }
    if let Some(v) = meta.total_integration_s {
        simple(&mut p, "astro:IntegrationSeconds", &fmt_num(v, 1));
    }
    if let Some(v) = meta.frames {
        simple(&mut p, "astro:Frames", &v.to_string());
    }
    if let Some(v) = meta.exposure_time_s {
        simple(&mut p, "astro:SubExposureSeconds", &fmt_num(v, 3));
    }
    let g = &meta.gear;
    for (tag, v) in [
        ("astro:Camera", &g.camera),
        ("astro:Telescope", &g.telescope),
        ("astro:Mount", &g.mount),
        ("astro:Filter", &g.filter),
        ("astro:Guiding", &g.guiding),
        ("astro:Site", &meta.site),
    ] {
        if let Some(v) = v {
            simple(&mut p, tag, v);
        }
    }
    p.push_str("</rdf:Description>\n</rdf:RDF>\n</x:xmpmeta>\n<?xpacket end=\"w\"?>");
    p
}

/// Extract the simple and first-item (`rdf:Alt`/`rdf:Seq`/`rdf:Bag`) properties of an XMP
/// packet as `prefix:Name → text`.
pub fn parse_xmp(packet: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut rest = packet;
    while let Some(i) = rest.find('<') {
        rest = &rest[i + 1..];
        let end = rest.find(['>', ' ', '/', '\n']).unwrap_or(rest.len());
        let name = &rest[..end];
        let skip = name.is_empty()
            || name.starts_with(['/', '?', '!'])
            || name.starts_with("rdf:")
            || name.starts_with("x:")
            || !name.contains(':');
        if skip {
            continue;
        }
        let Some(gt) = rest.find('>') else { break };
        if rest[..gt].ends_with('/') {
            continue;
        }
        let close = format!("</{name}>");
        let Some(cend) = rest.find(&close) else { continue };
        let inner = &rest[gt + 1..cend];
        let text = match inner.find("<rdf:li") {
            Some(li) => {
                let after = &inner[li..];
                let start = after.find('>').map(|k| k + 1).unwrap_or(0);
                let stop = after.find("</rdf:li>").unwrap_or(after.len());
                &after[start..stop.max(start)]
            }
            None => inner,
        };
        out.insert(name.to_string(), xml_unescape(text.trim()));
        rest = &rest[cend + close.len()..];
    }
    out
}

// ---------------------------------------------------------------------------------------------
// JPEG segments
// ---------------------------------------------------------------------------------------------

/// Wrap a payload as an APP1 marker segment.
pub fn app1_segment(payload: &[u8]) -> Result<Vec<u8>> {
    if payload.len() > MAX_SEGMENT_PAYLOAD {
        return Err(PublishError::Invalid(format!("APP1 payload of {} bytes exceeds 65533", payload.len())));
    }
    let mut s = vec![0xFF, 0xE1];
    s.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
    s.extend_from_slice(payload);
    Ok(s)
}

/// Insert marker segments after SOI and any leading APP0 (JFIF) segment.
pub fn insert_segments(jpeg: &[u8], segments: &[Vec<u8>]) -> Result<Vec<u8>> {
    if jpeg.get(..2) != Some(&[0xFF, 0xD8]) {
        return Err(PublishError::Invalid("not a JPEG stream".into()));
    }
    let mut at = 2;
    if jpeg.get(2..4) == Some(&[0xFF, 0xE0]) {
        let len = u16::from_be_bytes([jpeg[4], jpeg[5]]) as usize;
        at = 4 + len;
    }
    let extra: usize = segments.iter().map(Vec::len).sum();
    let mut out = Vec::with_capacity(jpeg.len() + extra);
    out.extend_from_slice(&jpeg[..at]);
    for s in segments {
        out.extend_from_slice(s);
    }
    out.extend_from_slice(&jpeg[at..]);
    Ok(out)
}

/// Add EXIF and XMP APP1 segments for `meta` to an encoded JPEG.
pub fn embed_metadata(jpeg: &[u8], meta: &ImageMetadata) -> Result<Vec<u8>> {
    let exif = app1_segment(&build_exif(meta))?;
    let mut xmp_payload = XMP_HEADER.to_vec();
    xmp_payload.extend_from_slice(build_xmp(meta).as_bytes());
    let xmp = app1_segment(&xmp_payload)?;
    insert_segments(jpeg, &[exif, xmp])
}

/// Payloads of all APPn segments before the first SOS, as `(marker, payload)`.
pub fn app_segments(jpeg: &[u8]) -> Vec<(u8, &[u8])> {
    let mut out = Vec::new();
    let mut i = 2;
    while i + 4 <= jpeg.len() && jpeg[i] == 0xFF {
        let marker = jpeg[i + 1];
        if marker == 0xDA || marker == 0xD9 {
            break;
        }
        let len = u16::from_be_bytes([jpeg[i + 2], jpeg[i + 3]]) as usize;
        let Some(payload) = jpeg.get(i + 4..i + 2 + len) else { break };
        if (0xE0..=0xEF).contains(&marker) {
            out.push((marker, payload));
        }
        i += 2 + len;
    }
    out
}

/// Read back the EXIF tags and XMP packet of a JPEG, if present.
pub fn read_jpeg_metadata(jpeg: &[u8]) -> Result<(Option<ExifData>, Option<String>)> {
    let mut exif = None;
    let mut xmp = None;
    for (marker, payload) in app_segments(jpeg) {
        if marker != 0xE1 {
            continue;
        }
        if payload.starts_with(EXIF_HEADER) {
            exif = Some(parse_exif(payload)?);
        } else if let Some(x) = payload.strip_prefix(XMP_HEADER) {
            xmp = Some(String::from_utf8_lossy(x).into_owned());
        }
    }
    Ok((exif, xmp))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> ImageMetadata {
        ImageMetadata {
            title: "M 42 <Orion> & friends".into(),
            description: Some("Orion Nebula, 6 h total".into()),
            artist: Some("A. Astronomer".into()),
            copyright: Some("CC BY 4.0".into()),
            date_time_original: Some("2025-12-01T21:30:05Z".into()),
            exposure_time_s: Some(180.0),
            iso: Some(800),
            focal_length_mm: Some(420.0),
            f_number: Some(5.6),
            target: Some("M 42".into()),
            ra_deg: Some(83.822083),
            dec_deg: Some(-5.391111),
            total_integration_s: Some(21600.0),
            frames: Some(120),
            gear: Gear {
                camera: Some("Nikon D5600".into()),
                telescope: Some("Redcat 71".into()),
                mount: Some("Star Adventurer GTi".into()),
                filter: Some("L-eXtreme".into()),
                guiding: Some("PHD2, 30 mm guidescope".into()),
                ..Gear::default()
            },
            site: Some("Backyard".into()),
            software: Some("astro-app 0.1.0".into()),
        }
    }

    #[test]
    fn exif_datetime_formats() {
        assert_eq!(exif_datetime("2025-12-01T21:30:05Z").as_deref(), Some("2025:12:01 21:30:05"));
        assert_eq!(exif_datetime("2025-12-01").as_deref(), Some("2025:12:01 00:00:00"));
        assert_eq!(exif_datetime("2025-12-01 21:30").as_deref(), Some("2025:12:01 21:30:00"));
        assert_eq!(exif_datetime("yesterday"), None);
        assert_eq!(exposure_rational(0.004), (1, 250));
        assert_eq!(exposure_rational(180.0), (1800, 10));
    }

    #[test]
    fn exif_xmp_round_trip_through_jpeg() {
        let meta = sample();
        let img = astro_core::Image::from_planar(16, 8, 3, vec![0.3; 16 * 8 * 3]).unwrap();
        let jpeg = astro_io::export::encode_jpeg_image(&img, 90).unwrap();
        let tagged = embed_metadata(&jpeg, &meta).unwrap();
        assert_eq!(&tagged[..2], &[0xFF, 0xD8]);
        assert_eq!(&tagged[tagged.len() - 2..], &[0xFF, 0xD9]);
        let (exif, xmp) = read_jpeg_metadata(&tagged).unwrap();
        let exif = exif.expect("exif");
        assert_eq!(exif[&tags::IMAGE_DESCRIPTION].as_str(), Some("Orion Nebula, 6 h total"));
        assert_eq!(exif[&tags::MODEL].as_str(), Some("Nikon D5600"));
        assert_eq!(exif[&tags::ARTIST].as_str(), Some("A. Astronomer"));
        assert_eq!(exif[&tags::COPYRIGHT].as_str(), Some("CC BY 4.0"));
        assert_eq!(exif[&tags::DATE_TIME_ORIGINAL].as_str(), Some("2025:12:01 21:30:05"));
        assert_eq!(exif[&tags::EXPOSURE_TIME].as_f64(), Some(180.0));
        assert_eq!(exif[&tags::F_NUMBER].as_f64(), Some(5.6));
        assert_eq!(exif[&tags::FOCAL_LENGTH].as_f64(), Some(420.0));
        assert_eq!(exif[&tags::ISO], ExifValue::Short(vec![800]));
        assert_eq!(exif[&tags::LENS_MODEL].as_str(), Some("Redcat 71"));
        assert_eq!(exif[&tags::EXIF_VERSION], ExifValue::Undefined(b"0232".to_vec()));
        let x = parse_xmp(&xmp.expect("xmp"));
        assert_eq!(x["dc:title"], "M 42 <Orion> & friends");
        assert_eq!(x["dc:description"], "Orion Nebula, 6 h total");
        assert_eq!(x["dc:creator"], "A. Astronomer");
        assert_eq!(x["astro:Target"], "M 42");
        assert_eq!(x["astro:RA"], "83.822083");
        assert_eq!(x["astro:Dec"], "-5.391111");
        assert_eq!(x["astro:IntegrationSeconds"], "21600");
        assert_eq!(x["astro:Frames"], "120");
        assert_eq!(x["astro:Telescope"], "Redcat 71");
        assert_eq!(x["astro:Guiding"], "PHD2, 30 mm guidescope");
        assert!(!x.contains_key("rdf:li"));
    }

    #[test]
    fn minimal_metadata_and_errors() {
        let meta = ImageMetadata { title: "x".into(), ..Default::default() };
        let exif = parse_exif(&build_exif(&meta)).unwrap();
        assert_eq!(exif[&tags::IMAGE_DESCRIPTION].as_str(), Some("x"));
        assert!(!exif.contains_key(&tags::MODEL));
        assert!(parse_exif(b"Exif\0\0XX").is_err());
        assert!(insert_segments(b"nope", &[]).is_err());
        assert!(app1_segment(&vec![0; 70_000]).is_err());
    }
}
