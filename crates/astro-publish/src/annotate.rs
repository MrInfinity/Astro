//! Annotation overlays from a WCS and a catalog: object ellipses / markers with labels, a
//! compass (N/E) and a scale bar, as SVG and composited onto the image.

use astro_core::Image;
use astro_sky::catalog::ObjectType;
use astro_sky::{Catalog, CatalogObject, Equatorial};
use astro_solve::Wcs;
use serde::{Deserialize, Serialize};

use crate::font;
use crate::metadata::{fmt_num, xml_escape};
use crate::raster::{Canvas, Rgb, ellipse_points};
use crate::{PublishError, Result};

/// How catalog objects are labelled.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LabelStyle {
    /// Designation and common name (`M 42 (NGC 1976) - Orion Nebula`).
    #[default]
    Full,
    /// Designation only (`M 42`, `NGC 1977`).
    Short,
}

/// Options for [`annotate`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AnnotationOptions {
    /// Most objects to draw (largest / Messier first).
    pub max_objects: usize,
    /// Objects whose projected semi-major axis is below this many pixels get a marker instead
    /// of an ellipse.
    pub min_ellipse_px: f64,
    /// Font scale (integer multiple of the 5×7 font); `None` picks one from the image size.
    pub font_scale: Option<usize>,
    /// Label style.
    pub labels: LabelStyle,
    /// Object colour.
    pub color: Rgb,
    /// Compass / scale bar colour.
    pub guide_color: Rgb,
    /// Draw the N/E compass.
    pub compass: bool,
    /// Draw the scale bar.
    pub scale_bar: bool,
    /// Include catalog stars (`*`, `**`).
    pub include_stars: bool,
}

impl Default for AnnotationOptions {
    fn default() -> Self {
        Self {
            max_objects: 60,
            min_ellipse_px: 6.0,
            font_scale: None,
            labels: LabelStyle::Full,
            color: [255, 214, 102],
            guide_color: [220, 226, 235],
            compass: true,
            scale_bar: true,
            include_stars: false,
        }
    }
}

/// Shape drawn for an object.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Shape {
    /// Ellipse with semi-axes in pixels, rotated `angle_deg` from +x towards +y.
    Ellipse {
        /// Semi-major axis, px.
        rx: f64,
        /// Semi-minor axis, px.
        ry: f64,
        /// Rotation of the major axis, degrees from +x towards +y (clockwise on screen).
        angle_deg: f64,
    },
    /// Reticle marker (four ticks around the position) of the given radius.
    Marker {
        /// Radius, px.
        radius: f64,
    },
}

impl Shape {
    fn radius(&self) -> f64 {
        match *self {
            Shape::Ellipse { rx, ry, .. } => rx.max(ry),
            Shape::Marker { radius } => radius,
        }
    }

    /// Half-width and half-height of the shape's axis-aligned bounding box.
    fn extent(&self) -> (f64, f64) {
        match *self {
            Shape::Ellipse { rx, ry, angle_deg } => {
                let (sn, cs) = angle_deg.to_radians().sin_cos();
                ((rx * cs).hypot(ry * sn), (rx * sn).hypot(ry * cs))
            }
            Shape::Marker { radius } => (radius, radius),
        }
    }
}

/// An axis-aligned box in pixels.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    /// Left.
    pub x: f64,
    /// Top.
    pub y: f64,
    /// Width.
    pub w: f64,
    /// Height.
    pub h: f64,
}

impl Rect {
    fn overlap(&self, o: &Rect) -> f64 {
        let dx = (self.x + self.w).min(o.x + o.w) - self.x.max(o.x);
        let dy = (self.y + self.h).min(o.y + o.h) - self.y.max(o.y);
        if dx > 0.0 && dy > 0.0 { dx * dy } else { 0.0 }
    }
}

/// One annotated catalog object.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AnnotatedObject {
    /// Catalog designation.
    pub name: String,
    /// Label text as drawn.
    pub label: String,
    /// Pixel position (0-based, x right, y down).
    pub x: f64,
    /// Pixel position.
    pub y: f64,
    /// J2000 right ascension, degrees.
    pub ra_deg: f64,
    /// J2000 declination, degrees.
    pub dec_deg: f64,
    /// Outline.
    pub shape: Shape,
    /// Where the label was placed (top-left of the text).
    pub label_box: Rect,
}

