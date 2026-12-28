use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use spin::Mutex;

use crate::{ahci, ata};

const MAGIC: &[u8; 8] = b"ARNSFS01";
pub const MAX_DISK_BYTES: usize = 5 * 1024 * 1024 * 1024; // 5 GiB

#[derive(Clone, Copy, PartialEq, Eq)]
enum DiskBackend {
    None,
    Ahci(usize),
    AtaSlave,
}

enum FileBacking {
    /// Stored on `arns_disk.img` (0 bytes of RAM used until read!).
    OnDisk {
        entry_offset: u64,
        data_offset: u64,
        len: usize,
        disk_name_matches: bool,
    },
    /// Created or modified in RAM; flushed to disk on `sync`/`autosave`.
    InRam(Vec<u8>),
    /// Large multi-chunk upload in RAM (zero-copy from FTP `STOR`); streamed chunk-by-chunk to disk on `sync`.
    InRamChunks {
        chunks: Vec<Vec<u8>>,
        len: usize,
    },
}

impl FileBacking {
    #[inline]
    fn len(&self) -> usize {
        match self {
            FileBacking::OnDisk { len, .. } => *len,
            FileBacking::InRam(v) => v.len(),
            FileBacking::InRamChunks { len, .. } => *len,
        }
    }
}

static FS: Mutex<BTreeMap<String, FileBacking>> = Mutex::new(BTreeMap::new());
static MTIMES: Mutex<BTreeMap<String, u64>> = Mutex::new(BTreeMap::new());
static MTIMES_DIRTY: AtomicBool = AtomicBool::new(false);
const MTIME_META_KEY: &str = ".arns_mtimes";
static BACKEND: Mutex<DiskBackend> = Mutex::new(DiskBackend::None);
static PERSISTENT: AtomicBool = AtomicBool::new(false);
static DIRTY: AtomicBool = AtomicBool::new(false);
static LAST_DIRTY_TICK: AtomicU64 = AtomicU64::new(0);

#[inline]
fn mark_dirty() {
    LAST_DIRTY_TICK.store(crate::interrupts::ticks(), Ordering::Relaxed);
    DIRTY.store(true, Ordering::Relaxed);
}

pub fn is_dirty() -> bool {
    DIRTY.load(Ordering::Relaxed)
}

pub fn last_dirty_tick() -> u64 {
    LAST_DIRTY_TICK.load(Ordering::Relaxed)
}

pub fn is_locked() -> bool {
    FS.is_locked() || BACKEND.is_locked()
}

pub fn is_persistent() -> bool {
    PERSISTENT.load(Ordering::Relaxed)
}

pub fn backend_name() -> &'static str {
    match *BACKEND.lock() {
        DiskBackend::Ahci(_) => "AHCI SATA DMA (Lazy)",
        DiskBackend::AtaSlave => "ATA PIO Slave (Lazy)",
        DiskBackend::None => "RAM Only",
    }
}

pub fn ahci_drive_index() -> Option<usize> {
    match *BACKEND.lock() {
        DiskBackend::Ahci(idx) => Some(idx),
        _ => None,
    }
}

fn read_sec(backend: DiskBackend, lba: u64, buf: &mut [u8; 512]) -> bool {
    match backend {
        DiskBackend::Ahci(idx) => ahci::read_sector(idx, lba, buf),
        DiskBackend::AtaSlave => ata::read_sector(lba as u32, buf),
        DiskBackend::None => false,
    }
}

fn write_sec(backend: DiskBackend, lba: u64, buf: &[u8; 512]) -> bool {
    match backend {
        DiskBackend::Ahci(idx) => ahci::write_sector(idx, lba, buf),
        DiskBackend::AtaSlave => ata::write_sector(lba as u32, buf),
        DiskBackend::None => false,
    }
}

/// Read an arbitrary byte range `[offset .. offset + dst.len()]` from `backend` using 448 KiB AHCI DMA bursts.
fn read_range(backend: DiskBackend, offset: u64, mut dst: &mut [u8]) -> bool {
    if dst.is_empty() {
        return true;
    }
    let mut cur_off = offset;
    let burst_cap = ahci::MAX_BURST_SECTORS * 512;
    let mut bounce = vec![0u8; burst_cap];

    while !dst.is_empty() {
        let lba = cur_off / 512;
        let in_sec = (cur_off % 512) as usize;
        let total_needed = in_sec + dst.len();
        let sectors = ((total_needed + 511) / 512).min(ahci::MAX_BURST_SECTORS);
        let read_ok = match backend {
            DiskBackend::Ahci(idx) => {
                ahci::read_sectors(idx, lba, sectors, &mut bounce[..sectors * 512])
            }
            DiskBackend::AtaSlave => {
                let mut sec = [0u8; 512];
                let ok = ata::read_sector(lba as u32, &mut sec);
                if ok {
                    bounce[..512].copy_from_slice(&sec);
                }
                ok
            }
            DiskBackend::None => false,
        };
        if !read_ok {
            return false;
        }
        let avail_bytes = match backend {
            DiskBackend::Ahci(_) => sectors * 512 - in_sec,
            _ => 512 - in_sec,
        };
        let take = dst.len().min(avail_bytes);
        dst[..take].copy_from_slice(&bounce[in_sec..in_sec + take]);
        dst = &mut dst[take..];
        cur_off += take as u64;
    }
    true
}

