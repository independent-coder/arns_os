use std::fs::OpenOptions;
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::Command;

const DISK_IMG: &str = "arns_disk.img";
const DISK_SIZE: u64 = 5 * 1024 * 1024 * 1024; // 5 GiB persistent ArnsFS disk
const FAT32_IMG: &str = "fat32_disk.img";
const FAT32_SECTORS: u32 = 131_072; // 64 MiB persistent FAT32 test disk

fn ensure_disk_image() {
    if !Path::new(DISK_IMG).exists() {
        let mut f = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(DISK_IMG)
            .expect("Failed to create arns_disk.img");
        // Stamp ARNSFS01 magic header so kernel recognizes this dedicated disk safely
        let mut header = [0u8; 512];
        header[0..8].copy_from_slice(b"ARNSFS01");
        f.write_all(&header).expect("Failed to write ArnsFS header");
        f.set_len(DISK_SIZE).expect("Failed to size arns_disk.img");
    } else if let Ok(f) = OpenOptions::new().write(true).open(DISK_IMG) {
        // Transparently expand existing smaller disk images (e.g. 2 MiB -> 64 MiB) without losing data
        if let Ok(meta) = f.metadata() {
            if meta.len() < DISK_SIZE {
                let _ = f.set_len(DISK_SIZE);
            }
        }
    }
}

fn ensure_fat32_image() {
    if Path::new(FAT32_IMG).exists() {
        return;
    }
    let mut f = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(FAT32_IMG)
        .expect("Failed to create fat32_disk.img");
    f.set_len((FAT32_SECTORS as u64) * 512)
        .expect("Failed to size fat32_disk.img");

    let part_lba: u32 = 2048;
    let part_sectors: u32 = FAT32_SECTORS - part_lba; // 129,024 sectors
    let reserved: u16 = 32;
    let num_fats: u8 = 2;
    let fat_size: u32 = 1008; // 1008 * 128 = 129,024 entries (> 65,525 clusters -> spec FAT32)

    // 1. MBR at LBA 0 with 1 FAT32 LBA partition (type 0x0C)
    let mut mbr = [0u8; 512];
    mbr[446 + 4] = 0x0C;
    mbr[446 + 8..446 + 12].copy_from_slice(&part_lba.to_le_bytes());
    mbr[446 + 12..446 + 16].copy_from_slice(&part_sectors.to_le_bytes());
    mbr[510] = 0x55;
    mbr[511] = 0xAA;
    f.seek(SeekFrom::Start(0)).unwrap();
    f.write_all(&mbr).unwrap();

    // 2. FAT32 VBR at LBA 2048 (and backup at +6)
    let mut vbr = [0u8; 512];
    vbr[0..3].copy_from_slice(&[0xEB, 0x58, 0x90]);
    vbr[3..11].copy_from_slice(b"ARNSOS  ");
    vbr[11..13].copy_from_slice(&512u16.to_le_bytes());
    vbr[13] = 1; // 1 sector per cluster (512 B)
    vbr[14..16].copy_from_slice(&reserved.to_le_bytes());
    vbr[16] = num_fats;
    vbr[21] = 0xF8;
    vbr[24..26].copy_from_slice(&63u16.to_le_bytes());
    vbr[26..28].copy_from_slice(&255u16.to_le_bytes());
    vbr[28..32].copy_from_slice(&part_lba.to_le_bytes());
    vbr[32..36].copy_from_slice(&part_sectors.to_le_bytes());
    vbr[36..40].copy_from_slice(&fat_size.to_le_bytes());
    vbr[44..48].copy_from_slice(&2u32.to_le_bytes()); // root_cluster = 2
    vbr[48..50].copy_from_slice(&1u16.to_le_bytes()); // fs_info = 1
    vbr[50..52].copy_from_slice(&6u16.to_le_bytes()); // backup_boot = 6
    vbr[64] = 0x80;
    vbr[66] = 0x29;
    vbr[67..71].copy_from_slice(&0x4152_4E53u32.to_le_bytes());
    vbr[71..82].copy_from_slice(b"ARNSFAT32  ");
    vbr[82..90].copy_from_slice(b"FAT32   ");
    vbr[510] = 0x55;
    vbr[511] = 0xAA;
    f.seek(SeekFrom::Start((part_lba as u64) * 512)).unwrap();
    f.write_all(&vbr).unwrap();
    f.seek(SeekFrom::Start(((part_lba + 6) as u64) * 512)).unwrap();
    f.write_all(&vbr).unwrap();

    // 3. FSInfo at LBA 2049
    let mut fsinfo = [0u8; 512];
    fsinfo[0..4].copy_from_slice(&0x4161_5252u32.to_le_bytes());
    fsinfo[484..488].copy_from_slice(&0x6141_7272u32.to_le_bytes());
    fsinfo[488..492].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    fsinfo[492..496].copy_from_slice(&4u32.to_le_bytes());
    fsinfo[508..512].copy_from_slice(&0xAA55_0000u32.to_le_bytes());
    f.seek(SeekFrom::Start(((part_lba + 1) as u64) * 512)).unwrap();
    f.write_all(&fsinfo).unwrap();

    // 4. FAT1 and FAT2 first sector (clusters 0, 1, 2=root, 3=HELLO.TXT)
    let mut fat0 = [0u8; 512];
    fat0[0..4].copy_from_slice(&0x0FFF_FFF8u32.to_le_bytes());
    fat0[4..8].copy_from_slice(&0x0FFF_FFFFu32.to_le_bytes());
    fat0[8..12].copy_from_slice(&0x0FFF_FFFFu32.to_le_bytes());
    fat0[12..16].copy_from_slice(&0x0FFF_FFFFu32.to_le_bytes());
    let fat1_lba = part_lba + (reserved as u32);
    let fat2_lba = fat1_lba + fat_size;
    f.seek(SeekFrom::Start((fat1_lba as u64) * 512)).unwrap();
    f.write_all(&fat0).unwrap();
    f.seek(SeekFrom::Start((fat2_lba as u64) * 512)).unwrap();
    f.write_all(&fat0).unwrap();

    // 5. Root directory (cluster 2) + HELLO.TXT (cluster 3)
    let data_lba = fat2_lba + fat_size;
    let hello = b"Welcome to ArnsOS FAT32 on AHCI SATA DMA!\nYou can read, write, mkdir, and copy files between ArnsFS and FAT32.\n";
    let mut root = [0u8; 512];
    // Entry 0: Volume label
    root[0..11].copy_from_slice(b"ARNSFAT32  ");
    root[11] = 0x08;
    // Entry 1: HELLO.TXT -> cluster 3
    root[32..43].copy_from_slice(b"HELLO   TXT");
    root[32 + 11] = 0x20;
    root[32 + 26..32 + 28].copy_from_slice(&3u16.to_le_bytes());
    root[32 + 28..32 + 32].copy_from_slice(&(hello.len() as u32).to_le_bytes());
    f.seek(SeekFrom::Start((data_lba as u64) * 512)).unwrap();
    f.write_all(&root).unwrap();

    let mut cluster3 = [0u8; 512];
    cluster3[..hello.len()].copy_from_slice(hello);
    f.seek(SeekFrom::Start(((data_lba + 1) as u64) * 512)).unwrap();
    f.write_all(&cluster3).unwrap();
}

