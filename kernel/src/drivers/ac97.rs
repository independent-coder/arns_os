use alloc::string::{String, ToString};
use alloc::vec::Vec;
use pc_keyboard::{DecodedKey, HandleControl, KeyCode, Keyboard, ScancodeSet1, layouts};
use spin::Mutex;
use x86_64::instructions::port::Port;

use crate::{interrupts, memory, pci, println};

const BDL_ENTRIES: usize = 32;
const BUF_BYTES: usize = 4096;
const BUF_SAMPLES: usize = BUF_BYTES / 2; // 2048 i16 samples = 1024 stereo frames (~21.3ms @ 48kHz)
const SAMPLE_RATE: u32 = 48_000;

#[repr(C)]
#[derive(Clone, Copy)]
struct BdlEntry {
    addr: u32,
    len_flags: u32,
}

struct Ac97Device {
    nambar: u16,
    nabmbar: u16,
    bdl_phys: u32,
    bdl_virt: *mut BdlEntry,
    buf_phys: [u32; BDL_ENTRIES],
    buf_virt: [*mut i16; BDL_ENTRIES],
    volume_pct: u8,
}

unsafe impl Send for Ac97Device {}

enum AudioBackend {
    Ac97(Ac97Device),
    Hda(crate::hda::HdaDevice),
}

impl AudioBackend {
    fn name(&self) -> &'static str {
        match self {
            AudioBackend::Ac97(_) => "Intel AC'97",
            AudioBackend::Hda(_) => "Intel HD Audio",
        }
    }

    fn volume_pct(&self) -> u8 {
        match self {
            AudioBackend::Ac97(a) => a.volume_pct,
            AudioBackend::Hda(h) => h.volume_pct,
        }
    }

    fn apply_volume(&mut self, pct: u8) {
        match self {
            AudioBackend::Ac97(a) => a.apply_volume(pct),
            AudioBackend::Hda(h) => h.apply_volume(pct),
        }
    }

    fn reset_pcm_out(&mut self) {
        match self {
            AudioBackend::Ac97(a) => a.reset_pcm_out(),
            AudioBackend::Hda(h) => h.reset_pcm_out(),
        }
    }

    fn start_dma(&mut self) {
        match self {
            AudioBackend::Ac97(a) => unsafe { a.bm_write_u8(0x1B, 0x01) },
            AudioBackend::Hda(h) => h.start_dma(),
        }
    }

    fn stop_dma(&mut self) {
        match self {
            AudioBackend::Ac97(a) => unsafe { a.bm_write_u8(0x1B, 0x00) },
            AudioBackend::Hda(h) => h.stop_dma(),
        }
    }

    fn current_index(&self) -> usize {
        match self {
            AudioBackend::Ac97(a) => unsafe { a.bm_read_u8(0x14) as usize },
            AudioBackend::Hda(h) => h.current_index(),
        }
    }

    fn is_drain_done(&self, last_valid: usize) -> bool {
        match self {
            AudioBackend::Ac97(a) => {
                let civ = unsafe { a.bm_read_u8(0x14) as usize };
                let sr = unsafe { Port::<u16>::new(a.nabmbar + 0x16).read() };
                civ == last_valid && (sr & 0x01) != 0
            }
            AudioBackend::Hda(h) => h.current_index() == (last_valid + 1) % BDL_ENTRIES,
        }
    }

    fn buf_slice_mut(&mut self, idx: usize) -> &mut [i16] {
        match self {
            AudioBackend::Ac97(a) => unsafe {
                core::slice::from_raw_parts_mut(a.buf_virt[idx % BDL_ENTRIES], BUF_SAMPLES)
            },
            AudioBackend::Hda(h) => h.buf_slice_mut(idx),
        }
    }

    fn commit_buffer(&mut self, idx: usize) {
        let idx = idx % BDL_ENTRIES;
        match self {
            AudioBackend::Ac97(a) => unsafe {
                *a.bdl_virt.add(idx) = BdlEntry {
                    addr: a.buf_phys[idx],
                    len_flags: BUF_SAMPLES as u32,
                };
                a.bm_write_u8(0x15, idx as u8);
            },
            AudioBackend::Hda(_) => {
                core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
            }
        }
    }
}

static AC97: Mutex<Option<AudioBackend>> = Mutex::new(None);

impl Ac97Device {
    unsafe fn mixer_write(&self, reg: u16, val: u16) {
        let mut p = Port::<u16>::new(self.nambar + reg);
        unsafe { p.write(val); }
    }

    unsafe fn bm_read_u8(&self, reg: u16) -> u8 {
        unsafe { Port::<u8>::new(self.nabmbar + reg).read() }
    }

    unsafe fn bm_write_u8(&self, reg: u16, val: u8) {
        unsafe { Port::<u8>::new(self.nabmbar + reg).write(val); }
    }

    unsafe fn bm_write_u16(&self, reg: u16, val: u16) {
        unsafe { Port::<u16>::new(self.nabmbar + reg).write(val); }
    }

    unsafe fn bm_write_u32(&self, reg: u16, val: u32) {
        unsafe { Port::<u32>::new(self.nabmbar + reg).write(val); }
    }

    fn apply_volume(&mut self, pct: u8) {
        let pct = pct.min(100);
        self.volume_pct = pct;
        unsafe {
            if pct == 0 {
                // Bit 15 = Mute
                self.mixer_write(0x02, 0x8000);
                self.mixer_write(0x18, 0x8000);
            } else {
                // 0x00 = max (0 dB), 0x1F = min (-46.5 dB)
                let atten = (((100 - pct) as u16) * 31) / 100;
                let reg_val = (atten << 8) | atten;
                self.mixer_write(0x02, reg_val); // Master volume
                self.mixer_write(0x18, reg_val); // PCM Out volume
            }
        }
    }

    fn reset_pcm_out(&self) {
        unsafe {
            // Stop DMA and reset PCM Out channel (offset 0x10)
            self.bm_write_u8(0x1B, 0x02);
            for _ in 0..10_000 {
                if (self.bm_read_u8(0x1B) & 0x02) == 0 {
                    break;
                }
                core::hint::spin_loop();
            }
            // Clear status bits
            self.bm_write_u16(0x16, 0x1C);
            // Zero all 32 DMA ring buffers so no stale audio ever crackles on start/stop
            for i in 0..BDL_ENTRIES {
                core::slice::from_raw_parts_mut(self.buf_virt[i], BUF_SAMPLES).fill(0);
            }
            // Set BDL base address
            self.bm_write_u32(0x10, self.bdl_phys);
        }
    }
}

pub fn init() {
    // Prefer Intel HD Audio (bare-metal laptops/desktops & QEMU intel-hda)
    if let Some(hda_dev) = crate::hda::probe() {
        *AC97.lock() = Some(AudioBackend::Hda(hda_dev));
        return;
    }

    let devices = pci::scan();
    let Some(dev) = devices.into_iter().find(|d| {
        (d.class_code == 0x04 && d.subclass == 0x01)
            || (d.vendor_id == 0x8086 && d.device_id == 0x2415)
    }) else {
        return;
    };

    dev.enable_bus_master_and_io();
    let Some(nambar) = dev.read_bar_io(0) else {
        return;
    };
    let Some(nabmbar) = dev.read_bar_io(1) else {
        return;
    };

    let Some((bdl_phys, bdl_virt)) = memory::alloc_dma_page() else {
        return;
    };

    let mut buf_phys = [0u32; BDL_ENTRIES];
    let mut buf_virt = [core::ptr::null_mut::<i16>(); BDL_ENTRIES];
    for i in 0..BDL_ENTRIES {
        let Some((p, v)) = memory::alloc_dma_page() else {
            return;
        };
        buf_phys[i] = p as u32;
        buf_virt[i] = v as *mut i16;
    }

    let mut ac97 = Ac97Device {
        nambar,
        nabmbar,
        bdl_phys: bdl_phys as u32,
        bdl_virt: bdl_virt as *mut BdlEntry,
        buf_phys,
        buf_virt,
        volume_pct: 85,
    };

    unsafe {
        // Cold reset deassert on Global Control (0x2C)
        ac97.bm_write_u32(0x2C, 0x0000_0002);
        for _ in 0..50_000 {
            core::hint::spin_loop();
        }
        // Reset mixer
        ac97.mixer_write(0x00, 0x0000);
        // Set 48 kHz front DAC rate
        ac97.mixer_write(0x2C, SAMPLE_RATE as u16);
    }

    ac97.apply_volume(85);
    ac97.reset_pcm_out();

    *AC97.lock() = Some(AudioBackend::Ac97(ac97));
}

pub fn is_present() -> bool {
    AC97.lock().is_some()
}

pub fn backend_name() -> &'static str {
    AC97.lock().as_ref().map(|a| a.name()).unwrap_or("None")
}

static MUTED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static SAVED_VOL: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(80);

pub fn volume() -> u8 {
    AC97.lock().as_ref().map(|a| a.volume_pct()).unwrap_or(0)
}

pub fn is_muted() -> bool {
    MUTED.load(core::sync::atomic::Ordering::Relaxed)
}

