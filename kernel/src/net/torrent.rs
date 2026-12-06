//! ArnsTorrent — Pure-Rust `#![no_std]` Secure BitTorrent Client for ArnsOS.
//!
//! Features:
//! - Full Bencode parser (single-file & multi-file `.torrent`, strict anti-path-traversal)
//! - Pure-Rust SHA-1 (RFC 3174) for exact `info_hash` & mandatory per-piece verification
//! - Trackers: HTTP, HTTPS (TLS 1.3 via `http::fetch_body`), and UDP (BEP 15)
//! - Optional SOCKS5 proxy support (`-proxy host:port [user:pass]`, RFC 1928 + RFC 1929 auth)
//! - Concurrent multi-peer TCP multiplexer (up to 6 peers, 16 KiB pipelined block requests)
//! - Native HD Tokyo Night live dashboard (progress bar, visual piece-map grid, speed, peers, ETA)
//! - Zero-copy chunked saving to 5 GiB ArnsFS

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use pc_keyboard::{DecodedKey, HandleControl, KeyCode, Keyboard, ScancodeSet1, layouts};

use crate::net::{
    ETHERTYPE_ARP, ETHERTYPE_IPV4, IP_PROTO_TCP, IP_PROTO_UDP, dns_resolve, handle_arp, http,
    nic_is_present, nic_recv, parse_ipv4, send_tcp_segment, send_udp_datagram,
};
use crate::vga_buffer::{self, Color};
use crate::{fb, interrupts, println, ramfs};

const BLOCK_SIZE: usize = 16384;
const MAX_ACTIVE_PEERS: usize = 16;
const MAX_INFLIGHT_PER_PEER: usize = 10;
const PART_MAGIC: &[u8; 8] = b"ATPT01\0\0";

// ============================= PURE-RUST SHA-1 (RFC 3174) =============================

fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xEFCD_AB89;
    let mut h2: u32 = 0x98BA_DCFE;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xC3D2_E1F0;

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 80];
    for chunk in padded.chunks_exact(64) {
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }

        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for i in 0..80 {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(w[i]);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }

    let mut out = [0u8; 20];
    out[0..4].copy_from_slice(&h0.to_be_bytes());
    out[4..8].copy_from_slice(&h1.to_be_bytes());
    out[8..12].copy_from_slice(&h2.to_be_bytes());
    out[12..16].copy_from_slice(&h3.to_be_bytes());
    out[16..20].copy_from_slice(&h4.to_be_bytes());
    out
}

fn hex_20(h: &[u8; 20]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(40);
    for &b in h {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0xF) as usize] as char);
    }
    s
}

fn url_encode_bytes(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(bytes.len() * 3);
    for &b in bytes {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0xF) as usize] as char);
        }
    }
    out
}

// ============================= BENCODE PARSER =============================

enum BVal<'a> {
    Int(i64),
    Bytes(&'a [u8]),
    List(Vec<BVal<'a>>),
    Dict(Vec<(&'a [u8], BVal<'a>, usize, usize)>), // (key, val, val_start, val_end)
}

fn parse_bencode<'a>(data: &'a [u8], pos: &mut usize) -> Option<BVal<'a>> {
    if *pos >= data.len() {
        return None;
    }
    match data[*pos] {
        b'i' => {
            *pos += 1;
            let start = *pos;
            while *pos < data.len() && data[*pos] != b'e' {
                *pos += 1;
            }
            if *pos >= data.len() {
                return None;
            }
            let s = core::str::from_utf8(&data[start..*pos]).ok()?;
            let n = s.parse::<i64>().ok()?;
            *pos += 1;
            Some(BVal::Int(n))
        }
        b'l' => {
            *pos += 1;
            let mut items = Vec::new();
            while *pos < data.len() && data[*pos] != b'e' {
                items.push(parse_bencode(data, pos)?);
            }
            if *pos >= data.len() {
                return None;
            }
            *pos += 1;
            Some(BVal::List(items))
        }
        b'd' => {
            *pos += 1;
            let mut entries = Vec::new();
            while *pos < data.len() && data[*pos] != b'e' {
                let BVal::Bytes(k) = parse_bencode(data, pos)? else {
                    return None;
                };
                let v_start = *pos;
                let v = parse_bencode(data, pos)?;
                let v_end = *pos;
                entries.push((k, v, v_start, v_end));
            }
            if *pos >= data.len() {
                return None;
            }
            *pos += 1;
            Some(BVal::Dict(entries))
        }
        b'0'..=b'9' => {
            let start = *pos;
            while *pos < data.len() && data[*pos] != b':' {
                *pos += 1;
            }
            if *pos >= data.len() {
                return None;
            }
            let len = core::str::from_utf8(&data[start..*pos]).ok()?.parse::<usize>().ok()?;
            *pos += 1;
            if *pos + len > data.len() {
                return None;
            }
            let s = &data[*pos..*pos + len];
            *pos += len;
            Some(BVal::Bytes(s))
        }
        _ => None,
    }
}

fn dict_get<'a, 'b>(entries: &'b [(&'a [u8], BVal<'a>, usize, usize)], key: &[u8]) -> Option<&'b BVal<'a>> {
    entries.iter().find(|(k, _, _, _)| *k == key).map(|(_, v, _, _)| v)
}

fn sanitize_component(raw: &[u8]) -> String {
    let s = core::str::from_utf8(raw).unwrap_or("file");
    let mut out = String::new();
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_' | ' ' | '(' | ')' | '[' | ']') {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    let trimmed = out.trim().trim_matches('.');
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        "file".to_string()
    } else {
        trimmed.to_string()
    }
}

struct TorrentFileEntry {
    path: String,
    length: u64,
}

struct TorrentMeta {
    name: String,
    info_hash: [u8; 20],
    piece_length: usize,
    piece_hashes: Vec<[u8; 20]>,
    total_length: u64,
    files: Vec<TorrentFileEntry>,
    trackers: Vec<String>,
}

