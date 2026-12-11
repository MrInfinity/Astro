//! XISF reader and writer.
//!
//! Implements monolithic XISF 1.0 files (Pleiades Astrophoto, "XISF Version 1.0
//! Specification", 2017) as PixInsight writes them for single images:
//!
//! * the first `<Image>` element, `attachment:` locations, planar or normal (interleaved)
//!   pixel storage, little- or big-endian, UInt8/16/32 and Float32/64 samples;
//! * `zlib`, `lz4` and `lz4hc` compression, with optional byte shuffling (`+sh`) and subblocks;
//! * `<FITSKeyword>` elements (mapped to and from the [`Header`]) and `<ColorFilterArray>`.
//!
//! Writing produces planar little-endian data aligned to 4096 bytes, optionally compressed
//! with zlib or LZ4 plus byte shuffling.

use std::io::{Read, Write};

use astro_core::header::is_structural;
use astro_core::{Card, CfaPattern, Header, Image};
use quick_xml::events::{BytesStart, Event};
use quick_xml::{Reader, XmlVersion};

use crate::{Compression, FileFormat, ImageFile, IoError, Result, SampleFormat, fits, quantize};

const SIGNATURE: &[u8; 8] = b"XISF0100";
const ALIGN: usize = 4096;

fn err(msg: impl Into<String>) -> IoError {
    IoError::Xisf(msg.into())
}

// ---------------------------------------------------------------- reading

#[derive(Default, Debug)]
struct ImageElement {
    geometry: String,
    sample_format: String,
    location: String,
    compression: Option<String>,
    subblocks: Option<String>,
    byte_order: Option<String>,
    pixel_storage: Option<String>,
    keywords: Vec<(String, String, String)>,
    cfa: Option<String>,
}

fn attributes(e: &BytesStart) -> Result<Vec<(String, String)>> {
    e.attributes()
        .map(|a| {
            let a = a.map_err(|e| err(format!("bad attribute: {e}")))?;
            let key = a.key.local_name().as_ref().to_owned();
            let value =
                a.normalized_value(XmlVersion::Implicit1_0).map_err(|e| err(format!("bad attribute value: {e}")))?;
            Ok((key, value.into_owned()))
        })
        .collect()
}

fn attr(attrs: &[(String, String)], name: &str) -> Option<String> {
    attrs.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone())
}

fn image_element(e: &BytesStart) -> Result<ImageElement> {
    let a = attributes(e)?;
    Ok(ImageElement {
        geometry: attr(&a, "geometry").ok_or_else(|| err("Image has no geometry"))?,
        sample_format: attr(&a, "sampleFormat").ok_or_else(|| err("Image has no sampleFormat"))?,
        location: attr(&a, "location").ok_or_else(|| err("Image has no location"))?,
        compression: attr(&a, "compression"),
        subblocks: attr(&a, "subblocks"),
        byte_order: attr(&a, "byteOrder"),
        pixel_storage: attr(&a, "pixelStorage"),
        ..Default::default()
    })
}

fn parse_xml(xml: &str) -> Result<ImageElement> {
    let mut reader = Reader::from_str(xml);
    let mut image: Option<ImageElement> = None;
    let mut inside = false;
    loop {
        match reader.read_event().map_err(|e| err(format!("XML: {e}")))? {
            Event::Start(ref e) if e.local_name().as_ref() == "Image" && image.is_none() => {
                image = Some(image_element(e)?);
                inside = true;
            }
            Event::Empty(ref e) if e.local_name().as_ref() == "Image" && image.is_none() => {
                image = Some(image_element(e)?);
                break;
            }
            Event::Start(ref e) | Event::Empty(ref e) if inside => {
                let img = image.as_mut().expect("inside an Image");
                match e.local_name().as_ref() {
                    "FITSKeyword" => {
                        let a = attributes(e)?;
                        img.keywords.push((
                            attr(&a, "name").unwrap_or_default(),
                            attr(&a, "value").unwrap_or_default(),
                            attr(&a, "comment").unwrap_or_default(),
                        ));
                    }
                    "ColorFilterArray" => img.cfa = attr(&attributes(e)?, "pattern"),
                    _ => {}
                }
            }
            Event::End(ref e) if inside && e.local_name().as_ref() == "Image" => break,
            Event::Eof => break,
            _ => {}
        }
    }
    image.ok_or_else(|| err("the file contains no Image element"))
}