pub fn set_volume(pct: u8) -> bool {
    let clamped = pct.min(100);
    if clamped > 0 {
        MUTED.store(false, core::sync::atomic::Ordering::Relaxed);
        SAVED_VOL.store(clamped, core::sync::atomic::Ordering::Relaxed);
    }
    let mut guard = AC97.lock();
    if let Some(a) = guard.as_mut() {
        a.apply_volume(clamped);
        true
    } else {
        false
    }
}

/// Toggle global master mute (saves & restores previous volume). Returns `(now_muted, current_vol)`.
pub fn toggle_mute() -> (bool, u8) {
    if is_muted() {
        let restore = SAVED_VOL.load(core::sync::atomic::Ordering::Relaxed).max(20);
        MUTED.store(false, core::sync::atomic::Ordering::Relaxed);
        set_volume(restore);
        (false, restore)
    } else {
        let cur = volume();
        if cur > 0 {
            SAVED_VOL.store(cur, core::sync::atomic::Ordering::Relaxed);
        }
        MUTED.store(true, core::sync::atomic::Ordering::Relaxed);
        let mut guard = AC97.lock();
        if let Some(a) = guard.as_mut() {
            a.apply_volume(0);
        }
        (true, 0)
    }
}

/// Step global master volume by `delta` (-100..=100), automatically unmuting if muted.
pub fn adjust_volume(delta: i8) -> u8 {
    let base = if is_muted() {
        SAVED_VOL.load(core::sync::atomic::Ordering::Relaxed)
    } else {
        volume()
    };
    let next = (base as i16 + delta as i16).clamp(0, 100) as u8;
    set_volume(next);
    if next == 0 {
        MUTED.store(true, core::sync::atomic::Ordering::Relaxed);
    }
    next
}

/// Stream 16-bit signed stereo 48 kHz PCM samples to AC'97 DMA.
/// Press Esc or Q to abort playback early.
pub fn play_stereo_48k(stereo_samples: &[i16]) {
    let mut guard = AC97.lock();
    let Some(ac97) = guard.as_mut() else {
        println!("No AC'97 16-bit audio controller detected.");
        return;
    };
    if stereo_samples.is_empty() {
        return;
    }

    ac97.reset_pcm_out();

    let mut kb = Keyboard::new(
        ScancodeSet1::new(),
        layouts::Us104Key,
        HandleControl::Ignore,
    );

    let mut offset = 0usize;
    let total = stereo_samples.len();
    let mut next_idx = 0usize;

    // Pre-fill initial ring buffers
    let prefill = BDL_ENTRIES.min((total + BUF_SAMPLES - 1) / BUF_SAMPLES).min(BDL_ENTRIES - 1);
    for _ in 0..prefill {
        let count = (total - offset).min(BUF_SAMPLES);
        let dst = ac97.buf_slice_mut(next_idx);
        dst[..count].copy_from_slice(&stereo_samples[offset..offset + count]);
        if count < BUF_SAMPLES {
            dst[count..].fill(0);
        }
        ac97.commit_buffer(next_idx);
        offset += count;
        next_idx = (next_idx + 1) % BDL_ENTRIES;
    }

    // Start DMA playback
    ac97.start_dma();
    let started = true;

    let mut aborted = false;
    while offset < total && !aborted {
        // Check keyboard for Esc/Q abort
        while let Some(sc) = interrupts::pop_scancode() {
            if let Ok(Some(ev)) = kb.add_byte(sc) {
                if let Some(key) = kb.process_keyevent(ev) {
                    if matches!(
                        key,
                        DecodedKey::RawKey(KeyCode::Escape)
                            | DecodedKey::Unicode('\x1b' | 'q' | 'Q')
                    ) {
                        aborted = true;
                        break;
                    }
                }
            }
        }
        if aborted {
            break;
        }

        let civ = ac97.current_index();
        // Keep at least 2 slots free ahead of CIV
        if (next_idx + 1) % BDL_ENTRIES == civ {
            x86_64::instructions::hlt();
            continue;
        }

        let count = (total - offset).min(BUF_SAMPLES);
        let dst = ac97.buf_slice_mut(next_idx);
        dst[..count].copy_from_slice(&stereo_samples[offset..offset + count]);
        if count < BUF_SAMPLES {
            dst[count..].fill(0);
        }
        ac97.commit_buffer(next_idx);
        offset += count;
        next_idx = (next_idx + 1) % BDL_ENTRIES;
    }

    // Wait for DMA to finish draining remaining buffers unless aborted
    if started && !aborted {
        // Zero the next buffer after last_valid so cyclic HDA plays silence while draining
        ac97.buf_slice_mut(next_idx).fill(0);
        let last_valid = (next_idx + BDL_ENTRIES - 1) % BDL_ENTRIES;
        let wait_start = interrupts::ticks();
        loop {
            while let Some(sc) = interrupts::pop_scancode() {
                if let Ok(Some(ev)) = kb.add_byte(sc) {
                    if let Some(key) = kb.process_keyevent(ev) {
                        if matches!(
                            key,
                            DecodedKey::RawKey(KeyCode::Escape)
                                | DecodedKey::Unicode('\x1b' | 'q' | 'Q')
                        ) {
                            aborted = true;
                            break;
                        }
                    }
                }
            }
            if aborted {
                break;
            }
            if ac97.is_drain_done(last_valid)
                || interrupts::ticks().wrapping_sub(wait_start) > interrupts::TIMER_HZ * 2
            {
                break;
            }
            x86_64::instructions::hlt();
        }
    }

    // Stop DMA cleanly
    ac97.stop_dma();
}

/// Parse and play a standard RIFF WAVE (.wav) file (PCM 8-bit unsigned or 16-bit signed, mono/stereo, any rate).
pub fn play_wav(data: &[u8]) -> Result<(), &'static str> {
    if !is_present() {
        return Err("No AC'97 16-bit audio device detected.");
    }
    if data.len() < 44 || &data[0..4] != b"RIFF" || &data[8..12] != b"WAVE" {
        return Err("Not a valid RIFF WAVE file.");
    }

    let mut pos = 12usize;
    let mut audio_fmt = 0u16;
    let mut channels = 0u16;
    let mut sample_rate = 0u32;
    let mut bits_per_sample = 0u16;
    let mut pcm_data: Option<&[u8]> = None;

    while pos + 8 <= data.len() {
        let id = &data[pos..pos + 4];
        let size = u32::from_le_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]]) as usize;
        pos += 8;
        let end = (pos + size).min(data.len());
        if id == b"fmt " && size >= 16 {
            audio_fmt = u16::from_le_bytes([data[pos], data[pos + 1]]);
            channels = u16::from_le_bytes([data[pos + 2], data[pos + 3]]);
            sample_rate = u32::from_le_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]]);
            bits_per_sample = u16::from_le_bytes([data[pos + 14], data[pos + 15]]);
        } else if id == b"data" {
            pcm_data = Some(&data[pos..end]);
            break;
        }
        pos = end + (size & 1);
    }

    if audio_fmt != 1 {
        return Err("Only uncompressed PCM WAV (format 1) is supported.");
    }
    if channels != 1 && channels != 2 {
        return Err("Only mono or stereo WAV files are supported.");
    }
    if bits_per_sample != 8 && bits_per_sample != 16 {
        return Err("Only 8-bit or 16-bit PCM WAV files are supported.");
    }
    if sample_rate == 0 {
        return Err("Invalid WAV sample rate.");
    }
    let raw = pcm_data.ok_or("WAV file missing 'data' chunk.")?;
    let bytes_per_frame = (channels as usize) * (bits_per_sample as usize / 8);
    let src_frames = raw.len() / bytes_per_frame.max(1);
    if src_frames == 0 {
        return Err("WAV file has 0 audio frames.");
    }

    let dur_ms = (src_frames as u64 * 1000) / (sample_rate as u64);
    println!(
        "Playing WAV: {} Hz, {}-bit {}, {}.{:01}s (Esc/Q to stop)...",
        sample_rate,
        bits_per_sample,
        if channels == 2 { "stereo" } else { "mono" },
        dur_ms / 1000,
        (dur_ms % 1000) / 100
    );

    let dst_frames = ((src_frames as u64 * SAMPLE_RATE as u64) / sample_rate as u64) as usize;
    let mut out = Vec::with_capacity(dst_frames * 2);

    let read_frame = |fi: usize| -> (i16, i16) {
        let off = fi * bytes_per_frame;
        if bits_per_sample == 16 {
            let l = i16::from_le_bytes([raw[off], raw[off + 1]]);
            let r = if channels == 2 {
                i16::from_le_bytes([raw[off + 2], raw[off + 3]])
            } else {
                l
            };
            (l, r)
        } else {
            let l = ((raw[off] as i16) - 128) << 8;
            let r = if channels == 2 {
                ((raw[off + 1] as i16) - 128) << 8
            } else {
                l
            };
            (l, r)
        }
    };

    for di in 0..dst_frames {
        let si = ((di as u64 * sample_rate as u64) / SAMPLE_RATE as u64) as usize;
        let (l, r) = read_frame(si.min(src_frames - 1));
        out.push(l);
        out.push(r);
    }

    play_stereo_48k(&out);
    Ok(())
}

