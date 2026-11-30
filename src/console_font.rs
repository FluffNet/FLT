// Hack 3.003 regular and bold, rasterized at 18 pixels on an 11x20 cell.
// DejaVu Sans Mono supplies additional glyphs, box drawing and combining marks.
// See the font licenses in assets/.
use alloc::vec::Vec;
use core::ops::RangeInclusive;

pub const WIDTH: usize = 11;
pub const HEIGHT: usize = 20;
pub const DEFAULT_ZOOM: usize = 3;
pub const ZOOM_SIZES: [(usize, usize); 15] = [
    (8, 15),
    (9, 16),
    (10, 18),
    (WIDTH, HEIGHT),
    (12, 22),
    (13, 24),
    (15, 27),
    (17, 30),
    (19, 34),
    (22, 40),
    (25, 46),
    (29, 52),
    (33, 60),
    (39, 72),
    (44, 80),
];
const PIXELS: usize = WIDTH * HEIGHT;
const ENTRY: usize = 4 + PIXELS * 2;
const DATA: &[u8] = include_bytes!("../assets/hack-mono-11x20.bitmap");
const ZOOM_DATA: &[u8] = include_bytes!("../assets/hack-zoom.rle");

pub fn zoom_range(width: usize, height: usize) -> Option<RangeInclusive<usize>> {
    let fits = |&(w, h): &(usize, usize)| {
        (1..=512).contains(&(width / w)) && (1..=270).contains(&(height / h))
    };
    Some(ZOOM_SIZES.iter().position(fits)?..=ZOOM_SIZES.iter().rposition(fits)?)
}

pub struct Glyphs {
    pixels: usize,
    zoomed: Vec<u8>,
}

impl Glyphs {
    pub const fn new() -> Self {
        Self {
            pixels: PIXELS,
            zoomed: Vec::new(),
        }
    }

    pub fn set_zoom(&mut self, zoom: usize) {
        *self = Self::new();
        if zoom == DEFAULT_ZOOM {
            return;
        }
        let (width, height) = ZOOM_SIZES[zoom];
        self.pixels = width * height;
        let expanded = (DATA.len() / ENTRY) * self.pixels * 2;
        self.zoomed.reserve_exact(expanded);

        // Offsets are relative to the end of the header. The masks follow the
        // default atlas's glyph order, regular then bold, at the selected size.
        const HEADER: usize = (ZOOM_SIZES.len() + 1) * 4;
        let offset = |index: usize| {
            HEADER
                + u32::from_le_bytes(ZOOM_DATA[index * 4..index * 4 + 4].try_into().unwrap())
                    as usize
        };
        let mut packed = &ZOOM_DATA[offset(zoom)..offset(zoom + 1)];
        while let Some((&tag, rest)) = packed.split_first() {
            packed = rest;
            if tag & 0x80 == 0 {
                let (literals, rest) = packed.split_at(usize::from(tag) + 1);
                self.zoomed.extend_from_slice(literals);
                packed = rest;
            } else {
                let len = usize::from(tag & 0x3f) + 1;
                let value = if tag & 0x40 == 0 { 0 } else { 255 };
                self.zoomed.resize(self.zoomed.len() + len, value);
            }
        }
        assert_eq!(self.zoomed.len(), expanded, "invalid bundled font data");
    }

    pub fn glyph(&self, ch: char, bold: bool) -> Option<&[u8]> {
        let index = glyph_index(ch)?;
        let face = usize::from(bold);
        let (data, offset) = if self.zoomed.is_empty() {
            (DATA, index * ENTRY + 4 + face * PIXELS)
        } else {
            (self.zoomed.as_slice(), (index * 2 + face) * self.pixels)
        };
        Some(&data[offset..offset + self.pixels])
    }
}

fn glyph_index(ch: char) -> Option<usize> {
    let key = ch as u32;
    let mut start = 0;
    let mut end = DATA.len() / ENTRY;
    while start < end {
        let middle = start + (end - start) / 2;
        let offset = middle * ENTRY;
        let code = u32::from_le_bytes(DATA[offset..offset + 4].try_into().unwrap());
        match code.cmp(&key) {
            core::cmp::Ordering::Less => start = middle + 1,
            core::cmp::Ordering::Greater => end = middle,
            core::cmp::Ordering::Equal => return Some(middle),
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_default_has_antialiased_regular_and_bold_glyphs() {
        assert_eq!(DATA.len() % ENTRY, 0);
        let font = Glyphs::new();
        let normal = font.glyph('W', false).unwrap();
        let bold = font.glyph('W', true).unwrap();
        assert_ne!(normal, bold);
        assert!(normal.iter().any(|&pixel| pixel > 0 && pixel < 255));
        assert!(
            font.glyph(' ', false)
                .unwrap()
                .iter()
                .all(|&pixel| pixel == 0)
        );
    }

    #[test]
    fn native_zoom_masks_decode_at_every_size() {
        let mut font = Glyphs::new();
        let original = font.glyph('c', false).unwrap().to_vec();
        for (level, &(width, height)) in ZOOM_SIZES.iter().enumerate() {
            font.set_zoom(level);
            let mask = font.glyph('c', false).unwrap();
            assert_eq!(mask.len(), width * height);
            assert_ne!(mask, font.glyph('c', true).unwrap());
            assert!(
                font.glyph(' ', false)
                    .unwrap()
                    .iter()
                    .all(|&alpha| alpha == 0)
            );
            if level != DEFAULT_ZOOM {
                let scaled = (0..width * height).map(|i| {
                    let x = (i % width * WIDTH + WIDTH / 2) / width;
                    let y = (i / width * HEIGHT + HEIGHT / 2) / height;
                    original[y * WIDTH + x]
                });
                assert!(!mask.iter().copied().eq(scaled));
            }
        }
        font.set_zoom(DEFAULT_ZOOM);
        assert!(font.zoomed.is_empty());
        assert_eq!(font.glyph('c', false).unwrap(), original);
    }

    #[test]
    fn high_resolution_output_has_a_valid_grid_and_larger_zoom_levels() {
        assert!(zoom_range(3840, 2160).unwrap().contains(&DEFAULT_ZOOM));
        let eight_k = zoom_range(7680, 4320).unwrap();
        assert!(!eight_k.contains(&DEFAULT_ZOOM));
        assert_eq!(ZOOM_SIZES[*eight_k.end()], (44, 80));
    }
}