fn detect_arnsfs_backend() -> Option<(DiskBackend, [u8; 512])> {
    for d in ahci::list_drives() {
        if d.is_atapi {
            continue;
        }
        let mut sec0 = [0u8; 512];
        if ahci::read_sector(d.index, 0, &mut sec0) && &sec0[0..8] == MAGIC {
            return Some((DiskBackend::Ahci(d.index), sec0));
        }
    }
    if ata::probe_slave() {
        let mut sec0 = [0u8; 512];
        if ata::read_sector(0, &mut sec0) && &sec0[0..8] == MAGIC {
            return Some((DiskBackend::AtaSlave, sec0));
        }
    }
    None
}

/// Fast lazy mount: scans ONLY file headers (name + 4-byte length) and skips over file payloads!
/// Mounts a 2 GiB disk in milliseconds using ~0 MiB of RAM.
fn load_from_disk(fs: &mut BTreeMap<String, FileBacking>) -> bool {
    let Some((backend, sec0)) = detect_arnsfs_backend() else {
        return false;
    };

    *BACKEND.lock() = backend;

    let raw_total = u32::from_le_bytes([sec0[8], sec0[9], sec0[10], sec0[11]]);
    let total_len: u64 = if raw_total == u32::MAX {
        MAX_DISK_BYTES as u64
    } else {
        raw_total as u64
    };
    let file_count = u32::from_le_bytes([sec0[12], sec0[13], sec0[14], sec0[15]]) as usize;

    if file_count == 0 || total_len < 16 || total_len > MAX_DISK_BYTES as u64 {
        return true;
    }

    // Small 1-sector cache so consecutive tiny files don't re-read the same sector
    struct HeaderReader {
        backend: DiskBackend,
        cached_lba: u64,
        sec: [u8; 512],
    }

    impl HeaderReader {
        fn read_at(&mut self, mut off: u64, mut dst: &mut [u8]) -> bool {
            while !dst.is_empty() {
                let lba = off / 512;
                let in_sec = (off % 512) as usize;
                if lba != self.cached_lba {
                    if !read_sec(self.backend, lba, &mut self.sec) {
                        return false;
                    }
                    self.cached_lba = lba;
                }
                let take = dst.len().min(512 - in_sec);
                dst[..take].copy_from_slice(&self.sec[in_sec..in_sec + take]);
                dst = &mut dst[take..];
                off += take as u64;
            }
            true
        }
    }

    let mut hr = HeaderReader {
        backend,
        cached_lba: 0,
        sec: sec0,
    };

    let mut cursor: u64 = 16;
    for _ in 0..file_count {
        if cursor + 6 > total_len {
            break;
        }
        let entry_offset = cursor;
        let mut nlen_b = [0u8; 2];
        if !hr.read_at(cursor, &mut nlen_b) {
            break;
        }
        let name_len = u16::from_le_bytes(nlen_b) as usize;
        cursor += 2;
        if cursor + name_len as u64 + 4 > total_len {
            break;
        }
        let mut name_buf = vec![0u8; name_len];
        if !hr.read_at(cursor, &mut name_buf) {
            break;
        }
        let name = core::str::from_utf8(&name_buf).unwrap_or("").to_string();
        cursor += name_len as u64;

        let mut dlen_b = [0u8; 4];
        if !hr.read_at(cursor, &mut dlen_b) {
            break;
        }
        let data_len = u32::from_le_bytes(dlen_b) as usize;
        cursor += 4;

        let data_offset = cursor;
        if data_offset + data_len as u64 > total_len {
            break;
        }
        if !name.is_empty() {
            fs.insert(
                name,
                FileBacking::OnDisk {
                    entry_offset,
                    data_offset,
                    len: data_len,
                    disk_name_matches: true,
                },
            );
        }
        // Seek straight past the payload without reading it into RAM!
        cursor = data_offset + data_len as u64;
    }

    true
}

/// Sector-aligned streaming disk writer starting at any arbitrary byte offset `start_off`.
struct DiskWriter {
    backend: DiskBackend,
    buf: Vec<u8>,
    cur_lba: u64,
    pos: usize,
}

impl DiskWriter {
    fn new(backend: DiskBackend, start_off: u64) -> Option<Self> {
        let cap = ahci::MAX_BURST_SECTORS * 512;
        let mut buf = vec![0u8; cap];
        let cur_lba = start_off / 512;
        let in_sec = (start_off % 512) as usize;
        if in_sec > 0 {
            let mut sec = [0u8; 512];
            if !read_sec(backend, cur_lba, &mut sec) {
                return None;
            }
            buf[..in_sec].copy_from_slice(&sec[..in_sec]);
        }
        Some(Self {
            backend,
            buf,
            cur_lba,
            pos: in_sec,
        })
    }

    fn flush(&mut self) -> bool {
        if self.pos == 0 {
            return true;
        }
        let sectors = (self.pos + 511) / 512;
        let pad_end = sectors * 512;
        for b in &mut self.buf[self.pos..pad_end] {
            *b = 0;
        }
        let ok = match self.backend {
            DiskBackend::Ahci(idx) => {
                ahci::write_sectors(idx, self.cur_lba, sectors, &self.buf[..pad_end])
            }
            _ => {
                let mut all_ok = true;
                for i in 0..sectors {
                    let mut sec = [0u8; 512];
                    sec.copy_from_slice(&self.buf[i * 512..(i + 1) * 512]);
                    if !write_sec(self.backend, self.cur_lba + i as u64, &sec) {
                        all_ok = false;
                        break;
                    }
                }
                all_ok
            }
        };
        self.cur_lba += sectors as u64;
        self.pos = 0;
        ok
    }

