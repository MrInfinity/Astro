//! FITS reader and writer.
//!
//! Implements the parts of the FITS Standard 4.0 (IAU FITS Working Group, 2018) that image
//! files from capture and processing software use:
//!
//! * the first image HDU (primary, or the first `XTENSION = 'IMAGE'` when the primary is empty);
//! * `BITPIX` 8, 16, 32, −32, −64 with `BZERO`/`BSCALE` (unsigned 16/32-bit via `BZERO`);
//! * the long-string convention (`CONTINUE`) and ESO `HIERARCH` keywords;
//! * `ROWORDER` (`TOP-DOWN` as NINA writes it, otherwise the standard bottom-up order).
//!
//! Tile-compressed images (fpack) are detected and reported as unsupported.
//!
//! **Row order and `BAYERPAT`.** Files are written top-down with `ROWORDER = 'TOP-DOWN'`,
//! and `BAYERPAT` describes the first stored pixel, as NINA does. When reading a bottom-up file
//! the rows are flipped into top-down order and `BAYERPAT` is adjusted for the flip.

use std::io::Write;

use astro_core::header::is_structural;
use astro_core::{Card, CfaPattern, Header, HeaderValue, Image};

use crate::{FileFormat, ImageFile, IoError, Result, SampleFormat, quantize};

const BLOCK: usize = 2880;
const CARD_LEN: usize = 80;

/// Keywords dropped on read because they become wrong once the data is rewritten.
const DROP_ON_READ: &[&str] = &["CHECKSUM", "DATASUM", "LONGSTRN"];

fn err(msg: impl Into<String>) -> IoError {
    IoError::Fits(msg.into())
}

// ---------------------------------------------------------------- reading

/// Parse a value field (everything after `= `) into a value and an optional comment.
fn parse_value_field(s: &str) -> (Option<HeaderValue>, Option<String>) {
    let t = s.trim_start();
    if let Some(rest) = t.strip_prefix('\'') {
        let mut value = String::new();
        let mut end = rest.len();
        let mut chars = rest.char_indices().peekable();
        while let Some((i, c)) = chars.next() {
            if c == '\'' {
                if matches!(chars.peek(), Some((_, '\''))) {
                    value.push('\'');
                    chars.next();
                } else {
                    end = i + 1;
                    break;
                }
            } else {
                value.push(c);
            }
        }
        let after = &rest[end.min(rest.len())..];
        let comment = after.find('/').map(|i| after[i + 1..].trim().to_owned()).filter(|c| !c.is_empty());
        // Trailing blanks in FITS strings are not significant.
        return (Some(HeaderValue::Str(value.trim_end().to_owned())), comment);
    }
    let (v, comment) = match t.find('/') {
        Some(i) => (&t[..i], Some(t[i + 1..].trim().to_owned())),
        None => (t, None),
    };
    let comment = comment.filter(|c| !c.is_empty());
    let v = v.trim();
    let value = if v.is_empty() {
        None
    } else if v == "T" {
        Some(HeaderValue::Bool(true))
    } else if v == "F" {
        Some(HeaderValue::Bool(false))
    } else if let Ok(i) = v.parse::<i64>() {
        Some(HeaderValue::Int(i))
    } else if let Ok(f) = v.replace(['D', 'd'], "E").parse::<f64>() {
        Some(HeaderValue::Float(f))
    } else {
        Some(HeaderValue::Str(v.to_owned()))
    };
    (value, comment)
}

/// Parse a bare FITS value as written in an XISF `FITSKeyword` `value` attribute.
pub fn parse_value(s: &str) -> Option<HeaderValue> {
    parse_value_field(s).0
}