/// N/E compass.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Compass {
    /// Arrow origin, px.
    pub origin: (f64, f64),
    /// Unit vector towards north on the image.
    pub north: (f64, f64),
    /// Unit vector towards east on the image.
    pub east: (f64, f64),
    /// Arrow length, px.
    pub length: f64,
}

/// Scale bar.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ScaleBar {
    /// Left end, px.
    pub start: (f64, f64),
    /// Length, px.
    pub length_px: f64,
    /// Angular length, arcminutes.
    pub arcmin: f64,
    /// Label (`10'`, `1°`).
    pub label: String,
}

/// A complete overlay for a `width × height` image.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Annotation {
    /// Image width, px.
    pub width: usize,
    /// Image height, px.
    pub height: usize,
    /// Font scale used for labels.
    pub font_scale: usize,
    /// Stroke width, px.
    pub stroke: f64,
    /// Object colour.
    pub color: Rgb,
    /// Compass / scale bar colour.
    pub guide_color: Rgb,
    /// Objects, in drawing priority order.
    pub objects: Vec<AnnotatedObject>,
    /// Compass, if drawn.
    pub compass: Option<Compass>,
    /// Scale bar, if drawn.
    pub scale_bar: Option<ScaleBar>,
}

/// The WCS for the same image resampled by `factor` (`new = old × factor`), e.g. to annotate
/// a downscaled web copy. SIP coefficients are rescaled accordingly.
pub fn scale_wcs(wcs: &Wcs, factor: f64) -> Wcs {
    let f = factor;
    let mut w = wcs.clone();
    for k in 0..2 {
        // 0-based pixel centres map as x' = (x + 0.5)·f − 0.5; CRPIX is 1-based.
        w.crpix[k] = (wcs.crpix[k] - 0.5) * f + 0.5;
    }
    for r in &mut w.cd {
        for v in r.iter_mut() {
            *v /= f;
        }
    }
    if let Some(sip) = &mut w.sip {
        for terms in [&mut sip.a, &mut sip.b, &mut sip.ap, &mut sip.bp] {
            for t in terms.iter_mut() {
                t.2 *= f.powi(1 - (t.0 + t.1) as i32);
            }
        }
    }
    w
}

/// Destination of a great-circle offset of `dist_deg` at position angle `pa_deg` (east of north).
fn offset(ra: f64, dec: f64, pa_deg: f64, dist_deg: f64) -> (f64, f64) {
    let (d1, a1) = (dec.to_radians(), ra.to_radians());
    let (pa, d) = (pa_deg.to_radians(), dist_deg.to_radians());
    let d2 = (d1.sin() * d.cos() + d1.cos() * d.sin() * pa.cos()).asin();
    let a2 = a1 + (pa.sin() * d.sin() * d1.cos()).atan2(d.cos() - d1.sin() * d2.sin());
    (a2.to_degrees().rem_euclid(360.0), d2.to_degrees())
}

/// Unit pixel vector of the direction at position angle `pa` from a pixel.
fn direction(wcs: &Wcs, x: f64, y: f64, pa: f64, step_deg: f64) -> Option<(f64, f64)> {
    let (ra, dec) = wcs.pixel_to_sky(x, y);
    let (r2, d2) = offset(ra, dec, pa, step_deg);
    let (x2, y2) = wcs.sky_to_pixel(r2, d2)?;
    let (dx, dy) = (x2 - x, y2 - y);
    let n = (dx * dx + dy * dy).sqrt();
    (n > 0.0).then(|| (dx / n, dy / n))
}

fn short_label(o: &CatalogObject) -> String {
    let full = o.label();
    match o.messier {
        Some(m) => format!("M {m}"),
        None => full.split(" — ").next().unwrap_or(&full).to_string(),
    }
}