    fn write_bytes(&mut self, mut src: &[u8]) -> bool {
        let cap = self.buf.len();
        while !src.is_empty() {
            let space = cap - self.pos;
            let take = src.len().min(space);
            self.buf[self.pos..self.pos + take].copy_from_slice(&src[..take]);
            self.pos += take;
            src = &src[take..];
            if self.pos == cap && !self.flush() {
                return false;
            }
        }
        true
    }
}

/// Incremental, zero-RAM-spike ArnsFS sync:
/// 1. Skips the entire unchanged `OnDisk` prefix (0 disk writes for untouched videos/FLACs!).
/// 2. Compacts shifted `OnDisk` entries leftwards using 448 KiB streaming bursts.
/// 3. Appends new/modified `InRam` files at the end and converts them to `OnDisk` (freeing RAM!).
/// 4. Atomically updates the 16-byte `ARNSFS01` header in sector 0.
fn save_to_disk_locked(fs: &mut BTreeMap<String, FileBacking>) -> bool {
    if !is_persistent() {
        return false;
    }
    let backend = *BACKEND.lock();
    if backend == DiskBackend::None {
        return false;
    }

    // Persist file modification timestamps into the hidden `.arns_mtimes` metadata entry
    if MTIMES_DIRTY.swap(false, Ordering::Relaxed) {
        let mtimes = MTIMES.lock();
        let mut out = Vec::new();
        for (k, ts) in mtimes.iter() {
            let line = alloc::format!("{} {}\n", ts, k);
            out.extend_from_slice(line.as_bytes());
        }
        fs.insert(MTIME_META_KEY.to_string(), FileBacking::InRam(out));
    }

    // Partition entries into existing OnDisk (sorted by entry_offset ascending) and InRam
    let mut on_disk: Vec<(String, u64, u64, usize, bool)> = Vec::new();
    let mut in_ram: Vec<String> = Vec::new();
    for (k, v) in fs.iter() {
        match v {
            FileBacking::OnDisk {
                entry_offset,
                data_offset,
                len,
                disk_name_matches,
            } => on_disk.push((k.clone(), *entry_offset, *data_offset, *len, *disk_name_matches)),
            FileBacking::InRam(_) | FileBacking::InRamChunks { .. } => in_ram.push(k.clone()),
        }
    }
    on_disk.sort_by_key(|e| e.1);

    // 1. Skip the unchanged OnDisk prefix!
    let mut cursor: u64 = 16;
    let mut prefix_end = 0usize;
    let mut file_count: u32 = 0;
    while prefix_end < on_disk.len() {
        let (ref name, entry_off, _, data_len, name_ok) = on_disk[prefix_end];
        let nlen = name.len().min(u16::MAX as usize);
        let entry_len = (2 + nlen + 4 + data_len) as u64;
        if name_ok && entry_off == cursor && cursor + entry_len <= MAX_DISK_BYTES as u64 {
            cursor += entry_len;
            prefix_end += 1;
            file_count += 1;
        } else {
            break;
        }
    }

    // Safety: if any renamed OnDisk file has a longer name that would shift its data forward over itself,
    // materialize it into `in_ram` so it gets appended safely at the end.
    let mut shifted_on_disk: Vec<(String, u64, usize)> = Vec::new();
    let mut sim_cursor = cursor;
    for (name, _, old_data_off, data_len, name_ok) in on_disk.iter().skip(prefix_end) {
        let nlen = name.len().min(u16::MAX as usize);
        let new_data_off = sim_cursor + 2 + nlen as u64 + 4;
        if !name_ok && new_data_off > *old_data_off {
            let mut tmp = vec![0u8; *data_len];
            if read_range(backend, *old_data_off, &mut tmp) {
                fs.insert(name.clone(), FileBacking::InRam(tmp));
                in_ram.push(name.clone());
            }
        } else {
            shifted_on_disk.push((name.clone(), *old_data_off, *data_len));
            sim_cursor += (2 + nlen + 4 + *data_len) as u64;
        }
    }

    // 2. Write remaining shifted OnDisk entries + all InRam entries starting at `cursor`
    let mut updated_entries: Vec<(String, u64, u64, usize)> = Vec::new();
    if !shifted_on_disk.is_empty() || !in_ram.is_empty() {
        let Some(mut writer) = DiskWriter::new(backend, cursor) else {
            return false;
        };
        let mut copy_buf = vec![0u8; ahci::MAX_BURST_SECTORS * 512];

        // Shifted OnDisk entries (guaranteed new_data_off <= old_data_off!)
        for (name, old_data_off, data_len) in &shifted_on_disk {
            let nb = name.as_bytes();
            let nlen = nb.len().min(u16::MAX as usize);
            let entry_len = (2 + nlen + 4 + *data_len) as u64;
            if cursor + entry_len > MAX_DISK_BYTES as u64 {
                break;
            }
            let new_entry_off = cursor;
            let new_data_off = cursor + 2 + nlen as u64 + 4;
            if !writer.write_bytes(&(nlen as u16).to_le_bytes())
                || !writer.write_bytes(&nb[..nlen])
                || !writer.write_bytes(&(*data_len as u32).to_le_bytes())
            {
                return false;
            }
            let mut rem = *data_len;
            let mut src_off = *old_data_off;
            while rem > 0 {
                let take = rem.min(copy_buf.len());
                if !read_range(backend, src_off, &mut copy_buf[..take]) {
                    return false;
                }
                if !writer.write_bytes(&copy_buf[..take]) {
                    return false;
                }
                src_off += take as u64;
                rem -= take;
            }
            updated_entries.push((name.clone(), new_entry_off, new_data_off, *data_len));
            cursor += entry_len;
            file_count += 1;
        }

        // New / modified InRam entries
        for name in &in_ram {
            let entry = match fs.get(name) {
                Some(e) => e,
                None => continue,
            };
            let nb = name.as_bytes();
            let nlen = nb.len().min(u16::MAX as usize);
            let data_len = entry.len();
            let entry_len = (2 + nlen + 4 + data_len) as u64;
            if cursor + entry_len > MAX_DISK_BYTES as u64 {
                break;
            }
            let new_entry_off = cursor;
            let new_data_off = cursor + 2 + nlen as u64 + 4;
            if !writer.write_bytes(&(nlen as u16).to_le_bytes())
                || !writer.write_bytes(&nb[..nlen])
                || !writer.write_bytes(&(data_len as u32).to_le_bytes())
            {
                return false;
            }
            match entry {
                FileBacking::InRam(data) => {
                    if !writer.write_bytes(data) {
                        return false;
                    }
                }
                FileBacking::InRamChunks { chunks, .. } => {
                    for ch in chunks {
                        if !writer.write_bytes(ch) {
                            return false;
                        }
                    }
                }
                FileBacking::OnDisk { .. } => continue,
            }
            updated_entries.push((name.clone(), new_entry_off, new_data_off, data_len));
            cursor += entry_len;
            file_count += 1;
        }

        if !writer.flush() {
            return false;
        }
    }

    // 3. Update 16-byte header at LBA 0 (preserving bytes 16..512 of sector 0!)
    let mut sec0 = [0u8; 512];
    if !read_sec(backend, 0, &mut sec0) {
        return false;
    }
    sec0[0..8].copy_from_slice(MAGIC);
    let hdr_total = if cursor >= u32::MAX as u64 { u32::MAX } else { cursor as u32 };
    sec0[8..12].copy_from_slice(&hdr_total.to_le_bytes());
    sec0[12..16].copy_from_slice(&file_count.to_le_bytes());
    if !write_sec(backend, 0, &sec0) {
        return false;
    }

    // 4. Convert written entries to OnDisk (immediately freeing their RAM!)
    for (name, entry_offset, data_offset, len) in updated_entries {
        fs.insert(
            name,
            FileBacking::OnDisk {
                entry_offset,
                data_offset,
                len,
                disk_name_matches: true,
            },
        );
    }

    DIRTY.store(false, Ordering::Relaxed);
    true
}

