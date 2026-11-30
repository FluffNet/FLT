// DRM/KMS console mirroring on one graphics card. Layouts match the Linux drm_mode.h UAPI.
use crate::os::{self as io, File, RDWR, Uevents};
use alloc::{format, vec, vec::Vec};
use core::ptr::NonNull;

#[repr(C)]
#[derive(Clone, Copy, Default, PartialEq, Eq)]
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

fn cached_connector(fd: &File, id: u32) -> io::Result<Connector> {
    // A capacity of one queries cached status without forcing an EDID probe.
    let mut placeholder = Mode::default();
    let mut connector = Connector {
        id,
        mode_count: 1,
        modes: &mut placeholder as *mut Mode as u64,
        ..Connector::default()
    };
    request(fd, 0xa7, &mut connector)?;
    Ok(connector)
}

fn connected(fd: &File) -> io::Result<Vec<u32>> {
    let (_, ids) = resources(fd)?;
    let mut result = Vec::new();
    for id in ids {
        if cached_connector(fd, id)?.connected == 1 {
            result.push(id);
        }
    }
    result.sort_unstable();
    Ok(result)
}

fn hotplug_event(bytes: &[u8], device: &[u8]) -> bool {
    let mut drm = false;
    let mut hotplug = false;
    let mut card = false;
    for field in bytes.split(|&b| b == 0) {
        drm |= field == b"SUBSYSTEM=drm";
        hotplug |= field == b"HOTPLUG=1";
        card |= field
            .strip_prefix(b"DEVNAME=")
            .is_some_and(|name| name == device);
    }
    drm && hotplug && card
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
    Ok(outputs)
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
}

