use crate::linux::{Vt, axis_range};
use crate::os::{self as io, File, NONBLOCK};
use alloc::{collections::BTreeSet, format, vec::Vec};

#[derive(Debug)]
pub enum Event {
    Text(Vec<u8>),
    Copy,
    Paste,
    Scroll(isize),
    Switch(u16),
    Move,
    Select(bool),
}

pub struct Devices {
    devices: Vec<Device>,
    pub pointer: Option<(usize, usize)>,
    size: (usize, usize),
    keyboard: Keyboard,
    polls_until_scan: u8,
}
struct Device {
    index: u16,
    connected: bool,
    file: File,
    pressed: BTreeSet<u16>,
    x: Option<(i32, i32)>,
    y: Option<(i32, i32)>,
}

impl Devices {
    pub fn open(width: usize, height: usize, vt: &Vt) -> io::Result<Self> {
        let mut devices = Self {
            devices: Vec::new(),
            pointer: None,
            size: (width, height),
            keyboard: Keyboard {
                composition: vt.composition()?,
                caps: false,
                accent: None,
                compose_next: false,
            },
            polls_until_scan: 50,
        };
        devices.scan();
        Ok(devices)
    }

    fn scan(&mut self) {
        let Ok(directory) = File::open("/dev/input", io::DIRECTORY) else {
            return;
        };
        let _ = directory.directory_entries(|name| {
            let Some(index) = name
                .strip_prefix(b"event")
                .and_then(|suffix| core::str::from_utf8(suffix).ok())
                .and_then(|suffix| suffix.parse::<u16>().ok())
            else {
                return;
            };
            if self.devices.iter().any(|device| device.index == index) {
                return;
            }
            let Ok(file) = File::open(&format!("/dev/input/event{index}"), NONBLOCK) else {
                return;
            };
            let x = axis_range(&file, 0);
            let y = axis_range(&file, 1);
            self.devices.push(Device {
                index,
                connected: true,
                file,
                pressed: BTreeSet::new(),
                x,
                y,
            });
        });
    }

    pub fn poll(
        &mut self,
        active: bool,
        application_cursor: bool,
        vt: &Vt,
        mut handle: impl FnMut(Event, Option<(usize, usize)>),
    ) {
        // Linux aarch64 and x86_64 use the same 24-byte input_event layout.
        let mut bytes = [0u8; 24 * 32];
        if self.polls_until_scan == 0 {
            self.scan();
            self.polls_until_scan = 50;
        }
        self.polls_until_scan -= 1;
        for device in &mut self.devices {
            for _ in 0..8 {
                let size = match device.file.read(&mut bytes) {
                    Ok(size) => size,
                    Err(error) => {
                        if error.kind() == io::ErrorKind::NotFound {
                            device.connected = false;
                            if active {
                                handle(Event::Select(false), self.pointer);
                            }
                        }
                        break;
                    }
                };
                if size == 0 {
                    break;
                }
                for event in bytes[..size].chunks_exact(24) {
                    let kind = u16::from_ne_bytes([event[16], event[17]]);
                    let code = u16::from_ne_bytes([event[18], event[19]]);
                    let value = i32::from_ne_bytes(event[20..24].try_into().unwrap());
                    if !active || (kind, code) == (0, 3) {
                        device.pressed.clear();
                        continue;
                    }
                    let result = match (kind, code) {
                        (1, 272) => Some(Event::Select(value != 0)),
                        (1, 274) if value == 1 => Some(Event::Paste),
                        (1, 0..=255) => self.keyboard.key(
                            vt,
                            &mut device.pressed,
                            code,
                            value,
                            application_cursor,
                        ),
                        (2, 8) => Some(Event::Scroll(value.clamp(-16, 16) as isize * 3)),
                        (2 | 3, 0 | 1) => {
                            let axis = code as usize;
                            let limit = if axis == 0 { self.size.0 } else { self.size.1 };
                            let point = self
                                .pointer
                                .get_or_insert((self.size.0 / 2, self.size.1 / 2));
                            let coordinate = if axis == 0 {
                                &mut point.0
                            } else {
                                &mut point.1
                            };
                            if kind == 2 {
                                *coordinate = coordinate
                                    .saturating_add_signed(value as isize)
                                    .min(limit - 1);
                            } else if let Some((min, max)) =
                                if axis == 0 { device.x } else { device.y }
                            {
                                *coordinate = ((i64::from(value.clamp(min, max)) - i64::from(min))
                                    * (limit - 1) as i64
                                    / (i64::from(max) - i64::from(min)))
                                    as usize;
                            }
                            Some(Event::Move)
                        }
                        _ => None,
                    };
                    if let Some(event) = result {
                        handle(event, self.pointer);
                    }
                }
            }
        }
        self.devices.retain(|device| device.connected);
    }
}
struct Keyboard {
    composition: Vec<[u32; 3]>,
    caps: bool,
    accent: Option<char>,
    compose_next: bool,
}

