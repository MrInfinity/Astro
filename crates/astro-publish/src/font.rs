//! A tiny built-in 5×7 bitmap font for raster labels (ASCII 32..=126 plus `°` and `×`).
//!
//! The glyphs are hand-drawn below as ASCII art, eight glyphs per block, one block row per
//! pixel row; `#` is ink. Each glyph sits in a 6×9 cell (one column of letter spacing, two rows
//! of line spacing) and is scaled by an integer factor when drawn.

use std::sync::OnceLock;

/// Glyph width in font pixels.
pub const GLYPH_W: usize = 5;
/// Glyph height in font pixels.
pub const GLYPH_H: usize = 7;
/// Horizontal advance per character, in font pixels.
pub const ADVANCE: usize = 6;
/// Line height, in font pixels.
pub const LINE_HEIGHT: usize = 9;

/// Glyph art for ASCII 32..=126, eight glyphs per block (the last block has seven).
const ART: [[&str; 7]; 12] = [
    // ' ' ! " # $ % & '
    [
        "..... ..#.. .#.#. .#.#. ..#.. ##... .##.. ..#..",
        "..... ..#.. .#.#. ##### .#### ##..# #..#. ..#..",
        "..... ..#.. ..... .#.#. #.#.. ...#. #.#.. .....",
        "..... ..#.. ..... .#.#. .###. ..#.. .#... .....",
        "..... ..... ..... ##### ..#.# .#... #.#.# .....",
        "..... ..... ..... .#.#. ####. #..## #..#. .....",
        "..... ..#.. ..... .#.#. ..#.. ...## .##.# .....",
    ],
    // ( ) * + , - . /
    [
        "...#. .#... ..... ..... ..... ..... ..... .....",
        "..#.. ..#.. ..#.. ..#.. ..... ..... ..... ....#",
        ".#... ...#. #.#.# ..#.. ..... ..... ..... ...#.",
        ".#... ...#. .###. ##### ..... ##### ..... ..#..",
        ".#... ...#. #.#.# ..#.. .##.. ..... ..... .#...",
        "..#.. ..#.. ..#.. ..#.. ..#.. ..... .##.. #....",
        "...#. .#... ..... ..... .#... ..... .##.. .....",
    ],
    // 0 1 2 3 4 5 6 7
    [
        ".###. ..#.. .###. ##### ...#. ##### ..##. #####",
        "#...# .##.. #...# ...#. ..##. #.... .#... ....#",
        "#..## ..#.. ....# ..#.. .#.#. ####. #.... ...#.",
        "#.#.# ..#.. ...#. ...#. #..#. ....# ####. ..#..",
        "##..# ..#.. ..#.. ....# ##### ....# #...# .#...",
        "#...# ..#.. .#... #...# ...#. #...# #...# .#...",
        ".###. .###. ##### .###. ...#. .###. .###. .#...",
    ],
    // 8 9 : ; < = > ?
    [
        ".###. .###. ..... ..... ...#. ..... .#... .###.",
        "#...# #...# .##.. .##.. ..#.. ..... ..#.. #...#",
        "#...# #...# .##.. .##.. .#... ##### ...#. ....#",
        ".###. .#### ..... ..... #.... ..... ....# ...#.",
        "#...# ....# .##.. .##.. .#... ##### ...#. ..#..",
        "#...# ...#. .##.. ..#.. ..#.. ..... ..#.. .....",
        ".###. .##.. ..... .#... ...#. ..... .#... ..#..",
    ],
    // @ A B C D E F G
    [
        ".###. .###. ####. .###. ###.. ##### ##### .###.",
        "#...# #...# #...# #...# #..#. #.... #.... #...#",
        "....# #...# #...# #.... #...# #.... #.... #....",
        ".##.# ##### ####. #.... #...# ####. ####. #.###",
        "#.#.# #...# #...# #.... #...# #.... #.... #...#",
        "#.#.# #...# #...# #...# #..#. #.... #.... #...#",
        ".###. #...# ####. .###. ###.. ##### #.... .####",
    ],
    // H I J K L M N O
    [
        "#...# .###. ..### #...# #.... #...# #...# .###.",
        "#...# ..#.. ...#. #..#. #.... ##.## #...# #...#",
        "#...# ..#.. ...#. #.#.. #.... #.#.# ##..# #...#",
        "##### ..#.. ...#. ##... #.... #.#.# #.#.# #...#",
        "#...# ..#.. ...#. #.#.. #.... #...# #..## #...#",
        "#...# ..#.. #..#. #..#. #.... #...# #...# #...#",
        "#...# .###. .##.. #...# ##### #...# #...# .###.",
    ],
    // P Q R S T U V W
    [
        "####. .###. ####. .#### ##### #...# #...# #...#",
        "#...# #...# #...# #.... ..#.. #...# #...# #...#",
        "#...# #...# #...# #.... ..#.. #...# #...# #...#",
        "####. #...# ####. .###. ..#.. #...# #...# #.#.#",
        "#.... #.#.# #.#.. ....# ..#.. #...# #...# #.#.#",
        "#.... #..#. #..#. ....# ..#.. #...# .#.#. #.#.#",
        "#.... .##.# #...# ####. ..#.. .###. ..#.. .#.#.",
    ],
    // X Y Z [ \ ] ^ _
    [
        "#...# #...# ##### .###. ..... .###. ..#.. .....",
        "#...# #...# ....# .#... #.... ...#. .#.#. .....",
        ".#.#. .#.#. ...#. .#... .#... ...#. #...# .....",
        "..#.. ..#.. ..#.. .#... ..#.. ...#. ..... .....",
        ".#.#. ..#.. .#... .#... ...#. ...#. ..... .....",
        "#...# ..#.. #.... .#... ....# ...#. ..... .....",
        "#...# ..#.. ##### .###. ..... .###. ..... #####",
    ],
    // ` a b c d e f g
    [
        ".#... ..... #.... ..... ....# ..... ..##. .....",
        "..#.. ..... #.... ..... ....# ..... .#..# .####",
        "...#. .###. #.##. .###. .##.# .###. .#... #...#",
        "..... ....# ##..# #.... #..## #...# ###.. #...#",
        "..... .#### #...# #.... #...# ##### .#... .####",
        "..... #...# #...# #...# #...# #.... .#... ....#",
        "..... .#### ####. .###. .#### .###. .#... .###.",
    ],
    // h i j k l m n o
    [
        "#.... ..#.. ...#. #.... .##.. ..... ..... .....",
        "#.... ..... ..... #.... ..#.. ..... ..... .....",
        "#.##. .##.. ..##. #..#. ..#.. ##.#. #.##. .###.",
        "##..# ..#.. ...#. #.#.. ..#.. #.#.# ##..# #...#",
        "#...# ..#.. ...#. ##... ..#.. #.#.# #...# #...#",
        "#...# ..#.. #..#. #.#.. ..#.. #...# #...# #...#",
        "#...# .###. .##.. #..#. .###. #...# #...# .###.",
    ],
    // p q r s t u v w
    [
        "..... ..... ..... ..... .#... ..... ..... .....",
        "..... ..... ..... ..... .#... ..... ..... .....",
        "####. .##.# #.##. .###. ###.. #...# #...# #...#",
        "#...# #..## ##..# #.... .#... #...# #...# #...#",
        "####. .#### #.... .###. .#... #...# #...# #.#.#",
        "#.... ....# #.... ....# .#..# #..## .#.#. #.#.#",
        "#.... ....# #.... ####. ..##. .##.# ..#.. .#.#.",
    ],
    // x y z { | } ~ (and an unused slot)
    [
        "..... ..... ..... ...#. ..#.. .#... ..... .....",
        "..... ..... ..... ..#.. ..#.. ..#.. ..... .....",
        "#...# #...# ##### ..#.. ..#.. ..#.. .#... .....",
        ".#.#. #...# ...#. .#... ..#.. ...#. #.#.# .....",
        "..#.. .#### ..#.. ..#.. ..#.. ..#.. ...#. .....",
        ".#.#. ....# .#... ..#.. ..#.. ..#.. ..... .....",
        "#...# .###. ##### ...#. ..#.. .#... ..... .....",
    ],
];

