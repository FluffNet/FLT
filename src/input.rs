use crate::linux::{NONBLOCK, axis_range};
use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::OpenOptionsExt;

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
}
struct Device {
    file: File,
    pressed: HashSet<u16>,
    x: Option<(i32, i32)>,
    y: Option<(i32, i32)>,
}

impl Devices {
    pub fn open(width: usize, height: usize) -> io::Result<Self> {
        let mut devices = Vec::new();
        for entry in fs::read_dir("/dev/input")? {
            let entry = entry?;
            if !entry.file_name().to_string_lossy().starts_with("event") {
                continue;
            }
            let file = OpenOptions::new()
                .read(true)
                .custom_flags(NONBLOCK)
                .open(entry.path())?;
            let x = axis_range(&file, 0);
            let y = axis_range(&file, 1);
            devices.push(Device {
                file,
                pressed: HashSet::new(),
                x,
                y,
            });
        }
        if devices.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "no evdev input devices",
            ));
        }
        Ok(Self {
            devices,
            pointer: None,
            size: (width, height),
        })
    }

    pub fn poll(
        &mut self,
        active: bool,
        application_cursor: bool,
        mut handle: impl FnMut(Event, Option<(usize, usize)>),
    ) {
        // Linux aarch64 and x86_64 use the same 24-byte input_event layout.
        let mut bytes = [0u8; 24 * 32];
        for device in &mut self.devices {
            for _ in 0..8 {
                let Ok(size) = device.file.read(&mut bytes) else {
                    break;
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
                        (1, 0..=255) => device.key(code, value, application_cursor),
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
    }
}
impl Device {
    fn key(&mut self, key: u16, value: i32, application_cursor: bool) -> Option<Event> {
        if value == 0 {
            self.pressed.remove(&key);
            return None;
        }
        if value == 1 {
            self.pressed.insert(key);
        }
        let ctrl = self.pressed.contains(&29) || self.pressed.contains(&97);
        let shift = self.pressed.contains(&42) || self.pressed.contains(&54);
        let alt = self.pressed.contains(&56) || self.pressed.contains(&100);
        if ctrl && shift && !alt {
            match key {
                46 => return (value == 1).then_some(Event::Copy),
                47 => return (value == 1).then_some(Event::Paste),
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
            let (normal, shifted) = us_key(key)?;
            text.push(if ctrl {
                normal.to_ascii_uppercase() & 0x1f
            } else if shift {
                shifted
            } else {
                normal
            });
        } else {
            text.extend_from_slice(literal);
        }
        Some(Event::Text(text))
    }
}

fn us_key(key: u16) -> Option<(u8, u8)> {
    let (normal, shifted, base): (&[u8], &[u8], u16) = match key {
        2..=13 => (b"1234567890-=", b"!@#$%^&*()_+", 2),
        16..=27 => (b"qwertyuiop[]", b"QWERTYUIOP{}", 16),
        30..=41 => (b"asdfghjkl;'`", b"ASDFGHJKL:\"~", 30),
        43 => (b"\\", b"|", 43),
        44..=53 => (b"zxcvbnm,./", b"ZXCVBNM<>?", 44),
        57 => (b" ", b" ", 57),
        _ => return None,
    };
    let index = usize::from(key - base);
    Some((normal[index], shifted[index]))
}
