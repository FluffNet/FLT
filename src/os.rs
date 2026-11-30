// Linux syscall ABI. Keep architecture-specific numbers and registers here.
use alloc::ffi::CString;
use core::{arch::asm, fmt};

#[cfg(target_arch = "x86_64")]
mod nr {
    pub const READ: usize = 0;
    pub const WRITE: usize = 1;
    pub const CLOSE: usize = 3;
    pub const SEEK: usize = 8;
    pub const MMAP: usize = 9;
    pub const MUNMAP: usize = 11;
    pub const SIGACTION: usize = 13;
    pub const IOCTL: usize = 16;
    pub const MADVISE: usize = 28;
    pub const NANOSLEEP: usize = 35;
    pub const SOCKET: usize = 41;
    pub const RECVFROM: usize = 45;
    pub const BIND: usize = 49;
    pub const CLONE: usize = 56;
    pub const EXECVE: usize = 59;
    pub const WAIT4: usize = 61;
    pub const KILL: usize = 62;
    pub const UNAME: usize = 63;
    pub const GETEUID: usize = 107;
    pub const SETSID: usize = 112;
    pub const MLOCK: usize = 149;
    pub const PRCTL: usize = 157;
    pub const CLOCK_GETTIME: usize = 228;
    pub const EXIT_GROUP: usize = 231;
    pub const OPENAT: usize = 257;
    pub const GETDENTS64: usize = 217;
    pub const DUP3: usize = 292;
}

#[cfg(target_arch = "aarch64")]
mod nr {
    pub const DUP3: usize = 24;
    pub const IOCTL: usize = 29;
    pub const OPENAT: usize = 56;
    pub const GETDENTS64: usize = 61;
    pub const CLOSE: usize = 57;
    pub const SEEK: usize = 62;
    pub const READ: usize = 63;
    pub const WRITE: usize = 64;
    pub const EXIT_GROUP: usize = 94;
    pub const NANOSLEEP: usize = 101;
    pub const CLOCK_GETTIME: usize = 113;
    pub const KILL: usize = 129;
    pub const SIGACTION: usize = 134;
    pub const SETSID: usize = 157;
    pub const UNAME: usize = 160;
    pub const PRCTL: usize = 167;
    pub const GETEUID: usize = 175;
    pub const MUNMAP: usize = 215;
    pub const SOCKET: usize = 198;
    pub const BIND: usize = 200;
    pub const RECVFROM: usize = 207;
    pub const CLONE: usize = 220;
    pub const EXECVE: usize = 221;
    pub const MMAP: usize = 222;
    pub const MLOCK: usize = 228;
    pub const MADVISE: usize = 233;
    pub const WAIT4: usize = 260;
}

#[inline]
unsafe fn syscall(nr: usize, args: [usize; 6]) -> isize {
    let result: isize;
    #[cfg(target_arch = "x86_64")]
    // The kernel may read or write through any of the supplied pointers.
    unsafe {
        asm!("syscall",
            inlateout("rax") nr => result,
            in("rdi") args[0], in("rsi") args[1], in("rdx") args[2],
            in("r10") args[3], in("r8") args[4], in("r9") args[5],
            lateout("rcx") _, lateout("r11") _, options(nostack));
    }
    #[cfg(target_arch = "aarch64")]
    unsafe {
        asm!("svc #0",
            in("x8") nr,
            inlateout("x0") args[0] => result,
            in("x1") args[1], in("x2") args[2], in("x3") args[3],
            in("x4") args[4], in("x5") args[5], options(nostack));
    }
    result
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ErrorKind {
    InvalidInput,
    PermissionDenied,
    ResourceBusy,
    VtInUse,
    Unsupported,
    NotFound,
    WouldBlock,
    Interrupted,
    Other,
}

#[derive(Debug)]
pub struct Error {
    kind: ErrorKind,
    errno: Option<i32>,
    message: &'static str,
}
impl Error {
    pub const fn new(kind: ErrorKind, message: &'static str) -> Self {
        Self {
            kind,
            errno: None,
            message,
        }
    }
    pub const fn kind(&self) -> ErrorKind {
        self.kind
    }
    pub const fn raw_os_error(&self) -> Option<i32> {
        self.errno
    }
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message)?;
        if let Some(errno) = self.errno {
            write!(f, " (errno {errno})")?;
        }
        Ok(())
    }
}

pub type Result<T> = core::result::Result<T, Error>;

