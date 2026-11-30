#![cfg_attr(not(test), no_std)]
#![cfg_attr(not(test), no_main)]

extern crate alloc;

#[cfg(any(target_os = "none", all(test, target_os = "linux")))]
mod bitmap;
#[cfg(any(target_os = "none", all(test, target_os = "linux")))]
mod builtin_font;
#[cfg(any(target_os = "none", all(test, target_os = "linux")))]
mod console;
#[cfg(any(target_os = "none", all(test, target_os = "linux")))]
mod console_font;
#[cfg(any(target_os = "none", all(test, target_os = "linux")))]
mod drm;
#[cfg(any(target_os = "none", all(test, target_os = "linux")))]
mod input;
#[cfg(any(target_os = "none", all(test, target_os = "linux")))]
mod issue;
#[cfg(any(target_os = "none", all(test, target_os = "linux")))]
mod linux;
mod mouse;
#[cfg(any(target_os = "none", all(test, target_os = "linux")))]
mod os;
#[cfg(all(not(test), target_os = "none"))]
mod runtime;
mod terminal;
mod unicode;

#[cfg(all(
    not(test),
    not(all(
        target_os = "none",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))
))]
compile_error!(
    "Build FLT with --target x86_64-unknown-none or aarch64-unknown-none for the Linux virtual console"
);