pub fn init() {
    let mut fs = FS.lock();
    if load_from_disk(&mut fs) {
        PERSISTENT.store(true, Ordering::Relaxed);
        // Only insert starter defaults if the disk is completely empty
        if fs.is_empty() {
            insert_defaults(&mut fs);
        }
    } else {
        insert_defaults(&mut fs);
    }
    // Always ensure built-in Ring 3 ELF64 demos are available
    fs.entry("hello.elf".to_string())
        .or_insert_with(|| FileBacking::InRam(crate::user::build_demo_hello_elf()));
    fs.entry("crash.elf".to_string())
        .or_insert_with(|| FileBacking::InRam(crate::user::build_demo_crash_elf()));

    // Load persisted file modification timestamps if present
    let meta_bytes = fs.get(MTIME_META_KEY).and_then(|b| match b {
        FileBacking::InRam(v) => Some(v.clone()),
        FileBacking::OnDisk { data_offset, len, .. } => {
            let backend = *BACKEND.lock();
            if backend == DiskBackend::None || *len > 4 * 1024 * 1024 {
                None
            } else {
                let mut buf = vec![0u8; *len];
                if read_range(backend, *data_offset, &mut buf) {
                    Some(buf)
                } else {
                    None
                }
            }
        }
        FileBacking::InRamChunks { chunks, len } => {
            let mut buf = Vec::with_capacity(*len);
            for c in chunks {
                buf.extend_from_slice(c);
            }
            Some(buf)
        }
    });
    if let Some(bytes) = meta_bytes {
        if let Ok(text) = core::str::from_utf8(&bytes) {
            let mut mtimes = MTIMES.lock();
            for line in text.lines() {
                if let Some((ts_s, path)) = line.split_once(' ') {
                    if let Ok(ts) = ts_s.parse::<u64>() {
                        if ts > 0 && !path.is_empty() {
                            mtimes.insert(path.to_string(), ts);
                        }
                    }
                }
            }
        }
    }
}

/// Get the modification timestamp (Unix seconds) for an ArnsFS file or directory (0 if unknown).
/// For legacy `ss_YYYYMMDD_HHMMSS_*` screenshots without a stored mtime, auto-parses the date from the filename!
pub fn get_mtime(name: &str) -> u64 {
    let clean = name.trim_matches('/');
    if let Some(&ts) = MTIMES.lock().get(clean) {
        if ts > 0 {
            return ts;
        }
    }
    let base = clean.rsplit('/').next().unwrap_or(clean);
    if let Some(rest) = base.strip_prefix("ss_") {
        let b = rest.as_bytes();
        // Format: YYYYMMDD_HHMMSS...
        if b.len() >= 15 && b[8] == b'_' {
            let mut ymd = [0u8; 14];
            ymd[0..8].copy_from_slice(&b[0..8]);
            ymd[8..14].copy_from_slice(&b[9..15]);
            if let Ok(s) = core::str::from_utf8(&ymd) {
                if let Some(dt) = crate::rtc::DateTime::from_ftp_ymd(s) {
                    return dt.to_unix_secs();
                }
            }
        }
    }
    0
}

