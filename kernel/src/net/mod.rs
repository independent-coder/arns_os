pub mod ftpd;
pub mod http;
pub mod httpd;
pub mod sshd;
pub mod tls13;
pub mod torrent;

use alloc::boxed::Box;
use crate::vga_buffer::{self, Color};
use crate::{e1000, interrupts, println, ramfs, rtl8125, rtl8168};

#[allow(unused_imports)]
pub use arns_net::*;

fn kernel_net_print(color: u8, msg: &str) {
    match color {
        arns_net::host::COLOR_YELLOW => {
            vga_buffer::set_color(Color::Yellow, Color::Black);
            println!("{}", msg);
            vga_buffer::clear_color();
        }
        arns_net::host::COLOR_GREEN => {
            vga_buffer::set_color(Color::LightGreen, Color::Black);
            println!("{}", msg);
            vga_buffer::clear_color();
        }
        _ => println!("{}", msg),
    }
}

/// Probe all registered Ethernet NIC drivers, wire `arns_net` host callbacks, and auto-DHCP.
/// To add a new NIC driver, implement `arns_net::NetDevice` and add a probe line here!
pub fn init() {
    arns_net::host::init_host(arns_net::host::NetHostFns {
        ticks: interrupts::ticks,
        timer_hz: interrupts::TIMER_HZ,
        hlt: x86_64::instructions::hlt,
        print_line: kernel_net_print,
        save_file: ramfs::write,
    });
    if let Some(dev) = e1000::probe() {
        arns_net::set_device(Box::new(dev));
    } else if let Some(dev) = rtl8125::probe() {
        arns_net::set_device(Box::new(dev));
    } else if let Some(dev) = rtl8168::probe() {
        arns_net::set_device(Box::new(dev));
    }
    arns_net::auto_dhcp_on_boot();
}