impl Keyboard {
    fn key(
        &mut self,
        vt: &Vt,
        pressed: &mut BTreeSet<u16>,
        key: u16,
        value: i32,
        application_cursor: bool,
    ) -> Option<Event> {
        if value == 0 {
            pressed.remove(&key);
            return None;
        }
        if value == 1 {
            pressed.insert(key);
        }
        let ctrl = pressed.contains(&29) || pressed.contains(&97);
        let shift = pressed.contains(&42) || pressed.contains(&54);
        let alt = pressed.contains(&56);
        let alt_graph = pressed.contains(&100);
        let base = vt.key_symbol(0, key as u8).ok()?;
        let symbol = symbol_char(base).map(|ch| ch.to_ascii_lowercase());
        if ctrl && shift && !alt && !alt_graph {
            match symbol {
                Some('c') => return (value == 1).then_some(Event::Copy),
                Some('v') => return (value == 1).then_some(Event::Paste),
                _ => {}
            }
        }
        if value == 1 {
            match base {
                0x0207 => {
                    self.caps = !self.caps;
                    return None;
                }
                0x020e => {
                    self.compose_next = true;
                    self.accent = None;
                    return None;
                }
                _ => {}
            }
        }
        if ctrl && alt {
            if (59..=68).contains(&key) {
                return Some(Event::Switch(key - 58));
            }
            if (87..=88).contains(&key) {
                return Some(Event::Switch(key - 76));
            }
        }
        if shift {
            match key {
                104 => return Some(Event::Scroll(isize::MAX)),
                109 => return Some(Event::Scroll(isize::MIN)),
                103 => return Some(Event::Scroll(1)),
                108 => return Some(Event::Scroll(-1)),
                _ => {}
            }
        }
        let literal: &[u8] = match key {
            1 => b"\x1b",
            14 => b"\x7f",
            15 if shift => b"\x1b[Z",
            15 => b"\t",
            28 | 96 => b"\r",
            103 if application_cursor => b"\x1bOA",
            108 if application_cursor => b"\x1bOB",
            106 if application_cursor => b"\x1bOC",
            105 if application_cursor => b"\x1bOD",
            103 => b"\x1b[A",
            108 => b"\x1b[B",
            106 => b"\x1b[C",
            105 => b"\x1b[D",
            102 => b"\x1b[H",
            107 => b"\x1b[F",
            110 => b"\x1b[2~",
            111 => b"\x1b[3~",
            104 => b"\x1b[5~",
            109 => b"\x1b[6~",
            59 => b"\x1bOP",
            60 => b"\x1bOQ",
            61 => b"\x1bOR",
            62 => b"\x1bOS",
            63 => b"\x1b[15~",
            64 => b"\x1b[17~",
            65 => b"\x1b[18~",
            66 => b"\x1b[19~",
            67 => b"\x1b[20~",
            68 => b"\x1b[21~",
            87 => b"\x1b[23~",
            88 => b"\x1b[24~",
            _ => b"",
        };
        let mut text = Vec::new();
        if alt {
            text.push(0x1b);
        }
        if literal.is_empty() {
            let letters = base >> 8 == 11;
            let table = u8::from(shift ^ (self.caps && letters))
                | (u8::from(alt_graph) << 1)
                | (u8::from(ctrl) << 2);
            let symbol = vt.key_symbol(table, key as u8).ok()?;
            if symbol >> 8 == 4 || symbol >> 8 == 13 {
                self.accent = if symbol >> 8 == 4 {
                    ['`', '\'', '^', '~', '"', ',']
                        .get((symbol & 255) as usize)
                        .copied()
                } else {
                    char::from_u32(u32::from(symbol & 255))
                };
                return None;
            }
            let ch = symbol_char(symbol)?;
            if self.compose_next {
                self.compose_next = false;
                self.accent = Some(ch);
                return None;
            }
            if let Some(accent) = self.accent.take() {
                if let Some(composed) = compose(&self.composition, accent, ch) {
                    push_char(&mut text, composed);
                } else {
                    push_char(&mut text, accent);
                    push_char(&mut text, ch);
                }
            } else {
                push_char(&mut text, ch);
            }
        } else {
            text.extend_from_slice(literal);
        }
        Some(Event::Text(text))
    }
}

fn symbol_char(symbol: u16) -> Option<char> {
    match symbol >> 8 {
        0 | 8 | 11 => char::from_u32(u32::from(symbol & 255)),
        16..=255 => char::from_u32(u32::from(symbol ^ 0xf000)),
        _ => None,
    }
}

fn compose(table: &[[u32; 3]], accent: char, base: char) -> Option<char> {
    if base == ' ' || accent == base {
        return Some(accent);
    }
    table
        .iter()
        .find(|entry| entry[0] == accent as u32 && entry[1] == base as u32)
        .and_then(|entry| char::from_u32(entry[2]))
}

fn push_char(text: &mut Vec<u8>, ch: char) {
    text.extend_from_slice(ch.encode_utf8(&mut [0; 4]).as_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn decodes_linux_keysyms_and_composes() {
        assert_eq!(symbol_char(0x0b71), Some('q'));
        assert_eq!(symbol_char(0xf0a2), Some('¢'));
        assert_eq!(symbol_char(0x0200), None);
        assert_eq!(compose(&[[39, 101, 233]], '\'', 'e'), Some('é'));
    }
}
