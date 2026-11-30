use crate::console_font::{DEFAULT_ZOOM, ZOOM_SIZES, zoom_range};
use crate::input::{Devices, Event};
use crate::linux::{
    CLIPBOARD_LIMIT, Clipboard, Display, Vt, login_pty, protect_process, resize_pty,
};
use crate::mouse::{Local, Mouse, Position};
use crate::os::{self as io, File};
use crate::terminal::Terminal;
use alloc::collections::VecDeque;
use core::sync::atomic::{AtomicBool, Ordering::Relaxed};

static STOP: AtomicBool = AtomicBool::new(false);
static RELEASE: AtomicBool = AtomicBool::new(false);
static ACQUIRE: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(number: i32) {
    match number {
        10 => RELEASE.store(true, Relaxed),
        12 => ACQUIRE.store(true, Relaxed),
        _ => STOP.store(true, Relaxed),
    }
}

const PASTE_START: &[u8] = b"\x1b[200~";
const PASTE_END: &[u8] = b"\x1b[201~";

struct Paste {
    offset: usize,
    bracketed: bool,
    preceding: usize,
}
impl Paste {
    fn next<'a>(&self, text: &'a [u8]) -> &'a [u8] {
        if !self.bracketed {
            return &text[self.offset.min(text.len())..];
        }
        let start = PASTE_START.len();
        if self.offset < start {
            &PASTE_START[self.offset..]
        } else if self.offset < start + text.len() {
            &text[self.offset - start..]
        } else {
            &PASTE_END[(self.offset - start - text.len()).min(PASTE_END.len())..]
        }
    }
}

fn enqueue(queue: &mut VecDeque<u8>, text: &[u8]) {
    if queue.len() + text.len() <= 8192 {
        queue.extend(text);
    }
}

