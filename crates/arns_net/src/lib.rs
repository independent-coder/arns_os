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

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::boxed::Box;

    struct DummyNic {
        mac: [u8; 6],
        up: bool,
    }

    impl NetDevice for DummyNic {
        fn name(&self) -> &'static str { "dummy0" }
        fn mac_address(&self) -> [u8; 6] { self.mac }
        fn link_up(&self) -> bool { self.up }
        fn send_frame(&mut self, _frame: &[u8]) -> bool { true }
        fn recv_frame(&mut self, _out: &mut [u8]) -> Option<usize> { None }
    }

    #[test]
    fn net_device_registration_and_status() {
        let mac = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
        set_device(Box::new(DummyNic { mac, up: true }));
        assert!(nic_is_present());
    }
}
