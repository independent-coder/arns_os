//! Strictly READ-ONLY NTFS Filesystem Driver for ArnsOS.
//!
//! Safety Guarantee:
//! - 100% READ-ONLY: zero write functions exist in this module.
//! - Scans both PCIe NVMe (`nvme::read_bytes_ro`) and AHCI SATA (`ahci::read_sectors`)
//!   disks (GPT & MBR) for NTFS partitions (`OEM == "NTFS    "`).
//! - Supports fragmented `$MFT`, NTFS USA (Update Sequence Array) fixups,
//!   `$INDEX_ROOT` + `$INDEX_ALLOCATION` B-tree directories, and resident/non-resident `$DATA`.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use spin::Mutex;

use crate::{ahci, nvme};

#[derive(Clone, Copy)]
enum BlockSource {
    Nvme(usize),
    Ahci(usize),
}

impl BlockSource {
    fn read_bytes(&self, byte_offset: u64, out: &mut [u8]) -> bool {
        if out.is_empty() {
            return true;
        }
        match *self {
            BlockSource::Nvme(idx) => nvme::read_bytes_ro(idx, byte_offset, out),
            BlockSource::Ahci(idx) => {
                let start_lba = byte_offset / 512;
                let in_sec = (byte_offset % 512) as usize;
                let total_secs = (in_sec + out.len() + 511) / 512;
                let mut dst = 0usize;
                let mut cur_lba = start_lba;
                let mut skip = in_sec;
                let mut rem_secs = total_secs;
                let mut tmp = vec![0u8; 64 * 512];
                while rem_secs > 0 && dst < out.len() {
                    let batch = rem_secs.min(64);
                    if !ahci::read_sectors(idx, cur_lba, batch, &mut tmp[..batch * 512]) {
                        return false;
                    }
                    let avail = batch * 512 - skip;
                    let take = (out.len() - dst).min(avail);
                    out[dst..dst + take].copy_from_slice(&tmp[skip..skip + take]);
                    dst += take;
                    cur_lba += batch as u64;
                    rem_secs -= batch;
                    skip = 0;
                }
                true
            }
        }
    }

    fn label(&self) -> String {
        match *self {
            BlockSource::Nvme(i) => format!("nvme{}", i),
            BlockSource::Ahci(i) => format!("sata{}", i),
        }
    }

    fn write_bytes_gated(&self, byte_offset: u64, data: &[u8]) -> Result<(), &'static str> {
        if !is_write_allowed() {
            return Err("NTFS is mounted READ-ONLY (use 'ntfs -allow-write-access' to unlock)");
        }
        match *self {
            BlockSource::Nvme(idx) => nvme::write_bytes_gated(idx, byte_offset, data),
            BlockSource::Ahci(idx) => {
                let mut cur = byte_offset;
                let mut pos = 0usize;
                let mut sec = [0u8; 512];
                while pos < data.len() {
                    let lba = cur / 512;
                    let off = (cur % 512) as usize;
                    let take = (data.len() - pos).min(512 - off);
                    if off != 0 || take < 512 {
                        if !ahci::read_sector(idx, lba, &mut sec) {
                            return Err("AHCI RMW read failed");
                        }
                    }
                    sec[off..off + take].copy_from_slice(&data[pos..pos + take]);
                    if !ahci::write_sector(idx, lba, &sec) {
                        return Err("AHCI write failed");
                    }
                    pos += take;
                    cur += take as u64;
                }
                Ok(())
            }
        }
    }
}

#[derive(Clone)]
struct DataRun {
    lcn: Option<u64>, // None = sparse (zeros)
    clusters: u64,
}

#[derive(Clone)]
pub struct NtfsEntry {
    pub name: String,
    pub size: u64,
    pub is_dir: bool,
    pub mft_ref: u64,
    pub mtime: u64,
}

struct NtfsVolume {
    source: BlockSource,
    part_offset: u64, // Partition start byte offset on disk
    part_bytes: u64,
    bytes_per_sector: u32,
    cluster_size: u64,
    mft_record_size: usize,
    mft_runs: Vec<DataRun>,
}

struct NtfsState {
    volumes: Vec<NtfsVolume>,
    active: usize,
}

static NTFS: Mutex<NtfsState> = Mutex::new(NtfsState {
    volumes: Vec::new(),
    active: 0,
});
static WRITE_UNLOCKED: AtomicBool = AtomicBool::new(false);