fn parse_torrent(data: &[u8]) -> Result<TorrentMeta, String> {
    let mut pos = 0usize;
    let BVal::Dict(root) = parse_bencode(data, &mut pos).ok_or_else(|| {
        let b = data.get(pos).copied().unwrap_or(0);
        let tail = data.last().copied().unwrap_or(0);
        format!(
            "Invalid bencode at offset {}/{} (byte=0x{:02X}, last_byte=0x{:02X} '{}') — file may be truncated!",
            pos,
            data.len(),
            b,
            tail,
            if tail.is_ascii_graphic() { tail as char } else { '.' }
        )
    })? else {
        return Err("Torrent root is not a dictionary".to_string());
    };

    let mut trackers: Vec<String> = Vec::new();
    if let Some(BVal::Bytes(ann)) = dict_get(&root, b"announce") {
        if let Ok(u) = core::str::from_utf8(ann) {
            trackers.push(u.to_string());
        }
    }
    if let Some(BVal::List(tiers)) = dict_get(&root, b"announce-list") {
        for tier in tiers {
            if let BVal::List(urls) = tier {
                for u in urls {
                    if let BVal::Bytes(ub) = u {
                        if let Ok(us) = core::str::from_utf8(ub) {
                            let s = us.to_string();
                            if !trackers.contains(&s) {
                                trackers.push(s);
                            }
                        }
                    }
                }
            }
        }
    }

    let (_, info_val, info_start, info_end) = root
        .iter()
        .find(|(k, _, _, _)| *k == b"info")
        .ok_or_else(|| "Missing 'info' dictionary".to_string())?;
    let BVal::Dict(info) = info_val else {
        return Err("'info' is not a dictionary".to_string());
    };
    let info_hash = sha1(&data[*info_start..*info_end]);

    let name = match dict_get(info, b"name") {
        Some(BVal::Bytes(nb)) => sanitize_component(nb),
        _ => "download.bin".to_string(),
    };

    let piece_length = match dict_get(info, b"piece length") {
        Some(BVal::Int(n)) if *n >= 16384 && *n <= 32 * 1024 * 1024 => *n as usize,
        _ => return Err("Invalid 'piece length'".to_string()),
    };

    let pieces_raw = match dict_get(info, b"pieces") {
        Some(BVal::Bytes(b)) if !b.is_empty() && b.len() % 20 == 0 => b,
        _ => return Err("Invalid 'pieces' SHA-1 table".to_string()),
    };
    let mut piece_hashes = Vec::with_capacity(pieces_raw.len() / 20);
    for c in pieces_raw.chunks_exact(20) {
        let mut h = [0u8; 20];
        h.copy_from_slice(c);
        piece_hashes.push(h);
    }

    let mut files = Vec::new();
    let total_length: u64;
    if let Some(BVal::Int(len)) = dict_get(info, b"length") {
        if *len <= 0 {
            return Err("Invalid file length".to_string());
        }
        total_length = *len as u64;
        files.push(TorrentFileEntry {
            path: name.clone(),
            length: total_length,
        });
    } else if let Some(BVal::List(flist)) = dict_get(info, b"files") {
        let mut sum = 0u64;
        for f in flist {
            let BVal::Dict(fd) = f else { continue };
            let Some(BVal::Int(flen)) = dict_get(fd, b"length") else { continue };
            if *flen < 0 {
                continue;
            }
            let Some(BVal::List(pcomp)) = dict_get(fd, b"path") else { continue };
            let mut rel = name.clone();
            for pc in pcomp {
                if let BVal::Bytes(pb) = pc {
                    rel.push('/');
                    rel.push_str(&sanitize_component(pb));
                }
            }
            let fl = *flen as u64;
            sum = sum.saturating_add(fl);
            files.push(TorrentFileEntry { path: rel, length: fl });
        }
        if files.is_empty() || sum == 0 {
            return Err("Empty multi-file torrent".to_string());
        }
        total_length = sum;
    } else {
        return Err("Missing 'length' or 'files' in torrent info".to_string());
    }

    Ok(TorrentMeta {
        name,
        info_hash,
        piece_length,
        piece_hashes,
        total_length,
        files,
        trackers,
    })
}

// ============================= TRACKERS (HTTP / HTTPS TLS 1.3 / UDP BEP 15) =============================

fn announce_http_tracker(url: &str, meta: &TorrentMeta, peer_id: &[u8; 20]) -> Vec<([u8; 4], u16)> {
    let sep = if url.contains('?') { '&' } else { '?' };
    let full = format!(
        "{}{}info_hash={}&peer_id={}&port=6881&uploaded=0&downloaded=0&left={}&compact=1&numwant=50&event=started",
        url,
        sep,
        url_encode_bytes(&meta.info_hash),
        url_encode_bytes(peer_id),
        meta.total_length
    );

    let Some(body) = http::fetch_body(&full) else {
        return Vec::new();
    };
    let mut pos = 0usize;
    let Some(BVal::Dict(d)) = parse_bencode(&body, &mut pos) else {
        return Vec::new();
    };

    let mut peers = Vec::new();
    match dict_get(&d, b"peers") {
        Some(BVal::Bytes(compact)) => {
            for c in compact.chunks_exact(6) {
                let ip = [c[0], c[1], c[2], c[3]];
                let port = u16::from_be_bytes([c[4], c[5]]);
                if port > 0 && ip != [0, 0, 0, 0] {
                    peers.push((ip, port));
                }
            }
        }
        Some(BVal::List(list)) => {
            for item in list {
                if let BVal::Dict(pd) = item {
                    if let (Some(BVal::Bytes(ipb)), Some(BVal::Int(port))) =
                        (dict_get(pd, b"ip"), dict_get(pd, b"port"))
                    {
                        if let Ok(ips) = core::str::from_utf8(ipb) {
                            if let Some(ip) = parse_ipv4(ips) {
                                if *port > 0 && *port <= 65535 {
                                    peers.push((ip, *port as u16));
                                }
                            }
                        }
                    }
                }
            }
        }
        _ => {}
    }
    peers
}

