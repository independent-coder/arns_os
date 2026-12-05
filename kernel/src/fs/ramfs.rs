use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use spin::Mutex;

use crate::{ahci, ata};

const MAGIC: &[u8; 8] = b"ARNSFS01";
pub const MAX_DISK_BYTES: usize = 1024 * 1024 * 1024; // 1 GiB

#[derive(Clone, Copy, PartialEq, Eq)]
enum DiskBackend {
    None,
    Ahci(usize),
    AtaSlave,
}

static FS: Mutex<BTreeMap<String, Vec<u8>>> = Mutex::new(BTreeMap::new());
static BACKEND: Mutex<DiskBackend> = Mutex::new(DiskBackend::None);
static PERSISTENT: AtomicBool = AtomicBool::new(false);

pub fn is_locked() -> bool {
    FS.is_locked() || BACKEND.is_locked()
}

pub fn is_persistent() -> bool {
    PERSISTENT.load(Ordering::Relaxed)
}

pub fn backend_name() -> &'static str {
    match *BACKEND.lock() {
        DiskBackend::Ahci(_) => "AHCI SATA DMA",
        DiskBackend::AtaSlave => "ATA PIO Slave",
        DiskBackend::None => "RAM Only",
    }
}

pub fn ahci_drive_index() -> Option<usize> {
    match *BACKEND.lock() {
        DiskBackend::Ahci(idx) => Some(idx),
        _ => None,
    }
}

fn read_sec(backend: DiskBackend, lba: u32, buf: &mut [u8; 512]) -> bool {
    match backend {
        DiskBackend::Ahci(idx) => ahci::read_sector(idx, lba as u64, buf),
        DiskBackend::AtaSlave => ata::read_sector(lba, buf),
        DiskBackend::None => false,
    }
}

fn write_sec(backend: DiskBackend, lba: u32, buf: &[u8; 512]) -> bool {
    match backend {
        DiskBackend::Ahci(idx) => ahci::write_sector(idx, lba as u64, buf),
        DiskBackend::AtaSlave => ata::write_sector(lba, buf),
        DiskBackend::None => false,
    }
}

fn detect_arnsfs_backend() -> Option<(DiskBackend, [u8; 512])> {
    // 1. Check all discovered AHCI SATA drives first (read-only sector 0 check for ARNSFS01)
    for d in ahci::list_drives() {
        if d.is_atapi {
            continue;
        }
        let mut sec0 = [0u8; 512];
        if ahci::read_sector(d.index, 0, &mut sec0) && &sec0[0..8] == MAGIC {
            return Some((DiskBackend::Ahci(d.index), sec0));
        }
    }

    // 2. Fallback to legacy ATA PIO Primary Slave
    if ata::probe_slave() {
        let mut sec0 = [0u8; 512];
        if ata::read_sector(0, &mut sec0) && &sec0[0..8] == MAGIC {
            return Some((DiskBackend::AtaSlave, sec0));
        }
    }

    None
}

