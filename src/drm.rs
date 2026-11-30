// Single-output DRM/KMS backend. Layouts match the Linux drm_mode.h UAPI.
use crate::os::{self as io, File, RDWR};
use alloc::{format, vec};
use core::ptr::NonNull;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Mode {
    clock: u32,
    width: u16,
    hsync_start: u16,
    hsync_end: u16,
    htotal: u16,
    hskew: u16,
    height: u16,
    vsync_start: u16,
    vsync_end: u16,
    vtotal: u16,
    vscan: u16,
    refresh: u32,
    flags: u32,
    kind: u32,
    name: [u8; 32],
}

#[repr(C)]
#[derive(Default)]
struct Resources {
    pointers: [u64; 4],
    counts: [u32; 4],
    limits: [u32; 4],
}

#[repr(C)]
#[derive(Default)]
struct Connector {
    encoders: u64,
    modes: u64,
    properties: u64,
    values: u64,
    mode_count: u32,
    property_count: u32,
    encoder_count: u32,
    encoder: u32,
    id: u32,
    kind: u32,
    kind_id: u32,
    connected: u32,
    width_mm: u32,
    height_mm: u32,
    subpixel: u32,
    pad: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Crtc {
    connectors: u64,
    count: u32,
    id: u32,
    fb: u32,
    x: u32,
    y: u32,
    gamma_size: u32,
    mode_valid: u32,
    mode: Mode,
}

#[repr(C)]
#[derive(Default)]
struct Encoder {
    id: u32,
    kind: u32,
    crtc: u32,
    possible: u32,
    clones: u32,
}

#[repr(C)]
#[derive(Default)]
struct DumbBuffer {
    height: u32,
    width: u32,
    bpp: u32,
    flags: u32,
    handle: u32,
    pitch: u32,
    size: u64,
}

#[repr(C)]
struct DumbMap {
    handle: u32,
    pad: u32,
    offset: u64,
}

#[repr(C)]
struct Fb {
    id: u32,
    width: u32,
    height: u32,
    pitch: u32,
    bpp: u32,
    depth: u32,
    handle: u32,
}

#[repr(C)]
struct Dirty {
    fb: u32,
    flags: u32,
    color: u32,
    count: u32,
    clips: u64,
}

fn request<T>(fd: &File, code: usize, value: &mut T) -> io::Result<()> {
    let command = 0xc000_6400 | (core::mem::size_of::<T>() << 16) | code;
    // Each request supplies the exact structure defined by the DRM UAPI.
    unsafe { fd.ioctl(command, value as *mut T as usize) }
}

fn master(fd: &File, get: bool) -> io::Result<()> {
    unsafe { fd.ioctl(if get { 0x641e } else { 0x641f }, 0) }
}

fn probe(fd: &File) -> io::Result<(u32, u32, Mode)> {
    let mut resources = Resources::default();
    request(fd, 0xa0, &mut resources)?;
    let mut crtcs = vec![0u32; bounded(resources.counts[1])?];
    let mut connectors = vec![0u32; bounded(resources.counts[2])?];
    resources.pointers[1] = crtcs.as_mut_ptr() as u64;
    resources.pointers[2] = connectors.as_mut_ptr() as u64;
    resources.counts[0] = 0;
    resources.counts[3] = 0;
    request(fd, 0xa0, &mut resources)?;
    if resources.counts[1] as usize > crtcs.len() || resources.counts[2] as usize > connectors.len()
    {
        return Err(io::Error::new(
            io::ErrorKind::ResourceBusy,
            "DRM outputs changed during detection",
        ));
    }
    crtcs.truncate(resources.counts[1] as usize);
    connectors.truncate(resources.counts[2] as usize);
    for id in connectors {
        let mut connector = Connector {
            id,
            ..Connector::default()
        };
        request(fd, 0xa7, &mut connector)?;
        if connector.connected != 1 || connector.mode_count == 0 {
            continue;
        }
        let mut modes = vec![Mode::default(); bounded(connector.mode_count)?];
        let mut encoders = vec![0u32; bounded(connector.encoder_count)?];
        connector.modes = modes.as_mut_ptr() as u64;
        connector.encoders = encoders.as_mut_ptr() as u64;
        connector.property_count = 0;
        request(fd, 0xa7, &mut connector)?;
        if connector.connected != 1
            || connector.mode_count as usize > modes.len()
            || connector.encoder_count as usize > encoders.len()
        {
            continue;
        }
        modes.truncate(connector.mode_count as usize);
        encoders.truncate(connector.encoder_count as usize);
        if connector.encoder != 0 {
            encoders.retain(|encoder| *encoder != connector.encoder);
            encoders.insert(0, connector.encoder);
        }
        for id in encoders {
            let mut encoder = Encoder {
                id,
                ..Encoder::default()
            };
            request(fd, 0xa6, &mut encoder)?;
            let crtc = if encoder.crtc != 0 {
                encoder.crtc
            } else if let Some(id) = crtcs
                .iter()
                .enumerate()
                .take(32)
                .find_map(|(index, id)| (encoder.possible & (1 << index) != 0).then_some(*id))
            {
                id
            } else {
                continue;
            };
            let mut previous = Crtc {
                id: crtc,
                ..Crtc::default()
            };
            request(fd, 0xa1, &mut previous)?;
            let size_ok =
                |mode: &Mode| (1..=4096).contains(&mode.width) && (1..=2160).contains(&mode.height);
            let best = if previous.mode_valid != 0 && size_ok(&previous.mode) {
                Some(previous.mode)
            } else {
                modes
                    .iter()
                    .filter(|mode| size_ok(mode))
                    .max_by_key(|mode| {
                        (
                            mode.kind & (1 << 3) != 0,
                            u32::from(mode.width) * u32::from(mode.height),
                        )
                    })
                    .copied()
            };
            if let Some(mode) = best {
                return Ok((connector.id, crtc, mode));
            }
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "no supported connected DRM output",
    ))
}

fn bounded(count: u32) -> io::Result<usize> {
    if count <= 1024 {
        Ok(count as usize)
    } else {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "DRM resource list exceeds supported size",
        ))
    }
}

