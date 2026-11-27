use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use spin::Mutex;

static FS: Mutex<BTreeMap<String, Vec<u8>>> = Mutex::new(BTreeMap::new());

pub fn init() {
    let mut fs = FS.lock();
    fs.insert(
        "readme.txt".to_string(),
        b"Welcome to ArnsOS RAM filesystem!\nCommands: ls, cat, write, append, touch, rm\n".to_vec(),
    );
}

pub fn list() -> Vec<(String, usize)> {
    let fs = FS.lock();
    fs.iter().map(|(k, v)| (k.clone(), v.len())).collect()
}

pub fn read(name: &str) -> Option<Vec<u8>> {
    let fs = FS.lock();
    fs.get(name).cloned()
}

pub fn write(name: &str, data: &[u8]) {
    let mut fs = FS.lock();
    fs.insert(name.to_string(), data.to_vec());
}

pub fn append(name: &str, data: &[u8]) {
    let mut fs = FS.lock();
    let entry = fs.entry(name.to_string()).or_default();
    if !entry.is_empty() && !entry.ends_with(b"\n") {
        entry.push(b'\n');
    }
    entry.extend_from_slice(data);
}

pub fn touch(name: &str) {
    let mut fs = FS.lock();
    fs.entry(name.to_string()).or_default();
}

pub fn remove(name: &str) -> bool {
    let mut fs = FS.lock();
    fs.remove(name).is_some()
}
