use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn watch_dir(dir: &std::path::Path) {
    println!("cargo:rerun-if-changed={}", dir.display());
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                watch_dir(&p);
            } else {
                println!("cargo:rerun-if-changed={}", p.display());
            }
        }
    }
}

fn main() {
    watch_dir(std::path::Path::new("kernel/src"));
    watch_dir(std::path::Path::new("crates/rusty_h264-accel/src"));
    println!("cargo:rerun-if-changed=kernel/Cargo.toml");
    println!("cargo:rerun-if-changed=kernel/x86_64-arns_os.json");

    let profile = std::env::var("PROFILE").unwrap_or_else(|_| "debug".to_string());
    let mut cmd = Command::new("cargo");
    cmd.arg("build").current_dir("kernel");
    if profile == "release" {
        cmd.arg("--release");
    }
    // Strip host user home path from compiled binary (no PII in panic/debug paths)
    if let Ok(home) = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")) {
        let mut flags = String::from(
            "-C relocation-model=static -C link-arg=-no-pie -C link-arg=--image-base=0xFFFFFFFF80000000 -C link-arg=-z -C link-arg=separate-loadable-segments --cfg aes_force_soft --cfg polyval_force_soft",
        );
        flags.push_str(&format!(" --remap-path-prefix={}=/src", home));
        cmd.env("CARGO_ENCODED_RUSTFLAGS", flags.replace(' ', "\x1f"));
    }

    let status = cmd.status().expect("Failed to invoke cargo build for kernel");
    assert!(status.success(), "Kernel build failed");

    let kernel = PathBuf::from("kernel")
        .join("target")
        .join("x86_64-arns_os")
        .join(&profile)
        .join("arns_os");

    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let bios_path = out_dir.join("bios.img");
    let uefi_path = out_dir.join("uefi.img");

    let mut boot_cfg = bootloader::BootConfig::default();
    boot_cfg.frame_buffer.minimum_framebuffer_width = Some(1024);
    boot_cfg.frame_buffer.minimum_framebuffer_height = Some(768);

    bootloader::BiosBoot::new(&kernel)
        .set_boot_config(&boot_cfg)
        .create_disk_image(&bios_path)
        .expect("Failed to create BIOS disk image");

    // Patch MBR entry 0 CHS start/end (00 02 00 / FE FF FF) so strict legacy BIOSes
    // (e.g. HP InsydeH2O) recognize the USB stick as bootable.
    if let Ok(mut img) = fs::read(&bios_path) {
        if img.len() >= 512 && img[446] == 0x80 && img[447..450] == [0, 0, 0] {
            img[447] = 0x00; // Start Head 0
            img[448] = 0x02; // Start Sector 2 (LBA 1)
            img[449] = 0x00; // Start Cylinder 0
            img[451] = 0xFE; // End Head 254
            img[452] = 0xFF; // End Sector 63 / Cyl high
            img[453] = 0xFF; // End Cylinder low
            let _ = fs::write(&bios_path, &img);
        }
    }

    let mut uefi_cfg = bootloader::BootConfig::default();
    uefi_cfg.frame_buffer.minimum_framebuffer_width = Some(1920);
    uefi_cfg.frame_buffer.minimum_framebuffer_height = Some(1080);

    bootloader::UefiBoot::new(&kernel)
        .set_boot_config(&uefi_cfg)
        .create_disk_image(&uefi_path)
        .expect("Failed to create UEFI disk image");

    // Copy both images into ./dist/ for easy USB flashing
    let dist_dir = PathBuf::from("dist");
    let _ = fs::create_dir_all(&dist_dir);
    let _ = fs::copy(&bios_path, dist_dir.join("arns_os_bios.img"));
    let _ = fs::copy(&uefi_path, dist_dir.join("arns_os_uefi.img"));

    println!("cargo:rustc-env=BIOS_PATH={}", bios_path.display());
    println!("cargo:rustc-env=UEFI_PATH={}", uefi_path.display());
}
