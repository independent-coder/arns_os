<div align="center">

```text
    ___                    ____  _____
   /   |  _________  _____/ __ \/ ___/
  / /| | / ___/ __ \/ ___/ / / /\__ \
 / ___ |/ /  / / / (__  ) /_/ /___/ /
/_/  |_/_/  /_/ /_/____/\____//____/
```

# ArnsOS `v1.7.0`

**A freestanding 64-bit (`x86_64`) operating system written 100% in pure Rust (`#![no_std]`, 0% C)**  
Booting natively on **QEMU (BIOS & UEFI OVMF)** and **real bare-metal PCs** — from a 2010 4 GB laptop to a 12-core UEFI desktop — in a **~12 MiB** image.

[![Docs](https://img.shields.io/badge/Docs-GitHub%20Pages-7aa2f7?style=flat-square&logo=github)](https://independent-coder.github.io/arns_os/)
[![Status](https://img.shields.io/badge/Status-Heavy%20WIP-yellow?style=flat-square)](#)
[![PRs Welcome](https://img.shields.io/badge/PRs-Welcome-brightgreen?style=flat-square)](#-contributing)
[![Language](https://img.shields.io/badge/Rust-100%25%20%23!%5Bno__std%5D-orange?style=flat-square&logo=rust)](https://www.rust-lang.org/)
[![C Code](https://img.shields.io/badge/C%20Code-0%25-brightgreen?style=flat-square)](#)
[![Architecture](https://img.shields.io/badge/Arch-x86__64%20Higher--Half-blue?style=flat-square)](#)
[![Boot](https://img.shields.io/badge/Boot-BIOS%20%2B%20UEFI-blueviolet?style=flat-square)](#)
[![License](https://img.shields.io/badge/License-Apache--2.0-lightgrey?style=flat-square)](LICENSE)

[Screenshots](#-screenshots) • [Highlights](#-highlights) • [Features](#-features) • [Hardware Requirements](#-minimum--recommended-requirements) • [Build & Run](#-building--running) • [Commands](#-quick-command-reference) • [Contributing](#-contributing) • [Credits](#-credits--third-party-notices)

</div>

> **⚠️ Heavy Work In Progress (WIP):** ArnsOS is an active, experimental bare-metal OS project under rapid development. Things will break, APIs will evolve, and bare-metal hardware support is constantly expanding — **issues, hardware test reports, ideas, and pull requests are very welcome!**
>
> **🤖 Transparency Note:** ArnsOS is a human-directed, AI-assisted bare-metal OS experiment built over many hours of design, debugging, and real hardware testing using **Google Antigravity (AGY)** powered by **Gemini 4 Neon**.

---

## 📸 Screenshots

*All screenshots below were captured natively inside ArnsOS (`v1.3.0`–`v1.7.0`, December 2026) using the built-in pure-Rust screenshot engine (`F12` / `screenshot`). Visuals and UI are subject to change as development progresses.*

### Real-Time 3D, Raytracing & Physics (`arns_render`)

<table>
  <tr>
    <td align="center" width="50%">
      <img src="docs/screenshots/blackhole_gargantua_4k.jpg" alt="ArnsBlackHole Gargantua 4K" /><br />
      <sub><b>ArnsBlackHole</b> — 4K UHD General Relativity (Gargantua)</sub>
    </td>
    <td align="center" width="50%">
      <img src="docs/screenshots/blackhole_horizon_4k.jpg" alt="ArnsBlackHole Horizon 4K" /><br />
      <sub><b>ArnsBlackHole</b> — 4K UHD Horizon Grazing &amp; Photon Ring</sub>
    </td>
  </tr>
  <tr>
    <td align="center" width="50%">
      <img src="docs/screenshots/galaxy_milkyway.jpg" alt="ArnsGalaxy 3D Milky Way" /><br />
      <sub><b>ArnsGalaxy 3D</b> — Volumetric Barred Spiral Galaxy (Milky Way)</sub>
    </td>
    <td align="center" width="50%">
      <img src="docs/screenshots/galaxy_quasar.jpg" alt="ArnsGalaxy 3D Quasar AGN" /><br />
      <sub><b>ArnsGalaxy 3D</b> — Active Galactic Nucleus &amp; Relativistic Polar Jets</sub>
    </td>
  </tr>
  <tr>
    <td align="center" width="50%">
      <img src="docs/screenshots/pathtrace_cathedral_4k.jpg" alt="ArnsPathTrace Cathedral" /><br />
      <sub><b>ArnsPathTrace</b> — Sunlit Cathedral (Volumetric Godrays &amp; Glass)</sub>
    </td>
    <td align="center" width="50%">
      <img src="docs/screenshots/pathtrace_cornell_4k.jpg" alt="ArnsPathTrace Cornell" /><br />
      <sub><b>ArnsPathTrace</b> — Cornell Crystal &amp; Caustics</sub>
    </td>
  </tr>
  <tr>
    <td align="center" width="50%">
      <img src="docs/screenshots/pathtrace_emerald_4k.jpg" alt="ArnsPathTrace Emerald Sanctuary" /><br />
      <sub><b>ArnsPathTrace</b> — Emerald Sanctuary (Godrays &amp; Glowing Orb)</sub>
    </td>
    <td align="center" width="50%">
      <img src="docs/screenshots/pathtrace_mirror_4k.jpg" alt="ArnsPathTrace Infinite Mirror Gallery" /><br />
      <sub><b>ArnsPathTrace</b> — Infinite Mirror Gallery (Neon Reflections)</sub>
    </td>
  </tr>
  <tr>
    <td align="center" width="50%">
      <img src="docs/screenshots/pathtrace_pool_4k.jpg" alt="ArnsPathTrace Sunset Infinity Pool" /><br />
      <sub><b>ArnsPathTrace</b> — Sunset Infinity Pool (Golden Colonnade)</sub>
    </td>
    <td align="center" width="50%">
      <img src="docs/screenshots/fluid_aurora_4k.jpg" alt="ArnsFluid Aurora 4K" /><br />
      <sub><b>ArnsFluid</b> — SMP Navier-Stokes Aurora (640&times;360 Ultra HD)</sub>
    </td>
  </tr>
  <tr>
    <td align="center" width="50%">
      <img src="docs/screenshots/mandelbulb_magma_4k.jpg" alt="ArnsMandelbulb Magma 4K" /><br />
      <sub><b>ArnsMandelbulb</b> — 3D SDF Fractal (4K Magma)</sub>
    </td>
    <td align="center" width="50%">
      <img src="docs/screenshots/mandelbulb_neon_4k.jpg" alt="ArnsMandelbulb BioNeon 4K" /><br />
      <sub><b>ArnsMandelbulb</b> — 3D SDF Fractal (4K BioNeon)</sub>
    </td>
  </tr>
</table>

### Local AI, Shell & Native Apps

<table>
  <tr>
    <td align="center" width="50%">
      <img src="docs/screenshots/arnsai_qwen25.png" alt="ArnsAI Qwen2.5" /><br />
      <sub><b>ArnsAI</b> — Qwen2.5-1.5B Local LLM (Pure Rust GGUF)</sub>
    </td>
    <td align="center" width="50%">
      <img src="docs/screenshots/boot_banner.png" alt="ArnsOS Boot" /><br />
      <sub><b>Bare-Metal Boot &amp; Shell</b> — UEFI/BIOS &amp; Hardware Init</sub>
    </td>
  </tr>
  <tr>
    <td align="center" width="50%">
      <img src="docs/screenshots/shell_help_pci.png" alt="Shell & PCI" /><br />
      <sub><b>Shell Reference</b> — ArnsMPEG &amp; PCI Bus Enumeration</sub>
    </td>
    <td align="center" width="50%">
      <img src="docs/screenshots/matrix.png" alt="Matrix" /><br />
      <sub><b>HD Matrix Digital Rain</b> — 60 FPS Framebuffer Effect</sub>
    </td>
  </tr>
  <tr>
    <td align="center" width="50%">
      <img src="docs/screenshots/raster_chaos.jpg" alt="Raster Chaos" /><br />
      <sub><b>ArnsRasterPlayground</b> — GDI BitBlt/PatBlt 60 FPS</sub>
    </td>
    <td align="center" width="50%">
      <img src="docs/screenshots/mandelbrot_128bit.png" alt="Mandelbrot 128-bit" /><br />
      <sub><b>ArnsMandelbrot</b> — Deep 128-bit / 256-bit Fixed-Point Fractal</sub>
    </td>
  </tr>
</table>

---

## ✨ Highlights

| Subsystem | Capabilities |
| :--- | :--- |
| **Core Kernel** | Higher-Half `x86_64` (`0xFFFFFFFF80000000`), hardware SSE2 target (`x86_64-arns_os.json`) + runtime **AVX / AVX2 / FMA3 / bare-metal AVX-512F** (`CR4.OSXSAVE`/`XCR0`), **True Multi-Core SMP** (ACPI MADT + LAPIC, **3.9× speedup** on 4 cores, **12-core bare-metal verified**), preemptive multi-threading, **Ring 3 Userspace + `syscall`/`sysret` + ELF64 loader** with fault isolation |
| **Local AI (`ArnsAI`)** | **100% Pure-Rust `#![no_std]` GGUF v2/v3 LLM Inference Engine** (`ai <model.gguf>`): LLaMA / Qwen2 / Qwen2.5 / SmolLM2 / Mistral, **`Q4_0`, `Q8_0`, `Q4_K`, `Q5_K`, `Q6_K`, `F16`, `F32`**, 3-tier SIMD (**AVX-512F → AVX2+FMA3 → SSE2**) + SMP multi-core MatMul, auto **ChatML / Llama-3 / Zephyr** templates & multi-turn KV-Cache memory |
| **Graphics & UI** | Native 32-bit HD linear framebuffer with **PAT Write-Combining + SSE2 `MOVNTDQ`**, live runtime resolution switching up to **4K (`res 720p\|1080p\|1440p\|4k`)**, **`arns_ui`** & **`arns_render`** workspace crates (**ArnsBlackHole**, **ArnsGalaxy 3D**, **ArnsPathTrace**, **ArnsMandelbulb**, **ArnsFluid**), **ArnsWM 3.0** (3 virtual workspaces, Hyprland auto-tiling, floating glass dock, `Tab` switcher, live embedded `AudioStudio`/`ShaderLab`/`MiniWeb`), **ArnsDither 2.0**, **ArnsHUD (`F11`)**, **ArnsDirStat**, **ArnsExplorer HD**, **ArnsPlayer HD 2.0**, **ArnsView 3.0**, **PNG/JPEG/IAZ/BMP Screenshots (`F12`)** |
| **Storage & FS** | **5 GiB 64-bit Lazy ArnsFS 2.0** (0 MiB RAM at boot, zero-copy multi-GB transfers, persistent file timestamps), **AHCI SATA 448 KiB DMA**, **PCIe NVMe** (RO), **NTFS** (`/ntfs0..N`, `$ATTRIBUTE_LIST`, Tab autocomplete, RO + `-allow-write-access`), **FAT32 R/W** (`/fat`, `/usb`), **USB 2.0 EHCI** & **USB 3.x xHCI + Multi-Tier Hub + HID Keyboard/Mouse** |
| **Networking** | Intel **e1000**, Realtek **RTL8125/8126 2.5GbE/5GbE**, Realtek **RTL8168/8111**, auto-DHCP on boot, custom TCP/UDP/IPv4/ARP/ICMP/DHCP/DNS stack + DNS cache, **hand-rolled RFC 8446 ArnsTLS 1.3** (X25519 + `AES-128-GCM` / `AES-256-GCM` / `ChaCha20-Poly1305`) + non-blocking **HTTP/1.1 Keep-Alive** + JSON CLI extractor (`-j`), **HTTP/FTP/SSH-2 servers**, **ArnsWeb 2.0** (`simplecss` + `taffy` Flexbox/Grid + `quickrs-core` ES2023 JS + real `<img>`), **ArnsTorrent** (`2.4+ MiB/s`), **ArnsMiner** (SMP SHA-256d Stratum Bitcoin miner) |
| **Media & Codecs** | **H.265/HEVC** (`rusty_h265` + SIMD), **4K UHD / 1080p30 H.264/AVC** (`rusty_h264` + SIMD), **ArnsHLS** (live 1080p **MPEG-TS & fMP4/CMAF LL-HLS** streaming + live 48 kHz AAC audio), **Matroska (`.mkv`/`.webm`) & Zero-RAM Disk/HTTP-Range Streaming MP4**, **AAC/MP3/FLAC/QOA/WebP/PNG/JPEG/GIF/QOI**, **ArnsMPEG**, **ArnsByteBeat 2.0**, **ArnsGB** (Game Boy emulator), **Intel HDA + AC'97** 16-bit 48 kHz DMA |
| **Shell & Input** | Unified **LineEditor** (2048-char buffer, arrows, `Ctrl+←/→`, selection, OS + host clipboard `Ctrl+C/X/V`, 64-step Undo/Redo), **UNIX Pipelines & Redirections** (`\|`, `;`, `&&`, `>`, `>>`, `grep`, `head`, `tail`, `wc`, `tee`), **Keyboard Locales (`keymap us\|ca\|fr`)**, **Persistent Timezones (`tz`)**, **ArnsScript 3.0** (Maps/JSON/HTTP/try-catch/import), **ArnsHasher** (8-algo file comparator), **ArnsJS** (`js`), **ArnsEdit 2.0**, **ArnsHex**, **ArnsSheet**, **`arns_std`** Ring 3 Rust SDK |

---

## 🏗️ Architecture

```text
┌─────────────────────────────────────────────────────────────────────────────┐
│  Ring 3 Userspace (CPL=3)   │  ELF64 Binaries  │  arns_sdk (23 Syscalls)    │
├─────────────────────────────┴──────────────────┴────────────────────────────┤
│  Native HD Apps & Shell     │  ArnsWM 3.0 · ArnsVideo · ArnsGalaxy · ArnsGBC│
│  (Zero-copy Framebuffer)    │  ArnsMPEG · ArnsEdit · ArnsFont · ArnsScript  │
├─────────────────────────────┴───────────────────────────────────────────────┤
│  Network Stack (Pure Rust)  │  TLS 1.3 · HTTP/S · FTPd · SSHd · BitTorrent  │
│  Filesystems (VFS)          │  ArnsFS 2.0 (64-bit) · FAT32 · NTFS (RO)      │
├─────────────────────────────┴───────────────────────────────────────────────┤
│  Core Kernel (Ring 0)       │  Higher-Half Paging · Dynamic Heap (128M-28G+)│
│  Higher-Half x86_64         │  SMP Work-Stealing · Preemptive Sched · IDT   │
├─────────────────────────────┴───────────────────────────────────────────────┤
│  Hardware Drivers (DMA)     │  AHCI · NVMe · xHCI/HID · EHCI · e1000        │
│  100% Pure Rust, 0% C       │  RTL8125 (2.5GbE) · RTL8168 · HDA · AC'97     │
└─────────────────────────────────────────────────────────────────────────────┘
```

---

## 🚀 Features

### Kernel, CPU & Hardware
- **Higher-Half `x86_64` Bare-Metal Kernel (`0xFFFFFFFF80000000`)** compiled with custom hardware-SSE2 target ([`kernel/x86_64-arns_os.json`](kernel/x86_64-arns_os.json), `-mmx,+sse,+sse2`, no `soft-float`) + runtime `CR4.OSXSAVE` / `XCR0` **AVX/AVX2** activation on BSP & APs, and PII-free release builds (`strip = "debuginfo"` + dynamic `--remap-path-prefix`).
- **True `x86_64` Multi-Core SMP** (`kernel/src/smp.rs`): ACPI MADT (`APIC`) RSDP v1/v2 parser, Local APIC INIT→SIPI→SIPI wakeup, 16→32→64-bit `global_asm!` trampoline (`0x8000`) with per-core 64 KiB stacks, **lock-free Dynamic Work-Stealing `smp::parallel_for`** (**3.9× speedup** on 4 cores = 97.5% efficiency in `bench`), live per-core CPU% (`C0..C11` in `htop`), verified on **12-core bare-metal UEFI hardware**.
- **True `x86_64` Ring 3 Userspace, ELF64 Loader & SDK (ABI v2)** (`kernel/src/user.rs`, [`crates/arns_sdk`](crates/arns_sdk)): Ring 0/3 GDT + TSS (`RSP0`), hardware `syscall`/`sysret` (`EFER.SCE`, `STAR`, `LSTAR`, `FMASK`) with full register preservation, isolated `USER_ACCESSIBLE` paging with physical frame recycling, **23 validated syscalls** including dynamic `SYS_MMAP` heap (up to 1.73 GiB with best-fit coalescing `ArnsAllocator`), direct RGB32 `SYS_FB_BLIT` with `F11` **ArnsHUD** compositing, 48 kHz stereo AC'97 audio (`SYS_AUDIO_START`/`SYS_AUDIO_PUSH`), streaming disk I/O (`SYS_OPEN`/`SYS_READ_AT`/`SYS_FILE_SIZE` across ArnsFS, FAT32 & NTFS), mouse state, and CLI arguments (`exec <file.elf> [args...]`). Includes hardware Ring 3 fault isolation (`SIGSEGV`/`SIGBUS`/`SIGFPE`/`SIGILL` terminate cleanly with automatic framebuffer/memory cleanup), [`examples/plasma`](crates/arns_sdk/examples/plasma), [`examples/doom`](crates/arns_sdk/examples/doom) (**ArnsDoom** — 100% pure-Rust WAD-compatible 60 FPS Ring 3 Doom engine in [`crates/arns_doom`](crates/arns_doom)), and an external Ring 3 **PlayStation 1 emulator port** ([`starpsx_arnsos`](https://github.com/independent-coder/starpsx_arnsos), separate GPL-3.0 fork of [`kaezrr/starpsx`](https://github.com/kaezrr/starpsx) — runs 3D PS1 titles at 60 FPS with 600 MiB CD-ROM streaming while keeping ArnsOS 100% Apache-2.0).
- **Self-Hosting Native Compiler & Assembler (`compile` / `asm`)** ([`crates/arns_cc`](crates/arns_cc)): 100% pure-Rust `#![no_std]` **ArnsScript → native x86_64 ELF64** AOT compiler (`compile <prog.as> [out.elf]`, supporting `let`, `if`/`else`, `while`, recursive `fn`, and Ring 3 syscalls) + **x86_64 Assembler** (`asm <prog.asm> [out.elf]`) producing standalone Ring 3 ELF64 binaries directly inside ArnsOS.
- **Automated Test Suite (`utils/test_all.ps1` & `--selftest`)** (`kernel/src/selftest.rs`): runs unit tests across 9 `#![no_std]` workspace crates plus a headless QEMU (`-display none -serial stdio`, `isa-debug-exit`) kernel integration self-test suite verifying heap allocation, Ring 3 physical frame recycling, ArnsFS, SMP `parallel_for`, Ring 3 ELF64 execution, and in-kernel `arns_cc` compilation + execution.
- **Preemptive Kernel Multi-Threading** (`kernel/src/sched.rs`): 60 Hz PIT round-robin scheduler (`naked_asm!` context switch + full `fxsave64`/`fxrstor64`), background jobs (`<cmd> &`, `bg`, `ps`, `kill`, `spawn`), plus a cooperative **Service Manager** (`service list|start|stop|restart`) auto-starting `ftpd` (:21) and `autosave`.
- **Dynamic Physical RAM Heap** (`kernel/src/allocator.rs`, `kernel/src/memory.rs`): zero static `.bss` heap bloat — boots on **128 MiB** machines and scales dynamically to **28+ GiB** on modern desktops, with 4-level paging MMIO mapping & physical DMA frame allocation.
- **Native HD Framebuffer & Live Resolution Switching** (`kernel/src/drivers/fb.rs`): 24/32-bit RGB/BGR linear framebuffer with **PAT Write-Combining (WC)**, RAM double-buffering, automatic UEFI GOP / BIOS VBE resolution detection, and **live runtime resolution switching** (`res 720p|900p|1080p|1440p|4k|<W>x<H>`) via Bochs/QEMU VBE (64 MiB VRAM).
- **16-bit 48 kHz Stereo Audio** (`hda.rs`, `ac97.rs`, `sound.rs`): **Intel HD Audio (HDA)** + **Intel AC'97 DMA** + Legacy PC Speaker, click-free DMA ring zeroing & fade ramps, 8-voice polyphonic synth, Cmaj9 boot chime, and playback for **WAV, MP3, FLAC, AAC/M4A, QOA, AIFF, AU, AAZ1**.
- **Storage & USB Drivers**:
  - **AHCI SATA** (`ahci.rs`): 448 KiB Multi-PRDT scatter-gather DMA bursts (896 sectors/command).
  - **PCIe NVMe** (`nvme.rs`): native 512B & 4KiB LBA support with **hardware Read-Only protection by default** (`-allow-write-access` toggle).
  - **USB 3.x xHCI + Native USB HID** (`xhci.rs`): `USBLEGSUP` handoff, 32/64B contexts, Scratchpad Buffer Array, USB Hub (`class 0x09`) downstream enumeration, and **Boot Protocol USB Keyboard (with software typematic repeat) & Mouse**.
  - **USB 2.0 EHCI Mass Storage** (`usb.rs`): BOT + SCSI 4 KiB bursts, hot-rescan (`lsusb rescan`), bare-metal flash drive verified.
- **Psychedelic Animated Kernel Panic BSOD** with glitch/plasma visuals, 5-note synth alarm, full CPU register dump (`RIP`, `RSP`, `RBP`, `CR0–CR4`, `RFLAGS`, `CS`/`SS`), SMP/SIMD/IRQ/Audio/FS stats, `RBP` stack backtrace, live stack hex dump, and `R` to reboot.

### Networking & Protocols (100% Custom Pure-Rust Stack)
- **Drivers**: Intel **e1000** (`8086:100e`), Realtek **RTL8125/8126 2.5GbE/5GbE** (`10ec:8125`), Realtek **RTL8168/8111** (`10ec:8168`).
- **Protocols**: Ethernet II, ARP, IPv4, ICMP (`ping`), UDP/DNS (`nslookup`), **DHCP** (`dhcp`), TCP, **TLS 1.3 (`AES-128-GCM-SHA256`)** (`curl`, `speedtest`).
- **Built-in Servers**: **HTTP Web Server** (`httpd` `:8080`), **RFC 959 FTP Server** (`ftpd` `:2121`, PASV/EPSV, zero-copy multi-GB uploads), and **Pure-Rust SSH-2 Server** (`sshd` `:2222`, `ecdh-sha2-nistp256` + `ecdsa-sha2-nistp256` + `aes128-ctr` + `hmac-sha2-256`, interactive PTY & `exec`).
- **ArnsTorrent (`torrent <file.torrent>`)** (`kernel/src/net/torrent.rs`): full Bencode parser (single & multi-file, anti-path-traversal), mandatory pure-Rust **SHA-1** per-piece verification, **HTTP / HTTPS (TLS 1.3) / UDP (BEP 15)** trackers, optional **SOCKS5 proxy** (RFC 1928 + RFC 1929 auth), **16-peer concurrent TCP multiplexer** (`2.4+ MiB/s` verified), **`.part` resume checkpoints**, zero-copy ArnsFS save, and a live HD Tokyo Night piece-map dashboard.

### Filesystems, Shell & Developer Tools
- **5 GiB 64-bit Lazy ArnsFS 2.0** (`ramfs.rs`): mounts a 5 GiB disk in **< 150 ms using 0 MiB RAM**, on-demand AHCI DMA streaming, zero-copy chunked multi-GB FTP/Torrent writes, incremental prefix-skipping `sync` & `autosave`, full directory tree, glob/regex matching, and Windows host CLI `arnsfs`.
- **NTFS Read-Only (`/ntfs`)** (`ntfs.rs`): mounts GPT/MBR Windows NTFS volumes on NVMe & AHCI SATA (fragmented `$MFT`, USA fixups, `$INDEX_ROOT`/`$INDEX_ALLOCATION`, resident/non-resident `$DATA`) with `cd /ntfs`, `ls`, `cat`, `ntfs cp`, and gated `-allow-write-access` / `-read-only` toggle.
- **FAT32 Read/Write (`/fat`, `/usb`)** (`fat32.rs`): MBR/GPT + Long File Names (LFN), contiguous multi-sector bursts, FAT caching, and full VFS integration.
- **ArnsMPEG (`arnsmpeg` / `ffmpeg`)**: universal `#![no_std]` media transcoder & archive suite:
  - *Images (13 decode → 10 encode)*: **PNG, WebP Lossless (`VP8L`), GIF89a, ICO, JPEG, QOI, IAZ1, BMP, TGA, PPM** + transforms (`-s`, `-rot`, `-flip`, `-gray`, `-inv`).
  - *Audio (8 decode → 6 encode)*: **FLAC, QOA, AAZ1, WAV, AIFF, AU** + **AAC-LC/HE-AAC** decode (`rusty_aac`).
  - *Video*: **H.264/AVC encoding**, audio extraction (`-vn`), frame thumbnails (`-ss`), AVI trim/remux.
  - *Archives*: **ZIP, RAR4 & RAR5 extract, Bzip2, Zstd, XZ/LZMA, Brotli, LZ4, Snappy, GZIP, TAR, ArnsZip**.
- **ArnsScript 3.0** (`run`, `arns` REPL, `compile`): interpreted language with lists, functions, 40+ OS/file/shell builtins, native x86_64 AOT compilation, and a **60 FPS HD 2D Game API** (`bounce.as`) — see [docs/ARNSSCRIPT.md](docs/ARNSSCRIPT.md).
- **UNIX Shell Pipelines, Chaining & Redirections** (`shell.rs`): quote-aware command chaining (`;`, `&&`), multi-stage pipelines (`|`), file redirections (`>`, `>>`), and built-in pipe filters (`grep`, `head`, `tail`, `wc`, `sort`, `cat`, `tee`).
- **ArnsEdit 2.0 (`edit`)**, **ArnsHex (`hex`)**, **ArnsSheet (`sheet`)**, **ArnsExif (`getexif`)** (streaming anti-OOM metadata inspector for MP4/H.264/AAC/EXIF/PNG/WebP/FLAC/archives), and **HD Console** (`scale 1|1.5|2`, 512-line scrollback, `fetch`, `help`).

### Desktop, Multimedia & Games (All Native HD 32-bit)
- **`explorer` / `files` / `fm` (`ArnsExplorer HD`)**: dual-pane HD file manager across **ArnsFS, FAT32 & NTFS** with live Preview Bar (cached image thumbnails, text snippets, **MP3 ID3v1/ID3v2 + FLAC Vorbis/STREAMINFO + WAV/AAZ1** music metadata, binary hex), mouse drag-and-drop copy between panes, and seamless `Esc` return from `view`/`video`/`play`/`edit`/`hex`.
- **`play` (`ArnsPlayer HD 2.0`)**: studio HD audio player (**FLAC, MP3, AAC, WAV, QOA, AIFF, AU, AAZ1**) with 4 live visualizers (*Studio Hybrid* w/ peak-hold caps, *Oscilloscope*, *Mirror Pulse*, *LED VU Meter*), spinning vinyl + ID3/Vorbis/WAV metadata card, Shuffle & 3-state Repeat, draggable Seek & Volume sliders, Mute (`M`), and **Background Minimize (`B`)** (type `play` in shell to resume the UI).
- **`wm` (`ArnsWM 2.0`)**: native HD desktop with 6 resizable/minimizable/maximizable windows, bottom Dock, and live status bar.
- **`video` (`ArnsVideo`)**: **H.265/HEVC (8/10/12-bit Main/Main10/RExt via `rusty_h265` + `#![no_std]` SSE4.1/AVX2 SIMD)** & **1080p30 / 4K UHD H.264/AVC (`rusty_h264` + SIMD)** player inside MP4/MOV/M4V/H.265/AVI/MPG with **Zero-RAM Disk-Streaming MP4** (>32 MiB movies stream directly from AHCI via a 2 MiB sliding window — 1 GiB 1080p HEVC opens in <1s with 0 dropped frames), SMP-parallel bilinear 2×2 YUV→`u32` blit, synchronized **AAC / MP3 / PCM** stereo audio, mouse seek, fullscreen (`F`), and live info overlay (`I`).
- **`font` / `fonted` (`ArnsFont Studio`)**: lock-free global OS bitmap font engine, 5 presets (`default`, `bold`, `cyber`, `retro`, `thin`), `.afnt` + Linux **PSF1/PSF2** loader, and interactive HD mouse/keyboard 8×8 pixel font editor.
- **`view` (`ArnsView 3.0`)**: full HD photo studio & gallery — clickable Tokyo Night toolbar, 4-column lazy thumbnail grid (`view` / `G`), zoom-to-cursor + minimap, live SMP color & filter studio (Brightness, Contrast, Saturation, 7 filters, `Save BMP`), live 64-bin RGB Histogram + JPEG EXIF, auto-slideshow, NTFS/FAT32/ArnsFS/HTTP support, and modal `Load Anyway` pop-up for oversized images.
- **`df` / `dirstat` / `windirstat` (`ArnsDirStat`)**: 3-pane WinDirStat-style HD disk analyzer (Directory Tree, Extension Legend filter, 3D Squarified Cushion Treemap) with draggable `arns_ui::Splitter` panes across ArnsFS, NTFS & FAT32 (`df -t` for text summary).
- **`F11` (`ArnsHUD`)**: live tear-free MangoHud-style performance overlay composited directly in `fb::present()` (FPS/ms, 48-sample sparkline, per-core SMP load bars up to 32 cores, heap/RAM GiB, local clock) while keeping `F12` screenshots 100% clean.
- **`screenshot` / `ss` (`F12` / `Shift+F12`)**: global Super-HD screenshot capture from any app at native resolution (up to 4K) with **lossless PNG**, **JPEG Q92** (tiny 4K files, quick hotkey `Shift+F12`), **IAZ1 ArnsZip**, or **raw 24-bit BMP**, plus persistent `ss mode <png|jpg|iaz|bmp>`.
- **`ai` / `llm` (`ArnsAI`)**: bare-metal pure-Rust GGUF v2/v3 Transformer LLM inference (`Q4_0`, `Q8_0`, `Q4_K`, `Q5_K`, `Q6_K`, `F16`, `F32`) with 3-tier SIMD (**AVX-512F / AVX2+FMA3 / SSE2**), multi-core SMP MatMul, auto **ChatML / Llama-3 / Zephyr** templates, and multi-turn conversation memory (`SmolLM2-360M` @ **26.5 tok/s**, `Qwen2.5-1.5B` @ **6.5 tok/s** on 4 QEMU cores).
- **`browse` (`ArnsWeb 2.0`)**: multi-tab (up to 8) native HD HTTPS TLS 1.3 browser with an experimental **`#![no_std]` CSS-Lite engine** (inline `style`, `<style>`, external `<link rel="stylesheet">`, colors/backgrounds/borders/`display: none`, auto-contrast, horizontal `<nav>` bars, multi-column inline image grids), `LineEditor` smart Omnibox (DuckDuckGo Lite search), Speed-Dial + Bookmarks bar, interactive HTML `<form>`/`<input>`, Find-in-Page (`Ctrl+F`), Dark/Light theme (`D`), View Source (`U`), and Save to ArnsFS (`S`).
- **`blackhole` / `bh` / `gargantua` (`ArnsBlackHole`)**: real General Relativity Schwarzschild geodesic raytracer (Velocity Verlet + hardware SSE2 `sqrtss`, multi-core SMP up to **4K UHD in ~2.4s**), relativistic accretion disk with Keplerian shear, Doppler beaming, gravitational redshift, photon ring, Einstein-ring lensed starfield, mouse orbit/zoom & 4 presets.
- **`mandelbulb` / `bulb` (`ArnsMandelbulb`)**: 3D Mandelbulb SDF raymarcher (algebraic 0-trig power-8 accelerator + SSE2 `sqrtss`, multi-core SMP up to **4K UHD**), soft raymarched shadows, Ambient Occlusion, Fresnel rim lighting, 4 palettes (*CyberGold*, *BioNeon*, *Magma*, *Porcelain*), adjustable power (`[`/`]`) & mouse orbit/zoom.
- **`pathtrace` / `pt` (`ArnsPathTrace`)**: progressive multi-core SMP Monte Carlo **Path Tracer** powered by [`crates/arns_render`](crates/arns_render) with **3D Volumetric Godrays** (Henyey-Greenstein), **2-pass SMP À-Trous bilateral denoiser**, area-light NEE, Snell glass refraction + Schlick Fresnel + caustics, ACES HDR & **6 scenes** (*Cathedral Godrays*, *Cornell Crystal*, *Neon Prism Hall*, *Sunset Infinity Pool*, *Emerald Sanctuary*, *Infinite Mirror Gallery*).
- **`fluid` / `smoke` (`ArnsFluid`)**: real-time SMP-parallel **Navier-Stokes** fluid simulator (semi-Lagrangian advection, vorticity confinement, Jacobi pressure projection, 4 simulation grids `320×180` / `640×360` / `1280×720` / `1920×1080` via `U`, Hermite smoothstep HDR upscale), interactive mouse plasma painting & 4 palettes (*NeonRainbow*, *CyberFire*, *OceanBiolum*, *Aurora*).
- **`htop` (`ArnsTop`)**, **`paint` (`ArnsPaint Studio HD 2.0`)**, **`sort` (`ArnsSortViz` + SMP-MergeSort)**, **`mandel` (128-bit & 256-bit Extreme)**, **`raster` (GDI BitBlt/StretchBlt)**, **`crunch` (BigInt)**.
- **`gb` (`ArnsGB Studio`)** ([`crates/arns_gb`](crates/arns_gb)): native HD pure-Rust `#![no_std]` **Game Boy & Game Boy Color (DMG/CGB)** emulator — Sharp SM83 CPU + CGB 8.38 MHz double-speed mode, 16 KiB dual-bank VRAM, 15-bit CGB color palettes (32,768 colors) + 5 Studio DMG palettes, 32 KiB banked WRAM, GDMA/HDMA, 4-channel 48 kHz stereo APU + live oscilloscope, MBC1/MBC3/MBC30/MBC5 with `.sav` SRAM & instant Save States (`F6`/`F7`).
- **Games**: **`seigneurie`** (*La Seigneurie, Nouvelle-France 1665* economy sim), **`sand`** (12-element physics sandbox), **`breakout`**, **`raycast`** (3D textured raycaster), **`snake`**, **`piano`** (8-voice polyphonic synth + oscilloscope), **`fire`**, **`matrix`**, **`graph`**.

---

## 💻 Minimum & Recommended Requirements

| Component | Minimum | Recommended |
| :--- | :--- | :--- |
| **CPU** | Any 64-bit `x86_64` with x87 FPU & SSE2 (2003+) | Multi-core `x86_64` with SSE4.1 & AVX2 (SMP + 4K H.264 SIMD) |
| **RAM** | **128 MiB** (dynamic heap + framebuffer + DMA) | **512 MiB+** (or **4 GiB+** for multi-GB 4K video / BitTorrent) |
| **Firmware** | Legacy BIOS (MBR) or 64-bit UEFI (Secure Boot off) | 64-bit UEFI or Legacy BIOS |
| **Display** | 32-bit VBE / GOP linear framebuffer (`800×600`) | `1920×1080` or higher (up to 4K) |
| **Input** | PS/2 keyboard & mouse, or USB HID (xHCI) | USB HID Keyboard + Mouse or PS/2 |
| **Storage** | *Optional* — runs 100% in RAM | AHCI SATA (`ARNSFS01` 5 GiB), PCIe NVMe (RO), or USB FAT32 |
| **Network** | *Optional* | Intel `e1000` (`8086:100e`), Realtek `RTL8125/8126` (`10ec:8125`), or `RTL8168/8111` (`10ec:8168`) |
| **Audio** | *Optional* | Intel HDA or Intel AC'97 16-bit Stereo DMA + Legacy PC Speaker |

*Verified on real bare-metal hardware: 16C/12T UEFI desktop (32 GiB RAM, Ryzen 5 9600x, 1080p GOP) and HP Pavilion dv6 (2010, AMD Phenom II N870, Legacy BIOS, AHCI SATA, Realtek RTL8168, USB EHCI).*

---

## 🛠️ Building & Running

### Prerequisites
- **Rust nightly** with `rust-src` (`rustup component add rust-src`)
- **QEMU** (`qemu-system-x86_64` in `PATH`)

### Run in QEMU
```bash
# Release build (recommended — full LTO + SSE2/AVX2)
cargo run --release

# Boot in real UEFI mode (OVMF + xHCI)
cargo run --release -- --uefi

# Boot in UEFI mode with USB HID Keyboard & Mouse on xHCI
cargo run --release -- --uefi --xhci-hid
```

### Flash to USB (Bare-Metal)
Every build generates ready-to-flash disk images in `dist/`:
- `dist/arns_os_bios.img` — Legacy BIOS / MBR (CHS-patched for strict older BIOSes)
- `dist/arns_os_uefi.img` — Modern 64-bit UEFI (disable Secure Boot)

Flash to a USB drive using **Rufus** (*DD Image* mode) or **balenaEtcher**, then boot from USB.

---

## ⌨️ Quick Command Reference

| Category | Commands |
| :--- | :--- |
| **System & Net** | `about`, `fetch`, `cpuid`, `lspci`, `lsblk`, `lsusb`, `service`, `keymap` / `locale`, `tz` / `timezone`, `net`, `dhcp`, `ping`, `nslookup`, `curl`, `browse`, `torrent`, `miner` / `btc`, `hasher` / `checksum`, `httpd`, `ftpd`, `sshd`, `speedtest`, `bench`, `mem`, `uptime`, `date`, `time`, `audio`, `play`, `bytebeat` / `bb`, `aaz`, `beep`, `mute`, `clear`, `panic`, `reboot` |
| **AI & Local LLM** | `ai <model.gguf>`, `ai info <model.gguf>`, `llm`, `speak <text>` |
| **Shell & Math** | `help [cat]`, `echo`, `table`, `set`, `unset`, `env`, `history`, `color`, `scale <1\|1.5\|2>`, `head`, `tail`, `wc`, `tee`, `\|` / `;` / `&&` / `>` / `>>`, `calc`, `crunch`, `graph`, `js` |
| **Files & Scripts** | `explorer` / `fm`, `df` / `dirstat` / `windirstat`, `cd`, `pwd`, `mkdir`, `ls`, `fat32`, `ntfs`, `grep`, `cat`, `touch`, `write`, `append`, `rm`, `mv`, `sync`, `arnsmpeg` / `ffmpeg`, `zip`, `unzip`, `getexif`, `hex`, `edit`, `run`, `arns`, `compile <in.as>`, `asm <in.asm>`, `exec` / `./<app.elf>` |
| **GFX & Desktop** | `wm`, `explorer` / `fm`, `play`, `htop`, `F11` (ArnsHUD), `video`, `blackhole` / `gargantua`, `galaxy` / `space` / `nebula`, `pathtrace` / `pt`, `mandelbulb` / `bulb`, `fluid` / `smoke`, `dither` / `ditherboy`, `sort`, `sheet`, `raster`, `paint`, `font` / `fonted`, `res`, `view`, `screenshot` / `ss` (`F12` / `Shift+F12`), `mandel`, `matrix`, `fire`, `gfx`, `fps` |
| **Games** | `gb` / `gameboy`, `seigneurie`, `sand`, `breakout`, `raycast`, `snake`, `piano` |

---

## 🧩 Contributing

Contributions of all kinds are warmly appreciated! Whether it's a new hardware driver (NIC, GPU, Audio, USB HID, Wi-Fi), bug fix, bare-metal test report, optimization, or a cool native HD app/game — feel free to open an Issue or Pull Request.

### Example: Contributing a Network Driver

Want to add support for another Ethernet NIC (e.g. VirtIO-net, Intel I219/I225, Broadcom)?

1. Create `kernel/src/drivers/<your_nic>.rs` and implement the [`NetDevice`](kernel/src/drivers/mod.rs) trait (see [`e1000.rs`](kernel/src/drivers/e1000.rs), [`rtl8125.rs`](kernel/src/drivers/rtl8125.rs), or [`rtl8168.rs`](kernel/src/drivers/rtl8168.rs)):
   ```rust
   pub trait NetDevice: Send {
       fn name(&self) -> &'static str;
       fn mac_address(&self) -> [u8; 6];
       fn link_up(&self) -> bool;
       fn send_frame(&mut self, frame: &[u8]) -> bool;
       fn recv_frame(&mut self, out: &mut [u8]) -> Option<usize>;
   }
   ```
2. Export your module in [`kernel/src/drivers/mod.rs`](kernel/src/drivers/mod.rs).
3. Register its `probe()` call in `net::init()` inside [`kernel/src/net/mod.rs`](kernel/src/net/mod.rs).

Your driver immediately gets **ARP, IPv4, DHCP, DNS, ICMP, TCP, TLS 1.3, HTTP, FTP, SSH-2, and BitTorrent** for free!

---

## 📜 Credits & Third-Party Notices

ArnsOS is licensed under the **[Apache-2.0 License](LICENSE)** and built in 100% pure Rust (`#![no_std]`) using these open-source crates:
- **`rusty_h265` & `rusty_h265-accel`** (Apache-2.0, [Remade-With-Rust/rusty_h265](https://github.com/Remade-With-Rust/rusty_h265), v1.0.0): vendored & ported to `#![no_std]` with bare-metal CPUID + `XGETBV` SSE4.1/AVX2 SIMD detection in [`crates/rusty_h265`](crates/rusty_h265) & [`crates/rusty_h265-accel`](crates/rusty_h265-accel).
- **`rusty_aac`** (Apache-2.0, [Remade-With-Rust/remade_ffmpeg_rs](https://github.com/Remade-With-Rust/remade_ffmpeg_rs), v2.3.0): vendored & ported to `#![no_std]` in [`crates/rusty_aac`](crates/rusty_aac) ([`LICENSE`](crates/rusty_aac/LICENSE), [`NOTICE`](crates/rusty_aac/NOTICE)).
- **`oxideav_ac3`** (MIT, [OxideAV/oxideav-ac3](https://github.com/OxideAV/oxideav-ac3), v0.0.13): vendored & ported to `#![no_std]` pure-Rust AC-3 / E-AC-3 (Dolby Digital / Dolby Digital Plus) audio decoder in [`crates/oxideav_ac3`](crates/oxideav_ac3) ([`LICENSE`](crates/oxideav_ac3/LICENSE)).
- **`rusty_h264-accel`** (BSD-2-Clause, [remade-with-rust/rusty_h264](https://github.com/remade-with-rust/rusty_h264), v0.16.1): vendored & ported to `#![no_std]` with bare-metal CPUID + `XGETBV` SIMD detection in [`crates/rusty_h264-accel`](crates/rusty_h264-accel) ([`LICENSE.openh264`](crates/rusty_h264-accel/LICENSE.openh264)).
- **Web & Scripting**: **`quickrs-core`** (MIT, [eugenehp/quickjs-rs](https://github.com/eugenehp/quickjs-rs)), **`taffy`** (MIT, v0.7), **`simplecss`** (MIT, v0.2).
- **Cryptography & TLS 1.3**: **`x25519-dalek`** (BSD-3-Clause, v2), **RustCrypto** (`aes-gcm`, `chacha20poly1305`, `hkdf`, `hmac`, `sha2`, `aes`, `ctr`, `p256` — MIT / Apache-2.0).
- **Core, Media & Drivers**: **`rusty_h264`** (BSD-2-Clause), **`rusty_flac`** (Apache-2.0), **`compcol`** (MIT/Apache-2.0), **`miniz_oxide`** (MIT/Zlib/Apache-2.0), **`plmpeg`** (MIT), **`nanomp3`** (MIT/Apache-2.0), **`zune-jpeg`** (MIT/Apache-2.0/Zlib), **`minipng`** (MIT), **`ai-image-webp`** (MIT/Apache-2.0), **`bootloader_api`** (MIT/Apache-2.0), and **`x86_64`** (MIT/Apache-2.0).