/// Parse the header starting at `offset`. Returns the cards and the offset of the data unit.
fn parse_header(bytes: &[u8], offset: usize) -> Result<(Vec<Card>, usize)> {
    let mut cards: Vec<Card> = Vec::new();
    let mut pos = offset;
    loop {
        let raw = bytes.get(pos..pos + CARD_LEN).ok_or_else(|| err("header ends without an END card"))?;
        pos += CARD_LEN;
        let text: String = raw.iter().map(|&b| if (32..127).contains(&b) { b as char } else { ' ' }).collect();
        let key = text[..8].trim_end().to_ascii_uppercase();
        match key.as_str() {
            "END" => break,
            "CONTINUE" => {
                let (value, comment) = parse_value_field(&text[8..]);
                if let (Some(HeaderValue::Str(more)), Some(prev)) = (value, cards.last_mut())
                    && let Some(HeaderValue::Str(s)) = &mut prev.value
                    && s.ends_with('&')
                {
                    s.pop();
                    s.push_str(&more);
                    if comment.is_some() {
                        prev.comment = comment;
                    }
                }
            }
            "HIERARCH" => {
                if let Some(eq) = text.find('=') {
                    let (value, comment) = parse_value_field(&text[eq + 1..]);
                    cards.push(Card { key: text[8..eq].trim().to_ascii_uppercase(), value, comment });
                }
            }
            _ if &text[8..10] == "= " => {
                let (value, comment) = parse_value_field(&text[10..]);
                cards.push(Card { key, value, comment });
            }
            _ => {
                let body = text[8..].trim();
                if !(key.is_empty() && body.is_empty()) {
                    cards.push(Card::commentary(&key, body));
                }
            }
        }
    }
    let used = pos - offset;
    Ok((cards, offset + used.div_ceil(BLOCK) * BLOCK))
}

/// Read the first image HDU of a FITS file.
pub fn read(bytes: &[u8]) -> Result<ImageFile> {
    let mut offset = 0;
    loop {
        if offset >= bytes.len() {
            return Err(err("no image data found in any HDU"));
        }
        let (cards, data_offset) = parse_header(bytes, offset)?;
        let mut header = Header::new();
        for c in cards {
            header.push(c);
        }
        let int = |k: &str| header.get_i64(k);
        let bitpix = int("BITPIX").ok_or_else(|| err("missing BITPIX"))?;
        let naxis = int("NAXIS").unwrap_or(0).max(0) as usize;
        let dims: Vec<usize> = (1..=naxis).map(|i| int(&format!("NAXIS{i}")).unwrap_or(0).max(0) as usize).collect();
        let xtension = header.get_str("XTENSION").map(|s| s.trim().to_ascii_uppercase());
        let pcount = int("PCOUNT").unwrap_or(0).max(0) as usize;
        let gcount = int("GCOUNT").unwrap_or(1).max(1) as usize;
        let element = bitpix.unsigned_abs() as usize / 8;
        let data_len = if naxis == 0 { 0 } else { element * gcount * (pcount + dims.iter().product::<usize>()) };

        let is_image = matches!(xtension.as_deref(), None | Some("IMAGE")) && naxis >= 2 && dims.iter().all(|&d| d > 0);
        if is_image {
            return decode_image(bytes, data_offset, header, bitpix, &dims);
        }
        if xtension.as_deref() == Some("BINTABLE") && header.get_bool("ZIMAGE") == Some(true) {
            return Err(IoError::Unsupported(
                "tile-compressed FITS (fpack) is not supported yet; decompress it with funpack first".into(),
            ));
        }
        offset = data_offset + data_len.div_ceil(BLOCK) * BLOCK;
    }
}

