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
    watch_dir(std::path::Path::new("crates/arns_ai/src"));
    watch_dir(std::path::Path::new("crates/arns_app/src"));
    watch_dir(std::path::Path::new("crates/arns_cc/src"));
    watch_dir(std::path::Path::new("crates/arns_codecs/src"));
    watch_dir(std::path::Path::new("crates/arns_css/src"));
    watch_dir(std::path::Path::new("crates/arns_gb/src"));
    watch_dir(std::path::Path::new("crates/arns_goldsrc/src"));
    watch_dir(std::path::Path::new("crates/arns_media/src"));
    watch_dir(std::path::Path::new("crates/arns_net/src"));
    watch_dir(std::path::Path::new("crates/arns_render/src"));
    watch_dir(std::path::Path::new("crates/arns_tts/src"));
    watch_dir(std::path::Path::new("crates/arns_ui/src"));
    watch_dir(std::path::Path::new("crates/rusty_h264-accel/src"));
    watch_dir(std::path::Path::new("crates/rusty_h265/src"));
    watch_dir(std::path::Path::new("crates/oxideav_ac3/src"));
    println!("cargo:rerun-if-changed=kernel/Cargo.toml");
    println!("cargo:rerun-if-changed=kernel/x86_64-arns_os.json");
    println!("cargo:rerun-if-env-changed=ARNS_SELFTEST");

    let profile = std::env::var("PROFILE").unwrap_or_else(|_| "debug".to_string());
    let mut cmd = Command::new("cargo");
    cmd.arg("build").current_dir("kernel");
    if profile == "release" {
        cmd.arg("--release");
    }
    if std::env::var("ARNS_SELFTEST").is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true")) {
        cmd.args(["--features", "selftest"]);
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
    // Also patch bootloader-x86_64-bios-stage-2's hardcoded 1280x720 VESA cap to
    // 1366x768 so bare-metal laptops (1366x768 / 1024x768) use their native/HD panel
    // instead of falling back to 800x600 (without picking external-only 1400x1050+ modes).
    if let Ok(mut img) = fs::read(&bios_path) {
        let mut modified = false;
        if img.len() >= 512 && img[446] == 0x80 && img[447..450] == [0, 0, 0] {
            img[447] = 0x00; // Start Head 0
            img[448] = 0x02; // Start Sector 2 (LBA 1)
            img[449] = 0x00; // Start Cylinder 0
            img[451] = 0xFE; // End Head 254
            img[452] = 0xFF; // End Sector 63 / Cyl high
            img[453] = 0xFF; // End Cylinder low
            modified = true;
        }
        // Locate BIOS stage-2 partition (type 0x20) and raise its hardcoded VESA cap:
        //   cmp word ptr [esp+0x10], 1281 (0x0501) ; setb bl
        //   cmp word ptr [esp+0x20],  721 (0x02D1) ; setb bh
        // -> 1367 (0x0557) x 769 (0x0301) (allows up to 1366x768, incl. 1280x768 & 1024x768)
        if img.len() >= 512 && img[446 + 4] == 0x20 {
            let lba = u32::from_le_bytes([img[454], img[455], img[456], img[457]]) as usize;
            let secs = u32::from_le_bytes([img[458], img[459], img[460], img[461]]) as usize;
            let start = lba.saturating_mul(512);
            let end = start.saturating_add(secs.saturating_mul(512)).min(img.len());
            const VESA_CAP_SIG: [u8; 20] = [
                0x67, 0x81, 0x7C, 0x24, 0x10, 0x01, 0x05, 0x0F, 0x92, 0xC3,
                0x67, 0x81, 0x7C, 0x24, 0x20, 0xD1, 0x02, 0x0F, 0x92, 0xC7,
            ];
            if start < end {
                if let Some(rel) = img[start..end]
                    .windows(VESA_CAP_SIG.len())
                    .position(|w| w == VESA_CAP_SIG)
                {
                    let pos = start + rel;
                    let max_w: u16 = 1367; // width <= 1366
                    let max_h: u16 = 769;  // height <= 768
                    img[pos + 5..pos + 7].copy_from_slice(&max_w.to_le_bytes());
                    img[pos + 15..pos + 17].copy_from_slice(&max_h.to_le_bytes());
                    modified = true;
                }
            }
        }
        if modified {
            let _ = fs::write(&bios_path, &img);
        }
    }

    // Keep UEFI's active GOP display mode untouched (None/None) so real GPUs
    // (NVIDIA/AMD over DisplayPort/HDMI) never drop monitor sync via gop.set_mode().
    let uefi_cfg = bootloader::BootConfig::default();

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
