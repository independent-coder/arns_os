use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use std::process::Command;

const DISK_IMG: &str = "arns_disk.img";
const DISK_SIZE: u64 = 2 * 1024 * 1024; // 2 MiB persistent ArnsFS disk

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
    }
}

fn main() {
    ensure_disk_image();

    let bios_path = env!("BIOS_PATH");
    let mut cmd = Command::new("qemu-system-x86_64");
    cmd.arg("-drive")
        .arg(format!("format=raw,file={},index=0,media=disk", bios_path))
        .args(["-device", "ich9-ahci,id=ahci"])
        .arg("-drive")
        .arg(format!("id=arnsdisk,file={},format=raw,if=none", DISK_IMG))
        .args([
            "-m", "256M",
            "-device", "ide-hd,drive=arnsdisk,bus=ahci.0",
            "-audiodev", "sdl,id=snd0",
            "-machine", "pcspk-audiodev=snd0",
            "-accel", "whpx,kernel-irqchip=off",
        ]);

    let status = cmd.status().expect("Failed to launch qemu-system-x86_64");
    if !status.success() {
        std::process::exit(status.code().unwrap_or(1));
    }
}