fn decode_image(bytes: &[u8], offset: usize, mut header: Header, bitpix: i64, dims: &[usize]) -> Result<ImageFile> {
    if dims.len() > 3 && dims[3..].iter().any(|&d| d != 1) {
        return Err(IoError::Unsupported("FITS images with more than 3 axes".into()));
    }
    let (w, h, c) = (dims[0], dims[1], dims.get(2).copied().unwrap_or(1));
    let format = match bitpix {
        8 => SampleFormat::U8,
        16 => SampleFormat::U16,
        32 => SampleFormat::U32,
        -32 => SampleFormat::F32,
        -64 => SampleFormat::F64,
        64 => return Err(IoError::Unsupported("64-bit integer FITS".into())),
        other => return Err(err(format!("invalid BITPIX {other}"))),
    };
    let n = w * h * c;
    let data = bytes.get(offset..offset + n * format.bytes()).ok_or_else(|| err("file is truncated"))?;
    let bzero = header.get_f64("BZERO").unwrap_or(0.0);
    let bscale = header.get_f64("BSCALE").unwrap_or(1.0);
    let identity = bzero == 0.0 && bscale == 1.0;
    let scale = format.full_scale();
    let conv = |raw: f64| -> f32 {
        let physical = bzero + bscale * raw;
        match scale {
            Some(fs) => (physical / fs) as f32,
            None => physical as f32,
        }
    };
    let samples: Vec<f32> = match bitpix {
        8 => data.iter().map(|&b| conv(f64::from(b))).collect(),
        16 => data.as_chunks::<2>().0.iter().map(|b| conv(f64::from(i16::from_be_bytes(*b)))).collect(),
        32 => data.as_chunks::<4>().0.iter().map(|b| conv(f64::from(i32::from_be_bytes(*b)))).collect(),
        -32 => data
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| {
                let v = f32::from_be_bytes(*b);
                if identity { v } else { conv(f64::from(v)) }
            })
            .collect(),
        _ => data.as_chunks::<8>().0.iter().map(|b| conv(f64::from_be_bytes(*b))).collect(),
    };
    let mut image = Image::from_planar(w, h, c, samples).map_err(|e| err(e.to_string()))?;

    let top_down = header.get_str("ROWORDER").is_some_and(|s| s.trim().eq_ignore_ascii_case("TOP-DOWN"));
    if !top_down {
        image.flip_vertical();
        if let Some(p) = header.get_str("BAYERPAT").and_then(CfaPattern::parse) {
            header.set("BAYERPAT", p.flipped_vertical(h).as_str(), None);
        }
    }
    let mut clean = Header::new();
    for card in header.cards() {
        if !is_structural(&card.key) && !DROP_ON_READ.contains(&card.key.as_str()) {
            clean.push(card.clone());
        }
    }
    Ok(ImageFile { image, header: clean, sample_format: format, file_format: FileFormat::Fits })
}

// ---------------------------------------------------------------- writing

fn sanitize(s: &str) -> String {
    s.chars().map(|c| if (' '..='~').contains(&c) { c } else { '?' }).collect()
}

fn sanitize_key(s: &str) -> String {
    s.trim()
        .to_ascii_uppercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == ' ' { c } else { '_' })
        .collect()
}

/// Shortest text that round-trips, in FITS syntax.
fn format_float(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 {
        return format!("{v:.1}");
    }
    let s = format!("{v}");
    if s.len() <= 20 { s } else { format!("{v:E}") }
}

/// The value as FITS text (`'string'`, `T`, `42`, `1.5`); `None` for non-finite floats,
/// which FITS headers cannot represent.
pub fn format_value(v: &HeaderValue) -> Option<String> {
    Some(match v {
        HeaderValue::Bool(b) => (if *b { "T" } else { "F" }).to_owned(),
        HeaderValue::Int(i) => i.to_string(),
        HeaderValue::Float(f) if f.is_finite() => format_float(*f),
        HeaderValue::Float(_) => return None,
        HeaderValue::Str(s) => format!("'{}'", sanitize(s).replace('\'', "''")),
    })
}

fn pad(s: &str) -> [u8; CARD_LEN] {
    let mut b = [b' '; CARD_LEN];
    for (i, byte) in s.bytes().take(CARD_LEN).enumerate() {
        b[i] = byte;
    }
    b
}

fn with_comment(mut s: String, comment: Option<&str>) -> String {
    if let Some(c) = comment.filter(|c| !c.is_empty()) {
        let room = CARD_LEN.saturating_sub(s.len() + 3);
        if room > 0 {
            s.push_str(" / ");
            s.push_str(&c[..c.len().min(room)]);
        }
    }
    s
}

