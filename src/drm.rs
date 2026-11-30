// DRM/KMS console mirroring on one graphics card. Layouts match the Linux drm_mode.h UAPI.
use crate::linux::supported_display_size;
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

fn enable_cursor_snapshot(fd: &File) -> bool {
    // Atomic capability exposes the plane geometry properties. FLT still uses
    // the legacy modeset API for primary scanout and DRM_SETPLANE for cursors.
    let enable = |capability: u64| {
        let setting = [capability, 1];
        unsafe { fd.ioctl(0x4010_640d, setting.as_ptr() as usize) } // SET_CLIENT_CAP
    };
    if enable(3).is_err() {
        // DRM_CLIENT_CAP_ATOMIC
        return false;
    }
    let _ = enable(6); // DRM_CLIENT_CAP_CURSOR_PLANE_HOTSPOT (virtual GPUs)
    true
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
        modes.retain(|mode| supported_display_size(mode.width.into(), mode.height.into()));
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
            && supported_display_size(previous.mode.width.into(), previous.mode.height.into());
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

#[repr(C)]
#[derive(Default)]
struct PlaneResources {
    ids: u64,
    count: u32,
}

#[repr(C)]
#[derive(Default)]
struct PlaneInfo {
    id: u32,
    crtc: u32,
    fb: u32,
    possible_crtcs: u32,
    gamma_size: u32,
    format_count: u32,
    formats: u64,
}

#[repr(C)]
#[derive(Default)]
struct ObjectProperties {
    ids: u64,
    values: u64,
    count: u32,
    object: u32,
    kind: u32,
}

#[repr(C)]
#[derive(Default)]
struct Property {
    values: u64,
    enum_blobs: u64,
    id: u32,
    flags: u32,
    name: [u8; 32],
    value_count: u32,
    enum_blob_count: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CursorPlane {
    id: u32,
    crtc: u32,
    fb: u32,
    flags: u32,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    source_x: u32,
    source_y: u32,
    source_height: u32,
    source_width: u32,
}

impl CursorPlane {
    fn hide(&self, fd: &File) -> io::Result<()> {
        request(
            fd,
            0xb7,
            &mut Self {
                id: self.id,
                ..Self::default()
            },
        )
    }
}

#[repr(C)]
#[derive(Default)]
struct Framebuffer {
    id: u32,
    width: u32,
    height: u32,
    format: u32,
    flags: u32,
    handles: [u32; 4],
    pitch: [u32; 4],
    offsets: [u32; 4],
    modifiers: [u64; 4],
}

struct SavedCursor {
    plane: CursorPlane,
    backing: Option<Framebuffer>,
}

impl SavedCursor {
    fn capture(fd: &File, plane: CursorPlane) -> Self {
        // A compositor can close a framebuffer while the plane still references it.
        // Hold GEM references before detaching the cursor in case its ID expires.
        let mut backing = Framebuffer {
            id: plane.fb,
            ..Framebuffer::default()
        };
        let backing = request(fd, 0xce, &mut backing).ok().map(|()| backing);
        Self { plane, backing }
    }

    fn restore(&mut self, fd: &File) -> io::Result<()> {
        let mut plane = self.plane;
        match request(fd, 0xb7, &mut plane) {
            Err(error) if error.raw_os_error() == Some(2) && self.backing.is_some() => (),
            result => return result,
        }

        let backing = self.backing.as_mut().expect("checked cursor backing");
        backing.id = 0;
        request(fd, 0xb8, backing)?; // ADDFB2
        plane.fb = backing.id;
        let result = request(fd, 0xb7, &mut plane).and_then(|()| {
            // Keep the replacement scanout attached without owning it past VT release.
            request(fd, 0xd0, &mut [plane.fb, 0u32]) // CLOSEFB
        });
        if result.is_err() {
            let _ = request(fd, 0xaf, &mut plane.fb); // RMFB
        }
        result
    }

    fn release_backing(&mut self, fd: &File) {
        if let Some(backing) = self.backing.take() {
            for (index, &handle) in backing.handles.iter().enumerate() {
                if handle != 0 && !backing.handles[..index].contains(&handle) {
                    let close = [handle, 0];
                    let _ = unsafe { fd.ioctl(0x4008_6409, close.as_ptr() as usize) }; // GEM_CLOSE
                }
            }
        }
    }
}

fn cursor_snapshot(fd: &File) -> io::Result<Vec<SavedCursor>> {
    let mut resources = PlaneResources::default();
    request(fd, 0xb5, &mut resources)?;
    let mut planes = vec![0u32; bounded(resources.count)?];
    resources.ids = planes.as_mut_ptr() as u64;
    request(fd, 0xb5, &mut resources)?;
    if resources.count as usize > planes.len() {
        return Err(io::Error::new(
            io::ErrorKind::ResourceBusy,
            "DRM planes changed during detection",
        ));
    }
    let mut cursors = Vec::new();
    for &id in &planes[..resources.count as usize] {
        let mut plane = PlaneInfo {
            id,
            ..PlaneInfo::default()
        };
        request(fd, 0xb6, &mut plane)?;
        if plane.crtc != 0
            && plane.fb != 0
            && let Some(cursor) = read_cursor_plane(fd, plane)?
        {
            cursors.push(cursor);
        }
    }
    Ok(cursors
        .into_iter()
        .map(|plane| SavedCursor::capture(fd, plane))
        .collect())
}

fn read_cursor_plane(fd: &File, plane: PlaneInfo) -> io::Result<Option<CursorPlane>> {
    let mut properties = ObjectProperties {
        object: plane.id,
        kind: 0xeeeeeeee,
        ..ObjectProperties::default()
    };
    request(fd, 0xb9, &mut properties)?;
    let mut ids = vec![0u32; bounded(properties.count)?];
    let mut values = vec![0u64; ids.len()];
    properties.ids = ids.as_mut_ptr() as u64;
    properties.values = values.as_mut_ptr() as u64;
    request(fd, 0xb9, &mut properties)?;
    if properties.count as usize > ids.len() {
        return Err(io::Error::new(
            io::ErrorKind::ResourceBusy,
            "DRM plane properties changed during detection",
        ));
    }
    let mut geometry = [None; 8];
    let mut is_cursor = false;
    for (id, value) in ids.into_iter().zip(values).take(properties.count as usize) {
        let mut property = Property {
            id,
            ..Property::default()
        };
        request(fd, 0xaa, &mut property)?;
        let name = property
            .name
            .split(|&byte| byte == 0)
            .next()
            .unwrap_or_default();
        let index = match name {
            b"type" if value != 2 => return Ok(None),
            b"type" => {
                is_cursor = true;
                continue;
            }
            b"CRTC_X" => 0,
            b"CRTC_Y" => 1,
            b"CRTC_W" => 2,
            b"CRTC_H" => 3,
            b"SRC_X" => 4,
            b"SRC_Y" => 5,
            b"SRC_H" => 6,
            b"SRC_W" => 7,
            _ => continue,
        };
        geometry[index] = Some(value as u32);
    }
    if !is_cursor {
        return Ok(None);
    }
    let [
        Some(x),
        Some(y),
        Some(width),
        Some(height),
        Some(source_x),
        Some(source_y),
        Some(source_height),
        Some(source_width),
    ] = geometry
    else {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "could not read DRM cursor plane geometry",
        ));
    };
    Ok(Some(CursorPlane {
        id: plane.id,
        crtc: plane.crtc,
        fb: plane.fb,
        x: x as i32,
        y: y as i32,
        width,
        height,
        source_x,
        source_y,
        source_height,
        source_width,
        ..CursorPlane::default()
    }))
}

