//! Display exports: JPEG previews, and JPEG / PNG (8/16-bit) / TIFF (8/16-bit, 32-bit float).

use astro_core::preview::Preview;

use crate::{IoError, Result};

/// Encode an 8-bit RGB preview as baseline JPEG.
pub fn encode_jpeg(preview: &Preview, quality: u8) -> Result<Vec<u8>> {
    let (w, h) = (u16::try_from(preview.width), u16::try_from(preview.height));
    let (Ok(w), Ok(h)) = (w, h) else {
        return Err(IoError::Unsupported("JPEG dimensions are limited to 65535 pixels".into()));
    };
    let mut out = Vec::new();
    jpeg_encoder::Encoder::new(&mut out, quality.clamp(1, 100))
        .encode(&preview.rgb, w, h, jpeg_encoder::ColorType::Rgb)
        .map_err(|e| IoError::Unsupported(format!("JPEG encoding failed: {e}")))?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jpeg_has_markers() {
        let p = Preview { width: 8, height: 4, rgb: vec![128; 8 * 4 * 3] };
        let jpg = encode_jpeg(&p, 90).unwrap();
        assert_eq!(&jpg[..2], &[0xFF, 0xD8]);
        assert_eq!(&jpg[jpg.len() - 2..], &[0xFF, 0xD9]);
    }
}

/// Bit depth for display exports.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportDepth {
    U8,
    #[default]
    U16,
    /// 32-bit float (TIFF only).
    F32,
}

/// Interleave a display-referred image (values clamped to [0, 1], 1 or 3 channels).
fn interleave(img: &astro_core::Image) -> Result<(usize, Vec<f32>)> {
    let c = img.channels();
    if c != 1 && c != 3 {
        return Err(IoError::Unsupported(format!("cannot export {c}-channel images")));
    }
    let n = img.width() * img.height();
    let mut out = vec![0f32; n * c];
    for ch in 0..c {
        let plane = img.plane(ch);
        for (i, v) in plane.iter().enumerate() {
            out[i * c + ch] = if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 };
        }
    }
    Ok((c, out))
}

/// Encode a display-referred (already stretched) image as PNG, 8- or 16-bit.
pub fn encode_png(img: &astro_core::Image, depth: ExportDepth) -> Result<Vec<u8>> {
    let (c, data) = interleave(img)?;
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, img.width() as u32, img.height() as u32);
        enc.set_color(if c == 3 { png::ColorType::Rgb } else { png::ColorType::Grayscale });
        enc.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
        let err = |e: png::EncodingError| IoError::Unsupported(format!("PNG encoding failed: {e}"));
        let bytes: Vec<u8> = match depth {
            ExportDepth::U8 => {
                enc.set_depth(png::BitDepth::Eight);
                data.iter().map(|v| (v * 255.0).round() as u8).collect()
            }
            ExportDepth::U16 | ExportDepth::F32 => {
                enc.set_depth(png::BitDepth::Sixteen);
                data.iter().flat_map(|v| ((v * 65535.0).round() as u16).to_be_bytes()).collect()
            }
        };
        let mut w = enc.write_header().map_err(err)?;
        w.write_image_data(&bytes).map_err(err)?;
    }
    Ok(out)
}

/// Encode as TIFF (8/16-bit integer or 32-bit float; float keeps linear data unclamped).
pub fn encode_tiff(img: &astro_core::Image, depth: ExportDepth) -> Result<Vec<u8>> {
    use tiff::encoder::{TiffEncoder, colortype};
    let mut cursor = std::io::Cursor::new(Vec::new());
    let (w, h) = (img.width() as u32, img.height() as u32);
    let err = |e: tiff::TiffError| IoError::Unsupported(format!("TIFF encoding failed: {e}"));
    let mut enc = TiffEncoder::new(&mut cursor).map_err(err)?;
    let c = img.channels();
    match depth {
        ExportDepth::F32 => {
            if c != 1 && c != 3 {
                return Err(IoError::Unsupported(format!("cannot export {c}-channel images")));
            }
            let n = img.width() * img.height();
            let mut data = vec![0f32; n * c];
            for ch in 0..c {
                for (i, v) in img.plane(ch).iter().enumerate() {
                    data[i * c + ch] = *v;
                }
            }
            if c == 3 {
                enc.write_image::<colortype::RGB32Float>(w, h, &data).map_err(err)?;
            } else {
                enc.write_image::<colortype::Gray32Float>(w, h, &data).map_err(err)?;
            }
        }
        ExportDepth::U16 => {
            let (c, data) = interleave(img)?;
            let d: Vec<u16> = data.iter().map(|v| (v * 65535.0).round() as u16).collect();
            if c == 3 {
                enc.write_image::<colortype::RGB16>(w, h, &d).map_err(err)?;
            } else {
                enc.write_image::<colortype::Gray16>(w, h, &d).map_err(err)?;
            }
        }
        ExportDepth::U8 => {
            let (c, data) = interleave(img)?;
            let d: Vec<u8> = data.iter().map(|v| (v * 255.0).round() as u8).collect();
            if c == 3 {
                enc.write_image::<colortype::RGB8>(w, h, &d).map_err(err)?;
            } else {
                enc.write_image::<colortype::Gray8>(w, h, &d).map_err(err)?;
            }
        }
    }
    Ok(cursor.into_inner())
}

