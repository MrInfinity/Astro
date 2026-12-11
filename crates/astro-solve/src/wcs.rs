//! World coordinate system: gnomonic (TAN) projection with optional SIP distortion.
//!
//! Follows Greisen & Calabretta 2002 (A&A 395, 1061) and Calabretta & Greisen 2002 (A&A 395,
//! 1077) for the linear transform and the TAN projection, and Shupe et al. 2005 (ASP Conf. 347,
//! 491) for SIP polynomials.
//!
//! Pixel coordinates here are **0-based file pixels**: `(0, 0)` is the centre of the first pixel
//! stored in the file (FITS `CRPIX` is 1-based; the conversion is internal). astro-app writes
//! FITS top-down and flips bottom-up files on read, so for a bottom-up file the caller maps
//! `y_file = height − 1 − y_image`.

use astro_core::Header;
use serde::{Deserialize, Serialize};

/// SIP distortion polynomials: `A`/`B` forward (pixel → intermediate), `AP`/`BP` inverse.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Sip {
    pub a_order: usize,
    pub b_order: usize,
    /// `(p, q, coefficient)` for `u^p v^q`.
    pub a: Vec<(usize, usize, f64)>,
    pub b: Vec<(usize, usize, f64)>,
    pub ap: Vec<(usize, usize, f64)>,
    pub bp: Vec<(usize, usize, f64)>,
}

fn poly(terms: &[(usize, usize, f64)], u: f64, v: f64) -> f64 {
    terms.iter().map(|&(p, q, c)| c * u.powi(p as i32) * v.powi(q as i32)).sum()
}

/// A celestial TAN(-SIP) WCS.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Wcs {
    /// Reference point (degrees).
    pub crval: [f64; 2],
    /// Reference pixel, FITS 1-based.
    pub crpix: [f64; 2],
    /// Linear transform (degrees per pixel): `[[CD1_1, CD1_2], [CD2_1, CD2_2]]`.
    pub cd: [[f64; 2]; 2],
    pub sip: Option<Sip>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct WcsSummary {
    pub ra_deg: f64,
    pub dec_deg: f64,
    /// Arcseconds per pixel (geometric mean of the axes).
    pub scale_arcsec: f64,
    /// Position angle of the image's "up" direction (towards row 0), degrees east of north.
    pub rotation_deg: f64,
    /// True when the image is mirrored relative to the sky.
    pub flipped: bool,
    /// Field size (degrees).
    pub width_deg: f64,
    pub height_deg: f64,
}

impl Wcs {
    /// Simple TAN WCS centred on `(ra, dec)` at pixel `(cx, cy)` (0-based), `scale` arcsec/px, with
    /// image "up" at position angle `rotation_deg` east of north. Used for tests and simulated
    /// solving. With rotation 0, north is up and east is left (the sky as seen directly, unmirrored).
    pub fn simple(ra: f64, dec: f64, cx: f64, cy: f64, scale_arcsec: f64, rotation_deg: f64) -> Self {
        let s = scale_arcsec / 3600.0;
        let (sn, cs) = rotation_deg.to_radians().sin_cos();
        Wcs { crval: [ra, dec], crpix: [cx + 1.0, cy + 1.0], cd: [[-s * cs, -s * sn], [s * sn, -s * cs]], sip: None }
    }

    fn intermediate(&self, x: f64, y: f64) -> (f64, f64) {
        let mut u = x + 1.0 - self.crpix[0];
        let mut v = y + 1.0 - self.crpix[1];
        if let Some(s) = &self.sip {
            let (du, dv) = (poly(&s.a, u, v), poly(&s.b, u, v));
            u += du;
            v += dv;
        }
        let c = &self.cd;
        (c[0][0] * u + c[0][1] * v, c[1][0] * u + c[1][1] * v)
    }

    /// Sky position (degrees) of a 0-based file pixel.
    pub fn pixel_to_sky(&self, x: f64, y: f64) -> (f64, f64) {
        let (xi, eta) = self.intermediate(x, y);
        let (xi, eta) = (xi.to_radians(), eta.to_radians());
        let (a0, d0) = (self.crval[0].to_radians(), self.crval[1].to_radians());
        let denom = d0.cos() - eta * d0.sin();
        let ra = a0 + xi.atan2(denom);
        let dec = (d0.sin() + eta * d0.cos()).atan2((xi * xi + denom * denom).sqrt());
        (ra.to_degrees().rem_euclid(360.0), dec.to_degrees())
    }

