# FLT (FluffLinuxTerminal)

Based on [KMSCON](https://github.com/kmscon/kmscon). FLT is an independent Rust implementation of a local Linux virtual console for Fluff Linux and Fluff Linux Server.

FLT renders directly through DRM/KMS on a local Linux virtual console, with a 32-bit framebuffer fallback. It reads evdev input and detects newly connected input devices, uses the active Linux virtual-console keymap and its compose table, and starts the system login in a PTY. It uses bundled, antialiased Hack at an 11×20 default cell size and supports a custom ANSI palette, 256 colors, true color, basic alternate-screen applications, mouse selection, and scrollback.

Before the login prompt, FLT displays the system's `/etc/issue` banner with the console name, kernel version, and other fields supplied by the distribution.

![Fastfetch showing Fluff Linux and identifying the terminal as FLT](docs/fastfetch.png)

[View btop running in FLT](docs/btop.png)

The release executable uses Rust's `core` and `alloc` and calls the Linux kernel directly. It has no third-party Cargo dependencies, C runtime, or shared-library dependencies. The host system supplies the kernel, drivers, console fonts and keymaps, and `/usr/bin/login`.

Use Ctrl+Plus or Ctrl+Minus to change text size during a local session, and Ctrl+0 to restore the default. The keypad shortcuts work too, with Num Lock on for keypad 0. FLT uses Hack glyphs rendered at each size, up to 44×80 cells for high-resolution displays. It updates the terminal grid and notifies the running application when the size changes.

Use Ctrl+Backspace to delete the previous word in the shell, like Ctrl+W.

Num Lock starts on at each login prompt. You can still toggle it with the Num Lock key.

The mouse pointer appears when FLT detects a pointer device or when you move it. It hides as soon as you type or unplug the active mouse, and after two seconds without movement.

## Optional Unicode fallback font

The bundled font includes DejaVu Sans Mono for additional glyphs, box drawing and combining marks. FLT draws Unicode Braille patterns at the current text size, including the characters btop uses for graphs. Additional glyphs can come from the kernel font, the built-in VGA bitmap, or the optional HEX font. To supply more glyphs, place an uncompressed [GNU Unifont HEX font](https://unifoundry.com/unifont/index.html) at `/etc/flt/unifont.hex`. FLT loads it when a console process starts. It supports 8×16 and 16×16 bitmap glyphs, including supplementary Unicode code points if the file contains them. Wide glyphs use two terminal cells. Font coverage depends on the chosen file. Bidirectional layout, script shaping, and color emoji remain open. Include the [Hack](assets/Hack-LICENSE) and [DejaVu](assets/DejaVu-LICENSE) font notices when distributing the binary.

## Local clipboard

- Left-drag to highlight visible console text. Click to clear the highlight. Apps that request mouse tracking receive mouse clicks, drags, and wheel events. Hold Shift while dragging in those apps to select console text for FLT's clipboard.
- Press Ctrl+Shift+C to save the selection. Press Ctrl+Shift+V or middle-click to paste it at the input cursor.
- While an app has mouse tracking on, hold Shift for FLT's middle-click paste. Ctrl+wheel changes the console font size.
- A login gets one clipboard entry. It is allocated on demand, capped at 100 MiB and replaced on the next successful copy. The current selection UI covers the visible screen.
- Clipboard pages are locked to keep them out of swap and excluded from process dumps. FLT refuses a copy if it cannot lock the pages. The clipboard has no files, history, or sharing API. FLT wipes the buffer when it is replaced or the login exits.
- SSH uses the terminal running the SSH client. Local FLT clipboard data is accessible to privileged system administrators. Pasted text becomes normal terminal input and is subject to the receiving program's behavior.

## Build both Pacman packages

On Fluff Linux, use Rust with both freestanding targets. The build script also uses Bash, libarchive (`bsdtar`), gzip, zstd, and standard Linux tools including `flock`.

```sh
rustup target add aarch64-unknown-none x86_64-unknown-none
./build-fakeroot
```

The script compiles both binaries from this checkout and creates `fakeroot-x86_64/` and `fakeroot-aarch64/` next to it. Each directory contains `.PKGINFO`, `.MTREE`, and the installed `usr/` tree. It also writes the archives below next to the script. The archives record root ownership and omit extended attributes.

| Architecture | Pacman package |
| --- | --- |
| x86_64 | `flt-2026.12-1-x86_64.pkg.tar.zst` |
| aarch64 | `flt-aarch64-2026.12-1-aarch64.pkg.tar.zst` |

The ARM package provides `flt` and has its own name so both architectures can share the FluffNet repository database. Both packages contain the embedded Hack and DejaVu glyphs and their license notices. They depend on systemd for the console service, util-linux for login, and ncurses for the `xterm-256color` terminal definition used by console apps.

See [third-party notices](THIRD-PARTY.md) for font and upstream attribution.

Both archives are ready for the normal FluffNet signing workflow. The generated fakeroots also work with Fluff Linux's `build-pkg` command for manual repackaging.

## Try it on a spare virtual console

To compile an executable on its own, use the target for the machine where it will run.

```sh
cargo build --release --offline --target aarch64-unknown-none
cargo build --release --offline --target x86_64-unknown-none
```

Both targets produce Linux ELF executables that use the Linux syscall ABI. On Linux, `readelf -dW` should report no dynamic section and `nm -u` should report no undefined symbols. Run `cargo test --offline` on a native Linux x86_64 or aarch64 machine for the ABI and behavior tests.

For a temporary VM test, copy the binary to a root-owned directory before executing it as root, then run it with `--vt 8` on an unused console and switch there with `chvt 8`. Keep an SSH connection or a separate working console available. Ctrl+Alt+F1 switches back to tty1 when supported by the keyboard. Ending the login exits the standalone process. No system defaults are changed by this test.

The distribution template `fltvt@.service` accepts `ttyN` instances and leaves occupied graphics VTs alone. Install its `fltvt@tty1.service.d` drop-in alongside it to reserve tty1 when a display manager is installed. The manual `flt@.service` template expects the binary at `/usr/bin/flt`. It starts a new login when the previous one exits and starts the stock getty if FLT fails. The template has no default boot target. Keep the stock console available while testing.

## Current limits

The DRM backend shares one console across displays on the selected graphics card. The largest output sets the terminal grid. Smaller displays fit the full console into their available space and preserve its proportions. FLT detects added, removed, and reconnected displays and resizes the application as needed without restarting the login. Mirroring across multiple GPUs, broader font and Unicode shaping, and broader terminal protocol coverage remain open.