/// Pick a font scale suited to the image size: labels stay readable when the image is shown
/// scaled down to a phone screen (about 1/40 of the short side tall).
pub fn auto_font_scale(width: usize, height: usize) -> usize {
    ((width.min(height) as f64 / 300.0).round() as usize).clamp(1, 16)
}

/// Annotate a `width × height` image with WCS `wcs` from `catalog`.
pub fn annotate(wcs: &Wcs, width: usize, height: usize, catalog: &Catalog, opts: &AnnotationOptions) -> Annotation {
    let summary = wcs.summary(width, height);
    let scale_arcsec = summary.scale_arcsec.max(1e-6);
    let font_scale = opts.font_scale.unwrap_or_else(|| auto_font_scale(width, height)).max(1);
    let stroke = (font_scale as f64 * 0.75).max(1.0);
    let (wf, hf) = (width as f64, height as f64);
    let marker = (wf.min(hf) / 120.0).max(8.0);

    // Candidates: a cone covering the frame plus room for large objects whose centres are just
    // outside it.
    let radius = 0.5 * (summary.width_deg.powi(2) + summary.height_deg.powi(2)).sqrt() * 1.5 + 0.1;
    let center = Equatorial::new(summary.ra_deg, summary.dec_deg);
    let mut found: Vec<(&CatalogObject, f64, f64, Shape)> = Vec::new();
    for (o, _) in catalog.cone(center, radius) {
        if matches!(o.kind, ObjectType::Duplicate | ObjectType::NonExistent) {
            continue;
        }
        if !opts.include_stars && matches!(o.kind, ObjectType::Star | ObjectType::DoubleStar) {
            continue;
        }
        let (ra, dec) = (o.position.ra_deg, o.position.dec_deg);
        let Some((x, y)) = wcs.sky_to_pixel(ra, dec) else { continue };
        let shape = match o.major_axis_arcmin.filter(|&m| m > 0.0) {
            Some(major) => {
                let semi = major / 120.0;
                let pa = o.position_angle_deg.unwrap_or(0.0);
                let (r2, d2) = offset(ra, dec, pa, semi);
                match wcs.sky_to_pixel(r2, d2) {
                    Some((x2, y2)) => {
                        let rx = ((x2 - x).powi(2) + (y2 - y).powi(2)).sqrt();
                        let ry = rx * o.minor_axis_arcmin.filter(|&m| m > 0.0).map_or(1.0, |m| (m / major).min(1.0));
                        let angle_deg =
                            if o.position_angle_deg.is_some() { (y2 - y).atan2(x2 - x).to_degrees() } else { 0.0 };
                        if rx < opts.min_ellipse_px {
                            Shape::Marker { radius: marker }
                        } else {
                            Shape::Ellipse { rx, ry, angle_deg }
                        }
                    }
                    None => Shape::Marker { radius: marker },
                }
            }
            None => Shape::Marker { radius: marker },
        };
        let inside = (0.0..wf).contains(&x) && (0.0..hf).contains(&y);
        let r = shape.radius();
        // Large objects centred just outside the frame still get drawn when they reach into it.
        let reaches = matches!(shape, Shape::Ellipse { .. })
            && x + r > 0.0
            && x - r < wf
            && y + r > 0.0
            && y - r < hf
            && r > 0.05 * wf.min(hf);
        if inside || reaches {
            found.push((o, x, y, shape));
        }
    }
    // Priority: Messier first, then larger objects, then brighter.
    found.sort_by(|a, b| {
        let key =
            |o: &CatalogObject, s: &Shape| (o.messier.is_none(), -s.radius(), o.v_mag.or(o.b_mag).unwrap_or(99.0));
        let (ka, kb) = (key(a.0, &a.3), key(b.0, &b.3));
        ka.0.cmp(&kb.0).then(ka.1.total_cmp(&kb.1)).then(ka.2.total_cmp(&kb.2))
    });
    found.truncate(opts.max_objects);

    let margin = (font_scale * 6) as f64;
    let compass = opts.compass.then(|| {
        let length = (wf.min(hf) * 0.07).max(24.0);
        let origin = (
            margin + length + 2.0 * font::text_height(font_scale) as f64,
            margin + length + 2.0 * font::text_height(font_scale) as f64,
        );
        let step = (length * scale_arcsec / 3600.0).max(1e-4);
        let north = direction(wcs, origin.0, origin.1, 0.0, step).unwrap_or((0.0, -1.0));
        let east = direction(wcs, origin.0, origin.1, 90.0, step).unwrap_or((-1.0, 0.0));
        Compass { origin, north, east, length }
    });
    let scale_bar = opts.scale_bar.then(|| {
        let target_arcmin = wf / 5.0 * scale_arcsec / 60.0;
        let nice =
            [0.25, 0.5, 1.0, 2.0, 3.0, 5.0, 10.0, 15.0, 20.0, 30.0, 45.0, 60.0, 90.0, 120.0, 180.0, 300.0, 600.0];
        let arcmin = nice.iter().copied().rfind(|&n| n <= target_arcmin).unwrap_or(nice[0]);
        let length_px = arcmin * 60.0 / scale_arcsec;
        let label = if arcmin >= 60.0 {
            format!("{}°", fmt_num(arcmin / 60.0, 2))
        } else {
            format!("{}'", fmt_num(arcmin, 2))
        };
        ScaleBar { start: (wf - margin - length_px, hf - margin), length_px, arcmin, label }
    });

    // Greedy label placement around each shape, avoiding earlier labels and the guides.
    let th = font::text_height(font_scale) as f64;
    let mut placed: Vec<Rect> = Vec::new();
    if let Some(c) = &compass {
        let r = c.length + 2.0 * th;
        placed.push(Rect { x: c.origin.0 - r, y: c.origin.1 - r, w: 2.0 * r, h: 2.0 * r });
    }
    if let Some(s) = &scale_bar {
        placed.push(Rect { x: s.start.0 - th, y: s.start.1 - 3.0 * th, w: s.length_px + 2.0 * th, h: 4.0 * th });
    }
    let gap = (3 * font_scale) as f64 + stroke;
    // Small shapes are obstacles for other objects' labels (large ellipses are not, or every
    // label inside a big galaxy would be pushed away).
    let shape_boxes: Vec<Option<Rect>> = found
        .iter()
        .map(|(_, x, y, s)| {
            let (hx, hy) = s.extent();
            let (hx, hy) = (hx + stroke, hy + stroke);
            (hx.max(hy) <= 4.0 * th).then_some(Rect { x: x - hx, y: y - hy, w: 2.0 * hx, h: 2.0 * hy })
        })
        .collect();
    let mut objects = Vec::new();
    for (idx, (o, x, y, shape)) in found.into_iter().enumerate() {
        let mut label = font::sanitize(&match opts.labels {
            LabelStyle::Full => o.label(),
            LabelStyle::Short => short_label(o),
        });
        // A full label wider than 40% of the image falls back to the short form.
        if font::text_width(&label, font_scale) as f64 > 0.4 * wf {
            label = font::sanitize(&short_label(o));
        }
        let tw = font::text_width(&label, font_scale) as f64;
        // Place against the shape's real outline: a wide, flat ellipse is not as tall as it is wide.
        let (hx, hy) = shape.extent();
        let (dx, dy) = (hx * std::f64::consts::FRAC_1_SQRT_2, hy * std::f64::consts::FRAC_1_SQRT_2);
        let mut candidates = vec![
            (x + hx + gap, y - th / 2.0),
            (x - hx - gap - tw, y - th / 2.0),
            (x - tw / 2.0, y - hy - gap - th),
            (x - tw / 2.0, y + hy + gap),
            (x + dx + gap, y - dy - gap - th),
            (x + dx + gap, y + dy + gap),
            (x - dx - gap - tw, y - dy - gap - th),
            (x - dx - gap - tw, y + dy + gap),
        ];
        if hy > 3.0 * th {
            candidates.push((x - tw / 2.0, y - hy + gap));
            candidates.push((x - tw / 2.0, y + hy - gap - th));
        }
        let mut best: Option<(f64, Rect)> = None;
        for (cx, cy) in candidates {
            let rect =
                Rect { x: cx.clamp(0.0, (wf - tw).max(0.0)), y: cy.clamp(0.0, (hf - th).max(0.0)), w: tw, h: th };
            let shifted = (rect.x - cx).abs() + (rect.y - cy).abs();
            let shapes: f64 = shape_boxes
                .iter()
                .enumerate()
                .filter(|&(j, _)| j != idx)
                .filter_map(|(_, b)| b.as_ref())
                .map(|b| b.overlap(&rect))
                .sum();
            let cost: f64 = placed.iter().map(|p| p.overlap(&rect)).sum::<f64>() + shapes + shifted * th * 0.5;
            if best.as_ref().is_none_or(|(c, _)| cost < *c) {
                best = Some((cost, rect));
            }
            if cost == 0.0 {
                break;
            }
        }
        let (_, label_box) = best.expect("at least one candidate");
        placed.push(label_box);
        objects.push(AnnotatedObject {
            name: o.name.clone(),
            label,
            x,
            y,
            ra_deg: o.position.ra_deg,
            dec_deg: o.position.dec_deg,
            shape,
            label_box,
        });
    }
    Annotation {
        width,
        height,
        font_scale,
        stroke,
        color: opts.color,
        guide_color: opts.guide_color,
        objects,
        compass,
        scale_bar,
    }
}