    /// 0-based file pixel of a sky position, or `None` behind the tangent plane.
    pub fn sky_to_pixel(&self, ra: f64, dec: f64) -> Option<(f64, f64)> {
        let (a, d) = (ra.to_radians(), dec.to_radians());
        let (a0, d0) = (self.crval[0].to_radians(), self.crval[1].to_radians());
        let cosc = d0.sin() * d.sin() + d0.cos() * d.cos() * (a - a0).cos();
        if cosc <= 1e-9 {
            return None;
        }
        let xi = (d.cos() * (a - a0).sin() / cosc).to_degrees();
        let eta = ((d0.cos() * d.sin() - d0.sin() * d.cos() * (a - a0).cos()) / cosc).to_degrees();
        let c = &self.cd;
        let det = c[0][0] * c[1][1] - c[0][1] * c[1][0];
        if det.abs() < 1e-20 {
            return None;
        }
        let uu = (c[1][1] * xi - c[0][1] * eta) / det;
        let vv = (-c[1][0] * xi + c[0][0] * eta) / det;
        let (u, v) = match &self.sip {
            None => (uu, vv),
            Some(s) if !s.ap.is_empty() || !s.bp.is_empty() => (uu + poly(&s.ap, uu, vv), vv + poly(&s.bp, uu, vv)),
            Some(s) => {
                // Newton iteration on the forward polynomial.
                let (mut u, mut v) = (uu, vv);
                for _ in 0..20 {
                    let fu = u + poly(&s.a, u, v) - uu;
                    let fv = v + poly(&s.b, u, v) - vv;
                    if fu.abs() + fv.abs() < 1e-10 {
                        break;
                    }
                    let h = 1e-4;
                    let j11 = 1.0 + (poly(&s.a, u + h, v) - poly(&s.a, u - h, v)) / (2.0 * h);
                    let j12 = (poly(&s.a, u, v + h) - poly(&s.a, u, v - h)) / (2.0 * h);
                    let j21 = (poly(&s.b, u + h, v) - poly(&s.b, u - h, v)) / (2.0 * h);
                    let j22 = 1.0 + (poly(&s.b, u, v + h) - poly(&s.b, u, v - h)) / (2.0 * h);
                    let dj = j11 * j22 - j12 * j21;
                    u -= (j22 * fu - j12 * fv) / dj;
                    v -= (-j21 * fu + j11 * fv) / dj;
                }
                (u, v)
            }
        };
        Some((u + self.crpix[0] - 1.0, v + self.crpix[1] - 1.0))
    }

    /// Centre, scale, rotation and field size for a `width × height` image.
    ///
    /// Rotation is the position angle of the image's "up" direction (towards row 0 in the file),
    /// measured from north through east, in [0, 360).
    pub fn summary(&self, width: usize, height: usize) -> WcsSummary {
        let (cx, cy) = ((width as f64 - 1.0) / 2.0, (height as f64 - 1.0) / 2.0);
        let (ra, dec) = self.pixel_to_sky(cx, cy);
        let det = self.cd[0][0] * self.cd[1][1] - self.cd[0][1] * self.cd[1][0];
        let scale = det.abs().sqrt() * 3600.0;
        // Direction of "up" (−y) on the sky.
        let (ra_up, dec_up) = self.pixel_to_sky(cx, cy - 10.0);
        let pa = position_angle(ra, dec, ra_up, dec_up);
        let w_deg = separation(self.pixel_to_sky(0.0, cy), self.pixel_to_sky(width as f64 - 1.0, cy));
        let h_deg = separation(self.pixel_to_sky(cx, 0.0), self.pixel_to_sky(cx, height as f64 - 1.0));
        WcsSummary {
            ra_deg: ra,
            dec_deg: dec,
            scale_arcsec: scale,
            rotation_deg: pa.rem_euclid(360.0),
            // With rows displayed top-down, an unmirrored sky (east 90° counter-clockwise from
            // north) has det(CD) > 0; a mirrored one (e.g. through a diagonal) has det < 0.
            flipped: det < 0.0,
            width_deg: w_deg,
            height_deg: h_deg,
        }
    }

