pub mod ac97;
pub mod ahci;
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

/// Trait implemented by Ethernet NIC drivers (see `e1000.rs` and `rtl8168.rs`).
/// Any driver implementing this trait automatically gets ARP, IPv4, DHCP, DNS,
/// ICMP (`ping`), TCP, and HTTPS / TLS 1.3 (`curl`).
pub trait NetDevice: Send {
    fn name(&self) -> &'static str;
    fn mac_address(&self) -> [u8; 6];
    fn link_up(&self) -> bool;
    fn send_frame(&mut self, frame: &[u8]) -> bool;
    fn recv_frame(&mut self, out: &mut [u8]) -> Option<usize>;
}
