use core::fmt::{self, Write};

pub const SHIFT: u8 = 4;
pub const ALT: u8 = 8;
pub const CONTROL: u8 = 16;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Button {
    Left,
    Middle,
    Right,
}

impl Button {
    pub const ALL: [Self; 3] = [Self::Left, Self::Middle, Self::Right];
}

#[derive(Debug)]
pub enum Action {
    Button(Button, bool),
    Move,
    Wheel { steps: i8, horizontal: bool },
}

#[derive(Clone, Copy)]
pub struct Position {
    pub cell: (usize, usize),
    pub pixel: (usize, usize),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Tracking {
    #[default]
    Off,
    Buttons,
    Drag,
    Motion,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Encoding {
    #[default]
    Legacy,
    Utf8,
    Sgr,
    Urxvt,
    Pixels,
}

#[derive(Clone, Copy, Default)]
pub struct Modes {
    tracking: Tracking,
    encoding: Encoding,
    pub alternate_scroll: bool,
    saved: u8,
}

impl Modes {
    pub fn update(&mut self, command: u8, mode: usize) {
        let (bit, enabled) = match mode {
            1000 => (0, self.tracking == Tracking::Buttons),
            1002 => (1, self.tracking == Tracking::Drag),
            1003 => (2, self.tracking == Tracking::Motion),
            1005 => (3, self.encoding == Encoding::Utf8),
            1006 => (4, self.encoding == Encoding::Sgr),
            1007 => (5, self.alternate_scroll),
            1015 => (6, self.encoding == Encoding::Urxvt),
            1016 => (7, self.encoding == Encoding::Pixels),
            _ => return,
        };
        let flag = 1 << bit;
        let enable = match command {
            b'h' => true,
            b'l' => false,
            b's' => {
                self.saved = (self.saved & !flag) | (u8::from(enabled) << bit);
                return;
            }
            b'r' => self.saved & flag != 0,
            _ => return,
        };
        if matches!(mode, 1000 | 1002 | 1003) {
            self.tracking = match (mode, enable) {
                (1000, true) => Tracking::Buttons,
                (1002, true) => Tracking::Drag,
                (1003, true) => Tracking::Motion,
                _ => Tracking::Off,
            };
        } else if mode == 1007 {
            self.alternate_scroll = enable;
        } else if enable || enabled {
            self.encoding = match (mode, enable) {
                (1005, true) => Encoding::Utf8,
                (1006, true) => Encoding::Sgr,
                (1015, true) => Encoding::Urxvt,
                (1016, true) => Encoding::Pixels,
                _ => Encoding::Legacy,
            };
        }
    }

    fn coordinates(self, position: Position) -> (usize, usize) {
        if self.encoding == Encoding::Pixels {
            position.pixel
        } else {
            position.cell
        }
    }

    fn report(
        self,
        mut button: u8,
        modifiers: u8,
        position: Position,
        release: bool,
    ) -> Option<Packet> {
        let (x, y) = self.coordinates(position);
        let mut packet = Packet {
            bytes: [0; 32],
            len: 0,
        };
        let sgr = matches!(self.encoding, Encoding::Sgr | Encoding::Pixels);
        if release && !sgr {
            button = 3;
        }
        let code = button | modifiers;
        match self.encoding {
            Encoding::Sgr | Encoding::Pixels => {
                let suffix = if release { 'm' } else { 'M' };
                write!(packet, "\x1b[<{code};{x};{y}{suffix}").ok()?;
            }
            Encoding::Urxvt => write!(packet, "\x1b[{};{x};{y}M", code + 32).ok()?,
            Encoding::Legacy if x <= 223 && y <= 223 => {
                packet
                    .append(&[27, b'[', b'M', code + 32, x as u8 + 32, y as u8 + 32])
                    .ok()?;
            }
            Encoding::Utf8 if x <= 2015 && y <= 2015 => {
                packet.append(&[27, b'[', b'M', code + 32]).ok()?;
                for coordinate in [x, y] {
                    let ch = char::from_u32(coordinate as u32 + 32)?;
                    packet.append(ch.encode_utf8(&mut [0; 4]).as_bytes()).ok()?;
                }
            }
            _ => return None,
        }
        Some(packet)
    }
}

struct Packet {
    bytes: [u8; 32],
    len: usize,
}

impl Packet {
    fn append(&mut self, bytes: &[u8]) -> fmt::Result {
        let end = self.len + bytes.len();
        self.bytes
            .get_mut(self.len..end)
            .ok_or(fmt::Error)?
            .copy_from_slice(bytes);
        self.len = end;
        Ok(())
    }

    fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

impl Write for Packet {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        self.append(text.as_bytes())
    }
}

#[derive(PartialEq, Eq, Debug)]
pub enum Local {
    ClearSelection,
    SelectFrom((usize, usize)),
    Paste,
    Scroll(i8),
    Zoom(i8),
}

struct SelectionDrag {
    origin: Position,
    started: bool,
}

#[derive(Default)]
pub struct Mouse {
    selection_drag: Option<SelectionDrag>,
    buttons: u8,
    position: Option<Position>,
    last_motion: Option<(u8, (usize, usize))>,
}

impl Mouse {
    pub fn stop_selecting(&mut self) {
        self.selection_drag = None;
    }

    pub fn cancel(&mut self, modes: Modes, mut emit: impl FnMut(&[u8])) {
        if modes.tracking != Tracking::Off
            && let Some(position) = self.position
        {
            for button in Button::ALL {
                let code = button as u8;
                if self.buttons & (1 << code) != 0
                    && let Some(packet) = modes.report(code, 0, position, true)
                {
                    emit(packet.as_bytes());
                }
            }
        }
        *self = Self::default();
    }

    pub fn route(
        &mut self,
        modes: Modes,
        action: Action,
        modifiers: u8,
        position: Option<Position>,
        mut emit: impl FnMut(&[u8]),
    ) -> Option<Local> {
        let tracking = modes.tracking != Tracking::Off;
        if !tracking {
            self.buttons = 0;
            self.last_motion = None;
        }
        self.position = position;
        let mut send = |button, release| {
            if let Some(packet) =
                position.and_then(|pos| modes.report(button, modifiers, pos, release))
            {
                emit(packet.as_bytes());
                true
            } else {
                false
            }
        };
        match action {
            Action::Button(button, true) => {
                self.last_motion = None;
                if tracking && modifiers & SHIFT == 0 {
                    let code = button as u8;
                    if send(code, false) {
                        self.buttons |= 1 << code;
                    }
                    None
                } else {
                    match button {
                        Button::Left => {
                            self.selection_drag = position.map(|origin| SelectionDrag {
                                origin,
                                started: false,
                            });
                            Some(Local::ClearSelection)
                        }
                        Button::Middle => Some(Local::Paste),
                        Button::Right => None,
                    }
                }
            }
            Action::Button(button, false) => {
                self.last_motion = None;
                let code = button as u8;
                if self.buttons & (1 << code) != 0 {
                    self.buttons &= !(1 << code);
                    send(code, true);
                }
                if button == Button::Left {
                    self.stop_selecting();
                }
                None
            }
            Action::Move if self.selection_drag.is_some() => {
                let drag = self.selection_drag.as_mut()?;
                let (x, y) = position?.pixel;
                let (start_x, start_y) = drag.origin.pixel;
                // Ignore small pointer movement during a click.
                drag.started |= x.abs_diff(start_x).max(y.abs_diff(start_y)) >= 4;
                drag.started.then_some(Local::SelectFrom(drag.origin.cell))
            }
            Action::Move => {
                let button = Button::ALL
                    .iter()
                    .rev()
                    .copied()
                    .find(|&button| self.buttons & (1 << button as u8) != 0);
                let wants_motion = modes.tracking == Tracking::Motion && modifiers & SHIFT == 0;
                let wants_drag =
                    matches!(modes.tracking, Tracking::Drag | Tracking::Motion) && button.is_some();
                if (wants_motion || wants_drag)
                    && let Some(pos) = position
                {
                    let code = 32 | button.map_or(3, |button| button as u8);
                    let motion = (code | modifiers, modes.coordinates(pos));
                    if self.last_motion != Some(motion) && send(code, false) {
                        self.last_motion = Some(motion);
                    }
                }
                None
            }
            Action::Wheel {
                steps,
                horizontal: false,
            } if modifiers & CONTROL != 0 => Some(Local::Zoom(steps)),
            Action::Wheel { steps, horizontal } if tracking => {
                let code = match (horizontal, steps > 0) {
                    (false, true) => 64,
                    (false, false) => 65,
                    (true, false) => 66,
                    (true, true) => 67,
                };
                for _ in 0..steps.unsigned_abs() {
                    send(code, false);
                }
                None
            }
            Action::Wheel {
                steps,
                horizontal: false,
            } => {
                self.stop_selecting();
                Some(Local::Scroll(steps))
            }
            Action::Wheel {
                horizontal: true, ..
            } => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec::Vec;

    const POINT: Position = Position {
        cell: (3, 7),
        pixel: (26, 120),
    };
    const DRAG_POINT: Position = Position {
        cell: (4, 7),
        pixel: (37, 120),
    };

    #[test]
    fn clicking_clears_selection_and_only_dragging_creates_one() {
        let mut mouse = Mouse::default();
        let mut route = |action, position| {
            mouse.route(Modes::default(), action, 0, Some(position), |_| {
                panic!("tracking is off")
            })
        };
        let press = || Action::Button(Button::Left, true);
        let release = || Action::Button(Button::Left, false);
        assert_eq!(route(press(), POINT), Some(Local::ClearSelection));
        assert_eq!(
            route(
                Action::Move,
                Position {
                    pixel: (27, 120),
                    ..POINT
                }
            ),
            None
        );
        assert_eq!(route(release(), POINT), None);
        assert_eq!(route(Action::Move, DRAG_POINT), None);

        assert_eq!(route(press(), POINT), Some(Local::ClearSelection));
        assert_eq!(
            route(
                Action::Move,
                Position {
                    pixel: (30, 120),
                    ..POINT
                }
            ),
            Some(Local::SelectFrom(POINT.cell))
        );
        assert_eq!(
            route(Action::Move, DRAG_POINT),
            Some(Local::SelectFrom(POINT.cell))
        );
        assert_eq!(route(release(), DRAG_POINT), None);
        assert_eq!(route(Action::Move, POINT), None);
        assert_eq!(route(press(), DRAG_POINT), Some(Local::ClearSelection));
        assert_eq!(route(release(), DRAG_POINT), None);
    }

    #[test]
    fn tracking_reports_buttons_and_drag_and_preserves_shift_selection() {
        let mut modes = Modes::default();
        modes.update(b'h', 1002);
        modes.update(b'h', 1006);
        let mut mouse = Mouse::default();
        let mut reports = Vec::new();
        let mut route = |action, modifiers, position| {
            mouse.route(modes, action, modifiers, Some(position), |bytes| {
                reports.push(bytes.to_vec())
            })
        };
        assert_eq!(route(Action::Move, 0, POINT), None);
        assert_eq!(route(Action::Button(Button::Left, true), 0, POINT), None);
        route(Action::Move, 0, POINT);
        route(Action::Move, 0, POINT);
        route(Action::Button(Button::Left, false), SHIFT, POINT);
        assert_eq!(
            route(Action::Button(Button::Left, true), SHIFT, POINT),
            Some(Local::ClearSelection)
        );
        assert_eq!(route(Action::Move, SHIFT, POINT), None);
        assert_eq!(
            route(Action::Move, 0, DRAG_POINT),
            Some(Local::SelectFrom(POINT.cell))
        );
        assert_eq!(
            route(Action::Button(Button::Left, false), 0, DRAG_POINT),
            None
        );
        assert_eq!(
            route(Action::Button(Button::Middle, true), SHIFT, POINT),
            Some(Local::Paste)
        );
        route(
            Action::Wheel {
                steps: 1,
                horizontal: false,
            },
            0,
            POINT,
        );
        assert_eq!(
            route(
                Action::Wheel {
                    steps: -1,
                    horizontal: false
                },
                CONTROL,
                POINT,
            ),
            Some(Local::Zoom(-1))
        );
        assert_eq!(
            reports,
            [
                b"\x1b[<0;3;7M".as_slice(),
                b"\x1b[<32;3;7M",
                b"\x1b[<4;3;7m",
                b"\x1b[<64;3;7M"
            ]
        );
    }

    #[test]
    fn encodes_legacy_extended_and_pixel_reports() {
        let mut modes = Modes::default();
        let bytes = |modes: Modes, button, release| {
            modes
                .report(button, 0, POINT, release)
                .unwrap()
                .as_bytes()
                .to_vec()
        };
        assert_eq!(bytes(modes, 0, false), b"\x1b[M #'");
        assert_eq!(bytes(modes, 0, true), b"\x1b[M##'");
        modes.update(b'h', 1005);
        let distant = Position {
            cell: (224, 7),
            ..POINT
        };
        assert_eq!(
            modes.report(0, 0, distant, false).unwrap().as_bytes(),
            b"\x1b[M \xc4\x80'"
        );
        modes.update(b'h', 1015);
        assert_eq!(bytes(modes, 2, true), b"\x1b[35;3;7M");
        modes.update(b'h', 1016);
        assert_eq!(bytes(modes, 2, true), b"\x1b[<2;26;120m");
    }

    #[test]
    fn terminal_mode_commands_enable_restore_and_reset_mouse_tracking() {
        use crate::terminal::Terminal;

        let mut terminal = Terminal::new(10, 9);
        let mut mouse = Mouse::default();
        terminal.feed(b"\x1b[?1003;1006h\x1b[?1003s\x1b[?1000h\x1b[?1003r", |_| {});
        let mut reports = Vec::new();
        mouse.route(terminal.mouse, Action::Move, 0, Some(POINT), |packet| {
            reports.extend_from_slice(packet)
        });
        assert_eq!(reports, b"\x1b[<35;3;7M");
        terminal.feed(b"\x1b[?1003l", |_| {});
        assert_eq!(
            mouse.route(
                terminal.mouse,
                Action::Button(Button::Left, true),
                0,
                Some(POINT),
                |_| panic!("tracking disabled")
            ),
            Some(Local::ClearSelection)
        );
        terminal.feed(b"\x1b[?1000;1007h\x1bc", |_| {});
        assert_eq!(terminal.mouse.tracking, Tracking::Off);
        assert!(!terminal.mouse.alternate_scroll);
    }
}
