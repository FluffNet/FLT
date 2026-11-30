# FLT (FluffLinuxTerminal)

Based on [KMSCON](https://github.com/kmscon/kmscon). FLT is an independent Rust implementation of a local Linux virtual console for Fluff Linux and Fluff Linux Server.

FLT 0.1 is a prototype. It renders to a 32-bit Linux framebuffer, reads input through evdev, and starts the system login in a PTY. It uses the kernel console font and supports a custom ANSI palette, 256 colors, true color, basic alternate-screen applications, mouse selection and scrollback. It runs on a Linux VT without a display server. This version uses the Rust standard library and Linux system interfaces with no third-party Cargo dependencies.

## Local clipboard

- Left-drag to highlight visible console text.
- Press Ctrl+Shift+C to save the selection. Press Ctrl+Shift+V or middle-click to paste it at the input cursor.
- A login gets one clipboard entry. It is allocated on demand, capped at 100 MiB and replaced on the next successful copy. The current selection UI covers the visible screen.
- Clipboard pages are locked to keep them out of swap and excluded from process dumps. FLT refuses a copy if it cannot lock the pages. The clipboard has no files, history, or sharing API. FLT wipes the buffer when it is replaced or the login exits.
- SSH uses the terminal running the SSH client. Local FLT clipboard data is accessible to privileged system administrators. Pasted text becomes normal terminal input and is subject to the receiving program's behavior.

## Try it on a spare virtual console

Build with a Rust 2024-compatible toolchain on Linux using `cargo build --release --offline`. Run `cargo test --offline` for the terminal and paste tests.

For a temporary VM test, copy the binary to a root-owned directory before executing it as root, then run it with `--vt 8` on an unused console and switch there with `chvt 8`. Keep an SSH connection or a separate working console available. Ctrl+Alt+F1 switches back to tty1 when supported by the keyboard. Ending the login exits the standalone process. No system defaults are changed by this test.

The optional systemd template expects the binary at `/usr/bin/flt`. It starts a new login when the previous one exits and starts the stock getty if FLT fails. The template has no default boot target. Keep the stock console available while testing.

## Current limits

The prototype uses fbdev compatibility, a fixed US keyboard layout, and the glyphs available in the kernel console font. It currently lacks native DRM modesetting, input device hotplug, multi-monitor support, and complete Unicode and terminal escape-sequence coverage. These are required before treating FLT as a general replacement for KMSCON.
