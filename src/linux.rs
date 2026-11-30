use crate::terminal::Terminal;
use std::collections::HashMap;
use std::ffi::{c_char, c_int, c_ulong, c_void};
use std::fs::{File, OpenOptions};
use std::io::{self, Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::ptr::NonNull;

pub const NONBLOCK: i32 = 0o4000;
const NOCTTY: i32 = 0o400;
const KDFONTOP: c_ulong = 0x4b72;
const KDSETMODE: c_ulong = 0x4b3a;
const KDGETMODE: c_ulong = 0x4b3b;
const KDSKBMODE: c_ulong = 0x4b45;
const KDGKBMODE: c_ulong = 0x4b44;
const VT_GETSTATE: c_ulong = 0x5603;
const VT_SETMODE: c_ulong = 0x5602;
const VT_GETMODE: c_ulong = 0x5601;
const VT_RELDISP: c_ulong = 0x5605;
const VT_ACTIVATE: c_ulong = 0x5606;
const TIOCSCTTY: c_ulong = 0x540e;
const TIOCSWINSZ: c_ulong = 0x5414;

unsafe extern "C" {
    fn ioctl(fd: c_int, request: c_ulong, ...) -> c_int;
    fn setsid() -> c_int;
    fn posix_openpt(flags: c_int) -> c_int;
    fn grantpt(fd: c_int) -> c_int;
    fn unlockpt(fd: c_int) -> c_int;
    fn ptsname_r(fd: c_int, buf: *mut c_char, len: usize) -> c_int;
    fn mmap(
        addr: *mut c_void,
        len: usize,
        prot: c_int,
        flags: c_int,
        fd: c_int,
        offset: i64,
    ) -> *mut c_void;
    fn munmap(addr: *mut c_void, len: usize) -> c_int;
    fn mlock(addr: *const c_void, len: usize) -> c_int;
    fn madvise(addr: *mut c_void, len: usize, advice: c_int) -> c_int;
    fn prctl(option: c_int, ...) -> c_int;
    fn signal(number: c_int, handler: extern "C" fn(c_int)) -> usize;
    fn geteuid() -> u32;
}

fn check(value: c_int) -> io::Result<()> {
    if value < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn read_ioctl<T>(file: &File, request: c_ulong, value: &mut T) -> io::Result<()> {
    // Each caller supplies the structure corresponding to the Linux ioctl number.
    check(unsafe { ioctl(file.as_raw_fd(), request, value as *mut T) })
}

fn number_ioctl(file: &File, request: c_ulong, value: c_ulong) -> io::Result<()> {
    check(unsafe { ioctl(file.as_raw_fd(), request, value) })
}

pub fn protect_process(handler: extern "C" fn(c_int)) -> io::Result<()> {
    // Root is required for the VT, framebuffer and raw input devices.
    if unsafe { geteuid() } != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "FLT requires root",
        ));
    }
    // PR_SET_DUMPABLE=0. The login command has its own process and address space.
    check(unsafe { prctl(4, 0 as c_ulong, 0 as c_ulong, 0 as c_ulong, 0 as c_ulong) })?;
    for sig in [1, 2, 10, 12, 15] {
        if unsafe { signal(sig, handler) } == usize::MAX {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

#[repr(C)]
#[derive(Default)]
struct VtState {
    active: u16,
    signal: u16,
    state: u16,
}

#[repr(C)]
#[derive(Default)]
struct VtMode {
    mode: u8,
    wait: u8,
    release: i16,
    acquire: i16,
    spare: i16,
}

pub struct Vt {
    control: File,
    device: File,
    number: u16,
    old_mode: u64,
    old_vt: VtMode,
    old_keyboard: u64,
}
impl Vt {
    pub fn open(number: u16) -> io::Result<Self> {
        let control = File::open("/dev/tty0")?;
        let device = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(NOCTTY)
            .open(format!("/dev/tty{number}"))?;
        let mut old_mode: c_int = 0;
        let mut old_keyboard: c_int = 0;
        read_ioctl(&device, KDGETMODE, &mut old_mode)?;
        read_ioctl(&device, KDGKBMODE, &mut old_keyboard)?;
        let mut old_vt = VtMode::default();
        read_ioctl(&device, VT_GETMODE, &mut old_vt)?;
        if old_mode != 0 || old_vt.mode != 0 {
            return Err(io::Error::new(
                io::ErrorKind::ResourceBusy,
                "VT is already in graphics mode",
            ));
        }
        Ok(Self {
            control,
            device,
            number,
            old_mode: old_mode as u64,
            old_keyboard: old_keyboard as u64,
            old_vt,
        })
    }

    pub fn enter(&self) -> io::Result<()> {
        let mut mode = VtMode {
            mode: 1,
            release: 10,
            acquire: 12,
            ..VtMode::default()
        };
        read_ioctl(&self.device, VT_SETMODE, &mut mode)?;
        number_ioctl(&self.device, KDSKBMODE, 4)?; // K_OFF
        number_ioctl(&self.device, KDSETMODE, 1) // KD_GRAPHICS
    }

    pub fn acknowledge_switch(&self, acquire: bool) -> io::Result<()> {
        number_ioctl(&self.device, VT_RELDISP, if acquire { 2 } else { 1 })
    }

    pub fn is_active(&self) -> io::Result<bool> {
        let mut state = VtState::default();
        read_ioctl(&self.control, VT_GETSTATE, &mut state)?;
        Ok(state.active == self.number)
    }

    pub fn switch(&self, number: u16) -> io::Result<()> {
        number_ioctl(&self.control, VT_ACTIVATE, number.into())
    }

    pub fn font(&self) -> io::Result<Font> {
        #[repr(C)]
        struct FontOp {
            op: u32,
            flags: u32,
            width: u32,
            height: u32,
            count: u32,
            data: *mut u8,
        }
        #[repr(C)]
        #[derive(Clone, Copy, Default)]
        struct Pair {
            code: u16,
            glyph: u16,
        }
        #[repr(C)]
        struct UniMap {
            len: u16,
            entries: *mut Pair,
        }

        let mut bytes = vec![0; 512 * 32 * 4];
        let mut op = FontOp {
            op: 1,
            flags: 0,
            width: 32,
            height: 32,
            count: 512,
            data: bytes.as_mut_ptr(),
        };
        read_ioctl(&self.device, KDFONTOP, &mut op)?;
        if !(1..=32).contains(&op.width)
            || !(1..=32).contains(&op.height)
            || !(1..=512).contains(&op.count)
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "unsupported kernel console font",
            ));
        }
        let mut entries = vec![Pair::default(); u16::MAX as usize];
        let mut map = UniMap {
            len: u16::MAX,
            entries: entries.as_mut_ptr(),
        };
        read_ioctl(&self.device, 0x4b66, &mut map)?; // GIO_UNIMAP
        let glyphs = entries[..map.len as usize]
            .iter()
            .filter_map(|pair| char::from_u32(pair.code.into()).map(|ch| (ch, pair.glyph as usize)))
            .filter(|(_, index)| *index < op.count as usize)
            .collect();
        Ok(Font {
            width: op.width as usize,
            height: op.height as usize,
            bytes,
            glyphs,
        })
    }
}
impl Drop for Vt {
    fn drop(&mut self) {
        let _ = number_ioctl(&self.device, KDSKBMODE, self.old_keyboard);
        let _ = number_ioctl(&self.device, KDSETMODE, self.old_mode);
        let _ = read_ioctl(&self.device, VT_SETMODE, &mut self.old_vt);
    }
}

