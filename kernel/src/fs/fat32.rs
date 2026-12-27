use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use spin::Mutex;

use crate::{ahci, ata, usb};

const ATTR_READ_ONLY: u8 = 0x01;
const ATTR_HIDDEN: u8 = 0x02;
const ATTR_SYSTEM: u8 = 0x04;
const ATTR_VOLUME_ID: u8 = 0x08;
const ATTR_DIRECTORY: u8 = 0x10;
const ATTR_ARCHIVE: u8 = 0x20;
const ATTR_LFN: u8 = ATTR_READ_ONLY | ATTR_HIDDEN | ATTR_SYSTEM | ATTR_VOLUME_ID;

const FAT32_EOC_MIN: u32 = 0x0FFF_FFF8;
const FAT32_EOC: u32 = 0x0FFF_FFFF;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FatBlockDev {
    Ahci(usize),
    Usb(usize),
    AtaSlave,
}

impl FatBlockDev {
    pub fn label(&self) -> String {
        match self {
            FatBlockDev::Ahci(i) => format!("ahci{}", i),
            FatBlockDev::Usb(i) => format!("usb{}", i),
            FatBlockDev::AtaSlave => String::from("ata1"),
        }
    }

    fn max_burst_sectors(&self) -> usize {
        match *self {
            FatBlockDev::Ahci(_) => ahci::MAX_BURST_SECTORS,
            FatBlockDev::Usb(_) => 8,
            FatBlockDev::AtaSlave => 1,
        }
    }

    fn read_sectors(&self, lba: u64, count: usize, buf: &mut [u8]) -> bool {
        if count == 0 || buf.len() < count * 512 {
            return false;
        }
        match *self {
            FatBlockDev::Ahci(idx) => {
                let mut done = 0;
                while done < count {
                    let c = (count - done).min(ahci::MAX_BURST_SECTORS);
                    if !ahci::read_sectors(idx, lba + done as u64, c, &mut buf[done * 512..(done + c) * 512]) {
                        return false;
                    }
                    done += c;
                }
                true
            }
            FatBlockDev::Usb(idx) => {
                let mut done = 0;
                while done < count {
                    let c = (count - done).min(8);
                    if !usb::read_sectors(idx, lba + done as u64, c, &mut buf[done * 512..(done + c) * 512]) {
                        return false;
                    }
                    done += c;
                }
                true
            }
            FatBlockDev::AtaSlave => {
                let mut sec = [0u8; 512];
                for i in 0..count {
                    if !self.read_sector(lba + i as u64, &mut sec) {
                        return false;
                    }
                    buf[i * 512..(i + 1) * 512].copy_from_slice(&sec);
                }
                true
            }
        }
    }

    fn write_sectors(&self, lba: u64, count: usize, buf: &[u8]) -> bool {
        if count == 0 || buf.len() < count * 512 {
            return false;
        }
        match *self {
            FatBlockDev::Ahci(idx) => {
                let mut done = 0;
                while done < count {
                    let c = (count - done).min(ahci::MAX_BURST_SECTORS);
                    if !ahci::write_sectors(idx, lba + done as u64, c, &buf[done * 512..(done + c) * 512]) {
                        return false;
                    }
                    done += c;
                }
                true
            }
            FatBlockDev::Usb(idx) => {
                let mut done = 0;
                while done < count {
                    let c = (count - done).min(8);
                    if !usb::write_sectors(idx, lba + done as u64, c, &buf[done * 512..(done + c) * 512]) {
                        return false;
                    }
                    done += c;
                }
                true
            }
            FatBlockDev::AtaSlave => {
                let mut sec = [0u8; 512];
                for i in 0..count {
                    sec.copy_from_slice(&buf[i * 512..(i + 1) * 512]);
                    if !self.write_sector(lba + i as u64, &sec) {
                        return false;
                    }
                }
                true
            }
        }
    }

    fn read_sector(&self, lba: u64, buf: &mut [u8; 512]) -> bool {
        match *self {
            FatBlockDev::Ahci(idx) => ahci::read_sector(idx, lba, buf),
            FatBlockDev::Usb(idx) => usb::read_sector(idx, lba, buf),
            FatBlockDev::AtaSlave => {
                if lba > u32::MAX as u64 {
                    false
                } else {
                    ata::read_sector(lba as u32, buf)
                }
            }
        }
    }