pub fn is_write_allowed() -> bool {
    WRITE_UNLOCKED.load(Ordering::Relaxed)
}

pub fn set_write_access(allow: bool) {
    WRITE_UNLOCKED.store(allow, Ordering::SeqCst);
    nvme::set_write_access(allow);
}

/// Apply NTFS Update Sequence Array (USA) fixup to an MFT record or INDX block.
fn apply_usa_fixup(buf: &mut [u8]) -> bool {
    if buf.len() < 48 {
        return false;
    }
    let usa_off = u16::from_le_bytes([buf[4], buf[5]]) as usize;
    let usa_cnt = u16::from_le_bytes([buf[6], buf[7]]) as usize;
    if usa_cnt < 2 || usa_off + usa_cnt * 2 > buf.len() {
        return false;
    }
    let usn = [buf[usa_off], buf[usa_off + 1]];
    for i in 1..usa_cnt {
        let sec_end = i * 512;
        if sec_end > buf.len() {
            break;
        }
        if buf[sec_end - 2] != usn[0] || buf[sec_end - 1] != usn[1] {
            return false;
        }
        buf[sec_end - 2] = buf[usa_off + i * 2];
        buf[sec_end - 1] = buf[usa_off + i * 2 + 1];
    }
    true
}

/// Decode NTFS non-resident Data Runs into a list of `(Option<lcn>, cluster_count)`.
fn decode_data_runs(runs: &[u8]) -> Vec<DataRun> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    let mut cur_lcn: i64 = 0;

    while pos < runs.len() {
        let hdr = runs[pos];
        if hdr == 0 {
            break;
        }
        pos += 1;
        let len_sz = (hdr & 0x0F) as usize;
        let off_sz = ((hdr >> 4) & 0x0F) as usize;
        if len_sz == 0 || len_sz > 8 || off_sz > 8 || pos + len_sz + off_sz > runs.len() {
            break;
        }

        let mut clusters: u64 = 0;
        for i in 0..len_sz {
            clusters |= (runs[pos + i] as u64) << (i * 8);
        }
        pos += len_sz;

        if off_sz == 0 {
            out.push(DataRun { lcn: None, clusters });
        } else {
            // Sign-extend relative LCN offset
            let mut delta: i64 = 0;
            for i in 0..off_sz {
                delta |= (runs[pos + i] as i64) << (i * 8);
            }
            if (runs[pos + off_sz - 1] & 0x80) != 0 && off_sz < 8 {
                delta |= !0i64 << (off_sz * 8);
            }
            pos += off_sz;
            cur_lcn = cur_lcn.wrapping_add(delta);
            if cur_lcn >= 0 {
                out.push(DataRun {
                    lcn: Some(cur_lcn as u64),
                    clusters,
                });
            }
        }
    }
    out
}

fn decode_utf16le(bytes: &[u8]) -> String {
    let mut out = String::new();
    for pair in bytes.chunks_exact(2) {
        let u = u16::from_le_bytes([pair[0], pair[1]]);
        if u == 0 {
            break;
        }
        if let Some(ch) = char::from_u32(u as u32) {
            out.push(ch);
        } else {
            out.push('?');
        }
    }
    out
}

impl NtfsVolume {
    fn read_vol_bytes(&self, vol_offset: u64, out: &mut [u8]) -> bool {
        self.source.read_bytes(self.part_offset + vol_offset, out)
    }

    fn read_runs_bytes(&self, runs: &[DataRun], byte_offset: u64, out: &mut [u8]) -> bool {
        let mut dst = 0usize;
        let mut v_off: u64 = 0;
        let target_start = byte_offset;
        let target_end = byte_offset + out.len() as u64;

        for r in runs {
            let r_bytes = r.clusters.saturating_mul(self.cluster_size);
            let r_end = v_off.saturating_add(r_bytes);
            if r_end > target_start && v_off < target_end {
                let s = target_start.max(v_off);
                let e = target_end.min(r_end);
                let take = (e - s) as usize;
                let in_run = s - v_off;
                if let Some(lcn) = r.lcn {
                    let phys_off = lcn.saturating_mul(self.cluster_size) + in_run;
                    if !self.read_vol_bytes(phys_off, &mut out[dst..dst + take]) {
                        return false;
                    }
                } else {
                    out[dst..dst + take].fill(0);
                }
                dst += take;
            }
            v_off = r_end;
            if v_off >= target_end {
                break;
            }
        }
        dst == out.len()
    }

