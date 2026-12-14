pub mod ftpd;
pub mod http;
pub mod httpd;
pub mod sshd;
pub mod torrent;

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::vec::Vec;
use spin::Mutex;

use crate::drivers::NetDevice;
use crate::vga_buffer::{self, Color};
use crate::{e1000, interrupts, println, ramfs, rtl8125, rtl8168};

pub(crate) const ETHERTYPE_ARP: u16 = 0x0806;
pub(crate) const ETHERTYPE_IPV4: u16 = 0x0800;

const IP_PROTO_ICMP: u8 = 1;
pub(crate) const IP_PROTO_TCP: u8 = 6;
const IP_PROTO_UDP: u8 = 17;

pub struct NetConfig {
    pub ip: [u8; 4],
    pub mask: [u8; 4],
    pub gateway: [u8; 4],
    pub dns: [u8; 4],
}

struct NetState {
    cfg: NetConfig,
    arp_cache: BTreeMap<[u8; 4], [u8; 6]>,
    ip_id: u16,
}

static NIC_DEV: Mutex<Option<Box<dyn NetDevice>>> = Mutex::new(None);

static NET: Mutex<NetState> = Mutex::new(NetState {
    cfg: NetConfig {
        ip: [10, 0, 2, 15],
        mask: [255, 255, 255, 0],
        gateway: [10, 0, 2, 2],
        dns: [10, 0, 2, 3],
    },
    arp_cache: BTreeMap::new(),
    ip_id: 1,
});

/// Probe all registered Ethernet NIC drivers and bind the first detected device.
/// To add a new NIC driver, implement `drivers::NetDevice` and add a probe line here!
pub fn init() {
    {
        let mut nic = NIC_DEV.lock();
        if let Some(dev) = e1000::probe() {
            *nic = Some(Box::new(dev));
        } else if let Some(dev) = rtl8125::probe() {
            *nic = Some(Box::new(dev));
        } else if let Some(dev) = rtl8168::probe() {
            *nic = Some(Box::new(dev));
        }
    }
    // Automatically acquire a real LAN IPv4 / Gateway / DNS at boot when link is up
    // (2 quick attempts; silently falls back to 10.0.2.15 if offline).
    if nic_is_present() && nic_link_up() {
        if !dhcp_inner(true, 60) {
            let _ = dhcp_inner(true, 80);
        }
    }
}

pub(crate) fn nic_is_present() -> bool {
    NIC_DEV.lock().is_some()
}

fn nic_name() -> &'static str {
    NIC_DEV
        .lock()
        .as_ref()
        .map(|d| d.name())
        .unwrap_or("None")
}

fn nic_mac() -> Option<[u8; 6]> {
    NIC_DEV.lock().as_ref().map(|d| d.mac_address())
}

fn nic_link_up() -> bool {
    NIC_DEV.lock().as_ref().map(|d| d.link_up()).unwrap_or(false)
}

fn nic_send(frame: &[u8]) -> bool {
    NIC_DEV
        .lock()
        .as_mut()
        .map(|d| d.send_frame(frame))
        .unwrap_or(false)
}

pub(crate) fn nic_recv(out: &mut [u8]) -> Option<usize> {
    NIC_DEV.lock().as_mut()?.recv_frame(out)
}

pub fn summary() -> (&'static str, bool, [u8; 6], [u8; 4], [u8; 4], [u8; 4]) {
    let name = nic_name();
    let up = nic_link_up();
    let mac = nic_mac().unwrap_or([0; 6]);
    let st = NET.lock();
    (name, up, mac, st.cfg.ip, st.cfg.gateway, st.cfg.dns)
}

pub fn parse_ipv4(s: &str) -> Option<[u8; 4]> {
    let mut parts = s.trim().split('.');
    let a = parts.next()?.parse::<u8>().ok()?;
    let b = parts.next()?.parse::<u8>().ok()?;
    let c = parts.next()?.parse::<u8>().ok()?;
    let d = parts.next()?.parse::<u8>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some([a, b, c, d])
}

fn checksum_sum(data: &[u8]) -> u32 {
    let mut sum: u32 = 0;
    let mut i = 0;
    while i + 1 < data.len() {
        sum += u16::from_be_bytes([data[i], data[i + 1]]) as u32;
        i += 2;
    }
    if i < data.len() {
        sum += (data[i] as u32) << 8;
    }
    sum
}

