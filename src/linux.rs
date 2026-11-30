use crate::bitmap::Bitmap;
use crate::console_font;
use crate::os::{self as io, Child, File, NOCTTY, NONBLOCK, RDWR};
use crate::terminal::{Cell, Terminal};
use alloc::{collections::BTreeMap, format, vec, vec::Vec};
use core::ptr::NonNull;

const KDFONTOP: usize = 0x4b72;
const KDSETMODE: usize = 0x4b3a;
const KDGETMODE: usize = 0x4b3b;
const KDSKBMODE: usize = 0x4b45;
const KDGKBMODE: usize = 0x4b44;
const KDGKBLED: usize = 0x4b64;
const KDSKBLED: usize = 0x4b65;
const VT_GETSTATE: usize = 0x5603;
const VT_SETMODE: usize = 0x5602;
const VT_GETMODE: usize = 0x5601;
const VT_RELDISP: usize = 0x5605;
const VT_ACTIVATE: usize = 0x5606;
const TIOCSWINSZ: usize = 0x5414;

fn read_ioctl<T>(file: &File, request: usize, value: &mut T) -> io::Result<()> {
    // Each caller supplies the structure corresponding to the Linux ioctl number.
    unsafe { file.ioctl(request, value as *mut T as usize) }
}

fn number_ioctl(file: &File, request: usize, value: usize) -> io::Result<()> {
    unsafe { file.ioctl(request, value) }
}