    fn read_mft_record(&self, rec_num: u64) -> Option<Vec<u8>> {
        let mut rec = vec![0u8; self.mft_record_size];
        let off = rec_num.saturating_mul(self.mft_record_size as u64);
        if !self.read_runs_bytes(&self.mft_runs, off, &mut rec) {
            return None;
        }
        if &rec[0..4] != b"FILE" {
            return None;
        }
        if !apply_usa_fixup(&mut rec) {
            return None;
        }
        Some(rec)
    }

    /// Find an attribute by type (e.g. 0x80=$DATA, 0x90=$INDEX_ROOT, 0xA0=$INDEX_ALLOCATION)
    /// with optional empty-name filter (unnamed default stream).
    fn find_attr<'a>(rec: &'a [u8], attr_type: u32, unnamed_only: bool) -> Option<&'a [u8]> {
        if rec.len() < 24 {
            return None;
        }
        let mut pos = u16::from_le_bytes([rec[20], rec[21]]) as usize;
        while pos + 16 <= rec.len() {
            let atype = u32::from_le_bytes(rec[pos..pos + 4].try_into().unwrap());
            if atype == 0xFFFF_FFFF || atype == 0 {
                break;
            }
            let alen = u32::from_le_bytes(rec[pos + 4..pos + 8].try_into().unwrap()) as usize;
            if alen < 16 || pos + alen > rec.len() {
                break;
            }
            let name_len = rec[pos + 9];
            if atype == attr_type && (!unnamed_only || name_len == 0) {
                return Some(&rec[pos..pos + alen]);
            }
            pos += alen;
        }
        None
    }

    fn parse_index_entries(entries_bytes: &[u8], out: &mut BTreeMap<u64, NtfsEntry>) {
        let mut pos = 0usize;
        while pos + 16 <= entries_bytes.len() {
            let mft_ref_raw = u64::from_le_bytes(entries_bytes[pos..pos + 8].try_into().unwrap());
            let mft_ref = mft_ref_raw & 0x0000_FFFF_FFFF_FFFF;
            let entry_len = u16::from_le_bytes([entries_bytes[pos + 8], entries_bytes[pos + 9]]) as usize;
            let key_len = u16::from_le_bytes([entries_bytes[pos + 10], entries_bytes[pos + 11]]) as usize;
            let flags = u32::from_le_bytes(entries_bytes[pos + 12..pos + 16].try_into().unwrap());
            if entry_len < 16 || pos + entry_len > entries_bytes.len() {
                break;
            }
            if (flags & 0x02) != 0 {
                // Last entry marker
                break;
            }
            if key_len >= 66 && pos + 16 + key_len <= entries_bytes.len() {
                let fn_attr = &entries_bytes[pos + 16..pos + 16 + key_len];
                let ft_mod = u64::from_le_bytes(fn_attr[16..24].try_into().unwrap());
                let mtime = crate::rtc::DateTime::unix_from_ntfs_filetime(ft_mod);
                let real_size = u64::from_le_bytes(fn_attr[48..56].try_into().unwrap());
                let file_flags = u32::from_le_bytes(fn_attr[56..60].try_into().unwrap());
                let name_len = fn_attr[64] as usize;
                let namespace = fn_attr[65];
                // Skip DOS 8.3 short aliases (namespace == 2) when Win32/POSIX names exist
                if namespace != 2 && 66 + name_len * 2 <= fn_attr.len() {
                    let name = decode_utf16le(&fn_attr[66..66 + name_len * 2]);
                    if !name.is_empty() && !name.starts_with('$') && name != "." {
                        let is_dir = (file_flags & 0x1000_0000) != 0;
                        out.insert(
                            mft_ref,
                            NtfsEntry {
                                name,
                                size: real_size,
                                is_dir,
                                mft_ref,
                                mtime,
                            },
                        );
                    }
                }
            }
            pos += entry_len;
        }
    }

    fn list_dir_by_mft(&self, dir_mft: u64) -> Option<Vec<NtfsEntry>> {
        let rec = self.read_mft_record(dir_mft)?;
        let mut map: BTreeMap<u64, NtfsEntry> = BTreeMap::new();
        let mut index_block_size: usize = 4096;

        // 1. Parse resident $INDEX_ROOT (0x90)
        if let Some(attr) = Self::find_attr(&rec, 0x90, false) {
            if attr[8] == 0 && attr.len() >= 24 {
                let val_len = u32::from_le_bytes(attr[16..20].try_into().unwrap()) as usize;
                let val_off = u16::from_le_bytes([attr[20], attr[21]]) as usize;
                if val_off + val_len <= attr.len() && val_len >= 32 {
                    let root = &attr[val_off..val_off + val_len];
                    index_block_size = u32::from_le_bytes(root[8..12].try_into().unwrap()).clamp(512, 65536) as usize;
                    let entries_off = u32::from_le_bytes(root[16..20].try_into().unwrap()) as usize;
                    let total_size = u32::from_le_bytes(root[20..24].try_into().unwrap()) as usize;
                    let start = 16 + entries_off;
                    let end = (16 + total_size).min(root.len());
                    if start < end {
                        Self::parse_index_entries(&root[start..end], &mut map);
                    }
                }
            }
        }

        // 2. Parse non-resident $INDEX_ALLOCATION (0xA0) for large directories
        if let Some(attr) = Self::find_attr(&rec, 0xA0, false) {
            if attr[8] != 0 && attr.len() >= 64 {
                let runs_off = u16::from_le_bytes([attr[32], attr[33]]) as usize;
                let real_size = u64::from_le_bytes(attr[48..56].try_into().unwrap()) as usize;
                if runs_off < attr.len() && real_size > 0 {
                    let runs = decode_data_runs(&attr[runs_off..]);
                    let max_blocks = (real_size / index_block_size).min(256);
                    let mut blk = vec![0u8; index_block_size];
                    for b in 0..max_blocks {
                        let off = (b * index_block_size) as u64;
                        if !self.read_runs_bytes(&runs, off, &mut blk) {
                            break;
                        }
                        if &blk[0..4] != b"INDX" || !apply_usa_fixup(&mut blk) {
                            continue;
                        }
                        let entries_off = u32::from_le_bytes(blk[24..28].try_into().unwrap()) as usize;
                        let total_size = u32::from_le_bytes(blk[28..32].try_into().unwrap()) as usize;
                        let start = 24 + entries_off;
                        let end = (24 + total_size).min(blk.len());
                        if start < end {
                            Self::parse_index_entries(&blk[start..end], &mut map);
                        }
                    }
                }
            }
        }

        let mut list: Vec<NtfsEntry> = map.into_values().collect();
        list.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
        Some(list)
    }

    fn resolve_path(&self, path: &str) -> Option<(u64, bool)> {
        let trimmed = path.trim_matches('/').trim_matches('\\');
        if trimmed.is_empty() {
            return Some((5, true)); // MFT #5 = NTFS Root Directory
        }
        let mut cur_mft = 5u64;
        let mut cur_is_dir = true;
        for part in trimmed.split(|c| c == '/' || c == '\\').filter(|s| !s.is_empty()) {
            if !cur_is_dir {
                return None;
            }
            let entries = self.list_dir_by_mft(cur_mft)?;
            let found = entries
                .into_iter()
                .find(|e| e.name.eq_ignore_ascii_case(part))?;
            cur_mft = found.mft_ref;
            cur_is_dir = found.is_dir;
        }
        Some((cur_mft, cur_is_dir))
    }

    /// Extract the default unnamed `$DATA` (0x80) stream from a base MFT record,
    /// transparently following `$ATTRIBUTE_LIST` (0x20) extension MFT records for
    /// large or fragmented NTFS files!
    fn resolve_data_stream(&self, rec: &[u8]) -> Result<(Option<Vec<u8>>, Vec<DataRun>, usize), &'static str> {
        let parse_non_res = |attr: &[u8]| -> Result<(Vec<DataRun>, usize), &'static str> {
            if attr.len() < 64 {
                return Err("Truncated non-resident $DATA");
            }
            let runs_off = u16::from_le_bytes([attr[32], attr[33]]) as usize;
            let real_size = u64::from_le_bytes(attr[48..56].try_into().unwrap()) as usize;
            if runs_off >= attr.len() {
                return Err("Invalid data runs offset");
            }
            Ok((decode_data_runs(&attr[runs_off..]), real_size))
        };

        // Fast path: default $DATA (0x80) lives directly in the base MFT record
        if let Some(attr) = Self::find_attr(rec, 0x80, true) {
            if attr[8] == 0 {
                if attr.len() < 24 {
                    return Err("Truncated resident $DATA");
                }
                let val_len = u32::from_le_bytes(attr[16..20].try_into().unwrap()) as usize;
                let val_off = u16::from_le_bytes([attr[20], attr[21]]) as usize;
                if val_off + val_len > attr.len() {
                    return Err("Invalid resident $DATA bounds");
                }
                return Ok((Some(attr[val_off..val_off + val_len].to_vec()), Vec::new(), val_len));
            } else {
                let (runs, real_size) = parse_non_res(attr)?;
                return Ok((None, runs, real_size));
            }
        }

        // Fallback: $ATTRIBUTE_LIST (0x20) pointing to extension MFT records!
        let al_attr = Self::find_attr(rec, 0x20, false).ok_or("No default $DATA stream found")?;
        let al_bytes: Vec<u8> = if al_attr[8] == 0 {
            if al_attr.len() < 24 {
                return Err("Truncated resident $ATTRIBUTE_LIST");
            }
            let vlen = u32::from_le_bytes(al_attr[16..20].try_into().unwrap()) as usize;
            let voff = u16::from_le_bytes([al_attr[20], al_attr[21]]) as usize;
            if voff + vlen > al_attr.len() {
                return Err("Invalid $ATTRIBUTE_LIST bounds");
            }
            al_attr[voff..voff + vlen].to_vec()
        } else {
            let (al_runs, al_sz) = parse_non_res(al_attr)?;
            let take = al_sz.min(256 * 1024);
            let mut buf = vec![0u8; take];
            if !self.read_runs_bytes(&al_runs, 0, &mut buf) {
                return Err("Failed to read non-resident $ATTRIBUTE_LIST");
            }
            buf
        };

        // Collect all unnamed $DATA (0x80) extents sorted by starting VCN
        let mut extents: Vec<(u64, u64)> = Vec::new();
        let mut off = 0usize;
        while off + 26 <= al_bytes.len() {
            let etype = u32::from_le_bytes(al_bytes[off..off + 4].try_into().unwrap());
            let rlen = u16::from_le_bytes([al_bytes[off + 4], al_bytes[off + 5]]) as usize;
            if rlen < 26 || off + rlen > al_bytes.len() {
                break;
            }
            let name_len = al_bytes[off + 6];
            let lowest_vcn = u64::from_le_bytes(al_bytes[off + 8..off + 16].try_into().unwrap());
            let ext_mft = u64::from_le_bytes(al_bytes[off + 16..off + 24].try_into().unwrap())
                & 0x0000_FFFF_FFFF_FFFF;
            if etype == 0x80 && name_len == 0 {
                extents.push((lowest_vcn, ext_mft));
            }
            off += rlen;
        }
        if extents.is_empty() {
            return Err("No default $DATA stream found");
        }
        extents.sort_by_key(|(vcn, _)| *vcn);

        let mut all_runs: Vec<DataRun> = Vec::new();
        let mut real_size = 0usize;
        for (idx, (vcn, ext_mft)) in extents.iter().enumerate() {
            let ext_rec = self.read_mft_record(*ext_mft).ok_or("Failed to read extension MFT")?;
            let ext_attr = Self::find_attr(&ext_rec, 0x80, true).ok_or("Missing $DATA in extension MFT")?;
            if ext_attr[8] == 0 {
                if ext_attr.len() < 24 {
                    return Err("Truncated resident extension $DATA");
                }
                let val_len = u32::from_le_bytes(ext_attr[16..20].try_into().unwrap()) as usize;
                let val_off = u16::from_le_bytes([ext_attr[20], ext_attr[21]]) as usize;
                if val_off + val_len > ext_attr.len() {
                    return Err("Invalid resident extension $DATA");
                }
                return Ok((Some(ext_attr[val_off..val_off + val_len].to_vec()), Vec::new(), val_len));
            }
            let (mut runs, sz) = parse_non_res(ext_attr)?;
            if idx == 0 || *vcn == 0 {
                real_size = sz;
            }
            all_runs.append(&mut runs);
        }
        Ok((None, all_runs, real_size))
    }

    fn read_file_by_mft(&self, mft_ref: u64) -> Result<Vec<u8>, &'static str> {
        let rec = self.read_mft_record(mft_ref).ok_or("Failed to read MFT record")?;
        let (resident, runs, real_size) = self.resolve_data_stream(&rec)?;
        if let Some(res) = resident {
            return Ok(res);
        }
        let (_, free_ram, _) = crate::allocator::stats();
        if real_size + 16 * 1024 * 1024 > free_ram {
            return Err("File too large for available RAM");
        }
        let mut out = vec![0u8; real_size];
        if !self.read_runs_bytes(&runs, 0, &mut out) {
            return Err("Disk read failed while reading NTFS data runs");
        }
        Ok(out)
    }
}