    /// Read from FITS keywords (`CRVAL`, `CRPIX`, `CD`, or `CDELT` + `PC`/`CROTA2`, and SIP).
    pub fn from_header(h: &Header) -> Option<Self> {
        let ctype1 = h.get_str("CTYPE1").unwrap_or("RA---TAN");
        if !ctype1.starts_with("RA---TAN") {
            return None;
        }
        let crval = [h.get_f64("CRVAL1")?, h.get_f64("CRVAL2")?];
        let crpix = [h.get_f64("CRPIX1")?, h.get_f64("CRPIX2")?];
        let cd = if let (Some(a), Some(d)) = (h.get_f64("CD1_1"), h.get_f64("CD2_2")) {
            [[a, h.get_f64("CD1_2").unwrap_or(0.0)], [h.get_f64("CD2_1").unwrap_or(0.0), d]]
        } else {
            let (c1, c2) = (h.get_f64("CDELT1")?, h.get_f64("CDELT2")?);
            if let Some(p11) = h.get_f64("PC1_1") {
                let p = [
                    [p11, h.get_f64("PC1_2").unwrap_or(0.0)],
                    [h.get_f64("PC2_1").unwrap_or(0.0), h.get_f64("PC2_2").unwrap_or(1.0)],
                ];
                [[c1 * p[0][0], c1 * p[0][1]], [c2 * p[1][0], c2 * p[1][1]]]
            } else {
                let r = h.get_f64("CROTA2").unwrap_or(0.0).to_radians();
                [[c1 * r.cos(), -c2 * r.sin()], [c1 * r.sin(), c2 * r.cos()]]
            }
        };
        let sip = if ctype1.ends_with("-SIP") {
            let read = |prefix: &str| -> (usize, Vec<(usize, usize, f64)>) {
                let order = h.get_i64(&format!("{prefix}_ORDER")).unwrap_or(0).max(0) as usize;
                let mut terms = Vec::new();
                for p in 0..=order {
                    for q in 0..=order - p {
                        if let Some(c) = h.get_f64(&format!("{prefix}_{p}_{q}")) {
                            terms.push((p, q, c));
                        }
                    }
                }
                (order, terms)
            };
            let (a_order, a) = read("A");
            let (b_order, b) = read("B");
            let (_, ap) = read("AP");
            let (_, bp) = read("BP");
            Some(Sip { a_order, b_order, a, b, ap, bp })
        } else {
            None
        };
        Some(Wcs { crval, crpix, cd, sip })
    }

    /// Write as FITS keywords (replacing any existing WCS cards).
    pub fn write_to(&self, h: &mut Header) {
        let sip = self.sip.as_ref();
        let suffix = if sip.is_some() { "-SIP" } else { "" };
        h.set("CTYPE1", format!("RA---TAN{suffix}").as_str(), Some("TAN (gnomonic) projection"));
        h.set("CTYPE2", format!("DEC--TAN{suffix}").as_str(), Some("TAN (gnomonic) projection"));
        h.set("EQUINOX", 2000.0, Some("Equatorial coordinates (ICRS)"));
        h.set("CRVAL1", self.crval[0], Some("RA of reference pixel (deg)"));
        h.set("CRVAL2", self.crval[1], Some("Dec of reference pixel (deg)"));
        h.set("CRPIX1", self.crpix[0], Some("Reference pixel x (1-based)"));
        h.set("CRPIX2", self.crpix[1], Some("Reference pixel y (1-based)"));
        h.set("CD1_1", self.cd[0][0], None);
        h.set("CD1_2", self.cd[0][1], None);
        h.set("CD2_1", self.cd[1][0], None);
        h.set("CD2_2", self.cd[1][1], None);
        if let Some(s) = sip {
            h.set("A_ORDER", s.a_order as i64, None);
            h.set("B_ORDER", s.b_order as i64, None);
            for (prefix, terms) in [("A", &s.a), ("B", &s.b), ("AP", &s.ap), ("BP", &s.bp)] {
                for &(p, q, c) in terms {
                    h.set(&format!("{prefix}_{p}_{q}"), c, None);
                }
            }
            if !s.ap.is_empty() {
                h.set("AP_ORDER", s.a_order as i64, None);
                h.set("BP_ORDER", s.b_order as i64, None);
            }
        }
    }
}