pub struct Drm {
    fd: File,
    connector: u32,
    crtc: u32,
    mode: Mode,
    buffer: DumbBuffer,
    fb: u32,
    mapping: Option<NonNull<u8>>,
    previous: Option<Crtc>,
}

impl Drm {
    pub fn open() -> io::Result<Self> {
        let mut last = io::Error::new(io::ErrorKind::NotFound, "no DRM device");
        for index in 0..16 {
            let fd = match File::open(&format!("/dev/dri/card{index}"), RDWR) {
                Ok(fd) => fd,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => {
                    last = error;
                    continue;
                }
            };
            match Self::open_card(fd) {
                Ok(card) => return Ok(card),
                Err(error) => last = error,
            }
        }
        Err(last)
    }

    fn open_card(fd: File) -> io::Result<Self> {
        master(&fd, true)?;
        let (connector, crtc, mode) = probe(&fd)?;
        let width = u32::from(mode.width);
        let height = u32::from(mode.height);
        let mut display = Self {
            fd,
            connector,
            crtc,
            mode,
            fb: 0,
            mapping: None,
            previous: None,
            buffer: DumbBuffer {
                width,
                height,
                bpp: 32,
                ..DumbBuffer::default()
            },
        };
        request(&display.fd, 0xb2, &mut display.buffer)?;
        if display.buffer.pitch < width * 4
            || display.buffer.size < u64::from(display.buffer.pitch) * u64::from(height)
            || display.buffer.size > 64 * 1024 * 1024
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "invalid DRM buffer dimensions",
            ));
        }
        let mut fb = Fb {
            id: 0,
            width,
            height,
            pitch: display.buffer.pitch,
            bpp: 32,
            depth: 24,
            handle: display.buffer.handle,
        };
        request(&display.fd, 0xae, &mut fb)?;
        display.fb = fb.id;
        let mut map = DumbMap {
            handle: display.buffer.handle,
            pad: 0,
            offset: 0,
        };
        request(&display.fd, 0xb3, &mut map)?;
        let mapped = display
            .fd
            .map_shared(display.buffer.size as usize, map.offset)?;
        display.mapping = NonNull::new(mapped);
        display.resume()?;
        Ok(display)
    }

    pub fn width(&self) -> usize {
        self.buffer.width as usize
    }
    pub fn height(&self) -> usize {
        self.buffer.height as usize
    }

    pub fn resume(&mut self) -> io::Result<()> {
        if self.previous.is_some() {
            return Ok(());
        }
        master(&self.fd, true)?;
        let mut previous = Crtc {
            id: self.crtc,
            ..Crtc::default()
        };
        request(&self.fd, 0xa1, &mut previous)?;
        let mut current = Crtc {
            connectors: &self.connector as *const u32 as u64,
            count: 1,
            id: self.crtc,
            fb: self.fb,
            mode_valid: 1,
            mode: self.mode,
            ..Crtc::default()
        };
        request(&self.fd, 0xa2, &mut current)?;
        self.previous = Some(previous);
        Ok(())
    }

    pub fn pause(&mut self) {
        if let Some(mut previous) = self.previous.take() {
            if previous.mode_valid != 0 {
                previous.connectors = &self.connector as *const u32 as u64;
                previous.count = 1;
            }
            let _ = request(&self.fd, 0xa2, &mut previous);
            let _ = master(&self.fd, false);
        }
    }

    pub fn write_rows(&mut self, start: usize, end: usize, pixels: &[u8]) {
        let map = self.mapping.expect("live DRM mapping");
        let line = self.width() * 4;
        for row in start..end {
            let src = &pixels[row * line..(row + 1) * line];
            // The ABI-validated pitch and size cover every visible row.
            unsafe {
                core::ptr::copy_nonoverlapping(
                    src.as_ptr(),
                    map.as_ptr().add(row * self.buffer.pitch as usize),
                    line,
                )
            };
        }
    }

    pub fn present(&self) -> io::Result<()> {
        let mut dirty = Dirty {
            fb: self.fb,
            flags: 0,
            color: 0,
            count: 0,
            clips: 0,
        };
        match request(&self.fd, 0xb1, &mut dirty) {
            Err(error) if matches!(error.raw_os_error(), Some(22 | 38 | 95)) => Ok(()),
            result => result,
        }
    }
}
impl Drop for Drm {
    fn drop(&mut self) {
        self.pause();
        if let Some(map) = self.mapping.take() {
            unsafe { io::unmap(map.as_ptr(), self.buffer.size as usize) };
        }
        if self.fb != 0 {
            let _ = request(&self.fd, 0xaf, &mut self.fb);
        }
        if self.buffer.handle != 0 {
            let _ = request(&self.fd, 0xb4, &mut self.buffer.handle);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn kernel_layouts() {
        use core::mem::size_of;
        assert_eq!(size_of::<Mode>(), 68);
        assert_eq!(size_of::<Resources>(), 64);
        assert_eq!(size_of::<Connector>(), 80);
        assert_eq!(size_of::<Crtc>(), 104);
        assert_eq!(size_of::<Encoder>(), 20);
        assert_eq!(size_of::<DumbBuffer>(), 32);
    }
}
