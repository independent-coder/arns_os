use alloc::string::String;
use alloc::vec::Vec;
use spin::RwLock;

/// Host callbacks injected by the kernel (or a test harness) so `arns_media`
/// stays 100% `#![no_std]` and decoupled from kernel filesystems/networking.
#[derive(Clone, Copy)]
pub struct MediaHostFns {
    pub free_ram_bytes: fn() -> usize,
    pub file_size: fn(path: &str) -> Option<usize>,
    pub read_file_range: fn(path: &str, offset: usize, len: usize) -> Option<Vec<u8>>,
    pub ntfs_file_size: fn(path: &str) -> Option<usize>,
    pub ntfs_read_file_range: fn(path: &str, offset: usize, len: usize) -> Option<Vec<u8>>,
    pub http_fetch_range_with_total:
        fn(url: &str, offset: usize, len: usize) -> Result<(Vec<u8>, Option<usize>), String>,
}

fn default_free_ram() -> usize {
    usize::MAX
}

fn default_file_size(_path: &str) -> Option<usize> {
    None
}

fn default_read_file_range(_path: &str, _offset: usize, _len: usize) -> Option<Vec<u8>> {
    None
}

fn default_http_fetch_range(
    _url: &str,
    _offset: usize,
    _len: usize,
) -> Result<(Vec<u8>, Option<usize>), String> {
    Err(String::from("HTTP Range host callback not initialized"))
}

static HOST: RwLock<MediaHostFns> = RwLock::new(MediaHostFns {
    free_ram_bytes: default_free_ram,
    file_size: default_file_size,
    read_file_range: default_read_file_range,
    ntfs_file_size: default_file_size,
    ntfs_read_file_range: default_read_file_range,
    http_fetch_range_with_total: default_http_fetch_range,
});

/// Register kernel callbacks once during boot.
pub fn init_host(fns: MediaHostFns) {
    *HOST.write() = fns;
}

#[inline]
pub fn free_ram_bytes() -> usize {
    (HOST.read().free_ram_bytes)()
}

#[inline]
pub fn file_size(path: &str) -> Option<usize> {
    (HOST.read().file_size)(path)
}

#[inline]
pub fn read_file_range(path: &str, offset: usize, len: usize) -> Option<Vec<u8>> {
    (HOST.read().read_file_range)(path, offset, len)
}

#[inline]
pub fn ntfs_file_size(path: &str) -> Option<usize> {
    (HOST.read().ntfs_file_size)(path)
}

#[inline]
pub fn ntfs_read_file_range(path: &str, offset: usize, len: usize) -> Option<Vec<u8>> {
    (HOST.read().ntfs_read_file_range)(path, offset, len)
}

#[inline]
pub fn http_fetch_range_with_total(
    url: &str,
    offset: usize,
    len: usize,
) -> Result<(Vec<u8>, Option<usize>), String> {
    (HOST.read().http_fetch_range_with_total)(url, offset, len)
}