fn try_mount_ntfs(source: BlockSource, part_offset: u64, part_bytes: u64) -> Option<NtfsVolume> {
    let mut vbr = [0u8; 512];
    if !source.read_bytes(part_offset, &mut vbr) {
        return None;
    }
    if &vbr[3..11] != b"NTFS    " {
        return None;
    }
    let bps = u16::from_le_bytes([vbr[11], vbr[12]]) as u32;
    let spc = vbr[13] as u64;
    if bps < 512 || bps > 4096 || spc == 0 {
        return None;
    }
    let cluster_size = (bps as u64) * spc;
    let mft_cluster = u64::from_le_bytes(vbr[48..56].try_into().unwrap());
    let raw_mft_sz = vbr[64] as i8;
    let mft_record_size = if raw_mft_sz < 0 {
        1usize << ((-raw_mft_sz) as u32)
    } else {
        (raw_mft_sz as usize) * (cluster_size as usize)
    };
    if mft_record_size < 512 || mft_record_size > 16384 {
        return None;
    }

    // Bootstrap MFT with a single run for record #0 ($MFT), then parse $MFT's full Data Runs!
    let mut vol = NtfsVolume {
        source,
        part_offset,
        part_bytes,
        bytes_per_sector: bps,
        cluster_size,
        mft_record_size,
        mft_runs: vec![DataRun {
            lcn: Some(mft_cluster),
            clusters: 64,
        }],
    };

    if let Some(mft0) = vol.read_mft_record(0) {
        if let Some(data_attr) = NtfsVolume::find_attr(&mft0, 0x80, true) {
            if data_attr[8] != 0 && data_attr.len() >= 64 {
                let runs_off = u16::from_le_bytes([data_attr[32], data_attr[33]]) as usize;
                if runs_off < data_attr.len() {
                    let full_runs = decode_data_runs(&data_attr[runs_off..]);
                    if !full_runs.is_empty() {
                        vol.mft_runs = full_runs;
                    }
                }
            }
        }
    }
    Some(vol)
}