fn hex(c: Rgb) -> String {
    format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2])
}

fn marker_ticks(x: f64, y: f64, r: f64) -> [((f64, f64), (f64, f64)); 4] {
    let (inner, outer) = (r * 0.45, r);
    [
        ((x - outer, y), (x - inner, y)),
        ((x + inner, y), (x + outer, y)),
        ((x, y - outer), (x, y - inner)),
        ((x, y + inner), (x, y + outer)),
    ]
}

fn arrow_head(origin: (f64, f64), dir: (f64, f64), len: f64) -> [(f64, f64); 3] {
    let tip = (origin.0 + dir.0 * len, origin.1 + dir.1 * len);
    let head = len * 0.18;
    let back = (tip.0 - dir.0 * head, tip.1 - dir.1 * head);
    let perp = (-dir.1 * head * 0.5, dir.0 * head * 0.5);
    [tip, (back.0 + perp.0, back.1 + perp.1), (back.0 - perp.0, back.1 - perp.1)]
}

fn compass_label_pos(c: &Compass, dir: (f64, f64), th: f64, tw: f64) -> (f64, f64) {
    let d = c.length + th;
    (c.origin.0 + dir.0 * d - tw / 2.0, c.origin.1 + dir.1 * d - th / 2.0)
}

impl Annotation {
    /// The overlay as a standalone SVG sized to the image (transparent background).
    pub fn to_svg(&self) -> String {
        let (w, h) = (self.width, self.height);
        let col = hex(self.color);
        let guide = hex(self.guide_color);
        let fs = 10 * self.font_scale;
        let sw = fmt_num(self.stroke, 2);
        let mut s = format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w}\" height=\"{h}\" viewBox=\"0 0 {w} {h}\">\n\
             <g fill=\"none\" stroke-width=\"{sw}\" stroke-linecap=\"round\">\n"
        );
        let text = |s: &mut String, x: f64, y: f64, color: &str, t: &str| {
            s.push_str(&format!(
                "<text x=\"{}\" y=\"{}\" fill=\"{color}\" stroke=\"#000\" stroke-width=\"{}\" paint-order=\"stroke\" font-size=\"{fs}\" font-family=\"ui-monospace, 'DejaVu Sans Mono', Consolas, monospace\">{}</text>\n",
                fmt_num(x, 1),
                fmt_num(y + 8.0 * self.font_scale as f64, 1),
                fmt_num(self.font_scale as f64, 1),
                xml_escape(t)
            ));
        };
        for o in &self.objects {
            match o.shape {
                Shape::Ellipse { rx, ry, angle_deg } => s.push_str(&format!(
                    "<ellipse cx=\"{}\" cy=\"{}\" rx=\"{}\" ry=\"{}\" transform=\"rotate({} {} {})\" stroke=\"{col}\"/>\n",
                    fmt_num(o.x, 2),
                    fmt_num(o.y, 2),
                    fmt_num(rx, 2),
                    fmt_num(ry, 2),
                    fmt_num(angle_deg, 2),
                    fmt_num(o.x, 2),
                    fmt_num(o.y, 2)
                )),
                Shape::Marker { radius } => {
                    for (a, b) in marker_ticks(o.x, o.y, radius) {
                        s.push_str(&format!(
                            "<line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"{col}\"/>\n",
                            fmt_num(a.0, 2),
                            fmt_num(a.1, 2),
                            fmt_num(b.0, 2),
                            fmt_num(b.1, 2)
                        ));
                    }
                }
            }
        }
        if let Some(c) = &self.compass {
            for dir in [c.north, c.east] {
                let tip = (c.origin.0 + dir.0 * c.length, c.origin.1 + dir.1 * c.length);
                let [t, l, r] = arrow_head(c.origin, dir, c.length);
                s.push_str(&format!(
                    "<line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"{guide}\"/>\n<polygon points=\"{},{} {},{} {},{}\" fill=\"{guide}\"/>\n",
                    fmt_num(c.origin.0, 2),
                    fmt_num(c.origin.1, 2),
                    fmt_num(tip.0, 2),
                    fmt_num(tip.1, 2),
                    fmt_num(t.0, 2),
                    fmt_num(t.1, 2),
                    fmt_num(l.0, 2),
                    fmt_num(l.1, 2),
                    fmt_num(r.0, 2),
                    fmt_num(r.1, 2)
                ));
            }
        }
        if let Some(b) = &self.scale_bar {
            let (x0, y0) = b.start;
            let x1 = x0 + b.length_px;
            let tick = font::text_height(self.font_scale) as f64 * 0.6;
            s.push_str(&format!(
                "<polyline points=\"{},{} {},{} {},{} {},{}\" stroke=\"{guide}\"/>\n",
                fmt_num(x0, 2),
                fmt_num(y0 - tick, 2),
                fmt_num(x0, 2),
                fmt_num(y0, 2),
                fmt_num(x1, 2),
                fmt_num(y0, 2),
                fmt_num(x1, 2),
                fmt_num(y0 - tick, 2)
            ));
        }
        s.push_str("</g>\n<g>\n");
        let th = font::text_height(self.font_scale) as f64;
        for o in &self.objects {
            text(&mut s, o.label_box.x, o.label_box.y, &col, &o.label);
        }
        if let Some(c) = &self.compass {
            for (dir, t) in [(c.north, "N"), (c.east, "E")] {
                let tw = font::text_width(t, self.font_scale) as f64;
                let (x, y) = compass_label_pos(c, dir, th, tw);
                text(&mut s, x, y, &guide, t);
            }
        }
        if let Some(b) = &self.scale_bar {
            let tw = font::text_width(&b.label, self.font_scale) as f64;
            text(&mut s, b.start.0 + (b.length_px - tw) / 2.0, b.start.1 - 2.0 * th, &guide, &b.label);
        }
        s.push_str("</g>\n</svg>\n");
        s
    }

    /// Draw the overlay onto a canvas of the same size.
    pub fn draw(&self, c: &mut Canvas) {
        let sw = self.stroke;
        let shadow = [0, 0, 0];
        for o in &self.objects {
            match o.shape {
                Shape::Ellipse { rx, ry, angle_deg } => {
                    let pts = ellipse_points((o.x, o.y), rx, ry, angle_deg.to_radians());
                    c.polyline(&pts, true, sw, self.color);
                }
                Shape::Marker { radius } => {
                    for (a, b) in marker_ticks(o.x, o.y, radius) {
                        c.line(a, b, sw, self.color);
                    }
                }
            }
        }
        let th = font::text_height(self.font_scale) as f64;
        if let Some(cp) = &self.compass {
            for (dir, t) in [(cp.north, "N"), (cp.east, "E")] {
                let tip = (cp.origin.0 + dir.0 * cp.length, cp.origin.1 + dir.1 * cp.length);
                c.line((cp.origin.0 + 1.0, cp.origin.1 + 1.0), (tip.0 + 1.0, tip.1 + 1.0), sw, shadow);
                c.line(cp.origin, tip, sw, self.guide_color);
                let [t0, l, r] = arrow_head(cp.origin, dir, cp.length);
                c.polyline(&[l, t0, r], false, sw, self.guide_color);
                let tw = font::text_width(t, self.font_scale) as f64;
                let (x, y) = compass_label_pos(cp, dir, th, tw);
                c.text_shadowed(t, x.round() as i64, y.round() as i64, self.font_scale, self.guide_color);
            }
        }
        if let Some(b) = &self.scale_bar {
            let (x0, y0) = b.start;
            let x1 = x0 + b.length_px;
            let tick = th * 0.6;
            let pts = [(x0, y0 - tick), (x0, y0), (x1, y0), (x1, y0 - tick)];
            c.polyline(&pts.map(|p| (p.0 + 1.0, p.1 + 1.0)), false, sw, shadow);
            c.polyline(&pts, false, sw, self.guide_color);
            let tw = font::text_width(&b.label, self.font_scale) as f64;
            let lx = x0 + (b.length_px - tw) / 2.0;
            c.text_shadowed(
                &b.label,
                lx.round() as i64,
                (y0 - 2.0 * th).round() as i64,
                self.font_scale,
                self.guide_color,
            );
        }
        for o in &self.objects {
            c.text_shadowed(
                &o.label,
                o.label_box.x.round() as i64,
                o.label_box.y.round() as i64,
                self.font_scale,
                self.color,
            );
        }
    }

    /// Composite the overlay onto a display-referred image (same size as the annotation).
    pub fn composite(&self, img: &Image) -> Result<Canvas> {
        if (img.width(), img.height()) != (self.width, self.height) {
            return Err(PublishError::Invalid(format!(
                "annotation is {}×{} but the image is {}×{}",
                self.width,
                self.height,
                img.width(),
                img.height()
            )));
        }
        let mut c = Canvas::from_image(img)?;
        self.draw(&mut c);
        Ok(c)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CATALOG: &str = "Name;Type;RA;Dec;Const;MajAx;MinAx;PosAng;B-Mag;V-Mag;M;Common names\n\
        NGC1976;Cl+N;05:35:16.50;-05:23:23.0;Ori;20.0;15.0;30;;4.0;042;Orion Nebula\n\
        NGC1977;Neb;05:35:16.00;-04:49:12.0;Ori;5.0;;;;;;Running Man Nebula\n\
        NGC1980;OCl;05:35:24.00;-05:54:54.0;Ori;;;;;2.5;;\n\
        NGC1999;RfN;05:36:25.40;-06:42:57.0;Ori;2.0;2.0;;;;;\n\
        NGC0224;G;00:42:44.3;+41:16:09;And;178.0;63.0;35;;3.4;031;Andromeda Galaxy\n";

    fn setup() -> (Wcs, Catalog) {
        // 2 arcsec/px, 1200 × 900 → 40' × 30' centred on M 42, north up.
        let ra = 83.81875;
        let dec = -5.3897;
        (Wcs::simple(ra, dec, 599.5, 449.5, 2.0, 0.0), Catalog::parse_str(CATALOG).unwrap())
    }

    #[test]
    fn projects_known_objects() {
        let (wcs, cat) = setup();
        let ann = annotate(&wcs, 1200, 900, &cat, &AnnotationOptions::default());
        let names: Vec<&str> = ann.objects.iter().map(|o| o.name.as_str()).collect();
        // M 42 at the centre; with a 15' half-height NGC 1977 (34' north) and NGC 1980 (31'
        // south) are outside, NGC 1999 is farther out and M 31 is elsewhere on the sky.
        assert!(names.contains(&"NGC1976"), "{names:?}");
        assert!(!names.contains(&"NGC0224"));
        assert!(!names.contains(&"NGC1999"));
        assert!(!names.contains(&"NGC1980"));
        let m42 = &ann.objects[0];
        assert_eq!(m42.name, "NGC1976");
        assert!((m42.x - 599.5).abs() < 5.0 && (m42.y - 449.5).abs() < 5.0, "{} {}", m42.x, m42.y);
        match m42.shape {
            Shape::Ellipse { rx, ry, angle_deg } => {
                // 10' semi-major at 2"/px = 300 px; 7.5' semi-minor = 225 px.
                assert!((rx - 300.0).abs() < 2.0, "{rx}");
                assert!((ry - 225.0).abs() < 2.0, "{ry}");
                // PA 30° east of north with north up, east left: the major axis points up-left,
                // i.e. angle −120° from +x (y down).
                assert!((angle_deg - -120.0).abs() < 1.0, "{angle_deg}");
            }
            ref s => panic!("expected ellipse, got {s:?}"),
        }
        // At the automatic font size the full label would span over 40% of this 1200 px image,
        // so the short form is used.
        assert_eq!(m42.label, "M 42");
        let small = annotate(&wcs, 1200, 900, &cat, &AnnotationOptions { font_scale: Some(2), ..Default::default() });
        assert!(small.objects[0].label.starts_with("M 42 (NGC 1976) - Orion Nebula"), "{}", small.objects[0].label);
        let c = ann.compass.unwrap();
        assert!((c.north.0).abs() < 1e-3 && (c.north.1 + 1.0).abs() < 1e-3, "{:?}", c.north);
        assert!((c.east.0 + 1.0).abs() < 1e-3, "{:?}", c.east);
        let b = ann.scale_bar.unwrap();
        // Width 40' → target 8' → 5'.
        assert_eq!(b.arcmin, 5.0);
        assert!((b.length_px - 150.0).abs() < 1e-6);
        assert_eq!(b.label, "5'");
    }

    #[test]
    fn wider_field_includes_more_and_labels_do_not_collide() {
        let (wcs, cat) = setup();
        // 12"/px over 1200 × 900 → 4° × 3°.
        let wcs = scale_wcs(&wcs, 1.0 / 6.0);
        let wcs = Wcs { crpix: [600.5, 450.5], ..wcs };
        let ann = annotate(&wcs, 1200, 900, &cat, &AnnotationOptions { font_scale: Some(2), ..Default::default() });
        let names: Vec<&str> = ann.objects.iter().map(|o| o.name.as_str()).collect();
        for n in ["NGC1976", "NGC1977", "NGC1980", "NGC1999"] {
            assert!(names.contains(&n), "{n} missing from {names:?}");
        }
        assert!(ann.objects.iter().any(|o| matches!(o.shape, Shape::Marker { .. })));
        for (i, a) in ann.objects.iter().enumerate() {
            for b in &ann.objects[i + 1..] {
                assert_eq!(a.label_box.overlap(&b.label_box), 0.0, "{} / {}", a.label, b.label);
            }
        }
        let svg = ann.to_svg();
        assert!(svg.contains("<ellipse") && svg.contains(">N</text>") && svg.contains("Running Man Nebula"));
        assert!(svg.contains("width=\"1200\" height=\"900\""));
        let img = Image::from_planar(1200, 900, 1, vec![0.05; 1200 * 900]).unwrap();
        let canvas = ann.composite(&img).unwrap();
        let bg = canvas.get(0, 899);
        let changed = canvas.rgb.chunks(3).filter(|p| *p != bg).count();
        assert!(changed > 2000, "{changed}");
        assert!(ann.composite(&Image::new(10, 10, 3)).is_err());
    }

    #[test]
    fn scale_wcs_round_trip() {
        let (wcs, _) = setup();
        let half = scale_wcs(&wcs, 0.5);
        let (ra, dec) = wcs.pixel_to_sky(100.0, 200.0);
        let (x, y) = half.sky_to_pixel(ra, dec).unwrap();
        assert!((x - ((100.0 + 0.5) * 0.5 - 0.5)).abs() < 1e-6);
        assert!((y - ((200.0 + 0.5) * 0.5 - 0.5)).abs() < 1e-6);
    }
}