    fn write_sector(&self, lba: u64, buf: &[u8; 512]) -> bool {
        match *self {
            FatBlockDev::Ahci(idx) => ahci::write_sector(idx, lba, buf),
            FatBlockDev::Usb(idx) => usb::write_sector(idx, lba, buf),
            FatBlockDev::AtaSlave => {
                if lba > u32::MAX as u64 {
                    false
                } else {
                    ata::write_sector(lba as u32, buf)
                }
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct Fat32VolumeInfo {
    pub index: usize,
    pub device: String,
    pub part_lba: u64,
    pub label: String,
    pub sectors_per_cluster: u8,
    pub total_clusters: u32,
    pub total_bytes: u64,
    pub active: bool,
}

#[derive(Clone, Debug)]
pub struct FatDirEntry {
    pub name: String,
    pub short_name: [u8; 11],
    pub is_dir: bool,
    pub size: u32,
    pub mtime: u64,
    pub first_cluster: u32,
    entry_lba: u64,
    entry_offset: usize,
    lfn_slots: Vec<(u64, usize)>,
}

#[derive(Clone)]
struct Fat32Volume {
    dev: FatBlockDev,
    part_lba: u64,
    sectors_per_cluster: u8,
    reserved_sectors: u16,
    num_fats: u8,
    fat_size_sectors: u32,
    root_cluster: u32,
    total_sectors: u32,
    label: String,
}

struct Fat32State {
    volumes: Vec<Fat32Volume>,
    active: Option<usize>,
}

static FAT32: Mutex<Fat32State> = Mutex::new(Fat32State {
    volumes: Vec::new(),
    active: None,
});

impl Fat32Volume {
    fn fat_start_lba(&self) -> u64 {
        self.part_lba + self.reserved_sectors as u64
    }

    fn data_start_lba(&self) -> u64 {
        self.fat_start_lba() + (self.num_fats as u64) * (self.fat_size_sectors as u64)
    }

    fn cluster_size_bytes(&self) -> usize {
        (self.sectors_per_cluster as usize) * 512
    }

    fn total_clusters(&self) -> u32 {
        if self.sectors_per_cluster == 0 {
            return 0;
        }
        let data_start_rel = (self.reserved_sectors as u64)
            .saturating_add((self.num_fats as u64).saturating_mul(self.fat_size_sectors as u64));
        if (self.total_sectors as u64) <= data_start_rel {
            return 0;
        }
        (((self.total_sectors as u64) - data_start_rel) / (self.sectors_per_cluster as u64)) as u32
    }

    fn cluster_to_lba(&self, cluster: u32) -> Option<u64> {
        if cluster < 2 {
            return None;
        }
        Some(self.data_start_lba() + ((cluster - 2) as u64) * (self.sectors_per_cluster as u64))
    }

    fn read_fat_entry(&self, cluster: u32) -> Option<u32> {
        let fat_offset = (cluster as u64) * 4;
        let fat_sector = self.fat_start_lba() + (fat_offset / 512);
        let ent_off = (fat_offset % 512) as usize;
        let mut sec = [0u8; 512];
        if !self.dev.read_sector(fat_sector, &mut sec) {
            return None;
        }
        let val = u32::from_le_bytes([
            sec[ent_off],
            sec[ent_off + 1],
            sec[ent_off + 2],
            sec[ent_off + 3],
        ]);
        Some(val & 0x0FFF_FFFF)
    }

    fn write_fat_entry(&self, cluster: u32, value: u32) -> bool {
        let fat_offset = (cluster as u64) * 4;
        let rel_sector = fat_offset / 512;
        let ent_off = (fat_offset % 512) as usize;
        let mut ok = true;

        for f in 0..(self.num_fats as u64) {
            let fat_sector = self.fat_start_lba() + f * (self.fat_size_sectors as u64) + rel_sector;
            let mut sec = [0u8; 512];
            if !self.dev.read_sector(fat_sector, &mut sec) {
                return false;
            }
            let existing = u32::from_le_bytes([
                sec[ent_off],
                sec[ent_off + 1],
                sec[ent_off + 2],
                sec[ent_off + 3],
            ]);
            // Preserve top 4 reserved bits per FAT32 spec
            let updated = (existing & 0xF000_0000) | (value & 0x0FFF_FFFF);
            sec[ent_off..ent_off + 4].copy_from_slice(&updated.to_le_bytes());
            if !self.dev.write_sector(fat_sector, &sec) {
                ok = false;
            }
        }
        ok
    }

    fn zero_cluster(&self, cluster: u32) -> bool {
        let Some(base_lba) = self.cluster_to_lba(cluster) else {
            return false;
        };
        let zero = [0u8; 512];
        for s in 0..(self.sectors_per_cluster as u64) {
            if !self.dev.write_sector(base_lba + s, &zero) {
                return false;
            }
        }
        true
    }

    fn alloc_cluster_from(&self, prev: Option<u32>, start_fat_sec: u64, zero_data: bool) -> Option<(u32, u64)> {
        let max_cluster = self.total_clusters().saturating_add(2);
        let mut sec = [0u8; 512];

        for rel_sec in start_fat_sec..(self.fat_size_sectors as u64) {
            if !self.dev.read_sector(self.fat_start_lba() + rel_sec, &mut sec) {
                return None;
            }
            for i in 0..128usize {
                let cluster = (rel_sec as u32) * 128 + (i as u32);
                if cluster < 2 {
                    continue;
                }
                if cluster >= max_cluster {
                    return None;
                }
                let off = i * 4;
                let entry = u32::from_le_bytes([sec[off], sec[off + 1], sec[off + 2], sec[off + 3]])
                    & 0x0FFF_FFFF;
                if entry == 0 {
                    if !self.write_fat_entry(cluster, FAT32_EOC) {
                        return None;
                    }
                    if let Some(p) = prev {
                        if !self.write_fat_entry(p, cluster) {
                            return None;
                        }
                    }
                    if zero_data {
                        let _ = self.zero_cluster(cluster);
                    }
                    return Some((cluster, rel_sec));
                }
            }
        }
        None
    }

    fn alloc_cluster(&self, prev: Option<u32>) -> Option<u32> {
        self.alloc_cluster_from(prev, 0, true).map(|(c, _)| c)
    }

    fn free_chain(&self, start_cluster: u32) {
        let mut cur = start_cluster;
        let max_steps = self.total_clusters().max(1);
        for _ in 0..max_steps {
            if cur < 2 || cur >= FAT32_EOC_MIN {
                break;
            }
            let next = self.read_fat_entry(cur).unwrap_or(FAT32_EOC);
            let _ = self.write_fat_entry(cur, 0);
            cur = next;
        }
    }

    fn count_free_clusters(&self) -> u32 {
        let max_cluster = self.total_clusters().saturating_add(2);
        let mut free = 0u32;
        let mut sec = [0u8; 512];
        // Cap scan to avoid long stalls on huge multi-TB disks; 4096 FAT sectors = 512K clusters (~2 GiB @ 4K)
        let scan_secs = (self.fat_size_sectors as u64).min(4096);
        for rel_sec in 0..scan_secs {
            if !self.dev.read_sector(self.fat_start_lba() + rel_sec, &mut sec) {
                break;
            }
            for i in 0..128usize {
                let cluster = (rel_sec as u32) * 128 + (i as u32);
                if cluster < 2 {
                    continue;
                }
                if cluster >= max_cluster {
                    return free;
                }
                let off = i * 4;
                let entry = u32::from_le_bytes([sec[off], sec[off + 1], sec[off + 2], sec[off + 3]])
                    & 0x0FFF_FFFF;
                if entry == 0 {
                    free += 1;
                }
            }
        }
        free
    }

    fn cluster_chain(&self, start_cluster: u32) -> Vec<u32> {
        let mut chain = Vec::new();
        let mut cur = start_cluster;
        let max_steps = self.total_clusters().clamp(1, 65536);
        // 1-sector FAT cache avoids re-reading the same FAT sector 128x per cluster run!
        let mut cached_lba: Option<u64> = None;
        let mut fat_sec = [0u8; 512];

        for _ in 0..max_steps {
            if cur < 2 || cur >= FAT32_EOC_MIN {
                break;
            }
            chain.push(cur);
            let fat_offset = (cur as u64) * 4;
            let lba = self.fat_start_lba() + (fat_offset / 512);
            let ent_off = (fat_offset % 512) as usize;
            if cached_lba != Some(lba) {
                if !self.dev.read_sector(lba, &mut fat_sec) {
                    break;
                }
                cached_lba = Some(lba);
            }
            let next = u32::from_le_bytes([
                fat_sec[ent_off],
                fat_sec[ent_off + 1],
                fat_sec[ent_off + 2],
                fat_sec[ent_off + 3],
            ]) & 0x0FFF_FFFF;
            if next < 2 || next >= FAT32_EOC_MIN || next == cur {
                break;
            }
            cur = next;
        }
        chain
    }

    fn read_dir_cluster(&self, dir_cluster: u32) -> Result<Vec<FatDirEntry>, &'static str> {
        let chain = self.cluster_chain(dir_cluster);
        if chain.is_empty() {
            return Err("Invalid directory cluster chain.");
        }

        let mut entries = Vec::new();
        let mut lfn_parts: Vec<(u8, String, (u64, usize))> = Vec::new();
        let mut lfn_checksum: Option<u8> = None;
        let mut sec = [0u8; 512];

        'outer: for cluster in chain {
            let Some(base_lba) = self.cluster_to_lba(cluster) else {
                break;
            };
            for s in 0..(self.sectors_per_cluster as u64) {
                let lba = base_lba + s;
                if !self.dev.read_sector(lba, &mut sec) {
                    return Err("Disk read error while reading FAT32 directory.");
                }
                for e in 0..16usize {
                    let off = e * 32;
                    let raw = &sec[off..off + 32];
                    let first = raw[0];

                    if first == 0x00 {
                        break 'outer;
                    }
                    if first == 0xE5 {
                        lfn_parts.clear();
                        lfn_checksum = None;
                        continue;
                    }

                    let attr = raw[11];
                    if attr == ATTR_LFN {
                        let seq = raw[0] & 0x3F;
                        let csum = raw[13];
                        if (raw[0] & 0x40) != 0 {
                            lfn_parts.clear();
                            lfn_checksum = Some(csum);
                        }
                        if lfn_checksum == Some(csum) {
                            lfn_parts.push((seq, decode_lfn_chunk(raw), (lba, off)));
                        }
                        continue;
                    }

                    // Skip volume label entries
                    if (attr & ATTR_VOLUME_ID) != 0 {
                        lfn_parts.clear();
                        lfn_checksum = None;
                        continue;
                    }

                    let mut short_name = [0u8; 11];
                    short_name.copy_from_slice(&raw[0..11]);

                    let (name, lfn_slots) = if !lfn_parts.is_empty()
                        && lfn_checksum == Some(sfn_checksum(&short_name))
                    {
                        lfn_parts.sort_by_key(|(seq, _, _)| *seq);
                        let mut full = String::new();
                        let mut slots = Vec::new();
                        for (_, part, slot) in lfn_parts.drain(..) {
                            full.push_str(&part);
                            slots.push(slot);
                        }
                        lfn_checksum = None;
                        (full, slots)
                    } else {
                        lfn_parts.clear();
                        lfn_checksum = None;
                        (format_sfn(&short_name), Vec::new())
                    };

                    let clus_hi = u16::from_le_bytes([raw[20], raw[21]]) as u32;
                    let wrt_time = u16::from_le_bytes([raw[22], raw[23]]);
                    let wrt_date = u16::from_le_bytes([raw[24], raw[25]]);
                    let mtime = crate::rtc::DateTime::unix_from_fat_dos(wrt_date, wrt_time);
                    let clus_lo = u16::from_le_bytes([raw[26], raw[27]]) as u32;
                    let first_cluster = (clus_hi << 16) | clus_lo;
                    let size = u32::from_le_bytes([raw[28], raw[29], raw[30], raw[31]]);
                    let is_dir = (attr & ATTR_DIRECTORY) != 0;

                    entries.push(FatDirEntry {
                        name,
                        short_name,
                        is_dir,
                        size,
                        mtime,
                        first_cluster,
                        entry_lba: lba,
                        entry_offset: off,
                        lfn_slots,
                    });
                }
            }
        }

        Ok(entries)
    }

    fn resolve_dir(&self, path: &str) -> Result<u32, &'static str> {
        let parts = split_path(path);
        let mut cur_cluster = self.root_cluster;

        for part in parts {
            let entries = self.read_dir_cluster(cur_cluster)?;
            let found = entries
                .into_iter()
                .find(|e| e.name.eq_ignore_ascii_case(part) || format_sfn(&e.short_name).eq_ignore_ascii_case(part));
            match found {
                Some(e) if e.is_dir => {
                    cur_cluster = if e.first_cluster == 0 {
                        self.root_cluster
                    } else {
                        e.first_cluster
                    };
                }
                Some(_) => return Err("Path component is not a directory."),
                None => return Err("Directory not found."),
            }
        }
        Ok(cur_cluster)
    }

    fn resolve_parent(&self, path: &str) -> Result<(u32, String), &'static str> {
        let parts = split_path(path);
        if parts.is_empty() {
            return Err("Empty path.");
        }
        let leaf = parts[parts.len() - 1].to_string();
        if leaf == "." || leaf == ".." {
            return Err("Invalid file or directory name.");
        }
        let mut cur_cluster = self.root_cluster;
        for &part in &parts[..parts.len() - 1] {
            let entries = self.read_dir_cluster(cur_cluster)?;
            let found = entries
                .into_iter()
                .find(|e| e.name.eq_ignore_ascii_case(part) || format_sfn(&e.short_name).eq_ignore_ascii_case(part));
            match found {
                Some(e) if e.is_dir => {
                    cur_cluster = if e.first_cluster == 0 {
                        self.root_cluster
                    } else {
                        e.first_cluster
                    };
                }
                Some(_) => return Err("Parent path component is not a directory."),
                None => return Err("Parent directory not found."),
            }
        }
        Ok((cur_cluster, leaf))
    }