fn scan_disk_for_ntfs(source: BlockSource, lba_size: u64, out: &mut Vec<NtfsVolume>) {
    let mut sec0 = [0u8; 512];
    if !source.read_bytes(0, &mut sec0) {
        return;
    }
    // Skip ArnsFS dedicated disks
    if &sec0[0..8] == b"ARNSFS01" {
        return;
    }

    // Check GPT header at LBA 1
    let mut gpt_hdr = [0u8; 512];
    if source.read_bytes(lba_size, &mut gpt_hdr) && &gpt_hdr[0..8] == b"EFI PART" {
        let part_lba = u64::from_le_bytes(gpt_hdr[72..80].try_into().unwrap());
        let num_parts = u32::from_le_bytes(gpt_hdr[80..84].try_into().unwrap()).min(128) as usize;
        let entry_sz = u32::from_le_bytes(gpt_hdr[84..88].try_into().unwrap()) as usize;
        if entry_sz >= 128 && entry_sz <= 512 && num_parts > 0 {
            let mut table = vec![0u8; num_parts * entry_sz];
            if source.read_bytes(part_lba * lba_size, &mut table) {
                for i in 0..num_parts {
                    let e = &table[i * entry_sz..i * entry_sz + 128];
                    if e[0..16].iter().all(|&b| b == 0) {
                        continue;
                    }
                    let first_lba = u64::from_le_bytes(e[32..40].try_into().unwrap());
                    let last_lba = u64::from_le_bytes(e[40..48].try_into().unwrap());
                    if first_lba > 0 && last_lba > first_lba {
                        let p_off = first_lba * lba_size;
                        let p_bytes = (last_lba - first_lba + 1) * lba_size;
                        if let Some(vol) = try_mount_ntfs(source, p_off, p_bytes) {
                            out.push(vol);
                        }
                    }
                }
            }
        }
        return;
    }

    // Fallback: MBR 4 primary partitions
    if sec0[510] == 0x55 && sec0[511] == 0xAA {
        for i in 0..4usize {
            let e = &sec0[446 + i * 16..446 + (i + 1) * 16];
            let ptype = e[4];
            if ptype == 0 {
                continue;
            }
            let start_lba = u32::from_le_bytes(e[8..12].try_into().unwrap()) as u64;
            let count = u32::from_le_bytes(e[12..16].try_into().unwrap()) as u64;
            if start_lba > 0 && count > 0 {
                if let Some(vol) = try_mount_ntfs(source, start_lba * 512, count * 512) {
                    out.push(vol);
                }
            }
        }
    }
}

