//! Web export set: downscaled sRGB JPEGs (long edge 2048 / 4096 by default) with EXIF/XMP.
//!
//! AVIF is not produced: the pure-Rust encoder (`ravif`/`rav1e`) needs NASM for acceptable
//! speed on Windows and is very slow and heavy to build without it.

use astro_core::Image;
use serde::{Deserialize, Serialize};

use crate::Result;
use crate::metadata::{ImageMetadata, embed_metadata};
use crate::resize::{ResampleFilter, fit_long_edge, resize};

/// Options for [`web_export_set`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WebExportOptions {
    /// Requested long edges, px.
    pub long_edges: Vec<usize>,
    /// JPEG quality 1–100.
    pub quality: u8,
    /// Resampling kernel.
    pub filter: ResampleFilter,
    /// Resample in linear light.
    pub linear_light: bool,
}

impl Default for WebExportOptions {
    fn default() -> Self {
        Self { long_edges: vec![2048, 4096], quality: 90, filter: ResampleFilter::Lanczos3, linear_light: true }
    }
}

/// One encoded web image.
#[derive(Clone, Debug, PartialEq)]
pub struct WebImage {
    /// The long edge that was requested.
    pub requested_long_edge: usize,
    /// Actual width, px.
    pub width: usize,
    /// Actual height, px.
    pub height: usize,
    /// JPEG bytes (with metadata when given).
    pub jpeg: Vec<u8>,
}

/// Encode a display-referred image as JPEG, optionally embedding EXIF/XMP.
pub fn encode_jpeg(img: &Image, quality: u8, meta: Option<&ImageMetadata>) -> Result<Vec<u8>> {
    let jpeg = astro_io::export::encode_jpeg_image(img, quality)?;
    match meta {
        Some(m) => embed_metadata(&jpeg, m),
        None => Ok(jpeg),
    }
}

/// Downscale (never upscale) to each requested long edge and encode. A size that would
/// duplicate an already produced native-resolution image is skipped, so a 3000 px image yields
/// a 2048 px copy and a single 3000 px copy for the 4096 request.
pub fn web_export_set(img: &Image, opts: &WebExportOptions, meta: Option<&ImageMetadata>) -> Result<Vec<WebImage>> {
    let mut edges = opts.long_edges.clone();
    edges.sort_unstable();
    edges.dedup();
    let mut out: Vec<WebImage> = Vec::new();
    for edge in edges {
        let (w, h) = fit_long_edge(img.width(), img.height(), edge);
        if out.iter().any(|o| (o.width, o.height) == (w, h)) {
            continue;
        }
        let scaled;
        let src = if (w, h) == (img.width(), img.height()) {
            img
        } else {
            scaled = resize(img, w, h, opts.filter, opts.linear_light);
            &scaled
        };
        out.push(WebImage {
            requested_long_edge: edge,
            width: w,
            height: h,
            jpeg: encode_jpeg(src, opts.quality, meta)?,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jpeg_size(j: &[u8]) -> (usize, usize) {
        // Find SOF0 and read height/width.
        let mut i = 2;
        while i + 9 < j.len() {
            let m = j[i + 1];
            let len = u16::from_be_bytes([j[i + 2], j[i + 3]]) as usize;
            if m == 0xC0 || m == 0xC2 {
                let h = u16::from_be_bytes([j[i + 5], j[i + 6]]) as usize;
                let w = u16::from_be_bytes([j[i + 7], j[i + 8]]) as usize;
                return (w, h);
            }
            i += 2 + len;
        }
        panic!("no SOF");
    }

    #[test]
    fn web_sizes_never_upscale() {
        let img = Image::from_planar(600, 300, 3, vec![0.4; 600 * 300 * 3]).unwrap();
        let opts = WebExportOptions { long_edges: vec![256, 512, 1024, 4096], ..Default::default() };
        let meta = ImageMetadata { title: "t".into(), ..Default::default() };
        let set = web_export_set(&img, &opts, Some(&meta)).unwrap();
        let sizes: Vec<(usize, usize)> = set.iter().map(|w| (w.width, w.height)).collect();
        assert_eq!(sizes, vec![(256, 128), (512, 256), (600, 300)]);
        for w in &set {
            assert_eq!(jpeg_size(&w.jpeg), (w.width, w.height));
            let (exif, xmp) = crate::metadata::read_jpeg_metadata(&w.jpeg).unwrap();
            assert!(exif.is_some() && xmp.is_some());
        }
    }
}