    fn read_file(&self, path: &str) -> Result<Vec<u8>, &'static str> {
        let (parent_cluster, leaf) = self.resolve_parent(path)?;
        let entries = self.read_dir_cluster(parent_cluster)?;
        let entry = entries
            .into_iter()
            .find(|e| e.name.eq_ignore_ascii_case(&leaf) || format_sfn(&e.short_name).eq_ignore_ascii_case(&leaf))
            .ok_or("File not found.")?;

        if entry.is_dir {
            return Err("Path is a directory, not a file.");
        }
        if entry.size == 0 || entry.first_cluster < 2 {
            return Ok(Vec::new());
        }

        let chain = self.cluster_chain(entry.first_cluster);
        let mut out = Vec::with_capacity(entry.size as usize);
        let mut remaining = entry.size as usize;
        let spc = self.sectors_per_cluster as usize;
        let max_burst = self.dev.max_burst_sectors().max(1);
        let mut burst_buf = vec![0u8; max_burst * 512];

        let mut ci = 0usize;
        while ci < chain.len() && remaining > 0 {
            let start_cluster = chain[ci];
            let Some(base_lba) = self.cluster_to_lba(start_cluster) else {
                break;
            };
            // Coalesce contiguous clusters into a single multi-sector DMA/USB burst
            let mut run_clusters = 1usize;
            while ci + run_clusters < chain.len()
                && chain[ci + run_clusters] == start_cluster + run_clusters as u32
                && (run_clusters + 1) * spc <= max_burst
                && (run_clusters * spc * 512) < remaining
            {
                run_clusters += 1;
            }
            let total_secs = ((remaining + 511) / 512).min(run_clusters * spc);
            let mut sec_done = 0usize;
            while sec_done < total_secs && remaining > 0 {
                let c = (total_secs - sec_done).min(max_burst);
                if !self.dev.read_sectors(base_lba + sec_done as u64, c, &mut burst_buf[..c * 512]) {
                    return Err("Disk read error while reading FAT32 file.");
                }
                let take = remaining.min(c * 512);
                out.extend_from_slice(&burst_buf[..take]);
                remaining -= take;
                sec_done += c;
            }
            ci += run_clusters;
        }

