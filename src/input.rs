use crate::linux::{Vt, axis_range, is_pointer_device};
use crate::mouse::{self, Action, Button};
use crate::os::{self as io, File, NONBLOCK};
use alloc::{collections::BTreeSet, format, vec::Vec};

const SCROLL_LOCK: u8 = 1;
const NUM_LOCK: u8 = 2;
const CAPS_LOCK: u8 = 4;
const POINTER_IDLE_MS: u64 = 2000;
const MOUSE_BUTTONS: [(u16, Button); 3] = [
    (272, Button::Left),
    (273, Button::Right),
    (274, Button::Middle),
];
const MODIFIERS: [u8; 3] = [mouse::SHIFT, mouse::ALT, mouse::CONTROL];

#[derive(Debug)]
pub enum Event {
    Text(Vec<u8>),
    Copy,
    Paste,
    Zoom(i8),
    ResetZoom,
    Scroll(isize),
    Switch(u16),
    Mouse(Action, u8),
    Move,
    Select(bool),
}

pub struct Devices {
    devices: Vec<Device>,
    pointer: Option<(usize, usize)>,
    pointer_source: Option<u16>,
    pointer_deadline: Option<u64>,
    size: (usize, usize),
    keyboard: Keyboard,
    polls_until_scan: u8,
}
struct Device {
    index: u16,
    connected: bool,
    is_pointer: bool,
    file: File,
    pressed: BTreeSet<u16>,
    x: Option<(i32, i32)>,
    y: Option<(i32, i32)>,
    motion_pending: bool,
}

fn modifier_index(code: u16) -> Option<usize> {
    match code {
        42 | 54 => Some(0),
        56 | 100 => Some(1),
        29 | 97 => Some(2),
        _ => None,
    }
}

fn modifier_mask(counts: &[usize; 3]) -> u8 {
    counts.iter().zip(MODIFIERS).fold(
        0,
        |mask, (&count, flag)| if count == 0 { mask } else { mask | flag },
    )
}

impl Device {
    fn release_input(&mut self, modifiers: &mut [usize; 3], mut release: impl FnMut(Button, u8)) {
        for key in &self.pressed {
            if let Some(index) = modifier_index(*key) {
                modifiers[index] -= 1;
            }
        }
        let mask = modifier_mask(modifiers);
        for (code, button) in MOUSE_BUTTONS {
            if self.pressed.contains(&code) {
                release(button, mask);
            }
        }
        self.pressed.clear();
        self.motion_pending = false;
    }
}

impl Devices {
    pub fn open(width: usize, height: usize, vt: &Vt) -> io::Result<Self> {
        let locks = vt.keyboard_led_flags()?;
        let keyboard = Keyboard {
            composition: vt.composition()?,
            locks: locks | NUM_LOCK,
            accent: None,
            compose_next: false,
        };
        if keyboard.locks != locks {
            keyboard.sync_leds(vt);
        }
        let mut devices = Self {
            devices: Vec::new(),
            pointer: None,
            pointer_source: None,
            pointer_deadline: None,
            size: (width, height),
            keyboard,
            polls_until_scan: 50,
        };
        devices.scan(true);
        Ok(devices)
    }

    pub fn hide_pointer(&mut self) {
        self.pointer_deadline = None;
    }

    pub fn resize(&mut self, width: usize, height: usize) {
        self.size = (width, height);
        if let Some((x, y)) = &mut self.pointer {
            *x = (*x).min(width - 1);
            *y = (*y).min(height - 1);
        }
    }

    pub fn visible_pointer(&mut self) -> Option<(usize, usize)> {
        if self
            .pointer_deadline
            .is_some_and(|deadline| io::monotonic_ms().is_ok_and(|now| now < deadline))
        {
            self.pointer
        } else {
            self.hide_pointer();
            None
        }
    }

