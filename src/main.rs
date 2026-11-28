use std::process::Command;

fn main() {
    let bios_path = env!("BIOS_PATH");
    let mut cmd = Command::new("qemu-system-x86_64");
    cmd.arg("-drive")
        .arg(format!("format=raw,file={}", bios_path))
        .args([
            "-audiodev", "sdl,id=snd0",
            "-machine", "pcspk-audiodev=snd0",
            "-accel", "whpx,kernel-irqchip=off",
        ]);

    let status = cmd.status().expect("Failed to launch qemu-system-x86_64");
    if !status.success() {
        std::process::exit(status.code().unwrap_or(1));
    }
}
