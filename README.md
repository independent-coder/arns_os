# ArnsOS v0.3

A freestanding 64-bit (`x86_64`) operating system written in **Rust**, booting on both **QEMU** and **real bare-metal hardware** via `bootloader 0.11` with a native **32-bit HD linear framebuffer**.

---

## Features

- **Kernel & Hardware**
  - Freestanding `#![no_std]` `x86_64` Rust kernel (`bootloader_api 0.11`)
  - Native **32-bit RGB/BGR HD linear framebuffer** (`kernel/src/fb.rs`) with automatic max-resolution detection
  - **1 MiB kernel heap** (`linked_list_allocator`) powering `alloc` (`Vec`, `String`, `Box`, `BTreeMap`)
  - **8259 PIC + PIT (60 Hz)** with hardware IRQ masking & lock-free PS/2 keyboard scancode ring-buffer
  - **PS/2 Mouse driver (IRQ 12)** + **CMOS Real-Time Clock (RTC)** + **PC Speaker audio**
  - Tested on real bare-metal hardware (HP Pavilion dv6, AMD Phenom II N870)

- **Shell & Filesystem**
  - Native HD console (`scale 1` fine HD / `scale 2` large) with dynamic grid sizing
  - Dynamic command history (`ArrowUp`/`ArrowDown`, `history`), `Tab` auto-completion, and `$VAR` environment variables (`set`, `unset`, `env`)
  - **In-memory filesystem (`ramfs`)**: `ls`, `cat`, `touch`, `write`, `append`, `rm`
  - **Full-screen text editor (`edit <file>`)** with live RTC clock, scrolling, and `F2` save to `ramfs`

- **Window Manager & HD Apps**
  - **`wm`** (`ArnsWM`): native HD 32-bit window manager with draggable/focusable windows (Launcher, System Monitor, Notes), live RTC/RAM top bar, and mouse cursor
  - **`mandel`**: interactive HD Mandelbrot fractal explorer with **128-bit Q4.60** fast mode (`2^50×`) and **Extreme 256-bit Q8.248** mode (`E`, up to `2^230×` zoom, up to `16,384` iterations), 3 RGB palettes, and XOR crosshair cursor

- **Games, Demos & Math**
  - **`sand`**: Falling Sand physics sandbox (Sand, Water, Stone, Wood, Fire, Steam) with PS/2 mouse controls
  - **`raycast`**: 3D Wolfenstein-style raycaster
  - **`snake`**, **`piano`**, **`fire`** (DOOM fire), **`matrix`** (full-screen HD rain), **`gfx`**, **`graph <expr>`**
  - **`crunch`**: arbitrary-precision RAM BigInt Fibonacci (`0..=50000`, saved to `fib.txt`), Pi spigot, primes sieve, prime factorization, Collatz
  - **`cpuid`**, **`bench`** (RDTSC CPU/RAM benchmarks), **`fps`** (global FPS overlay toggle)

---

## Project Structure

```text
arns_os/
├── Cargo.toml            # Host runner & disk image builder (bootloader 0.11)
├── build.rs              # Builds kernel + generates dist/arns_os_{bios,uefi}.img
├── src/main.rs           # Launches QEMU with SDL PC Speaker audio & WHPX
└── kernel/               # Freestanding x86_64-unknown-none Rust kernel
    ├── Cargo.toml
    └── src/
        ├── main.rs       # Kernel entry point, splash screen & main hlt loop
        ├── fb.rs         # 32-bit HD linear framebuffer driver
        ├── vga_buffer.rs # Dynamic HD text console (scale 1 / 2)
        ├── vga_gfx.rs    # Mode 13h compatibility layer + HD upscaler + FPS overlay
        ├── allocator.rs  # 1 MiB static kernel heap
        ├── interrupts.rs # IDT, PIC, PIT, lock-free keyboard queue & mouse IRQ 12
        ├── mouse.rs      # PS/2 mouse packet decoder
        ├── rtc.rs        # CMOS Real-Time Clock
        ├── ramfs.rs      # In-memory filesystem
        ├── shell.rs      # Interactive shell
        ├── editor.rs     # Full-screen text editor
        ├── wm.rs         # Native HD Window Manager (ArnsWM)
        ├── mandel.rs     # HD Mandelbrot explorer (128-bit & Extreme 256-bit)
        ├── sand.rs       # Falling Sand sandbox
        └── ...           # raycast, snake, piano, fire, matrix, grapher, crunch, sysinfo, sound
```

---

## Building & Running

### Prerequisites
- **Rust nightly** with `rust-src` component (`rustup component add rust-src`)
- **QEMU** (`qemu-system-x86_64` in `PATH`)

### Run in QEMU
```bash
cargo run
```
For an optimized release build:
```bash
cargo run --release
```

### Flash to USB (Bare-Metal)
Every build automatically generates bootable disk images in `dist/`:
- `dist/arns_os_bios.img` — Legacy BIOS / MBR (with CHS-patched MBR for older BIOSes)
- `dist/arns_os_uefi.img` — Modern UEFI (disable Secure Boot)

Flash the appropriate `.img` to a USB drive using **Rufus** (DD Image mode) or **balenaEtcher**, then boot from USB.

---

## Quick Command Reference

| Category | Commands |
| :--- | :--- |
| **System** | `about`, `cpuid`, `bench`, `mem`, `uptime`, `date`, `time`, `beep`, `sound`, `mute`, `clear`, `splash`, `reboot` |
| **Shell & Math** | `help [cat]`, `echo`, `set`, `unset`, `env`, `history`, `color`, `scale <1\|2>`, `calc`, `crunch`, `graph` |
| **Files (RAMFS)** | `ls`, `cat`, `touch`, `write`, `append`, `rm`, `edit` |
| **GFX & WM** | `wm`, `mandel`, `matrix`, `fire`, `gfx`, `fps` |
| **Games** | `sand`, `raycast`, `snake`, `piano` |