        Ok(out)
    }

    fn file_size(&self, path: &str) -> Result<u64, &'static str> {
        let (parent_cluster, leaf) = self.resolve_parent(path)?;
        let entries = self.read_dir_cluster(parent_cluster)?;
        let entry = entries
            .into_iter()
            .find(|e| e.name.eq_ignore_ascii_case(&leaf) || format_sfn(&e.short_name).eq_ignore_ascii_case(&leaf))
            .ok_or("File not found.")?;
        if entry.is_dir {
            return Err("Path is a directory, not a file.");
        }
        Ok(entry.size as u64)
    }

    fn read_file_range(&self, path: &str, offset: u64, out: &mut [u8]) -> Result<usize, &'static str> {
        let (parent_cluster, leaf) = self.resolve_parent(path)?;
        let entries = self.read_dir_cluster(parent_cluster)?;
        let entry = entries
            .into_iter()
            .find(|e| e.name.eq_ignore_ascii_case(&leaf) || format_sfn(&e.short_name).eq_ignore_ascii_case(&leaf))
            .ok_or("File not found.")?;
        if entry.is_dir {
            return Err("Path is a directory, not a file.");
        }
        let fsize = entry.size as u64;
        if offset >= fsize || out.is_empty() || entry.first_cluster < 2 {
            return Ok(0);
        }

        let to_read = (fsize - offset).min(out.len() as u64) as usize;
        let cluster_bytes = self.cluster_size_bytes() as u64;
        let start_cluster_idx = (offset / cluster_bytes) as usize;
        let mut cluster_byte_off = (offset % cluster_bytes) as usize;

        // Walk FAT chain to the starting cluster
        let mut cur = entry.first_cluster;
        for _ in 0..start_cluster_idx {
            match self.read_fat_entry(cur) {
                Some(n) if n >= 2 && n < 0x0FFF_FFF8 => cur = n,
                _ => return Ok(0),
            }
        }

        let spc = self.sectors_per_cluster as usize;
        let mut sec_buf = [0u8; 512];
        let mut done = 0usize;

        while done < to_read {
            let Some(base_lba) = self.cluster_to_lba(cur) else {
                break;
            };
            let mut sec_in_cluster = cluster_byte_off / 512;
            let mut sec_off = cluster_byte_off % 512;
            cluster_byte_off = 0;

            while sec_in_cluster < spc && done < to_read {
                if !self.dev.read_sector(base_lba + sec_in_cluster as u64, &mut sec_buf) {
                    return Err("Disk read error while streaming FAT32 file.");
                }
                let avail = 512 - sec_off;
                let take = avail.min(to_read - done);
                out[done..done + take].copy_from_slice(&sec_buf[sec_off..sec_off + take]);
                done += take;
                sec_off = 0;
                sec_in_cluster += 1;
            }

            if done < to_read {
                match self.read_fat_entry(cur) {
                    Some(n) if n >= 2 && n < 0x0FFF_FFF8 => cur = n,
                    _ => break,
                }
            }
        }

        Ok(done)
    }

    fn write_data_clusters(&self, data: &[u8]) -> Result<u32, &'static str> {
        if data.is_empty() {
            return Ok(0);
        }
        let cluster_bytes = self.cluster_size_bytes();
        let spc = self.sectors_per_cluster as usize;
        let needed = (data.len() + cluster_bytes - 1) / cluster_bytes;
        let mut allocated = Vec::with_capacity(needed);
        let mut prev_cluster: Option<u32> = None;
        let mut fat_hint: u64 = 0;

        for _ in 0..needed {
            let Some((c, next_hint)) = self.alloc_cluster_from(prev_cluster, fat_hint, false) else {
                if let Some(&first) = allocated.first() {
                    self.free_chain(first);
                }
                return Err("FAT32 disk full (no free clusters).");
            };
            allocated.push(c);
            prev_cluster = Some(c);
            fat_hint = next_hint;
        }

        // Burst-write contiguous cluster runs
        let max_burst = self.dev.max_burst_sectors().max(1);
        let mut burst_buf = vec![0u8; max_burst * 512];
        let mut offset = 0usize;
        let mut ci = 0usize;
        while ci < allocated.len() {
            let start_c = allocated[ci];
            let base_lba = self.cluster_to_lba(start_c).ok_or("Invalid allocated cluster.")?;
            let mut run = 1usize;
            while ci + run < allocated.len()
                && allocated[ci + run] == start_c + run as u32
                && (run + 1) * spc <= max_burst
            {
                run += 1;
            }
            let total_secs = run * spc;
            let mut sec_done = 0usize;
            while sec_done < total_secs {
                let c = (total_secs - sec_done).min(max_burst);
                let bytes = c * 512;
                let avail = data.len().saturating_sub(offset);
                let take = avail.min(bytes);
                if take > 0 {
                    burst_buf[..take].copy_from_slice(&data[offset..offset + take]);
                    offset += take;
                }
                if take < bytes {
                    burst_buf[take..bytes].fill(0);
                }
                if !self.dev.write_sectors(base_lba + sec_done as u64, c, &burst_buf[..bytes]) {
                    self.free_chain(allocated[0]);
                    return Err("Disk write error while writing FAT32 file.");
                }
                sec_done += c;
            }
            ci += run;
        }

        Ok(allocated[0])
    }

    fn find_or_alloc_dir_slots(
        &self,
        dir_cluster: u32,
        needed: usize,
    ) -> Result<Vec<(u64, usize)>, &'static str> {
        let mut chain = self.cluster_chain(dir_cluster);
        if chain.is_empty() {
            return Err("Invalid directory cluster.");
        }

        let mut run: Vec<(u64, usize)> = Vec::new();
        let mut sec = [0u8; 512];

        for &cluster in &chain {
            let base_lba = self.cluster_to_lba(cluster).ok_or("Invalid cluster.")?;
            for s in 0..(self.sectors_per_cluster as u64) {
                let lba = base_lba + s;
                if !self.dev.read_sector(lba, &mut sec) {
                    return Err("Disk read error scanning directory.");
                }
                for e in 0..16usize {
                    let off = e * 32;
                    let first = sec[off];
                    if first == 0x00 || first == 0xE5 {
                        run.push((lba, off));
                        if run.len() == needed {
                            return Ok(run);
                        }
                    } else {
                        run.clear();
                    }
                }
            }
        }

        // Need to extend directory by allocating a new cluster
        let last_cluster = *chain.last().unwrap();
        let new_cluster = self
            .alloc_cluster(Some(last_cluster))
            .ok_or("FAT32 disk full while extending directory.")?;
        chain.push(new_cluster);
        let base_lba = self.cluster_to_lba(new_cluster).ok_or("Invalid cluster.")?;
        for s in 0..(self.sectors_per_cluster as u64) {
            let lba = base_lba + s;
            for e in 0..16usize {
                run.push((lba, e * 32));
                if run.len() == needed {
                    return Ok(run);
                }
            }
        }

        Err("Directory slot allocation failed.")
    }

    fn create_dir_entry(
        &self,
        dir_cluster: u32,
        name: &str,
        attr: u8,
        first_cluster: u32,
        size: u32,
    ) -> Result<(), &'static str> {
        let existing = self.read_dir_cluster(dir_cluster)?;
        let (sfn, needs_lfn) = make_sfn(name, &existing);

        let lfn_records = if needs_lfn {
            build_lfn_records(name, sfn_checksum(&sfn))
        } else {
            Vec::new()
        };

        let total_slots = lfn_records.len() + 1;
        let slots = self.find_or_alloc_dir_slots(dir_cluster, total_slots)?;

        // Write LFN records first
        for (i, rec) in lfn_records.iter().enumerate() {
            let (lba, off) = slots[i];
            let mut sec = [0u8; 512];
            if !self.dev.read_sector(lba, &mut sec) {
                return Err("Disk read error writing LFN entry.");
            }
            sec[off..off + 32].copy_from_slice(rec);
            if !self.dev.write_sector(lba, &sec) {
                return Err("Disk write error writing LFN entry.");
            }
        }

        // Write SFN record
        let mut sfn_rec = [0u8; 32];
        sfn_rec[0..11].copy_from_slice(&sfn);
        sfn_rec[11] = attr;
        sfn_rec[20..22].copy_from_slice(&((first_cluster >> 16) as u16).to_le_bytes());
        sfn_rec[26..28].copy_from_slice(&((first_cluster & 0xFFFF) as u16).to_le_bytes());
        sfn_rec[28..32].copy_from_slice(&size.to_le_bytes());

        let (lba, off) = slots[lfn_records.len()];
        let mut sec = [0u8; 512];
        if !self.dev.read_sector(lba, &mut sec) {
            return Err("Disk read error writing directory entry.");
        }
        sec[off..off + 32].copy_from_slice(&sfn_rec);
        if !self.dev.write_sector(lba, &sec) {
            return Err("Disk write error writing directory entry.");
        }

        Ok(())
    }

    fn write_file(&self, path: &str, data: &[u8]) -> Result<(), &'static str> {
        let (parent_cluster, leaf) = self.resolve_parent(path)?;
        let entries = self.read_dir_cluster(parent_cluster)?;
        let existing = entries
            .into_iter()
            .find(|e| e.name.eq_ignore_ascii_case(&leaf) || format_sfn(&e.short_name).eq_ignore_ascii_case(&leaf));

        if let Some(ent) = existing {
            if ent.is_dir {
                return Err("Cannot overwrite a directory with a file.");
            }
            if ent.first_cluster >= 2 {
                self.free_chain(ent.first_cluster);
            }
            let new_cluster = self.write_data_clusters(data)?;
            let mut sec = [0u8; 512];
            if !self.dev.read_sector(ent.entry_lba, &mut sec) {
                return Err("Disk read error updating file entry.");
            }
            let off = ent.entry_offset;
            sec[off + 20..off + 22].copy_from_slice(&((new_cluster >> 16) as u16).to_le_bytes());
            sec[off + 26..off + 28].copy_from_slice(&((new_cluster & 0xFFFF) as u16).to_le_bytes());
            sec[off + 28..off + 32].copy_from_slice(&(data.len() as u32).to_le_bytes());
            if !self.dev.write_sector(ent.entry_lba, &sec) {
                return Err("Disk write error updating file entry.");
            }
            Ok(())
        } else {
            let new_cluster = self.write_data_clusters(data)?;
            if let Err(e) =
                self.create_dir_entry(parent_cluster, &leaf, ATTR_ARCHIVE, new_cluster, data.len() as u32)
            {
                if new_cluster >= 2 {
                    self.free_chain(new_cluster);
                }
                return Err(e);
            }
            Ok(())
        }
    }

    fn mkdir(&self, path: &str) -> Result<(), &'static str> {
        let (parent_cluster, leaf) = self.resolve_parent(path)?;
        let entries = self.read_dir_cluster(parent_cluster)?;
        if entries
            .iter()
            .any(|e| e.name.eq_ignore_ascii_case(&leaf) || format_sfn(&e.short_name).eq_ignore_ascii_case(&leaf))
        {
            return Err("A file or directory with that name already exists.");
        }

        let dir_cluster = self
            .alloc_cluster(None)
            .ok_or("FAT32 disk full (no free clusters).")?;
        let base_lba = self.cluster_to_lba(dir_cluster).ok_or("Invalid cluster.")?;

        // Initialize '.' and '..' entries in first sector of the new directory
        let mut sec = [0u8; 512];
        sec[0..11].copy_from_slice(b".          ");
        sec[11] = ATTR_DIRECTORY;
        sec[20..22].copy_from_slice(&((dir_cluster >> 16) as u16).to_le_bytes());
        sec[26..28].copy_from_slice(&((dir_cluster & 0xFFFF) as u16).to_le_bytes());

        let parent_ref = if parent_cluster == self.root_cluster {
            0
        } else {
            parent_cluster
        };
        sec[32..43].copy_from_slice(b"..         ");
        sec[43] = ATTR_DIRECTORY;
        sec[52..54].copy_from_slice(&((parent_ref >> 16) as u16).to_le_bytes());
        sec[58..60].copy_from_slice(&((parent_ref & 0xFFFF) as u16).to_le_bytes());

        if !self.dev.write_sector(base_lba, &sec) {
            self.free_chain(dir_cluster);
            return Err("Disk write error initializing directory.");
        }

        if let Err(e) = self.create_dir_entry(parent_cluster, &leaf, ATTR_DIRECTORY, dir_cluster, 0) {
            self.free_chain(dir_cluster);
            return Err(e);
        }
        Ok(())
    }

    fn remove(&self, path: &str) -> Result<(), &'static str> {
        let (parent_cluster, leaf) = self.resolve_parent(path)?;
        let entries = self.read_dir_cluster(parent_cluster)?;
        let ent = entries
            .into_iter()
            .find(|e| e.name.eq_ignore_ascii_case(&leaf) || format_sfn(&e.short_name).eq_ignore_ascii_case(&leaf))
            .ok_or("File or directory not found.")?;

        if ent.is_dir {
            let children = self.read_dir_cluster(ent.first_cluster)?;
            if children.iter().any(|c| c.name != "." && c.name != "..") {
                return Err("Directory is not empty.");
            }
        }

        // Mark LFN entries as deleted
        for (lba, off) in ent.lfn_slots {
            let mut sec = [0u8; 512];
            if self.dev.read_sector(lba, &mut sec) {
                sec[off] = 0xE5;
                let _ = self.dev.write_sector(lba, &sec);
            }
        }

        // Mark SFN entry as deleted
        let mut sec = [0u8; 512];
        if !self.dev.read_sector(ent.entry_lba, &mut sec) {
            return Err("Disk read error deleting entry.");
        }
        sec[ent.entry_offset] = 0xE5;
        if !self.dev.write_sector(ent.entry_lba, &sec) {
            return Err("Disk write error deleting entry.");
        }

        if ent.first_cluster >= 2 {
            self.free_chain(ent.first_cluster);
        }
        Ok(())
    }
}