/// Stream-decode and play an MP3 file directly into the AC'97 16-bit 48 kHz stereo DMA ring.
/// Uses almost zero extra RAM (decodes frame-by-frame on the fly!). Press Esc or Q to stop.
pub fn play_mp3(data: &[u8]) -> Result<(), &'static str> {
    let mut guard = AC97.lock();
    let Some(ac97) = guard.as_mut() else {
        return Err("No AC'97 16-bit audio device detected.");
    };

    let mut decoder = nanomp3::Decoder::new();
    let mut pcm_f32 = [0.0f32; nanomp3::MAX_SAMPLES_PER_FRAME];
    let mut pos = 0usize;
    ac97.reset_pcm_out();

    let mut kb = Keyboard::new(
        ScancodeSet1::new(),
        layouts::Us104Key,
        HandleControl::Ignore,
    );

    let mut next_idx = 0usize;
    let mut started = false;
    let mut aborted = false;
    let mut printed_info = false;
    let mut pending: Vec<i16> = Vec::with_capacity(BUF_SAMPLES * 2);

    while !aborted && pos < data.len() {
        // Check keyboard for Esc/Q abort
        while let Some(sc) = interrupts::pop_scancode() {
            if let Ok(Some(ev)) = kb.add_byte(sc) {
                if let Some(key) = kb.process_keyevent(ev) {
                    if matches!(
                        key,
                        DecodedKey::RawKey(KeyCode::Escape)
                            | DecodedKey::Unicode('\x1b' | 'q' | 'Q')
                    ) {
                        aborted = true;
                        break;
                    }
                }
            }
        }
        if aborted {
            break;
        }

        // Decode next MP3 audio frame (100% pure Rust no_std!)
        let (consumed, info) = decoder.decode(&data[pos..], &mut pcm_f32);
        if consumed == 0 {
            break;
        }
        pos += consumed;
        let Some(info) = info else {
            continue;
        };

        let sr = info.sample_rate;
        let ch: usize = match info.channels {
            nanomp3::Channels::Mono => 1,
            nanomp3::Channels::Stereo => 2,
        };
        let src_frames = info.samples_produced;
        if sr == 0 || src_frames == 0 {
            continue;
        }

        if !printed_info {
            println!(
                "Playing MP3: {} Hz, {} ch, {} kbps (streaming 16-bit AC'97 DMA, Esc/Q to stop)...",
                sr, ch, info.bitrate
            );
            printed_info = true;
        }

        // Resample frame to 48 kHz stereo i16 and append to `pending`
        let dst_frames = ((src_frames as u64 * SAMPLE_RATE as u64) / sr as u64) as usize;
        for di in 0..dst_frames {
            let si = (((di as u64 * sr as u64) / SAMPLE_RATE as u64) as usize).min(src_frames - 1);
            if ch == 2 {
                let l = (pcm_f32[si * 2].clamp(-1.0, 1.0) * 32767.0) as i16;
                let r = (pcm_f32[si * 2 + 1].clamp(-1.0, 1.0) * 32767.0) as i16;
                pending.push(l);
                pending.push(r);
            } else {
                let s = (pcm_f32[si].clamp(-1.0, 1.0) * 32767.0) as i16;
                pending.push(s);
                pending.push(s);
            }
        }

        // Flush full 4 KiB chunks into the AC'97 DMA ring
        while pending.len() >= BUF_SAMPLES && !aborted {
            if started {
                loop {
                    while let Some(sc) = interrupts::pop_scancode() {
                        if let Ok(Some(ev)) = kb.add_byte(sc) {
                            if let Some(key) = kb.process_keyevent(ev) {
                                if matches!(
                                    key,
                                    DecodedKey::RawKey(KeyCode::Escape)
                                        | DecodedKey::Unicode('\x1b' | 'q' | 'Q')
                                ) {
                                    aborted = true;
                                    break;
                                }
                            }
                        }
                    }
                    if aborted {
                        break;
                    }
                    let civ = ac97.current_index();
                    if (next_idx + 1) % BDL_ENTRIES != civ {
                        break;
                    }
                    x86_64::instructions::hlt();
                }
                if aborted {
                    break;
                }
            }

            let dst = ac97.buf_slice_mut(next_idx);
            dst.copy_from_slice(&pending[..BUF_SAMPLES]);
            ac97.commit_buffer(next_idx);
            pending.drain(..BUF_SAMPLES);
            next_idx = (next_idx + 1) % BDL_ENTRIES;

            // Start DMA once we have 4 buffers pre-filled (~85ms)
            if !started && next_idx >= 4 {
                ac97.start_dma();
                started = true;
            }
        }
    }

    // Stop DMA cleanly
    ac97.stop_dma();

    if !printed_info && !aborted {
        return Err("No valid MP3 audio frames found.");
    }
    Ok(())
}

// --- Non-blocking Background Audio Player (fed at 60 Hz from hlt_loop) ---

const MAX_SYNTH_VOICES: usize = 8;

#[derive(Clone, Copy)]
struct SynthVoice {
    freq: u32,
    phase: u32,
    env: i32,   // 0..=4096 smooth attack/release envelope (zero clicks!)
    held: bool,
}

impl SynthVoice {
    const EMPTY: Self = Self {
        freq: 0,
        phase: 0,
        env: 0,
        held: false,
    };
}

enum BgTrack {
    Pcm {
        samples: Vec<i16>,
        offset: usize,
    },
    Mp3 {
        data: Vec<u8>,
        pos: usize,
        decoder: nanomp3::Decoder,
        pending: Vec<i16>,
        discard_frames: u8,
        fade_in_pos: usize,
    },
    Synth {
        voices: [SynthVoice; MAX_SYNTH_VOICES],
        waveform: u8, // 0 = Piano (warm harmonics), 1 = Sine, 2 = Saw
    },
    LiveStream {
        queue: alloc::collections::VecDeque<i16>,
    },
}

struct BgPlayer {
    name: String,
    track: BgTrack,
    next_idx: usize,
    started: bool,
}

static BG_PLAYER: Mutex<Option<BgPlayer>> = Mutex::new(None);
static BG_PAUSED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static VIS_SAMPLES: Mutex<[i16; 128]> = Mutex::new([0i16; 128]);

pub fn now_playing() -> Option<String> {
    BG_PLAYER.lock().as_ref().map(|p| p.name.clone())
}

pub fn is_paused() -> bool {
    BG_PAUSED.load(core::sync::atomic::Ordering::Relaxed)
}

pub fn toggle_pause() -> bool {
    let next = !BG_PAUSED.load(core::sync::atomic::Ordering::Relaxed);
    BG_PAUSED.store(next, core::sync::atomic::Ordering::Relaxed);
    if let Some(ac97) = AC97.lock().as_mut() {
        if next {
            ac97.stop_dma();
        } else if BG_PLAYER.lock().is_some() {
            ac97.start_dma();
        }
    }
    next
}

/// Returns `(current, total)` playback progress + `is_pcm_48k` (true = stereo 48kHz samples, false = MP3 bytes).
pub fn playback_progress() -> Option<(usize, usize, bool)> {
    let guard = BG_PLAYER.lock();
    let p = guard.as_ref()?;
    match &p.track {
        BgTrack::Pcm { samples, offset } => Some((*offset, samples.len().max(1), true)),
        BgTrack::Mp3 { data, pos, .. } => Some((*pos, data.len().max(1), false)),
        BgTrack::Synth { .. } | BgTrack::LiveStream { .. } => None,
    }
}

pub fn seek_ratio(num: usize, den: usize) {
    if den == 0 {
        return;
    }
    let mut guard = BG_PLAYER.lock();
    let Some(p) = guard.as_mut() else { return; };
    match &mut p.track {
        BgTrack::Pcm { samples, offset } => {
            let target = ((samples.len() as u64 * num as u64) / den as u64) as usize;
            *offset = (target & !1).min(samples.len());
        }
        BgTrack::Mp3 { data, pos, pending, .. } => {
            let target = ((data.len() as u64 * num as u64) / den as u64) as usize;
            *pos = target.min(data.len());
            pending.clear();
        }
        BgTrack::Synth { .. } | BgTrack::LiveStream { .. } => {}
    }
}

pub fn copy_visualizer_samples(out: &mut [i16; 128]) {
    if is_paused() || BG_PLAYER.lock().is_none() {
        out.fill(0);
        return;
    }
    if let Some(v) = VIS_SAMPLES.try_lock() {
        *out = *v;
    }
}

fn tap_vis_from_stereo(buf: &[i16]) {
    if let Some(mut v) = VIS_SAMPLES.try_lock() {
        let frames = buf.len() / 2;
        if frames == 0 {
            return;
        }
        let step = (frames / 128).max(1);
        for i in 0..128 {
            let f = (i * step).min(frames - 1);
            let l = buf[f * 2] as i32;
            let r = buf[f * 2 + 1] as i32;
            v[i] = ((l + r) >> 1) as i16;
        }
    }
}