impl Output {
    fn new(connector: u32, crtc: u32, mode: Mode) -> Self {
        Self {
            connector,
            crtc,
            mode,
            fb: 0,
            mapping: None,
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

    fn activate(&self, fd: &File) -> io::Result<()> {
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
    saved: Vec<SavedOutput>,
    touched: Vec<u32>,
    events: Option<Uevents>,
    device: alloc::string::String,
    connected: Vec<u32>,
    refresh_pending: bool,
    poll_ticks: u8,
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
            match Self::open_card(fd, index) {
                Ok(card) => return Ok(card),
                Err(error) => last = error,
            }
        }
        Err(last)
    }

    fn open_card(fd: File, index: u8) -> io::Result<Self> {
        master(&fd, true)?;
        let plans = probe(&fd)?;
        let width = plans
            .iter()
            .map(|plan| usize::from(plan.2.width))
            .min()
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotFound, "no supported connected DRM output")
            })?;
        let height = plans
            .iter()
            .map(|plan| usize::from(plan.2.height))
            .min()
            .unwrap();
        let mut display = Self {
            fd,
            outputs: Vec::new(),
            width,
            height,
            active: true,
            saved: Vec::new(),
            touched: Vec::new(),
            events: Uevents::open().ok(),
            device: format!("dri/card{index}"),
            connected: Vec::new(),
            refresh_pending: false,
            poll_ticks: 0,
        };
        display.saved = snapshot(&display.fd)?;
        display.reconcile(&plans, false)?;
        display.connected = connected(&display.fd)?;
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
        let result = (|| {
            self.saved = snapshot(&self.fd)?;
            self.refresh(true)
        })();
        if result.is_err() {
            self.pause();
        }
        result
    }

    pub fn check_hotplug(&mut self) -> bool {
        if !self.active {
            return false;
        }
        if self.poll_ticks != 0 {
            self.poll_ticks -= 1;
            return false;
        }
        self.poll_ticks = 24;
        let mut changed = self.refresh_pending;
        if let Some(events) = &self.events {
            let mut packet = [0u8; 4096];
            for _ in 0..32 {
                match events.read_kernel(&mut packet) {
                    Ok(size) => changed |= hotplug_event(&packet[..size], self.device.as_bytes()),
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                    Err(_) => {
                        changed = true;
                        break;
                    }
                }
            }
        }
        // Catch a missed notification, and tolerate kernels without the uevent socket.
        if !changed && let Ok(current) = connected(&self.fd) {
            changed = current != self.connected;
        }
        if !changed {
            return false;
        }
        match self.refresh(false) {
            Ok(()) => {
                self.refresh_pending = false;
                true
            }
            Err(error) => {
                if !self.refresh_pending {
                    io::log(format_args!("flt: retrying DRM hotplug after {error}"));
                }
                self.refresh_pending = true;
                false
            }
        }
    }

    fn refresh(&mut self, resume: bool) -> io::Result<()> {
        let plans = probe(&self.fd)?;
        let observed = connected(&self.fd)?;
        // An event may arrive after an unplug and reconnect on the same port.
        self.reconcile(&plans, resume || observed == self.connected)?;
        self.connected = observed;
        Ok(())
    }

    fn reconcile(&mut self, plans: &[(u32, u32, Mode)], reapply: bool) -> io::Result<()> {
        let key = |output: &Output| (output.connector, output.crtc, output.mode);
        let mut added: Vec<_> = plans
            .iter()
            .filter(|&&plan| !self.outputs.iter().any(|output| key(output) == plan))
            .map(|&(connector, crtc, mode)| Output::new(connector, crtc, mode))
            .collect();
        // Capture rollback state independently of the desktop snapshot.
        let current = snapshot(&self.fd)?;
        let mut changed = Vec::new();
        let result = (|| {
            for output in &mut added {
                output.allocate(&self.fd)?;
            }
            for output in self
                .outputs
                .iter()
                .filter(|output| reapply && plans.contains(&key(output)))
                .chain(&added)
            {
                if let Some(previous) = current
                    .iter()
                    .find(|saved| saved.connectors.contains(&output.connector))
                {
                    if !changed.contains(&previous.crtc.id) {
                        changed.push(previous.crtc.id);
                    }
                }
                if !changed.contains(&output.crtc) {
                    changed.push(output.crtc);
                }
                output.activate(&self.fd)?;
            }
            Ok(())
        })();
        for &crtc in &changed {
            if !self.touched.contains(&crtc) {
                self.touched.push(crtc);
            }
        }
        if let Err(error) = result {
            restore(&self.fd, &current, &changed);
            for output in &mut added {
                output.free(&self.fd);
            }
            return Err(error);
        }
        self.outputs.retain_mut(|output| {
            if plans.contains(&key(output)) {
                return true;
            }
            output.free(&self.fd);
            io::log(format_args!(
                "flt: DRM connector {} removed",
                output.connector
            ));
            false
        });
        for output in &added {
            io::log(format_args!(
                "flt: DRM connector {} at {}x{} (framebuffer {})",
                output.connector, output.mode.width, output.mode.height, output.fb
            ));
        }
        self.outputs.append(&mut added);
        if self.outputs.is_empty() {
            io::log(format_args!("flt: waiting for a DRM display to reconnect"));
        }
        Ok(())
    }

    pub fn pause(&mut self) {
        if self.active {
            restore(&self.fd, &self.saved, &self.touched);
            self.saved.clear();
            self.touched.clear();
            let _ = master(&self.fd, false);
            self.active = false;
        }
    }

    pub fn write_rows(&mut self, start: usize, end: usize, pixels: &[u8]) {
        let line = self.width * 4;
        for output in &self.outputs {
            let map = output.mapping.expect("live DRM mapping");
            let width = usize::from(output.mode.width);
            let height = usize::from(output.mode.height);
            let (w, h) = fit_canvas(self.width, self.height, width, height);
            let x = (width - w) / 2;
            let y = (height - h) / 2;
            let pitch = output.buffer.pitch as usize;
            let from = (start * h).div_ceil(self.height);
            let to = (end * h).div_ceil(self.height);
            for row in from..to {
                let source = row * self.height / h;
                let src = &pixels[source * line..(source + 1) * line];
                // These coordinates fit inside the validated scanout dimensions.
                let dest = unsafe { map.as_ptr().add((y + row) * pitch + x * 4) };
                if w == self.width {
                    unsafe { core::ptr::copy_nonoverlapping(src.as_ptr(), dest, line) };
                } else {
                    for column in 0..w {
                        let source = column * self.width / w;
                        unsafe {
                            core::ptr::copy_nonoverlapping(
                                src.as_ptr().add(source * 4),
                                dest.add(column * 4),
                                4,
                            )
                        };
                    }
                }
            }
        }
    }

    pub fn present(&mut self) -> io::Result<()> {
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
                Err(error) if matches!(error.raw_os_error(), Some(2 | 19 | 67)) => {
                    self.refresh_pending = true;
                }
                result => result?,
            }
        }
        Ok(())
    }
}