fn read_host_clipboard() -> Vec<u8> {
    #[cfg(target_os = "windows")]
    let out = Command::new("powershell")
        .args(["-NoProfile", "-Command", "Get-Clipboard -Raw"])
        .output();
    #[cfg(target_os = "macos")]
    let out = Command::new("pbpaste").output();
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    let out = Command::new("xclip").args(["-o", "-selection", "clipboard"]).output();

    let Ok(o) = out else {
        return Vec::new();
    };
    let s = String::from_utf8_lossy(&o.stdout);
    let trimmed = s.trim_end_matches(|c| c == '\r' || c == '\n');
    let bytes = trimmed.as_bytes();
    bytes[..bytes.len().min(4096)].to_vec()
}

/// Spawns a local host-to-guest clipboard bridge on `127.0.0.1:19847`
/// (reachable from QEMU guest via `http://10.0.2.2:19847/clip` on Ctrl+Shift+V).
fn spawn_clipboard_bridge() {
    let Ok(listener) = TcpListener::bind("127.0.0.1:19847") else {
        return;
    };
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut s = stream;
            let mut req_buf = [0u8; 512];
            let _ = s.read(&mut req_buf);
            let data = read_host_clipboard();
            let hdr = format!(
                "HTTP/1.0 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                data.len()
            );
            let _ = s.write_all(hdr.as_bytes());
            let _ = s.write_all(&data);
            let _ = s.flush();
        }
    });
}

fn main() {
    ensure_disk_image();
    ensure_fat32_image();
    spawn_clipboard_bridge();

    let uefi_mode = std::env::args().any(|a| a == "--uefi");
    let xhci_hid = std::env::args().any(|a| a == "--xhci-hid");
    let boot_path = if uefi_mode {
        env!("UEFI_PATH")
    } else {
        env!("BIOS_PATH")
    };
    let mut cmd = Command::new("qemu-system-x86_64");
    if uefi_mode {
        let ovmf = r"C:\Program Files\qemu\share\edk2-x86_64-code.fd";
        if Path::new(ovmf).exists() {
            cmd.args(["-drive", &format!("if=pflash,format=raw,readonly=on,file={}", ovmf)]);
        } else {
            eprintln!("Warning: OVMF firmware not found at {}", ovmf);
        }
        if xhci_hid {
            cmd.args(["-device", "qemu-xhci,id=xhci", "-device", "usb-kbd,bus=xhci.0", "-device", "usb-mouse,bus=xhci.0"]);
        } else {
            cmd.args(["-device", "qemu-xhci,id=xhci"]);
        }
    }
    cmd.arg("-drive")
        .arg(format!("format=raw,file={},index=0,media=disk", boot_path))
        .args(["-device", "ich9-ahci,id=ahci"])
        .arg("-drive")
        .arg(format!("id=arnsdisk,file={},format=raw,if=none", DISK_IMG))
        .arg("-drive")
        .arg(format!("id=fatdisk,file={},format=raw,if=none", FAT32_IMG))
        .args([
            "-cpu", "max",
            "-m", "4G",
            "-smp", "4",
            "-device", "VGA,vgamem_mb=64",
            "-nic", "user,model=e1000,hostfwd=tcp::8080-:80,hostfwd=tcp::2121-:21,hostfwd=tcp::2122-:2122,hostfwd=tcp::2222-:22",
            "-device", "ide-hd,drive=arnsdisk,bus=ahci.0",
            "-device", "usb-ehci,id=ehci",
            "-device", "usb-storage,bus=ehci.0,drive=fatdisk",
            "-audiodev", "sdl,id=snd0",
            "-machine", "pcspk-audiodev=snd0",
            "-device", "AC97,audiodev=snd0",
            "-accel", "whpx,kernel-irqchip=off",
        ]);

    let status = cmd.status().expect("Failed to launch qemu-system-x86_64");
    if !status.success() {
        std::process::exit(status.code().unwrap_or(1));
    }
}
