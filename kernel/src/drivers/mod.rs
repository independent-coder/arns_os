pub mod ac97;
pub mod ahci;
pub mod amdgpu;
pub mod ata;
pub mod e1000;
pub mod fb;
pub mod hda;
pub mod mouse;
pub mod nvme;
pub mod pci;
pub mod rtc;
pub mod rtl8125;
pub mod rtl8168;
pub mod sound;
pub mod usb;
pub mod xhci;

/// Trait implemented by Ethernet NIC drivers (defined in `crates/arns_net`).
/// Any driver implementing this trait automatically gets ARP, IPv4, DHCP, DNS,
/// ICMP (`ping`), TCP, and HTTPS / TLS 1.3 (`curl`).
pub use arns_net::NetDevice;