pub struct Font {
    pub width: usize,
    pub height: usize,
    bytes: Vec<u8>,
    glyphs: HashMap<char, usize>,
}

impl Font {
    fn bit(&self, ch: char, x: usize, y: usize) -> bool {
        let glyph = self
            .glyphs
            .get(&ch)
            .or_else(|| self.glyphs.get(&'?'))
            .copied()
            .unwrap_or(0);
        let pitch = self.width.div_ceil(8);
        self.bytes[(glyph * 32 + y) * pitch + x / 8] & (0x80 >> (x % 8)) != 0
    }
}

#[repr(C)]
#[derive(Default)]
struct BitField {
    offset: u32,
    length: u32,
    msb_right: u32,
}

#[repr(C)]
#[derive(Default)]
struct VarInfo {
    width: u32,
    height: u32,
    virtual_width: u32,
    virtual_height: u32,
    xoffset: u32,
    yoffset: u32,
    bits_per_pixel: u32,
    grayscale: u32,
    red: BitField,
    green: BitField,
    blue: BitField,
    transparency: BitField,
    remainder: [u32; 20],
}

#[repr(C)]
#[derive(Default)]
struct FixInfo {
    id: [u8; 16],
    smem_start: c_ulong,
    smem_len: u32,
    kind: u32,
    type_aux: u32,
    visual: u32,
    xpanstep: u16,
    ypanstep: u16,
    ywrapstep: u16,
    line_length: u32,
    mmio_start: c_ulong,
    mmio_len: u32,
    accel: u32,
    capabilities: u16,
    reserved: [u16; 2],
}