#[derive(Default)]
struct SavedState {
    outputs: Vec<SavedOutput>,
    cursors: Vec<SavedCursor>,
}

impl SavedState {
    fn release_cursor_backing(&mut self, fd: &File) {
        for cursor in &mut self.cursors {
            cursor.release_backing(fd);
        }
    }
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
struct Viewport {
    source: (usize, usize),
    width: usize,
    height: usize,
}

impl Viewport {
    fn new(output: (usize, usize), source: (usize, usize)) -> Self {
        let (sw, sh) = source;
        let (dw, dh) = output;
        let (width, height) = if sw <= dw && sh <= dh {
            source
        } else if dw * sh <= dh * sw {
            (dw, (sh * dw / sw).max(1))
        } else {
            ((sw * dh / sh).max(1), dh)
        };
        Self {
            source,
            width,
            height,
        }
    }
}

struct Sample {
    first: usize,
    second: usize,
    weight: u32,
}

impl Sample {
    fn axis(source: usize, target: usize) -> Vec<Self> {
        (0..target)
            .map(|pixel| {
                // Map pixel centers with eight fractional bits of precision.
                let denominator = 2 * target;
                let center = (2 * pixel + 1) * source - target;
                let first = center / denominator;
                let weight = ((center % denominator) * 256 + target) / denominator;
                Self {
                    first,
                    second: if weight == 0 {
                        first
                    } else {
                        (first + 1).min(source - 1)
                    },
                    weight: weight as u32,
                }
            })
            .collect()
    }
}

struct Output {
    connector: u32,
    crtc: u32,
    mode: Mode,
    buffer: DumbBuffer,
    fb: u32,
    mapping: Option<NonNull<u8>>,
    view: Viewport,
    columns: Vec<Sample>,
    rows: Vec<Sample>,
    repaint: bool,
}

impl Output {
    fn new(connector: u32, crtc: u32, mode: Mode) -> Self {
        Self {
            connector,
            crtc,
            mode,
            fb: 0,
            mapping: None,
            view: Viewport::default(),
            columns: Vec::new(),
            rows: Vec::new(),
            repaint: true,
            buffer: DumbBuffer {
                width: mode.width.into(),
                height: mode.height.into(),
                bpp: 32,
                ..DumbBuffer::default()
            },
        }
    }

