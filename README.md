<div align="center">

```text
    ___                    ____  _____
   /   |  _________  _____/ __ \/ ___/
  / /| | / ___/ __ \/ ___/ / / /\__ \
 / ___ |/ /  / / / (__  ) /_/ /___/ /
/_/  |_/_/  /_/ /_/____/\____//____/
```

# ArnsOS `v1.7.0`

**A freestanding 64-bit (`x86_64`) operating system written 100% in pure Rust (`#![no_std]`, 0% C).**  
Booting natively on **QEMU (BIOS & UEFI OVMF)** and **real bare-metal PCs** — from a 2010 4 GiB laptop to a 12-core UEFI desktop with discrete PCIe hardware — in a **~12 MiB** image.

[![Docs](https://img.shields.io/badge/Docs-Live%20Reference-7aa2f7?style=flat-square&logo=github)](https://independent-coder.github.io/arns_os/)
[![Status](https://img.shields.io/badge/Status-Active%20WIP-yellow?style=flat-square)](#)
[![Language](https://img.shields.io/badge/Rust-100%25%20%23!%5Bno__std%5D-orange?style=flat-square&logo=rust)](https://www.rust-lang.org/)
[![C Code](https://img.shields.io/badge/C%20Code-0%25-brightgreen?style=flat-square)](#)
[![Architecture](https://img.shields.io/badge/Arch-x86__64%20Higher--Half-blue?style=flat-square)](#)
[![Boot](https://img.shields.io/badge/Boot-BIOS%20%2B%20UEFI-blueviolet?style=flat-square)](#)
[![License](https://img.shields.io/badge/License-Apache--2.0-lightgrey?style=flat-square)](LICENSE)

[Architecture](#-architecture--workspace) • [Screenshots](#-screenshots) • [Capabilities](#-core-capabilities) • [Hardware](#-hardware-requirements) • [Build & Test](#-building-testing--running) • [Commands](#-command-reference) • [Contributing](#-contributing) • [Credits](#-credits--third-party-notices)

</div>

---

> **Work In Progress:** ArnsOS is an active, experimental bare-metal OS project under rapid development. Internal APIs, UI layouts, and hardware drivers evolve continuously — bare-metal test reports, bug reports, and pull requests are always welcome.
>
> **Transparency Note:** ArnsOS is a human-directed, AI-assisted systems programming project built over extensive design, debugging, and real hardware testing using **Google Antigravity (AGY)** powered by **Gemini 4 Neon**.

---

## At a Glance

| Metric | Value |
| :--- | :--- |
| **Language & Runtime** | **100% Pure Rust (`#![no_std]`)**, **0% C**, **Apache-2.0** |
| **Modular Workspace** | **15 first-party `#![no_std]` crates** + **5 vendored `#![no_std]` media/SIMD crates** |
| **Hardware Drivers** | **16 bare-metal drivers** (AHCI, NVMe, xHCI/HID, EHCI, e1000, RTL8125, RTL8168, HDA, AC'97, AMD Polaris GPU, RTC, PAT-WC FB) |
| **Native Ecosystem** | **42 built-in HD apps**, **100+ shell commands**, **3 Ring 3 ELF64 SDK examples**, self-hosting `x86_64` compiler & assembler |
| **Bootable Footprint** | **`dist/arns_os_uefi.img` (~12.1 MiB)** · **`dist/arns_os_bios.img` (~12.5 MiB)** · Boots from **128 MiB** to **32+ GiB RAM** |

---

## 🏗️ Architecture & Workspace

```text
┌───────────────────────────────────────────────────────────────────────────────┐
│  Ring 3 Userspace (CPL=3)   │  ELF64 Binaries  │  arns_sdk (23 Syscalls)      │
│                             │  ArnsDoom · ArnsGoldSrc · Plasma · arns_cc ELF  │
├─────────────────────────────┴──────────────────┴──────────────────────────────┤
│  Desktop, AI & 3D Apps      │  ArnsWM 3.0 · ArnsAI (LLM + Trainer) · ArnsWeb  │
│  (Zero-Copy Framebuffer)    │  ArnsVideo (HEVC/H.264/HLS) · ArnsRender · GBC  │
├─────────────────────────────┴─────────────────────────────────────────────────┤
│  Network Stack (Pure Rust)  │  ArnsTLS 1.3 · HTTP/S · FTPd · SSHd · Torrent   │
│  Virtual Filesystem (VFS)   │  ArnsFS 2.0 (64-bit Lazy) · FAT32 R/W · NTFS RO │
├───────────────────────────────────────────────────────────────────────────────┤
│  Core Kernel (Ring 0)       │  Higher-Half Paging · Dynamic Heap (128M–32G+)  │
│  x86_64 Higher-Half         │  Work-Stealing SMP · Preemptive Sched · IDT/TSS │
├───────────────────────────────────────────────────────────────────────────────┤
│  Bare-Metal Hardware (DMA)  │  AHCI · NVMe · xHCI/HID · EHCI · AMD Polaris 10 │
│  100% Pure Rust, 0% C       │  e1000 · RTL8125 (2.5GbE) · RTL8168 · HDA/AC'97 │
└───────────────────────────────────────────────────────────────────────────────┘
```

### First-Party `#![no_std]` Workspace Crates

| Crate | Responsibility |
| :--- | :--- |
| [`crates/arns_ui`](crates/arns_ui) | Shared 32-bit HD widget toolkit (`Canvas`, `Button`, `Splitter`, `ScrollBar`, layout & typography) |
| [`crates/arns_app`](crates/arns_app) | Unified `ArnsApp` lifecycle trait and application dispatch contract |
| [`crates/arns_render`](crates/arns_render) | Real-time SMP 3D raytracing & physics kernels (`ArnsBlackHole`, `ArnsGalaxy`, `ArnsPathTrace`, `ArnsMandelbulb`, `ArnsFluid`) |
| [`crates/arns_ai`](crates/arns_ai) | GGUF v2/v3 Transformer LLM inference (`AVX-512F`/`AVX2+FMA3`/`SSE2`) + on-device `CharLmTrainer` (AdamW + backprop) |
| [`crates/arns_cc`](crates/arns_cc) | Self-hosting ArnsScript → `x86_64` ELF64 AOT compiler (`compile`) + native `x86_64` assembler (`asm`) |
| [`crates/arns_sdk`](crates/arns_sdk) | Ring 3 userspace SDK (ABI v2, 23 syscalls, `ArnsAllocator` dynamic heap, framebuffer blit, audio, VFS I/O) |
| [`crates/arns_goldsrc`](crates/arns_goldsrc) | True-3D BSP v30 / WAD3 / StudioModel v10 (`IDST`) engine (PVS, RGB lightmaps, skeletal `.mdl`, WAV audio) |
| [`crates/arns_doom`](crates/arns_doom) | WAD-compatible 60 FPS Doom engine (sprites, sky, weapons, AI, `arns_ui` HUD, DMX SFX + 16-voice MUS synth) |
| [`crates/arns_gb`](crates/arns_gb) | Game Boy & Game Boy Color (DMG/CGB) emulator (SM83 CPU, CGB double-speed, 4-ch 48 kHz APU, MBC1/3/5, save states) |
| [`crates/arns_media`](crates/arns_media) | Streaming MP4/MKV/AVI/HLS container demuxers, zero-RAM sliding-window disk/HTTP-Range reader & media host bridge |
| [`crates/arns_codecs`](crates/arns_codecs) | Pure-Rust image/audio/archive codecs (PNG, QOI, IAZ1, AAZ1, QOA, BMP, TGA, PPM, ZIP/RAR/Zstd/XZ/Brotli/LZ4) |
| [`crates/arns_css`](crates/arns_css) | W3C Flexbox/Grid layout engine (`simplecss` + `taffy`) powering `ArnsWeb` |
| [`crates/arns_js`](crates/arns_js) | ES2023+ JavaScript engine wrapper (`quickrs-core`) powering `js` CLI & `ArnsWeb` inline scripts |
| [`crates/arns_tts`](crates/arns_tts) | Offline bilingual FR/EN Klatt-80 formant speech & singing synthesizer (`speak` / `say`) |
| [`crates/arns_net`](crates/arns_net) | Shared `NetDevice` trait & low-level network primitives |

---

## 📸 Screenshots

*All screenshots below were captured natively inside ArnsOS using the built-in pure-Rust screenshot engine (`F12` / `screenshot`).*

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
      <sub><b>ArnsFluid</b> — SMP Navier-Stokes Aurora (Ultra HD)</sub>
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

## 🚀 Core Capabilities

### 1. Kernel, Multi-Core SMP, Ring 3 & Self-Hosting Compiler
- **Higher-Half `x86_64` Kernel (`0xFFFFFFFF80000000`)**: custom hardware-SSE2 target ([`kernel/x86_64-arns_os.json`](kernel/x86_64-arns_os.json)), dynamic physical RAM heap scaling from **128 MiB to 32+ GiB**, 4-level paging MMIO/DMA allocator, and PII-free release builds (`strip = "debuginfo"`).
- **True Multi-Core SMP**: ACPI MADT (`APIC`) RSDP v1/v2 parser, Local APIC INIT→SIPI wakeup, 16→32→64-bit `global_asm!` AP trampoline, lock-free dynamic work-stealing `smp::parallel_for` (**3.9× speedup on 4 cores**, **12-core bare-metal UEFI verified**), live per-core load bars in `htop` and `F11` **ArnsHUD**.
- **Preemptive Multi-Threading & Services**: 60 Hz PIT round-robin scheduler (`fxsave64`/`fxrstor64`), background jobs (`<cmd> &`, `bg`, `ps`, `kill`, `spawn`), and cooperative `service` manager (`ftpd`, `httpd`, `sshd`, `autosave`).
- **Ring 3 Userspace & `arns_sdk` (ABI v2)**: Ring 0/3 GDT + TSS (`RSP0`), hardware `syscall`/`sysret` (**23 validated syscalls**), isolated `USER_ACCESSIBLE` paging with physical frame recycling, dynamic `SYS_MMAP` heap (up to 1.73 GiB), hardware fault isolation (`SIGSEGV`/`SIGBUS`/`SIGFPE`/`SIGILL` terminate cleanly without panicking the kernel), plus Ring 3 examples (`plasma.elf`, `doom.elf`, `goldsrc.elf`) and an external Ring 3 PS1 emulator port ([`starpsx_arnsos`](https://github.com/independent-coder/starpsx_arnsos), separate GPL-3.0 repo).
- **Self-Hosting Compiler & Assembler ([`crates/arns_cc`](crates/arns_cc))**: compiles ArnsScript (`let`, arrays, `if`/`else`, `while`, `for`, recursive `fn`, syscalls) directly to native `x86_64` Ring 3 ELF64 binaries (`compile <prog.as> [out.elf]`), alongside a native `x86_64` assembler (`asm <prog.asm> [out.elf]`).

### 2. Hardware Compute & Bare-Metal GPU Acceleration
- **CPU SIMD & Crypto Compute**: runtime `CR4.OSXSAVE` / `XCR0` activation on BSP and all APs enabling **SHA-NI hardware SHA-256**, **AVX2 + FMA3**, and bare-metal **AVX-512F**.
  - **`ArnsMiner` (`miner`)**: hardware **SHA-NI** (`_mm_sha256rnds2_epu32`, `_mm_sha256msg1/2`) and **AVX2 8-way** parallel SHA-256d across all SMP cores with live Stratum v1 pool support and Satoshi Genesis #0 verification (`[SHA-NI HW]` / `[AVX2 8-WAY]` / `[SCALAR]` HUD badge).
  - **Compute Benchmarks (`crunch`)**: `crunch gflops` (SMP × AVX2+FMA3 peak FP32 throughput), `crunch sha256` (SMP hardware SHA-256d + Genesis #0 self-check), `crunch matmul [N]` (SMP × AVX2+FMA3 dense SGEMM), plus arbitrary-precision `pi`, `factor`, `primes`, `fib`, `collatz`.
- **Bare-Metal AMD Polaris 10 / RX 570 Driver ([`amdgpu.rs`](kernel/src/drivers/amdgpu.rs), `gpu`)**:
  - **Zero-firmware Phase 1 (safe at boot)**: PCIe probe (`vendor 0x1002`), Polaris 10 (`1002:67DF`) / Polaris 11 / Polaris 12 / Vega / RDNA identification, 256 KiB BAR5 MMIO mapping, live `CONFIG_MEMSIZE` VRAM MiB, `GRBM_STATUS`/`SRBM_STATUS`, live SMU die temperature in °C (`ixCG_MULT_THERMAL_STATUS`), and non-destructive high-offset BAR0 PAT-WC VRAM bandwidth testing (`gpu bench`).
  - **Compute Engine Phase 2**: official `gfx_firmware_header_v1_0` parser & MEC1 microcode uploader (`gpu load <polaris10_mec.bin>`), Compute HQD 0 ring setup, PM4 Type-3 packet builder (`SET_SH_REG`, `DISPATCH_DIRECT`, `ACQUIRE_MEM`, `RELEASE_MEM`), and a built-in **GCN 4 (GFX8) Compute Shader ISA Assembler** (`gpu isa` / `gpu dispatch`).

### 3. Local AI & Speech (`ArnsAI` & `ArnsSpeak`)
- **GGUF v2/v3 LLM Inference ([`crates/arns_ai`](crates/arns_ai), `ai <model.gguf>`)**: pure-Rust Transformer engine supporting LLaMA, Qwen2/Qwen2.5, SmolLM2, TinyLlama & Mistral across **`F32`, `F16`, `Q4_0`, `Q8_0`, `Q4_K`, `Q5_K`, `Q6_K`** with 3-tier SIMD (**AVX-512F → AVX2+FMA3 → SSE2**), multi-core SMP MatMul, auto **ChatML / Llama-3 / Zephyr** templates, and persistent multi-turn KV-Cache (`SmolLM2-360M` @ **26.5 tok/s**, `Qwen2.5-1.5B` @ **6.5 tok/s** on 4 QEMU cores).
- **On-Device Neural Trainer (`ai train [file] [steps]`)**: character-level Transformer/MLP language model trained from scratch on bare metal with embeddings, Softmax/Cross-Entropy, AdamW optimizer, **AVX2+FMA3** vectorized forward/backward passes, live HD loss graph, and text generation.
- **Offline Speech Synthesis ([`crates/arns_tts`](crates/arns_tts), `speak` / `say`)**: bilingual FR/EN Klatt-80 formant speech & singing synthesizer outputting directly to 48 kHz stereo DMA.

### 4. Desktop, 3D Engines, Visualization & Games
- **HD Display Engine (`fb.rs`)**: 24/32-bit RGB/BGR framebuffer with **PAT Write-Combining + SSE2 `MOVNTDQ`**, live runtime resolution switching up to **4K (`res 720p|900p|1080p|1440p|4k`)**, global **ArnsHUD (`F11`)**, global **Super-HD Screenshots (`F12` / `Shift+F12` / `ss`)** in PNG, JPEG Q92, IAZ1, or BMP, and live bitmap font engine (`font` / `fonted`).
- **Desktop & Productivity**: **ArnsWM 3.0** (3 virtual workspaces, Hyprland auto-tiling, glass dock, `Tab` switcher, embedded AudioStudio/ShaderLab/MiniWeb), **ArnsExplorer HD** (dual-pane across ArnsFS/FAT32/NTFS with live media/EXIF preview & drag-and-drop), **ArnsDirStat** (`df` / `dirstat` 3-pane squarified treemap), **ArnsView 3.0** (13-format photo studio, 4-col gallery, live color/filter studio, RGB histogram, EXIF), **ArnsEdit 2.0**, **ArnsHex**, **ArnsSheet**, **ArnsPaint 2.0**, **ArnsDither 2.0**, **ArnsHasher**.
- **3D Raytracers & Physics ([`crates/arns_render`](crates/arns_render))**: **ArnsBlackHole** (Schwarzschild geodesic raytracer, up to 4K UHD), **ArnsGalaxy 3D** (volumetric spiral galaxy & quasar jets), **ArnsPathTrace** (progressive Monte Carlo + volumetric godrays + À-Trous denoiser + 6 scenes), **ArnsMandelbulb** (3D SDF fractal), **ArnsFluid** (Navier-Stokes up to 1080p grid), **ArnsMandelbrot** (128/256-bit fixed-point), **ArnsSortViz**.
- **Game Engines & Emulators**:
  - **ArnsGoldSrc (`hl` / `goldsrc`, [`crates/arns_goldsrc`](crates/arns_goldsrc))**: True-3D BSP v30 / WAD3 / StudioModel v10 (`IDST`) engine running at **60 FPS on 1920×1080** across 6 SMP cores (PVS culling, 24-bit bilinear RGB lightmaps, animated doors/buttons/platforms/glass, `info_landmark` level transitions, animated `.mdl` characters & 3D weapon viewmodels, polyphonic 48 kHz WAV audio, `arns_ui` HEV HUD).
  - **ArnsDoom (`exec doom.elf`, [`crates/arns_doom`](crates/arns_doom))**: 60 FPS Ring 3 WAD-compatible Doom engine with animated sprites, scrolling sky, weapons 1–4, monster AI, barrels, doors/lifts/exits, `arns_ui` HUD, and authentic WAD DMX SFX + 16-voice MUS music synth.
  - **ArnsGB Studio (`gb`, [`crates/arns_gb`](crates/arns_gb))**: Game Boy & Game Boy Color (DMG/CGB) emulator with 15-bit palettes, CGB double-speed, 4-channel 48 kHz APU, MBC1/3/5 & save states.
  - **Classic Native Games**: `seigneurie` (*Nouvelle-France 1665*), `sand`, `raycast`, `breakout`, `snake`, `piano`, `bytebeat`.

### 5. Multimedia, Codecs & Audio
- **ArnsVideo (`video`)**: **H.265/HEVC** (8/10/12-bit via vendored `rusty_h265` + SIMD), **4K / 1080p30 H.264/AVC** (`rusty_h264` + SIMD), **Zero-RAM Disk & HTTP-Range Streaming MP4/MKV/WebM**, and **ArnsHLS** (live 1080p MPEG-TS & fMP4/CMAF LL-HLS streaming) with synchronized **AAC / AC-3 / E-AC-3 / MP3 / PCM** stereo audio.
- **ArnsPlayer HD 2.0 (`play`)**: FLAC, MP3, AAC, WAV, QOA, AIFF, AU & AAZ1 playback with 4 visualizers, ID3/Vorbis tags, seek/volume sliders, and background minimize (`B`).
- **ArnsMPEG (`arnsmpeg` / `ffmpeg`)**: universal `#![no_std]` transcoder & archiver — 13 image formats, 8 audio formats, H.264 video encoding, and 12 archive formats (ZIP, RAR4/RAR5, Zstd, XZ/LZMA, Bzip2, Brotli, LZ4, Snappy, GZIP, TAR, ArnsZip).
- **Audio Hardware**: **Intel HD Audio (HDA)** + **Intel AC'97** 16-bit 48 kHz stereo DMA + legacy PC speaker.

### 6. Storage, USB, Networking & Shell
- **Filesystems & Block Drivers**: **5 GiB 64-bit Lazy ArnsFS 2.0** (0 MiB RAM at boot, zero-copy multi-GB transfers, persistent timestamps), **FAT32 R/W** (`/fat`, `/usb`, LFN), **NTFS Read-Only** (`/ntfs`, fragmented `$MFT`, `$ATTRIBUTE_LIST`, gated `-allow-write-access`), **AHCI SATA** (448 KiB Multi-PRDT DMA), **PCIe NVMe** (RO default), **USB 3.x xHCI + Hub + Boot Protocol USB Keyboard/Mouse**, and **USB 2.0 EHCI Mass Storage**.
- **100% Custom Networking Stack**: Intel **e1000**, Realtek **RTL8125/8126 2.5GbE/5GbE**, Realtek **RTL8168/8111**; Ethernet II, ARP, IPv4, ICMP, DHCP, UDP/DNS + cache, TCP, **hand-rolled RFC 8446 ArnsTLS 1.3** (X25519 + `AES-128-GCM`/`AES-256-GCM`/`ChaCha20-Poly1305`), HTTP/1.1 Keep-Alive, **HTTP (`httpd`) / FTP (`ftpd`) / SSH-2 (`sshd`)** servers, **ArnsWeb 2.0** (Flexbox/Grid CSS + ES2023 JS + images), and **ArnsTorrent** (16-peer mux, 2.4+ MiB/s, SHA-1 verified, SOCKS5).
- **Shell & Scripting**: unified `LineEditor` (clipboard `Ctrl+C/X/V`, 64-step Undo/Redo, Tab autocomplete), live keyboard locales (`keymap us|ca|fr`), persistent timezones (`tz`), UNIX pipelines & redirections (`|`, `;`, `&&`, `>`, `>>`, `grep`, `head`, `tail`, `wc`, `tee`), **ArnsJS (`js`)**, and **ArnsScript 3.0** (`run`, `arns` REPL — see [docs/ARNSSCRIPT.md](docs/ARNSSCRIPT.md)).

---

## 💻 Hardware Requirements

| Component | Minimum | Recommended |
| :--- | :--- | :--- |
| **CPU** | Any 64-bit `x86_64` with x87 FPU & SSE2 (2003+) | Multi-core `x86_64` with AVX2+FMA3, SHA-NI, or AVX-512F |
| **RAM** | **128 MiB** (dynamic physical heap) | **512 MiB+** (**4 GiB+** for 4K video / ArnsAI LLMs / BitTorrent) |
| **Firmware** | Legacy BIOS (MBR) or 64-bit UEFI (Secure Boot off) | 64-bit UEFI or Legacy BIOS |
| **Display** | 32-bit VBE / GOP linear framebuffer (`800×600`) | `1920×1080` up to **4K UHD** |
| **Input** | PS/2 keyboard & mouse, or USB HID (xHCI) | USB HID Keyboard + Mouse or PS/2 |
| **Storage** | *Optional* — runs 100% in RAM | AHCI SATA (`ARNSFS01`), PCIe NVMe (RO), or USB FAT32 |
| **Network** | *Optional* | Intel `e1000`, Realtek `RTL8125/8126` (2.5GbE), or `RTL8168/8111` |
| **Audio / GPU** | *Optional* | Intel HDA or AC'97 Stereo DMA; AMD Polaris 10 (`1002:67DF`) for `gpu` compute |

*Verified on real bare-metal hardware: 6C/12T UEFI desktop (32 GiB RAM, AMD Ryzen 5 9600X, 1080p GOP) and HP Pavilion dv6 (2010, 3C/3T AMD Phenom II N870, Legacy BIOS, AHCI SATA, Realtek RTL8168, USB EHCI).*

---

## 🛠️ Building, Testing & Running

### Prerequisites
- **Rust nightly** with `rust-src` (`rustup component add rust-src`)
- **QEMU** (`qemu-system-x86_64` in `PATH`)

### Build & Run in QEMU
```bash
# Release build (full LTO + SSE2/AVX2)
cargo run --release

# Boot in 64-bit UEFI mode (OVMF + xHCI)
cargo run --release -- --uefi

# Boot in UEFI mode with USB HID Keyboard & Mouse on xHCI
cargo run --release -- --uefi --xhci-hid
```

### Flash to USB (Bare-Metal)
Every build generates ready-to-flash raw disk images in `dist/`:
- `dist/arns_os_uefi.img` — Modern 64-bit UEFI (disable Secure Boot)
- `dist/arns_os_bios.img` — Legacy BIOS / MBR (CHS-patched for strict older BIOSes)

Flash directly to a USB drive with **Rufus** (*DD Image* mode) or **balenaEtcher**, then boot from USB.

### Developer Utilities (`utils/`)
| Script | Description |
| :--- | :--- |
| [`utils/test_all.ps1`](utils/test_all.ps1) | Runs host unit tests across 10 `#![no_std]` workspace crates + headless QEMU `--selftest` kernel integration suite |
| [`utils/build_user_apps.ps1`](utils/build_user_apps.ps1) | Compiles all Ring 3 `arns_sdk` ELF64 userspace applications (`plasma.elf`, `doom.elf`, `goldsrc.elf`) |
| [`utils/upload.ps1`](utils/upload.ps1) | Recursive FTP uploader to a running ArnsOS instance (`127.0.0.1:2121`) with `-Extensions` filtering and auto-retry |
| [`utils/stats.ps1`](utils/stats.ps1) | Prints per-crate Rust file/line counts and `dist/` bootable image sizes |

---

## ⌨️ Command Reference

For interactive search (`Ctrl+K`), syntax examples, and full subsystem guides, visit the **[Live Documentation Portal](https://independent-coder.github.io/arns_os/)**.

| Category | Commands |
| :--- | :--- |
| **System & Hardware** | `about`, `fetch`, `cpuid`, `lspci`, `gpu` / `amdgpu`, `lsblk`, `lsusb`, `htop` / `top`, `ps`, `bg`, `spawn`, `kill`, `service`, `df` / `dirstat`, `mem`, `bench`, `uptime`, `date`, `time`, `tz`, `keymap`, `res`, `font`, `fonted`, `splash`, `panic`, `reboot` |
| **Compute & AI** | `ai` / `llm`, `ai info`, `ai train`, `speak` / `tts` / `say`, `crunch <gflops\|sha256\|matmul\|pi\|factor\|primes\|fib\|collatz>`, `miner` / `btc`, `hasher` / `checksum` |
| **Networking** | `net`, `dhcp`, `ping`, `nslookup`, `curl` / `httpget`, `speedtest`, `browse`, `torrent`, `httpd`, `ftpd`, `sshd` |
| **Files & Dev** | `explorer` / `fm`, `cd`, `pwd`, `ls`, `mkdir`, `rmdir [-r]`, `rm [-r]`, `mv`, `cat`, `grep`, `touch`, `mkfile`, `write`, `append`, `sync`, `fat32`, `ntfs`, `zip`, `unzip`, `getexif`, `edit`, `hex`, `sheet`, `run`, `arns`, `js`, `compile <in.as>`, `asm <in.asm>`, `exec` / `./<app.elf>` |
| **Shell & Math** | `help [cat]`, `clear`, `echo`, `table`, `set`, `unset`, `env`, `history`, `color`, `scale <1\|1.5\|2>`, `head`, `tail`, `wc`, `tee`, `\|` / `;` / `&&` / `>` / `>>`, `calc`, `graph` |
| **Media, GFX & Audio** | `wm`, `video`, `arnsmpeg` / `ffmpeg`, `view`, `screenshot` / `ss` (`F12` / `Shift+F12`), `F11` (ArnsHUD), `blackhole`, `galaxy`, `pathtrace`, `mandelbulb`, `fluid`, `mandel`, `dither`, `paint`, `sort`, `raster`, `matrix`, `fire`, `gfx`, `fps`, `audio`, `play`, `bytebeat`, `aaz`, `piano`, `beep`, `sound`, `mute` |
| **Games & Emulators** | `hl` / `goldsrc`, `exec doom.elf`, `gb` / `gameboy`, `seigneurie`, `sand`, `raycast`, `breakout`, `snake` |

---

## 🧩 Contributing

Contributions of all kinds are welcome — hardware drivers (NIC, GPU, Audio, USB HID, Wi-Fi), bare-metal test reports, optimizations, Ring 3 `arns_sdk` apps, or native HD applications.

### Example: Adding an Ethernet NIC Driver

Implement [`NetDevice`](crates/arns_net/src/lib.rs) in `kernel/src/drivers/<your_nic>.rs` (see [`e1000.rs`](kernel/src/drivers/e1000.rs), [`rtl8125.rs`](kernel/src/drivers/rtl8125.rs), or [`rtl8168.rs`](kernel/src/drivers/rtl8168.rs)), export it in [`kernel/src/drivers/mod.rs`](kernel/src/drivers/mod.rs), and register its `probe()` call in [`kernel/src/net/mod.rs`](kernel/src/net/mod.rs):

```rust
pub trait NetDevice: Send {
    fn name(&self) -> &'static str;
    fn mac_address(&self) -> [u8; 6];
    fn link_up(&self) -> bool;
    fn send_frame(&mut self, frame: &[u8]) -> bool;
    fn recv_frame(&mut self, out: &mut [u8]) -> Option<usize>;
}
```

Any driver implementing `NetDevice` automatically inherits **ARP, IPv4, DHCP, DNS, ICMP, TCP, ArnsTLS 1.3, HTTP, FTP, SSH-2, ArnsWeb, ArnsHLS, and ArnsTorrent**.

---

## 📜 Credits & Third-Party Notices

ArnsOS and all 15 first-party crates in `crates/arns_*` are licensed under the **[Apache-2.0 License](LICENSE)**. ArnsOS is built in 100% pure Rust (`#![no_std]`, 0% C) thanks to these open-source projects:

| Crate / Project | License | Role in ArnsOS |
| :--- | :--- | :--- |
| **`rusty_h265` & `rusty_h265-accel`** (v1.0.0, [Remade-With-Rust/rusty_h265](https://github.com/Remade-With-Rust/rusty_h265)) | Apache-2.0 | Vendored `#![no_std]` H.265/HEVC decoder with bare-metal CPUID/XGETBV SSE4.1 & AVX2 SIMD ([`crates/rusty_h265`](crates/rusty_h265), [`crates/rusty_h265-accel`](crates/rusty_h265-accel)) |
| **`rusty_aac`** (v2.3.0, [Remade-With-Rust/remade_ffmpeg_rs](https://github.com/Remade-With-Rust/remade_ffmpeg_rs)) | Apache-2.0 | Vendored `#![no_std]` AAC-LC / HE-AAC decoder ([`crates/rusty_aac`](crates/rusty_aac)) |
| **`oxideav_ac3`** (v0.0.13, [OxideAV/oxideav-ac3](https://github.com/OxideAV/oxideav-ac3)) | MIT | Vendored `#![no_std]` AC-3 / E-AC-3 audio decoder ([`crates/oxideav_ac3`](crates/oxideav_ac3)) |
| **`rusty_h264` & `rusty_h264-accel`** (v0.16.1, [remade-with-rust/rusty_h264](https://github.com/remade-with-rust/rusty_h264)) | BSD-2-Clause | H.264/AVC decoder with vendored `#![no_std]` SIMD acceleration ([`crates/rusty_h264-accel`](crates/rusty_h264-accel)) |
| **`quickrs-core`** ([eugenehp/quickjs-rs](https://github.com/eugenehp/quickjs-rs)) | MIT | Pure-Rust `#![no_std]` ES2023+ JavaScript engine for `ArnsJS` & `ArnsWeb` |
| **`taffy`** (v0.7) & **`simplecss`** (v0.2) | MIT | W3C CSS Flexbox/Grid layout engine & stylesheet parser in `arns_css` |
| **`x25519-dalek`** (v2) | BSD-3-Clause | X25519 ECDH key exchange for hand-rolled `ArnsTLS 1.3` |
| **RustCrypto** (`aes-gcm`, `chacha20poly1305`, `hkdf`, `hmac`, `sha2`, `aes`, `ctr`, `p256`) | MIT / Apache-2.0 | AEAD ciphers, HKDF/SHA-2 & P-256 primitives for TLS 1.3, SSH-2 & `ArnsHasher` |
| **`rusty_flac`**, **`nanomp3`**, **`plmpeg`** | Apache-2.0 / MIT | FLAC lossless audio, MP3 audio & MPEG-1 video decoders |
| **`zune-jpeg`**, **`minipng`**, **`ai-image-webp`** | MIT / Apache-2.0 / Zlib | JPEG, PNG & WebP image decoders |
| **`compcol`** & **`miniz_oxide`** | MIT / Apache-2.0 / Zlib | Deflate, Gzip, Bzip2, Zstd, XZ/LZMA, Brotli, LZ4, Snappy & RAR decompression |
| **`bootloader_api`**, **`x86_64`**, **`pic8259`**, **`pc-keyboard`**, **`font8x8`**, **`linked_list_allocator`**, **`spin`**, **`libm`**, **`embedded-io`**, **`no_std_io`**, **`rand_core`** | MIT / Apache-2.0 | BIOS/UEFI boot protocol, paging/IDT, PS/2 scancodes, 8×8 font, heap allocator, spinlocks & `no_std` math/I/O |