pub struct Framebuffer {
    file: File,
    var: VarInfo,
    pitch: usize,
    bytes: Vec<u8>,
    painted_rows: Vec<Vec<(char, u32, u32, bool)>>,
    pub width: usize,
    pub height: usize,
}
impl Framebuffer {
    pub fn open() -> io::Result<Self> {
        let file = OpenOptions::new().read(true).write(true).open("/dev/fb0")?;
        let mut var = VarInfo::default();
        let mut fix = FixInfo::default();
        read_ioctl(&file, 0x4600, &mut var)?;
        read_ioctl(&file, 0x4602, &mut fix)?;
        let (width, height, pitch) = (
            var.width as usize,
            var.height as usize,
            fix.line_length as usize,
        );
        let fields = [&var.red, &var.green, &var.blue];
        let x = var.xoffset as usize;
        let y = var.yoffset as usize;
        if fix.kind != 0
            || fix.visual != 2
            || var.bits_per_pixel != 32
            || var.grayscale != 0
            || fields
                .iter()
                .any(|f| f.length != 8 || f.offset > 24 || f.msb_right != 0)
            || width == 0
            || width > 4096
            || height == 0
            || height > 2160
            || (x + width) * 4 > pitch
            || ((y + height - 1) as u64 * pitch as u64 + ((x + width) * 4) as u64)
                > fix.smem_len.into()
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "FLT requires a packed 32-bit true-color framebuffer up to 4096x2160",
            ));
        }
        Ok(Self {
            file,
            var,
            pitch,
            bytes: vec![0; width * height * 4],
            painted_rows: Vec::new(),
            width,
            height,
        })
    }

    fn pixel(&self, color: u32) -> [u8; 4] {
        (((color >> 16 & 255) << self.var.red.offset)
            | ((color >> 8 & 255) << self.var.green.offset)
            | ((color & 255) << self.var.blue.offset))
            .to_ne_bytes()
    }

    pub fn paint(
        &mut self,
        font: &Font,
        terminal: &Terminal,
        pointer: Option<usize>,
        redraw: bool,
    ) -> io::Result<()> {
        if redraw {
            self.painted_rows.clear();
        }
        let full = self.painted_rows.is_empty();
        self.painted_rows.resize_with(terminal.rows, Vec::new);
        let cursor = terminal.cursor_position();
        for y in 0..terminal.rows {
            let cells: Vec<_> = terminal
                .viewport_row(y)
                .iter()
                .enumerate()
                .map(|(x, cell)| {
                    let index = y * terminal.cols + x;
                    let mut fg = cell.fg;
                    let mut bg = cell.bg;
                    if terminal.selected(index) || cursor == Some(index) {
                        std::mem::swap(&mut fg, &mut bg);
                    }
                    if pointer == Some(index) {
                        bg = 0x545454;
                    }
                    (cell.ch, fg, bg, cell.bold)
                })
                .collect();
            if cells == self.painted_rows[y] {
                continue;
            }
            for (x, &(ch, fg, bg, bold)) in cells.iter().enumerate() {
                let fg = self.pixel(fg);
                let bg = self.pixel(bg);
                for dy in 0..font.height {
                    for dx in 0..font.width {
                        let offset =
                            ((y * font.height + dy) * self.width + x * font.width + dx) * 4;
                        let set =
                            font.bit(ch, dx, dy) || bold && dx > 0 && font.bit(ch, dx - 1, dy);
                        self.bytes[offset..offset + 4].copy_from_slice(if set { &fg } else { &bg });
                    }
                }
            }
            self.painted_rows[y] = cells;
            self.flush_lines(y * font.height, (y + 1) * font.height)?;
        }
        if full {
            self.flush_lines(terminal.rows * font.height, self.height)?;
        }
        Ok(())
    }

    fn flush_lines(&mut self, start: usize, end: usize) -> io::Result<()> {
        if start == end {
            return Ok(());
        }
        let line = self.width * 4;
        let base = self.var.yoffset as usize * self.pitch + self.var.xoffset as usize * 4;
        if line == self.pitch {
            self.file
                .seek(SeekFrom::Start((base + start * line) as u64))?;
            self.file.write_all(&self.bytes[start * line..end * line])
        } else {
            for y in start..end {
                self.file
                    .seek(SeekFrom::Start((base + y * self.pitch) as u64))?;
                self.file.write_all(&self.bytes[y * line..(y + 1) * line])?;
            }
            Ok(())
        }
    }
}