pub fn stop() {
    BG_PAUSED.store(false, core::sync::atomic::Ordering::Relaxed);
    *BG_PLAYER.lock() = None;
    if let Some(mut v) = VIS_SAMPLES.try_lock() {
        v.fill(0);
    }
    if let Some(ac97) = AC97.lock().as_mut() {
        for i in 0..BDL_ENTRIES {
            ac97.buf_slice_mut(i).fill(0);
        }
        ac97.stop_dma();
    }
}

/// Apply a short 4 ms (192-frame) fade-in & fade-out + silent tail to prevent DC click/crackle.
fn smooth_pcm_edges(samples: &mut Vec<i16>) {
    let frames = samples.len() / 2;
    let ramp = 192usize.min(frames / 2);
    for i in 0..ramp {
        let g = (i * 256) / ramp.max(1);
        samples[i * 2] = ((samples[i * 2] as i32 * g as i32) >> 8) as i16;
        samples[i * 2 + 1] = ((samples[i * 2 + 1] as i32 * g as i32) >> 8) as i16;
        let j = frames - 1 - i;
        samples[j * 2] = ((samples[j * 2] as i32 * g as i32) >> 8) as i16;
        samples[j * 2 + 1] = ((samples[j * 2 + 1] as i32 * g as i32) >> 8) as i16;
    }
    // 1 silent DMA buffer tail so hardware drains cleanly to 0 without looping noise
    samples.resize(samples.len() + BUF_SAMPLES, 0);
}

/// Start playing a WAV file in the background (returns immediately to the shell!).
pub fn start_wav_bg(name: &str, data: &[u8]) -> Result<(), &'static str> {
    start_wav_bg_opts(name, data, false)
}

/// Start playing a WAV file in the background without printing to the console (for fullscreen apps).
pub fn start_wav_bg_quiet(name: &str, data: &[u8]) -> Result<(), &'static str> {
    start_wav_bg_opts(name, data, true)
}

fn start_wav_bg_opts(name: &str, data: &[u8], quiet: bool) -> Result<(), &'static str> {
    if !is_present() {
        return Err("No AC'97 16-bit audio device detected.");
    }
    if data.len() < 44 || &data[0..4] != b"RIFF" || &data[8..12] != b"WAVE" {
        return Err("Not a valid RIFF WAVE file.");
    }

    let mut pos = 12usize;
    let mut audio_fmt = 0u16;
    let mut channels = 0u16;
    let mut sample_rate = 0u32;
    let mut bits_per_sample = 0u16;
    let mut pcm_data: Option<&[u8]> = None;

    while pos + 8 <= data.len() {
        let id = &data[pos..pos + 4];
        let size = u32::from_le_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]]) as usize;
        pos += 8;
        let end = (pos + size).min(data.len());
        if id == b"fmt " && size >= 16 {
            audio_fmt = u16::from_le_bytes([data[pos], data[pos + 1]]);
            channels = u16::from_le_bytes([data[pos + 2], data[pos + 3]]);
            sample_rate = u32::from_le_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]]);
            bits_per_sample = u16::from_le_bytes([data[pos + 14], data[pos + 15]]);
        } else if id == b"data" {
            pcm_data = Some(&data[pos..end]);
            break;
        }
        pos = end + (size & 1);
    }

    if audio_fmt != 1 {
        return Err("Only uncompressed PCM WAV (format 1) is supported.");
    }
    if channels != 1 && channels != 2 {
        return Err("Only mono or stereo WAV files are supported.");
    }
    if bits_per_sample != 8 && bits_per_sample != 16 {
        return Err("Only 8-bit or 16-bit PCM WAV files are supported.");
    }
    if sample_rate == 0 {
        return Err("Invalid WAV sample rate.");
    }
    let raw = pcm_data.ok_or("WAV file missing 'data' chunk.")?;
    let bytes_per_frame = (channels as usize) * (bits_per_sample as usize / 8);
    let src_frames = raw.len() / bytes_per_frame.max(1);
    if src_frames == 0 {
        return Err("WAV file has 0 audio frames.");
    }

    let dur_ms = (src_frames as u64 * 1000) / (sample_rate as u64);
    if !quiet {
        println!(
            "Playing WAV in background: {} ({} Hz, {}-bit {}, {}.{:01}s) — 'audio stop' to stop.",
            name,
            sample_rate,
            bits_per_sample,
            if channels == 2 { "stereo" } else { "mono" },
            dur_ms / 1000,
            (dur_ms % 1000) / 100
        );
    }

    stop();

    let dst_frames = ((src_frames as u64 * SAMPLE_RATE as u64) / sample_rate as u64) as usize;
    let mut out = Vec::with_capacity(dst_frames * 2);
    for di in 0..dst_frames {
        let si = (((di as u64 * sample_rate as u64) / SAMPLE_RATE as u64) as usize).min(src_frames - 1);
        let off = si * bytes_per_frame;
        if bits_per_sample == 16 {
            let l = i16::from_le_bytes([raw[off], raw[off + 1]]);
            let r = if channels == 2 {
                i16::from_le_bytes([raw[off + 2], raw[off + 3]])
            } else {
                l
            };
            out.push(l);
            out.push(r);
        } else {
            let l = ((raw[off] as i16) - 128) << 8;
            let r = if channels == 2 {
                ((raw[off + 1] as i16) - 128) << 8
            } else {
                l
            };
            out.push(l);
            out.push(r);
        }
    }

    smooth_pcm_edges(&mut out);

    if let Some(ac97) = AC97.lock().as_mut() {
        ac97.reset_pcm_out();
    }

    *BG_PLAYER.lock() = Some(BgPlayer {
        name: name.to_string(),
        track: BgTrack::Pcm {
            samples: out,
            offset: 0,
        },
        next_idx: 0,
        started: false,
    });
    poll();
    Ok(())
}

/// Start playing an `AAZ1` (ArnsAudioZip) file in the background!
pub fn start_aaz_bg(name: &str, data: &[u8]) -> Result<(), &'static str> {
    if !is_present() {
        return Err("No AC'97 16-bit audio device detected.");
    }
    let (sr, ch, frames, mut out) = crate::arnsaaz::decode_aaz_to_48k(data)?;
    smooth_pcm_edges(&mut out);
    let dur_ms = (frames as u64 * 1000) / (sr as u64);
    println!(
        "Playing AAZ1 in background: {} ({} Hz, {} ch, {}.{:01}s, 4-bit ADPCM) — 'audio stop' to stop.",
        name,
        sr,
        ch,
        dur_ms / 1000,
        (dur_ms % 1000) / 100
    );
    stop();
    if let Some(ac97) = AC97.lock().as_mut() {
        ac97.reset_pcm_out();
    }
    *BG_PLAYER.lock() = Some(BgPlayer {
        name: name.to_string(),
        track: BgTrack::Pcm {
            samples: out,
            offset: 0,
        },
        next_idx: 0,
        started: false,
    });
    poll();
    Ok(())
}

/// Start streaming an MP3 file in the background (returns immediately to the shell!).
pub fn start_mp3_bg(name: &str, data: Vec<u8>) -> Result<(), &'static str> {
    start_mp3_bg_opts(name, data, false)
}

/// Start streaming an MP3 file in the background without printing to the console (for fullscreen apps).
pub fn start_mp3_bg_quiet(name: &str, data: Vec<u8>) -> Result<(), &'static str> {
    start_mp3_bg_opts(name, data, true)
}

fn play_pcm48k_stereo(name: &str, samples: Vec<i16>) {
    stop();
    if let Some(ac97) = AC97.lock().as_mut() {
        ac97.reset_pcm_out();
    }
    *BG_PLAYER.lock() = Some(BgPlayer {
        name: name.to_string(),
        track: BgTrack::Pcm {
            samples,
            offset: 0,
        },
        next_idx: 0,
        started: false,
    });
    poll();
}

/// Decode and play a lossless `.flac` file in the background (`rusty_flac` pure Rust `no_std`).
pub fn start_flac_bg(name: &str, data: &[u8]) -> Result<(), &'static str> {
    if !is_present() {
        return Err("No AC'97/HDA 16-bit audio device detected.");
    }
    let (info, chans) = rusty_flac::decode(data).map_err(|_| "FLAC decode failed")?;
    let sr = info.sample_rate;
    let ch = info.channels as usize;
    let bps = info.bits_per_sample;
    if sr == 0 || ch == 0 || chans.is_empty() || chans[0].is_empty() {
        return Err("FLAC stream has 0 samples.");
    }
    let src_frames = chans[0].len();
    let dst_frames = ((src_frames as u64 * SAMPLE_RATE as u64) / sr as u64) as usize;
    let mut out = Vec::with_capacity(dst_frames * 2);
    let to_i16 = |v: i32| -> i16 {
        if bps > 16 {
            (v >> (bps - 16)).clamp(-32768, 32767) as i16
        } else if bps < 16 {
            (v << (16 - bps)).clamp(-32768, 32767) as i16
        } else {
            v.clamp(-32768, 32767) as i16
        }
    };
    for di in 0..dst_frames {
        // Linear interpolation resampling (clean hi-res 96/88.2/48/44.1 kHz -> 48 kHz!)
        let pos_fp = (di as u64 * sr as u64 * 256) / SAMPLE_RATE as u64;
        let si0 = ((pos_fp >> 8) as usize).min(src_frames - 1);
        let si1 = (si0 + 1).min(src_frames - 1);
        let frac = (pos_fp & 0xFF) as i32;
        let l0 = to_i16(chans[0][si0]) as i32;
        let l1 = to_i16(chans[0][si1]) as i32;
        let l = (l0 + (((l1 - l0) * frac) >> 8)).clamp(-32768, 32767) as i16;
        let r = if ch >= 2 && si1 < chans[1].len() {
            let r0 = to_i16(chans[1][si0]) as i32;
            let r1 = to_i16(chans[1][si1]) as i32;
            (r0 + (((r1 - r0) * frac) >> 8)).clamp(-32768, 32767) as i16
        } else {
            l
        };
        out.push(l);
        out.push(r);
    }
    let dur_ms = (src_frames as u64 * 1000) / sr as u64;
    println!(
        "Playing FLAC in background: {} ({} Hz, {}-bit {}ch, {}.{:01}s) — 'audio stop' to stop.",
        name, sr, bps, ch, dur_ms / 1000, (dur_ms % 1000) / 100
    );
    play_pcm48k_stereo(name, out);
    Ok(())
}