/// Extra glyphs outside ASCII: degree sign and multiplication sign.
const EXTRA: [(char, [&str; 7]); 2] = [
    ('°', [".##..", "#..#.", ".##..", ".....", ".....", ".....", "....."]),
    ('×', [".....", ".....", "#...#", ".#.#.", "..#..", ".#.#.", "#...#"]),
];

/// One glyph: seven rows, the low five bits of each row are the pixels (bit 4 = leftmost).
pub type Glyph = [u8; GLYPH_H];

fn parse_row(s: &str) -> u8 {
    s.bytes().take(GLYPH_W).fold(0u8, |acc, b| (acc << 1) | u8::from(b == b'#'))
}

fn table() -> &'static [Glyph; 95] {
    static TABLE: OnceLock<[Glyph; 95]> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut t = [[0u8; GLYPH_H]; 95];
        for (i, g) in t.iter_mut().enumerate() {
            let (block, slot) = (i / 8, i % 8);
            for (r, row) in g.iter_mut().enumerate() {
                let line = ART[block][r];
                *row = parse_row(&line[slot * (GLYPH_W + 1)..]);
            }
        }
        t
    })
}

/// The glyph for `c`, mapping unsupported characters to `?` (after [`sanitize`]-style folding).
pub fn glyph(c: char) -> Glyph {
    if let Some((_, rows)) = EXTRA.iter().find(|(e, _)| *e == c) {
        let mut g = [0u8; GLYPH_H];
        for (dst, src) in g.iter_mut().zip(rows) {
            *dst = parse_row(src);
        }
        return g;
    }
    let c = fold_char(c);
    let code = c as u32;
    let idx = if (32..=126).contains(&code) { code - 32 } else { u32::from(b'?') - 32 };
    table()[idx as usize]
}