pub fn login_pty(
    cols: usize,
    rows: usize,
    width: usize,
    height: usize,
    program: &str,
) -> io::Result<(File, Child)> {
    use std::os::fd::FromRawFd;
    #[repr(C)]
    struct WinSize {
        rows: u16,
        cols: u16,
        width: u16,
        height: u16,
    }
    // Linux O_RDWR | O_CLOEXEC. Ownership transfers to File immediately.
    let fd = unsafe { posix_openpt(2 | 0o2000000 | NOCTTY | NONBLOCK) };
    check(fd)?;
    let master = unsafe { File::from_raw_fd(fd) };
    check(unsafe { grantpt(fd) })?;
    check(unsafe { unlockpt(fd) })?;
    let mut path = [0u8; 128];
    let result = unsafe { ptsname_r(fd, path.as_mut_ptr().cast(), path.len()) };
    if result != 0 {
        return Err(io::Error::from_raw_os_error(result));
    }
    let path = std::ffi::CStr::from_bytes_until_nul(&path).map_err(io::Error::other)?;
    let slave = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(NOCTTY)
        .open(std::path::Path::new(std::ffi::OsStr::from_bytes(
            path.to_bytes(),
        )))?;
    let mut size = WinSize {
        rows: rows as u16,
        cols: cols as u16,
        width: width as u16,
        height: height as u16,
    };
    read_ioctl(&master, TIOCSWINSZ, &mut size)?;
    let mut command = Command::new(program);
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("TERM", "xterm-256color")
        .env("COLORTERM", "truecolor")
        .env("LANG", "C.UTF-8")
        .stdin(Stdio::from(slave.try_clone()?))
        .stdout(Stdio::from(slave.try_clone()?))
        .stderr(Stdio::from(slave));
    // pre_exec runs after std installs the slave on fd 0. Only system calls
    // and error construction are used between fork and exec.
    unsafe {
        command.pre_exec(|| {
            check(setsid())?;
            check(ioctl(0, TIOCSCTTY, 0 as c_ulong))
        });
    }
    Ok((master, command.spawn()?))
}

pub const CLIPBOARD_LIMIT: usize = 100 * 1024 * 1024;

pub struct Clipboard {
    ptr: NonNull<u8>,
    len: usize,
}
impl Clipboard {
    pub fn allocate(len: usize) -> io::Result<Self> {
        if len == 0 || len > CLIPBOARD_LIMIT {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "clipboard size outside bounds",
            ));
        }
        // Anonymous, private, readable and writable. A failed lock rejects the
        // copy, so clipboard pages cannot get written to swap.
        let raw = unsafe { mmap(std::ptr::null_mut(), len, 3, 0x22, -1, 0) };
        if raw as isize == -1 {
            return Err(io::Error::last_os_error());
        }
        let ptr = NonNull::new(raw.cast()).expect("Linux mmap returned a null mapping");
        let mapping = Self { ptr, len };
        check(unsafe { madvise(raw, len, 16) })?; // MADV_DONTDUMP
        check(unsafe { madvise(raw, len, 10) })?; // MADV_DONTFORK
        check(unsafe { mlock(raw, len) })?;
        Ok(mapping)
    }

    pub fn bytes(&self) -> &[u8] {
        // Mapping is live and owned exclusively by this object.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }
    pub fn fill(&mut self, terminal: &Terminal) {
        let mut offset = 0;
        let destination = unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) };
        terminal.selection_chars(|ch| {
            let end = offset + ch.len_utf8();
            ch.encode_utf8(&mut destination[offset..end]);
            offset = end;
        });
    }
}
impl Drop for Clipboard {
    fn drop(&mut self) {
        // Volatile writes prevent elimination of the wipe before unmapping.
        for offset in 0..self.len {
            unsafe { self.ptr.as_ptr().add(offset).write_volatile(0) };
        }
        unsafe { munmap(self.ptr.as_ptr().cast(), self.len) };
    }
}

pub fn axis_range(file: &File, code: u16) -> Option<(i32, i32)> {
    // EVIOCGABS(code), reading struct input_absinfo (six i32 fields).
    let mut info = [0i32; 6];
    read_ioctl(file, 0x80184540 + c_ulong::from(code), &mut info).ok()?;
    (info[1] < info[2]).then_some((info[1], info[2]))
}