fn shuffle(data: &[u8], item: usize) -> Vec<u8> {
    if item <= 1 {
        return data.to_vec();
    }
    let n = data.len() / item;
    let mut out = vec![0u8; data.len()];
    for i in 0..n {
        for j in 0..item {
            out[j * n + i] = data[i * item + j];
        }
    }
    out[n * item..].copy_from_slice(&data[n * item..]);
    out
}

fn unshuffle(data: &[u8], item: usize) -> Vec<u8> {
    if item <= 1 {
        return data.to_vec();
    }
    let n = data.len() / item;
    let mut out = vec![0u8; data.len()];
    for i in 0..n {
        for j in 0..item {
            out[i * item + j] = data[j * n + i];
        }
    }
    out[n * item..].copy_from_slice(&data[n * item..]);
    out
}

fn decompress(block: &[u8], spec: &str, subblocks: Option<&str>) -> Result<Vec<u8>> {
    let parts: Vec<&str> = spec.split(':').collect();
    let total: usize =
        parts.get(1).and_then(|s| s.parse().ok()).ok_or_else(|| err(format!("bad compression '{spec}'")))?;
    let item: usize = parts.get(2).and_then(|s| s.parse().ok()).unwrap_or(1);
    let (codec, shuffled) = match parts[0].strip_suffix("+sh") {
        Some(c) => (c, true),
        None => (parts[0], false),
    };
    let chunks: Vec<(usize, usize)> = match subblocks {
        Some(s) => s
            .split(':')
            .map(|pair| {
                let (c, u) = pair.split_once(',').ok_or_else(|| err(format!("bad subblocks '{s}'")))?;
                Ok((
                    c.trim().parse().map_err(|_| err("bad subblock size"))?,
                    u.trim().parse().map_err(|_| err("bad subblock size"))?,
                ))
            })
            .collect::<Result<_>>()?,
        None => vec![(block.len(), total)],
    };
    let mut out = Vec::with_capacity(total);
    let mut offset = 0;
    for (compressed, uncompressed) in chunks {
        let src = block.get(offset..offset + compressed).ok_or_else(|| err("compressed block is truncated"))?;
        offset += compressed;
        match codec {
            "zlib" => {
                flate2::read::ZlibDecoder::new(src).read_to_end(&mut out).map_err(|e| err(format!("zlib: {e}")))?;
            }
            "lz4" | "lz4hc" => {
                out.extend(lz4_flex::block::decompress(src, uncompressed).map_err(|e| err(format!("lz4: {e}")))?)
            }
            other => return Err(IoError::Unsupported(format!("XISF compression codec '{other}'"))),
        }
    }
    if out.len() != total {
        return Err(err(format!("decompressed {} bytes, expected {total}", out.len())));
    }
    Ok(if shuffled { unshuffle(&out, item) } else { out })
}