fn snapshot(fd: &File) -> io::Result<Vec<SavedOutput>> {
    let (crtcs, connectors) = resources(fd)?;
    let mut routes = Vec::new();
    for id in connectors {
        let current = cached_connector(fd, id)?;
        if current.encoder != 0 {
            routes.push((id, encoder(fd, current.encoder)?.crtc));
        }
    }
    crtcs
        .into_iter()
        .map(|id| {
            let crtc = current_crtc(fd, id)?;
            let connectors = routes
                .iter()
                .filter_map(|&(connector, crtc)| (id == crtc).then_some(connector))
                .collect();
            Ok(SavedOutput { crtc, connectors })
        })
        .collect()
}

fn restore(fd: &File, saved: &[SavedOutput], touched: &[u32]) {
    for output in saved
        .iter()
        .rev()
        .filter(|output| touched.contains(&output.crtc.id))
    {
        let mut crtc = output.crtc;
        if crtc.mode_valid != 0 {
            let usable: Vec<_> = output
                .connectors
                .iter()
                .copied()
                .filter(|&id| {
                    cached_connector(fd, id).is_ok_and(|connector| connector.connected == 1)
                })
                .collect();
            if usable.is_empty() {
                crtc = Crtc {
                    id: crtc.id,
                    ..Crtc::default()
                };
            } else {
                crtc.connectors = usable.as_ptr() as u64;
                crtc.count = usable.len() as u32;
            }
            if let Err(error) = request(fd, 0xa2, &mut crtc) {
                io::log(format_args!("flt: could not restore DRM output: {error}"));
            }
        } else if let Err(error) = request(fd, 0xa2, &mut crtc) {
            io::log(format_args!("flt: could not disable DRM output: {error}"));
        }
    }
}

fn fit_canvas(sw: usize, sh: usize, dw: usize, dh: usize) -> (usize, usize) {
    if sw <= dw && sh <= dh {
        (sw, sh)
    } else if dw * sh <= dh * sw {
        (dw, (sh * dw / sw).max(1))
    } else {
        ((sw * dh / sh).max(1), dh)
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

    #[test]
    fn hotplug_events_match_only_the_selected_card() {
        let fields = b"change@/devices/drm/card1\0SUBSYSTEM=drm\0HOTPLUG=1\0DEVNAME=dri/card1\0";
        assert!(hotplug_event(fields, b"dri/card1"));
        assert!(!hotplug_event(fields, b"dri/card10"));
        assert!(!hotplug_event(
            b"SUBSYSTEM=drm\0HOTPLUG=0\0DEVNAME=dri/card1\0",
            b"dri/card1"
        ));
    }

    #[test]
    fn preserves_terminal_grid_when_a_smaller_screen_joins() {
        assert_eq!(fit_canvas(1920, 1080, 2560, 1440), (1920, 1080));
        assert_eq!(fit_canvas(1920, 1080, 1024, 768), (1024, 576));
        assert_eq!(fit_canvas(1920, 1080, 1024, 450), (800, 450));
    }
}