fn call(nr: usize, args: [usize; 6], message: &'static str) -> Result<usize> {
    let value = unsafe { syscall(nr, args) };
    if (-4095..0).contains(&value) {
        let errno = -value as i32;
        let kind = match errno {
            1 | 13 => ErrorKind::PermissionDenied,
            2 | 19 => ErrorKind::NotFound,
            4 => ErrorKind::Interrupted,
            11 => ErrorKind::WouldBlock,
            16 => ErrorKind::ResourceBusy,
            22 => ErrorKind::InvalidInput,
            25 | 38 | 95 => ErrorKind::Unsupported,
            _ => ErrorKind::Other,
        };
        Err(Error {
            kind,
            errno: Some(errno),
            message,
        })
    } else {
        Ok(value as usize)
    }
}

pub const RDWR: usize = 2;
pub const NOCTTY: usize = 0o400;
pub const NONBLOCK: usize = 0o4000;
#[cfg(target_arch = "x86_64")]
pub const DIRECTORY: usize = 0o200000;
#[cfg(target_arch = "aarch64")]
pub const DIRECTORY: usize = 0o40000;

#[repr(C)]
struct NetlinkAddress {
    family: u16,
    padding: u16,
    pid: u32,
    groups: u32,
}

pub struct Uevents(File);

impl Uevents {
    pub fn open() -> Result<Self> {
        const NETLINK: usize = 16;
        const UEVENT: usize = 15;
        let socket = File(call(
            nr::SOCKET,
            [NETLINK, 2 | NONBLOCK | 0o2000000, UEVENT, 0, 0, 0],
            "open kernel uevent socket",
        )?);
        let address = NetlinkAddress {
            family: NETLINK as u16,
            padding: 0,
            pid: 0,
            groups: 1,
        };
        call(
            nr::BIND,
            [
                socket.0,
                &address as *const _ as usize,
                core::mem::size_of_val(&address),
                0,
                0,
                0,
            ],
            "subscribe to kernel uevents",
        )?;
        Ok(Self(socket))
    }

    pub fn read_kernel(&self, bytes: &mut [u8]) -> Result<usize> {
        let mut address = NetlinkAddress {
            family: 0,
            padding: 0,
            pid: 0,
            groups: 0,
        };
        let mut len = core::mem::size_of_val(&address) as u32;
        let size = call(
            nr::RECVFROM,
            [
                self.0.0,
                bytes.as_mut_ptr() as usize,
                bytes.len(),
                0,
                &mut address as *mut _ as usize,
                &mut len as *mut _ as usize,
            ],
            "receive kernel uevent",
        )?;
        if len as usize != core::mem::size_of_val(&address)
            || address.family != 16
            || address.pid != 0
        {
            return Ok(0);
        }
        Ok(size)
    }
}

pub struct File(usize);
impl File {
    pub fn open(path: &str, flags: usize) -> Result<Self> {
        let path = CString::new(path)
            .map_err(|_| Error::new(ErrorKind::InvalidInput, "invalid file path"))?;
        const AT_FDCWD: usize = -100isize as usize;
        const CLOEXEC: usize = 0o2000000;
        call(
            nr::OPENAT,
            [AT_FDCWD, path.as_ptr() as usize, flags | CLOEXEC, 0, 0, 0],
            "open",
        )
        .map(Self)
    }

    pub fn directory_entries(&self, mut visit: impl FnMut(&[u8])) -> Result<()> {
        let mut bytes = [0u8; 4096];
        loop {
            let count = call(
                nr::GETDENTS64,
                [self.0, bytes.as_mut_ptr() as usize, bytes.len(), 0, 0, 0],
                "read directory",
            )?;
            if count == 0 {
                return Ok(());
            }
            let mut offset = 0;
            while offset + 19 < count {
                let length = u16::from_ne_bytes([bytes[offset + 16], bytes[offset + 17]]) as usize;
                if length <= 19 || offset + length > count {
                    return Err(Error::new(ErrorKind::Other, "invalid directory record"));
                }
                let name = &bytes[offset + 19..offset + length];
                if let Some(end) = name.iter().position(|&byte| byte == 0) {
                    visit(&name[..end]);
                }
                offset += length;
            }
        }
    }

    pub fn read(&mut self, dest: &mut [u8]) -> Result<usize> {
        call(
            nr::READ,
            [self.0, dest.as_mut_ptr() as usize, dest.len(), 0, 0, 0],
            "read",
        )
    }
    pub fn write(&mut self, src: &[u8]) -> Result<usize> {
        write_fd(self.0, src)
    }

    pub fn write_all(&mut self, mut src: &[u8]) -> Result<()> {
        while !src.is_empty() {
            match self.write(src) {
                Ok(0) => return Err(Error::new(ErrorKind::Other, "write made no progress")),
                Ok(n) => src = &src[n..],
                Err(err) if err.kind() == ErrorKind::Interrupted => (),
                Err(err) => return Err(err),
            }
        }
        Ok(())
    }