fn split_path(path: &str) -> Vec<&str> {
    path.split(|c| c == '/' || c == '\\')
        .filter(|s| !s.is_empty() && *s != ".")
        .collect()
}

fn sfn_checksum(sfn: &[u8; 11]) -> u8 {
    let mut sum = 0u8;
    for &b in sfn {
        sum = sum.rotate_right(1).wrapping_add(b);
    }
    sum
}

fn decode_lfn_chunk(raw: &[u8]) -> String {
    let offsets = [
        1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30,
    ];
    let mut s = String::new();
    for &o in &offsets {
        let ch = u16::from_le_bytes([raw[o], raw[o + 1]]);
        if ch == 0x0000 || ch == 0xFFFF {
            break;
        }
        if let Some(c) = char::from_u32(ch as u32) {
            s.push(c);
        } else {
            s.push('?');
        }
    }
    s
}

fn format_sfn(sfn: &[u8; 11]) -> String {
    let name = core::str::from_utf8(&sfn[0..8]).unwrap_or("").trim_end();
    let ext = core::str::from_utf8(&sfn[8..11]).unwrap_or("").trim_end();
    if ext.is_empty() {
        name.to_string()
    } else {
        format!("{}.{}", name, ext)
    }
}

fn is_valid_sfn_char(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'$' | b'%' | b'\'' | b'-' | b'_' | b'@' | b'~' | b'`' | b'!' | b'(' | b')' | b'{' | b'}' | b'^' | b'#' | b'&'
        )
}

