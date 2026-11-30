// DejaVu Sans Mono and its bold face, rasterized at KMSCON's 11x20 cell size.
// See assets/DejaVu-LICENSE for the source font's license.
pub const WIDTH: usize = 11;
pub const HEIGHT: usize = 20;
const PIXELS: usize = WIDTH * HEIGHT;
const ENTRY: usize = 4 + PIXELS * 2;
const DATA: &[u8] = include_bytes!("../assets/dejavu-mono-11x20.bitmap");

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
