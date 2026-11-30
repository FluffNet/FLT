// Startup and compiler memory intrinsics for the freestanding binary.
use crate::os;
use core::alloc::{GlobalAlloc, Layout};
use core::arch::global_asm;
use core::ffi::{c_char, c_void};

#[cfg(target_arch = "x86_64")]
global_asm!(
    ".section .text._start,\"ax\",@progbits",
    ".global _start",
    "_start:",
    "xor ebp, ebp",
    "mov rdi, [rsp]",
    "lea rsi, [rsp+8]",
    "and rsp, -16",
    "call flt_start",
    "ud2",
);

#[cfg(target_arch = "aarch64")]
global_asm!(
    ".section .text._start,\"ax\",@progbits",
    ".global _start",
    "_start:",
    "ldr x0, [sp]",
    "add x1, sp, #8",
    "mov x29, xzr",
    "mov x30, xzr",
    "bl flt_start",
    "brk #0",
);

// The Linux process loader supplies argc and argv directly on the initial stack.
#[unsafe(no_mangle)]
extern "C" fn flt_start(argc: usize, argv: *const *const c_char) -> ! {
    let result = unsafe { os::args(argc, argv) }.and_then(crate::console::run);
    if let Err(error) = result {
        os::log(format_args!("flt: {error}"));
        os::exit(if error.kind() == os::ErrorKind::VtInUse {
            77
        } else {
            1
        });
    }
    os::exit(0);
}

struct KernelAllocator;

#[global_allocator]
static ALLOCATOR: KernelAllocator = KernelAllocator;

// A private, independent mapping per allocation. No shared allocator state
// survives across fork. Mapping addresses also satisfy Linux page alignment.
unsafe impl GlobalAlloc for KernelAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if layout.align() > 4096 {
            return core::ptr::null_mut();
        }
        os::map_anon(layout.size()).unwrap_or(core::ptr::null_mut())
    }
    unsafe fn dealloc(&self, address: *mut u8, layout: Layout) {
        unsafe { os::unmap(address, layout.size()) };
    }
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo<'_>) -> ! {
    os::log(format_args!("flt: {info}"));
    os::exit(1);
}

// Volatile accesses prevent LLVM from lowering the loops back into calls to
// these same symbols. The caller supplies readable and writable ranges.
#[unsafe(no_mangle)]
unsafe extern "C" fn memcpy(dest: *mut c_void, src: *const c_void, len: usize) -> *mut c_void {
    for i in 0..len {
        unsafe {
            dest.cast::<u8>()
                .add(i)
                .write_volatile(src.cast::<u8>().add(i).read_volatile())
        };
    }
    dest
}

#[unsafe(no_mangle)]
unsafe extern "C" fn memmove(dest: *mut c_void, src: *const c_void, len: usize) -> *mut c_void {
    if (dest as usize) <= (src as usize) {
        unsafe { memcpy(dest, src, len) };
    } else {
        for i in (0..len).rev() {
            unsafe {
                dest.cast::<u8>()
                    .add(i)
                    .write_volatile(src.cast::<u8>().add(i).read_volatile())
            };
        }
    }
    dest
}

#[unsafe(no_mangle)]
unsafe extern "C" fn memset(dest: *mut c_void, byte: i32, len: usize) -> *mut c_void {
    for i in 0..len {
        unsafe { dest.cast::<u8>().add(i).write_volatile(byte as u8) };
    }
    dest
}

#[unsafe(no_mangle)]
unsafe extern "C" fn memcmp(left: *const c_void, right: *const c_void, len: usize) -> i32 {
    for i in 0..len {
        let difference = unsafe {
            i32::from(left.cast::<u8>().add(i).read_volatile())
                - i32::from(right.cast::<u8>().add(i).read_volatile())
        };
        if difference != 0 {
            return difference;
        }
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn bcmp(left: *const c_void, right: *const c_void, len: usize) -> i32 {
    unsafe { memcmp(left, right, len) }
}

#[unsafe(no_mangle)]
extern "C" fn rust_eh_personality() -> ! {
    os::exit(1);
}