/// Format one keyword as one or more 80-byte cards.
fn format_card(key: &str, value: Option<&HeaderValue>, comment: Option<&str>) -> Vec<[u8; CARD_LEN]> {
    let key = sanitize_key(key);
    let comment = comment.map(sanitize);
    let comment = comment.as_deref();
    let Some(value) = value else {
        let k8 = format!("{:<8}", &key[..key.len().min(8)]);
        let text: Vec<char> = comment.unwrap_or("").chars().collect();
        if text.is_empty() {
            return vec![pad(&k8)];
        }
        return text.chunks(72).map(|ch| pad(&format!("{k8}{}", ch.iter().collect::<String>()))).collect();
    };
    let Some(text) = format_value(value) else { return Vec::new() };
    if key.len() > 8 {
        return vec![pad(&with_comment(format!("HIERARCH {key} = {text}"), comment))];
    }
    match value {
        HeaderValue::Str(s) => {
            let escaped = sanitize(s).replace('\'', "''");
            if escaped.len() <= 68 {
                let quoted = format!("'{escaped:<8}'");
                return vec![pad(&with_comment(format!("{key:<8}= {quoted}"), comment))];
            }
            // Long-string convention: 33-char pieces stay ≤ 66 chars even if every char is a quote.
            let chars: Vec<char> = sanitize(s).chars().collect();
            let pieces: Vec<String> =
                chars.chunks(33).map(|c| c.iter().collect::<String>().replace('\'', "''")).collect();
            let last = pieces.len() - 1;
            pieces
                .iter()
                .enumerate()
                .map(|(i, p)| {
                    let amp = if i < last { "&" } else { "" };
                    let lead = if i == 0 { format!("{key:<8}= ") } else { "CONTINUE  ".to_owned() };
                    let card = format!("{lead}'{p}{amp}'");
                    pad(&if i == last { with_comment(card, comment) } else { card })
                })
                .collect()
        }
        _ => vec![pad(&with_comment(format!("{key:<8}= {text:>20}"), comment))],
    }
}