/// Fold common typographic characters onto ASCII (dashes, quotes, primes).
fn fold_char(c: char) -> char {
    match c {
        '—' | '–' | '−' | '‐' => '-',
        '‘' | '’' | '′' => '\'',
        '“' | '”' | '″' => '"',
        '…' => '.',
        '\t' => ' ',
        c => c,
    }
}

/// Replace characters the font cannot draw, keeping `°` and `×`.
pub fn sanitize(s: &str) -> String {
    s.chars()
        .map(|c| {
            if EXTRA.iter().any(|(e, _)| *e == c) {
                return c;
            }
            let f = fold_char(c);
            if (32..=126).contains(&(f as u32)) { f } else { '?' }
        })
        .collect()
}

/// Width in output pixels of `s` drawn at `scale` (no trailing letter space).
pub fn text_width(s: &str, scale: usize) -> usize {
    let n = s.chars().count();
    if n == 0 { 0 } else { (n * ADVANCE - (ADVANCE - GLYPH_W)) * scale }
}

/// Height in output pixels of one line of glyphs at `scale` (without line spacing).
pub fn text_height(scale: usize) -> usize {
    GLYPH_H * scale
}

/// Call `plot(x, y)` for every inked output pixel of `s` drawn with its top-left at `(x, y)`.
pub fn for_each_pixel(s: &str, x: i64, y: i64, scale: usize, mut plot: impl FnMut(i64, i64)) {
    let sc = scale.max(1) as i64;
    for (i, c) in s.chars().enumerate() {
        let g = glyph(c);
        let ox = x + (i * ADVANCE) as i64 * sc;
        for (r, bits) in g.iter().enumerate() {
            for col in 0..GLYPH_W {
                if bits & (1 << (GLYPH_W - 1 - col)) != 0 {
                    for dy in 0..sc {
                        for dx in 0..sc {
                            plot(ox + col as i64 * sc + dx, y + r as i64 * sc + dy);
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn art_rows_are_well_formed() {
        for block in ART {
            for row in block {
                assert_eq!(row.len(), 8 * (GLYPH_W + 1) - 1, "{row}");
                assert!(row.bytes().all(|b| matches!(b, b'#' | b'.' | b' ')));
            }
        }
    }

    #[test]
    fn glyphs_look_right() {
        assert_eq!(glyph(' '), [0; 7]);
        assert_eq!(glyph('A')[0], 0b01110);
        assert_eq!(glyph('A')[3], 0b11111);
        assert_eq!(glyph('_')[6], 0b11111);
        assert_eq!(glyph('~')[3], 0b10101);
        // Every printable non-space glyph has ink.
        for c in 33u8..=126 {
            assert!(glyph(c as char).iter().any(|&r| r != 0), "{}", c as char);
        }
        assert_eq!(glyph('é'), glyph('?'));
        assert_eq!(glyph('—'), glyph('-'));
        assert_ne!(glyph('°'), glyph('?'));
    }

    #[test]
    fn text_metrics_and_pixels() {
        assert_eq!(text_width("", 2), 0);
        assert_eq!(text_width("M42", 1), 17);
        assert_eq!(text_width("M42", 3), 51);
        let mut n = 0;
        let mut max_x = 0;
        for_each_pixel("M42", 0, 0, 2, |x, _| {
            n += 1;
            max_x = max_x.max(x);
        });
        assert!(n > 40);
        assert!(max_x < text_width("M42", 2) as i64);
        assert_eq!(sanitize("M 42 — Orion · Nebula"), "M 42 - Orion ? Nebula");
    }
}
