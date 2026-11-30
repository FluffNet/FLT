use crate::input::{Devices, Event};
use crate::linux::{CLIPBOARD_LIMIT, Clipboard, Framebuffer, Vt, login_pty, protect_process};
use crate::terminal::Terminal;
use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::Duration;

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

pub fn run() -> io::Result<()> {
    let mut args = std::env::args().skip(1);
    if args.next().as_deref() != Some("--vt") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "usage: flt --vt NUMBER",
        ));
    }
    let number: u16 = args
        .next()
        .and_then(|arg| arg.parse().ok())
        .filter(|n| (1..=63).contains(n))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "VT must be 1 through 63"))?;
    if args.next().is_some() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "unexpected arguments",
        ));
    }

    protect_process(on_signal)?;
    let vt = Vt::open(number)?;
    let font = vt.font()?;
    let mut display = Framebuffer::open()?;
    let cols = display.width / font.width;
    let rows = display.height / font.height;
    if cols == 0 || rows == 0 || cols > 512 || rows > 270 {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "unsupported framebuffer/font dimensions",
        ));
    }
    let mut devices = Devices::open(display.width, display.height)?;
    let mut terminal = Terminal::new(cols, rows);
    vt.enter()?;
    let (mut pty, mut child) =
        login_pty(cols, rows, display.width, display.height, "/usr/bin/login")?;
    let mut clipboard: Option<Clipboard> = None;
    let mut paste: Option<Paste> = None;
    let mut queue = VecDeque::new();
    let mut dragging = false;
    let mut was_active = false;
    let mut output = [0u8; 8192];

    while !STOP.load(Relaxed) && child.try_wait()?.is_none() {
        if RELEASE.swap(false, Relaxed) {
            dragging = false;
            vt.acknowledge_switch(false)?;
        }
        let acquire = ACQUIRE.swap(false, Relaxed);
        if acquire {
            vt.acknowledge_switch(true)?;
        }
        let active = vt.is_active()?;
        let mut dirty = active && (!was_active || acquire);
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
        devices.poll(
            active && was_active && !acquire,
            terminal.application_cursor,
            |event, point| {
                if switch.is_some() || RELEASE.load(Relaxed) {
                    return;
                }
                let pointer = point.map(|(x, y)| {
                    (y / font.height).min(rows - 1) * cols + (x / font.width).min(cols - 1)
                });
                match event {
                    Event::Text(text) => {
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
                                Err(error) => {
                                    eprintln!("flt: could not lock clipboard memory: {error}")
                                }
                            }
                        }
                    }
                    Event::Paste if paste.is_none() && clipboard.is_some() => {
                        paste = Some(Paste {
                            offset: 0,
                            bracketed: terminal.bracketed_paste,
                        });
                        terminal.follow_output();
                    }
                    Event::Scroll(rows) => {
                        dragging = false;
                        terminal.scroll_view(if rows == isize::MAX {
                            terminal.rows as isize
                        } else if rows == isize::MIN {
                            -(terminal.rows as isize)
                        } else {
                            rows
                        });
                    }
                    Event::Switch(number) => switch = Some(number),
                    Event::Select(true) => {
                        dragging = pointer.is_some();
                        terminal.selection = pointer.map(|cell| (cell, cell));
                    }
                    Event::Select(false) => dragging = false,
                    Event::Move if dragging => {
                        if let (Some((start, _)), Some(end)) = (terminal.selection, pointer) {
                            terminal.selection = Some((start, end));
                        }
                    }
                    _ => {}
                }
                dirty = true;
            },
        );
        if let Some(number) = switch {
            vt.switch(number)?;
        }

        if let (Some(pasting), Some(clipboard)) = (&mut paste, &clipboard) {
            let pending = pasting.next(clipboard.bytes());
            if pending.is_empty() {
                paste = None;
            } else {
                pasting.offset += write_some(&mut pty, &pending[..pending.len().min(8192)])?;
            }
        } else if !queue.is_empty() {
            let written = write_some(&mut pty, queue.as_slices().0)?;
            queue.drain(..written);
        }

        if active && dirty && !RELEASE.load(Relaxed) {
            let pointer = devices.pointer.map(|(x, y)| {
                (y / font.height).min(rows - 1) * cols + (x / font.width).min(cols - 1)
            });
            display.paint(&font, &terminal, pointer, !was_active || acquire)?;
        }
        was_active = active;
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(clipboard);
    drop(pty);
    if child.try_wait()?.is_none() {
        let _ = child.kill();
        let _ = child.wait();
    }
    Ok(())
}

fn write_some(target: &mut impl Write, bytes: &[u8]) -> io::Result<usize> {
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