fn load_from_disk(fs: &mut BTreeMap<String, Vec<u8>>) -> bool {
    let Some((backend, sec0)) = detect_arnsfs_backend() else {
        return false;
    };

    *BACKEND.lock() = backend;

    let total_len = u32::from_le_bytes([sec0[8], sec0[9], sec0[10], sec0[11]]) as usize;
    let file_count = u32::from_le_bytes([sec0[12], sec0[13], sec0[14], sec0[15]]) as usize;

    if file_count == 0 || total_len < 16 || total_len > MAX_DISK_BYTES {
        // Valid empty ArnsFS disk -> keep starter defaults and mark persistent
        return true;
    }

    // Stream directly from AHCI/ATA through a fixed 4 KiB stack buffer (0 giant `raw` Vec!)
    struct DiskReader {
        backend: DiskBackend,
        total_sectors: usize,
        next_lba: usize,
        buf: Vec<u8>,
        pos: usize,
        len: usize,
        bytes_read: usize,
        total_len: usize,
    }

    impl DiskReader {
        fn read_exact(&mut self, mut dst: &mut [u8]) -> bool {
            if self.bytes_read + dst.len() > self.total_len {
                return false;
            }
            while !dst.is_empty() {
                if self.pos == self.len {
                    if self.next_lba >= self.total_sectors {
                        return false;
                    }
                    let rem = self.total_sectors - self.next_lba;
                    match self.backend {
                        DiskBackend::Ahci(idx) => {
                            let chunk = rem.min(ahci::MAX_BURST_SECTORS);
                            if !ahci::read_sectors(
                                idx,
                                self.next_lba as u64,
                                chunk,
                                &mut self.buf[..chunk * 512],
                            ) {
                                return false;
                            }
                            self.next_lba += chunk;
                            self.pos = 0;
                            self.len = chunk * 512;
                        }
                        _ => {
                            let mut sec = [0u8; 512];
                            if !read_sec(self.backend, self.next_lba as u32, &mut sec) {
                                return false;
                            }
                            self.buf[..512].copy_from_slice(&sec);
                            self.next_lba += 1;
                            self.pos = 0;
                            self.len = 512;
                        }
                    }
                }
                let avail = self.len - self.pos;
                let take = dst.len().min(avail);
                dst[..take].copy_from_slice(&self.buf[self.pos..self.pos + take]);
                self.pos += take;
                self.bytes_read += take;
                dst = &mut dst[take..];
            }
            true
        }
    }

    let total_sectors = (total_len + 511) / 512;
    let mut reader = DiskReader {
        backend,
        total_sectors,
        next_lba: 1,
        buf: vec![0u8; ahci::MAX_BURST_SECTORS * 512],
        pos: 16,
        len: 512,
        bytes_read: 16,
        total_len,
    };
    reader.buf[..512].copy_from_slice(&sec0);

    for _ in 0..file_count {
        let mut nlen_b = [0u8; 2];
        if !reader.read_exact(&mut nlen_b) {
            break;
        }
        let name_len = u16::from_le_bytes(nlen_b) as usize;
        let mut name_buf = vec![0u8; name_len];
        if !reader.read_exact(&mut name_buf) {
            break;
        }
        let name = core::str::from_utf8(&name_buf).unwrap_or("").to_string();

        let mut dlen_b = [0u8; 4];
        if !reader.read_exact(&mut dlen_b) {
            break;
        }
        let data_len = u32::from_le_bytes(dlen_b) as usize;
        let mut data = vec![0u8; data_len];
        if !reader.read_exact(&mut data) {
            break;
        }
        if !name.is_empty() {
            fs.insert(name, data);
        }
    }

    true
}