/// Decode and play a QOA (Quite OK Audio `.qoa`) file in the background (100% pure Rust).
pub fn start_qoa_bg(name: &str, data: &[u8]) -> Result<(), &'static str> {
    if !is_present() {
        return Err("No AC'97/HDA 16-bit audio device detected.");
    }
    if data.len() < 16 || &data[0..4] != b"qoaf" {
        return Err("Not a valid QOA file.");
    }
    const QOA_DEQUANT: [[i32; 8]; 16] = [
        [1, -1, 3, -3, 5, -5, 7, -7],
        [5, -5, 18, -18, 32, -32, 49, -49],
        [16, -16, 53, -53, 95, -95, 147, -147],
        [34, -34, 113, -113, 203, -203, 315, -315],
        [63, -63, 210, -210, 378, -378, 588, -588],
        [104, -104, 345, -345, 621, -621, 966, -966],
        [158, -158, 528, -528, 950, -950, 1477, -1477],
        [228, -228, 760, -760, 1368, -1368, 2128, -2128],
        [316, -316, 1053, -1053, 1895, -1895, 2947, -2947],
        [422, -422, 1405, -1405, 2529, -2529, 3934, -3934],
        [548, -548, 1828, -1828, 3290, -3290, 5117, -5117],
        [696, -696, 2320, -2320, 4176, -4176, 6496, -6496],
        [868, -868, 2893, -2893, 5207, -5207, 8099, -8099],
        [1064, -1064, 3548, -3548, 6386, -6386, 9933, -9933],
        [1286, -1286, 4288, -4288, 7718, -7718, 12005, -12005],
        [1536, -1536, 5120, -5120, 9216, -9216, 14336, -14336],
    ];
    let total_samples = u32::from_be_bytes([data[4], data[5], data[6], data[7]]) as usize;
    let mut pos = 8usize;
    let mut first_sr = 0u32;
    let mut first_ch = 0usize;
    let mut raw_pcm: Vec<i16> = Vec::with_capacity(total_samples.saturating_mul(2));

    while pos + 8 <= data.len() {
        let fh = u64::from_be_bytes([
            data[pos], data[pos + 1], data[pos + 2], data[pos + 3],
            data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7],
        ]);
        pos += 8;
        let ch = ((fh >> 56) & 0xFF) as usize;
        let sr = ((fh >> 32) & 0xFF_FFFF) as u32;
        let fsamples = ((fh >> 16) & 0xFFFF) as usize;
        let fsize = (fh & 0xFFFF) as usize;
        if ch == 0 || ch > 8 || sr == 0 || fsize < 8 {
            break;
        }
        if first_sr == 0 {
            first_sr = sr;
            first_ch = ch;
        }
        if pos + ch * 16 > data.len() {
            break;
        }
        let mut hist = [[0i32; 4]; 8];
        let mut weights = [[0i32; 4]; 8];
        for c in 0..ch {
            let h64 = u64::from_be_bytes([
                data[pos], data[pos + 1], data[pos + 2], data[pos + 3],
                data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7],
            ]);
            let w64 = u64::from_be_bytes([
                data[pos + 8], data[pos + 9], data[pos + 10], data[pos + 11],
                data[pos + 12], data[pos + 13], data[pos + 14], data[pos + 15],
            ]);
            pos += 16;
            for k in 0..4 {
                hist[c][k] = ((h64 >> (48 - k * 16)) as u16) as i16 as i32;
                weights[c][k] = ((w64 >> (48 - k * 16)) as u16) as i16 as i32;
            }
        }
        let base_out = raw_pcm.len();
        raw_pcm.resize(base_out + fsamples * ch, 0);
        let mut sample_idx = 0usize;
        while sample_idx < fsamples {
            let slice_len = (fsamples - sample_idx).min(20);
            for c in 0..ch {
                if pos + 8 > data.len() {
                    break;
                }
                let mut slice = u64::from_be_bytes([
                    data[pos], data[pos + 1], data[pos + 2], data[pos + 3],
                    data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7],
                ]);
                pos += 8;
                let sf_quant = ((slice >> 60) & 0xF) as usize;
                slice <<= 4;
                for si in 0..slice_len {
                    let mut pred = 0i32;
                    for k in 0..4 {
                        pred += hist[c][k] * weights[c][k];
                    }
                    pred >>= 13;
                    let q = ((slice >> 61) & 0x7) as usize;
                    slice <<= 3;
                    let deq = QOA_DEQUANT[sf_quant][q];
                    let rec = (pred + deq).clamp(-32768, 32767);
                    let delta = deq >> 4;
                    for k in 0..4 {
                        weights[c][k] += if hist[c][k] < 0 { -delta } else { delta };
                    }
                    hist[c][0] = hist[c][1];
                    hist[c][1] = hist[c][2];
                    hist[c][2] = hist[c][3];
                    hist[c][3] = rec;
                    raw_pcm[base_out + (sample_idx + si) * ch + c] = rec as i16;
                }
            }
            sample_idx += slice_len;
        }
    }

    if first_sr == 0 || first_ch == 0 || raw_pcm.is_empty() {
        return Err("QOA stream has 0 samples.");
    }
    let src_frames = raw_pcm.len() / first_ch;
    let dst_frames = ((src_frames as u64 * SAMPLE_RATE as u64) / first_sr as u64) as usize;
    let mut out = Vec::with_capacity(dst_frames * 2);
    for di in 0..dst_frames {
        let si = (((di as u64 * first_sr as u64) / SAMPLE_RATE as u64) as usize).min(src_frames - 1);
        let l = raw_pcm[si * first_ch];
        let r = if first_ch >= 2 { raw_pcm[si * first_ch + 1] } else { l };
        out.push(l);
        out.push(r);
    }
    let dur_ms = (src_frames as u64 * 1000) / first_sr as u64;
    println!(
        "Playing QOA in background: {} ({} Hz, {}ch, {}.{:01}s) — 'audio stop' to stop.",
        name, first_sr, first_ch, dur_ms / 1000, (dur_ms % 1000) / 100
    );
    play_pcm48k_stereo(name, out);
    Ok(())
}

/// Decode and play an AIFF (`.aif`/`.aiff`) big-endian PCM file in the background.
pub fn start_aiff_bg(name: &str, data: &[u8]) -> Result<(), &'static str> {
    if !is_present() {
        return Err("No AC'97/HDA 16-bit audio device detected.");
    }
    if data.len() < 12 || &data[0..4] != b"FORM" || &data[8..12] != b"AIFF" {
        return Err("Not a valid AIFF file.");
    }
    let mut pos = 12usize;
    let mut ch = 0usize;
    let mut bps = 0usize;
    let mut sr = 0u32;
    let mut ssnd: Option<&[u8]> = None;

    while pos + 8 <= data.len() {
        let id = &data[pos..pos + 4];
        let sz = u32::from_be_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]]) as usize;
        let ps = pos + 8;
        let pe = ps.saturating_add(sz).min(data.len());
        if id == b"COMM" && sz >= 18 {
            ch = u16::from_be_bytes([data[ps], data[ps + 1]]) as usize;
            bps = u16::from_be_bytes([data[ps + 6], data[ps + 7]]) as usize;
            // Parse 80-bit IEEE 754 extended float sample rate (16-bit exp + 64-bit mantissa)
            let exp = u16::from_be_bytes([data[ps + 8], data[ps + 9]]) & 0x7FFF;
            let hi = u32::from_be_bytes([data[ps + 10], data[ps + 11], data[ps + 12], data[ps + 13]]);
            if exp >= 16383 && exp <= 16383 + 31 {
                let shift = 31 - (exp - 16383);
                sr = hi >> shift;
            }
        } else if id == b"SSND" && sz >= 8 {
            let offset = u32::from_be_bytes([data[ps], data[ps + 1], data[ps + 2], data[ps + 3]]) as usize;
            let start = (ps + 8 + offset).min(pe);
            ssnd = Some(&data[start..pe]);
        }
        pos = pe + (sz & 1);
    }
    let raw = ssnd.ok_or("AIFF missing SSND chunk")?;
    if ch == 0 || sr == 0 || (bps != 8 && bps != 16 && bps != 24) {
        return Err("Unsupported AIFF format (supports 8/16/24-bit PCM)");
    }
    let bytes_ps = bps / 8;
    let frame_b = ch * bytes_ps;
    let src_frames = raw.len() / frame_b.max(1);
    let dst_frames = ((src_frames as u64 * SAMPLE_RATE as u64) / sr as u64) as usize;
    let mut out = Vec::with_capacity(dst_frames * 2);
    let rd_s = |off: usize| -> i16 {
        match bps {
            8 => (raw[off] as i8 as i16) << 8,
            16 => i16::from_be_bytes([raw[off], raw[off + 1]]),
            _ => i16::from_be_bytes([raw[off], raw[off + 1]]), // top 16 bits of 24-bit BE
        }
    };
    for di in 0..dst_frames {
        let si = (((di as u64 * sr as u64) / SAMPLE_RATE as u64) as usize).min(src_frames - 1);
        let base = si * frame_b;
        let l = rd_s(base);
        let r = if ch >= 2 { rd_s(base + bytes_ps) } else { l };
        out.push(l);
        out.push(r);
    }
    let dur_ms = (src_frames as u64 * 1000) / sr as u64;
    println!(
        "Playing AIFF in background: {} ({} Hz, {}-bit {}ch, {}.{:01}s) — 'audio stop' to stop.",
        name, sr, bps, ch, dur_ms / 1000, (dur_ms % 1000) / 100
    );
    play_pcm48k_stereo(name, out);
    Ok(())
}

