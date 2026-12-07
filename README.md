# ArnsOS v1.2.0

A freestanding 64-bit (`x86_64`) operating system written **100% in Rust**, booting on both **QEMU** and **real bare-metal hardware** via `bootloader 0.11` with a **100% native 32-bit HD double-buffered framebuffer**.

---

## Features

- **Kernel & Hardware**
  - Freestanding `#![no_std]` `x86_64` Rust kernel (`bootloader_api 0.11`) compiled with custom hardware-SSE2 target (`kernel/x86_64-arns_os.json`, `-mmx,+sse,+sse2`, no `soft-float`) + runtime `CR4.OSXSAVE` / `XCR0` AVX/AVX2 enablement and PII-free builds (`strip = "debuginfo"` + dynamic `--remap-path-prefix`)
  - **100% native 24/32-bit RGB/BGR HD linear framebuffer** (`kernel/src/drivers/fb.rs`) with **PAT Write-Combining (WC)** on VRAM, `u32`-aligned RAM double-buffering (zero flicker), automatic max-resolution detection, and **live runtime resolution switching (`res 720p|900p|1080p|1440p|4k|<W>x<H>`)** via Bochs/QEMU VBE (`0x01CE`/`0x01CF`, 64 MiB VRAM)
  - **Dynamic Physical RAM Heap** (`kernel/src/allocator.rs`, `kernel/src/memory.rs`): automatically maps the largest usable physical RAM region from `boot_info.memory_regions` (zero static `.bss` heap bloat — boots on 128 MiB machines and scales to multi-gigabyte RAM on modern PCs & QEMU `-m 4G -smp 4 -cpu max`) + **4-level Paging MMIO mapper & physical DMA frame allocator**
  - **16-bit 48 kHz Stereo Audio (Intel HDA + Intel AC'97 DMA)** (`kernel/src/drivers/hda.rs`, `kernel/src/drivers/ac97.rs`) + **PC Speaker** (`sound.rs`): click-free DMA ring zeroing & 4 ms fade ramps, **8-voice polyphonic stereo synth** with smooth attack/release envelopes, non-blocking **`play_sfx`**, **16-bit stereo Cmaj9 boot chime**, background playback (`play`, `audio stop|vol|demo`), **WAV**, streaming pure-Rust **MP3** (`nanomp3` with seek reservoir priming), lossless **FLAC** (`rusty_flac` 16/24-bit), **QOA**, **AIFF**, **Sun AU**, and custom **`AAZ1`** codec (`aaz`)
  - **True `x86_64` Multi-Core SMP (`kernel/src/smp.rs`)**: ACPI MADT (`APIC`) RSDP v1/v2 parser, Local APIC INIT→SIPI→SIPI AP wakeup, 16→32→64-bit `global_asm!` trampoline (`0x8000`) with per-core 64 KiB stacks + FPU/SSE2 + PAT WC + IDT, **lock-free Dynamic Work-Stealing `smp::parallel_for` worker pool** (**3.9× speedup** on 4 cores = 97.5% parallel efficiency in `bench`), live per-core CPU% (`C0..C3` in `htop`), and automatic QEMU `-smp 4 -m 4G`
  - **True `x86_64` Ring 3 Userspace & ELF64 Loader** (`kernel/src/user.rs`, `crates/arns_std`): Ring 0/3 GDT + TSS (`RSP0`), hardware `syscall`/`sysret` (`EFER.SCE`, `STAR`, `LSTAR`, `FMASK`), isolated `USER_ACCESSIBLE` paging, 13 native syscalls with pointer validation, hardware Ring 3 fault recovery (`SIGSEGV`/`SIGBUS`/`SIGFPE`/`SIGILL` kill offending process cleanly without Kernel Panic), shell `exec <file.elf>` & `./<file.elf>`, and built-in `hello.elf` & `crash.elf` demos
  - **Preemptive `x86_64` Kernel Multi-Threading** (`kernel/src/sched.rs`): round-robin preemptive scheduler (60 Hz PIT IRQ, `naked_asm!` context switch + full `fxsave64`/`fxrstor64` FPU/SSE state, 64 KiB per-thread kernel stacks, IRQ-safe global allocator & lock-free spinlock guards), shell background jobs (`<cmd> &`, `bg <cmd>`, `ps`, `kill <tid>`, `spawn demo|burn`), and live thread monitoring/killing in `htop`
  - **Cooperative Service Manager** (`kernel/src/services.rs`, `service list|start|stop|restart|status`): auto-starts **`ftpd` (:21)** and **3s debounced `autosave`** at boot (plus `httpd`, `sshd`, `netd`) while using the shell or `ArnsWM 2.0`
  - **Instant HD Boot Screen** with real-time driver initialization progress bar (`AHCI` → `Audio` → `Ethernet/DHCP` → `ArnsFS` → `USB EHCI` → `FAT32`)
  - **PCI Bus Scanner** (`kernel/src/drivers/pci.rs`, `lspci`) + **100% Rust AHCI SATA 448 KiB Multi-PRDT DMA driver** (`kernel/src/drivers/ahci.rs`, `lsblk`, 896-sector scatter-gather bursts) + **USB 2.0 EHCI Host Controller & Mass Storage (BOT + SCSI 4 KiB bursts)** (`kernel/src/drivers/usb.rs`, `lsusb`): BIOS-to-OS handoff (`USBLEGSUP`), hot-rescan (`lsusb rescan`), verified on real USB flash drives on bare-metal hardware
  - **Custom Networking Stack + TLS 1.3 + HTTP / FTP / SSH-2 Servers** (`kernel/src/drivers/e1000.rs`, `kernel/src/drivers/rtl8125.rs`, `kernel/src/drivers/rtl8168.rs`, `kernel/src/net/`): Intel e1000, **Realtek RTL8125/8126 2.5GbE/5GbE**, & Realtek RTL8168/8111 Gigabit DMA drivers, Ethernet II, ARP, IPv4, ICMP (`ping`), UDP/DNS (`nslookup`), **DHCP** (`dhcp`), **TCP + HTTP/HTTPS (TLS 1.3 `AES-128-GCM-SHA256`)** (`curl`, `speedtest`), **HTTP Web Server** (`httpd`, `http://localhost:8080`), **RFC 959 FTP Server** (`ftpd`, `localhost:2121`, PASV/EPSV, WinSCP/FileZilla verified with multi-megabyte transfers), and **Pure-Rust SSH-2 Server** (`sshd`, `ssh -p 2222 arns@localhost`, `ecdh-sha2-nistp256` + `ecdsa-sha2-nistp256` + `aes128-ctr` + `hmac-sha2-256`, interactive PTY shell & `exec`)
  - **8259 PIC + PIT (60 Hz)** with hardware IRQ masking & lock-free PS/2 keyboard scancode ring-buffer
  - **PS/2 Mouse driver (IRQ 12)** + **CMOS Real-Time Clock (RTC)** + **PC Speaker audio**
  - **Psychedelic animated Kernel Panic BSOD** with glitch/plasma animation, 5-note synth alarm, clean filename reporting, and `R` to reboot
  - Tested on real bare-metal hardware (HP Pavilion dv6, AMD Phenom II N870 + AMD SATA AHCI controller)

- **Shell, Filesystem & ArnsScript IDE**
  - **Ultra-Fast HD Console (`~100×` faster scroll)** with **`scale <1|1.5|2>`**, **512-line scrollback buffer** (`PageUp`/`PageDown` + mouse wheel), **7-category `help`** (`sys`, `net`, `audio`, `files`, `shell`, `gfx`, `games`), **pixel-perfect continuous HD tables** (`help`, `df`, `service`, `lspci`, `lsblk`, `lsusb`, `table`), and **`fetch`** (Neofetch-style system info)
  - Dynamic command history (`ArrowUp`/`ArrowDown`, `history`), `Tab` auto-completion, `$VAR` environment variables (`set`, `unset`, `env`), and **`fetch`** (Neofetch-style system info)
  - **Persistent 5 GiB 64-bit Lazy On-Demand Hierarchical ArnsFS 2.0 (`AHCI SATA DMA` / `ATA PIO`)**: mounts a 5 GiB disk in **< 5 ms using 0 MiB of RAM** (scans only file headers at boot, streams file payloads on demand via 448 KiB AHCI bursts, zero-copy chunked multi-GB FTP `STOR` uploads, incremental prefix-skipping `sync` & 3s debounced `autosave`, full directory hierarchy `mkdir`/`cd`/`pwd`/`rmdir`/`mv`, glob/regex support, and Windows host CLI `arnsfs`)
  - **FAT32 Read/Write Filesystem & Intuitive VFS Navigation (`cd /usb`, `cd /fat`)** (`kernel/src/fs/fat32.rs`): full MBR/GPT + Long File Names (LFN) over USB 2.0 EHCI, AHCI SATA & ATA with **contiguous multi-sector bursts, FAT sector caching, and O(N) cluster allocation** (`cd`, `pwd`, `ls`, `cat`, `write`, `mkdir`, `rm`, `edit`, `view`, `play`, `Tab` autocomplete) + automatic 64 MiB `fat32_disk.img` on QEMU USB EHCI
  - **ArnsMPEG (`arnsmpeg` / `ffmpeg`)**: universal `#![no_std]` media transcoder & archive suite (`arnsmpeg codecs` for full table):
    - **Images (13 decode → 10 encode)**: pure-Rust encoders for **PNG** (adaptive Sub/Up/Paeth + zlib), **WebP Lossless (`VP8L`)**, **GIF89a** (256-col Floyd-Steinberg + LZW), **ICO**, **JPEG** (4:2:0 YCbCr AAN DCT + Annex K Huffman, `-q 1..100`), **QOI**, **IAZ1**, **BMP**, **TGA**, **PPM**, plus `-s WxH`, `-rot`, `-flip`, `-gray`, `-inv`
    - **Audio (8 decode → 6 encode)**: pure-Rust encoders for **FLAC** (Mid-Side FIXED 0–4 + Rice), **QOA** (4-tap LMS ~5:1), **AAZ1** (4-bit IMA-ADPCM), **WAV**, **AIFF**, **Sun AU**, plus **AAC-LC/HE-AAC (`.aac`/`.m4a`/`.mp4`)** decoding via `#![no_std]` `rusty_aac`, and `-ss`, `-t`, `-ar`, `-ac`, `-vol`
    - **Video (`.mp4`/`.h264`/`.avi`)**: **H.264/AVC encoding** (`rusty_h264`), audio extraction (`-vn`), frame thumbnail (`-ss` → any image format), AVI trim/mute/remux (`-ss`, `-t`, `-an`)
    - **Archives & Compression**: pure-Rust `#![no_std]` **ZIP** (Store/Deflate + CRC32), **RAR4 & RAR5 extraction** (`.rar`), **Bzip2** (`.bz2`/`.tar.bz2`), **Zstd** (`.zst`/`.tar.zst`), **XZ / LZMA** (`.xz`/`.tar.xz`/`.lzma`), **Brotli** (`.br`), **LZ4** (`.lz4`), **Snappy** (`.sz`), **GZIP** (`.gz`/`.tar.gz`), **TAR** (`.tar`), and **ArnsZip** (`.az`) via `compcol 0.8.1` & `miniz_oxide 0.8`
  - **ArnsScript 2.0 (`run <file.as> [args]`, `run -e "code"`, `arns` REPL)**: full built-in interpreted language with `num`/`str`/`bool`/`list`/`null`, `and`/`or`/`not`/`**`/`+=`, `elif`/`break`/`continue`/`for .. step`/`for x in arr`, recursive functions with parameters & `return`, 40+ math/string/list/file/shell builtins (`shell`, `exec`, ArnsFS + `/fat/...`), and a **60 FPS HD 2D Graphics + Mouse/Keyboard Game API** (`bounce.as`) — see [ARNSSCRIPT.md](ARNSSCRIPT.md)
  - **ArnsHex (`hex` / `hexdump <file>`)**: native HD 3-pane binary hex viewer (Offset | 16 Hex Bytes | ASCII + live `u8`/`i8`/`bin`/`u16 LE`/`u32 LE` inspector, `G` Goto, `F`/`N` ASCII & `0xHEX` search, mouse click & wheel, and `hex [-n N] <file> > out.txt` export on ArnsFS & FAT32/USB)
  - **ArnsEdit 2.0 (`edit <file>`)**: single-pass true-color HD code editor (Tokyo Night theme) with line numbers, scrollbar, mouse click-to-cursor & wheel scroll, multi-language syntax highlighting (`.as`, `.rs`, `.json`, `.html`), Undo (`F8`), Incremental Find (`F3`), Goto Line (`F4`), Duplicate/Delete Line (`F6`/`F7`), Auto-Indent, **`F5` Save & Run**, and full ArnsFS + FAT32/USB support

- **Window Manager, Games & HD Apps (All Native HD 32-bit)**
  - **`wm`** (`ArnsWM 2.0`): native HD desktop environment with 6 resizable/minimizable/maximizable windows (`Apps & Games`, `ArnsFiles`, `Image Preview`, `Desktop Terminal`, `System & Network`, `Notes / Code Viewer`), separate fast cursor save/restore, bottom Dock, and live status bar
  - **`htop` / `top`** (`ArnsTop`): live native HD system monitor (Tokyo Night) with real RDTSC **CPU%** & dynamic **Heap RAM** 64-point sparklines, ArnsFS disk meter, live hardware IRQ counters (`PIT`/`KBD`/`MSE`), sortable process/thread/service table with context-switch counter, and interactive `Enter`/`R`/`X`/`D` controls
  - **`video <file.mp4|h264|avi|mpg|m1v|mjpg>`** (`ArnsVideo`): native **1080p HD & 4K UHD (`3840×2160 @ 30fps`)** video player supporting **H.264/AVC (`rusty_h264` + `#![no_std]` pure-Rust SSE2/SSE4.1/AVX2 SIMD `rusty_h264-accel`, ~7.1 ms/frame @ 1080p30 / 0 dropped, 4K adaptive B-frame skip, B-frame POC reordering, SMP-parallel direct scaled YUV420→`u32` blit)** inside **MP4/MOV/M4V (ISO-BMFF)**, raw `.h264`, **MPEG-1 (`plmpeg`)** & **MJPEG** inside `.avi`/`.mpg`, with synchronized **AAC-LC/HE-AAC (`rusty_aac` `#![no_std]` port)**, **MP3**, or **16-bit PCM stereo audio** (zero-flicker quiet seek), `I` extensive live info card, `Space` Play/Pause, `←`/`→` ±5s, `PgUp`/`PgDn` ±30s, `0`–`9` jump %, mouse progress-bar seek, `↑`/`↓` volume, loop, and fullscreen (`H`/`F`)
  - **`sort [-no_limit] [image]`** (`ArnsSortViz`): native HD sorting algorithm visualizer & pure-CPU RDTSC benchmark (QuickSort, MergeSort, HeapSort, ShellSort, InsertionSort, CocktailShaker, and **multi-core `SMP-MergeSort`** key `7`) with 3 modes (**Numbers Bars**, **Native Full-Res Image Slices**, **Pixel-Sort**), up to `65536×` speed, and smooth 16-bit stereo sine-wave audio
  - **`sheet [file.csv]` / `excel`** (`ArnsSheet`): native HD spreadsheet (26×100 grid, Tokyo Night theme) with live Excel formula engine (`=A1+B2*3`, `=SUM`, `=AVG`/`=AVERAGE`, `=MIN`, `=MAX`, `=COUNT`, cycle & `#DIV/0!` detection), mouse click & wheel, and CSV import/export on ArnsFS & FAT32/USB
  - **`raster`** (`ArnsRasterPlayground`): Windows GDI-style 60 FPS raster effects (`BitBlt`, `PatBlt`, `StretchBlt` with `SRCCOPY`, `SRCINVERT`/XOR, `SRCAND`, `SRCPAINT`/OR, `NOTSRCCOPY`, `DSTINVERT`) — also exposed in **ArnsScript** (`bitblt`, `patblt`, `stretchblt`)
  - **ArnsTorrent (`torrent <file.torrent> [-proxy host:port [user:pass]]`)** (`kernel/src/net/torrent.rs`): pure-Rust `#![no_std]` BitTorrent client with full Bencode parser (single & multi-file, anti-path-traversal), mandatory pure-Rust **SHA-1** per-piece verification, **HTTP / HTTPS (TLS 1.3) / UDP (BEP 15)** trackers, optional **SOCKS5 proxy** (RFC 1928 + RFC 1929 auth), **16-peer concurrent TCP multiplexer** (160 KiB pipelining, **2.4+ MiB/s** verified on 709 MiB downloads), **`.part` resume checkpoints**, zero-copy chunked saving to 5 GiB ArnsFS, and a live HD Tokyo Night piece-map dashboard
  - **`browse [url]`** (`ArnsWeb`): native HD graphical HTML/HTTPS web browser with clickable links, address bar, history navigation, inline image thumbnails, and `arns://home` portal
  - **ArnsFont & ArnsFont Studio (`font`, `fonted`)** (`kernel/src/font.rs`, `kernel/src/apps/fonted.rs`): lock-free global OS bitmap font engine (instantly updates console & all HD apps), 5 built-in presets (`default`, `bold`, `cyber`, `retro`, `thin`), external **`.afnt`**, **Linux PSF1/PSF2 (`.psf`)**, and raw 8×8 font loader (`font load`), plus an interactive HD mouse/keyboard 8×8 pixel font editor with live preview & one-click `Apply to OS` / `Save .afnt`
  - **`paint [file]`** (`ArnsPaint Studio HD 2.0`): 480×270 HD studio editor with native HD mouse, 8 clickable tools (**Brush, Eraser, Flood Fill, Line, Rect, Circle, Spray, Eyedropper**), 32-color palette + Primary/Secondary swap, **Mirror X symmetry**, Fill/Outline toggle, Pixel Grid, **12-step Undo/Redo**, `.iaz` save & 24-bit `.bmp` load/export
  - **`view [-no_limit] <file>`** (`ArnsView 2.0`): fast true-color HD image viewer (**13 formats**: PNG, JPEG, **WebP**, **GIF**, **QOI**, BMP, **TGA**, **ICO**, IAZ, **PPM/PGM/PBM**) with precomputed LUT + 2×2 anti-aliased downscaling, **mouse drag-to-pan & wheel zoom**, 90° rotation (`R`), horizontal mirror (`M`), distraction-free fullscreen (`H`), floating Info card (`I`), per-folder gallery counter `[X/Y]`, and `-no_limit` / `-f` dimension bypass
  - **`getexif <file>`** (`ArnsExif`): deep metadata inspector (with zero-OOM streaming header/box parsing on multi-GB files) for **MP4 / MOV / M4V / M4A (ISO-BMFF)**, **raw H.264 (SPS/NAL)**, **AAC (ADTS)**, **JPEG** (EXIF/TIFF/GPS/JFIF), **PNG**, **WebP**, **GIF**, **QOI**, **BMP**, **ICO**, **IAZ**, **PPM/PGM/PBM**, **AVI / MPEG-1 / MPEG-PS**, **FLAC**, **QOA**, **WAV** (`LIST/INFO`), **MP3** (ID3v2/ID3v1), **AIFF**, **AU**, **AAZ1**, and **archives** (`ZIP`, `RAR4/5`, `Zstd`, `Bzip2`, `XZ`, `GZIP`, `LZ4`, `Snappy`, `TAR`, `ArnsZip`)
  - **`mandel`**: interactive HD Mandelbrot fractal explorer with **128-bit Q4.60** fast mode (`2^50×`) and **Extreme 256-bit Q8.248** mode (`E`, up to `2^230×` zoom, up to `16,384` iterations), 3 RGB palettes, and XOR crosshair cursor
  - **`seigneurie`**: **La Seigneurie (Nouvelle-France, 1665)** — full HD seigneurie management & economy simulator (Ville-Marie or Québec, animated St. Lawrence River & Royal Ship, 4 seasons, 8 structures, autonomous clickable censitaires with personal Livres tournois, dynamic supply/demand market, and `seigneurie.sav` save/load)
  - **`sand`** (`ArnsSand HD 2.0`): 12-element HD physics sandbox (Sand, Water, Stone, Wood, Fire, Steam, **Oil, Lava, Acid, Plant, Gunpowder, Ice**), clickable toolbar, gravity flip (`G`), pause, `sand.sav` save/load, and 16-bit stereo reaction SFX
  - **`breakout`** (`ArnsBreakout HD 2.0`): 5 handcrafted stages, armored 2-HP bricks, 5 falling Power-Ups (**Wide, Multi-Ball, Fireball, Extra Life, Slow**), particle explosions, ball trails, HD mouse, persistent `breakout.hi`, and pitched 16-bit SFX
  - **`raycast`** (`ArnsRay 3D HD 2.0`): textured 3D Q16.16 raycaster with distance fog, strafing, mouse look, Z-buffered 3D Gems & patrolling Sentinel Drones, playable Plasma Blaster, minimap, and 16-bit laser/explosion SFX
  - **`snake`** (`ArnsSnake HD 2.0`, 3 modes Classic/Portal/Labyrinth, Golden Apples, combos, particles, persistent `snake.hi`), **`piano`** (`ArnsSynth Studio HD 2.0`, **8-voice polyphonic chords**, mouse-clickable keys, live oscilloscope + 16-bar spectrum, 3 demo melodies, recorder/playback), **`fire`**, **`matrix`**, **`gfx`**, **`graph <expr>`**
  - **`crunch`**: arbitrary-precision RAM BigInt Fibonacci (`0..=50000`, saved to `fib.txt`), Pi spigot, primes sieve, prime factorization, Collatz
  - **`cpuid`**, **`bench`** (RDTSC CPU/RAM benchmarks), **`fps`** (global FPS overlay toggle), **`panic`**

---

## Minimum Requirements

| Component | Minimum | Recommended |
| :--- | :--- | :--- |
| **CPU** | 64-bit `x86_64` with x87 FPU & SSE2 | Multi-core `x86_64` with SSE4.1 & AVX2 (SMP + 4K H.264 SIMD) |
| **RAM** | **128 MiB** (dynamic kernel heap + framebuffer + DMA) | **512 MiB+** (or **4 GiB** for multi-GB 4K video / FTP) |
| **Firmware** | Legacy BIOS (MBR) or 64-bit UEFI (Secure Boot off) | Legacy BIOS or UEFI |
| **Display** | 32-bit VBE / GOP linear framebuffer (`800×600`) | `1280×720` or higher |
| **Input** | PS/2 keyboard & mouse (or USB with BIOS Legacy Emulation) | PS/2 KB + Mouse |
| **Storage** | *Optional* — runs fully in RAM | AHCI SATA / ATA PIO (`ARNSFS01` 64-bit 5 GiB) + USB 2.0 EHCI FAT32 |
| **Network** | *Optional* | Intel `e1000` (`8086:100e`), Realtek `RTL8125/8126` 2.5GbE (`10ec:8125`), or Realtek `RTL8168/8111` (`10ec:8168`) |
| **Audio** | *Optional* | Intel HDA or Intel AC'97 16-bit Stereo DMA + Legacy PC Speaker (`0x61` / PIT Ch. 2) |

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
| **System** | `about`, `fetch`, `cpuid`, `lspci`, `lsblk`, `lsusb`, `service`, `net`, `dhcp`, `ping`, `nslookup`, `curl`, `httpget`, `browse`, `torrent`, `httpd`, `ftpd`, `sshd`, `speedtest`, `bench`, `mem`, `uptime`, `date`, `time`, `audio`, `play`, `aaz`, `beep`, `sound`, `mute`, `clear`, `splash`, `panic`, `reboot` |
| **Shell & Math** | `help [cat]`, `echo`, `table`, `set`, `unset`, `env`, `history`, `color`, `scale <1\|1.5\|2>`, `calc`, `crunch`, `graph` |
| **Files & Scripts** | `cd`, `pwd`, `mkdir`, `ls`, `df`, `fat32`, `grep`, `cat`, `touch`, `write`, `append`, `rm`, `mkfile`, `sync`, `arnsmpeg` / `ffmpeg`, `zip`, `unzip`, `getexif`, `hex`, `edit`, `run`, `arns`, `exec` / `./<app.elf>` |
| **GFX & WM** | `wm`, `htop`, `video`, `sort`, `sheet` / `excel`, `raster`, `browse`, `paint`, `font` / `fonted`, `res`, `view`, `mandel`, `matrix`, `fire`, `gfx`, `fps` |
| **Games** | `seigneurie`, `sand`, `breakout`, `raycast`, `snake`, `piano` |

---

## Contributing a Network Driver

Want to add support for your own Ethernet NIC (e.g. VirtIO-net, Intel I219, Realtek RTL8139, Broadcom)?

1. Create `kernel/src/drivers/<your_nic>.rs` and implement the [`NetDevice`](kernel/src/drivers/mod.rs) trait (see `e1000.rs` or `rtl8168.rs` as reference):
   ```rust
   pub trait NetDevice: Send {
       fn name(&self) -> &'static str;
       fn mac_address(&self) -> [u8; 6];
       fn link_up(&self) -> bool;
       fn send_frame(&mut self, frame: &[u8]) -> bool;
       fn recv_frame(&mut self, out: &mut [u8]) -> Option<usize>;
   }
   ```
2. Export your module in `kernel/src/drivers/mod.rs`.
3. Register its `probe()` call inside `net::init()` in `kernel/src/net/mod.rs`.

Your driver immediately gets **ARP, IPv4, DHCP, DNS (`nslookup`), ICMP (`ping`), TCP, and HTTPS / TLS 1.3 (`curl`)** for free!

---

## Credits & Third-Party Notices

ArnsOS is built in 100% pure Rust (`#![no_std]`) and uses several awesome open-source crates, including:
- **`rusty_aac`** (Apache-2.0, originally from [Remade-With-Rust/remade_ffmpeg_rs](https://github.com/Remade-With-Rust/remade_ffmpeg_rs), v2.3.0): vendored and modified in `crates/rusty_aac` for `#![no_std]` + `alloc` + `libm` + `spin::Once` compatibility. See [`crates/rusty_aac/LICENSE`](crates/rusty_aac/LICENSE) and [`crates/rusty_aac/NOTICE`](crates/rusty_aac/NOTICE).
- **`rusty_h264-accel`** (BSD-2-Clause, originally from [remade-with-rust/rusty_h264](https://github.com/remade-with-rust/rusty_h264), v0.16.1): vendored and ported to `#![no_std]` in `crates/rusty_h264-accel` with bare-metal CPUID + `XGETBV` feature detection for pure-Rust SSE2 / SSE4.1 / AVX2 SIMD H.264 decoding. See [`crates/rusty_h264-accel/LICENSE.openh264`](crates/rusty_h264-accel/LICENSE.openh264).
- **`rusty_h264`** & **`rusty_flac`** (Remade With Rust), **`compcol`**, **`miniz_oxide`**, **`plmpeg`**, **`nanomp3`**, **`zune-jpeg`**, **`minipng`**, **`ai-image-webp`**, **`embedded-tls`**, **`bootloader_api`**, and **`x86_64`**.