    fn scan(&mut self, active: bool) {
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
            let is_pointer = is_pointer_device(&file, x.is_some() && y.is_some());
            if is_pointer && active {
                self.pointer
                    .get_or_insert((self.size.0 / 2, self.size.1 / 2));
                self.pointer_source = Some(index);
                self.pointer_deadline = pointer_deadline();
            }
            self.devices.push(Device {
                index,
                connected: true,
                is_pointer,
                file,
                pressed: BTreeSet::new(),
                x,
                y,
                motion_pending: false,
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
            self.scan(active);
            self.polls_until_scan = 50;
        }
        self.polls_until_scan -= 1;
        let mut modifiers = [0; 3];
        for device in &self.devices {
            for index in device.pressed.iter().filter_map(|&key| modifier_index(key)) {
                modifiers[index] += 1;
            }
        }
        for device in &mut self.devices {
            for _ in 0..8 {
                let size = match device.file.read(&mut bytes) {
                    Ok(size) => size,
                    Err(error) => {
                        if error.kind() == io::ErrorKind::NotFound {
                            device.connected = false;
                            if self.pointer_source == Some(device.index) {
                                self.pointer_source = None;
                                self.pointer_deadline = None;
                            }
                            device.release_input(&mut modifiers, |button, mask| {
                                if active {
                                    handle(
                                        Event::Mouse(Action::Button(button, false), mask),
                                        self.pointer,
                                    );
                                }
                            });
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
                        device.release_input(&mut modifiers, |button, mask| {
                            if active {
                                handle(
                                    Event::Mouse(Action::Button(button, false), mask),
                                    self.pointer,
                                );
                            }
                        });
                        continue;
                    }
                    let result = match (kind, code) {
                        (0, 0) if device.motion_pending => {
                            device.motion_pending = false;
                            Some(Event::Mouse(Action::Move, modifier_mask(&modifiers)))
                        }
                        (1, 272..=274) if (0..=1).contains(&value) => {
                            let changed = if value == 0 {
                                device.pressed.remove(&code)
                            } else {
                                device.pressed.insert(code)
                            };
                            let button = MOUSE_BUTTONS[(code - 272) as usize].1;
                            changed.then(|| {
                                Event::Mouse(
                                    Action::Button(button, value != 0),
                                    modifier_mask(&modifiers),
                                )
                            })
                        }
                        (1, 1..=255) => {
                            let is_modifier =
                                matches!(code, 29 | 42 | 54 | 56 | 97 | 100 | 125 | 126);
                            if value != 0 && !is_modifier {
                                self.pointer_deadline = None;
                            }
                            let previously_pressed = device.pressed.contains(&code);
                            let event = self.keyboard.key(
                                vt,
                                &mut device.pressed,
                                code,
                                value,
                                application_cursor,
                            );
                            if let Some(index) = modifier_index(code) {
                                let pressed = device.pressed.contains(&code);
                                modifiers[index] = modifiers[index] + usize::from(pressed)
                                    - usize::from(previously_pressed);
                            }
                            event
                        }
                        (2, 6 | 8) if value != 0 => Some(Event::Mouse(
                            Action::Wheel {
                                steps: value.clamp(-16, 16) as i8,
                                horizontal: code == 6,
                            },
                            modifier_mask(&modifiers),
                        )),
                        (2 | 3, 0 | 1) if device.is_pointer => {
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
                                if value == 0 {
                                    continue;
                                }
                                *coordinate = coordinate
                                    .saturating_add_signed(value as isize)
                                    .min(limit - 1);
                            } else if let Some((min, max)) =
                                if axis == 0 { device.x } else { device.y }
                            {
                                let position = ((i64::from(value.clamp(min, max)) - i64::from(min))
                                    * (limit - 1) as i64
                                    / (i64::from(max) - i64::from(min)))
                                    as usize;
                                if position == *coordinate
                                    && self.pointer_source == Some(device.index)
                                {
                                    continue;
                                }
                                *coordinate = position;
                            } else {
                                continue;
                            }
                            self.pointer_source = Some(device.index);
                            self.pointer_deadline = pointer_deadline();
                            device.motion_pending = true;
                            None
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

fn pointer_deadline() -> Option<u64> {
    Some(io::monotonic_ms().ok()? + POINTER_IDLE_MS)
}

struct Keyboard {
    composition: Vec<[u32; 3]>,
    locks: u8,
    accent: Option<char>,
    compose_next: bool,
}

impl Keyboard {
    fn sync_leds(&self, vt: &Vt) {
        if let Err(error) = vt.set_keyboard_led_flags(self.locks) {
            io::log(format_args!("flt: update keyboard indicators: {error}"));
        }
    }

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
        let lock = match base {
            0x0207 | 0x020d => CAPS_LOCK, // K_CAPS, K_CAPSON
            0x0208 | 0x0213 => NUM_LOCK,  // K_NUM, K_BARENUMLOCK
            0x0209 => SCROLL_LOCK,        // K_HOLD
            _ => 0,
        };
        if lock != 0 {
            if value == 1 {
                if base == 0x020d {
                    self.locks |= lock;
                } else {
                    self.locks ^= lock;
                }
                self.sync_leds(vt);
            }
            return None;
        }
        let symbol = symbol_char(base).map(|ch| ch.to_ascii_lowercase());
        if ctrl && shift && !alt && !alt_graph {
            match symbol {
                Some('c') => return (value == 1).then_some(Event::Copy),
                Some('v') => return (value == 1).then_some(Event::Paste),
                _ => {}
            }
        }
        if ctrl && !alt && !alt_graph {
            let character = if shift {
                vt.key_symbol(1, key as u8).ok().and_then(symbol_char)
            } else {
                symbol_char(base)
            };
            match (base, character) {
                (0x030a, _) | (_, Some('+' | '=')) => return Some(Event::Zoom(1)),
                (0x030b, _) | (_, Some('-')) => return Some(Event::Zoom(-1)),
                (_, Some('0')) => return Some(Event::ResetZoom),
                (0x0300, _) if self.locks & NUM_LOCK != 0 => return Some(Event::ResetZoom),
                _ => {}
            }
        }
        if value == 1 && base == 0x020e {
            self.compose_next = true;
            self.accent = None;
            return None;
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
        let mut text = Vec::new();
        if alt {
            text.push(0x1b);
        }
        if base >> 8 == 3 {
            // KT_PAD
            let numeric = self.locks & NUM_LOCK != 0;
            text.extend_from_slice(keypad(base as u8, numeric, application_cursor)?);
            return Some(Event::Text(text));
        }
        let literal: &[u8] = match key {
            1 => b"\x1b",
            14 if ctrl && !shift && !alt && !alt_graph => b"\x17", // Ctrl+W, word erase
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
        if literal.is_empty() {
            let letters = base >> 8 == 11;
            let table = u8::from(shift ^ (self.locks & CAPS_LOCK != 0 && letters))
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

fn keypad(value: u8, numeric: bool, application_cursor: bool) -> Option<&'static [u8]> {
    const CHARACTERS: &[u8] = b"0123456789+-*/\r,.";
    if !numeric {
        match value {
            0 => return Some(b"\x1b[2~"),
            1 => return Some(b"\x1b[F"),
            2 => {
                return Some(if application_cursor {
                    b"\x1bOB"
                } else {
                    b"\x1b[B"
                });
            }
            3 => return Some(b"\x1b[6~"),
            4 => {
                return Some(if application_cursor {
                    b"\x1bOD"
                } else {
                    b"\x1b[D"
                });
            }
            5 => return Some(b"\x1b[G"),
            6 => {
                return Some(if application_cursor {
                    b"\x1bOC"
                } else {
                    b"\x1b[C"
                });
            }
            7 => return Some(b"\x1b[H"),
            8 => {
                return Some(if application_cursor {
                    b"\x1bOA"
                } else {
                    b"\x1b[A"
                });
            }
            9 => return Some(b"\x1b[5~"),
            15 | 16 => return Some(b"\x1b[3~"),
            _ => {}
        }
    }
    match value {
        17 => Some("±".as_bytes()),
        18 => Some(b"("),
        19 => Some(b")"),
        20 => Some(b"#"),
        _ => CHARACTERS.get(value as usize).map(core::slice::from_ref),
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

    #[test]
    fn keypad_respects_num_lock_and_cursor_mode() {
        for (key, digit) in b"0123456789".iter().enumerate() {
            assert_eq!(
                keypad(key as u8, true, false),
                Some(core::slice::from_ref(digit))
            );
        }
        assert_eq!(keypad(8, false, false), Some(b"\x1b[A".as_slice()));
        assert_eq!(keypad(8, false, true), Some(b"\x1bOA".as_slice()));
        assert_eq!(keypad(0, false, false), Some(b"\x1b[2~".as_slice()));
        assert_eq!(keypad(16, false, false), Some(b"\x1b[3~".as_slice()));
        assert_eq!(keypad(14, false, false), Some(b"\r".as_slice()));
        assert_eq!(keypad(16, true, false), Some(b".".as_slice()));
    }
}
