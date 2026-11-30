// Hack 3.003 regular and bold, rasterized at 18 pixels on an 11x20 cell.
// DejaVu Sans Mono supplies additional glyphs, box drawing and combining marks.
// See the font licenses in assets/.
pub const WIDTH: usize = 11;
pub const HEIGHT: usize = 20;
pub const DEFAULT_ZOOM: usize = 3;
pub const ZOOM_SIZES: [(usize, usize); 10] = [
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
];
pub const MAX_SIZE: (usize, usize) = ZOOM_SIZES[ZOOM_SIZES.len() - 1];
const PIXELS: usize = WIDTH * HEIGHT;
const ENTRY: usize = 4 + PIXELS * 2;
const DATA: &[u8] = include_bytes!("../assets/hack-mono-11x20.bitmap");

pub fn glyph(ch: char, bold: bool) -> Option<&'static [u8]> {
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
            core::cmp::Ordering::Equal => {
                let pixels = offset + 4 + usize::from(bold) * PIXELS;
                return Some(&DATA[pixels..pixels + PIXELS]);
            }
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
        let normal = glyph('W', false).unwrap();
        let bold = glyph('W', true).unwrap();
        assert_ne!(normal, bold);
        assert!(normal.iter().any(|&pixel| pixel > 0 && pixel < 255));
        assert!(glyph(' ', false).unwrap().iter().all(|&pixel| pixel == 0));
    }
}