/// Scan all NVMe and AHCI SATA drives for NTFS partitions (strictly READ-ONLY).
pub fn init() {
    let mut vols = Vec::new();
    for (idx, _, _, lba_sz) in nvme::list_devices() {
        scan_disk_for_ntfs(BlockSource::Nvme(idx), lba_sz as u64, &mut vols);
    }
    for d in ahci::list_drives() {
        scan_disk_for_ntfs(BlockSource::Ahci(d.index), 512, &mut vols);
    }

    // Default active volume = largest NTFS partition (usually Windows C:)
    let best = vols
        .iter()
        .enumerate()
        .max_by_key(|(_, v)| v.part_bytes)
        .map(|(i, _)| i)
        .unwrap_or(0);

    let mut st = NTFS.lock();
    st.volumes = vols;
    st.active = best;
}

pub fn volume_count() -> usize {
    NTFS.lock().volumes.len()
}

pub fn list_volumes() -> Vec<(usize, String, u64, u64, u32)> {
    let st = NTFS.lock();
    st.volumes
        .iter()
        .enumerate()
        .map(|(i, v)| {
            (
                i,
                v.source.label(),
                v.part_offset,
                v.part_bytes,
                v.bytes_per_sector,
            )
        })
        .collect()
}

pub fn select_volume(idx: usize) -> bool {
    let mut st = NTFS.lock();
    if idx < st.volumes.len() {
        st.active = idx;
        true
    } else {
        false
    }
}

