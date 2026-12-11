//! Bayer colour-filter-array patterns.

use serde::{Deserialize, Serialize};

/// 2×2 Bayer pattern, named by the colours of the top-left 2×2 block read row by row.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum CfaPattern {
    Rggb,
    Bggr,
    Grbg,
    Gbrg,
}

impl CfaPattern {
    pub const ALL: [CfaPattern; 4] = [Self::Rggb, Self::Bggr, Self::Grbg, Self::Gbrg];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Rggb => "RGGB",
            Self::Bggr => "BGGR",
            Self::Grbg => "GRBG",
            Self::Gbrg => "GBRG",
        }
    }

    /// Parse `"RGGB"` etc. (case-insensitive, surrounding blanks ignored).
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim().to_ascii_uppercase();
        Self::ALL.into_iter().find(|p| p.as_str() == s)
    }

    /// Channel (0 = R, 1 = G, 2 = B) of pixel `(x, y)` in an image whose
    /// top-left pixel starts this pattern.
    #[inline]
    pub fn channel_at(self, x: usize, y: usize) -> usize {
        match self.as_str().as_bytes()[(y % 2) * 2 + x % 2] {
            b'R' => 0,
            b'G' => 1,
            _ => 2,
        }
    }

    /// The pattern seen when the origin moves by `(dx, dy)` pixels (e.g. after a crop).
    pub fn shifted(self, dx: usize, dy: usize) -> Self {
        let code = |ch: usize| b"RGB"[ch];
        let s = [
            code(self.channel_at(dx, dy)),
            code(self.channel_at(dx + 1, dy)),
            code(self.channel_at(dx, dy + 1)),
            code(self.channel_at(dx + 1, dy + 1)),
        ];
        Self::parse(std::str::from_utf8(&s).expect("ascii")).expect("a shifted Bayer pattern is a Bayer pattern")
    }

    /// The pattern seen after flipping an image with `height` rows top-to-bottom.
    pub fn flipped_vertical(self, height: usize) -> Self {
        self.shifted(0, (height + 1) % 2)
    }
}

impl std::fmt::Display for CfaPattern {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_channels() {
        let p = CfaPattern::parse(" rggb ").unwrap();
        assert_eq!(p, CfaPattern::Rggb);
        assert_eq!([p.channel_at(0, 0), p.channel_at(1, 0), p.channel_at(0, 1), p.channel_at(1, 1)], [0, 1, 1, 2]);
        assert_eq!(p.channel_at(2, 2), 0);
    }

    #[test]
    fn shifts() {
        assert_eq!(CfaPattern::Rggb.shifted(1, 0), CfaPattern::Grbg);
        assert_eq!(CfaPattern::Rggb.shifted(0, 1), CfaPattern::Gbrg);
        assert_eq!(CfaPattern::Rggb.shifted(1, 1), CfaPattern::Bggr);
        assert_eq!(CfaPattern::Rggb.shifted(2, 2), CfaPattern::Rggb);
    }

    #[test]
    fn vertical_flip_depends_on_height_parity() {
        // Even height: the new top row was an odd row.
        assert_eq!(CfaPattern::Rggb.flipped_vertical(4), CfaPattern::Gbrg);
        // Odd height: the new top row was an even row.
        assert_eq!(CfaPattern::Rggb.flipped_vertical(5), CfaPattern::Rggb);
        for p in CfaPattern::ALL {
            assert_eq!(p.flipped_vertical(4).flipped_vertical(4), p);
        }
    }
}