/// Write `image` as a single-HDU FITS file.
pub fn write(out: &mut impl Write, image: &Image, header: &Header, format: SampleFormat) -> Result<()> {
    let bitpix: i64 = match format {
        SampleFormat::U8 => 8,
        SampleFormat::U16 => 16,
        SampleFormat::U32 => 32,
        SampleFormat::F32 => -32,
        SampleFormat::F64 => -64,
    };
    let mut cards: Vec<[u8; CARD_LEN]> = Vec::new();
    let mut put = |k: &str, v: HeaderValue, c: &str| cards.extend(format_card(k, Some(&v), Some(c)));
    put("SIMPLE", true.into(), "conforms to FITS standard");
    put("BITPIX", bitpix.into(), "array data type");
    put("NAXIS", (if image.channels() > 1 { 3i64 } else { 2 }).into(), "number of array dimensions");
    put("NAXIS1", (image.width() as i64).into(), "width");
    put("NAXIS2", (image.height() as i64).into(), "height");
    if image.channels() > 1 {
        put("NAXIS3", (image.channels() as i64).into(), "channels");
    }
    put("EXTEND", true.into(), "");
    match format {
        SampleFormat::U16 => {
            put("BZERO", 32768i64.into(), "offset data range to that of unsigned short");
            put("BSCALE", 1i64.into(), "default scaling factor");
        }
        SampleFormat::U32 => {
            put("BZERO", 2_147_483_648i64.into(), "offset data range to that of unsigned long");
            put("BSCALE", 1i64.into(), "default scaling factor");
        }
        _ => {}
    }
    put("ROWORDER", "TOP-DOWN".into(), "Order of the rows in image array");
    for card in header.cards() {
        if is_structural(&card.key) || DROP_ON_READ.contains(&card.key.as_str()) {
            continue;
        }
        cards.extend(format_card(&card.key, card.value.as_ref(), card.comment.as_deref()));
    }
    cards.push(pad("END"));

    let mut head: Vec<u8> = cards.concat();
    head.resize(head.len().div_ceil(BLOCK) * BLOCK, b' ');
    out.write_all(&head)?;

    let mut data = Vec::with_capacity(image.data().len() * format.bytes());
    for &v in image.data() {
        match format {
            SampleFormat::U8 => data.push(quantize(v, 255.0) as u8),
            SampleFormat::U16 => data.extend(((quantize(v, 65535.0) - 32768.0) as i16).to_be_bytes()),
            SampleFormat::U32 => {
                data.extend(((quantize(v, 4_294_967_295.0) as i64 - 2_147_483_648) as i32).to_be_bytes())
            }
            SampleFormat::F32 => data.extend(v.to_be_bytes()),
            SampleFormat::F64 => data.extend(f64::from(v).to_be_bytes()),
        }
    }
    data.resize(data.len().div_ceil(BLOCK) * BLOCK, 0);
    out.write_all(&data)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ramp(w: usize, h: usize, c: usize) -> Image {
        let n = w * h * c;
        Image::from_planar(w, h, c, (0..n).map(|i| i as f32 / (n - 1) as f32).collect()).unwrap()
    }

    fn round_trip(img: &Image, header: &Header, format: SampleFormat) -> ImageFile {
        let mut buf = Vec::new();
        write(&mut buf, img, header, format).unwrap();
        assert_eq!(buf.len() % BLOCK, 0);
        read(&buf).unwrap()
    }

    #[test]
    fn every_sample_format_round_trips() {
        let img = ramp(7, 5, 3);
        for (format, tol) in [
            (SampleFormat::U8, 0.5 / 255.0),
            (SampleFormat::U16, 0.5 / 65535.0),
            (SampleFormat::U32, 1e-7),
            (SampleFormat::F32, 0.0),
            (SampleFormat::F64, 0.0),
        ] {
            let back = round_trip(&img, &Header::new(), format);
            assert_eq!(back.sample_format, format);
            assert_eq!((back.image.width(), back.image.height(), back.image.channels()), (7, 5, 3));
            for (a, b) in img.data().iter().zip(back.image.data()) {
                assert!((a - b).abs() <= tol as f32 + f32::EPSILON, "{format:?}: {a} vs {b}");
            }
        }
    }

    #[test]
    fn u16_codes_are_exact() {
        // Raw ADU values must survive exactly: 600 ADU black level, 16383 saturation.
        let codes = [0.0f32, 600.0, 16383.0, 65535.0];
        let img = Image::from_planar(4, 1, 1, codes.iter().map(|c| c / 65535.0).collect()).unwrap();
        let back = round_trip(&img, &Header::new(), SampleFormat::U16);
        let got: Vec<f32> = back.image.data().iter().map(|v| (v * 65535.0).round()).collect();
        assert_eq!(got, codes);
    }

    #[test]
    fn nan_survives_float_formats() {
        let img = Image::from_planar(2, 1, 1, vec![f32::NAN, 0.5]).unwrap();
        let back = round_trip(&img, &Header::new(), SampleFormat::F32);
        assert!(back.image.data()[0].is_nan());
    }

    #[test]
    fn header_values_round_trip() {
        let long = "A very long string with 'quotes' that goes well past the sixty-eight character limit of one card, twice over.".repeat(2);
        let mut h = Header::new();
        h.set("OBJECT", "M42 'Orion'", Some("target"));
        h.set("EXPTIME", 180.0, Some("[s]"));
        h.set("TINY", 1.25e-12, None);
        h.set("HUGE", 6.02e300, None);
        h.set("FRAC", -0.000_123_456_789, None);
        h.set("ISOSPEED", 800i64, None);
        h.set("NEG", -42i64, None);
        h.set("FLAG", false, None);
        h.set("NOTES", long.as_str(), Some("long"));
        h.set("ESO DET CHIP NAME", "chip 1", None);
        h.add_history("calibrated with master dark");
        let back = round_trip(&ramp(2, 2, 1), &h, SampleFormat::F32).header;
        for card in h.cards() {
            let found = back.cards().iter().find(|c| c.key == card.key).unwrap_or_else(|| panic!("{} lost", card.key));
            assert_eq!(found.value, card.value, "{}", card.key);
        }
        assert_eq!(back.get_str("OBJECT"), Some("M42 'Orion'"));
        assert_eq!(back.cards().iter().find(|c| c.key == "OBJECT").unwrap().comment.as_deref(), Some("target"));
        assert_eq!(back.history().collect::<Vec<_>>(), ["calibrated with master dark"]);
        assert!(!back.contains("ROWORDER") && !back.contains("BITPIX"), "structural keys are not exposed");
    }

    #[test]
    fn fixed_format_layout() {
        let mut buf = Vec::new();
        let mut h = Header::new();
        h.set("OBJECT", "M1", None);
        write(&mut buf, &ramp(2, 2, 1), &h, SampleFormat::U16).unwrap();
        let head = std::str::from_utf8(&buf[..BLOCK]).unwrap();
        assert_eq!(&head[..30], "SIMPLE  =                    T");
        assert_eq!(&head[80..110], "BITPIX  =                   16");
        assert!(head.contains("OBJECT  = 'M1      '"));
        assert!(head.contains("ROWORDER= 'TOP-DOWN'"));
    }

    fn card(s: &str) -> String {
        format!("{s:<80}")
    }

    fn assemble(cards: &[&str], data: &[u8]) -> Vec<u8> {
        let mut head: String = cards.iter().map(|c| card(c)).collect();
        head.push_str(&card("END"));
        let mut bytes = head.into_bytes();
        bytes.resize(bytes.len().div_ceil(BLOCK) * BLOCK, b' ');
        let mut d = data.to_vec();
        d.resize(d.len().div_ceil(BLOCK) * BLOCK, 0);
        bytes.extend(d);
        bytes
    }

    #[test]
    fn bottom_up_files_are_flipped_and_bayer_adjusted() {
        let bytes = assemble(
            &[
                "SIMPLE  =                    T",
                "BITPIX  =                    8",
                "NAXIS   =                    2",
                "NAXIS1  =                    2",
                "NAXIS2  =                    2",
                "BAYERPAT= 'RGGB'",
            ],
            &[1, 2, 3, 4],
        );
        let f = read(&bytes).unwrap();
        let got: Vec<u8> = f.image.data().iter().map(|v| (v * 255.0).round() as u8).collect();
        assert_eq!(got, [3, 4, 1, 2]);
        assert_eq!(f.header.get_str("BAYERPAT"), Some("GBRG"));
    }

    #[test]
    fn parses_foreign_header_conventions() {
        let bytes = assemble(
            &[
                "SIMPLE  =                    T / comment",
                "BITPIX  =                  -32",
                "NAXIS   =                    2",
                "NAXIS1  =                    1",
                "NAXIS2  =                    1",
                "DEXP    =              1.5D+02 / Fortran exponent",
                "LONGSTRN= 'OGIP 1.0'",
                "LONG    = 'first part &'",
                "CONTINUE  'second part' / the comment",
                "HIERARCH ESO TEL ALT = 45.5 / altitude",
                "UNDEF   =                      / no value",
                "HISTORY   processed by something",
                "CHECKSUM= 'abc'",
            ],
            &0.25f32.to_be_bytes(),
        );
        let f = read(&bytes).unwrap();
        assert_eq!(f.header.get_f64("DEXP"), Some(150.0));
        assert_eq!(f.header.get_str("LONG"), Some("first part second part"));
        assert_eq!(f.header.get_f64("ESO TEL ALT"), Some(45.5));
        assert_eq!(f.header.history().collect::<Vec<_>>(), ["processed by something"]);
        assert!(!f.header.contains("CHECKSUM") && !f.header.contains("LONGSTRN"));
        assert_eq!(f.image.data(), &[0.25]);
    }

    #[test]
    fn finds_image_in_extension() {
        let mut bytes = assemble(
            &[
                "SIMPLE  =                    T",
                "BITPIX  =                    8",
                "NAXIS   =                    0",
                "EXTEND  =                    T",
            ],
            &[],
        );
        bytes.extend(assemble(
            &[
                "XTENSION= 'IMAGE   '",
                "BITPIX  =                   16",
                "NAXIS   =                    2",
                "NAXIS1  =                    1",
                "NAXIS2  =                    1",
                "PCOUNT  =                    0",
                "GCOUNT  =                    1",
                "BZERO   =                32768",
                "ROWORDER= 'TOP-DOWN'",
            ],
            &((1000i32 - 32768) as i16).to_be_bytes(),
        ));
        let f = read(&bytes).unwrap();
        assert!((f.image.data()[0] * 65535.0 - 1000.0).abs() < 0.01);
    }

    #[test]
    fn truncated_and_compressed_are_errors() {
        let mut bytes = assemble(
            &[
                "SIMPLE  =                    T",
                "BITPIX  =                   16",
                "NAXIS   =                    2",
                "NAXIS1  =                  100",
                "NAXIS2  =                  100",
            ],
            &[],
        );
        bytes.truncate(BLOCK);
        assert!(read(&bytes).is_err());
        let mut bytes = assemble(
            &["SIMPLE  =                    T", "BITPIX  =                    8", "NAXIS   =                    0"],
            &[],
        );
        bytes.extend(assemble(
            &[
                "XTENSION= 'BINTABLE'",
                "BITPIX  =                    8",
                "NAXIS   =                    2",
                "NAXIS1  =                    8",
                "NAXIS2  =                    1",
                "PCOUNT  =                    0",
                "GCOUNT  =                    1",
                "ZIMAGE  =                    T",
            ],
            &[0; 8],
        ));
        assert!(matches!(read(&bytes), Err(IoError::Unsupported(_))));
    }
}