/// Decode and play a Sun/NeXT `.au` (`.snd`) audio file (8/16-bit PCM & G.711 u-law).
pub fn start_au_bg(name: &str, data: &[u8]) -> Result<(), &'static str> {
    if !is_present() {
        return Err("No AC'97/HDA 16-bit audio device detected.");
    }
    if data.len() < 24 || &data[0..4] != b".snd" {
        return Err("Not a valid Sun AU (.au) file.");
    }
    let off = u32::from_be_bytes([data[4], data[5], data[6], data[7]]) as usize;
    let enc = u32::from_be_bytes([data[12], data[13], data[14], data[15]]);
    let sr = u32::from_be_bytes([data[16], data[17], data[18], data[19]]);
    let ch = u32::from_be_bytes([data[20], data[21], data[22], data[23]]) as usize;
    if off >= data.len() || sr == 0 || ch == 0 {
        return Err("Invalid AU header.");
    }
    let raw = &data[off..];
    let bytes_ps = match enc {
        1 | 2 => 1usize, // 1=u-law, 2=8-bit linear
        3 => 2usize,     // 3=16-bit linear BE
        _ => return Err("Unsupported AU encoding (supports u-law, 8-bit, 16-bit PCM)"),
    };
    let ulaw_to_i16 = |u: u8| -> i16 {
        let u = !u;
        let sign = u & 0x80;
        let exp = ((u >> 4) & 0x07) as i32;
        let mant = (u & 0x0F) as i32;
        let t = ((mant << 3) + 0x84) << exp;
        let val = t - 0x84;
        if sign != 0 { -(val as i16) } else { val as i16 }
    };
    let frame_b = ch * bytes_ps;
    let src_frames = raw.len() / frame_b.max(1);
    let dst_frames = ((src_frames as u64 * SAMPLE_RATE as u64) / sr as u64) as usize;
    let mut out = Vec::with_capacity(dst_frames * 2);
    let rd_s = |p: usize| -> i16 {
        match enc {
            1 => ulaw_to_i16(raw[p]),
            2 => (raw[p] as i8 as i16) << 8,
            _ => i16::from_be_bytes([raw[p], raw[p + 1]]),
        }
    };
    for di in 0..dst_frames {
        let si = (((di as u64 * sr as u64) / SAMPLE_RATE as u64) as usize).min(src_frames - 1);
        let base = si * frame_b;
        let l = rd_s(base);
        let r = if ch >= 2 { rd_s(base + bytes_ps) } else { l };
        out.push(l);
        out.push(r);
    }
    let dur_ms = (src_frames as u64 * 1000) / sr as u64;
    println!(
        "Playing AU in background: {} ({} Hz, {}ch, {}.{:01}s) — 'audio stop' to stop.",
        name, sr, ch, dur_ms / 1000, (dur_ms % 1000) / 100
    );
    play_pcm48k_stereo(name, out);
    Ok(())
}

fn start_mp3_bg_opts(name: &str, data: Vec<u8>, quiet: bool) -> Result<(), &'static str> {
    if !is_present() {
        return Err("No AC'97 16-bit audio device detected.");
    }
    stop();
    if let Some(ac97) = AC97.lock().as_mut() {
        ac97.reset_pcm_out();
    }
    if !quiet {
        println!(
            "Streaming MP3 in background: {} — 'audio stop' to stop.",
            name
        );
    }
    *BG_PLAYER.lock() = Some(BgPlayer {
        name: name.to_string(),
        track: BgTrack::Mp3 {
            data,
            pos: 0,
            decoder: nanomp3::Decoder::new(),
            pending: Vec::with_capacity(BUF_SAMPLES * 2),
            discard_frames: if quiet { 2 } else { 0 },
            fade_in_pos: 0,
        },
        next_idx: 0,
        started: false,
    });
    poll();
    Ok(())
}

/// Start a continuous real-time 16-bit stereo synth note (used by `piano`).
/// Start or update an 8-voice polyphonic real-time 16-bit synth stream (zero click on press/release!).
/// Start a low-latency 48 kHz stereo PCM live stream (used by emulators like ArnsGB).
pub fn start_live_stream(name: &str) {
    if !is_present() {
        return;
    }
    stop();
    if let Some(ac97) = AC97.lock().as_mut() {
        ac97.reset_pcm_out();
    }
    *BG_PLAYER.lock() = Some(BgPlayer {
        name: String::from(name),
        track: BgTrack::LiveStream {
            queue: alloc::collections::VecDeque::with_capacity(16384),
        },
        next_idx: 0,
        started: false,
    });
}

/// Push interleaved 16-bit 48 kHz stereo samples into an active live stream (low-latency 250ms cap).
pub fn push_live_pcm_48k(pcm: &[i16]) {
    push_live_pcm_48k_capped(pcm, 24_000);
}