fn make_sfn(name: &str, existing: &[FatDirEntry]) -> ([u8; 11], bool) {
    let trimmed = name.trim();
    let (base_raw, ext_raw) = match trimmed.rfind('.') {
        Some(dot) if dot > 0 => (&trimmed[..dot], &trimmed[dot + 1..]),
        _ => (trimmed, ""),
    };

    let clean_base: Vec<u8> = base_raw
        .bytes()
        .filter(|&b| b != b' ' && b != b'.')
        .map(|b| {
            let up = b.to_ascii_uppercase();
            if is_valid_sfn_char(up) { up } else { b'_' }
        })
        .collect();
    let clean_ext: Vec<u8> = ext_raw
        .bytes()
        .filter(|&b| b != b' ' && b != b'.')
        .map(|b| {
            let up = b.to_ascii_uppercase();
            if is_valid_sfn_char(up) { up } else { b'_' }
        })
        .collect();

    let exact_83 = !base_raw.is_empty()
        && base_raw.len() <= 8
        && ext_raw.len() <= 3
        && !base_raw.contains('.')
        && base_raw.bytes().all(|b| is_valid_sfn_char(b.to_ascii_uppercase()) && !b.is_ascii_lowercase())
        && ext_raw.bytes().all(|b| is_valid_sfn_char(b.to_ascii_uppercase()) && !b.is_ascii_lowercase());

    let mut sfn = [b' '; 11];
    for (i, &b) in clean_base.iter().take(8).enumerate() {
        sfn[i] = b;
    }
    if clean_base.is_empty() {
        sfn[0] = b'_';
    }
    for (i, &b) in clean_ext.iter().take(3).enumerate() {
        sfn[8 + i] = b;
    }

    if exact_83 && !existing.iter().any(|e| e.short_name == sfn) {
        return (sfn, false);
    }

    // Generate unique ~N short name
    for n in 1u32..=9999 {
        let suffix = format!("~{}", n);
        let mut cand = [b' '; 11];
        let keep = 8usize.saturating_sub(suffix.len());
        for (i, &b) in clean_base.iter().take(keep).enumerate() {
            cand[i] = b;
        }
        let start = clean_base.len().min(keep);
        for (i, b) in suffix.bytes().enumerate() {
            if start + i < 8 {
                cand[start + i] = b;
            }
        }
        for (i, &b) in clean_ext.iter().take(3).enumerate() {
            cand[8 + i] = b;
        }
        if !existing.iter().any(|e| e.short_name == cand) {
            return (cand, true);
        }
    }

    (sfn, true)
}