#[inline]
fn is_internal_meta(k: &str) -> bool {
    k == MTIME_META_KEY || k == ".arns_tz" || k == ".arns_ssfmt"
}

/// Set the modification timestamp (Unix seconds) for an ArnsFS file (e.g. from FTP `MFMT` or import).
pub fn set_mtime(name: &str, unix_secs: u64) {
    let clean = name.trim_matches('/');
    if !clean.is_empty() && !is_internal_meta(clean) && unix_secs > 0 {
        MTIMES.lock().insert(clean.to_string(), unix_secs);
        MTIMES_DIRTY.store(true, Ordering::Relaxed);
        mark_dirty();
    }
}

#[inline]
fn stamp_now(name: &str) {
    let clean = name.trim_matches('/');
    if !clean.is_empty() && !is_internal_meta(clean) {
        let now = crate::rtc::now_unix_secs();
        if now > 0 {
            MTIMES.lock().insert(clean.to_string(), now);
            MTIMES_DIRTY.store(true, Ordering::Relaxed);
        }
    }
}

fn insert_defaults(fs: &mut BTreeMap<String, FileBacking>) {
    fs.insert(
        "readme.txt".to_string(),
        FileBacking::InRam(
            b"Welcome to ArnsOS filesystem!\nCommands: ls, cat, write, append, touch, rm, edit, run, sync\nTry: run demo.as  or  cat script_doc.txt\n".to_vec(),
        ),
    );
    fs.insert(
        "demo.as".to_string(),
        FileBacking::InRam(
            b"# ArnsScript 2.0 Demo!\n\
color light_cyan\n\
print \"=== ArnsScript 2.0 Feature Demo ===\"\n\
color reset\n\n\
fn fib(n)\n\
    if n <= 1\n\
        return n\n\
    end\n\
    return fib(n - 1) + fib(n - 2)\n\
end\n\n\
let nums = []\n\
for i = 0 to 10\n\
    push nums fib(i)\n\
end\n\
print \"Fibonacci 0..10: \" nums\n\n\
let total = 0\n\
for x in nums\n\
    total += x\n\
end\n\
print \"Sum = \" total \" | sqrt(total) = \" round(sqrt(total) * 100) / 100\n\
print \"Screen: \" fb_w() \"x\" fb_h() \" | Uptime: \" uptime() \"s\"\n\n\
if total == 143 and len(nums) == 11\n\
    color light_green\n\
    print \"All checks passed! Try 'run bounce.as' or 'arns' (REPL).\"\n\
    color reset\n\
    tone(523, 80)\n\
    sleep_ms(90)\n\
    tone(659, 80)\n\
    sleep_ms(90)\n\
    tone(784, 140)\n\
end\n".to_vec(),
        ),
    );
    fs.insert(
        "bounce.as".to_string(),
        FileBacking::InRam(
            b"# ArnsScript 2.0 HD 2D Interactive Demo (Esc to quit)\n\
let w = fb_w()\n\
let h = fb_h()\n\
let x = w / 2\n\
let y = h / 2\n\
let vx = 5\n\
let vy = 4\n\
let r = 18\n\
let score = 0\n\n\
while true\n\
    let k = key()\n\
    if k == \"esc\" or k == \"q\"\n\
        break\n\
    end\n\
    let mx = mouse_x()\n\
    let px = clamp(mx - 60, 0, w - 120)\n\
    let py = h - 36\n\n\
    x += vx\n\
    y += vy\n\
    if x < r or x > w - r\n\
        vx = -vx\n\
        tone(440, 25)\n\
    end\n\
    if y < r\n\
        vy = -vy\n\
        tone(520, 25)\n\
    end\n\
    if y + r >= py and y <= py + 14 and x >= px and x <= px + 120 and vy > 0\n\
        vy = -vy\n\
        score += 1\n\
        tone(660 + score * 20, 40)\n\
    elif y > h + r\n\
        x = w / 2\n\
        y = h / 3\n\
        score = 0\n\
        tone(220, 120)\n\
    end\n\n\
    gfx_clear(14, 18, 32)\n\
    gfx_text(20, 16, \"ArnsScript 2.0 GFX | Score: \" + str(score) + \" | Move mouse, Esc=quit\", 120, 230, 255, 2)\n\
    gfx_rect(px, py, 120, 14, 80, 220, 140)\n\
    gfx_circle(x, y, r, 255, 180, 60)\n\
    gfx_present()\n\
    sleep_ms(16)\n\
end\n".to_vec(),
        ),
    );
    fs.insert(
        "tax.as".to_string(),
        FileBacking::InRam(
            b"input qty \"Qty: \"\n\
input price \"Price: \"\n\n\
let sousTotal = qty * price\n\
print \"Sous-Total est: \" sousTotal \"!\"\n\
sleep 60\n\n\
input taux \"Taux de Taxes (Decimal): \"\n\n\
let total = sousTotal + (sousTotal * taux)\n\
print \"Total est de: \" total \"!\"\n\n\
print \"Math Check 1: \" qty \"*\" price \" = \" sousTotal\n\
print \"Math Check 2: \" sousTotal \"+\" \"(\" sousTotal \"*\" taux \")\" \" = \" total \"!\"\n".to_vec(),
        ),
    );
    fs.insert(
        "script_doc.txt".to_string(),
        FileBacking::InRam(
            b"=== ArnsScript 3.0 Reference ===\n\
Run file : run <file.as> [args...]  (ArnsFS or /fat/...)\n\
One-liner: run -e \"print 'Hi ${2 ** 10}'\"\n\
REPL     : arns  (or: script)\n\n\
1. Types & Variables (f64, str, bool, list, map, null):\n\
   let x = 42          # hex: 0xFF, floats: 3.14, interp: \"x=${x}\"\n\
   x += 8              # =, +=, -=, *=, /=, %=\n\
   let arr = [1, 2, 3] # push arr 4, pop arr, sort(arr), reverse(arr)\n\
   let obj = {hp: 100, name: \"Hero\"} # obj.hp -= 10, obj[\"key\"] = 5\n\n\
2. Operators:\n\
   + - * / % **  |  == != < <= > >=  |  and/&&  or/||  not/!\n\n\
3. Control Flow, Modules & Errors (Esc aborts console loops):\n\
   if cond ... elif cond2 ... else ... end\n\
   while cond ... break / continue ... end\n\
   for i = 0 to 10 step 2 ... end  |  for k in obj ... end\n\
   try ... catch err ... end       |  import \"lib.as\"\n\n\
4. Functions (params, recursion, return):\n\
   fn add(a, b)\n\
       return a + b\n\
   end\n\n\
5. Math, Strings, Lists, Maps & JSON:\n\
   abs min max clamp floor ceil round sqrt sin cos tan atan2 pow log exp pi rand\n\
   len upper lower trim contains replace substr split join slice range chr ord\n\
   keys(m) values(m) has(m,k) del(m,k) sort(l) reverse(l) push(l,v) pop(l)\n\
   json_parse(s) json_stringify(v) sha256(s)\n\n\
6. OS, Network, Files & Shell:\n\
   http_get(url) dns(host) date() time() cores() ram_free() ram_total()\n\
   clipboard() clipboard_set(s) ticks() ms() uptime() args() sleep_ms(ms) tone(hz,ms)\n\
   exists(p) read_file(p) write_file(p,s) append_file(p,s) ls(d) mkdir(p) rm(p)\n\
   shell \"cmd\" | exec(\"ls\") | color <fg> [bg] | print | puts | input | view\n\n\
7. HD 2D Graphics & Input:\n\
   fb_w() fb_h() key() mouse_x() mouse_y() mouse_btn()\n\
   gfx_clear(r,g,b) gfx_pixel(x,y,r,g,b) gfx_rect(x,y,w,h,r,g,b)\n\
   gfx_rounded_rect(x,y,w,h,rad,r,g,b) gfx_box(x,y,w,h,r,g,b)\n\
   gfx_line(x0,y0,x1,y1,r,g,b) gfx_circle(cx,cy,rad,r,g,b)\n\
   gfx_image(path,x,y[,w,h]) gfx_text(x,y,txt,r,g,b[,scale]) gfx_cursor(x,y) gfx_present()\n".to_vec(),
        ),
    );
}