fn fold_checksum(mut sum: u32) -> u16 {
    while (sum >> 16) != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

fn internet_checksum(data: &[u8]) -> u16 {
    fold_checksum(checksum_sum(data))
}

fn tcp_checksum(src_ip: [u8; 4], dst_ip: [u8; 4], tcp_segment: &[u8]) -> u16 {
    let mut pseudo = [0u8; 12];
    pseudo[0..4].copy_from_slice(&src_ip);
    pseudo[4..8].copy_from_slice(&dst_ip);
    pseudo[8] = 0;
    pseudo[9] = IP_PROTO_TCP;
    pseudo[10..12].copy_from_slice(&(tcp_segment.len() as u16).to_be_bytes());
    fold_checksum(checksum_sum(&pseudo) + checksum_sum(tcp_segment))
}

fn next_hop(dst_ip: [u8; 4]) -> [u8; 4] {
    let st = NET.lock();
    for i in 0..4 {
        if (dst_ip[i] & st.cfg.mask[i]) != (st.cfg.ip[i] & st.cfg.mask[i]) {
            return st.cfg.gateway;
        }
    }
    dst_ip
}

fn send_arp_packet(opcode: u16, target_mac: [u8; 6], target_ip: [u8; 4], eth_dst: [u8; 6]) -> bool {
    let Some(my_mac) = nic_mac() else {
        return false;
    };
    let my_ip = NET.lock().cfg.ip;

    let mut frame = [0u8; 42];
    frame[0..6].copy_from_slice(&eth_dst);
    frame[6..12].copy_from_slice(&my_mac);
    frame[12..14].copy_from_slice(&ETHERTYPE_ARP.to_be_bytes());

    frame[14..16].copy_from_slice(&1u16.to_be_bytes());
    frame[16..18].copy_from_slice(&0x0800u16.to_be_bytes());
    frame[18] = 6;
    frame[19] = 4;
    frame[20..22].copy_from_slice(&opcode.to_be_bytes());
    frame[22..28].copy_from_slice(&my_mac);
    frame[28..32].copy_from_slice(&my_ip);
    frame[32..38].copy_from_slice(&target_mac);
    frame[38..42].copy_from_slice(&target_ip);

    nic_send(&frame)
}

pub(crate) fn learn_arp(ip: [u8; 4], mac: [u8; 6]) {
    NET.lock().arp_cache.insert(ip, mac);
}

pub(crate) fn handle_arp(payload: &[u8]) {
    if payload.len() < 28 {
        return;
    }
    let htype = u16::from_be_bytes([payload[0], payload[1]]);
    let ptype = u16::from_be_bytes([payload[2], payload[3]]);
    let opcode = u16::from_be_bytes([payload[6], payload[7]]);
    if htype != 1 || ptype != 0x0800 {
        return;
    }

    let mut sender_mac = [0u8; 6];
    let mut sender_ip = [0u8; 4];
    let mut target_ip = [0u8; 4];
    sender_mac.copy_from_slice(&payload[8..14]);
    sender_ip.copy_from_slice(&payload[14..18]);
    target_ip.copy_from_slice(&payload[24..28]);

    let my_ip = {
        let mut st = NET.lock();
        st.arp_cache.insert(sender_ip, sender_mac);
        st.cfg.ip
    };

    if opcode == 1 && target_ip == my_ip {
        let _ = send_arp_packet(2, sender_mac, sender_ip, sender_mac);
    }
}

fn resolve_arp(ip: [u8; 4]) -> Option<[u8; 6]> {
    if ip == [255, 255, 255, 255] {
        return Some([0xFF; 6]);
    }
    if let Some(&mac) = NET.lock().arp_cache.get(&ip) {
        return Some(mac);
    }

    let mut buf = [0u8; 2048];
    for _attempt in 0..3 {
        let _ = send_arp_packet(1, [0; 6], ip, [0xFF; 6]);
        let start = interrupts::ticks();
        while interrupts::ticks().wrapping_sub(start) < 25 {
            if let Some(len) = nic_recv(&mut buf) {
                if len >= 14 {
                    let et = u16::from_be_bytes([buf[12], buf[13]]);
                    if et == ETHERTYPE_ARP {
                        handle_arp(&buf[14..len]);
                        if let Some(&mac) = NET.lock().arp_cache.get(&ip) {
                            return Some(mac);
                        }
                    }
                }
            } else {
                x86_64::instructions::hlt();
            }
        }
    }
    None
}

fn send_ipv4_raw(src_ip: [u8; 4], dst_ip: [u8; 4], dst_mac: [u8; 6], proto: u8, payload: &[u8]) -> bool {
    let Some(my_mac) = nic_mac() else {
        return false;
    };
    let id = {
        let mut st = NET.lock();
        let id = st.ip_id;
        st.ip_id = st.ip_id.wrapping_add(1);
        id
    };

    let total_len = 20 + payload.len();
    let mut frame = Vec::with_capacity(14 + total_len);
    frame.extend_from_slice(&dst_mac);
    frame.extend_from_slice(&my_mac);
    frame.extend_from_slice(&ETHERTYPE_IPV4.to_be_bytes());

    let ip_start = frame.len();
    frame.push(0x45);
    frame.push(0x00);
    frame.extend_from_slice(&(total_len as u16).to_be_bytes());
    frame.extend_from_slice(&id.to_be_bytes());
    frame.extend_from_slice(&0x4000u16.to_be_bytes());
    frame.push(64);
    frame.push(proto);
    frame.extend_from_slice(&[0, 0]);
    frame.extend_from_slice(&src_ip);
    frame.extend_from_slice(&dst_ip);

    let csum = internet_checksum(&frame[ip_start..ip_start + 20]);
    frame[ip_start + 10..ip_start + 12].copy_from_slice(&csum.to_be_bytes());

    frame.extend_from_slice(payload);
    nic_send(&frame)
}

fn send_ipv4(dst_ip: [u8; 4], proto: u8, payload: &[u8]) -> bool {
    let hop = next_hop(dst_ip);
    let Some(dst_mac) = resolve_arp(hop) else {
        return false;
    };
    let my_ip = NET.lock().cfg.ip;
    send_ipv4_raw(my_ip, dst_ip, dst_mac, proto, payload)
}

/// Print network interface configuration, link status, and ARP table.
pub fn print_info() {
    if !nic_is_present() {
        println!("No supported Ethernet NIC detected (Intel e1000 / Realtek RTL8168).");
        return;
    }
    let mac = nic_mac().unwrap_or([0; 6]);
    let up = nic_link_up();
    let st = NET.lock();

    vga_buffer::set_color(Color::Yellow, Color::Black);
    println!("eth0: {} ({})", nic_name(), if up { "LINK UP" } else { "LINK DOWN" });
    vga_buffer::clear_color();
    println!(
        "  MAC     : {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]
    );
    println!(
        "  IPv4    : {}.{}.{}.{} / {}.{}.{}.{}",
        st.cfg.ip[0], st.cfg.ip[1], st.cfg.ip[2], st.cfg.ip[3],
        st.cfg.mask[0], st.cfg.mask[1], st.cfg.mask[2], st.cfg.mask[3]
    );
    println!(
        "  Gateway : {}.{}.{}.{}",
        st.cfg.gateway[0], st.cfg.gateway[1], st.cfg.gateway[2], st.cfg.gateway[3]
    );
    println!(
        "  DNS     : {}.{}.{}.{}",
        st.cfg.dns[0], st.cfg.dns[1], st.cfg.dns[2], st.cfg.dns[3]
    );

    if !st.arp_cache.is_empty() {
        println!("  ARP Cache:");
        for (ip, m) in st.arp_cache.iter() {
            println!(
                "    {}.{}.{}.{} -> {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
                ip[0], ip[1], ip[2], ip[3], m[0], m[1], m[2], m[3], m[4], m[5]
            );
        }
    }
}

/// Acquire IPv4, Subnet Mask, Gateway, and DNS dynamically via DHCP (UDP 68 -> 67).
pub fn dhcp() {
    let _ = dhcp_inner(false, 240);
}

fn dhcp_inner(quiet: bool, wait_ticks: u64) -> bool {
    if !nic_is_present() {
        if !quiet {
            println!("No Ethernet NIC detected.");
        }
        return false;
    }
    let Some(mac) = nic_mac() else {
        return false;
    };
    if !nic_link_up() {
        if !quiet {
            println!("DHCP: Ethernet link is DOWN (check cable).");
        }
        return false;
    }

    let xid: u32 = 0x4152_4E53 ^ (interrupts::ticks() as u32); // "ARNS"
    if !quiet {
        println!("DHCP: Sending DISCOVER...");
    }

    let build_dhcp = |msg_type: u8, req_ip: Option<[u8; 4]>, server_id: Option<[u8; 4]>| -> Vec<u8> {
        let mut p = Vec::with_capacity(300);
        p.push(1); // BOOTREQUEST
        p.push(1); // Ethernet
        p.push(6); // HLEN
        p.push(0); // HOPS
        p.extend_from_slice(&xid.to_be_bytes());
        p.extend_from_slice(&0u16.to_be_bytes()); // SECS
        p.extend_from_slice(&0x8000u16.to_be_bytes()); // FLAGS = Broadcast
        p.extend_from_slice(&[0u8; 16]); // ciaddr, yiaddr, siaddr, giaddr
        p.extend_from_slice(&mac);
        p.extend_from_slice(&[0u8; 10]); // chaddr padding
        p.extend_from_slice(&[0u8; 192]); // sname + file
        // Magic cookie
        p.extend_from_slice(&[99, 130, 83, 99]);
        // Option 53: DHCP Message Type
        p.extend_from_slice(&[53, 1, msg_type]);
        if let Some(ip) = req_ip {
            p.extend_from_slice(&[50, 4]);
            p.extend_from_slice(&ip);
        }
        if let Some(sid) = server_id {
            p.extend_from_slice(&[54, 4]);
            p.extend_from_slice(&sid);
        }
        // Option 55: Parameter Request List (Subnet, Router, DNS)
        p.extend_from_slice(&[55, 3, 1, 3, 6]);
        p.push(255); // End option
        p
    };

    let send_dhcp = |payload: &[u8]| -> bool {
        let udp_len = (8 + payload.len()) as u16;
        let mut udp = Vec::with_capacity(udp_len as usize);
        udp.extend_from_slice(&68u16.to_be_bytes());
        udp.extend_from_slice(&67u16.to_be_bytes());
        udp.extend_from_slice(&udp_len.to_be_bytes());
        udp.extend_from_slice(&0u16.to_be_bytes());
        udp.extend_from_slice(payload);
        send_ipv4_raw([0, 0, 0, 0], [255, 255, 255, 255], [0xFF; 6], IP_PROTO_UDP, &udp)
    };

    let parse_dhcp_reply = |pkt: &[u8]| -> Option<(u8, [u8; 4], [u8; 4], [u8; 4], [u8; 4], [u8; 4])> {
        if pkt.len() < 240 || pkt[0] != 2 {
            return None;
        }
        let rx_xid = u32::from_be_bytes([pkt[4], pkt[5], pkt[6], pkt[7]]);
        if rx_xid != xid {
            return None;
        }
        if &pkt[236..240] != &[99, 130, 83, 99] {
            return None;
        }
        let yiaddr = [pkt[16], pkt[17], pkt[18], pkt[19]];
        let mut msg_type = 0u8;
        let mut mask = [255, 255, 255, 0];
        let mut router = [0u8; 4];
        let mut dns = [8, 8, 8, 8];
        let mut server_id = [0u8; 4];

        let mut i = 240;
        while i < pkt.len() {
            let opt = pkt[i];
            if opt == 255 {
                break;
            }
            if opt == 0 {
                i += 1;
                continue;
            }
            if i + 1 >= pkt.len() {
                break;
            }
            let len = pkt[i + 1] as usize;
            if i + 2 + len > pkt.len() {
                break;
            }
            let val = &pkt[i + 2..i + 2 + len];
            match opt {
                53 if len >= 1 => msg_type = val[0],
                1 if len >= 4 => mask.copy_from_slice(&val[0..4]),
                3 if len >= 4 => router.copy_from_slice(&val[0..4]),
                6 if len >= 4 => dns.copy_from_slice(&val[0..4]),
                54 if len >= 4 => server_id.copy_from_slice(&val[0..4]),
                _ => {}
            }
            i += 2 + len;
        }
        Some((msg_type, yiaddr, mask, router, dns, server_id))
    };

    let wait_dhcp = |expected_type: u8| -> Option<([u8; 4], [u8; 4], [u8; 4], [u8; 4], [u8; 4])> {
        let mut buf = [0u8; 2048];
        let start = interrupts::ticks();
        while interrupts::ticks().wrapping_sub(start) < wait_ticks {
            if let Some(len) = nic_recv(&mut buf) {
                if len < 14 + 20 + 8 {
                    continue;
                }
                let et = u16::from_be_bytes([buf[12], buf[13]]);
                if et != ETHERTYPE_IPV4 {
                    continue;
                }
                let ip_hdr = &buf[14..len];
                let ihl = ((ip_hdr[0] & 0x0F) as usize) * 4;
                if ip_hdr[9] != IP_PROTO_UDP || ip_hdr.len() < ihl + 8 {
                    continue;
                }
                let udp = &ip_hdr[ihl..];
                let dst_port = u16::from_be_bytes([udp[2], udp[3]]);
                if dst_port != 68 {
                    continue;
                }
                if let Some((mt, yiaddr, mask, router, dns, sid)) = parse_dhcp_reply(&udp[8..]) {
                    if mt == expected_type {
                        return Some((yiaddr, mask, router, dns, sid));
                    }
                }
            } else {
                x86_64::instructions::hlt();
            }
        }
        None
    };

    let disc = build_dhcp(1, None, None);
    if !send_dhcp(&disc) {
        if !quiet {
            println!("DHCP: Failed to send DISCOVER.");
        }
        return false;
    }

    let Some((offered_ip, _, _, _, server_id)) = wait_dhcp(2) else {
        if !quiet {
            println!("DHCP: Timeout waiting for OFFER.");
        }
        return false;
    };
    if !quiet {
        println!(
            "DHCP: Received OFFER {}.{}.{}.{} -> Sending REQUEST...",
            offered_ip[0], offered_ip[1], offered_ip[2], offered_ip[3]
        );
    }

    let req = build_dhcp(3, Some(offered_ip), Some(server_id));
    if !send_dhcp(&req) {
        if !quiet {
            println!("DHCP: Failed to send REQUEST.");
        }
        return false;
    }

    let Some((ip, mask, gateway, dns, _)) = wait_dhcp(5) else {
        if !quiet {
            println!("DHCP: Timeout waiting for ACK.");
        }
        return false;
    };

    {
        let mut st = NET.lock();
        st.cfg.ip = ip;
        st.cfg.mask = mask;
        st.cfg.gateway = gateway;
        st.cfg.dns = dns;
        st.arp_cache.clear();
    }

    if !quiet {
        vga_buffer::set_color(Color::LightGreen, Color::Black);
        println!(
            "DHCP: Bound {}.{}.{}.{} (GW {}.{}.{}.{}, DNS {}.{}.{}.{})",
            ip[0], ip[1], ip[2], ip[3],
            gateway[0], gateway[1], gateway[2], gateway[3],
            dns[0], dns[1], dns[2], dns[3]
        );
        vga_buffer::clear_color();
    }
    true
}

/// Resolve a domain name to an IPv4 address using UDP DNS (port 53).
pub fn dns_resolve(domain: &str) -> Option<[u8; 4]> {
    if let Some(ip) = parse_ipv4(domain) {
        return Some(ip);
    }
    if !nic_is_present() {
        return None;
    }

    let dns_ip = NET.lock().cfg.dns;
    let tx_id: u16 = 0xA55A ^ (interrupts::ticks() as u16);
    let src_port: u16 = 49152 + ((interrupts::ticks() as u16) % 1000);

    let mut dns = Vec::new();
    dns.extend_from_slice(&tx_id.to_be_bytes());
    dns.extend_from_slice(&0x0100u16.to_be_bytes());
    dns.extend_from_slice(&1u16.to_be_bytes());
    dns.extend_from_slice(&0u16.to_be_bytes());
    dns.extend_from_slice(&0u16.to_be_bytes());
    dns.extend_from_slice(&0u16.to_be_bytes());

    for label in domain.trim().split('.') {
        if label.is_empty() || label.len() > 63 {
            return None;
        }
        dns.push(label.len() as u8);
        dns.extend_from_slice(label.as_bytes());
    }
    dns.push(0);
    dns.extend_from_slice(&1u16.to_be_bytes());
    dns.extend_from_slice(&1u16.to_be_bytes());

    let udp_len = (8 + dns.len()) as u16;
    let mut udp = Vec::with_capacity(udp_len as usize);
    udp.extend_from_slice(&src_port.to_be_bytes());
    udp.extend_from_slice(&53u16.to_be_bytes());
    udp.extend_from_slice(&udp_len.to_be_bytes());
    udp.extend_from_slice(&0u16.to_be_bytes());
    udp.extend_from_slice(&dns);

    if !send_ipv4(dns_ip, IP_PROTO_UDP, &udp) {
        return None;
    }

    let mut buf = [0u8; 2048];
    let start = interrupts::ticks();
    while interrupts::ticks().wrapping_sub(start) < 180 {
        if let Some(len) = nic_recv(&mut buf) {
            if len < 14 {
                continue;
            }
            let et = u16::from_be_bytes([buf[12], buf[13]]);
            if et == ETHERTYPE_ARP {
                handle_arp(&buf[14..len]);
                continue;
            }
            if et != ETHERTYPE_IPV4 || len < 14 + 20 {
                continue;
            }
            let ip_hdr = &buf[14..len];
            let ihl = ((ip_hdr[0] & 0x0F) as usize) * 4;
            if ip_hdr[9] != IP_PROTO_UDP || ip_hdr.len() < ihl + 8 {
                continue;
            }
            let udp_pkt = &ip_hdr[ihl..];
            let dst_port = u16::from_be_bytes([udp_pkt[2], udp_pkt[3]]);
            if dst_port != src_port || udp_pkt.len() < 8 + 12 {
                continue;
            }
            let resp = &udp_pkt[8..];
            let resp_id = u16::from_be_bytes([resp[0], resp[1]]);
            if resp_id != tx_id {
                continue;
            }
            let qdcount = u16::from_be_bytes([resp[4], resp[5]]) as usize;
            let ancount = u16::from_be_bytes([resp[6], resp[7]]) as usize;
            if ancount == 0 {
                return None;
            }

            let mut pos = 12usize;
            for _ in 0..qdcount {
                while pos < resp.len() {
                    let l = resp[pos];
                    if l == 0 {
                        pos += 1;
                        break;
                    }
                    if (l & 0xC0) == 0xC0 {
                        pos += 2;
                        break;
                    }
                    pos += 1 + (l as usize);
                }
                pos += 4;
            }

            for _ in 0..ancount {
                if pos >= resp.len() {
                    break;
                }
                while pos < resp.len() {
                    let l = resp[pos];
                    if l == 0 {
                        pos += 1;
                        break;
                    }
                    if (l & 0xC0) == 0xC0 {
                        pos += 2;
                        break;
                    }
                    pos += 1 + (l as usize);
                }
                if pos + 10 > resp.len() {
                    break;
                }
                let rtype = u16::from_be_bytes([resp[pos], resp[pos + 1]]);
                let rdlen = u16::from_be_bytes([resp[pos + 8], resp[pos + 9]]) as usize;
                pos += 10;
                if pos + rdlen > resp.len() {
                    break;
                }
                if rtype == 1 && rdlen == 4 {
                    return Some([resp[pos], resp[pos + 1], resp[pos + 2], resp[pos + 3]]);
                }
                pos += rdlen;
            }
        } else {
            x86_64::instructions::hlt();
        }
    }
    None
}

/// Send 4 ICMP Echo Requests to `target` (IPv4 literal or hostname).
pub fn ping(target: &str) {
    if !nic_is_present() {
        println!("No Ethernet NIC detected.");
        return;
    }

    let ip = match parse_ipv4(target) {
        Some(ip) => ip,
        None => {
            println!("Resolving '{}' via DNS...", target);
            match dns_resolve(target) {
                Some(ip) => ip,
                None => {
                    println!("DNS lookup failed for '{}'.", target);
                    return;
                }
            }
        }
    };

    println!(
        "PING {} ({}.{}.{}.{}) 56 bytes of data:",
        target, ip[0], ip[1], ip[2], ip[3]
    );

    let ident: u16 = 0x4152;
    let mut received = 0u16;
    let count = 4u16;
    let mut buf = [0u8; 2048];

    for seq in 1..=count {
        let mut icmp = [0u8; 64];
        icmp[0] = 8;
        icmp[1] = 0;
        icmp[4..6].copy_from_slice(&ident.to_be_bytes());
        icmp[6..8].copy_from_slice(&seq.to_be_bytes());
        for i in 8..64 {
            icmp[i] = (i as u8).wrapping_add(seq as u8);
        }
        let csum = internet_checksum(&icmp);
        icmp[2..4].copy_from_slice(&csum.to_be_bytes());

        let t0 = interrupts::ticks();
        if !send_ipv4(ip, IP_PROTO_ICMP, &icmp) {
            println!("  seq={}: ARP / TX failed (host unreachable)", seq);
            continue;
        }

        let mut got_reply = false;
        while interrupts::ticks().wrapping_sub(t0) < 90 {
            if let Some(len) = nic_recv(&mut buf) {
                if len < 14 {
                    continue;
                }
                let et = u16::from_be_bytes([buf[12], buf[13]]);
                if et == ETHERTYPE_ARP {
                    handle_arp(&buf[14..len]);
                    continue;
                }
                if et != ETHERTYPE_IPV4 || len < 14 + 20 {
                    continue;
                }
                let ip_hdr = &buf[14..len];
                let ihl = ((ip_hdr[0] & 0x0F) as usize) * 4;
                if ip_hdr[9] != IP_PROTO_ICMP || ip_hdr.len() < ihl + 8 {
                    continue;
                }
                let src_ip = [ip_hdr[12], ip_hdr[13], ip_hdr[14], ip_hdr[15]];
                let ttl = ip_hdr[8];
                let icmp_rx = &ip_hdr[ihl..];
                if icmp_rx[0] == 0 && src_ip == ip {
                    let rx_id = u16::from_be_bytes([icmp_rx[4], icmp_rx[5]]);
                    let rx_seq = u16::from_be_bytes([icmp_rx[6], icmp_rx[7]]);
                    if rx_id == ident && rx_seq == seq {
                        let dt_ticks = interrupts::ticks().wrapping_sub(t0);
                        let ms = (dt_ticks * 1000) / interrupts::TIMER_HZ;
                        println!(
                            "  64 bytes from {}.{}.{}.{}: icmp_seq={} ttl={} time={} ms",
                            ip[0], ip[1], ip[2], ip[3], seq, ttl, ms
                        );
                        received += 1;
                        got_reply = true;
                        break;
                    }
                }
            } else {
                x86_64::instructions::hlt();
            }
        }

        if !got_reply {
            println!("  Request timeout for icmp_seq={}", seq);
        }

        if seq < count {
            let pause_start = interrupts::ticks();
            while interrupts::ticks().wrapping_sub(pause_start) < 18 {
                x86_64::instructions::hlt();
            }
        }
    }

    let loss = ((count - received) * 100) / count;
    println!(
        "--- {}.{}.{}.{} ping statistics ---\n{} packets transmitted, {} received, {}% packet loss",
        ip[0], ip[1], ip[2], ip[3], count, received, loss
    );
}

pub(crate) fn send_udp_datagram(
    dst_ip: [u8; 4],
    src_port: u16,
    dst_port: u16,
    payload: &[u8],
) -> bool {
    let udp_len = (8 + payload.len()) as u16;
    let mut udp = Vec::with_capacity(udp_len as usize);
    udp.extend_from_slice(&src_port.to_be_bytes());
    udp.extend_from_slice(&dst_port.to_be_bytes());
    udp.extend_from_slice(&udp_len.to_be_bytes());
    udp.extend_from_slice(&0u16.to_be_bytes());
    udp.extend_from_slice(payload);
    send_ipv4(dst_ip, IP_PROTO_UDP, &udp)
}

pub(crate) fn send_tcp_segment(
    dst_ip: [u8; 4],
    src_port: u16,
    dst_port: u16,
    seq: u32,
    ack: u32,
    flags: u8,
    payload: &[u8],
) -> bool {
    let my_ip = NET.lock().cfg.ip;
    let mut tcp = Vec::with_capacity(20 + payload.len());
    tcp.extend_from_slice(&src_port.to_be_bytes());
    tcp.extend_from_slice(&dst_port.to_be_bytes());
    tcp.extend_from_slice(&seq.to_be_bytes());
    tcp.extend_from_slice(&ack.to_be_bytes());
    tcp.push(0x50); // Data offset = 5 words (20 bytes)
    tcp.push(flags);
    tcp.extend_from_slice(&32768u16.to_be_bytes()); // Window size
    tcp.extend_from_slice(&[0, 0]); // Checksum placeholder
    tcp.extend_from_slice(&[0, 0]); // Urgent pointer
    tcp.extend_from_slice(payload);

    let csum = tcp_checksum(my_ip, dst_ip, &tcp);
    tcp[16..18].copy_from_slice(&csum.to_be_bytes());

    send_ipv4(dst_ip, IP_PROTO_TCP, &tcp)
}

/// Perform an HTTP/1.0 GET request over our custom TCP/IPv4 stack.
/// Usage: `httpget <host> [path] [save_file]`
pub fn http_get(host: &str, path: &str, save_file: Option<&str>) {
    if !nic_is_present() {
        println!("No Ethernet NIC detected.");
        return;
    }

    let Some(dst_ip) = dns_resolve(host) else {
        println!("HTTP: DNS lookup failed for '{}'.", host);
        return;
    };

    let dst_port: u16 = 80;
    let src_port: u16 = 50000 + ((interrupts::ticks() as u16) % 10000);
    let mut seq: u32 = 0x1337_0000 ^ (interrupts::ticks() as u32);
    let mut ack: u32;

    println!(
        "Connecting to {} ({}.{}.{}.{}:{})...",
        host, dst_ip[0], dst_ip[1], dst_ip[2], dst_ip[3], dst_port
    );

    // 1. TCP SYN
    if !send_tcp_segment(dst_ip, src_port, dst_port, seq, 0, 0x02, &[]) {
        println!("HTTP: Failed to send TCP SYN.");
        return;
    }

    // 2. Wait for SYN|ACK
    let mut buf = [0u8; 2048];
    let mut connected = false;
    let mut peer_seq = 0u32;
    let start = interrupts::ticks();
    while interrupts::ticks().wrapping_sub(start) < 240 {
        if let Some(len) = nic_recv(&mut buf) {
            if len < 14 {
                continue;
            }
            let et = u16::from_be_bytes([buf[12], buf[13]]);
            if et == ETHERTYPE_ARP {
                handle_arp(&buf[14..len]);
                continue;
            }
            if et != ETHERTYPE_IPV4 || len < 14 + 20 {
                continue;
            }
            let ip_hdr = &buf[14..len];
            let ihl = ((ip_hdr[0] & 0x0F) as usize) * 4;
            if ip_hdr[9] != IP_PROTO_TCP || ip_hdr.len() < ihl + 20 {
                continue;
            }
            let src_ip = [ip_hdr[12], ip_hdr[13], ip_hdr[14], ip_hdr[15]];
            if src_ip != dst_ip {
                continue;
            }
            let tcp = &ip_hdr[ihl..];
            let rx_sport = u16::from_be_bytes([tcp[0], tcp[1]]);
            let rx_dport = u16::from_be_bytes([tcp[2], tcp[3]]);
            if rx_sport != dst_port || rx_dport != src_port {
                continue;
            }
            let flags = tcp[13];
            if (flags & 0x04) != 0 {
                println!("HTTP: Connection reset by peer (RST).");
                return;
            }
            if (flags & 0x12) == 0x12 {
                peer_seq = u32::from_be_bytes([tcp[4], tcp[5], tcp[6], tcp[7]]);
                connected = true;
                break;
            }
        } else {
            x86_64::instructions::hlt();
        }
    }

    if !connected {
        println!("HTTP: TCP handshake timeout.");
        return;
    }

    seq = seq.wrapping_add(1);
    ack = peer_seq.wrapping_add(1);

    // 3. Send ACK to complete 3-way handshake
    let _ = send_tcp_segment(dst_ip, src_port, dst_port, seq, ack, 0x10, &[]);

    // 4. Send HTTP/1.0 GET request
    let req_path = if path.is_empty() { "/" } else { path };
    let req = format!(
        "GET {} HTTP/1.0\r\nHost: {}\r\nUser-Agent: ArnsOS/0.5\r\nConnection: close\r\n\r\n",
        req_path, host
    );
    let _ = send_tcp_segment(dst_ip, src_port, dst_port, seq, ack, 0x18, req.as_bytes());
    seq = seq.wrapping_add(req.len() as u32);

    // 5. Receive response until FIN/RST or timeout
    let mut response = Vec::new();
    let max_bytes = 1024 * 1024;
    let mut last_activity = interrupts::ticks();

    while interrupts::ticks().wrapping_sub(last_activity) < 240 && response.len() < max_bytes {
        if let Some(len) = nic_recv(&mut buf) {
            if len < 14 {
                continue;
            }
            let et = u16::from_be_bytes([buf[12], buf[13]]);
            if et == ETHERTYPE_ARP {
                handle_arp(&buf[14..len]);
                continue;
            }
            if et != ETHERTYPE_IPV4 || len < 14 + 20 {
                continue;
            }
            let ip_hdr = &buf[14..len];
            let ihl = ((ip_hdr[0] & 0x0F) as usize) * 4;
            let ip_total_len = u16::from_be_bytes([ip_hdr[2], ip_hdr[3]]) as usize;
            let ip_end = ip_total_len.min(ip_hdr.len());
            if ip_hdr[9] != IP_PROTO_TCP || ip_end < ihl + 20 {
                continue;
            }
            let src_ip = [ip_hdr[12], ip_hdr[13], ip_hdr[14], ip_hdr[15]];
            if src_ip != dst_ip {
                continue;
            }
            let tcp = &ip_hdr[ihl..ip_end];
            let rx_sport = u16::from_be_bytes([tcp[0], tcp[1]]);
            let rx_dport = u16::from_be_bytes([tcp[2], tcp[3]]);
            if rx_sport != dst_port || rx_dport != src_port {
                continue;
            }
            let data_off = ((tcp[12] >> 4) as usize) * 4;
            if data_off > tcp.len() {
                continue;
            }
            let seg_seq = u32::from_be_bytes([tcp[4], tcp[5], tcp[6], tcp[7]]);
            let flags = tcp[13];
            let payload = &tcp[data_off..];

            if !payload.is_empty() && seg_seq == ack {
                let take = payload.len().min(max_bytes - response.len());
                response.extend_from_slice(&payload[..take]);
                ack = ack.wrapping_add(payload.len() as u32);
                last_activity = interrupts::ticks();
                let _ = send_tcp_segment(dst_ip, src_port, dst_port, seq, ack, 0x10, &[]);
            }

            if (flags & 0x01) != 0 {
                // FIN
                ack = ack.wrapping_add(1);
                let _ = send_tcp_segment(dst_ip, src_port, dst_port, seq, ack, 0x11, &[]);
                break;
            }
            if (flags & 0x04) != 0 {
                // RST
                break;
            }
        } else {
            x86_64::instructions::hlt();
        }
    }

    if response.is_empty() {
        println!("HTTP: Empty response.");
        return;
    }

    // Split headers & body at \r\n\r\n
    let split_pos = response
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|p| p + 4);

    let (headers, body) = match split_pos {
        Some(p) => (&response[..p], &response[p..]),
        None => (&response[..0], &response[..]),
    };

    vga_buffer::set_color(Color::LightGreen, Color::Black);
    println!(
        "HTTP: Received {} bytes ({} B headers, {} B body)",
        response.len(),
        headers.len(),
        body.len()
    );
    vga_buffer::clear_color();

    if let Some(fname) = save_file {
        ramfs::write(fname, body);
        println!("Saved HTTP body to '{}' ({} B).", fname, body.len());
    } else {
        // Print first status line + up to 600 chars of body
        if let Ok(hdr_str) = core::str::from_utf8(headers) {
            if let Some(first_line) = hdr_str.lines().next() {
                vga_buffer::set_color(Color::Yellow, Color::Black);
                println!("{}", first_line.trim());
                vga_buffer::clear_color();
            }
        }
        let preview_len = body.len().min(600);
        let text = alloc::string::String::from_utf8_lossy(&body[..preview_len]);
        println!("{}", text);
        if body.len() > preview_len {
            println!("... ({} more bytes — pass a filename to save, e.g. httpget {} {} out.html)", body.len() - preview_len, host, req_path);
        }
    }
}