/// Angular separation (degrees), Vincenty formula (stable at all distances).
pub fn separation(a: (f64, f64), b: (f64, f64)) -> f64 {
    let (r1, d1, r2, d2) = (a.0.to_radians(), a.1.to_radians(), b.0.to_radians(), b.1.to_radians());
    let dr = r2 - r1;
    let num = ((d2.cos() * dr.sin()).powi(2) + (d1.cos() * d2.sin() - d1.sin() * d2.cos() * dr.cos()).powi(2)).sqrt();
    let den = d1.sin() * d2.sin() + d1.cos() * d2.cos() * dr.cos();
    num.atan2(den).to_degrees()
}

/// Position angle of `b` as seen from `a`, degrees east of north.
pub fn position_angle(ra1: f64, dec1: f64, ra2: f64, dec2: f64) -> f64 {
    let (r1, d1, r2, d2) = (ra1.to_radians(), dec1.to_radians(), ra2.to_radians(), dec2.to_radians());
    let dr = r2 - r1;
    (dr.sin() * d2.cos()).atan2(d1.cos() * d2.sin() - d1.sin() * d2.cos() * dr.cos()).to_degrees()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_summary() {
        let w = Wcs::simple(83.82, -5.39, 2999.5, 1999.5, 3.21, 30.0);
        let (ra, dec) = w.pixel_to_sky(2999.5, 1999.5);
        assert!((ra - 83.82).abs() < 1e-9 && (dec + 5.39).abs() < 1e-9);
        for (x, y) in [(0.0, 0.0), (5999.0, 3999.0), (123.4, 3456.7)] {
            let (ra, dec) = w.pixel_to_sky(x, y);
            let (x2, y2) = w.sky_to_pixel(ra, dec).unwrap();
            assert!((x - x2).abs() < 1e-6 && (y - y2).abs() < 1e-6);
        }
        let s = w.summary(6000, 4000);
        assert!((s.scale_arcsec - 3.21).abs() < 1e-6);
        assert!((s.rotation_deg - 30.0).abs() < 0.01, "{}", s.rotation_deg);
        assert!(!s.flipped);
        // 6000 px × 3.21″ ≈ 5.35°.
        assert!((s.width_deg - 5.35).abs() < 0.01 && (s.height_deg - 3.567).abs() < 0.01, "{s:?}");
    }

    #[test]
    fn north_up_east_left_at_rotation_zero() {
        let w = Wcs::simple(10.0, 20.0, 100.0, 100.0, 10.0, 0.0);
        let (_, dec_up) = w.pixel_to_sky(100.0, 0.0);
        let (ra_left, _) = w.pixel_to_sky(0.0, 100.0);
        assert!(dec_up > 20.0 && ra_left > 10.0);
    }

    #[test]
    fn header_round_trip_with_sip() {
        let mut w = Wcs::simple(200.0, 60.0, 50.0, 40.0, 5.0, 12.0);
        w.sip = Some(Sip {
            a_order: 2,
            b_order: 2,
            a: vec![(2, 0, 1e-6), (0, 2, -2e-6)],
            b: vec![(1, 1, 3e-6)],
            ap: vec![],
            bp: vec![],
        });
        let mut h = Header::new();
        w.write_to(&mut h);
        let back = Wcs::from_header(&h).unwrap();
        assert_eq!(back.crval, w.crval);
        assert_eq!(back.sip.as_ref().unwrap().a.len(), 2);
        let (ra, dec) = back.pixel_to_sky(90.0, 70.0);
        let (x, y) = back.sky_to_pixel(ra, dec).unwrap();
        assert!((x - 90.0).abs() < 1e-6 && (y - 70.0).abs() < 1e-6, "{x} {y}");
    }

    #[test]
    fn cdelt_crota_header() {
        let mut h = Header::new();
        for (k, v) in
            [("CRVAL1", 10.0), ("CRVAL2", 0.0), ("CRPIX1", 1.0), ("CRPIX2", 1.0), ("CDELT1", -0.001), ("CDELT2", 0.001)]
        {
            h.set(k, v, None);
        }
        h.set("CTYPE1", "RA---TAN", None);
        let w = Wcs::from_header(&h).unwrap();
        let (ra, _) = w.pixel_to_sky(1.0, 0.0);
        assert!(ra < 10.0);
        assert!((separation((10.0, 0.0), (11.0, 0.0)) - 1.0).abs() < 1e-12);
        assert!((position_angle(10.0, 0.0, 10.0, 1.0)).abs() < 1e-9);
        assert!((position_angle(10.0, 0.0, 11.0, 0.0) - 90.0).abs() < 1e-9);
    }
}