    pub fn map_shared(&self, len: usize, offset: u64) -> Result<*mut u8> {
        call(
            nr::MMAP,
            [0, len, 3, 1, self.0, offset as usize],
            "map device buffer",
        )
        .map(|address| address as *mut u8)
    }

    pub fn seek(&self, offset: u64) -> Result<()> {
        call(nr::SEEK, [self.0, offset as usize, 0, 0, 0, 0], "seek").map(|_| ())
    }

    /// The pointer, when required, must have the type and capacity defined by the ioctl.
    pub unsafe fn ioctl(&self, request: usize, arg: usize) -> Result<()> {
        ioctl_fd(self.0, request, arg)
    }
}
impl Drop for File {
    fn drop(&mut self) {
        let _ = call(nr::CLOSE, [self.0, 0, 0, 0, 0, 0], "close");
    }
}

fn ioctl_fd(fd: usize, request: usize, arg: usize) -> Result<()> {
    call(nr::IOCTL, [fd, request, arg, 0, 0, 0], "ioctl").map(|_| ())
}

fn write_fd(fd: usize, src: &[u8]) -> Result<usize> {
    call(
        nr::WRITE,
        [fd, src.as_ptr() as usize, src.len(), 0, 0, 0],
        "write",
    )
}

pub fn log(args: fmt::Arguments<'_>) {
    struct Stderr;
    impl fmt::Write for Stderr {
        fn write_str(&mut self, text: &str) -> fmt::Result {
            let mut bytes = text.as_bytes();
            while !bytes.is_empty() {
                match write_fd(2, bytes) {
                    Ok(0) => return Err(fmt::Error),
                    Ok(count) => bytes = &bytes[count..],
                    Err(err) if err.kind() == ErrorKind::Interrupted => (),
                    Err(_) => return Err(fmt::Error),
                }
            }
            Ok(())
        }
    }
    use fmt::Write;
    let mut out = Stderr;
    let _ = out.write_fmt(args);
    let _ = out.write_str("\n");
}

pub fn sleep_ms(ms: usize) {
    let ts = [ms / 1000, (ms % 1000) * 1_000_000];
    let _ = call(
        nr::NANOSLEEP,
        [ts.as_ptr() as usize, 0, 0, 0, 0, 0],
        "nanosleep",
    );
}

pub fn monotonic_ms() -> Result<u64> {
    const CLOCK_MONOTONIC: usize = 1;
    let mut time = [0u64; 2]; // Linux timespec on both supported architectures.
    call(
        nr::CLOCK_GETTIME,
        [CLOCK_MONOTONIC, time.as_mut_ptr() as usize, 0, 0, 0, 0],
        "read monotonic clock",
    )?;
    Ok(time[0] * 1000 + time[1] / 1_000_000)
}

pub fn uid() -> usize {
    // getuid/geteuid cannot fail.
    unsafe { syscall(nr::GETEUID, [0; 6]) as usize }
}

pub fn uname() -> Result<[[u8; 65]; 6]> {
    let mut fields = [[0u8; 65]; 6];
    call(
        nr::UNAME,
        [fields.as_mut_ptr() as usize, 0, 0, 0, 0, 0],
        "read system identity",
    )?;
    Ok(fields)
}
pub fn disable_dumps() -> Result<()> {
    call(nr::PRCTL, [4, 0, 0, 0, 0, 0], "disable core dumps").map(|_| ())
}

pub fn name_terminal_process() -> Result<()> {
    // Fastfetch uses the terminal process name reported by Linux.
    call(
        nr::PRCTL,
        [15, c"FLT".as_ptr() as usize, 0, 0, 0, 0],
        "set terminal process name",
    )
    .map(|_| ())
}

#[cfg(target_arch = "x86_64")]
core::arch::global_asm!(
    ".text",
    ".global flt_sigreturn",
    "flt_sigreturn:",
    "mov rax, 15",
    "syscall",
    "ud2",
);
#[cfg(target_arch = "x86_64")]
unsafe extern "C" {
    fn flt_sigreturn();
}

pub fn install_signal(signal: usize, handler: extern "C" fn(i32)) -> Result<()> {
    #[cfg(target_arch = "x86_64")]
    let action = [
        handler as usize,
        0x04000000,
        flt_sigreturn as *const () as usize,
        0,
    ];
    #[cfg(target_arch = "aarch64")]
    let action = [handler as usize, 0, 0];
    call(
        nr::SIGACTION,
        [signal, action.as_ptr() as usize, 0, 8, 0, 0],
        "install signal handler",
    )
    .map(|_| ())
}