/// Encode a display-referred image as JPEG (8-bit; grey images are written as RGB).
pub fn encode_jpeg_image(img: &astro_core::Image, quality: u8) -> Result<Vec<u8>> {
    let (c, data) = interleave(img)?;
    let rgb: Vec<u8> = if c == 3 {
        data.iter().map(|v| (v * 255.0).round() as u8).collect()
    } else {
        data.iter().flat_map(|v| [(v * 255.0).round() as u8; 3]).collect()
    };
    encode_jpeg(&Preview { width: img.width(), height: img.height(), rgb }, quality)
}

/// Write a display export, choosing the format from the extension (`.jpg/.jpeg`, `.png`,
/// `.tif/.tiff`).
pub fn export(path: &std::path::Path, img: &astro_core::Image, depth: ExportDepth, jpeg_quality: u8) -> Result<()> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let bytes = match ext.as_str() {
        "jpg" | "jpeg" => encode_jpeg_image(img, jpeg_quality)?,
        "png" => encode_png(img, depth)?,
        "tif" | "tiff" => encode_tiff(img, depth)?,
        _ => return Err(IoError::Unsupported(format!("unknown export format .{ext}"))),
    };
    std::fs::write(path, bytes).map_err(|e| IoError::File { path: path.display().to_string(), source: e })
}

/// Whether `path` names a display export format.
pub fn is_export_format(path: &std::path::Path) -> bool {
    matches!(
        path.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).as_deref(),
        Some("jpg" | "jpeg" | "png" | "tif" | "tiff")
    )
}

/// Interleaved samples (normalized to [0, 1]) → planar image, dropping an alpha channel.
fn from_interleaved(w: usize, h: usize, ch_in: usize, samples: impl Iterator<Item = f32>) -> Result<astro_core::Image> {
    let ch = if ch_in >= 3 { 3 } else { 1 };
    let mut data = vec![0f32; ch * w * h];
    for (i, v) in samples.enumerate() {
        let (px, c) = (i / ch_in, i % ch_in);
        if c < ch && px < w * h {
            data[c * w * h + px] = v;
        }
    }
    astro_core::Image::from_planar(w, h, ch, data).map_err(|e| IoError::Unsupported(e.to_string()))
}

/// Decode a PNG (8/16-bit, grey or RGB[A]) to [0, 1] floats.
pub fn decode_png(bytes: &[u8]) -> Result<astro_core::Image> {
    let err = |e: png::DecodingError| IoError::Unsupported(format!("PNG: {e}"));
    let mut dec = png::Decoder::new(std::io::Cursor::new(bytes));
    dec.set_transformations(png::Transformations::EXPAND);
    let mut reader = dec.read_info().map_err(err)?;
    let mut buf = vec![0u8; reader.output_buffer_size().ok_or_else(|| IoError::Unsupported("PNG too large".into()))?];
    let info = reader.next_frame(&mut buf).map_err(err)?;
    let (w, h) = (info.width as usize, info.height as usize);
    let ch = info.color_type.samples();
    let buf = &buf[..info.buffer_size()];
    match info.bit_depth {
        png::BitDepth::Sixteen => from_interleaved(
            w,
            h,
            ch,
            buf.as_chunks::<2>().0.iter().map(|b| f32::from(u16::from_be_bytes(*b)) / 65535.0),
        ),
        _ => from_interleaved(w, h, ch, buf.iter().map(|&b| f32::from(b) / 255.0)),
    }
}