    fn set_viewport(&mut self, view: Viewport) {
        if self.view == view {
            return;
        }
        self.view = view;
        self.repaint = true;
        if (view.width, view.height) == view.source {
            self.columns.clear();
            self.rows.clear();
        } else {
            self.columns = Sample::axis(view.source.0, view.width);
            self.rows = Sample::axis(view.source.1, view.height);
        }
    }

    fn write_rows(&self, start: usize, end: usize, stride: usize, pixels: &[u8]) {
        let Viewport { width, height, .. } = self.view;
        let base = self.mapping.expect("live DRM mapping").as_ptr();
        let pitch = self.buffer.pitch as usize;
        if self.rows.is_empty() {
            for row in start..end.min(height) {
                let source = row * stride;
                let line = &pixels[source..source + width * 4];
                let dest = unsafe { base.add(row * pitch) };
                unsafe { core::ptr::copy_nonoverlapping(line.as_ptr(), dest, line.len()) };
            }
            return;
        }

        // Include rows whose filtering samples overlap either edge of the update.
        let first = self.rows.partition_point(|sample| sample.second < start);
        let end = self.rows.partition_point(|sample| sample.first < end);
        for (row, y) in self.rows.iter().enumerate().take(end).skip(first) {
            let top = &pixels[y.first * stride..(y.first + 1) * stride];
            let bottom = &pixels[y.second * stride..(y.second + 1) * stride];
            // Validated scanout pitch and dimensions bound this row.
            let dest = unsafe { core::slice::from_raw_parts_mut(base.add(row * pitch), width * 4) };
            for (out, x) in dest.chunks_exact_mut(4).zip(&self.columns) {
                let left = x.first * 4;
                let right = x.second * 4;
                for channel in 0..4 {
                    let blend = |line: &[u8]| {
                        u32::from(line[left + channel]) * (256 - x.weight)
                            + u32::from(line[right + channel]) * x.weight
                    };
                    let value = blend(top) * (256 - y.weight) + blend(bottom) * y.weight;
                    out[channel] = ((value + 32768) >> 16) as u8;
                }
            }
        }
    }