fn build_lfn_records(name: &str, checksum: u8) -> Vec<[u8; 32]> {
    let mut utf16: Vec<u16> = name.encode_utf16().collect();
    utf16.push(0x0000);
    while utf16.len() % 13 != 0 {
        utf16.push(0xFFFF);
    }

    let num_chunks = utf16.len() / 13;
    let offsets = [
        1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30,
    ];
    let mut records = Vec::with_capacity(num_chunks);

    // LFN entries are stored in reverse order (last chunk first with bit 0x40 set)
    for idx in (0..num_chunks).rev() {
        let mut rec = [0u8; 32];
        let mut seq = (idx + 1) as u8;
        if idx == num_chunks - 1 {
            seq |= 0x40;
        }
        rec[0] = seq;
        rec[11] = ATTR_LFN;
        rec[12] = 0;
        rec[13] = checksum;
        rec[26] = 0;
        rec[27] = 0;

        let chunk = &utf16[idx * 13..(idx + 1) * 13];
        for (i, &o) in offsets.iter().enumerate() {
            let bytes = chunk[i].to_le_bytes();
            rec[o] = bytes[0];
            rec[o + 1] = bytes[1];
        }
        records.push(rec);
    }

    records
}

fn try_parse_vbr(dev: FatBlockDev, part_lba: u64) -> Option<Fat32Volume> {
    let mut sec = [0u8; 512];
    if !dev.read_sector(part_lba, &mut sec) {
        return None;
    }
    if sec[510] != 0x55 || sec[511] != 0xAA {
        return None;
    }
    // Skip ArnsFS disks
    if &sec[0..8] == b"ARNSFS01" {
        return None;
    }

    let bytes_per_sector = u16::from_le_bytes([sec[11], sec[12]]);
    let sectors_per_cluster = sec[13];
    let reserved_sectors = u16::from_le_bytes([sec[14], sec[15]]);
    let num_fats = sec[16];
    let root_entries = u16::from_le_bytes([sec[17], sec[18]]);
    let total_sectors_16 = u16::from_le_bytes([sec[19], sec[20]]) as u32;
    let fat_size_16 = u16::from_le_bytes([sec[22], sec[23]]);
    let total_sectors_32 = u32::from_le_bytes([sec[32], sec[33], sec[34], sec[35]]);
    let fat_size_32 = u32::from_le_bytes([sec[36], sec[37], sec[38], sec[39]]);
    let root_cluster = u32::from_le_bytes([sec[44], sec[45], sec[46], sec[47]]);

    if bytes_per_sector != 512
        || sectors_per_cluster == 0
        || !sectors_per_cluster.is_power_of_two()
        || reserved_sectors == 0
        || num_fats == 0
        || root_entries != 0
        || fat_size_16 != 0
        || fat_size_32 == 0
        || root_cluster < 2
    {
        return None;
    }

    let total_sectors = if total_sectors_32 != 0 {
        total_sectors_32
    } else {
        total_sectors_16
    };
    if total_sectors == 0 {
        return None;
    }

    let data_start_rel = reserved_sectors as u32 + (num_fats as u32) * fat_size_32;
    if total_sectors <= data_start_rel {
        return None;
    }
    let total_clusters = (total_sectors - data_start_rel) / (sectors_per_cluster as u32);
    // FAT32 spec requires >= 65525 clusters, or explicit "FAT32" signature for small test images
    let has_sig = &sec[82..87] == b"FAT32";
    if !has_sig && total_clusters < 65525 {
        return None;
    }

    let label = core::str::from_utf8(&sec[71..82])
        .unwrap_or("NO NAME")
        .trim()
        .to_string();

    Some(Fat32Volume {
        dev,
        part_lba,
        sectors_per_cluster,
        reserved_sectors,
        num_fats,
        fat_size_sectors: fat_size_32,
        root_cluster,
        total_sectors,
        label: if label.is_empty() {
            String::from("NO NAME")
        } else {
            label
        },
    })
}

