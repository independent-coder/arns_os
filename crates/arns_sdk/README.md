# `arns_sdk` — ArnsOS Ring 3 Userspace SDK (ABI v2)

100% Pure-Rust `#![no_std]` SDK for compiling standalone **x86_64 ELF64** Ring 3 applications, games, and emulators for **ArnsOS**.

## Features
- **Dynamic Heap (`ArnsAllocator`)**: Drop-in `#[global_allocator]` backed by `SYS_MMAP` (up to ~1.73 GiB virtual space, automatically reclaimed on exit or fault).
- **Fast RGB32 Graphics**: `fb_blit` / `fb_blit_centered` (direct hardware framebuffer blitting with integer scaling).
- **48 kHz Stereo Audio**: `audio_start` + `audio_push_pcm` routed to the AC'97 driver.
- **Streaming File I/O**: `File::open` + `read_at(offset, buf)` across ArnsFS, FAT32 (`/fat/...`), and NTFS (`/ntfs/...`) — ideal for large multi-hundred-MB images without loading the whole file into RAM.
- **Inputs & CLI Args**: Raw PS/2 scancodes (`read_scancode`), HD mouse (`mouse_state`), and command-line arguments (`args()`).

## Quick Start

1. Create a new binary crate with `arns_sdk` as a path dependency:
```toml
[dependencies]
arns_sdk = { path = "../arns_os/crates/arns_sdk" }
```

2. Write `src/main.rs`:
```rust
#![no_std]
#![no_main]
extern crate alloc;

use alloc::vec;

arns_sdk::entry!(main);

fn main() -> i32 {
    let cli = arns_sdk::args();
    arns_sdk::println!("PID {} | Args: '{}'", arns_sdk::getpid(), cli);

    let (w, h) = (320, 240);
    let mut fb = vec![0x00182438u32; w * h];
    for y in 0..h {
        for x in 0..w {
            fb[y * w + x] = (((x * 255 / w) as u32) << 16) | (((y * 255 / h) as u32) << 8) | 0xA0;
        }
    }
    arns_sdk::fb_blit_centered(&fb, w, h);
    arns_sdk::wait_key();
    0
}
```

3. Build an ELF64 binary with the included linker script:
```powershell
$env:RUSTFLAGS = "-C link-arg=-T../arns_os/crates/arns_sdk/arns_user.ld -C relocation-model=static"
cargo +nightly build --release --target x86_64-unknown-none
```

4. Copy the resulting `.elf` onto your ArnsOS FAT32/USB drive or ArnsFS and run:
```
exec /fat/myapp.elf /fat/game.bin
```