pub struct Child {
    pid: usize,
    status: Option<i32>,
}
impl Child {
    pub fn spawn_login(slave: &File) -> Result<Self> {
        let pid = call(nr::CLONE, [17, 0, 0, 0, 0, 0], "fork login")?;
        if pid == 0 {
            if let Err(error) = exec_login(slave) {
                log(format_args!("flt: start login: {error}"));
            }
            exit(127);
        }
        Ok(Self { pid, status: None })
    }

    pub fn try_wait(&mut self) -> Result<Option<i32>> {
        self.wait_status(1)
    }
    fn wait_status(&mut self, flags: usize) -> Result<Option<i32>> {
        if self.status.is_some() {
            return Ok(self.status);
        }
        let mut status = 0i32;
        loop {
            match call(
                nr::WAIT4,
                [self.pid, &mut status as *mut i32 as usize, flags, 0, 0, 0],
                "wait for login",
            ) {
                Ok(0) => return Ok(None),
                Ok(_) => {
                    self.status = Some(status);
                    return Ok(self.status);
                }
                Err(error) if error.kind() == ErrorKind::Interrupted => (),
                Err(error) => return Err(error),
            }
        }
    }
}
impl Drop for Child {
    fn drop(&mut self) {
        if self.status.is_none() {
            let _ = call(nr::KILL, [self.pid, 9, 0, 0, 0, 0], "stop login");
            let _ = self.wait_status(0);
        }
    }
}

fn exec_login(slave: &File) -> Result<()> {
    call(nr::SETSID, [0; 6], "create login session")?;
    ioctl_fd(slave.0, 0x540e, 0)?; // TIOCSCTTY
    for fd in 0..3 {
        if slave.0 != fd {
            call(nr::DUP3, [slave.0, fd, 0, 0, 0, 0], "redirect login I/O")?;
        }
    }
    let program = c"/usr/bin/login";
    let argv = [program.as_ptr(), core::ptr::null()];
    let envp = [
        c"PATH=/usr/bin:/bin".as_ptr(),
        c"TERM=xterm-256color".as_ptr(),
        c"COLORTERM=truecolor".as_ptr(),
        c"LANG=C.UTF-8".as_ptr(),
        core::ptr::null(),
    ];
    call(
        nr::EXECVE,
        [
            program.as_ptr() as usize,
            argv.as_ptr() as usize,
            envp.as_ptr() as usize,
            0,
            0,
            0,
        ],
        "execute login",
    )
    .map(|_| ())
}

pub fn exit(status: usize) -> ! {
    unsafe {
        syscall(nr::EXIT_GROUP, [status, 0, 0, 0, 0, 0]);
    }
    loop {
        core::hint::spin_loop();
    }
}

pub fn map_anon(len: usize) -> Result<*mut u8> {
    call(
        nr::MMAP,
        [0, len, 3, 0x22, usize::MAX, 0],
        "allocate anonymous pages",
    )
    .map(|address| address as *mut u8)
}
/// The address and length must describe the caller's mapping.
pub unsafe fn unmap(address: *mut u8, len: usize) {
    let _ = call(
        nr::MUNMAP,
        [address as usize, len, 0, 0, 0, 0],
        "unmap pages",
    );
}
pub fn advise(address: *mut u8, len: usize, advice: usize) -> Result<()> {
    call(
        nr::MADVISE,
        [address as usize, len, advice, 0, 0, 0],
        "advise mapping",
    )
    .map(|_| ())
}
pub fn lock(address: *mut u8, len: usize) -> Result<()> {
    call(nr::MLOCK, [address as usize, len, 0, 0, 0, 0], "lock pages").map(|_| ())
}

/// The loader supplies a valid argv array containing argc pointers to C strings.
#[cfg(not(test))]
pub unsafe fn args(
    argc: usize,
    argv: *const *const core::ffi::c_char,
) -> Result<[&'static str; 2]> {
    if argc != 3 {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "usage: flt --vt NUMBER",
        ));
    }
    let mut result = [""; 2];
    for (index, slot) in result.iter_mut().enumerate() {
        let ptr = unsafe { *argv.add(index + 1) }.cast::<u8>();
        let mut len = 0;
        while unsafe { ptr.add(len).read_volatile() } != 0 {
            len += 1;
        }
        let arg = unsafe { core::slice::from_raw_parts(ptr, len) };
        *slot = core::str::from_utf8(arg)
            .map_err(|_| Error::new(ErrorKind::InvalidInput, "argument is not UTF-8"))?;
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enumerates_linux_device_directory() {
        let directory = File::open("/dev", DIRECTORY).unwrap();
        let mut null = false;
        directory
            .directory_entries(|name| null |= name == b"null")
            .unwrap();
        assert!(null);
    }
}