fn scan_device(dev: FatBlockDev, out: &mut Vec<Fat32Volume>) {
    // 1. Check raw VBR at LBA 0 (superfloppy / unpartitioned FAT32 image)
    if let Some(vol) = try_parse_vbr(dev, 0) {
        out.push(vol);
        return;
    }

    let mut mbr = [0u8; 512];
    if !dev.read_sector(0, &mut mbr) || mbr[510] != 0x55 || mbr[511] != 0xAA {
        return;
    }

    // 2. Check GPT protective MBR (partition type 0xEE)
    let mut is_gpt = false;
    for i in 0..4usize {
        let off = 446 + i * 16;
        if mbr[off + 4] == 0xEE {
            is_gpt = true;
            break;
        }
    }

    if is_gpt {
        let mut hdr = [0u8; 512];
        if dev.read_sector(1, &mut hdr) && &hdr[0..8] == b"EFI PART" {
            let part_lba = u64::from_le_bytes(hdr[72..80].try_into().unwrap());
            let num_parts = u32::from_le_bytes(hdr[80..84].try_into().unwrap()).min(128);
            let entry_size = u32::from_le_bytes(hdr[84..88].try_into().unwrap()) as usize;
            if entry_size >= 128 && entry_size <= 512 && 512 % entry_size == 0 {
                let per_sec = 512 / entry_size;
                let sectors = (num_parts as usize + per_sec - 1) / per_sec;
                let mut sec = [0u8; 512];
                for s in 0..sectors {
                    if !dev.read_sector(part_lba + s as u64, &mut sec) {
                        break;
                    }
                    for j in 0..per_sec {
                        let off = j * entry_size;
                        let type_guid = &sec[off..off + 16];
                        if type_guid.iter().all(|&b| b == 0) {
                            continue;
                        }
                        let first_lba = u64::from_le_bytes(sec[off + 32..off + 40].try_into().unwrap());
                        if first_lba > 0 {
                            if let Some(vol) = try_parse_vbr(dev, first_lba) {
                                out.push(vol);
                            }
                        }
                    }
                }
                if !out.is_empty() {
                    return;
                }
            }
        }
    }

    // 3. Standard MBR 4 primary partitions
    for i in 0..4usize {
        let off = 446 + i * 16;
        let ptype = mbr[off + 4];
        let lba_start = u32::from_le_bytes([mbr[off + 8], mbr[off + 9], mbr[off + 10], mbr[off + 11]]) as u64;
        if ptype == 0 || lba_start == 0 {
            continue;
        }
        if let Some(vol) = try_parse_vbr(dev, lba_start) {
            out.push(vol);
        }
    }
}

/// Scan all AHCI SATA drives (and ATA slave) for FAT32 volumes and auto-mount the first one found.
pub fn init() {
    let mut found = Vec::new();
    let drives = ahci::list_drives();
    for i in 0..drives.len() {
        scan_device(FatBlockDev::Ahci(i), &mut found);
    }
    let usb_drives = usb::list_drives();
    for i in 0..usb_drives.len() {
        scan_device(FatBlockDev::Usb(i), &mut found);
    }
    if ata::probe_slave() {
        scan_device(FatBlockDev::AtaSlave, &mut found);
    }

    let mut state = FAT32.lock();
    state.active = if found.is_empty() { None } else { Some(0) };
    state.volumes = found;
}

pub fn rescan() -> usize {
    init();
    FAT32.lock().volumes.len()
}

pub fn list_volumes() -> Vec<Fat32VolumeInfo> {
    let state = FAT32.lock();
    state
        .volumes
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let total_clusters = v.total_clusters();
            Fat32VolumeInfo {
                index: i,
                device: v.dev.label(),
                part_lba: v.part_lba,
                label: v.label.clone(),
                sectors_per_cluster: v.sectors_per_cluster,
                total_clusters,
                total_bytes: (total_clusters as u64) * (v.cluster_size_bytes() as u64),
                active: state.active == Some(i),
            }
        })
        .collect()
}

pub fn mount(index: usize) -> Result<String, &'static str> {
    let mut state = FAT32.lock();
    if index >= state.volumes.len() {
        return Err("Invalid FAT32 volume index.");
    }
    state.active = Some(index);
    let v = &state.volumes[index];
    Ok(format!("{} @ LBA {} ('{}')", v.dev.label(), v.part_lba, v.label))
}

pub fn active_free_bytes() -> Option<u64> {
    let state = FAT32.lock();
    let idx = state.active?;
    let v = state.volumes.get(idx)?;
    Some((v.count_free_clusters() as u64) * (v.cluster_size_bytes() as u64))
}

fn with_active<F, R>(f: F) -> Result<R, &'static str>
where
    F: FnOnce(&Fat32Volume) -> Result<R, &'static str>,
{
    let state = FAT32.lock();
    let idx = state.active.ok_or("No FAT32 volume mounted. Run 'fat32 rescan' or 'fat32 info'.")?;
    let vol = state.volumes.get(idx).ok_or("Active FAT32 volume missing.")?;
    f(vol)
}

pub fn list_dir(path: &str) -> Result<Vec<FatDirEntry>, &'static str> {
    with_active(|v| {
        let cluster = v.resolve_dir(path)?;
        v.read_dir_cluster(cluster)
    })
}

pub fn read_file(path: &str) -> Result<Vec<u8>, &'static str> {
    with_active(|v| v.read_file(path))
}

pub fn file_size(path: &str) -> Result<u64, &'static str> {
    with_active(|v| v.file_size(path))
}

pub fn read_file_range(path: &str, offset: u64, out: &mut [u8]) -> Result<usize, &'static str> {
    with_active(|v| v.read_file_range(path, offset, out))
}

pub fn write_file(path: &str, data: &[u8]) -> Result<(), &'static str> {
    with_active(|v| v.write_file(path, data))
}

pub fn mkdir(path: &str) -> Result<(), &'static str> {
    with_active(|v| v.mkdir(path))
}

pub fn remove(path: &str) -> Result<(), &'static str> {
    with_active(|v| v.remove(path))
}