/// Sync ArnsFS to disk only if there are unsaved changes in RAM (used by `autosave` service).
pub fn sync_if_dirty() -> bool {
    if !DIRTY.load(Ordering::Relaxed) {
        return false;
    }
    let mut fs = FS.lock();
    save_to_disk_locked(&mut fs)
}

pub fn sync() -> bool {
    let mut fs = FS.lock();
    save_to_disk_locked(&mut fs)
}

#[inline]
fn is_dir_marker(k: &str) -> bool {
    k == ".dir" || k.ends_with("/.dir") || is_internal_meta(k)
}

pub fn list() -> Vec<(String, usize)> {
    let fs = FS.lock();
    fs.iter()
        .filter(|(k, _)| !is_dir_marker(k))
        .map(|(k, v)| (k.clone(), v.len()))
        .collect()
}

/// Returns `(used_bytes, max_disk_bytes, file_count)`.
pub fn disk_usage() -> (usize, usize, usize) {
    let fs = FS.lock();
    let mut used = 16usize;
    let mut count = 0usize;
    for (name, data) in fs.iter() {
        used += 2 + name.len() + 4 + data.len();
        if !is_dir_marker(name) {
            count += 1;
        }
    }
    (used, MAX_DISK_BYTES, count)
}

/// Returns the byte length of a file without reading its contents into RAM.
pub fn file_size(name: &str) -> Option<usize> {
    let fs = FS.lock();
    fs.get(name).map(|b| b.len())
}

/// Read a specific byte range `[offset .. offset + len]` of a file without loading the whole file into RAM.
pub fn read_slice(name: &str, offset: usize, len: usize) -> Option<Vec<u8>> {
    let disk_loc: Option<(u64, usize)> = {
        let fs = FS.lock();
        let entry = fs.get(name)?;
        let total = entry.len();
        if offset >= total {
            return Some(Vec::new());
        }
        let take = len.min(total - offset);
        match entry {
            FileBacking::InRam(v) => return Some(v[offset..offset + take].to_vec()),
            FileBacking::InRamChunks { chunks, .. } => {
                let mut out = Vec::with_capacity(take);
                let mut pos = 0usize;
                let end = offset + take;
                for ch in chunks {
                    let ch_end = pos + ch.len();
                    if ch_end > offset && pos < end {
                        let s = offset.saturating_sub(pos);
                        let e = end.min(ch_end) - pos;
                        out.extend_from_slice(&ch[s..e]);
                    }
                    pos = ch_end;
                    if pos >= end {
                        break;
                    }
                }
                return Some(out);
            }
            FileBacking::OnDisk { data_offset, .. } => Some((*data_offset + offset as u64, take)),
        }
    };
    let (disk_off, take) = disk_loc?;
    let backend = *BACKEND.lock();
    let mut buf = vec![0u8; take];
    if read_range(backend, disk_off, &mut buf) {
        Some(buf)
    } else {
        None
    }
}