fn announce_udp_tracker(url: &str, meta: &TorrentMeta, peer_id: &[u8; 20]) -> Vec<([u8; 4], u16)> {
    let rest = match url.strip_prefix("udp://") {
        Some(r) => r,
        None => return Vec::new(),
    };
    let host_port = rest.split('/').next().unwrap_or("");
    let (host, port) = match host_port.rsplit_once(':') {
        Some((h, p)) => (h, p.parse::<u16>().unwrap_or(80)),
        None => (host_port, 80),
    };
    let Some(dst_ip) = dns_resolve(host) else {
        return Vec::new();
    };

    let tsc = unsafe { core::arch::x86_64::_rdtsc() };
    let src_port: u16 = 52000 + ((tsc as u16) % 10000);
    let tx_id: u32 = (tsc as u32) ^ 0xA4B5_C6D7;

    // Step 1: BEP 15 Connect Request (16 bytes)
    let mut conn_req = [0u8; 16];
    conn_req[0..8].copy_from_slice(&0x0000_0417_2710_1980u64.to_be_bytes());
    conn_req[8..12].copy_from_slice(&0u32.to_be_bytes()); // action = connect
    conn_req[12..16].copy_from_slice(&tx_id.to_be_bytes());
    if !send_udp_datagram(dst_ip, src_port, port, &conn_req) {
        return Vec::new();
    }

    let mut conn_id: Option<u64> = None;
    let mut buf = [0u8; 2048];
    let start = interrupts::ticks();
    while interrupts::ticks().wrapping_sub(start) < 120 {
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
            let ip = &buf[14..len];
            let ihl = ((ip[0] & 0x0F) as usize) * 4;
            if ip[9] != IP_PROTO_UDP || ip.len() < ihl + 8 + 16 {
                continue;
            }
            let udp = &ip[ihl..];
            let dport = u16::from_be_bytes([udp[2], udp[3]]);
            if dport != src_port {
                continue;
            }
            let pay = &udp[8..];
            if pay.len() >= 16 {
                let act = u32::from_be_bytes([pay[0], pay[1], pay[2], pay[3]]);
                let rtx = u32::from_be_bytes([pay[4], pay[5], pay[6], pay[7]]);
                if act == 0 && rtx == tx_id {
                    conn_id = Some(u64::from_be_bytes(pay[8..16].try_into().unwrap()));
                    break;
                }
            }
        } else {
            x86_64::instructions::hlt();
        }
    }
    let Some(cid) = conn_id else {
        return Vec::new();
    };

    // Step 2: BEP 15 Announce Request (98 bytes)
    let tx2 = tx_id.wrapping_add(1);
    let mut ann = [0u8; 98];
    ann[0..8].copy_from_slice(&cid.to_be_bytes());
    ann[8..12].copy_from_slice(&1u32.to_be_bytes()); // action = announce
    ann[12..16].copy_from_slice(&tx2.to_be_bytes());
    ann[16..36].copy_from_slice(&meta.info_hash);
    ann[36..56].copy_from_slice(peer_id);
    // downloaded=0 (56..64), left (64..72), uploaded=0 (72..80)
    ann[64..72].copy_from_slice(&meta.total_length.to_be_bytes());
    ann[80..84].copy_from_slice(&2u32.to_be_bytes()); // event = started
    // ip=0 (84..88), key (88..92), num_want=50 (92..96), port=6881 (96..98)
    ann[88..92].copy_from_slice(&tx2.to_be_bytes());
    ann[92..96].copy_from_slice(&50u32.to_be_bytes());
    ann[96..98].copy_from_slice(&6881u16.to_be_bytes());
    if !send_udp_datagram(dst_ip, src_port, port, &ann) {
        return Vec::new();
    }

    let mut peers = Vec::new();
    let start2 = interrupts::ticks();
    while interrupts::ticks().wrapping_sub(start2) < 150 {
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
            let ip = &buf[14..len];
            let ihl = ((ip[0] & 0x0F) as usize) * 4;
            if ip[9] != IP_PROTO_UDP || ip.len() < ihl + 8 + 20 {
                continue;
            }
            let udp = &ip[ihl..];
            let dport = u16::from_be_bytes([udp[2], udp[3]]);
            if dport != src_port {
                continue;
            }
            let pay = &udp[8..];
            if pay.len() >= 20 {
                let act = u32::from_be_bytes([pay[0], pay[1], pay[2], pay[3]]);
                let rtx = u32::from_be_bytes([pay[4], pay[5], pay[6], pay[7]]);
                if act == 1 && rtx == tx2 {
                    for c in pay[20..].chunks_exact(6) {
                        let pip = [c[0], c[1], c[2], c[3]];
                        let pport = u16::from_be_bytes([c[4], c[5]]);
                        if pport > 0 && pip != [0, 0, 0, 0] {
                            peers.push((pip, pport));
                        }
                    }
                    break;
                }
            }
        } else {
            x86_64::instructions::hlt();
        }
    }
    peers
}

// ============================= SOCKS5 + MULTI-PEER TCP ENGINE =============================

#[derive(Clone)]
struct Socks5Config {
    ip: [u8; 4],
    port: u16,
    user: Option<String>,
    pass: Option<String>,
    label: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PeerState {
    TcpSynSent,
    Socks5Greeting,
    Socks5Auth,
    Socks5Connect,
    BtHandshake,
    Active,
    Dead,
}

struct PeerConn {
    // Actual TCP endpoint (peer directly, or SOCKS5 proxy if configured)
    tcp_ip: [u8; 4],
    tcp_port: u16,
    // Logical BitTorrent peer target
    target_ip: [u8; 4],
    target_port: u16,
    src_port: u16,
    seq: u32,
    ack: u32,
    rx_buf: VecDeque<u8>,
    state: PeerState,
    choked: bool,
    bitfield: Vec<u8>,
    last_activity: u64,
    active_piece: Option<usize>,
    inflight: Vec<(usize, usize)>, // (piece_idx, block_offset)
}

impl PeerConn {
    fn start(
        target_ip: [u8; 4],
        target_port: u16,
        src_port: u16,
        num_pieces: usize,
        proxy: Option<&Socks5Config>,
    ) -> Self {
        let (tcp_ip, tcp_port) = match proxy {
            Some(p) => (p.ip, p.port),
            None => (target_ip, target_port),
        };
        let tsc = unsafe { core::arch::x86_64::_rdtsc() };
        let seq = 0x51A0_0000u32 ^ (tsc as u32) ^ ((src_port as u32) << 11);
        let _ = send_tcp_segment(tcp_ip, src_port, tcp_port, seq, 0, 0x02, &[]);
        Self {
            tcp_ip,
            tcp_port,
            target_ip,
            target_port,
            src_port,
            seq,
            ack: 0,
            rx_buf: VecDeque::with_capacity(32768),
            state: PeerState::TcpSynSent,
            choked: true,
            bitfield: vec![0u8; (num_pieces + 7) / 8],
            last_activity: interrupts::ticks(),
            active_piece: None,
            inflight: Vec::new(),
        }
    }

    fn send_data(&mut self, data: &[u8]) {
        const MSS: usize = 1200;
        let mut off = 0usize;
        while off < data.len() {
            let chunk = &data[off..(off + MSS).min(data.len())];
            let _ = send_tcp_segment(
                self.tcp_ip,
                self.src_port,
                self.tcp_port,
                self.seq,
                self.ack,
                0x18, // PSH | ACK
                chunk,
            );
            self.seq = self.seq.wrapping_add(chunk.len() as u32);
            off += chunk.len();
        }
    }

