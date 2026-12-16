#![no_std]

extern crate alloc;

pub mod host;
pub mod stack;

/// Trait implemented by Ethernet NIC drivers (`e1000`, `rtl8125`, `rtl8168`, etc.).
/// Any driver implementing this trait automatically gets ARP, IPv4, DHCP, DNS,
/// ICMP (`ping`), UDP, TCP, TLS 1.3, HTTP, FTP, SSH-2, and BitTorrent.
pub trait NetDevice: Send {
    fn name(&self) -> &'static str;
    fn mac_address(&self) -> [u8; 6];
    fn link_up(&self) -> bool;
    fn send_frame(&mut self, frame: &[u8]) -> bool;
    fn recv_frame(&mut self, out: &mut [u8]) -> Option<usize>;
}

pub use stack::*;