/// Push interleaved 16-bit 48 kHz stereo samples with a custom backlog cap (e.g. HLS multi-second segments).
pub fn push_live_pcm_48k_capped(pcm: &[i16], max_backlog: usize) {
    if pcm.is_empty() || BG_PAUSED.load(core::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let mut guard = BG_PLAYER.lock();
    if let Some(BgPlayer {
        track: BgTrack::LiveStream { queue },
        ..
    }) = guard.as_mut()
    {
        if queue.len() + pcm.len() > max_backlog {
            let drop_n = (queue.len() + pcm.len()).saturating_sub(max_backlog);
            for _ in 0..drop_n.min(queue.len()) {
                queue.pop_front();
            }
        }
        queue.extend(pcm.iter().copied());
    }
}

pub fn set_synth_voices(freqs: &[u32], waveform: u8) {
    if !is_present() {
        return;
    }
    {
        let mut guard = BG_PLAYER.lock();
        if let Some(p) = guard.as_mut() {
            if let BgTrack::Synth {
                voices,
                waveform: w,
            } = &mut p.track
            {
                *w = waveform;
                // Release voices no longer in `freqs`
                for v in voices.iter_mut() {
                    if v.held && !freqs.contains(&v.freq) {
                        v.held = false;
                    }
                }
                // Hold or allocate voices for every requested frequency
                for &f in freqs.iter().take(MAX_SYNTH_VOICES) {
                    if f < 20 {
                        continue;
                    }
                    if let Some(v) = voices.iter_mut().find(|v| v.freq == f && (v.held || v.env > 0)) {
                        v.held = true;
                        continue;
                    }
                    let slot = voices
                        .iter()
                        .enumerate()
                        .min_by_key(|(_, v)| (v.held as i32, v.env))
                        .map(|(i, _)| i)
                        .unwrap_or(0);
                    voices[slot] = SynthVoice {
                        freq: f,
                        phase: 0,
                        env: 0,
                        held: true,
                    };
                }
                return;
            }
        }
    }

    if freqs.is_empty() {
        return;
    }
    stop();
    if let Some(ac97) = AC97.lock().as_mut() {
        ac97.reset_pcm_out();
    }
    let mut voices = [SynthVoice::EMPTY; MAX_SYNTH_VOICES];
    for (i, &f) in freqs.iter().take(MAX_SYNTH_VOICES).enumerate() {
        if f >= 20 {
            voices[i] = SynthVoice {
                freq: f,
                phase: 0,
                env: 0,
                held: true,
            };
        }
    }
    *BG_PLAYER.lock() = Some(BgPlayer {
        name: String::from("16-bit PolySynth"),
        track: BgTrack::Synth { voices, waveform },
        next_idx: 0,
        started: false,
    });
    poll();
}

pub fn start_synth_note(freq: u32, waveform: u8) {
    if freq < 20 {
        set_synth_voices(&[], waveform);
    } else {
        set_synth_voices(&[freq], waveform);
    }
}

/// Non-blocking 60 Hz background feeder called from `hlt_loop()`.
pub fn poll() {
    if BG_PAUSED.load(core::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let Some(mut p_guard) = BG_PLAYER.try_lock() else {
        return;
    };
    let Some(player) = p_guard.as_mut() else {
        return;
    };
    let Some(mut a_guard) = AC97.try_lock() else {
        return;
    };
    let Some(ac97) = a_guard.as_mut() else {
        return;
    };

    let mut finished = false;
    // Feed up to 8 DMA buffers per tick (~170ms headroom) without blocking UI
    for _ in 0..8 {
        if player.started {
            let civ = ac97.current_index();
            if (player.next_idx + 1) % BDL_ENTRIES == civ {
                break;
            }
        } else if player.next_idx >= 16 {
            ac97.start_dma();
            player.started = true;
            break;
        }

        match &mut player.track {
            BgTrack::Pcm { samples, offset } => {
                if *offset >= samples.len() {
                    finished = true;
                    break;
                }
                let count = (samples.len() - *offset).min(BUF_SAMPLES);
                let dst = ac97.buf_slice_mut(player.next_idx);
                dst[..count].copy_from_slice(&samples[*offset..*offset + count]);
                if count < BUF_SAMPLES {
                    dst[count..].fill(0);
                }
                tap_vis_from_stereo(dst);
                ac97.commit_buffer(player.next_idx);
                *offset += count;
                player.next_idx = (player.next_idx + 1) % BDL_ENTRIES;
            }
            BgTrack::Mp3 {
                data,
                pos,
                decoder,
                pending,
                discard_frames,
                fade_in_pos,
            } => {
                let mut pcm_f32 = [0.0f32; nanomp3::MAX_SAMPLES_PER_FRAME];
                while pending.len() < BUF_SAMPLES && *pos < data.len() {
                    let (consumed, info) = decoder.decode(&data[*pos..], &mut pcm_f32);
                    if consumed == 0 {
                        *pos = data.len();
                        break;
                    }
                    *pos += consumed;
                    let Some(info) = info else {
                        continue;
                    };
                    if *discard_frames > 0 {
                        *discard_frames -= 1;
                        continue;
                    }
                    let sr = info.sample_rate;
                    let ch: usize = match info.channels {
                        nanomp3::Channels::Mono => 1,
                        nanomp3::Channels::Stereo => 2,
                    };
                    let src_frames = info.samples_produced;
                    if sr == 0 || src_frames == 0 {
                        continue;
                    }
                    let dst_frames = ((src_frames as u64 * SAMPLE_RATE as u64) / sr as u64) as usize;
                    for di in 0..dst_frames {
                        let si = (((di as u64 * sr as u64) / SAMPLE_RATE as u64) as usize).min(src_frames - 1);
                        let gain = if *fade_in_pos < 512 {
                            let g = *fade_in_pos as i32;
                            *fade_in_pos += 1;
                            g
                        } else {
                            512
                        };
                        if ch == 2 {
                            let l = (pcm_f32[si * 2].clamp(-1.0, 1.0) * 32767.0) as i32;
                            let r = (pcm_f32[si * 2 + 1].clamp(-1.0, 1.0) * 32767.0) as i32;
                            pending.push(((l * gain) >> 9) as i16);
                            pending.push(((r * gain) >> 9) as i16);
                        } else {
                            let s = (pcm_f32[si].clamp(-1.0, 1.0) * 32767.0) as i32;
                            let sv = ((s * gain) >> 9) as i16;
                            pending.push(sv);
                            pending.push(sv);
                        }
                    }
                }

                if pending.is_empty() && *pos >= data.len() {
                    finished = true;
                    break;
                }
                let count = pending.len().min(BUF_SAMPLES);
                let dst = ac97.buf_slice_mut(player.next_idx);
                dst[..count].copy_from_slice(&pending[..count]);
                if count < BUF_SAMPLES {
                    dst[count..].fill(0);
                }
                tap_vis_from_stereo(dst);
                ac97.commit_buffer(player.next_idx);
                pending.drain(..count);
                player.next_idx = (player.next_idx + 1) % BDL_ENTRIES;
            }
            BgTrack::LiveStream { queue } => {
                if queue.len() < BUF_SAMPLES {
                    if !player.started && player.next_idx >= 3 {
                        ac97.start_dma();
                        player.started = true;
                    }
                    break;
                }
                let dst = ac97.buf_slice_mut(player.next_idx);
                for s in dst.iter_mut() {
                    *s = queue.pop_front().unwrap_or(0);
                }
                tap_vis_from_stereo(dst);
                ac97.commit_buffer(player.next_idx);
                player.next_idx = (player.next_idx + 1) % BDL_ENTRIES;
                if !player.started && player.next_idx >= 3 {
                    ac97.start_dma();
                    player.started = true;
                    break;
                }
            }
            BgTrack::Synth { voices, waveform } => {
                // Keep only 3 buffers (~64ms) ahead for snappy real-time piano latency
                if player.started {
                    let civ = ac97.current_index();
                    let ahead = (player.next_idx + BDL_ENTRIES - civ) % BDL_ENTRIES;
                    if ahead >= 3 {
                        break;
                    }
                }
                let wf = *waveform;
                let mut steps = [0u32; MAX_SYNTH_VOICES];
                for vi in 0..MAX_SYNTH_VOICES {
                    if voices[vi].freq >= 20 {
                        steps[vi] = ((voices[vi].freq as u64 * (1u64 << 32)) / SAMPLE_RATE as u64) as u32;
                    }
                }
                {
                    let dst = ac97.buf_slice_mut(player.next_idx);
                    for f in 0..(BUF_SAMPLES / 2) {
                        let mut mix_l = 0i32;
                        let mut mix_r = 0i32;
                        for vi in 0..MAX_SYNTH_VOICES {
                            let v = &mut voices[vi];
                            if v.held {
                                // Smooth ~8ms attack (4096 / 340 ~= 12 per sample)
                                v.env = (v.env + 12).min(4096);
                            } else if v.env > 0 {
                                // Smooth ~28ms release (zero pop/crackle on key-up!)
                                v.env = (v.env - 3).max(0);
                            } else {
                                continue;
                            }
                            let p = v.phase;
                            let s = match wf {
                                1 => sin_q15(p),
                                2 => ((p >> 16) as i16 as i32) / 2,
                                _ => {
                                    // Warm electric piano: fundamental + 2nd + 3rd harmonic
                                    let h1 = sin_q15(p);
                                    let h2 = sin_q15(p.wrapping_mul(2)) >> 2;
                                    let h3 = sin_q15(p.wrapping_mul(3)) >> 4;
                                    (h1 * 3 / 5) + (h2 * 3 / 5) + h3
                                }
                            };
                            v.phase = p.wrapping_add(steps[vi]);
                            let vs = (s * v.env) >> 14; // scaled cleanly for 8-voice headroom
                            if (vi & 1) == 0 {
                                mix_l += (vs * 230) >> 8;
                                mix_r += (vs * 185) >> 8;
                            } else {
                                mix_l += (vs * 185) >> 8;
                                mix_r += (vs * 230) >> 8;
                            }
                        }
                        dst[f * 2] = mix_l.clamp(-32767, 32767) as i16;
                        dst[f * 2 + 1] = mix_r.clamp(-32767, 32767) as i16;
                    }
                }
                ac97.commit_buffer(player.next_idx);
                player.next_idx = (player.next_idx + 1) % BDL_ENTRIES;
                if !player.started && player.next_idx >= 2 {
                    ac97.start_dma();
                    player.started = true;
                    break;
                }
            }
        }
    }

    if !player.started && player.next_idx > 0 {
        ac97.start_dma();
        player.started = true;
    }

    if finished {
        for k in 0..4 {
            ac97.buf_slice_mut((player.next_idx + k) % BDL_ENTRIES).fill(0);
        }
        let last_valid = (player.next_idx + BDL_ENTRIES - 1) % BDL_ENTRIES;
        if ac97.is_drain_done(last_valid) {
            ac97.stop_dma();
            *p_guard = None;
        }
    }
}

// Quarter-wave sine table in Q15 (-32767..32767) for pure-integer 16-bit synth
const QSIN15: [i16; 65] = [
    0, 804, 1608, 2410, 3212, 4011, 4808, 5602,
    6393, 7179, 7962, 8739, 9512, 10278, 11039, 11793,
    12539, 13279, 14010, 14732, 15446, 16151, 16846, 17530,
    18204, 18868, 19519, 20159, 20787, 21403, 22005, 22594,
    23170, 23731, 24279, 24811, 25329, 25832, 26319, 26790,
    27245, 27683, 28105, 28510, 28898, 29268, 29621, 29956,
    30273, 30571, 30852, 31113, 31356, 31580, 31785, 31971,
    32137, 32285, 32412, 32521, 32609, 32678, 32728, 32757,
    32767,
];

#[inline]
fn sin_q15(phase: u32) -> i32 {
    let idx8 = ((phase >> 24) & 0xFF) as usize;
    let q = idx8 >> 6;
    let i = idx8 & 63;
    match q {
        0 => QSIN15[i] as i32,
        1 => QSIN15[64 - i] as i32,
        2 => -(QSIN15[i] as i32),
        _ => -(QSIN15[64 - i] as i32),
    }
}

/// Play a warm 16-bit stereo polyphonic synth chord progression via AC'97 DMA!
pub fn play_synth_demo() {
    if !is_present() {
        println!("No AC'97 16-bit audio controller detected (falling back to PC speaker).");
        crate::sound::play_boot_chime();
        return;
    }

    println!("Playing 16-bit 48 kHz stereo polyphonic synth demo (Esc/Q to stop)...");
    // 4 chords x 0.75s = 3.0 seconds: Cmaj7 -> Am7 -> Fmaj7 -> G7
    let chords: [[u32; 4]; 4] = [
        [131, 262, 330, 392], // C major
        [110, 220, 262, 330], // A minor
        [175, 220, 262, 349], // F major
        [196, 247, 294, 392], // G major
    ];
    let chord_frames = (SAMPLE_RATE as usize * 3) / 4; // 36,000 frames = 0.75s
    let mut out = Vec::with_capacity(chords.len() * chord_frames * 2);

    for freqs in chords {
        let mut phases = [0u32; 4];
        let mut steps = [0u32; 4];
        for v in 0..4 {
            steps[v] = ((freqs[v] as u64 * (1u64 << 32)) / SAMPLE_RATE as u64) as u32;
        }
        for i in 0..chord_frames {
            // Smooth attack (20ms) and release (120ms) envelope
            let env = if i < 960 {
                (i * 256) / 960
            } else if i > chord_frames - 5760 {
                ((chord_frames - i) * 256) / 5760
            } else {
                256
            } as i32;

            let mut left = 0i32;
            let mut right = 0i32;
            for v in 0..4 {
                let s = sin_q15(phases[v]);
                phases[v] = phases[v].wrapping_add(steps[v]);
                // Subtle stereo spread across voices
                let pan_l = if v % 2 == 0 { 220 } else { 140 };
                let pan_r = if v % 2 == 0 { 140 } else { 220 };
                left += (s * pan_l) >> 10;
                right += (s * pan_r) >> 10;
            }
            let l16 = ((left * env) >> 8).clamp(-32767, 32767) as i16;
            let r16 = ((right * env) >> 8).clamp(-32767, 32767) as i16;
            out.push(l16);
            out.push(r16);
        }
    }

    play_stereo_48k(&out);
}

/// Play a lush, non-blocking 16-bit 48 kHz stereo Cmaj9 synth boot chime via HDA/AC'97 DMA
/// (automatically falls back to PC Speaker if no 16-bit audio hardware is present).
pub fn play_boot_chime_bg() {
    if crate::sound::is_muted() {
        return;
    }
    if !is_present() {
        crate::sound::play_boot_chime();
        return;
    }

    // 1.35 seconds @ 48 kHz = 64,800 stereo frames: staggered Cmaj9 harmonic bloom
    // Voices: (freq_hz, start_frame, pan_l_0_256, pan_r_0_256, amp_weight)
    const TOTAL_FRAMES: usize = 64_800;
    const VOICES: [(u32, usize, i32, i32, i32); 5] = [
        (262, 0, 210, 175, 190),      // C4 warm root
        (392, 3_600, 165, 220, 175),  // G4 fifth
        (494, 7_200, 225, 155, 155),  // B4 major 7th
        (587, 10_800, 150, 230, 150), // D5 9th
        (659, 14_400, 200, 200, 165), // E5 bright top
    ];

    let mut phases_l = [0u32; 5];
    let mut phases_r = [0u32; 5];
    let mut steps_l = [0u32; 5];
    let mut steps_r = [0u32; 5];
    for v in 0..5 {
        let f_hz = VOICES[v].0 as u64;
        // Subtle 0.25% stereo chorus detune between L and R for lush width
        steps_l[v] = ((f_hz * (1u64 << 32)) / SAMPLE_RATE as u64) as u32;
        steps_r[v] = (((f_hz * 1002 + 500) / 1000 * (1u64 << 32)) / SAMPLE_RATE as u64) as u32;
    }

    let mut out = Vec::with_capacity(TOTAL_FRAMES * 2);
    for i in 0..TOTAL_FRAMES {
        let mut acc_l = 0i32;
        let mut acc_r = 0i32;

        for v in 0..5 {
            let start = VOICES[v].1;
            if i < start {
                continue;
            }
            let age = i - start;
            let rem = TOTAL_FRAMES - start;
            // Smooth 25ms attack (1200 frames) + silky quadratic decay tail
            let env = if age < 1200 {
                ((age * 256) / 1200) as i32
            } else {
                let t = ((TOTAL_FRAMES - i) * 256) / rem.max(1);
                ((t * t) >> 8) as i32
            };

            let s_l = sin_q15(phases_l[v]) + (sin_q15(phases_l[v].wrapping_mul(2)) >> 3);
            let s_r = sin_q15(phases_r[v]) + (sin_q15(phases_r[v].wrapping_mul(2)) >> 3);
            phases_l[v] = phases_l[v].wrapping_add(steps_l[v]);
            phases_r[v] = phases_r[v].wrapping_add(steps_r[v]);

            let w = (env * VOICES[v].4) >> 8;
            acc_l += (((s_l * w) >> 10) * VOICES[v].2) >> 8;
            acc_r += (((s_r * w) >> 10) * VOICES[v].3) >> 8;
        }

        out.push(acc_l.clamp(-32767, 32767) as i16);
        out.push(acc_r.clamp(-32767, 32767) as i16);
    }

    smooth_pcm_edges(&mut out);

    if let Some(ac97) = AC97.lock().as_mut() {
        ac97.reset_pcm_out();
    }
    *BG_PLAYER.lock() = Some(BgPlayer {
        name: String::from("boot_chime"),
        track: BgTrack::Pcm {
            samples: out,
            offset: 0,
        },
        next_idx: 0,
        started: false,
    });
    poll();
}

/// Play a short, non-blocking 16-bit 48 kHz stereo synthesized SFX (with pitch sweep).
/// `wave`: 0 = Sine chime, 1 = Retro square, 2 = Saw/laser, 3 = Explosion/noise.
/// Automatically falls back to PC Speaker if no AC'97/HDA hardware is present.
pub fn play_sfx(freq_start: u32, freq_end: u32, dur_ms: u32, wave: u8) {
    if crate::sound::is_muted() {
        return;
    }
    let dur_ms = dur_ms.clamp(15, 600);
    if !is_present() {
        crate::sound::play_tone(freq_start.clamp(80, 4000), dur_ms.min(160));
        return;
    }
    let frames = ((SAMPLE_RATE as u64 * dur_ms as u64) / 1000) as usize;
    if frames == 0 {
        return;
    }
    let mut out = Vec::with_capacity(frames * 2);
    let mut phase = 0u32;
    let mut lfsr: u32 = 0xACE1_1337 ^ (freq_start.wrapping_mul(2654435761));
    let f0 = freq_start.clamp(40, 8000) as i64;
    let f1 = freq_end.clamp(40, 8000) as i64;
    let attack = (frames / 18).max(48).min(frames);

    for i in 0..frames {
        let freq = (f0 + ((f1 - f0) * i as i64) / frames as i64).max(40) as u64;
        let step = ((freq * (1u64 << 32)) / SAMPLE_RATE as u64) as u32;
        phase = phase.wrapping_add(step);

        let raw: i32 = match wave {
            0 => sin_q15(phase) + (sin_q15(phase.wrapping_mul(2)) >> 3),
            1 => {
                if (phase >> 31) == 0 {
                    18000
                } else {
                    -18000
                }
            }
            2 => ((phase >> 16) as i32) - 32768,
            _ => {
                let bit = ((lfsr >> 0) ^ (lfsr >> 2) ^ (lfsr >> 3) ^ (lfsr >> 5)) & 1;
                lfsr = (lfsr >> 1) | (bit << 31);
                let noise = ((lfsr & 0xFFFF) as i32) - 32768;
                (noise >> 1) + (sin_q15(phase) >> 1)
            }
        };

        let env = if i < attack {
            ((i * 256) / attack) as i32
        } else {
            let rem = frames - i;
            let t = ((rem * 256) / (frames - attack).max(1)) as i32;
            (t * t) >> 8
        };

        let sample = (((raw * env) >> 9) * 180 / 256).clamp(-32767, 32767) as i16;
        out.push(sample);
        out.push(sample);
    }

    smooth_pcm_edges(&mut out);

    if let Some(ac97) = AC97.lock().as_mut() {
        ac97.reset_pcm_out();
    }
    *BG_PLAYER.lock() = Some(BgPlayer {
        name: String::from("sfx"),
        track: BgTrack::Pcm {
            samples: out,
            offset: 0,
        },
        next_idx: 0,
        started: false,
    });
    poll();
}
