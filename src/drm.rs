// DRM/KMS console mirroring on one graphics card. Layouts match the Linux drm_mode.h UAPI.
use crate::os::{self as io, File, RDWR};
use alloc::{format, vec, vec::Vec};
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

fn resources(fd: &File) -> io::Result<(Vec<u32>, Vec<u32>)> {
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
    Ok((crtcs, connectors))
}

fn encoder(fd: &File, id: u32) -> io::Result<Encoder> {
    let mut encoder = Encoder {
        id,
        ..Encoder::default()
    };
    request(fd, 0xa6, &mut encoder)?;
    Ok(encoder)
}

fn connector(fd: &File, id: u32) -> io::Result<Connector> {
    let mut connector = Connector {
        id,
        ..Connector::default()
    };
    request(fd, 0xa7, &mut connector)?;
    Ok(connector)
}

fn current_crtc(fd: &File, id: u32) -> io::Result<Crtc> {
    let mut crtc = Crtc {
        id,
        ..Crtc::default()
    };
    request(fd, 0xa1, &mut crtc)?;
    Ok(crtc)
}

struct OutputPlan {
    connector: u32,
    assigned: u32,
    possible: u32,
    modes: Vec<Mode>,
}

fn probe(fd: &File) -> io::Result<Vec<(u32, u32, Mode)>> {
    let (crtcs, connectors) = resources(fd)?;
    let mut plans = Vec::new();
    for id in connectors {
        let mut connector = connector(fd, id)?;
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
        modes.retain(|mode| (1..=4096).contains(&mode.width) && (1..=2160).contains(&mode.height));
        if modes.is_empty() {
            continue;
        }
        encoders.truncate(connector.encoder_count as usize);
        let assigned = if connector.encoder != 0 {
            encoder(fd, connector.encoder)?.crtc
        } else {
            0
        };
        let mut possible = 0;
        for id in encoders {
            possible |= encoder(fd, id)?.possible;
        }
        plans.push(OutputPlan {
            connector: connector.id,
            assigned,
            possible,
            modes,
        });
    }

    // Keep the desktop's current connector routing wherever possible.
    plans.sort_by_key(|plan| plan.assigned == 0);
    let mut outputs = Vec::new();
    for plan in plans {
        let free = |id| !outputs.iter().any(|&(_, crtc, _)| crtc == id);
        let crtc = if plan.assigned != 0 && free(plan.assigned) {
            plan.assigned
        } else if let Some(crtc) = crtcs
            .iter()
            .copied()
            .enumerate()
            .take(32)
            .find_map(|(index, id)| ((plan.possible & (1 << index)) != 0 && free(id)).then_some(id))
        {
            crtc
        } else {
            io::log(format_args!(
                "flt: DRM connector {} has no unused display controller",
                plan.connector
            ));
            continue;
        };
        let previous = current_crtc(fd, crtc)?;
        let active = previous.mode_valid != 0
            && crtc == plan.assigned
            && (1..=4096).contains(&previous.mode.width)
            && (1..=2160).contains(&previous.mode.height);
        let mode = if active {
            previous.mode
        } else {
            *plan
                .modes
                .iter()
                .max_by_key(|mode| {
                    (
                        mode.kind & (1 << 3) != 0,
                        u32::from(mode.width) * u32::from(mode.height),
                    )
                })
                .expect("output plan has at least one mode")
        };
        outputs.push((plan.connector, crtc, mode));
    }
    if outputs.is_empty() {
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            "no supported connected DRM output",
        ))
    } else {
        Ok(outputs)
    }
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

struct SavedOutput {
    crtc: Crtc,
    connectors: Vec<u32>,
}

struct Output {
    connector: u32,
    crtc: u32,
    mode: Mode,
    buffer: DumbBuffer,
    fb: u32,
    mapping: Option<NonNull<u8>>,
    previous: Option<SavedOutput>,
}

impl Output {
    fn new(connector: u32, crtc: u32, mode: Mode) -> Self {
        Self {
            connector,
            crtc,
            mode,
            fb: 0,
            mapping: None,
            previous: None,
            buffer: DumbBuffer {
                width: mode.width.into(),
                height: mode.height.into(),
                bpp: 32,
                ..DumbBuffer::default()
            },
        }
    }