/// Read the first image of a monolithic XISF file.
pub fn read(bytes: &[u8]) -> Result<ImageFile> {
    if bytes.len() < 16 || &bytes[..8] != SIGNATURE {
        return Err(err("not an XISF 1.0 file (bad signature)"));
    }
    let len = u32::from_le_bytes(bytes[8..12].try_into().expect("4 bytes")) as usize;
    let xml = bytes.get(16..16 + len).ok_or_else(|| err("header is truncated"))?;
    let xml = std::str::from_utf8(xml).map_err(|_| err("header is not UTF-8"))?;
    let el = parse_xml(xml)?;

    let geometry: Vec<usize> =
        el.geometry.split(':').map(|s| s.trim().parse().map_err(|_| err("bad geometry"))).collect::<Result<_>>()?;
    let [w, h, c] = geometry[..] else {
        return Err(IoError::Unsupported(format!("XISF geometry '{}' (only 2-D images)", el.geometry)));
    };
    let format = match el.sample_format.as_str() {
        "UInt8" => SampleFormat::U8,
        "UInt16" => SampleFormat::U16,
        "UInt32" => SampleFormat::U32,
        "Float32" => SampleFormat::F32,
        "Float64" => SampleFormat::F64,
        other => return Err(IoError::Unsupported(format!("XISF sample format '{other}'"))),
    };
    let loc: Vec<&str> = el.location.split(':').collect();
    let (pos, size) = match loc[..] {
        ["attachment", p, s] => {
            (p.parse::<usize>().map_err(|_| err("bad location"))?, s.parse::<usize>().map_err(|_| err("bad location"))?)
        }
        _ => return Err(IoError::Unsupported(format!("XISF data location '{}'", el.location))),
    };
    let block = bytes.get(pos..pos + size).ok_or_else(|| err("data block is truncated"))?;
    let data = match &el.compression {
        Some(spec) => decompress(block, spec, el.subblocks.as_deref())?,
        None => block.to_vec(),
    };
    let elem = format.bytes();
    let n = w * h * c;
    if data.len() != n * elem {
        return Err(err(format!("data block has {} bytes, geometry needs {}", data.len(), n * elem)));
    }
    let big = el.byte_order.as_deref() == Some("big");
    let word = |b: &[u8]| -> [u8; 8] {
        let mut a = [0u8; 8];
        a[..b.len()].copy_from_slice(b);
        if big {
            a[..b.len()].reverse();
        }
        a
    };
    let scale = format.full_scale().unwrap_or(1.0);
    let mut samples: Vec<f32> = data
        .chunks_exact(elem)
        .map(|b| {
            let a = word(b);
            match format {
                SampleFormat::U8 => (f64::from(a[0]) / scale) as f32,
                SampleFormat::U16 => (f64::from(u16::from_le_bytes([a[0], a[1]])) / scale) as f32,
                SampleFormat::U32 => (f64::from(u32::from_le_bytes([a[0], a[1], a[2], a[3]])) / scale) as f32,
                SampleFormat::F32 => f32::from_le_bytes([a[0], a[1], a[2], a[3]]),
                SampleFormat::F64 => f64::from_le_bytes(a) as f32,
            }
        })
        .collect();
    if el.pixel_storage.as_deref() == Some("Normal") && c > 1 {
        let mut planar = vec![0f32; n];
        for (i, px) in samples.chunks_exact(c).enumerate() {
            for (ch, v) in px.iter().enumerate() {
                planar[ch * w * h + i] = *v;
            }
        }
        samples = planar;
    }
    let image = Image::from_planar(w, h, c, samples).map_err(|e| err(e.to_string()))?;

    let mut header = Header::new();
    for (name, value, comment) in &el.keywords {
        let key = name.trim().to_ascii_uppercase();
        if is_structural(&key) {
            continue;
        }
        if value.trim().is_empty() {
            header.push(Card::commentary(&key, comment.trim()));
        } else {
            let comment = (!comment.trim().is_empty()).then(|| comment.trim().to_owned());
            header.push(Card { key, value: fits::parse_value(value), comment });
        }
    }
    if !header.contains("BAYERPAT")
        && let Some(p) = el.cfa.as_deref().and_then(CfaPattern::parse)
    {
        header.set("BAYERPAT", p.as_str(), Some("Bayer color pattern"));
    }
    Ok(ImageFile { image, header, sample_format: format, file_format: FileFormat::Xisf })
}

// ---------------------------------------------------------------- writing

fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if (c as u32) < 0x20 && c != '\t' => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