pub fn run([flag, number]: [&str; 2]) -> io::Result<()> {
    if flag != "--vt" {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "usage: flt --vt NUMBER",
        ));
    }
    let number = number
        .strip_prefix("tty")
        .unwrap_or(number)
        .parse()
        .ok()
        .filter(|n| (1..=63).contains(n))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "VT must be 1 through 63"))?;

    protect_process(on_signal)?;
    io::name_terminal_process()?;
    let vt = Vt::open(number)?;
    let mut font = vt.font();
    // A manually started spare VT may become active just after service startup.
    for _ in 0..75 {
        if vt.is_active()? || STOP.load(Relaxed) {
            break;
        }
        io::sleep_ms(10);
    }
    let mut display = Display::open(vt.is_active()?)?;
    let mut zoom_levels = zoom_range(display.width, display.height).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::Unsupported,
            "unsupported framebuffer/font dimensions",
        )
    })?;
    let mut zoom = DEFAULT_ZOOM.clamp(*zoom_levels.start(), *zoom_levels.end());
    font.set_zoom(zoom);
    io::log(format_args!("flt: Hack {}x{}", font.width, font.height));
    let cols = display.width / font.width;
    let rows = display.height / font.height;
    vt.enter()?;
    let mut devices = Devices::open(display.width, display.height, &vt)?;
    let mut terminal = Terminal::new(cols, rows);
    terminal.feed(&crate::issue::banner(number), |_| {});
    let (mut pty, mut child) = login_pty(cols, rows, display.width, display.height)?;
    let mut clipboard: Option<Clipboard> = None;
    let mut paste: Option<Paste> = None;
    let mut queue = VecDeque::new();
    let mut mouse = Mouse::default();
    let mut was_active = false;
    let mut painted_pointer = None;
    let mut output = [0u8; 8192];

    while !STOP.load(Relaxed) && child.try_wait()?.is_none() {
        if RELEASE.swap(false, Relaxed) {
            mouse.cancel(terminal.mouse, |report| enqueue(&mut queue, report));
            devices.hide_pointer();
            display.pause();
            vt.acknowledge_switch(false)?;
        }
        let acquire = ACQUIRE.swap(false, Relaxed);
        if acquire {
            vt.acknowledge_switch(true)?;
            display.resume()?;
        }
        let active = vt.is_active()?;
        let mut redraw = active && (display.check_hotplug() || !was_active || acquire);
        let mut dirty = redraw;
        let size = (display.width, display.height);
        let mut next_size = size;
        let mut next_levels = zoom_levels.clone();
        let preferred = display.preferred_size();
        if active
            && preferred != size
            && let Some(levels) = zoom_range(preferred.0, preferred.1)
        {
            next_size = preferred;
            next_levels = levels;
        }
        let (min_zoom, max_zoom) = (*next_levels.start(), *next_levels.end());
        for _ in 0..8 {
            match pty.read(&mut output) {
                Ok(0) => break,
                Ok(n) => {
                    terminal.feed(&output[..n], |reply| enqueue(&mut queue, reply));
                    dirty = true;
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) if error.raw_os_error() == Some(5) => break, // slave is closing
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
        }
        let mut switch = None;
        let mut requested_zoom = zoom.clamp(min_zoom, max_zoom);
        devices.poll(
            active && was_active && !acquire,
            terminal.application_cursor,
            &vt,
            |event, point| {
                if switch.is_some() || RELEASE.load(Relaxed) {
                    return;
                }
                let pointer = point.map(|(x, y)| {
                    (y / font.height).min(terminal.rows - 1) * terminal.cols
                        + (x / font.width).min(terminal.cols - 1)
                });
                let event = match event {
                    Event::Mouse(action, modifiers) => {
                        let position = point.zip(pointer).map(|((x, y), index)| Position {
                            cell: (index % terminal.cols + 1, index / terminal.cols + 1),
                            pixel: (x + 1, y + 1),
                        });
                        match mouse.route(terminal.mouse, action, modifiers, position, |report| {
                            enqueue(&mut queue, report)
                        }) {
                            Some(Local::ClearSelection) => {
                                dirty |= terminal.selection.take().is_some();
                                return;
                            }
                            Some(Local::SelectFrom((column, row))) => {
                                let start = (row - 1) * terminal.cols + column - 1;
                                terminal.selection = pointer.map(|end| (start, end));
                                dirty = true;
                                return;
                            }
                            Some(Local::Paste) => Event::Paste,
                            Some(Local::Scroll(steps))
                                if terminal.mouse.alternate_scroll
                                    && terminal.alternate_screen() =>
                            {
                                let arrow: &[u8] = match (steps > 0, terminal.application_cursor) {
                                    (true, true) => b"\x1bOA",
                                    (false, true) => b"\x1bOB",
                                    (true, false) => b"\x1b[A",
                                    (false, false) => b"\x1b[B",
                                };
                                for _ in 0..usize::from(steps.unsigned_abs()) * 3 {
                                    enqueue(&mut queue, arrow);
                                }
                                return;
                            }
                            Some(Local::Scroll(steps)) => Event::Scroll(isize::from(steps) * 3),
                            Some(Local::Zoom(steps)) => Event::Zoom(steps),
                            None => return,
                        }
                    }
                    _ => event,
                };
                match event {
                    Event::Text(text) => {
                        mouse.stop_selecting();
                        terminal.follow_output();
                        enqueue(&mut queue, &text);
                    }
                    Event::Copy if paste.is_none() => {
                        let mut size = 0usize;
                        terminal.selection_chars(|ch| size += ch.len_utf8());
                        if (1..=CLIPBOARD_LIMIT).contains(&size) {
                            if clipboard
                                .as_ref()
                                .is_some_and(|old| old.bytes().len() > CLIPBOARD_LIMIT - size)
                            {
                                clipboard = None;
                            }
                            match Clipboard::allocate(size) {
                                Ok(mut value) => {
                                    value.fill(&terminal);
                                    clipboard = Some(value);
                                }
                                Err(error) => io::log(format_args!(
                                    "flt: could not lock clipboard memory: {error}"
                                )),
                            }
                        }
                    }
                    Event::Paste if paste.is_none() && clipboard.is_some() => {
                        paste = Some(Paste {
                            offset: 0,
                            bracketed: terminal.bracketed_paste,
                            preceding: queue.len(),
                        });
                        mouse.stop_selecting();
                        terminal.follow_output();
                    }
                    Event::Scroll(rows) => {
                        mouse.stop_selecting();
                        terminal.scroll_view(if rows == isize::MAX {
                            terminal.rows as isize
                        } else if rows == isize::MIN {
                            -(terminal.rows as isize)
                        } else {
                            rows
                        });
                    }
                    Event::Switch(number) => switch = Some(number),
                    Event::Zoom(step) => {
                        requested_zoom = requested_zoom
                            .saturating_add_signed(step.into())
                            .clamp(min_zoom, max_zoom);
                    }
                    Event::ResetZoom => requested_zoom = DEFAULT_ZOOM.clamp(min_zoom, max_zoom),
                    _ => {}
                }
                dirty = true;
            },
        );
        if active && (next_size != size || requested_zoom != zoom) && !RELEASE.load(Relaxed) {
            let (width, height) = ZOOM_SIZES[requested_zoom];
            let (cols, rows) = (next_size.0 / width, next_size.1 / height);
            match resize_pty(&pty, cols, rows, next_size.0, next_size.1) {
                Ok(()) => {
                    terminal.resize(cols, rows);
                    if requested_zoom != zoom {
                        font.set_zoom(requested_zoom);
                    }
                    display.resize(next_size.0, next_size.1);
                    devices.resize(next_size.0, next_size.1);
                    zoom_levels = next_levels;
                    zoom = requested_zoom;
                    mouse.stop_selecting();
                    redraw = true;
                }
                Err(error) => io::log(format_args!("flt: resize terminal: {error}")),
            }
        }
        if let Some(number) = switch {
            vt.switch(number)?;
        }

        if let (Some(pasting), Some(clipboard)) = (&mut paste, &clipboard) {
            if pasting.preceding != 0 {
                let available = queue.as_slices().0;
                let sent = write_some(
                    &mut pty,
                    &available[..available.len().min(pasting.preceding)],
                )?;
                queue.drain(..sent);
                pasting.preceding -= sent;
            } else {
                let pending = pasting.next(clipboard.bytes());
                if pending.is_empty() {
                    paste = None;
                } else {
                    pasting.offset += write_some(&mut pty, &pending[..pending.len().min(8192)])?;
                }
            }
        } else if !queue.is_empty() {
            let written = write_some(&mut pty, queue.as_slices().0)?;
            queue.drain(..written);
        }

        let pointer = devices.visible_pointer().map(|(x, y)| {
            (y / font.height).min(terminal.rows - 1) * terminal.cols
                + (x / font.width).min(terminal.cols - 1)
        });
        if active && (dirty || redraw || pointer != painted_pointer) && !RELEASE.load(Relaxed) {
            display.paint(&font, &terminal, pointer, redraw)?;
            painted_pointer = pointer;
        }
        was_active = active;
        io::sleep_ms(10);
    }
    drop(clipboard);
    drop(pty);
    if child.try_wait()?.is_some_and(|status| status != 0) {
        return Err(io::Error::new(
            io::ErrorKind::Other,
            "console login exited unsuccessfully",
        ));
    }
    Ok(())
}

fn write_some(target: &mut File, bytes: &[u8]) -> io::Result<usize> {
    match target.write(bytes) {
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
            ) =>
        {
            Ok(0)
        }
        Err(error) if error.raw_os_error() == Some(5) => Ok(0),
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn brackets_are_not_part_of_the_clipboard() {
        let mut paste = Paste {
            offset: 0,
            bracketed: true,
            preceding: 0,
        };
        assert_eq!(paste.next(b"abc"), PASTE_START);
        paste.offset += PASTE_START.len();
        assert_eq!(paste.next(b"abc"), b"abc");
        paste.offset += 3;
        assert_eq!(paste.next(b"abc"), PASTE_END);
        paste.offset += PASTE_END.len();
        assert!(paste.next(b"abc").is_empty());
    }
}
