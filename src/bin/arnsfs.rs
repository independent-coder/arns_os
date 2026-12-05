use std::collections::BTreeMap;
use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

const DISK_IMG: &str = "arns_disk.img";
const DISK_SIZE: usize = 1024 * 1024 * 1024;
const MAGIC: &[u8; 8] = b"ARNSFS01";

fn load_disk(path: &str) -> BTreeMap<String, Vec<u8>> {
    let mut files = BTreeMap::new();
    let Ok(raw) = fs::read(path) else {
        return files;
    };
    if raw.len() < 16 || &raw[0..8] != MAGIC {
        eprintln!("Warning: '{}' is not a valid ARNSFS01 image, starting fresh.", path);
        return files;
    }
    let total_len = u32::from_le_bytes([raw[8], raw[9], raw[10], raw[11]]) as usize;
    let file_count = u32::from_le_bytes([raw[12], raw[13], raw[14], raw[15]]) as usize;
    if total_len < 16 || total_len > raw.len() {
        return files;
    }
    let mut pos = 16usize;
    for _ in 0..file_count {
        if pos + 2 > total_len {
            break;
        }
        let nlen = u16::from_le_bytes([raw[pos], raw[pos + 1]]) as usize;
        pos += 2;
        if pos + nlen + 4 > total_len {
            break;
        }
        let name = String::from_utf8_lossy(&raw[pos..pos + nlen]).to_string();
        pos += nlen;
        let dlen = u32::from_le_bytes([raw[pos], raw[pos + 1], raw[pos + 2], raw[pos + 3]]) as usize;
        pos += 4;
        if pos + dlen > total_len {
            break;
        }
        files.insert(name, raw[pos..pos + dlen].to_vec());
        pos += dlen;
    }
    files
}

fn save_disk(path: &str, files: &BTreeMap<String, Vec<u8>>) {
    let mut raw = Vec::new();
    raw.extend_from_slice(MAGIC);
    raw.extend_from_slice(&0u32.to_le_bytes());
    raw.extend_from_slice(&(files.len() as u32).to_le_bytes());

    for (name, data) in files {
        let nb = name.as_bytes();
        let nlen = nb.len().min(u16::MAX as usize);
        if raw.len() + 2 + nlen + 4 + data.len() > DISK_SIZE {
            eprintln!("Warning: disk full (128 MiB), skipping '{}'", name);
            continue;
        }
        raw.extend_from_slice(&(nlen as u16).to_le_bytes());
        raw.extend_from_slice(&nb[..nlen]);
        raw.extend_from_slice(&(data.len() as u32).to_le_bytes());
        raw.extend_from_slice(data);
    }

    let total_len = raw.len() as u32;
    raw[8..12].copy_from_slice(&total_len.to_le_bytes());
    raw.resize(DISK_SIZE, 0);

    let mut f = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(path)
        .expect("Failed to open arns_disk.img for writing");
    f.write_all(&raw).expect("Failed to write arns_disk.img");
}

fn usage() {
    println!("ArnsFS Host Tool (interacts with arns_disk.img)");
    println!("Usage: cargo run --bin arnsfs -- <command> [args]");
    println!("  ls                     - List files in arns_disk.img");
    println!("  cat <name>             - Print file content");
    println!("  put <host_path> [name] - Copy a Windows file into arns_disk.img");
    println!("  get <name> [out_path]  - Extract a file from arns_disk.img to Windows");
    println!("  rm <name>              - Delete a file from arns_disk.img");
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() {
        usage();
        return;
    }

    let mut files = load_disk(DISK_IMG);
    match args[0].as_str() {
        "ls" => {
            if files.is_empty() {
                println!("(arns_disk.img is empty)");
            } else {
                for (name, data) in &files {
                    println!("  {:>7} B  {}", data.len(), name);
                }
            }
        }
        "cat" => {
            let Some(name) = args.get(1) else {
                usage();
                return;
            };
            match files.get(name) {
                Some(data) => print!("{}", String::from_utf8_lossy(data)),
                None => eprintln!("File not found: '{}'", name),
            }
        }
        "put" => {
            let Some(src) = args.get(1) else {
                usage();
                return;
            };
            let dest_name = args.get(2).cloned().unwrap_or_else(|| {
                Path::new(src)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("file")
                    .to_string()
            });
            let data = fs::read(src).expect("Failed to read host file");
            let len = data.len();
            files.insert(dest_name.clone(), data);
            save_disk(DISK_IMG, &files);
            println!("Copied '{}' -> '{}' ({} bytes) in {}", src, dest_name, len, DISK_IMG);
        }
        "get" => {
            let Some(name) = args.get(1) else {
                usage();
                return;
            };
            let out = match args.get(2) {
                Some(p) => p.clone(),
                None => {
                    let _ = fs::create_dir_all("exports");
                    format!("exports/{}", name)
                }
            };
            match files.get(name) {
                Some(data) => {
                    fs::write(&out, data).expect("Failed to write output file");
                    println!("Extracted '{}' -> '{}' ({} bytes)", name, out, data.len());
                }
                None => eprintln!("File not found: '{}'", name),
            }
        }
        "rm" => {
            let Some(name) = args.get(1) else {
                usage();
                return;
            };
            if files.remove(name).is_some() {
                save_disk(DISK_IMG, &files);
                println!("Removed '{}' from {}", name, DISK_IMG);
            } else {
                eprintln!("File not found: '{}'", name);
            }
        }
        _ => usage(),
    }
}