fn build_xml(
    image: &Image,
    header: &Header,
    format: SampleFormat,
    pos: usize,
    size: usize,
    compression: Option<&str>,
) -> String {
    use std::fmt::Write as _;
    let sample_format = match format {
        SampleFormat::U8 => "UInt8",
        SampleFormat::U16 => "UInt16",
        SampleFormat::U32 => "UInt32",
        SampleFormat::F32 => "Float32",
        SampleFormat::F64 => "Float64",
    };
    let bounds = if matches!(format, SampleFormat::F32 | SampleFormat::F64) { r#" bounds="0:1""# } else { "" };
    let color_space = if image.channels() == 3 { "RGB" } else { "Gray" };
    let compression = compression.map(|c| format!(r#" compression="{c}""#)).unwrap_or_default();
    let mut s = String::new();
    s.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    s.push_str("<xisf version=\"1.0\" xmlns=\"http://www.pixinsight.com/xisf\" xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\" xsi:schemaLocation=\"http://www.pixinsight.com/xisf http://pixinsight.com/xisf/xisf-1.0.xsd\">\n");
    let _ = writeln!(
        s,
        r#"<Image geometry="{}:{}:{}" sampleFormat="{sample_format}"{bounds} colorSpace="{color_space}" location="attachment:{pos}:{size}"{compression}>"#,
        image.width(),
        image.height(),
        image.channels()
    );
    for card in header.cards() {
        if is_structural(&card.key) {
            continue;
        }
        let comment = escape(card.comment.as_deref().unwrap_or(""));
        match &card.value {
            None => {
                let _ = writeln!(s, r#"<FITSKeyword name="{}" value="" comment="{comment}"/>"#, escape(&card.key));
            }
            Some(v) => {
                if let Some(text) = fits::format_value(v) {
                    let _ = writeln!(
                        s,
                        r#"<FITSKeyword name="{}" value="{}" comment="{comment}"/>"#,
                        escape(&card.key),
                        escape(&text)
                    );
                }
            }
        }
    }
    if image.channels() == 1
        && let Some(p) = header.get_str("BAYERPAT").and_then(CfaPattern::parse)
    {
        let _ = writeln!(s, r#"<ColorFilterArray pattern="{p}" width="2" height="2"/>"#);
    }
    s.push_str("</Image>\n<Metadata>\n");
    let _ = writeln!(
        s,
        r#"<Property id="XISF:CreationTime" type="String">{}</Property>"#,
        jiff::Timestamp::now().strftime("%Y-%m-%dT%H:%M:%SZ")
    );
    let _ = writeln!(
        s,
        r#"<Property id="XISF:CreatorApplication" type="String">astro-app {}</Property>"#,
        env!("CARGO_PKG_VERSION")
    );
    s.push_str("</Metadata>\n</xisf>");
    s
}

/// Write a monolithic XISF file.
pub fn write(
    out: &mut impl Write,
    image: &Image,
    header: &Header,
    format: SampleFormat,
    compression: Compression,
) -> Result<()> {
    let elem = format.bytes();
    let mut raw = Vec::with_capacity(image.data().len() * elem);
    for &v in image.data() {
        match format {
            SampleFormat::U8 => raw.push(quantize(v, 255.0) as u8),
            SampleFormat::U16 => raw.extend((quantize(v, 65535.0) as u16).to_le_bytes()),
            SampleFormat::U32 => raw.extend((quantize(v, 4_294_967_295.0) as u32).to_le_bytes()),
            SampleFormat::F32 => raw.extend(v.to_le_bytes()),
            SampleFormat::F64 => raw.extend(f64::from(v).to_le_bytes()),
        }
    }
    let (block, spec) = match compression {
        Compression::None => (raw, None),
        Compression::Zlib => {
            let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::new(6));
            enc.write_all(&shuffle(&raw, elem))?;
            let spec = format!("zlib+sh:{}:{elem}", raw.len());
            (enc.finish()?, Some(spec))
        }
        Compression::Lz4 => {
            let spec = format!("lz4+sh:{}:{elem}", raw.len());
            (lz4_flex::block::compress(&shuffle(&raw, elem)), Some(spec))
        }
    };
    let mut pos = ALIGN;
    let mut xml = build_xml(image, header, format, pos, block.len(), spec.as_deref());
    while 16 + xml.len() > pos {
        pos += ALIGN;
        xml = build_xml(image, header, format, pos, block.len(), spec.as_deref());
    }
    let mut head = Vec::with_capacity(pos);
    head.extend_from_slice(SIGNATURE);
    head.extend((xml.len() as u32).to_le_bytes());
    head.extend([0u8; 4]);
    head.extend(xml.as_bytes());
    head.resize(pos, 0);
    out.write_all(&head)?;
    out.write_all(&block)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ramp(w: usize, h: usize, c: usize) -> Image {
        let n = w * h * c;
        Image::from_planar(w, h, c, (0..n).map(|i| i as f32 / (n - 1) as f32).collect()).unwrap()
    }

    #[test]
    fn shuffle_is_invertible() {
        let data: Vec<u8> = (0..23).collect();
        for item in [1, 2, 4, 8] {
            assert_eq!(unshuffle(&shuffle(&data, item), item), data);
        }
        assert_eq!(shuffle(&[1, 2, 3, 4], 2), [1, 3, 2, 4]);
    }

    #[test]
    fn round_trips_formats_and_codecs() {
        let img = ramp(9, 4, 3);
        let mut h = Header::new();
        h.set("OBJECT", "NGC 7000 <North America> & \"friends\"", Some("target"));
        h.set("EXPTIME", 120.0, None);
        h.add_history("integrated 42 frames");
        for format in [SampleFormat::U8, SampleFormat::U16, SampleFormat::U32, SampleFormat::F32, SampleFormat::F64] {
            for comp in [Compression::None, Compression::Zlib, Compression::Lz4] {
                let mut buf = Vec::new();
                write(&mut buf, &img, &h, format, comp).unwrap();
                let back = read(&buf).unwrap();
                assert_eq!(back.sample_format, format);
                let tol = format.full_scale().map_or(0.0, |fs| 0.5 / fs) as f32 + 1e-7;
                for (a, b) in img.data().iter().zip(back.image.data()) {
                    assert!((a - b).abs() <= tol, "{format:?}/{comp:?}: {a} vs {b}");
                }
                assert_eq!(back.header.get_str("OBJECT"), h.get_str("OBJECT"));
                assert_eq!(back.header.get_f64("EXPTIME"), Some(120.0));
                assert_eq!(back.header.history().collect::<Vec<_>>(), ["integrated 42 frames"]);
            }
        }
    }

    #[test]
    fn cfa_element_written_and_read() {
        let mut h = Header::new();
        h.set("BAYERPAT", "GRBG", None);
        let mut buf = Vec::new();
        write(&mut buf, &ramp(4, 4, 1), &h, SampleFormat::U16, Compression::None).unwrap();
        let text = String::from_utf8_lossy(&buf[..ALIGN]);
        assert!(text.contains(r#"<ColorFilterArray pattern="GRBG""#));
        assert_eq!(read(&buf).unwrap().header.get_str("BAYERPAT"), Some("GRBG"));
    }

    #[test]
    fn large_header_moves_data_block() {
        let mut h = Header::new();
        for i in 0..200 {
            h.set(&format!("K{i}"), format!("value number {i}"), Some("a comment to make this long"));
        }
        let mut buf = Vec::new();
        write(&mut buf, &ramp(3, 3, 1), &h, SampleFormat::F32, Compression::None).unwrap();
        let back = read(&buf).unwrap();
        assert_eq!(back.header.get_str("K199"), Some("value number 199"));
        assert_eq!(back.image, ramp(3, 3, 1));
    }

    /// A file as another writer might produce it: interleaved, big-endian, CFA only in the element.
    #[test]
    fn reads_interleaved_big_endian() {
        let pixels: [u16; 6] = [1, 2, 3, 4, 5, 6]; // (R,G,B) for two pixels
        let data: Vec<u8> = pixels.iter().flat_map(|v| v.to_be_bytes()).collect();
        let xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><xisf version="1.0" xmlns="http://www.pixinsight.com/xisf"><Image geometry="2:1:3" sampleFormat="UInt16" colorSpace="RGB" pixelStorage="Normal" byteOrder="big" location="attachment:512:{}"><FITSKeyword name="OBJECT" value="'M31'" comment=""/><FITSKeyword name="COMMENT" value="" comment="hello"/></Image></xisf>"#,
            data.len()
        );
        let mut bytes = Vec::new();
        bytes.extend_from_slice(SIGNATURE);
        bytes.extend((xml.len() as u32).to_le_bytes());
        bytes.extend([0; 4]);
        bytes.extend(xml.as_bytes());
        bytes.resize(512, 0);
        bytes.extend(&data);
        let f = read(&bytes).unwrap();
        let codes: Vec<u16> = f.image.data().iter().map(|v| (v * 65535.0).round() as u16).collect();
        assert_eq!(codes, [1, 4, 2, 5, 3, 6], "planar R, G, B");
        assert_eq!(f.header.get_str("OBJECT"), Some("M31"));
        assert_eq!(f.header.cards()[1].comment.as_deref(), Some("hello"));
    }

    #[test]
    fn rejects_bad_signature() {
        assert!(read(b"SIMPLE  =   T").is_err());
    }
}