pub fn protect_process(handler: extern "C" fn(i32)) -> io::Result<()> {
    if io::uid() != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "FLT requires root",
        ));
    }
    io::disable_dumps()?;
    for sig in [1, 2, 10, 12, 15] {
        io::install_signal(sig, handler)?;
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
    old_mode: usize,
    old_vt: VtMode,
    old_keyboard: usize,
}
impl Vt {
    pub fn open(number: u16) -> io::Result<Self> {
        let control = File::open("/dev/tty0", NOCTTY)?;
        let device = File::open(&format!("/dev/tty{number}"), RDWR | NOCTTY)?;
        let mut old_mode: i32 = 0;
        let mut old_keyboard: i32 = 0;
        read_ioctl(&device, KDGETMODE, &mut old_mode)?;
        read_ioctl(&device, KDGKBMODE, &mut old_keyboard)?;
        let mut old_vt = VtMode::default();
        read_ioctl(&device, VT_GETMODE, &mut old_vt)?;
        if old_mode != 0 || old_vt.mode != 0 {
            return Err(io::Error::new(
                io::ErrorKind::VtInUse,
                "VT is already owned by a graphics session or console process",
            ));
        }
        Ok(Self {
            control,
            device,
            number,
            old_mode: old_mode as usize,
            old_keyboard: old_keyboard as usize,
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

    pub fn key_symbol(&self, table: u8, key: u8) -> io::Result<u16> {
        #[repr(C)]
        struct KeyEntry {
            table: u8,
            key: u8,
            value: u16,
        }
        let mut entry = KeyEntry {
            table,
            key,
            value: 0,
        };
        read_ioctl(&self.device, 0x4b46, &mut entry)?; // KDGKBENT
        Ok(entry.value)
    }

    pub fn keyboard_led_flags(&self) -> io::Result<u8> {
        let mut flags = 0;
        read_ioctl(&self.device, KDGKBLED, &mut flags)?;
        Ok(flags)
    }

    pub fn set_keyboard_led_flags(&self, flags: u8) -> io::Result<()> {
        number_ioctl(&self.device, KDSKBLED, flags.into())
    }

    pub fn composition(&self) -> io::Result<Vec<[u32; 3]>> {
        #[repr(C)]
        struct Diacritics {
            count: u32,
            entries: [[u32; 3]; 256],
        }
        let mut table = Diacritics {
            count: 0,
            entries: [[0; 3]; 256],
        };
        read_ioctl(&self.device, 0x4bfa, &mut table)?; // KDGKBDIACRUC
        Ok(table.entries[..(table.count as usize).min(256)].to_vec())
    }

    pub fn font(&self) -> Font {
        let mut font = match self.kernel_font() {
            Ok(font) => font,
            Err(error) => {
                io::log(format_args!(
                    "flt: kernel fallback font unavailable ({error}), using built-in fallback"
                ));
                Font::builtin()
            }
        };
        font.fallback = match Bitmap::load("/etc/flt/unifont.hex") {
            Ok(fallback) => {
                io::log(format_args!(
                    "flt: loaded {} fallback glyphs",
                    fallback.len()
                ));
                Some(fallback)
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => {
                io::log(format_args!("flt: skipping fallback font: {error}"));
                None
            }
        };
        font
    }

    fn kernel_font(&self) -> io::Result<Font> {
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
            bitmap_width: op.width as usize,
            bitmap_height: op.height as usize,
            bytes,
            glyphs,
            fallback: None,
            console_glyphs: console_font::Glyphs::new(),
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
    bitmap_width: usize,
    bitmap_height: usize,
    bytes: Vec<u8>,
    glyphs: BTreeMap<char, usize>,
    fallback: Option<Bitmap>,
    console_glyphs: console_font::Glyphs,
}

impl Font {
    fn builtin() -> Self {
        let mut bytes = Vec::new();
        let mut glyphs = BTreeMap::new();
        for &(start, range) in crate::builtin_font::RANGES {
            for (offset, glyph) in range.iter().enumerate() {
                let ch =
                    char::from_u32(start + offset as u32).expect("valid built-in font code point");
                glyphs.insert(ch, bytes.len() / 32);
                for row in glyph {
                    // Match the console's MSB-first rows and double the height.
                    bytes.extend([row.reverse_bits(); 2]);
                }
                bytes.extend([0; 16]);
            }
        }
        Self {
            width: 8,
            height: 16,
            bitmap_width: 8,
            bitmap_height: 16,
            bytes,
            glyphs,
            fallback: None,
            console_glyphs: console_font::Glyphs::new(),
        }
    }

    pub fn set_zoom(&mut self, zoom: usize) {
        self.console_glyphs.set_zoom(zoom);
        (self.width, self.height) = console_font::ZOOM_SIZES[zoom];
    }

    fn bit(&self, glyph: usize, x: usize, y: usize) -> bool {
        let pitch = self.bitmap_width.div_ceil(8);
        let x = x * self.bitmap_width / self.width;
        let y = y * self.bitmap_height / self.height;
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
    smem_start: usize,
    smem_len: u32,
    kind: u32,
    type_aux: u32,
    visual: u32,
    xpanstep: u16,
    ypanstep: u16,
    ywrapstep: u16,
    line_length: u32,
    mmio_start: usize,
    mmio_len: u32,
    accel: u32,
    capabilities: u16,
    reserved: [u16; 2],
}

enum DisplayTarget {
    Framebuffer {
        file: File,
        pitch: usize,
        base: usize,
        shifts: [u32; 3],
    },
    Drm(crate::drm::Drm),
}

pub struct Display {
    target: DisplayTarget,
    bytes: Vec<u8>,
    painted_rows: Vec<Vec<Cell>>,
    paint_row: Vec<Cell>,
    pub width: usize,
    pub height: usize,
}

pub fn supported_display_size(width: usize, height: usize) -> bool {
    (1..=8192).contains(&width) && (1..=8192).contains(&height) && width * height <= 8192 * 4320
}

impl Display {
    pub fn open(active: bool) -> io::Result<Self> {
        if active {
            match crate::drm::Drm::open() {
                Ok(drm) => {
                    let (width, height) = drm.size().expect("DRM has a connected output");
                    io::log(format_args!("flt: DRM/KMS display {width}x{height}"));
                    return Ok(Self::new(DisplayTarget::Drm(drm), width, height));
                }
                Err(error) => io::log(format_args!(
                    "flt: DRM unavailable ({error}), trying framebuffer"
                )),
            }
        }
        Self::open_framebuffer()
    }

    fn new(target: DisplayTarget, width: usize, height: usize) -> Self {
        Self {
            target,
            bytes: vec![0; width * height * 4],
            painted_rows: Vec::new(),
            paint_row: Vec::new(),
            width,
            height,
        }
    }

    pub fn pause(&mut self) {
        if let DisplayTarget::Drm(drm) = &mut self.target {
            drm.pause();
        }
    }

    pub fn resume(&mut self) -> io::Result<()> {
        if let DisplayTarget::Drm(drm) = &mut self.target {
            drm.resume()?;
        }
        Ok(())
    }

    pub fn check_hotplug(&mut self) -> bool {
        match &mut self.target {
            DisplayTarget::Drm(drm) => drm.check_hotplug(),
            DisplayTarget::Framebuffer { .. } => false,
        }
    }

    pub fn preferred_size(&self) -> (usize, usize) {
        if let DisplayTarget::Drm(drm) = &self.target
            && let Some(size) = drm.size()
        {
            return size;
        }
        (self.width, self.height)
    }

    pub fn resize(&mut self, width: usize, height: usize) {
        if (self.width, self.height) != (width, height) {
            self.bytes = Vec::new();
            self.bytes = vec![0; width * height * 4];
            self.painted_rows.clear();
            (self.width, self.height) = (width, height);
        }
    }

    fn open_framebuffer() -> io::Result<Self> {
        let file = File::open("/dev/fb0", RDWR)?;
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
            || !supported_display_size(width, height)
            || (x + width) * 4 > pitch
            || ((y + height - 1) as u64 * pitch as u64 + ((x + width) * 4) as u64)
                > fix.smem_len.into()
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "FLT requires a packed 32-bit true-color framebuffer up to 8192x4320",
            ));
        }
        let shifts = [var.red.offset, var.green.offset, var.blue.offset];
        let base = y * pitch + x * 4;
        io::log(format_args!("flt: framebuffer display {width}x{height}"));
        Ok(Self::new(
            DisplayTarget::Framebuffer {
                file,
                pitch,
                base,
                shifts,
            },
            width,
            height,
        ))
    }

    fn pixel(&self, color: u32) -> [u8; 4] {
        let [r, g, b] = match &self.target {
            DisplayTarget::Drm(_) => [16, 8, 0],
            DisplayTarget::Framebuffer { shifts, .. } => *shifts,
        };
        (((color >> 16 & 255) << r) | ((color >> 8 & 255) << g) | ((color & 255) << b))
            .to_ne_bytes()
    }

    pub fn paint(
        &mut self,
        font: &Font,
        terminal: &Terminal,
        pointer: Option<usize>,
        redraw: bool,
    ) -> io::Result<()> {
        let full = redraw || self.painted_rows.is_empty();
        if full {
            let used_width = terminal.cols * font.width * 4;
            let used_height = terminal.rows * font.height;
            let (text, bottom) = self.bytes.split_at_mut(used_height * self.width * 4);
            for line in text.chunks_exact_mut(self.width * 4) {
                line[used_width..].fill(0);
            }
            bottom.fill(0);
        }
        self.painted_rows.resize_with(terminal.rows, Vec::new);
        let cursor = terminal.cursor_position();
        let selection = terminal.selection_range();
        let mut updated = match &mut self.target {
            DisplayTarget::Drm(drm) => drm.set_viewports(
                (terminal.cols, terminal.rows),
                (font.width, font.height),
                cursor,
            ),
            DisplayTarget::Framebuffer { .. } => false,
        };
        for y in 0..terminal.rows {
            let first = y * terminal.cols;
            let last = first + terminal.cols - 1;
            let in_row = |index: &usize| (first..=last).contains(index);
            let cursor = cursor.filter(in_row);
            let pointer = pointer.filter(in_row);
            let selected = selection
                .filter(|&(start, end)| start <= last && end >= first)
                .map(|(start, end)| start.max(first)..=end.min(last));
            let row = terminal.viewport_row(y);
            if !full
                && cursor.is_none()
                && pointer.is_none()
                && selected.is_none()
                && row == self.painted_rows[y]
            {
                continue;
            }
            self.paint_row.clear();
            self.paint_row.extend_from_slice(row);
            if let Some(cell) = self.paint_row.last_mut().filter(|cell| cell.span == 2) {
                cell.ch = ' ';
                cell.marks = ['\0'; 3];
                cell.span = 1;
            }
            if let Some(range) = &selected {
                for index in range.clone() {
                    let cell = &mut self.paint_row[index - first];
                    core::mem::swap(&mut cell.fg, &mut cell.bg);
                }
            }
            if let Some(index) =
                cursor.filter(|index| !selected.as_ref().is_some_and(|range| range.contains(index)))
            {
                let cell = &mut self.paint_row[index - first];
                core::mem::swap(&mut cell.fg, &mut cell.bg);
            }
            if let Some(index) = pointer {
                self.paint_row[index - first].bg = 0x545454;
            }
            if !full && self.paint_row == self.painted_rows[y] {
                continue;
            }
            for (
                x,
                &Cell {
                    ch,
                    marks,
                    fg,
                    bg,
                    bold,
                    span,
                },
            ) in self.paint_row.iter().enumerate()
            {
                let previous = x.checked_sub(1).and_then(|i| self.paint_row.get(i));
                let base = if span == 0 {
                    previous.map_or(' ', |cell| cell.ch)
                } else {
                    ch
                };
                let wide = span != 1;
                let gray = if wide {
                    None
                } else {
                    font.console_glyphs.glyph(base, bold)
                };
                let primary = font.glyphs.get(&base).copied();
                let glyph = if gray.is_none() && primary.is_none() {
                    font.fallback.as_ref().and_then(|font| font.glyph(base))
                } else {
                    None
                };
                let primary = primary
                    .or_else(|| font.glyphs.get(&'?').copied())
                    .unwrap_or(0);
                let gray_marks = marks.map(|mark| {
                    if mark == '\0' {
                        None
                    } else {
                        font.console_glyphs.glyph(mark, bold)
                    }
                });
                let overlays = marks.map(|mark| {
                    if mark == '\0' {
                        return (None, None);
                    }
                    match font.glyphs.get(&mark).copied() {
                        Some(index) => (Some(index), None),
                        None => (
                            None,
                            font.fallback.as_ref().and_then(|font| font.glyph(mark)),
                        ),
                    }
                });
                let fg = self.pixel(fg);
                let bg = self.pixel(bg);
                for dy in 0..font.height {
                    for dx in 0..font.width {
                        let offset =
                            ((y * font.height + dy) * self.width + x * font.width + dx) * 4;
                        let offset_x = if span == 0 { dx + font.width } else { dx };
                        let bit = |column| {
                            if let Some(glyph) = glyph {
                                glyph.bit(column, dy, font.width, font.height, wide)
                            } else {
                                span != 0 && font.bit(primary, column, dy)
                            }
                        };
                        let index = dy * font.width + dx;
                        let mut coverage = if let Some(gray) = gray {
                            gray[index]
                        } else if bit(offset_x) || bold && offset_x > 0 && bit(offset_x - 1) {
                            255
                        } else {
                            0
                        };
                        for (gray, (bitmap, glyph)) in gray_marks.iter().zip(overlays) {
                            if let Some(gray) = gray {
                                coverage = coverage.max(gray[index]);
                            } else if bitmap.is_some_and(|index| font.bit(index, dx, dy))
                                || glyph.is_some_and(|glyph| {
                                    glyph.bit(dx, dy, font.width, font.height, false)
                                })
                            {
                                coverage = 255;
                            }
                        }
                        let color = match coverage {
                            0 => bg,
                            255 => fg,
                            alpha => {
                                let alpha = u16::from(alpha);
                                core::array::from_fn(|channel| {
                                    ((u16::from(fg[channel]) * alpha
                                        + u16::from(bg[channel]) * (255 - alpha)
                                        + 127)
                                        / 255) as u8
                                })
                            }
                        };
                        self.bytes[offset..offset + 4].copy_from_slice(&color);
                    }
                }
            }
            core::mem::swap(&mut self.painted_rows[y], &mut self.paint_row);
            updated = true;
            self.flush_lines(y * font.height, (y + 1) * font.height)?;
        }
        if full {
            self.flush_lines(terminal.rows * font.height, self.height)?;
        }
        if updated && let DisplayTarget::Drm(drm) = &mut self.target {
            drm.present(self.width * 4, &self.bytes)?;
        }
        Ok(())
    }

    fn flush_lines(&mut self, start: usize, end: usize) -> io::Result<()> {
        if start == end {
            return Ok(());
        }
        let line = self.width * 4;
        match &mut self.target {
            DisplayTarget::Drm(drm) => drm.write_rows(start, end, line, &self.bytes),
            DisplayTarget::Framebuffer {
                file, pitch, base, ..
            } => {
                if line == *pitch {
                    file.seek((*base + start * line) as u64)?;
                    file.write_all(&self.bytes[start * line..end * line])?;
                } else {
                    for y in start..end {
                        file.seek((*base + y * *pitch) as u64)?;
                        file.write_all(&self.bytes[y * line..(y + 1) * line])?;
                    }
                }
            }
        }
        Ok(())
    }
}

pub fn login_pty(
    cols: usize,
    rows: usize,
    width: usize,
    height: usize,
) -> io::Result<(File, Child)> {
    let master = File::open("/dev/ptmx", RDWR | NOCTTY | NONBLOCK)?;
    let mut index = 0u32;
    read_ioctl(&master, 0x80045430, &mut index)?; // TIOCGPTN
    read_ioctl(&master, 0x40045431, &mut 0i32)?; // TIOCSPTLCK
    let slave = File::open(&format!("/dev/pts/{index}"), RDWR | NOCTTY)?;
    resize_pty(&master, cols, rows, width, height)?;
    Ok((master, Child::spawn_login(&slave)?))
}

pub fn resize_pty(
    pty: &File,
    cols: usize,
    rows: usize,
    width: usize,
    height: usize,
) -> io::Result<()> {
    #[repr(C)]
    struct WinSize {
        rows: u16,
        cols: u16,
        width: u16,
        height: u16,
    }
    let mut size = WinSize {
        rows: rows as u16,
        cols: cols as u16,
        width: width as u16,
        height: height as u16,
    };
    read_ioctl(pty, TIOCSWINSZ, &mut size)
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
        let raw = io::map_anon(len)?;
        let ptr = NonNull::new(raw).expect("Linux mmap returned a null mapping");
        let mapping = Self { ptr, len };
        io::advise(raw, len, 16)?; // MADV_DONTDUMP
        io::advise(raw, len, 10)?; // MADV_DONTFORK
        io::lock(raw, len)?;
        Ok(mapping)
    }

    pub fn bytes(&self) -> &[u8] {
        // Mapping is live and owned exclusively by this object.
        unsafe { core::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }
    pub fn fill(&mut self, terminal: &Terminal) {
        let mut offset = 0;
        let destination = unsafe { core::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) };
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
        unsafe { io::unmap(self.ptr.as_ptr(), self.len) };
    }
}

pub fn axis_range(file: &File, code: u16) -> Option<(i32, i32)> {
    // EVIOCGABS(code), reading struct input_absinfo (six i32 fields).
    let mut info = [0i32; 6];
    read_ioctl(file, 0x80184540 + usize::from(code), &mut info).ok()?;
    (info[1] < info[2]).then_some((info[1], info[2]))
}

pub fn is_pointer_device(file: &File, has_absolute_axes: bool) -> bool {
    // EVIOCGBIT(EV_REL) reports relative axes, including X and Y in bits 0 and 1.
    let mut relative = 0u8;
    if read_ioctl(file, 0x80014522, &mut relative).is_ok() && relative & 3 == 3 {
        return true;
    }
    if !has_absolute_axes {
        return false;
    }
    // Absolute tablets and touchpads expose a pointer button or tool. Other
    // absolute devices, such as gamepads and sensors, do not move the mouse.
    const BUTTONS: [usize; 3] = [272, 320, 325]; // BTN_LEFT, BTN_TOOL_PEN, BTN_TOOL_FINGER
    let mut keys = [0u8; 41];
    read_ioctl(file, 0x80294521, &mut keys).is_ok()
        && BUTTONS
            .iter()
            .any(|&key| keys[key / 8] & (1 << (key % 8)) != 0)
}

#[cfg(test)]
mod tests {
    use super::{CLIPBOARD_LIMIT, Clipboard};
    use crate::os::ErrorKind;

    #[test]
    fn built_in_font_covers_login_text_and_console_graphics() {
        let font = super::Font::builtin();
        assert_eq!((font.width, font.height), (8, 16));
        for ch in ['A', '?', '┌', '─', '█'] {
            let glyph = font.glyphs[&ch];
            assert!((0..16).any(|y| (0..8).any(|x| font.bit(glyph, x, y))));
        }
        let space = font.glyphs[&' '];
        assert!((0..16).all(|y| (0..8).all(|x| !font.bit(space, x, y))));
    }

    #[test]
    fn rejects_empty_or_over_limit_clipboards_before_allocation() {
        assert_eq!(CLIPBOARD_LIMIT, 100 * 1024 * 1024);
        for size in [0, CLIPBOARD_LIMIT + 1, usize::MAX] {
            match Clipboard::allocate(size) {
                Err(error) => assert_eq!(error.kind(), ErrorKind::InvalidInput),
                Ok(_) => panic!("accepted out-of-bounds clipboard size"),
            }
        }
    }
}