    fn send_bt_handshake(&mut self, info_hash: &[u8; 20], peer_id: &[u8; 20]) {
        let mut hs = [0u8; 68];
        hs[0] = 19;
        hs[1..20].copy_from_slice(b"BitTorrent protocol");
        hs[28..48].copy_from_slice(info_hash);
        hs[48..68].copy_from_slice(peer_id);
        self.send_data(&hs);
        self.state = PeerState::BtHandshake;
    }

    fn send_interested(&mut self) {
        self.send_data(&[0, 0, 0, 1, 2]);
    }

    fn send_request(&mut self, piece: usize, begin: usize, length: usize) {
        let mut msg = [0u8; 17];
        msg[0..4].copy_from_slice(&13u32.to_be_bytes());
        msg[4] = 6; // Request
        msg[5..9].copy_from_slice(&(piece as u32).to_be_bytes());
        msg[9..13].copy_from_slice(&(begin as u32).to_be_bytes());
        msg[13..17].copy_from_slice(&(length as u32).to_be_bytes());
        self.send_data(&msg);
        self.inflight.push((piece, begin));
    }

    fn has_piece(&self, idx: usize) -> bool {
        let byte = idx / 8;
        let bit = 7 - (idx % 8);
        byte < self.bitfield.len() && ((self.bitfield[byte] >> bit) & 1) != 0
    }

    fn set_have(&mut self, idx: usize) {
        let byte = idx / 8;
        let bit = 7 - (idx % 8);
        if byte < self.bitfield.len() {
            self.bitfield[byte] |= 1 << bit;
        }
    }