    fn clear_margins(&self) {
        let base = self.mapping.expect("live DRM mapping").as_ptr();
        let pitch = self.buffer.pitch as usize;
        let used = self.view.width * 4;
        let right = self.buffer.width as usize * 4 - used;
        let bottom = self.view.height * pitch;
        unsafe {
            for y in 0..self.view.height {
                base.add(y * pitch + used).write_bytes(0, right);
            }
            base.add(bottom)
                .write_bytes(0, self.buffer.size as usize - bottom);
        }
    }

    fn allocate(&mut self, fd: &File) -> io::Result<()> {
        request(fd, 0xb2, &mut self.buffer)?;
        let width = self.buffer.width;
        let height = self.buffer.height;
        if self.buffer.pitch < width * 4
            || self.buffer.size < u64::from(self.buffer.pitch) * u64::from(height)
            || self.buffer.size > 144 * 1024 * 1024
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
    active: bool,
    saved: SavedState,
    cursor_snapshot_supported: bool,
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
        let cursor_snapshot_supported = enable_cursor_snapshot(&fd);
        let plans = probe(&fd)?;
        let mut display = Self {
            fd,
            outputs: Vec::new(),
            active: true,
            saved: SavedState::default(),
            cursor_snapshot_supported,
            touched: Vec::new(),
            events: Uevents::open().ok(),
            device: format!("dri/card{index}"),
            connected: Vec::new(),
            refresh_pending: false,
            poll_ticks: 0,
        };
        display.saved = snapshot(&display.fd, display.cursor_snapshot_supported)?;
        display.reconcile(&plans, false)?;
        if display.outputs.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "no supported connected DRM output",
            ));
        }
        display.connected = connected(&display.fd)?;
        Ok(display)
    }

    pub fn size(&self) -> Option<(usize, usize)> {
        largest_output(self.outputs.iter().map(|output| {
            (
                usize::from(output.mode.width),
                usize::from(output.mode.height),
            )
        }))
    }

    pub fn resume(&mut self) -> io::Result<()> {
        if self.active {
            return Ok(());
        }
        master(&self.fd, true)?;
        self.active = true;
        let result = (|| {
            self.saved = snapshot(&self.fd, self.cursor_snapshot_supported)?;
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
        let mut current = snapshot(&self.fd, self.cursor_snapshot_supported)?;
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
                    .outputs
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
                for cursor in current
                    .cursors
                    .iter()
                    .filter(|cursor| cursor.plane.crtc == output.crtc)
                {
                    cursor.plane.hide(&self.fd)?;
                    io::log(format_args!(
                        "flt: hid inherited DRM cursor on CRTC {}",
                        output.crtc
                    ));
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
            restore(&self.fd, &mut current, &changed);
            current.release_cursor_backing(&self.fd);
            for output in &mut added {
                output.free(&self.fd);
            }
            return Err(error);
        }
        current.release_cursor_backing(&self.fd);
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
            restore(&self.fd, &mut self.saved, &self.touched);
            self.saved.release_cursor_backing(&self.fd);
            self.saved = SavedState::default();
            self.touched.clear();
            let _ = master(&self.fd, false);
            self.active = false;
        }
    }

    pub fn set_viewports(&mut self, content: (usize, usize)) -> bool {
        let mut changed = false;
        for output in &mut self.outputs {
            let size = (
                usize::from(output.mode.width),
                usize::from(output.mode.height),
            );
            output.set_viewport(Viewport::new(size, content));
            changed |= output.repaint;
        }
        changed
    }

    pub fn write_rows(&self, start: usize, end: usize, stride: usize, pixels: &[u8]) {
        for output in self.outputs.iter().filter(|output| !output.repaint) {
            output.write_rows(start, end, stride, pixels);
        }
    }

    pub fn present(&mut self, stride: usize, pixels: &[u8]) -> io::Result<()> {
        for output in &mut self.outputs {
            if output.repaint {
                output.clear_margins();
                output.write_rows(0, pixels.len() / stride, stride, pixels);
                output.repaint = false;
            }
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

fn snapshot(fd: &File, capture_cursors: bool) -> io::Result<SavedState> {
    let (crtcs, connectors) = resources(fd)?;
    let mut routes = Vec::new();
    for id in connectors {
        let current = cached_connector(fd, id)?;
        if current.encoder != 0 {
            routes.push((id, encoder(fd, current.encoder)?.crtc));
        }
    }
    let outputs = crtcs
        .into_iter()
        .map(|id| {
            let crtc = current_crtc(fd, id)?;
            let connectors = routes
                .iter()
                .filter_map(|&(connector, crtc)| (id == crtc).then_some(connector))
                .collect();
            Ok(SavedOutput { crtc, connectors })
        })
        .collect::<io::Result<_>>()?;
    let cursors = if capture_cursors {
        cursor_snapshot(fd)?
    } else {
        Vec::new()
    };
    Ok(SavedState { outputs, cursors })
}

fn restore(fd: &File, saved: &mut SavedState, touched: &[u32]) {
    for output in saved
        .outputs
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
            } else if crtc.mode_valid != 0 {
                for cursor in saved
                    .cursors
                    .iter_mut()
                    .filter(|cursor| cursor.plane.crtc == crtc.id)
                {
                    if let Err(error) = cursor.restore(fd) {
                        io::log(format_args!(
                            "flt: could not restore DRM cursor plane: {error}"
                        ));
                    } else {
                        io::log(format_args!(
                            "flt: restored inherited DRM cursor on CRTC {}",
                            crtc.id
                        ));
                    }
                }
            }
        } else if let Err(error) = request(fd, 0xa2, &mut crtc) {
            io::log(format_args!("flt: could not disable DRM output: {error}"));
        }
    }
}

