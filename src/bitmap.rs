use crate::os::{self as io, File};
use alloc::vec::Vec;

const MAX_BYTES: usize = 12 * 1024 * 1024;
const MAX_GLYPHS: usize = 160_000;

#[derive(Clone, Copy)]
pub struct Glyph {
    width: usize,
    rows: [u16; 16],
}

impl Glyph {
    pub fn bit(
        self,
        x: usize,
        y: usize,
        cell_width: usize,
        cell_height: usize,
        wide: bool,
    ) -> bool {
        let columns = if wide { cell_width * 2 } else { cell_width };
        let x = x * self.width / columns;
        let y = y * 16 / cell_height;
        self.rows[y] & (1 << (self.width - 1 - x)) != 0
    }
}

pub struct Bitmap(Vec<(char, Glyph)>);

impl Bitmap {
    pub fn load(path: &str) -> io::Result<Self> {
        let mut file = File::open(path, 0)?;
        let mut data = Vec::new();
        let mut buffer = [0; 8192];
        loop {
            let len = file.read(&mut buffer)?;
            if len == 0 {
                break;
            }
            if data.len() + len > MAX_BYTES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "bitmap font is too large",
                ));
            }
            data.extend_from_slice(&buffer[..len]);
        }
        Self::parse(&data)
    }

    fn parse(data: &[u8]) -> io::Result<Self> {
        let invalid =
            || io::Error::new(io::ErrorKind::InvalidInput, "invalid or oversized HEX font");
        let mut glyphs = Vec::new();
        let text = core::str::from_utf8(data).map_err(|_| invalid())?;
        for line in text.lines().map(str::trim) {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (code, bits) = line.split_once(':').ok_or_else(invalid)?;
            let code = u32::from_str_radix(code, 16).map_err(|_| invalid())?;
            let Some(ch) = char::from_u32(code) else {
                continue;
            };
            let digits = match bits.len() {
                32 => 2,
                64 => 4,
                _ => return Err(invalid()),
            };
            let mut rows = [0; 16];
            for (row, hex) in rows.iter_mut().zip(bits.as_bytes().chunks_exact(digits)) {
                let hex = core::str::from_utf8(hex).map_err(|_| invalid())?;
                *row = u16::from_str_radix(hex, 16).map_err(|_| invalid())?;
            }
            if glyphs.len() == MAX_GLYPHS {
                return Err(invalid());
            }
            glyphs.push((
                ch,
                Glyph {
                    width: digits * 4,
                    rows,
                },
            ));
        }
        if glyphs.is_empty() {
            return Err(invalid());
        }
        glyphs.sort_unstable_by_key(|entry| entry.0);
        glyphs.dedup_by_key(|entry| entry.0);
        Ok(Self(glyphs))
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn glyph(&self, ch: char) -> Option<Glyph> {
        self.0
            .binary_search_by_key(&ch, |entry| entry.0)
            .ok()
            .map(|index| self.0[index].1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hebrew_cjk_and_supplementary_glyphs() {
        let font = Bitmap::parse(
            concat!(
                "05D0:80000000000000000000000000000000\n",
                "754C:8001000000000000000000000000000000000000000000000000000000000000\n",
                "1F600:8001000000000000000000000000000000000000000000000000000000000000\n",
            )
            .as_bytes(),
        )
        .unwrap();
        assert!(font.glyph('א').unwrap().bit(0, 0, 8, 16, false));
        for ch in ['界', '😀'] {
            let glyph = font.glyph(ch).unwrap();
            assert!(glyph.bit(0, 0, 8, 16, true));
            assert!(glyph.bit(15, 0, 8, 16, true));
            assert!(!glyph.bit(8, 0, 8, 16, true));
        }
        assert!(font.glyph('A').is_none());
        assert!(Bitmap::parse(b"0041:0000").is_err());
    }
}
