pub mod fat32;
pub mod ntfs;
pub mod ramfs;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

/// Unified VFS file reader across NTFS (`/ntfs/...`, `/ntfsN/...`), FAT32 (`/fat/...`),
/// active shell working directory (NTFS/FAT32), and ArnsFS (`ramfs`).
pub fn read_any(path: &str) -> Result<Vec<u8>, String> {
    if let Some(sub) = path.strip_prefix("/ntfs/") {
        return ntfs::read_file(sub).map_err(|e| format!("NTFS read error: {}", e));
    }
    if path.starts_with("/ntfs")
        && path[5..]
            .chars()
            .next()
            .map(|c| c.is_ascii_digit())
            .unwrap_or(false)
    {
        if let Some((num_s, rest)) = path[5..].split_once('/') {
            if let Ok(vidx) = num_s.parse::<usize>() {
                if !ntfs::select_volume(vidx) {
                    return Err(format!("NTFS volume {} not found", vidx));
                }
                return ntfs::read_file(rest)
                    .map_err(|e| format!("NTFS{} read error: {}", vidx, e));
            }
        }
    }
    if let Some(sub) = path.strip_prefix("/fat/") {
        return fat32::read_file(sub).map_err(|e| format!("FAT32 read error: {}", e));
    }
    let (in_ntfs, ncwd) = crate::shell::cwd_is_ntfs();
    if in_ntfs {
        let full = crate::shell::resolve_fat_path(&ncwd, path);
        return ntfs::read_file(&full)
            .map_err(|e| format!("NTFS read error ({}): {}", full, e));
    }
    let (in_fat, fcwd) = crate::shell::cwd_is_fat32();
    if in_fat {
        let full = crate::shell::resolve_fat_path(&fcwd, path);
        return fat32::read_file(&full)
            .map_err(|e| format!("FAT32 read error ({}): {}", full, e));
    }
    let resolved = crate::shell::resolve_arns_path(path);
    ramfs::read(&resolved)
        .or_else(|| ramfs::read(path))
        .ok_or_else(|| format!("File not found: '{}'", path))
}