/// Decode an uncompressed TIFF (8/16-bit integer or 32-bit float, grey or RGB[A]).
pub fn decode_tiff(bytes: &[u8]) -> Result<astro_core::Image> {
    use tiff::decoder::{Decoder, DecodingResult};
    let err = |e: tiff::TiffError| IoError::Unsupported(format!("TIFF: {e}"));
    let mut dec = Decoder::new(std::io::Cursor::new(bytes)).map_err(err)?;
    let (w, h) = dec.dimensions().map_err(err)?;
    let ch = match dec.colortype().map_err(err)? {
        tiff::ColorType::Gray(_) => 1,
        tiff::ColorType::RGB(_) => 3,
        tiff::ColorType::RGBA(_) => 4,
        other => return Err(IoError::Unsupported(format!("TIFF colour type {other:?}"))),
    };
    let (w, h) = (w as usize, h as usize);
    match dec.read_image().map_err(err)? {
        DecodingResult::U8(v) => from_interleaved(w, h, ch, v.into_iter().map(|x| f32::from(x) / 255.0)),
        DecodingResult::U16(v) => from_interleaved(w, h, ch, v.into_iter().map(|x| f32::from(x) / 65535.0)),
        DecodingResult::F32(v) => from_interleaved(w, h, ch, v.into_iter()),
        _ => Err(IoError::Unsupported("TIFF sample format".into())),
    }
}

/// Read a PNG or TIFF display export back (no header).
pub fn read_export(path: &std::path::Path) -> Result<astro_core::Image> {
    let bytes = std::fs::read(path).map_err(|e| IoError::File { path: path.display().to_string(), source: e })?;
    match path.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).as_deref() {
        Some("png") => decode_png(&bytes),
        Some("tif" | "tiff") => decode_tiff(&bytes),
        _ => Err(IoError::Unsupported(format!("{}: only PNG and TIFF can be read back", path.display()))),
    }
}

#[cfg(test)]
mod export_tests {
    use super::*;
    use astro_core::Image;

    #[test]
    fn png_and_tiff_round_trip() {
        for c in [1, 3] {
            let img = gradient(c);
            for (bytes, tol) in [
                (encode_png(&img, ExportDepth::U16).unwrap(), 1e-4),
                (encode_png(&img, ExportDepth::U8).unwrap(), 3e-3),
            ] {
                let back = decode_png(&bytes).unwrap();
                assert_eq!((back.width(), back.height(), back.channels()), (16, 8, c));
                let d = back.data().iter().zip(img.data()).map(|(a, b)| (a - b).abs()).fold(0f32, f32::max);
                assert!(d < tol, "png {c} {d}");
            }
            for depth in [ExportDepth::U16, ExportDepth::F32] {
                let back = decode_tiff(&encode_tiff(&img, depth).unwrap()).unwrap();
                assert_eq!(back.channels(), c);
                let d = back.data().iter().zip(img.data()).map(|(a, b)| (a - b).abs()).fold(0f32, f32::max);
                assert!(d < 1e-4, "tiff {c} {d}");
            }
        }
    }

    fn gradient(c: usize) -> Image {
        let (w, h) = (16, 8);
        let data: Vec<f32> = (0..c * w * h).map(|i| (i % (w * h)) as f32 / (w * h) as f32).collect();
        Image::from_planar(w, h, c, data).unwrap()
    }

    #[test]
    fn png_tiff_jpeg_round_trip_headers() {
        for c in [1, 3] {
            let img = gradient(c);
            let png = encode_png(&img, ExportDepth::U16).unwrap();
            assert_eq!(&png[1..4], b"PNG");
            let dec = png::Decoder::new(std::io::Cursor::new(png.clone()));
            let reader = dec.read_info().unwrap();
            assert_eq!(reader.info().bit_depth, png::BitDepth::Sixteen);
            for d in [ExportDepth::U8, ExportDepth::U16, ExportDepth::F32] {
                let t = encode_tiff(&img, d).unwrap();
                assert!(&t[..2] == b"II" || &t[..2] == b"MM");
            }
            let j = encode_jpeg_image(&img, 90).unwrap();
            assert_eq!(&j[..2], &[0xFF, 0xD8]);
        }
        assert!(encode_png(&Image::new(4, 4, 2), ExportDepth::U8).is_err());
    }
}
