//! Sexagesimal formatting and parsing for FITS `OBJCTRA` / `OBJCTDEC`.

/// Format right ascension (degrees) as `"HH MM SS.ss"`.
pub fn format_ra_hms(ra_deg: f64) -> String {
    let hours = ra_deg.rem_euclid(360.0) / 15.0;
    // Work in integer hundredths of a second so rounding carries correctly.
    let total = (hours * 360_000.0).round() as i64 % (24 * 360_000);
    let (h, rest) = (total / 360_000, total % 360_000);
    let (m, cs) = (rest / 6_000, rest % 6_000);
    format!("{:02} {:02} {:02}.{:02}", h, m, cs / 100, cs % 100)
}

/// Format declination (degrees) as `"+DD MM SS.s"`.
pub fn format_dec_dms(dec_deg: f64) -> String {
    let sign = if dec_deg < 0.0 { '-' } else { '+' };
    let total = (dec_deg.abs() * 36_000.0).round() as i64; // tenths of an arcsecond
    let (d, rest) = (total / 36_000, total % 36_000);
    let (m, ds) = (rest / 600, rest % 600);
    format!("{sign}{:02} {:02} {:02}.{}", d, m, ds / 10, ds % 10)
}

/// Split `"12 34 56.7"`, `"12:34:56.7"` or `"12h34m56.7s"` into numbers and a sign.
fn split_sexagesimal(s: &str) -> Option<(bool, Vec<f64>)> {
    let s = s.trim();
    let negative = s.starts_with('-');
    let parts: Vec<f64> = s
        .trim_start_matches(['+', '-'])
        .split(|c: char| {
            c.is_whitespace() || matches!(c, ':' | 'h' | 'H' | 'm' | 'M' | 's' | 'S' | 'd' | 'D' | '°' | '\'' | '"')
        })
        .filter(|p| !p.is_empty())
        .map(|p| p.parse::<f64>())
        .collect::<Result<_, _>>()
        .ok()?;
    if parts.is_empty() || parts.len() > 3 {
        return None;
    }
    Some((negative, parts))
}

fn combine(parts: &[f64]) -> f64 {
    parts.iter().zip([1.0, 60.0, 3600.0]).map(|(v, div)| v / div).sum()
}

/// Parse right ascension in hours (sexagesimal or decimal) and return degrees.
pub fn parse_ra_hms(s: &str) -> Option<f64> {
    let (negative, parts) = split_sexagesimal(s)?;
    if negative {
        return None;
    }
    let hours = combine(&parts);
    (0.0..24.0).contains(&hours).then_some(hours * 15.0)
}

/// Parse declination in degrees (sexagesimal or decimal).
pub fn parse_dec_dms(s: &str) -> Option<f64> {
    let (negative, parts) = split_sexagesimal(s)?;
    let deg = combine(&parts);
    let deg = if negative { -deg } else { deg };
    (-90.0..=90.0).contains(&deg).then_some(deg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_ra() {
        // M42: 05h 35m 17.3s
        assert_eq!(format_ra_hms(83.822_083), "05 35 17.30");
        // Rounding must carry into minutes/hours.
        assert_eq!(format_ra_hms(359.999_999_9), "00 00 00.00");
        assert_eq!(format_ra_hms(15.0 * (1.0 + 59.0 / 60.0 + 59.999_9 / 3600.0)), "02 00 00.00");
    }

    #[test]
    fn format_dec() {
        assert_eq!(format_dec_dms(-5.391_111), "-05 23 28.0");
        assert_eq!(format_dec_dms(89.999_999_9), "+90 00 00.0");
        assert_eq!(format_dec_dms(0.0), "+00 00 00.0");
    }

    #[test]
    fn round_trip_parse() {
        for ra in [0.0, 83.822_083, 201.365, 359.9] {
            let back = parse_ra_hms(&format_ra_hms(ra)).unwrap();
            assert!((back - ra).abs() < 0.01 / 3600.0 * 15.0 + 1e-9, "{ra} -> {back}");
        }
        for dec in [-89.5, -5.391_111, 0.0, 41.269] {
            let back = parse_dec_dms(&format_dec_dms(dec)).unwrap();
            assert!((back - dec).abs() < 0.1 / 3600.0 + 1e-9, "{dec} -> {back}");
        }
    }

    #[test]
    fn parse_variants() {
        assert!((parse_ra_hms("05:35:17.3").unwrap() - 83.822_083).abs() < 1e-5);
        assert!((parse_ra_hms("5h35m17.3s").unwrap() - 83.822_083).abs() < 1e-5);
        assert!((parse_dec_dms("-05:23:28").unwrap() + 5.391_111).abs() < 1e-5);
        assert!((parse_dec_dms("-0 30 00").unwrap() + 0.5).abs() < 1e-12);
        assert_eq!(parse_ra_hms("25 00 00"), None);
        assert_eq!(parse_dec_dms("abc"), None);
    }
}