    fn allocate(&mut self, fd: &File) -> io::Result<()> {
        request(fd, 0xb2, &mut self.buffer)?;
        let width = self.buffer.width;
        let height = self.buffer.height;
        if self.buffer.pitch < width * 4
            || self.buffer.size < u64::from(self.buffer.pitch) * u64::from(height)
            || self.buffer.size > 64 * 1024 * 1024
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
            pitch: self.buffer.pitch,
            bpp: 32,
            depth: 24,
            handle: self.buffer.handle,
        };
        request(fd, 0xae, &mut fb)?;
        self.fb = fb.id;
        let mut map = DumbMap {
            handle: self.buffer.handle,
            pad: 0,
            offset: 0,
        };
        request(fd, 0xb3, &mut map)?;
        self.mapping = NonNull::new(fd.map_shared(self.buffer.size as usize, map.offset)?);
        let mapping = self
            .mapping
            .ok_or_else(|| io::Error::new(io::ErrorKind::Other, "null DRM buffer mapping"))?;
        // Initialize the display margins as well as the console area.
        unsafe { mapping.as_ptr().write_bytes(0, self.buffer.size as usize) };
        Ok(())
    }

    fn activate(&mut self, fd: &File) -> io::Result<()> {
        let mut current = Crtc {
            connectors: &self.connector as *const u32 as u64,
            count: 1,
            id: self.crtc,
            fb: self.fb,
            mode_valid: 1,
            mode: self.mode,
            ..Crtc::default()
        };
        request(fd, 0xa2, &mut current)
    }

    fn restore(&mut self, fd: &File) {
        if let Some(mut saved) = self.previous.take() {
            if saved.crtc.mode_valid != 0 {
                saved.crtc.connectors = saved.connectors.as_ptr() as u64;
                saved.crtc.count = saved.connectors.len() as u32;
            }
            if let Err(error) = request(fd, 0xa2, &mut saved.crtc) {
                io::log(format_args!("flt: could not restore DRM output: {error}"));
            }
        }
    }

    fn free(&mut self, fd: &File) {
        if let Some(map) = self.mapping.take() {
            unsafe { io::unmap(map.as_ptr(), self.buffer.size as usize) };
        }
        if self.fb != 0 {
            let _ = request(fd, 0xaf, &mut self.fb);
        }
        if self.buffer.handle != 0 {
            let _ = request(fd, 0xb4, &mut self.buffer.handle);
        }
    }
}

pub struct Drm {
    fd: File,
    outputs: Vec<Output>,
    width: usize,
    height: usize,
    active: bool,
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
        let outputs: Vec<_> = probe(&fd)?
            .into_iter()
            .map(|(connector, crtc, mode)| Output::new(connector, crtc, mode))
            .collect();
        let width = outputs
            .iter()
            .map(|output| usize::from(output.mode.width))
            .min()
            .unwrap();
        let height = outputs
            .iter()
            .map(|output| usize::from(output.mode.height))
            .min()
            .unwrap();
        let mut display = Self {
            fd,
            outputs,
            width,
            height,
            active: false,
        };
        for output in &mut display.outputs {
            output.allocate(&display.fd)?;
        }
        display.resume()?;
        for output in &display.outputs {
            io::log(format_args!(
                "flt: DRM connector {} at {}x{} (framebuffer {})",
                output.connector, output.mode.width, output.mode.height, output.fb
            ));
        }
        Ok(display)
    }

    pub fn width(&self) -> usize {
        self.width
    }
    pub fn height(&self) -> usize {
        self.height
    }

    pub fn resume(&mut self) -> io::Result<()> {
        if self.active {
            return Ok(());
        }
        master(&self.fd, true)?;
        self.active = true;
        let result = self.activate_outputs();
        if result.is_err() {
            self.pause();
        }
        result
    }

    fn activate_outputs(&mut self) -> io::Result<()> {
        let (_, connectors) = resources(&self.fd)?;
        let mut routes = Vec::new();
        for id in connectors {
            let current = connector(&self.fd, id)?;
            if current.encoder != 0 {
                routes.push((id, encoder(&self.fd, current.encoder)?.crtc));
            }
        }
        // Snapshot all routes before touching any output, including cloned routes.
        let previous = self
            .outputs
            .iter()
            .map(|output| {
                let crtc = current_crtc(&self.fd, output.crtc)?;
                let connectors = routes
                    .iter()
                    .filter_map(|&(id, crtc)| (crtc == output.crtc).then_some(id))
                    .collect();
                Ok(SavedOutput { crtc, connectors })
            })
            .collect::<io::Result<Vec<_>>>()?;
        for (output, previous) in self.outputs.iter_mut().zip(previous) {
            output.previous = Some(previous);
        }
        for output in &mut self.outputs {
            output.activate(&self.fd)?;
        }
        Ok(())
    }

    pub fn pause(&mut self) {
        if self.active {
            for output in self.outputs.iter_mut().rev() {
                output.restore(&self.fd);
            }
            let _ = master(&self.fd, false);
            self.active = false;
        }
    }

    pub fn write_rows(&mut self, start: usize, end: usize, pixels: &[u8]) {
        let line = self.width * 4;
        for output in &self.outputs {
            let map = output.mapping.expect("live DRM mapping");
            let x = (usize::from(output.mode.width) - self.width) / 2;
            let y = (usize::from(output.mode.height) - self.height) / 2;
            let pitch = output.buffer.pitch as usize;
            for row in start..end {
                let src = &pixels[row * line..(row + 1) * line];
                // The console fits inside the validated scanout dimensions.
                unsafe {
                    core::ptr::copy_nonoverlapping(
                        src.as_ptr(),
                        map.as_ptr().add((y + row) * pitch + x * 4),
                        line,
                    )
                };
            }
        }
    }

    pub fn present(&self) -> io::Result<()> {
        for output in &self.outputs {
            let mut dirty = Dirty {
                fb: output.fb,
                flags: 0,
                color: 0,
                count: 0,
                clips: 0,
            };
            match request(&self.fd, 0xb1, &mut dirty) {
                Err(error) if matches!(error.raw_os_error(), Some(22 | 38 | 95)) => (),
                result => result?,
            }
        }
        Ok(())
    }
}

impl Drop for Drm {
    fn drop(&mut self) {
        self.pause();
        for output in &mut self.outputs {
            output.free(&self.fd);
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