fn save_to_disk_locked(fs: &BTreeMap<String, Vec<u8>>) -> bool {
    if !is_persistent() {
        return false;
    }
    let backend = *BACKEND.lock();
    if backend == DiskBackend::None {
        return false;
    }

    // Pass 1: compute exact total_len and included file_count (0 heap allocation!)
    let mut total_len: usize = 16;
    let mut file_count: u32 = 0;
    for (name, data) in fs.iter() {
        let nlen = name.len().min(u16::MAX as usize);
        let entry_len = 2 + nlen + 4 + data.len();
        if total_len + entry_len > MAX_DISK_BYTES {
            break;
        }
        total_len += entry_len;
        file_count += 1;
    }

    // Pass 2: stream directly to AHCI/ATA through a 64 KiB burst buffer (128 sectors/DMA!)
    const CHUNK_CAP: usize = ahci::MAX_BURST_SECTORS * 512;
    let mut chunk = vec![0u8; CHUNK_CAP];
    let mut chunk_pos: usize = 0;
    let mut lba: u32 = 0;

    let flush_chunk = |buf: &mut [u8], pos: &mut usize, cur_lba: &mut u32| -> bool {
        if *pos == 0 {
            return true;
        }
        let sectors = (*pos + 511) / 512;
        for b in &mut buf[*pos..sectors * 512] {
            *b = 0;
        }
        let ok = match backend {
            DiskBackend::Ahci(idx) => {
                ahci::write_sectors(idx, *cur_lba as u64, sectors, &buf[..sectors * 512])
            }
            _ => {
                let mut all_ok = true;
                for i in 0..sectors {
                    let mut sec = [0u8; 512];
                    sec.copy_from_slice(&buf[i * 512..(i + 1) * 512]);
                    if !write_sec(backend, *cur_lba + i as u32, &sec) {
                        all_ok = false;
                        break;
                    }
                }
                all_ok
            }
        };
        *cur_lba += sectors as u32;
        *pos = 0;
        ok
    };

    let push_bytes = |mut src: &[u8],
                      buf: &mut [u8],
                      pos: &mut usize,
                      cur_lba: &mut u32|
     -> bool {
        while !src.is_empty() {
            let space = CHUNK_CAP - *pos;
            let take = src.len().min(space);
            buf[*pos..*pos + take].copy_from_slice(&src[..take]);
            *pos += take;
            src = &src[take..];
            if *pos == CHUNK_CAP && !flush_chunk(buf, pos, cur_lba) {
                return false;
            }
        }
        true
    };

    if !push_bytes(MAGIC, &mut chunk, &mut chunk_pos, &mut lba)
        || !push_bytes(&(total_len as u32).to_le_bytes(), &mut chunk, &mut chunk_pos, &mut lba)
        || !push_bytes(&file_count.to_le_bytes(), &mut chunk, &mut chunk_pos, &mut lba)
    {
        return false;
    }

    let mut written_files: u32 = 0;
    for (name, data) in fs.iter() {
        if written_files >= file_count {
            break;
        }
        let nb = name.as_bytes();
        let nlen = nb.len().min(u16::MAX as usize);
        if !push_bytes(&(nlen as u16).to_le_bytes(), &mut chunk, &mut chunk_pos, &mut lba)
            || !push_bytes(&nb[..nlen], &mut chunk, &mut chunk_pos, &mut lba)
            || !push_bytes(&(data.len() as u32).to_le_bytes(), &mut chunk, &mut chunk_pos, &mut lba)
            || !push_bytes(data, &mut chunk, &mut chunk_pos, &mut lba)
        {
            return false;
        }
        written_files += 1;
    }

    flush_chunk(&mut chunk, &mut chunk_pos, &mut lba)
}

pub fn init() {
    let mut fs = FS.lock();
    fs.insert(
        "readme.txt".to_string(),
        b"Welcome to ArnsOS filesystem!\nCommands: ls, cat, write, append, touch, rm, edit, run, sync\nTry: run demo.as  or  cat script_doc.txt\n".to_vec(),
    );
    fs.insert(
        "demo.as".to_string(),
        b"# ArnsScript Demo!\nlet name = \"ArnsOS\"\nprint \"Hello from \" name \"!\"\n\nlet sum = 0\nfor i = 1 to 10\n    let sum = sum + i\nend\nprint \"Sum 1..10 = \" sum\n\nif sum == 55\n    print \"Math works! Playing chime...\"\n    beep 523 80\n    sleep 6\n    beep 659 80\n    sleep 6\n    beep 784 120\nend\n".to_vec(),
    );
    fs.insert(
        "tax.as".to_string(),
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
    );
    fs.insert(
        "script_doc.txt".to_string(),
        b"=== ArnsScript Reference (run <file.as>) ===\n\n\
# Comments start with #\n\n\
1. Variables (f64 & String):\n\
   let x = 42\n\
   let msg = \"Hello\"\n\
   let x = x * 2 + 1\n\n\
2. Printing:\n\
   print \"Value is: \" x\n\n\
3. Conditions (== != < <= > >=):\n\
   if x > 10\n\
       print \"Big!\"\n\
   else\n\
       print \"Small\"\n\
   end\n\n\
4. Loops:\n\
   for i = 1 to 5\n\
       print \"i = \" i\n\
   end\n\n\
   while x > 0\n\
       let x = x - 1\n\
   end\n\n\
5. Functions & Escapes:\n\
   fn chime\n\
       beep 660 80\n\
   end\n\
   call chime\n\
   print \"Line 1\\nLine 2\"\n\n\
6. Builtins:\n\
   rand(1, 100)       - Random integer in [min..=max] (or rand(n) in 0..n)\n\
   input x \"Prompt: \" - Read user input (number or string)\n\
   beep <hz> <ms>     - Play PC speaker tone\n\
   sleep <ticks>      - Pause (60 ticks = 1 sec)\n\
   clear              - Clear screen\n\n\
7. Networking, Files & Media:\n\
   dhcp                     - Acquire IP/GW/DNS via DHCP\n\
   dns ip \"github.com\"      - Resolve domain into variable\n\
   ping \"10.0.2.2\"          - Send ICMP ping\n\
   fetch body \"https://...\" - HTTP/HTTPS (TLS 1.3) GET into variable\n\
   download \"https://...\" \"f\" - Download URL to ArnsFS file\n\
   read txt \"file.txt\"      - Read file into variable\n\
   write \"out.txt\" txt      - Write text to file\n\
   view \"img.jpg\"           - Open image in ArnsView HD\n".to_vec(),
    );

    if load_from_disk(&mut fs) {
        PERSISTENT.store(true, Ordering::Relaxed);
    }
}