/// Read a file on demand: returns RAM copy if modified, or streams directly from `arns_disk.img` via AHCI DMA!
pub fn read(name: &str) -> Option<Vec<u8>> {
    let disk_loc: Option<(u64, usize)> = {
        let fs = FS.lock();
        match fs.get(name)? {
            FileBacking::InRam(v) => return Some(v.clone()),
            FileBacking::InRamChunks { chunks, len } => {
                let mut out = Vec::with_capacity(*len);
                for ch in chunks {
                    out.extend_from_slice(ch);
                }
                return Some(out);
            }
            FileBacking::OnDisk { data_offset, len, .. } => Some((*data_offset, *len)),
        }
    };
    let (offset, len) = disk_loc?;
    let backend = *BACKEND.lock();
    let mut buf: Vec<u8> = Vec::new();
    if buf.try_reserve_exact(len).is_err() {
        return None;
    }
    buf.resize(len, 0);
    if read_range(backend, offset, &mut buf) {
        Some(buf)
    } else {
        None
    }
}

pub fn write(name: &str, data: &[u8]) {
    stamp_now(name);
    let mut fs = FS.lock();
    fs.insert(name.to_string(), FileBacking::InRam(data.to_vec()));
    let _ = save_to_disk_locked(&mut fs);
}

pub fn append(name: &str, data: &[u8]) {
    let mut existing = read(name).unwrap_or_default();
    if !existing.is_empty() && !existing.ends_with(b"\n") {
        existing.push(b'\n');
    }
    existing.extend_from_slice(data);
    stamp_now(name);
    let mut fs = FS.lock();
    fs.insert(name.to_string(), FileBacking::InRam(existing));
    let _ = save_to_disk_locked(&mut fs);
}

pub fn touch(name: &str) {
    stamp_now(name);
    let mut fs = FS.lock();
    if !fs.contains_key(name) {
        fs.insert(name.to_string(), FileBacking::InRam(Vec::new()));
        let _ = save_to_disk_locked(&mut fs);
    } else {
        mark_dirty();
    }
}

pub fn remove(name: &str) -> bool {
    let mut fs = FS.lock();
    let removed = fs.remove(name).is_some();
    if removed {
        MTIMES.lock().remove(name.trim_matches('/'));
        MTIMES_DIRTY.store(true, Ordering::Relaxed);
        let _ = save_to_disk_locked(&mut fs);
    }
    removed
}

/// Remove multiple files in a single batch and sync to disk once.
pub fn remove_many(names: &[String]) -> usize {
    let mut fs = FS.lock();
    let mut count = 0usize;
    for name in names {
        if fs.remove(name).is_some() {
            count += 1;
        }
    }
    if count > 0 {
        let _ = save_to_disk_locked(&mut fs);
    }
    count
}

/// Insert a file into RAM immediately without blocking on a disk flush.
/// `autosave` automatically flushes 3s after the last write.
pub fn write_nosync(name: &str, data: Vec<u8>) {
    stamp_now(name);
    let mut fs = FS.lock();
    fs.insert(name.to_string(), FileBacking::InRam(data));
    mark_dirty();
}

/// Zero-copy chunked insert for huge FTP uploads (avoids doubling RAM at end of transfer!).
pub fn write_chunks_nosync(name: &str, chunks: Vec<Vec<u8>>, total_len: usize) {
    stamp_now(name);
    let mut fs = FS.lock();
    fs.insert(name.to_string(), FileBacking::InRamChunks { chunks, len: total_len });
    mark_dirty();
}

/// Rename a file in RAM without blocking on disk flush.
pub fn rename_nosync(old: &str, new: &str) -> bool {
    let mut fs = FS.lock();
    if let Some(mut entry) = fs.remove(old) {
        if let FileBacking::OnDisk { ref mut disk_name_matches, .. } = entry {
            *disk_name_matches = false;
        }
        fs.insert(new.to_string(), entry);
        let mut mt = MTIMES.lock();
        if let Some(ts) = mt.remove(old.trim_matches('/')) {
            mt.insert(new.trim_matches('/').to_string(), ts);
            MTIMES_DIRTY.store(true, Ordering::Relaxed);
        }
        mark_dirty();
        true
    } else {
        false
    }
}