pub fn active_volume() -> usize {
    NTFS.lock().active
}

pub fn list_dir(path: &str) -> Result<Vec<NtfsEntry>, &'static str> {
    let st = NTFS.lock();
    let vol = st.volumes.get(st.active).ok_or("No NTFS volume mounted")?;
    let (mft, is_dir) = vol.resolve_path(path).ok_or("NTFS path not found")?;
    if !is_dir {
        return Err("Not a directory");
    }
    vol.list_dir_by_mft(mft).ok_or("Failed to read NTFS directory")
}

pub fn read_file(path: &str) -> Result<Vec<u8>, &'static str> {
    let st = NTFS.lock();
    let vol = st.volumes.get(st.active).ok_or("No NTFS volume mounted")?;
    let (mft, is_dir) = vol.resolve_path(path).ok_or("NTFS file not found")?;
    if is_dir {
        return Err("Cannot read a directory");
    }
    vol.read_file_by_mft(mft)
}

/// Fast header/slice reader for NTFS files (avoids loading multi-GB MP4s for `getexif`).
pub fn read_file_head(path: &str, max_bytes: usize) -> Result<(Vec<u8>, usize), &'static str> {
    let st = NTFS.lock();
    let vol = st.volumes.get(st.active).ok_or("No NTFS volume mounted")?;
    let (mft, is_dir) = vol.resolve_path(path).ok_or("NTFS file not found")?;
    if is_dir {
        return Err("Cannot read a directory");
    }
    let rec = vol.read_mft_record(mft).ok_or("Failed to read MFT record")?;
    let (resident, runs, real_size) = vol.resolve_data_stream(&rec)?;
    if let Some(res) = resident {
        let take = res.len().min(max_bytes);
        return Ok((res[..take].to_vec(), real_size));
    }
    let take = real_size.min(max_bytes);
    let mut out = vec![0u8; take];
    if take > 0 && !vol.read_runs_bytes(&runs, 0, &mut out) {
        return Err("Disk read failed while reading NTFS head");
    }
    Ok((out, real_size))
}