pub fn sync() -> bool {
    let fs = FS.lock();
    save_to_disk_locked(&fs)
}

#[inline]
fn is_dir_marker(k: &str) -> bool {
    k == ".dir" || k.ends_with("/.dir")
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

pub fn read(name: &str) -> Option<Vec<u8>> {
    let fs = FS.lock();
    fs.get(name).cloned()
}

pub fn write(name: &str, data: &[u8]) {
    let mut fs = FS.lock();
    fs.insert(name.to_string(), data.to_vec());
    let _ = save_to_disk_locked(&fs);
}

pub fn append(name: &str, data: &[u8]) {
    let mut fs = FS.lock();
    let entry = fs.entry(name.to_string()).or_default();
    if !entry.is_empty() && !entry.ends_with(b"\n") {
        entry.push(b'\n');
    }
    entry.extend_from_slice(data);
    let _ = save_to_disk_locked(&fs);
}

pub fn touch(name: &str) {
    let mut fs = FS.lock();
    fs.entry(name.to_string()).or_default();
    let _ = save_to_disk_locked(&fs);
}

pub fn remove(name: &str) -> bool {
    let mut fs = FS.lock();
    let removed = fs.remove(name).is_some();
    if removed {
        let _ = save_to_disk_locked(&fs);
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
        let _ = save_to_disk_locked(&fs);
    }
    count
}

/// Insert a file into RAM immediately without blocking on a full AHCI disk flush.
/// Caller should call `ramfs::sync()` when a batch/session finishes.
pub fn write_nosync(name: &str, data: Vec<u8>) {
    let mut fs = FS.lock();
    fs.insert(name.to_string(), data);
}

/// Zero-copy rename inside RAM without blocking on disk flush.
pub fn rename_nosync(old: &str, new: &str) -> bool {
    let mut fs = FS.lock();
    if let Some(data) = fs.remove(old) {
        fs.insert(new.to_string(), data);
        true
    } else {
        false
    }
}

/// Resolve an ArnsFS path relative to `cwd` (empty string `""` = root `/`).
/// Returns a normalized path with no leading or trailing slashes (e.g. `"photos/img.jpg"` or `""`).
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
        return false; // A regular file with this exact name exists
    }
    fs.entry(marker).or_default();
    let _ = save_to_disk_locked(&fs);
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
    let _ = save_to_disk_locked(&fs);
    Ok(())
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
        } else if !rest.is_empty() && rest != ".dir" {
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
    if let Some(data) = fs.remove(s) {
        fs.insert(d.to_string(), data);
        let _ = save_to_disk_locked(&fs);
        return true;
    }
    // Check if moving a directory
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
        if let Some(val) = fs.remove(&k) {
            let suffix = &k[s_pref.len()..];
            let new_k = alloc::format!("{}/{}", d, suffix);
            fs.insert(new_k, val);
        }
    }
    let _ = save_to_disk_locked(&fs);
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
        if let Some(data) = fs.remove(s) {
            fs.insert(d.clone(), data);
            moved += 1;
        }
    }
    if moved > 0 {
        let _ = save_to_disk_locked(&fs);
    }
    moved
}