fn largest_output(sizes: impl Iterator<Item = (usize, usize)>) -> Option<(usize, usize)> {
    sizes.max_by_key(|&(width, height)| (width * height, width))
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
        assert_eq!(size_of::<PlaneResources>(), 16);
        assert_eq!(size_of::<PlaneInfo>(), 32);
        assert_eq!(size_of::<ObjectProperties>(), 32);
        assert_eq!(size_of::<Property>(), 64);
        assert_eq!(size_of::<CursorPlane>(), 48);
        assert_eq!(size_of::<Framebuffer>(), 104);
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
    fn mixed_outputs_fit_the_largest_grid_without_upscaling() {
        let size = largest_output([(1920, 1080), (2560, 1440)].into_iter());
        assert_eq!(size, Some((2560, 1440)));
        let source = (2552, 1440);
        for (output, expected) in [
            ((2560, 1440), source),
            ((1920, 1080), (1914, 1080)),
            ((640, 480), (640, 361)),
            ((1000, 2000), (1000, 564)),
        ] {
            let view = Viewport::new(output, source);
            assert_eq!((view.width, view.height), expected);
            assert_eq!(view.source, source);
        }
    }

    #[test]
    fn scaled_updates_cover_both_rows_at_a_filter_boundary() {
        let rows = Sample::axis(4, 3);
        let start = rows.partition_point(|sample| sample.second < 1);
        let end = rows.partition_point(|sample| sample.first < 2);
        assert_eq!(start..end, 0..2);
        let half = Sample::axis(4, 2);
        assert_eq!((half[0].first, half[0].second, half[0].weight), (0, 1, 128));
        assert_eq!((half[1].first, half[1].second, half[1].weight), (2, 3, 128));
    }
}