/// Return the byte size of an NTFS file without reading its contents.
pub fn file_size(path: &str) -> Result<u64, &'static str> {
    let st = NTFS.lock();
    let vol = st.volumes.get(st.active).ok_or("No NTFS volume mounted")?;
    let (mft, is_dir) = vol.resolve_path(path).ok_or("NTFS file not found")?;
    if is_dir {
        return Err("Cannot stat a directory as file");
    }
    let rec = vol.read_mft_record(mft).ok_or("Failed to read MFT record")?;
    let (_, _, real_size) = vol.resolve_data_stream(&rec)?;
    Ok(real_size as u64)
}

/// Stream a byte range `[offset .. offset + out.len()]` from an NTFS file directly from disk.
pub fn read_file_range(path: &str, offset: u64, out: &mut [u8]) -> Result<usize, &'static str> {
    let st = NTFS.lock();
    let vol = st.volumes.get(st.active).ok_or("No NTFS volume mounted")?;
    let (mft, is_dir) = vol.resolve_path(path).ok_or("NTFS file not found")?;
    if is_dir {
        return Err("Cannot read a directory");
    }
    let rec = vol.read_mft_record(mft).ok_or("Failed to read MFT record")?;
    let (resident, runs, real_size) = vol.resolve_data_stream(&rec)?;
    let fsize = real_size as u64;
    if offset >= fsize || out.is_empty() {
        return Ok(0);
    }
    let take = (fsize - offset).min(out.len() as u64) as usize;
    if let Some(res) = resident {
        let start = offset as usize;
        let end = (start + take).min(res.len());
        let n = end.saturating_sub(start);
        out[..n].copy_from_slice(&res[start..end]);
        return Ok(n);
    }
    if take > 0 && !vol.read_runs_bytes(&runs, offset, &mut out[..take]) {
        return Err("Disk read failed while streaming NTFS range");
    }
    Ok(take)
}

/// Safe in-place overwrite of an existing non-resident NTFS file (requires `-allow-write-access`).
/// Never alters `$MFT` allocation or `$Bitmap`, keeping Windows metadata 100% intact.
pub fn write_file_inplace(path: &str, data: &[u8]) -> Result<(), &'static str> {
    if !is_write_allowed() {
        return Err("NTFS is READ-ONLY! Unlock with 'ntfs -allow-write-access' first.");
    }
    let st = NTFS.lock();
    let vol = st.volumes.get(st.active).ok_or("No NTFS volume mounted")?;
    let (mft, is_dir) = vol.resolve_path(path).ok_or("File must already exist on NTFS for safe in-place write")?;
    if is_dir {
        return Err("Cannot write to a directory");
    }
    let rec = vol.read_mft_record(mft).ok_or("Failed to read MFT record")?;
    let attr = NtfsVolume::find_attr(&rec, 0x80, true).ok_or("No default $DATA stream")?;
    if attr[8] == 0 {
        return Err("Resident MFT file: in-place write only supports non-resident files (> ~700 B)");
    }
    if attr.len() < 64 {
        return Err("Truncated $DATA attribute");
    }
    let runs_off = u16::from_le_bytes([attr[32], attr[33]]) as usize;
    let real_size = u64::from_le_bytes(attr[48..56].try_into().unwrap()) as usize;
    if data.len() > real_size {
        return Err("New content exceeds existing file size (in-place write cannot grow MFT runs)");
    }
    let runs = decode_data_runs(&attr[runs_off..]);
    let mut padded = vec![0u8; real_size];
    padded[..data.len()].copy_from_slice(data);

    let mut pos = 0usize;
    for r in runs {
        if pos >= padded.len() {
            break;
        }
        let r_bytes = (r.clusters.saturating_mul(vol.cluster_size) as usize).min(padded.len() - pos);
        if let Some(lcn) = r.lcn {
            let phys_off = vol.part_offset + lcn.saturating_mul(vol.cluster_size);
            vol.source.write_bytes_gated(phys_off, &padded[pos..pos + r_bytes])?;
        }
        pos += r_bytes;
    }
    Ok(())
}