    fn close(&mut self) {
        if self.state != PeerState::Dead && self.state != PeerState::TcpSynSent {
            let _ = send_tcp_segment(
                self.tcp_ip,
                self.src_port,
                self.tcp_port,
                self.seq,
                self.ack,
                0x11, // FIN | ACK
                &[],
            );
        }
        self.state = PeerState::Dead;
    }
}

struct PieceWork {
    buf: Vec<u8>,
    received: Vec<bool>,
    requested: Vec<bool>,
    num_blocks: usize,
    got_blocks: usize,
}

impl PieceWork {
    fn new(piece_len: usize) -> Self {
        let num_blocks = (piece_len + BLOCK_SIZE - 1) / BLOCK_SIZE;
        Self {
            buf: vec![0u8; piece_len],
            received: vec![false; num_blocks],
            requested: vec![false; num_blocks],
            num_blocks,
            got_blocks: 0,
        }
    }
}

// ============================= HD DASHBOARD RENDERER =============================

fn draw_dashboard(
    meta: &TorrentMeta,
    piece_state: &[u8], // 0 = missing, 1 = downloading, 2 = verified
    downloaded_bytes: u64,
    speed_bps: u64,
    active_peers: usize,
    pool_peers: usize,
    sha1_ok: usize,
    sha1_fail: usize,
    status: &str,
    proxy_label: &str,
) {
    let (w, h) = fb::dimensions();
    if w < 640 || h < 400 {
        return;
    }
    fb::with_fb_no_present(|f| {
        // Tokyo Night background
        f.fill_rect(0, 0, w, h, 18, 20, 30);
        // Header bar
        f.fill_rect(0, 0, w, 32, 28, 34, 52);
        f.draw_str_8x8(
            14,
            12,
            "ArnsTorrent v1.0 | Secure BitTorrent (SHA-1 Verified | TLS 1.3 / UDP / SOCKS5)",
            122,
            162,
            247,
            1,
        );

        // Info panel
        let px = 20usize;
        let pw = w.saturating_sub(40);
        f.fill_rect(px, 46, pw, 126, 26, 30, 44);
        f.draw_rect_outline(px, 46, pw, 126, 65, 78, 112);

        let name_trunc = if meta.name.len() > 64 { &meta.name[..64] } else { &meta.name };
        let l1 = format!("Torrent   : {}  ({})", name_trunc, crate::shell::fmt_size(meta.total_length));
        let l2 = format!("InfoHash  : {}", hex_20(&meta.info_hash));
        let l3 = format!(
            "Pieces    : {} x {} | Files: {} | Route: {}",
            meta.piece_hashes.len(),
            crate::shell::fmt_size(meta.piece_length as u64),
            meta.files.len(),
            proxy_label
        );
        let l4 = format!(
            "Peers     : {} active / {} in pool | SHA-1 OK: {} | Rejected: {}",
            active_peers, pool_peers, sha1_ok, sha1_fail
        );
        let l5 = format!("Status    : {}", status);

        f.draw_str_8x8(px + 12, 58, &l1, 220, 228, 250, 1);
        f.draw_str_8x8(px + 12, 78, &l2, 158, 206, 106, 1);
        f.draw_str_8x8(px + 12, 98, &l3, 180, 192, 220, 1);
        f.draw_str_8x8(px + 12, 118, &l4, 125, 207, 255, 1);
        f.draw_str_8x8(px + 12, 142, &l5, 224, 175, 104, 1);

        // Progress bar + live stats
        let pct_x10 = if meta.total_length > 0 {
            (downloaded_bytes.saturating_mul(1000) / meta.total_length).min(1000)
        } else {
            0
        };
        let speed_str = if speed_bps >= 1024 * 1024 {
            format!("{}.{} MiB/s", speed_bps / (1024 * 1024), (speed_bps % (1024 * 1024)) * 10 / (1024 * 1024))
        } else {
            format!("{} KiB/s", speed_bps / 1024)
        };
        let eta_str = if speed_bps > 0 && downloaded_bytes < meta.total_length {
            let rem = (meta.total_length - downloaded_bytes) / speed_bps;
            format!("{}:{:02}", rem / 60, rem % 60)
        } else {
            "--:--".to_string()
        };
        let stat_line = format!(
            "Progress  : {}.{}%  ({} / {})   Speed: {}   ETA: {}",
            pct_x10 / 10,
            pct_x10 % 10,
            crate::shell::fmt_size(downloaded_bytes),
            crate::shell::fmt_size(meta.total_length),
            speed_str,
            eta_str
        );
        f.draw_str_8x8(px, 188, &stat_line, 235, 240, 255, 1);

        let bar_y = 206usize;
        let bar_h = 22usize;
        f.fill_rect(px, bar_y, pw, bar_h, 30, 34, 48);
        f.draw_rect_outline(px, bar_y, pw, bar_h, 80, 100, 145);
        let fill_w = ((pw.saturating_sub(4) as u64) * pct_x10 / 1000) as usize;
        if fill_w > 0 {
            f.fill_rect(px + 2, bar_y + 2, fill_w, bar_h - 4, 115, 218, 202);
        }

        // Visual Piece-Map Grid
        let grid_top = 246usize;
        let grid_h = h.saturating_sub(grid_top + 42);
        f.draw_str_8x8(px, grid_top, "Piece Map (Green = SHA-1 Verified, Yellow = Downloading, Dark = Missing):", 170, 180, 210, 1);
        let box_y = grid_top + 18;
        let box_h = grid_h.saturating_sub(22);
        f.fill_rect(px, box_y, pw, box_h, 22, 25, 38);
        f.draw_rect_outline(px, box_y, pw, box_h, 58, 70, 100);

        let n = piece_state.len().max(1);
        let inner_w = pw.saturating_sub(12).max(1);
        let inner_h = box_h.saturating_sub(12).max(1);
        // Compute cell size that fits all pieces cleanly
        let mut cell = 14usize;
        while cell > 3 {
            let cols = (inner_w / cell).max(1);
            let rows = (n + cols - 1) / cols;
            if rows * cell <= inner_h {
                break;
            }
            cell -= 1;
        }
        let cols = (inner_w / cell).max(1);
        let max_cells = cols * (inner_h / cell).max(1);
        for (i, &st) in piece_state.iter().take(max_cells).enumerate() {
            let cx = px + 6 + (i % cols) * cell;
            let cy = box_y + 6 + (i / cols) * cell;
            let cw = cell.saturating_sub(2).max(1);
            let (r, g, b) = match st {
                2 => (158, 206, 106), // SHA-1 verified green
                1 => (224, 175, 104), // active yellow
                _ => (42, 48, 70),    // missing dark
            };
            f.fill_rect(cx, cy, cw, cw, r, g, b);
        }

        // Footer
        f.fill_rect(0, h - 28, w, 28, 24, 28, 42);
        f.draw_str_8x8(
            14,
            h - 18,
            "Esc / Q : Stop download   |   100% Pure Rust #![no_std]   |   All pieces SHA-1 verified",
            140,
            152,
            182,
            1,
        );
        f.present();
    });
}

// ============================= PUBLIC ENTRY POINT =============================

pub fn run(arg: &str) {
    let trimmed = arg.trim();
    if trimmed.is_empty() {
        println!("Usage: torrent <file.torrent> [-proxy host:port [user:pass]]");
        return;
    }

    if !nic_is_present() {
        println!("ArnsTorrent: No network adapter available.");
        return;
    }

    // Split optional `-proxy ...` flag from the filename (supports filenames with spaces & quotes!)
    let (raw_path, proxy_part) = match trimmed.find(" -proxy ") {
        Some(idx) => (&trimmed[..idx], Some(&trimmed[idx + 1..])),
        None => (trimmed, None),
    };
    let file_path = raw_path.trim().trim_matches('"').trim_matches('\'');

    let mut proxy: Option<Socks5Config> = None;
    if let Some(pp) = proxy_part {
        let parts: Vec<&str> = pp.split_whitespace().collect();
        if parts.len() >= 2 && parts[0] == "-proxy" {
            let hp = parts[1];
            let (host, port) = match hp.rsplit_once(':') {
                Some((h, p)) => (h, p.parse::<u16>().unwrap_or(1080)),
                None => (hp, 1080),
            };
            let Some(ip) = dns_resolve(host) else {
                println!("ArnsTorrent: Failed to resolve SOCKS5 proxy '{}'", host);
                return;
            };
            let mut user = None;
            let mut pass = None;
            if parts.len() >= 3 {
                if let Some((u, p)) = parts[2].split_once(':') {
                    user = Some(u.to_string());
                    pass = Some(p.to_string());
                }
            }
            proxy = Some(Socks5Config {
                ip,
                port,
                user,
                pass,
                label: format!("SOCKS5 {}:{}", host, port),
            });
        }
    }

    let Some(raw) = ramfs::read(file_path) else {
        println!("ArnsTorrent: File not found: '{}'", file_path);
        return;
    };

    let meta = match parse_torrent(&raw) {
        Ok(m) => m,
        Err(e) => {
            println!("ArnsTorrent: Invalid .torrent: {}", e);
            return;
        }
    };

    let num_pieces = meta.piece_hashes.len();
    let mut piece_state = vec![0u8; num_pieces]; // 0=missing, 1=downloading, 2=done
    let proxy_label = proxy
        .as_ref()
        .map(|p| p.label.as_str())
        .unwrap_or("Direct (Host VPN / SLIRP)");

    let tsc = unsafe { core::arch::x86_64::_rdtsc() };
    let mut peer_id = *b"-AO1100-000000000000";
    for j in 0..12 {
        peer_id[8 + j] = b'0' + (((tsc >> (j * 4)) as u8) % 10);
    }

    draw_dashboard(
        &meta,
        &piece_state,
        0,
        0,
        0,
        0,
        0,
        0,
        "Contacting trackers (HTTPS TLS 1.3 / HTTP / UDP)...",
        proxy_label,
    );

    let mut peer_pool: Vec<([u8; 4], u16)> = Vec::new();
    for tr in &meta.trackers {
        let got = if tr.starts_with("udp://") {
            announce_udp_tracker(tr, &meta, &peer_id)
        } else if tr.starts_with("http://") || tr.starts_with("https://") {
            announce_http_tracker(tr, &meta, &peer_id)
        } else {
            Vec::new()
        };
        for p in got {
            if !peer_pool.contains(&p) {
                peer_pool.push(p);
            }
        }
        if peer_pool.len() >= 40 {
            break;
        }
    }

    if peer_pool.is_empty() {
        vga_buffer::clear_screen();
        vga_buffer::set_color(Color::LightRed, Color::Black);
        println!("ArnsTorrent: No peers returned by {} tracker(s).", meta.trackers.len());
        vga_buffer::clear_color();
        return;
    }

    // Verified pieces storage (indexed by piece_idx)
    let mut verified_pieces: Vec<Option<Vec<u8>>> = (0..num_pieces).map(|_| None).collect();
    let mut active_work: Vec<Option<PieceWork>> = (0..num_pieces).map(|_| None).collect();
    let mut conns: Vec<PeerConn> = Vec::new();
    let mut next_peer_idx = 0usize;
    let mut next_src_port: u16 = 50000 + ((tsc as u16) % 10000);

    let mut downloaded_bytes: u64 = 0;
    let mut sha1_ok = 0usize;
    let mut sha1_fail = 0usize;

    // Resume from `<meta.name>.part` if present (re-verifies SHA-1 of every restored piece!)
    let part_path = format!("{}.part", meta.name);
    if let Some(psize) = ramfs::file_size(&part_path) {
        if psize >= 36 {
            if let Some(hdr) = ramfs::read_slice(&part_path, 0, 36) {
                if &hdr[0..8] == PART_MAGIC
                    && &hdr[8..28] == &meta.info_hash
                    && u32::from_le_bytes(hdr[28..32].try_into().unwrap()) as usize == num_pieces
                    && u32::from_le_bytes(hdr[32..36].try_into().unwrap()) as usize == meta.piece_length
                {
                    let mut off = 36usize;
                    while off + 8 <= psize {
                        let Some(phdr) = ramfs::read_slice(&part_path, off, 8) else { break };
                        let pidx = u32::from_le_bytes(phdr[0..4].try_into().unwrap()) as usize;
                        let plen = u32::from_le_bytes(phdr[4..8].try_into().unwrap()) as usize;
                        off += 8;
                        if pidx >= num_pieces || plen == 0 || plen > meta.piece_length || off + plen > psize {
                            break;
                        }
                        if let Some(pbuf) = ramfs::read_slice(&part_path, off, plen) {
                            if sha1(&pbuf) == meta.piece_hashes[pidx] && verified_pieces[pidx].is_none() {
                                downloaded_bytes += plen as u64;
                                verified_pieces[pidx] = Some(pbuf);
                                piece_state[pidx] = 2;
                                sha1_ok += 1;
                            }
                        }
                        off += plen;
                    }
                }
            }
        }
    }

    let mut last_ui_tick = interrupts::ticks();
    let mut last_speed_tick = last_ui_tick;
    let mut last_speed_bytes: u64 = downloaded_bytes;
    let mut speed_bps: u64 = 0;
    let mut aborted = false;

    let mut kb = Keyboard::new(ScancodeSet1::new(), layouts::Us104Key, HandleControl::Ignore);
    let mut rx_frame = [0u8; 2048];

    let piece_len_of = |idx: usize| -> usize {
        if idx + 1 == num_pieces {
            let rem = (meta.total_length as usize) % meta.piece_length;
            if rem == 0 { meta.piece_length } else { rem }
        } else {
            meta.piece_length
        }
    };

    while sha1_ok < num_pieces && !aborted {
        let now = interrupts::ticks();

        // Check keyboard Esc / Q
        while let Some(sc) = interrupts::pop_scancode() {
            if let Ok(Some(ev)) = kb.add_byte(sc) {
                if let Some(key) = kb.process_keyevent(ev) {
                    match key {
                        DecodedKey::RawKey(KeyCode::Escape)
                        | DecodedKey::Unicode('\x1b')
                        | DecodedKey::Unicode('q')
                        | DecodedKey::Unicode('Q') => {
                            aborted = true;
                        }
                        _ => {}
                    }
                }
            }
        }
        if aborted {
            break;
        }

        // Maintain up to MAX_ACTIVE_PEERS concurrent connections
        conns.retain(|c| c.state != PeerState::Dead);
        while conns.len() < MAX_ACTIVE_PEERS && !peer_pool.is_empty() {
            let (pip, pport) = peer_pool[next_peer_idx % peer_pool.len()];
            next_peer_idx = next_peer_idx.wrapping_add(1);
            next_src_port = if next_src_port >= 64000 { 50000 } else { next_src_port + 1 };
            let c = PeerConn::start(pip, pport, next_src_port, num_pieces, proxy.as_ref());
            conns.push(c);
            if next_peer_idx >= peer_pool.len() * 3 && conns.len() >= peer_pool.len() {
                break;
            }
        }

        // Poll NIC packets in a tight burst and demultiplex to matching PeerConn
        let mut got_any = false;
        for _ in 0..96 {
            let Some(len) = nic_recv(&mut rx_frame) else {
                break;
            };
            got_any = true;
            if len < 14 {
                continue;
            }
            let et = u16::from_be_bytes([rx_frame[12], rx_frame[13]]);
            if et == ETHERTYPE_ARP {
                handle_arp(&rx_frame[14..len]);
                continue;
            }
            if et != ETHERTYPE_IPV4 || len < 14 + 20 {
                continue;
            }
            let ip = &rx_frame[14..len];
            let ihl = ((ip[0] & 0x0F) as usize) * 4;
            let ip_total = (u16::from_be_bytes([ip[2], ip[3]]) as usize).min(ip.len());
            if ip[9] != IP_PROTO_TCP || ip_total < ihl + 20 {
                continue;
            }
            let src_ip = [ip[12], ip[13], ip[14], ip[15]];
            let tcp = &ip[ihl..ip_total];
            let rx_sport = u16::from_be_bytes([tcp[0], tcp[1]]);
            let rx_dport = u16::from_be_bytes([tcp[2], tcp[3]]);
            let peer_seq = u32::from_be_bytes([tcp[4], tcp[5], tcp[6], tcp[7]]);
            let data_off = ((tcp[12] >> 4) as usize) * 4;
            let flags = tcp[13];
            if data_off < 20 || data_off > tcp.len() {
                continue;
            }
            let payload = &tcp[data_off..];

            if let Some(c) = conns
                .iter_mut()
                .find(|c| c.tcp_ip == src_ip && c.tcp_port == rx_sport && c.src_port == rx_dport)
            {
                c.last_activity = now;
                if (flags & 0x04) != 0 {
                    c.state = PeerState::Dead;
                    continue;
                }
                if c.state == PeerState::TcpSynSent {
                    if (flags & 0x12) == 0x12 {
                        c.seq = c.seq.wrapping_add(1);
                        c.ack = peer_seq.wrapping_add(1);
                        let _ = send_tcp_segment(c.tcp_ip, c.src_port, c.tcp_port, c.seq, c.ack, 0x10, &[]);
                        if let Some(ref p) = proxy {
                            if p.user.is_some() {
                                c.send_data(&[0x05, 0x02, 0x00, 0x02]);
                            } else {
                                c.send_data(&[0x05, 0x01, 0x00]);
                            }
                            c.state = PeerState::Socks5Greeting;
                        } else {
                            c.send_bt_handshake(&meta.info_hash, &peer_id);
                        }
                    }
                    continue;
                }
                if !payload.is_empty() {
                    if peer_seq == c.ack {
                        c.rx_buf.extend(payload.iter().copied());
                        c.ack = c.ack.wrapping_add(payload.len() as u32);
                        let _ = send_tcp_segment(c.tcp_ip, c.src_port, c.tcp_port, c.seq, c.ack, 0x10, &[]);
                    } else {
                        // Duplicate/out-of-order: re-ACK our expected sequence
                        let _ = send_tcp_segment(c.tcp_ip, c.src_port, c.tcp_port, c.seq, c.ack, 0x10, &[]);
                    }
                }
                if (flags & 0x01) != 0 {
                    c.ack = c.ack.wrapping_add(1);
                    let _ = send_tcp_segment(c.tcp_ip, c.src_port, c.tcp_port, c.seq, c.ack, 0x10, &[]);
                    c.state = PeerState::Dead;
                }
            }
        }

        // Advance protocol state machines & handle BitTorrent messages
        for c in conns.iter_mut() {
            // Evict stalled connections (6s during handshake, 12s when active)
            let timeout = if c.state == PeerState::Active {
                interrupts::TIMER_HZ * 12
            } else {
                interrupts::TIMER_HZ * 6
            };
            if now.wrapping_sub(c.last_activity) > timeout {
                if let Some(pidx) = c.active_piece.take() {
                    if piece_state[pidx] == 1 {
                        piece_state[pidx] = 0;
                        active_work[pidx] = None;
                    }
                }
                c.close();
                continue;
            }

            match c.state {
                PeerState::Socks5Greeting => {
                    if c.rx_buf.len() >= 2 {
                        let v = c.rx_buf.pop_front().unwrap();
                        let m = c.rx_buf.pop_front().unwrap();
                        if v != 0x05 || m == 0xFF {
                            c.close();
                        } else if m == 0x02 {
                            if let Some(ref p) = proxy {
                                let u = p.user.as_deref().unwrap_or("").as_bytes();
                                let pw = p.pass.as_deref().unwrap_or("").as_bytes();
                                let mut auth = Vec::with_capacity(3 + u.len() + pw.len());
                                auth.push(0x01);
                                auth.push(u.len().min(255) as u8);
                                auth.extend_from_slice(&u[..u.len().min(255)]);
                                auth.push(pw.len().min(255) as u8);
                                auth.extend_from_slice(&pw[..pw.len().min(255)]);
                                c.send_data(&auth);
                                c.state = PeerState::Socks5Auth;
                            } else {
                                c.close();
                            }
                        } else {
                            // Send SOCKS5 CONNECT IPv4
                            let mut req = [0u8; 10];
                            req[0] = 0x05;
                            req[1] = 0x01;
                            req[3] = 0x01;
                            req[4..8].copy_from_slice(&c.target_ip);
                            req[8..10].copy_from_slice(&c.target_port.to_be_bytes());
                            c.send_data(&req);
                            c.state = PeerState::Socks5Connect;
                        }
                    }
                }
                PeerState::Socks5Auth => {
                    if c.rx_buf.len() >= 2 {
                        let _ = c.rx_buf.pop_front();
                        let st = c.rx_buf.pop_front().unwrap();
                        if st != 0 {
                            c.close();
                        } else {
                            let mut req = [0u8; 10];
                            req[0] = 0x05;
                            req[1] = 0x01;
                            req[3] = 0x01;
                            req[4..8].copy_from_slice(&c.target_ip);
                            req[8..10].copy_from_slice(&c.target_port.to_be_bytes());
                            c.send_data(&req);
                            c.state = PeerState::Socks5Connect;
                        }
                    }
                }
                PeerState::Socks5Connect => {
                    if c.rx_buf.len() >= 10 {
                        let mut rep = [0u8; 10];
                        for b in &mut rep {
                            *b = c.rx_buf.pop_front().unwrap();
                        }
                        if rep[0] == 0x05 && rep[1] == 0x00 {
                            c.send_bt_handshake(&meta.info_hash, &peer_id);
                        } else {
                            c.close();
                        }
                    }
                }
                PeerState::BtHandshake => {
                    if c.rx_buf.len() >= 68 {
                        let mut hs = [0u8; 68];
                        for b in &mut hs {
                            *b = c.rx_buf.pop_front().unwrap();
                        }
                        if hs[0] == 19 && &hs[1..20] == b"BitTorrent protocol" && &hs[28..48] == &meta.info_hash {
                            c.state = PeerState::Active;
                            c.send_interested();
                        } else {
                            c.close();
                        }
                    }
                }
                PeerState::Active => {
                    // Parse all complete length-prefixed BT messages
                    while c.rx_buf.len() >= 4 {
                        let mlen = u32::from_be_bytes([c.rx_buf[0], c.rx_buf[1], c.rx_buf[2], c.rx_buf[3]]) as usize;
                        if mlen > 65536 {
                            c.close();
                            break;
                        }
                        if c.rx_buf.len() < 4 + mlen {
                            break;
                        }
                        for _ in 0..4 {
                            c.rx_buf.pop_front();
                        }
                        if mlen == 0 {
                            continue; // KeepAlive
                        }
                        let msg_id = c.rx_buf.pop_front().unwrap();
                        let plen = mlen - 1;
                        let mut pay = vec![0u8; plen];
                        for b in &mut pay {
                            *b = c.rx_buf.pop_front().unwrap();
                        }
                        match msg_id {
                            0 => c.choked = true,
                            1 => c.choked = false,
                            4 if pay.len() >= 4 => {
                                let idx = u32::from_be_bytes([pay[0], pay[1], pay[2], pay[3]]) as usize;
                                c.set_have(idx);
                            }
                            5 => {
                                let copy_n = pay.len().min(c.bitfield.len());
                                c.bitfield[..copy_n].copy_from_slice(&pay[..copy_n]);
                            }
                            7 if pay.len() > 8 => {
                                let idx = u32::from_be_bytes([pay[0], pay[1], pay[2], pay[3]]) as usize;
                                let begin = u32::from_be_bytes([pay[4], pay[5], pay[6], pay[7]]) as usize;
                                let block = &pay[8..];
                                c.inflight.retain(|&(p, b)| !(p == idx && b == begin));
                                if idx < num_pieces && piece_state[idx] != 2 {
                                    if let Some(ref mut pw) = active_work[idx] {
                                        let bidx = begin / BLOCK_SIZE;
                                        if bidx < pw.num_blocks && !pw.received[bidx] && begin + block.len() <= pw.buf.len() {
                                            pw.buf[begin..begin + block.len()].copy_from_slice(block);
                                            pw.received[bidx] = true;
                                            pw.got_blocks += 1;
                                            downloaded_bytes += block.len() as u64;
                                            if pw.got_blocks == pw.num_blocks {
                                                // Mandatory SHA-1 integrity verification!
                                                let digest = sha1(&pw.buf);
                                                if digest == meta.piece_hashes[idx] {
                                                    let finished = active_work[idx].take().unwrap().buf;
                                                    verified_pieces[idx] = Some(finished);
                                                    piece_state[idx] = 2;
                                                    sha1_ok += 1;
                                                } else {
                                                    downloaded_bytes = downloaded_bytes.saturating_sub(pw.buf.len() as u64);
                                                    active_work[idx] = None;
                                                    piece_state[idx] = 0;
                                                    sha1_fail += 1;
                                                }
                                                c.active_piece = None;
                                            }
                                        }
                                    }
                                }
                            }
                            _ => {}
                        }
                    }

                    // Pipeline next 16 KiB block requests if unchoked
                    if c.state == PeerState::Active && !c.choked && c.inflight.len() < MAX_INFLIGHT_PER_PEER {
                        // Pick a piece this peer has
                        let pidx = match c.active_piece {
                            Some(p) if piece_state[p] == 1 && active_work[p].is_some() => Some(p),
                            _ => {
                                let found = (0..num_pieces).find(|&i| piece_state[i] == 0 && c.has_piece(i));
                                if let Some(p) = found {
                                    piece_state[p] = 1;
                                    active_work[p] = Some(PieceWork::new(piece_len_of(p)));
                                    c.active_piece = Some(p);
                                }
                                found
                            }
                        };
                        if let Some(p) = pidx {
                            if let Some(ref mut pw) = active_work[p] {
                                let plen = pw.buf.len();
                                while c.inflight.len() < MAX_INFLIGHT_PER_PEER {
                                    if let Some(bi) = (0..pw.num_blocks).find(|&b| !pw.requested[b] && !pw.received[b]) {
                                        pw.requested[bi] = true;
                                        let begin = bi * BLOCK_SIZE;
                                        let blen = BLOCK_SIZE.min(plen - begin);
                                        c.send_request(p, begin, blen);
                                    } else {
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }

        // Refresh speed every ~1s
        if now.wrapping_sub(last_speed_tick) >= interrupts::TIMER_HZ {
            let dt_ticks = now.wrapping_sub(last_speed_tick).max(1);
            let db = downloaded_bytes.saturating_sub(last_speed_bytes);
            speed_bps = (db * interrupts::TIMER_HZ) / dt_ticks;
            last_speed_bytes = downloaded_bytes;
            last_speed_tick = now;
        }

        // Redraw HD dashboard every ~500 ms (leaves max CPU/NIC bandwidth for e1000 RX)
        if now.wrapping_sub(last_ui_tick) >= (interrupts::TIMER_HZ / 2).max(1) {
            last_ui_tick = now;
            let active_n = conns.iter().filter(|c| c.state == PeerState::Active).count();
            draw_dashboard(
                &meta,
                &piece_state,
                downloaded_bytes,
                speed_bps,
                active_n,
                peer_pool.len(),
                sha1_ok,
                sha1_fail,
                if active_n > 0 { "Downloading (SHA-1 verifying pieces)..." } else { "Connecting to peers..." },
                proxy_label,
            );
        }

        if !got_any {
            x86_64::instructions::hlt();
        }
    }

    for c in conns.iter_mut() {
        c.close();
    }

    vga_buffer::clear_screen();

    if sha1_ok == num_pieces {
        vga_buffer::set_color(Color::LightGreen, Color::Black);
        println!(
            "ArnsTorrent: Download complete! {} ({} / {} pieces SHA-1 verified)",
            meta.name, sha1_ok, num_pieces
        );
        vga_buffer::clear_color();
        if meta.files.len() == 1 {
            let chunks: Vec<Vec<u8>> = verified_pieces.into_iter().flatten().collect();
            ramfs::write_chunks_nosync(&meta.files[0].path, chunks, meta.total_length as usize);
            println!("Saved '{}' to ArnsFS. Syncing disk...", meta.files[0].path);
        } else {
            // Stream verified pieces into each sanitized multi-file entry
            let mut p_idx = 0usize;
            let mut p_off = 0usize;
            for f in &meta.files {
                let mut rem = f.length as usize;
                let mut chunks: Vec<Vec<u8>> = Vec::new();
                while rem > 0 && p_idx < verified_pieces.len() {
                    if let Some(ref pbuf) = verified_pieces[p_idx] {
                        let avail = pbuf.len() - p_off;
                        let take = rem.min(avail);
                        chunks.push(pbuf[p_off..p_off + take].to_vec());
                        p_off += take;
                        rem -= take;
                        if p_off >= pbuf.len() {
                            p_idx += 1;
                            p_off = 0;
                        }
                    } else {
                        break;
                    }
                }
                ramfs::write_chunks_nosync(&f.path, chunks, f.length as usize);
                println!("  Saved '{}' ({})", f.path, crate::shell::fmt_size(f.length));
            }
            println!("Syncing ArnsFS disk...");
        }
        let _ = ramfs::remove(&part_path);
        ramfs::sync();
        println!("Done!");
    } else {
        if sha1_ok > 0 {
            let mut chunks: Vec<Vec<u8>> = Vec::new();
            let mut hdr = Vec::with_capacity(36);
            hdr.extend_from_slice(PART_MAGIC);
            hdr.extend_from_slice(&meta.info_hash);
            hdr.extend_from_slice(&(num_pieces as u32).to_le_bytes());
            hdr.extend_from_slice(&(meta.piece_length as u32).to_le_bytes());
            let mut total_part = hdr.len();
            chunks.push(hdr);
            for (idx, p_opt) in verified_pieces.into_iter().enumerate() {
                if let Some(pbuf) = p_opt {
                    let mut ph = Vec::with_capacity(8);
                    ph.extend_from_slice(&(idx as u32).to_le_bytes());
                    ph.extend_from_slice(&(pbuf.len() as u32).to_le_bytes());
                    total_part += 8 + pbuf.len();
                    chunks.push(ph);
                    chunks.push(pbuf);
                }
            }
            ramfs::write_chunks_nosync(&part_path, chunks, total_part);
            ramfs::sync();
            vga_buffer::set_color(Color::Yellow, Color::Black);
            println!(
                "ArnsTorrent: Paused & saved resume checkpoint '{}' ({}/{} pieces SHA-1 verified, {} rejected).",
                part_path, sha1_ok, num_pieces, sha1_fail
            );
            vga_buffer::clear_color();
        } else {
            vga_buffer::set_color(Color::Yellow, Color::Black);
            println!(
                "ArnsTorrent: Stopped ({}/{} pieces SHA-1 verified, {} rejected).",
                sha1_ok, num_pieces, sha1_fail
            );
            vga_buffer::clear_color();
        }
    }
}