/// Resolve an ArnsFS path relative to `cwd` (empty string `""` = root `/`).
pub fn normalize_path(cwd: &str, input: &str) -> String {
    let raw = if input.starts_with('/') {
        input.to_string()
    } else if cwd.is_empty() {
        input.to_string()
    } else {
        alloc::format!("{}/{}", cwd.trim_matches('/'), input)
    };
    let mut parts: Vec<&str> = Vec::new();
    for seg in raw.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

/// Returns `true` if `path` is root (`""`) or an existing ArnsFS directory.
pub fn is_dir(path: &str) -> bool {
    let clean = path.trim_matches('/');
    if clean.is_empty() {
        return true;
    }
    let prefix = alloc::format!("{}/", clean);
    let fs = FS.lock();
    fs.keys().any(|k| k.starts_with(&prefix))
}

/// Create an ArnsFS directory (and any parent directories implicitly).
pub fn mkdir(path: &str) -> bool {
    let clean = path.trim_matches('/');
    if clean.is_empty() {
        return false;
    }
    let marker = alloc::format!("{}/.dir", clean);
    let mut fs = FS.lock();
    if fs.contains_key(clean) {
        return false;
    }
    fs.entry(marker).or_insert_with(|| FileBacking::InRam(Vec::new()));
    let _ = save_to_disk_locked(&mut fs);
    true
}

/// Remove an empty ArnsFS directory.
pub fn rmdir(path: &str) -> Result<(), &'static str> {
    let clean = path.trim_matches('/');
    if clean.is_empty() {
        return Err("Cannot remove root directory.");
    }
    let prefix = alloc::format!("{}/", clean);
    let marker = alloc::format!("{}/.dir", clean);
    let mut fs = FS.lock();
    let mut found_any = false;
    for k in fs.keys() {
        if k.starts_with(&prefix) {
            found_any = true;
            if k != &marker {
                return Err("Directory not empty.");
            }
        }
    }
    if !found_any {
        return Err("Directory not found.");
    }
    fs.remove(&marker);
    let _ = save_to_disk_locked(&mut fs);
    Ok(())
}

/// Recursively remove a directory and all nested files/subdirectories under `path`.
pub fn remove_recursive(path: &str) -> Result<usize, &'static str> {
    let clean = path.trim_matches('/');
    if clean.is_empty() {
        return Err("Cannot remove root directory.");
    }
    let prefix = alloc::format!("{}/", clean);
    let mut fs = FS.lock();
    let mut to_del = Vec::new();
    if fs.contains_key(clean) {
        to_del.push(String::from(clean));
    }
    for k in fs.keys() {
        if k.starts_with(&prefix) {
            to_del.push(k.clone());
        }
    }
    if to_del.is_empty() {
        return Err("Path not found.");
    }
    let mut count = 0usize;
    for k in &to_del {
        if fs.remove(k).is_some() && !k.ends_with("/.dir") {
            count += 1;
        }
    }
    let _ = save_to_disk_locked(&mut fs);
    Ok(count)
}

/// List immediate children of `dir` (`""` = root).
/// Returns `(name, size, is_dir)` sorted with directories first, then files.
pub fn list_dir(dir: &str) -> Vec<(String, usize, bool)> {
    let clean = dir.trim_matches('/');
    let prefix = if clean.is_empty() {
        String::new()
    } else {
        alloc::format!("{}/", clean)
    };
    let fs = FS.lock();
    let mut dirs: BTreeMap<String, ()> = BTreeMap::new();
    let mut files: Vec<(String, usize, bool)> = Vec::new();

    for (k, v) in fs.iter() {
        let rest = if prefix.is_empty() {
            k.as_str()
        } else if let Some(r) = k.strip_prefix(&prefix) {
            r
        } else {
            continue;
        };
        if let Some((sub_dir, _)) = rest.split_once('/') {
            if !sub_dir.is_empty() {
                dirs.insert(sub_dir.to_string(), ());
            }
        } else if !rest.is_empty() && rest != ".dir" && !is_internal_meta(rest) {
            files.push((rest.to_string(), v.len(), false));
        }
    }

    let mut out: Vec<(String, usize, bool)> = dirs
        .into_keys()
        .map(|d| (d, 0, true))
        .collect();
    out.extend(files);
    out
}

/// Move/rename a single file or entire directory tree on ArnsFS, syncing once.
pub fn mv(src: &str, dst: &str) -> bool {
    let s = src.trim_matches('/');
    let d = dst.trim_matches('/');
    if s.is_empty() || d.is_empty() || s == d {
        return false;
    }
    let mut fs = FS.lock();
    if let Some(mut entry) = fs.remove(s) {
        if let FileBacking::OnDisk { ref mut disk_name_matches, .. } = entry {
            *disk_name_matches = false;
        }
        fs.insert(d.to_string(), entry);
        let _ = save_to_disk_locked(&mut fs);
        return true;
    }
    let s_pref = alloc::format!("{}/", s);
    let keys: Vec<String> = fs
        .keys()
        .filter(|k| k.starts_with(&s_pref))
        .cloned()
        .collect();
    if keys.is_empty() {
        return false;
    }
    for k in keys {
        if let Some(mut val) = fs.remove(&k) {
            if let FileBacking::OnDisk { ref mut disk_name_matches, .. } = val {
                *disk_name_matches = false;
            }
            let suffix = &k[s_pref.len()..];
            let new_k = alloc::format!("{}/{}", d, suffix);
            fs.insert(new_k, val);
        }
    }
    let _ = save_to_disk_locked(&mut fs);
    true
}

/// Batch move multiple files `(src, dst)` with a single disk sync.
pub fn mv_many(pairs: &[(String, String)]) -> usize {
    let mut fs = FS.lock();
    let mut moved = 0usize;
    for (s, d) in pairs {
        if s == d {
            continue;
        }
        if let Some(mut entry) = fs.remove(s) {
            if let FileBacking::OnDisk { ref mut disk_name_matches, .. } = entry {
                *disk_name_matches = false;
            }
            fs.insert(d.clone(), entry);
            moved += 1;
        }
    }
    if moved > 0 {
        let _ = save_to_disk_locked(&mut fs);
    }
    moved
}
